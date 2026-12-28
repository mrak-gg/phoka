#![cfg_attr(windows, windows_subsystem = "windows")]

mod adb;
mod decoder;
mod engine;
mod link;
mod model;
#[cfg_attr(windows, path = "sink_windows.rs")]
#[cfg_attr(unix, path = "sink_linux.rs")]
mod sink;
mod ui;
mod update;
#[cfg(windows)]
mod wifi_windows;
#[cfg(windows)]
mod windows_app;

use engine::Engine;
use model::Settings;

fn icon() -> eframe::egui::IconData {
    eframe::icon_data::from_png_bytes(include_bytes!("../icon.png")).expect("valid png")
}

/// A webcam that half works is worse than one that says it stopped, so any crash is written down and ends the app.
fn report_crashes() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        default(info);
        let time = std::time::SystemTime::UNIX_EPOCH.elapsed().map_or(0, |t| t.as_secs());
        let text = format!("Phoka {} crashed at {time} (Unix time)\n{info}\n{}\n", env!("CARGO_PKG_VERSION"), std::backtrace::Backtrace::force_capture());
        let path = model::Settings::path().map(|p| p.with_file_name("crash.txt"));
        if let Some(path) = &path {
            let _ = std::fs::create_dir_all(path.parent().unwrap());
            let _ = std::fs::write(path, text);
        }
        #[cfg(windows)]
        windows_app::error_box(&format!("Phoka stopped because of an error. Start it again to continue.\n\nDetails: {}", path.unwrap_or_default().display()));
        std::process::exit(101);
    }));
}

fn main() -> eframe::Result {
    #[cfg(windows)]
    if std::env::args().any(|a| a == "--register") {
        std::process::exit(if sink::register().is_ok() { 0 } else { 1 });
    }
    report_crashes();
    #[cfg(windows)]
    return run_with_tray();
    #[cfg(not(windows))]
    {
        let engine = Engine::start(Settings::load(), false);
        let e = engine.clone();
        std::thread::spawn(move || update::watch(&e));
        let result = eframe::run_native("Phoka", options(), Box::new(|cc| Ok(Box::new(ui::Ui::new(cc, engine.clone())))));
        engine.reconnect();
        result
    }
}

fn options() -> eframe::NativeOptions {
    eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_app_id("phoka")
            .with_icon(icon())
            .with_inner_size([1180.0, 720.0])
            .with_min_inner_size([760.0, 480.0]),
        ..Default::default()
    }
}

/// The window only exists while it is open: a hidden one would keep hundreds of MB of graphics memory.
#[cfg(windows)]
fn run_with_tray() -> eframe::Result {
    use std::{cell::RefCell, rc::Rc};
    use windows_app::{HIDDEN, OnlyCopy, Tray};
    let Some(only) = OnlyCopy::claim() else { return Ok(()) };
    windows_app::sharp_text();
    if windows_app::starts_with_windows() {
        // phoka.exe may have been moved since.
        let _ = windows_app::set_start_with_windows(true);
    }
    let hidden = std::env::args().any(|a| a == HIDDEN);
    let engine = Engine::start(Settings::load(), hidden);
    let tray = Rc::new(RefCell::new(Tray::new(engine.clone(), only).ok()));
    let e = engine.clone();
    std::thread::spawn(move || update::watch(&e));
    let mut size = None;
    let mut open = !hidden;
    let result = loop {
        if open {
            let mut options = options();
            if let Some(size) = size {
                options.viewport = options.viewport.with_inner_size(size);
            }
            let mut left = None;
            let result = eframe::run_native(
                "Phoka",
                options,
                Box::new(|cc| {
                    let ui = ui::Ui::new(cc, engine.clone(), tray.clone());
                    left = Some((ui.quit.clone(), ui.size.clone()));
                    Ok(Box::new(ui))
                }),
            );
            if let Err(e) = result {
                windows_app::error_box(&format!("Phoka could not open its window: {e}"));
                break Err(e);
            }
            let quit = left.is_none_or(|(quit, last)| {
                size = last.get();
                quit.get()
            });
            if quit || !engine.state().settings.close_to_tray {
                break Ok(());
            }
        }
        // Without a tray icon there would be no way back.
        open = match &mut *tray.borrow_mut() {
            Some(tray) => tray.wait(),
            None if open => false,
            None => true,
        };
        if !open {
            break Ok(());
        }
    };
    let settings = engine.state().settings.clone();
    let _ = settings.save();
    engine.reconnect();
    result
}
