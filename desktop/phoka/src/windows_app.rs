//! Windows-only comforts: tray icon, start at sign-in, and only one copy running.

use crate::engine::Engine;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, channel};
use tray_icon::menu::{Menu, MenuEvent, MenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, ERROR_SUCCESS, GetLastError, HANDLE, LPARAM, WPARAM};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::Win32::System::Registry::*;
use windows::Win32::System::Threading::{CreateEventW, GetCurrentThreadId, INFINITE, SetEvent, WaitForSingleObject};
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, DispatchMessageW, GetMessageW, MB_ICONERROR, MESSAGEBOX_STYLE, MSG, MessageBoxW, PostThreadMessageW, SW_HIDE, TranslateMessage, WM_NULL,
};
use windows::core::{HSTRING, PCWSTR, w};

const RUN: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
/// Argument for starting in the tray without a window.
pub const HIDDEN: &str = "--hidden";

/// Argument for a copy that replaces the running one, so waits for it to end.
const RESTARTED: &str = "--restarted";

/// Starts a second copy that takes over once this one quits.
pub fn start_again() -> Result<(), String> {
    let start = || std::process::Command::new(std::env::current_exe()?).arg(RESTARTED).spawn();
    start().map(drop).map_err(|e| format!("Could not restart Phoka: {e}"))
}

pub enum Event {
    Show,
    Toggle,
    Quit,
}

pub struct Tray {
    icon: TrayIcon,
    toggle: MenuItem,
    engine: Arc<Engine>,
    events: Receiver<Event>,
    shown: (String, bool),
}

impl Tray {
    pub fn new(engine: Arc<Engine>, only: OnlyCopy) -> Result<Self, Box<dyn std::error::Error>> {
        MAIN_THREAD.store(unsafe { GetCurrentThreadId() }, Relaxed);
        let (send, events) = channel();
        let show = MenuItem::new("Open Phoka", true, None);
        let toggle = MenuItem::new("Turn off", true, None);
        let quit = MenuItem::new("Quit", true, None);
        let menu = Menu::with_items(&[&show, &toggle, &quit])?;
        let ids = [show.id().clone(), toggle.id().clone(), quit.id().clone()];

        let (tx, e) = (send.clone(), engine.clone());
        MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
            let _ = tx.send(match ids.iter().position(|id| *id == event.id) {
                Some(0) => Event::Show,
                Some(1) => Event::Toggle,
                Some(2) => Event::Quit,
                _ => return,
            });
            e.repaint();
        })));
        let (tx, e) = (send.clone(), engine.clone());
        TrayIconEvent::set_event_handler(Some(move |event| {
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = event {
                let _ = tx.send(Event::Show);
                e.repaint();
            }
        }));
        let e = engine.clone();
        std::thread::spawn(move || {
            while only.asked_to_show() {
                let _ = send.send(Event::Show);
                e.repaint();
            }
        });
        let image = crate::icon();
        let icon = TrayIconBuilder::new()
            .with_tooltip("Phoka")
            .with_icon(Icon::from_rgba(image.rgba, image.width, image.height)?)
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .build()?;
        Ok(Self { icon, toggle, engine, events, shown: ("Phoka".into(), true) })
    }

    /// Keeps the icon current and handles its clicks. Returns what is left for the window to do.
    pub fn update(&mut self) -> Option<Event> {
        let mut rest = None;
        while let Ok(event) = self.events.try_recv() {
            match event {
                Event::Toggle => {
                    self.engine.state().toggle();
                    self.engine.reconnect();
                }
                other => rest = Some(other),
            }
        }
        let now = {
            let s = self.engine.state();
            (s.status.clone(), s.enabled)
        };
        if self.shown != now {
            let _ = self.icon.set_tooltip(Some(format!("Phoka: {}", now.0).chars().take(120).collect::<String>()));
            self.toggle.set_text(if now.1 { "Turn off" } else { "Turn on" });
            self.shown = now;
        }
        rest
    }

    /// Runs without any window, so without its memory, until asked to open one (true) or quit (false).
    pub fn wait(&mut self) -> bool {
        loop {
            match self.update() {
                Some(Event::Quit) => return false,
                Some(_) => return true,
                None => {}
            }
            let mut message = MSG::default();
            unsafe {
                if GetMessageW(&mut message, None, 0, 0).0 <= 0 {
                    return false;
                }
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }
}

static MAIN_THREAD: AtomicU32 = AtomicU32::new(0);

/// Makes `Tray::wait` look at the state again.
pub fn wake() {
    let _ = unsafe { PostThreadMessageW(MAIN_THREAD.load(Relaxed), WM_NULL, WPARAM(0), LPARAM(0)) };
}

/// Must come before the first window, and the tray icon has one.
pub fn sharp_text() {
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
}

/// Held by the first copy of the app. Later copies signal it instead of starting.
pub struct OnlyCopy(HANDLE);
// SAFETY: an event handle may be used from any thread.
unsafe impl Send for OnlyCopy {}

impl OnlyCopy {
    /// None if another copy runs. That one has now been asked to show its window.
    pub fn claim() -> Option<Self> {
        let tries = if std::env::args().any(|a| a == RESTARTED) { 100 } else { 1 };
        (0..tries).find_map(|i| {
            if i > 0 {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            Self::try_claim()
        })
    }

    fn try_claim() -> Option<Self> {
        unsafe {
            let event = CreateEventW(None, false, false, w!(r"Local\Phoka-show"));
            let exists = GetLastError() == ERROR_ALREADY_EXISTS;
            let event = event.ok()?;
            if exists {
                let _ = AllowSetForegroundWindow(ASFW_ANY);
                let _ = SetEvent(event);
                // Kept open it would look like a running copy to the next try.
                let _ = CloseHandle(event);
                return None;
            }
            Some(Self(event))
        }
    }

    fn asked_to_show(&self) -> bool {
        unsafe { WaitForSingleObject(self.0, INFINITE).0 == 0 }
    }
}

fn start_command() -> Option<String> {
    Some(format!("\"{}\" {HIDDEN}", std::env::current_exe().ok()?.display()))
}

pub fn starts_with_windows() -> bool {
    unsafe { RegGetValueW(HKEY_CURRENT_USER, RUN, w!("Phoka"), RRF_RT_REG_SZ, None, None, None) == ERROR_SUCCESS }
}

pub fn set_start_with_windows(on: bool) -> Result<(), String> {
    let result = if on {
        let command = start_command().ok_or("Cannot tell where phoka.exe is")?;
        let value: Vec<u16> = command.encode_utf16().chain([0]).collect();
        unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, RUN, w!("Phoka"), REG_SZ.0, Some(value.as_ptr().cast()), value.len() as u32 * 2) }
    } else {
        unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, w!("Phoka")) }
    };
    result.ok().map_err(|e| format!("Could not change start with Windows: {}", e.message()))
}

/// Blocks until the admin question is answered, not until the program ends.
pub fn run_as_admin(program: &std::path::Path, args: &str) -> Result<(), String> {
    let result = unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        ShellExecuteW(None, w!("runas"), &HSTRING::from(program.as_os_str()), &HSTRING::from(args), None, SW_HIDE)
    };
    // Its documentation: above 32 means it worked.
    if result.0 as usize > 32 { Ok(()) } else { Err("Windows did not get permission to install it".into()) }
}

pub fn error_box(text: &str) {
    unsafe { MessageBoxW(None, &HSTRING::from(text), w!("Phoka"), MESSAGEBOX_STYLE(MB_ICONERROR.0)) };
}
