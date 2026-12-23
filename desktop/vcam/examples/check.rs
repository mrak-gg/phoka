//! Reads frames from the Phoka camera the way a video app does, and says what happened.
//! `phoka-check.exe` uses the installed camera; `phoka-check.exe some.dll` tests a DLL directly.
#[cfg(not(windows))]
fn main() {}

#[cfg(windows)]
fn main() {
    if let Err(e) = win::run() {
        println!("FAILED: {} ({:#010x})", e.message(), e.code().0);
        std::process::exit(1);
    }
}

#[cfg(windows)]
mod win {
    use std::ffi::c_void;
    use std::time::Instant;
    use windows::Win32::Foundation::E_FAIL;
    use windows::Win32::Media::MediaFoundation::*;
    use windows::Win32::System::Com::*;
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    use windows::core::{Error, GUID, HRESULT, HSTRING, Interface, PWSTR, Result, s};

    unsafe fn from_dll(path: &str) -> Result<IMFMediaSource> {
        type GetClass = unsafe extern "system" fn(*const GUID, *const GUID, *mut *mut c_void) -> HRESULT;
        unsafe {
            let dll = LoadLibraryW(&HSTRING::from(path))?;
            let get: GetClass = std::mem::transmute(GetProcAddress(dll, s!("DllGetClassObject")).ok_or_else(Error::from_thread)?);
            let mut factory = std::ptr::null_mut();
            get(&GUID::from_u128(phoka_frame::CLSID), &IClassFactory::IID, &mut factory).ok()?;
            let activate: IMFActivate = IClassFactory::from_raw(factory).CreateInstance(None)?;
            activate.ActivateObject()
        }
    }

    unsafe fn installed() -> Result<IMFMediaSource> {
        unsafe {
            let mut a = None;
            MFCreateAttributes(&mut a, 1)?;
            let a = a.unwrap();
            a.SetGUID(&MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID)?;
            let (mut list, mut count) = (std::ptr::null_mut(), 0);
            MFEnumDeviceSources(&a, &mut list, &mut count)?;
            let mut found = None;
            for device in std::slice::from_raw_parts(list, count as usize).iter().flatten() {
                let (mut name, mut len) = (PWSTR::null(), 0);
                device.GetAllocatedString(&MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME, &mut name, &mut len)?;
                let name = name.to_string().unwrap_or_default();
                println!("camera: {name}");
                if name.contains("Phoka") {
                    found = Some(device.clone());
                }
            }
            found.ok_or_else(|| Error::new(E_FAIL, "Phoka Camera is not in the list. Is Phoka running, with its camera installed?"))?.ActivateObject()
        }
    }

    pub fn run() -> Result<()> {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
            MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
            // Reopened for every format, like an app that changes its camera settings.
            for index in 0.. {
                let source = match std::env::args().nth(1) {
                    Some(path) => from_dll(&path)?,
                    None => installed()?,
                };
                let more = read(&source, index)?;
                let _ = source.Shutdown(); // usually already done by the reader
                if !more {
                    break;
                }
            }
            println!("OK");
            Ok(())
        }
    }

    /// False when there is no format with this index.
    unsafe fn read(source: &IMFMediaSource, index: u32) -> Result<bool> {
        unsafe {
            let reader = MFCreateSourceReaderFromMediaSource(source, None)?;
            let stream = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
            let Ok(kind) = reader.GetNativeMediaType(stream, index) else { return Ok(false) };
            let (size, rate) = (kind.GetUINT64(&MF_MT_FRAME_SIZE)?, kind.GetUINT64(&MF_MT_FRAME_RATE)?);
            let (w, h) = ((size >> 32) as usize, size as u32 as usize);
            reader.SetCurrentMediaType(stream, None, &kind)?;
            // The brightest pixel, because an average cannot tell a dark room from no video.
            let (mut frames, mut brightest, mut started) = (0, 0u8, None);
            let opened = Instant::now();
            // The phone may have to wake up first.
            while frames < 60 || (brightest <= 40 && opened.elapsed().as_secs() < 15) {
                let (mut flags, mut sample) = (0, None);
                reader.ReadSample(stream, 0, None, Some(&mut flags), None, Some(&mut sample))?;
                let Some(sample) = sample else { continue };
                started.get_or_insert_with(Instant::now);
                frames += 1;
                let buffer = sample.ConvertToContiguousBuffer()?;
                let (mut data, mut len) = (std::ptr::null_mut(), 0);
                buffer.Lock(&mut data, None, Some(&mut len))?;
                if len as usize != w * h * 3 / 2 {
                    println!("wrong frame size: {len} bytes for {w}x{h}");
                    return Err(E_FAIL.into());
                }
                let now = std::slice::from_raw_parts(data, w * h).iter().copied().max().unwrap_or(0);
                if now > 40 && brightest <= 40 {
                    println!("  first picture after {:.1} s", opened.elapsed().as_secs_f32());
                }
                brightest = brightest.max(now);
                buffer.Unlock()?;
            }
            let fps = (frames - 1) as f32 / started.unwrap().elapsed().as_secs_f32();
            println!("{w}x{h}@{}: {fps:.1} fps, brightest pixel {brightest}{}", rate >> 32, if brightest <= 40 { " (black: no video from the app)" } else { "" });
            Ok(true)
        }
    }
}
