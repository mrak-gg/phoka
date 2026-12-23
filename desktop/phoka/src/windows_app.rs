//! Windows-only comforts: tray icon, start at sign-in, and only one copy running.

use eframe::egui;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use tray_icon::menu::{Menu, MenuEvent, MenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, ERROR_SUCCESS, GetLastError, HANDLE};
use windows::Win32::System::Registry::*;
use windows::Win32::System::Threading::{CreateEventW, INFINITE, SetEvent, WaitForSingleObject};
use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow, MB_ICONERROR, MESSAGEBOX_STYLE, MessageBoxW};
use windows::core::{HSTRING, PCWSTR, w};

const RUN: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
/// Argument for starting in the tray without a window.
pub const HIDDEN: &str = "--hidden";

pub enum Event {
    Show,
    Toggle,
    Quit,
}

pub struct Tray {
    icon: TrayIcon,
    toggle: MenuItem,
    pub events: Receiver<Event>,
    shown: (String, bool),
}

impl Tray {
    pub fn new(ctx: &egui::Context, only: Option<OnlyCopy>) -> Result<Self, Box<dyn std::error::Error>> {
        let (send, events) = channel();
        let sender = |ctx: &egui::Context| -> (Sender<Event>, egui::Context) { (send.clone(), ctx.clone()) };
        let show = MenuItem::new("Open Phoka", true, None);
        let toggle = MenuItem::new("Turn off", true, None);
        let quit = MenuItem::new("Quit", true, None);
        let menu = Menu::with_items(&[&show, &toggle, &quit])?;
        let ids = [show.id().clone(), toggle.id().clone(), quit.id().clone()];

        let (tx, c) = sender(ctx);
        MenuEvent::set_event_handler(Some(Arc::new(move |e: MenuEvent| {
            let event = match ids.iter().position(|id| *id == e.id) {
                Some(0) => Event::Show,
                Some(1) => Event::Toggle,
                Some(2) => Event::Quit,
                _ => return,
            };
            let _ = tx.send(event);
            c.request_repaint();
        })));
        let (tx, c) = sender(ctx);
        TrayIconEvent::set_event_handler(Some(move |e| {
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = e {
                let _ = tx.send(Event::Show);
                c.request_repaint();
            }
        }));
        if let Some(only) = only {
            let (tx, c) = sender(ctx);
            std::thread::spawn(move || {
                while only.asked_to_show() {
                    let _ = tx.send(Event::Show);
                    c.request_repaint();
                }
            });
        }
        let image = crate::icon();
        let icon = TrayIconBuilder::new()
            .with_tooltip("Phoka")
            .with_icon(Icon::from_rgba(image.rgba, image.width, image.height)?)
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .build()?;
        Ok(Self { icon, toggle, events, shown: ("Phoka".into(), true) })
    }

    pub fn update(&mut self, status: &str, enabled: bool) {
        if self.shown.0 != status || self.shown.1 != enabled {
            let _ = self.icon.set_tooltip(Some(format!("Phoka: {status}").chars().take(120).collect::<String>()));
            self.toggle.set_text(if enabled { "Turn off" } else { "Turn on" });
            self.shown = (status.into(), enabled);
        }
    }
}

/// Held by the first copy of the app. Later copies signal it instead of starting.
pub struct OnlyCopy(HANDLE);
// SAFETY: an event handle may be used from any thread.
unsafe impl Send for OnlyCopy {}

impl OnlyCopy {
    /// None if another copy runs. That one has now been asked to show its window.
    pub fn claim() -> Option<Self> {
        unsafe {
            let event = CreateEventW(None, false, false, w!(r"Local\Phoka-show"));
            let exists = GetLastError() == ERROR_ALREADY_EXISTS;
            let event = event.ok()?;
            if exists {
                let _ = AllowSetForegroundWindow(ASFW_ANY);
                let _ = SetEvent(event);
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

pub fn error_box(text: &str) {
    unsafe { MessageBoxW(None, &HSTRING::from(text), w!("Phoka"), MESSAGEBOX_STYLE(MB_ICONERROR.0)) };
}
