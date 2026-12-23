//! Virtual camera output on Windows 11: registers the camera and serves frames to its DLL over a pipe.
//!
//! Windows loads the DLL inside its own Frame Server service, so it must be registered machine-wide,
//! which needs admin rights once. The camera itself exists only while this app runs.

use crate::engine::Engine;
use phoka_frame::{CLSID, PIPE};
use std::fs::File;
use std::os::windows::io::FromRawHandle;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;
use windows::Win32::Foundation::{ERROR_PIPE_CONNECTED, ERROR_SUCCESS, HLOCAL, INVALID_HANDLE_VALUE, LocalFree};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAGS_AND_ATTRIBUTES, PIPE_ACCESS_OUTBOUND};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, COINIT_MULTITHREADED, CoInitializeEx};
use windows::Win32::System::Pipes::*;
use windows::Win32::System::Registry::*;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
use windows::core::{GUID, HSTRING, PCWSTR, Result, w};

const DLL: &[u8] = include_bytes!("../../target/win/x86_64-pc-windows-gnu/release/phoka_vcam.dll");
/// Only the user, and the services that host cameras, may read frames.
const PIPE_SDDL: PCWSTR = w!("D:P(A;;GA;;;OW)(A;;GR;;;LS)(A;;GR;;;SY)");

fn clsid() -> String {
    format!("{{{:?}}}", GUID::from_u128(CLSID))
}

/// Named after its content, so an update never has to overwrite a DLL that Windows has loaded.
fn dll_path() -> PathBuf {
    let hash = DLL.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ *b as u64).wrapping_mul(0x100_0000_01b3));
    let base = std::env::var_os("ProgramFiles").map(PathBuf::from).unwrap_or_else(|| r"C:\Program Files".into());
    base.join("Phoka").join(format!("phoka_vcam_{hash:016x}.dll"))
}

fn registered() -> bool {
    let key = HSTRING::from(format!(r"Software\Classes\CLSID\{}\InprocServer32", clsid()));
    let mut buf = [0u16; 512];
    let mut len = size_of_val(&buf) as u32;
    let result = unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, &key, None, RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr().cast()), Some(&mut len)) };
    let path = dll_path();
    let chars = (len as usize / 2).saturating_sub(1).min(buf.len());
    result == ERROR_SUCCESS && String::from_utf16_lossy(&buf[..chars]) == path.to_string_lossy() && path.is_file()
}

/// Runs in the elevated copy of the app (`phoka.exe --register`).
pub fn register() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let path = dll_path();
    let dir = path.parent().unwrap();
    std::fs::create_dir_all(dir)?;
    // Compared, because a full disk leaves half a file behind. A good one may be loaded, which blocks writing.
    if !std::fs::read(&path).is_ok_and(|old| old == DLL) {
        std::fs::write(&path, DLL)?;
    }
    let key = format!(r"Software\Classes\CLSID\{}", clsid());
    for (key, name, value) in [
        (key.clone(), PCWSTR::null(), "Phoka Camera".to_string()),
        (format!(r"{key}\InprocServer32"), PCWSTR::null(), path.to_string_lossy().into_owned()),
        (format!(r"{key}\InprocServer32"), w!("ThreadingModel"), "Both".to_string()),
    ] {
        let value: Vec<u16> = value.encode_utf16().chain([0]).collect();
        unsafe { RegSetKeyValueW(HKEY_LOCAL_MACHINE, &HSTRING::from(key), name, REG_SZ.0, Some(value.as_ptr().cast()), value.len() as u32 * 2) }.ok()?;
    }
    // Older versions; any still loaded stay until the next update.
    for old in std::fs::read_dir(dir)?.flatten().map(|e| e.path()) {
        if old != path && old.file_name().is_some_and(|n| n.to_string_lossy().starts_with("phoka_vcam_")) {
            let _ = std::fs::remove_file(old);
        }
    }
    Ok(())
}

/// Ask for admin rights and register. Blocks until the question is answered.
pub fn request_register() {
    if let Ok(exe) = std::env::current_exe() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            ShellExecuteW(None, w!("runas"), &HSTRING::from(exe.as_os_str()), w!("--register"), None, SW_HIDE);
        }
    }
}

pub struct Sink {
    engine: Arc<Engine>,
    camera: Option<IMFVirtualCamera>,
    viewers: u32,
    pipe: std::result::Result<(), String>,
}

impl Sink {
    pub fn new(engine: Arc<Engine>) -> Self {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        // The first instance is claimed here so a second copy of the app is noticed.
        let pipe = match create_pipe(true) {
            Ok(first) => {
                let engine = engine.clone();
                std::thread::spawn(move || serve(engine, first));
                Ok(())
            }
            Err(e) => Err(format!("Is Phoka already running? ({})", e.message())),
        };
        Self { engine, camera: None, viewers: 0, pipe }
    }

    pub fn run_once(&mut self) -> std::result::Result<String, String> {
        // Once it runs only the number of viewers can change. Before that, look for the finished installation.
        if self.camera.is_some() {
            self.viewers = self.engine.wait_for_viewers(self.viewers);
        } else {
            std::thread::sleep(Duration::from_millis(500));
        }
        self.pipe.clone()?;
        if self.camera.is_none() {
            if !registered() {
                return Err("The virtual camera is not installed yet".into());
            }
            self.camera = Some(start_camera().map_err(|e| {
                std::thread::sleep(Duration::from_secs(3));
                format!("Windows refused the virtual camera: {} ({:#010x})", e.message(), e.code().0)
            })?);
        }
        Ok(match self.viewers {
            0 => "Phoka Camera".into(),
            _ => "Phoka Camera, in use".into(),
        })
    }
}

fn start_camera() -> Result<IMFVirtualCamera> {
    unsafe {
        MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
        let camera = MFCreateVirtualCamera(
            MFVirtualCameraType_SoftwareCameraSource,
            MFVirtualCameraLifetime_Session,
            MFVirtualCameraAccess_CurrentUser,
            w!("Phoka Camera"),
            &HSTRING::from(clsid()),
            None,
        )?;
        camera.Start(None)?;
        Ok(camera)
    }
}

fn create_pipe(first: bool) -> Result<File> {
    unsafe {
        let mut sd = PSECURITY_DESCRIPTOR::default();
        ConvertStringSecurityDescriptorToSecurityDescriptorW(PIPE_SDDL, SDDL_REVISION_1, &mut sd, None)?;
        let attributes = SECURITY_ATTRIBUTES { nLength: size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: sd.0, bInheritHandle: false.into() };
        let flags = if first { FILE_FLAG_FIRST_PIPE_INSTANCE } else { FILE_FLAGS_AND_ATTRIBUTES(0) };
        let pipe = CreateNamedPipeW(
            &HSTRING::from(PIPE),
            PIPE_ACCESS_OUTBOUND | flags,
            PIPE_TYPE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_UNLIMITED_INSTANCES,
            4 << 20,
            0,
            0,
            Some(&attributes),
        );
        let error = windows::core::Error::from_thread();
        LocalFree(Some(HLOCAL(sd.0)));
        if pipe == INVALID_HANDLE_VALUE { Err(error) } else { Ok(File::from_raw_handle(pipe.0)) }
    }
}

/// One thread per reader, each paced by the frames themselves.
fn serve(engine: Arc<Engine>, first: File) {
    let mut next = Some(first);
    loop {
        let Some(mut pipe) = next.take().or_else(|| create_pipe(false).ok()) else {
            std::thread::sleep(Duration::from_millis(500));
            continue;
        };
        let handle = windows::Win32::Foundation::HANDLE(std::os::windows::io::AsRawHandle::as_raw_handle(&pipe));
        if let Err(e) = unsafe { ConnectNamedPipe(handle, None) }
            && e.code() != ERROR_PIPE_CONNECTED.to_hresult()
        {
            continue;
        }
        let engine = engine.clone();
        std::thread::spawn(move || {
            engine.viewers.fetch_add(1, Relaxed);
            engine.notify();
            let mut seq = 0;
            loop {
                let (frame, fill) = engine.next_frame(&mut seq);
                if frame.write_to(&mut pipe, fill).is_err() {
                    break;
                }
            }
            engine.viewers.fetch_sub(1, Relaxed);
            engine.notify();
        });
    }
}
