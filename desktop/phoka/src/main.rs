#![cfg_attr(windows, windows_subsystem = "windows")]

mod adb;
mod engine;
mod link;
mod model;
#[cfg_attr(windows, path = "sink_windows.rs")]
#[cfg_attr(unix, path = "sink_linux.rs")]
mod sink;
mod ui;
#[cfg(windows)]
mod wifi_windows;
#[cfg(windows)]
mod windows_app;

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
    let Some(only) = windows_app::OnlyCopy::claim() else { return Ok(()) };
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_app_id("phoka")
            .with_icon(icon())
            .with_inner_size([1180.0, 720.0])
            .with_min_inner_size([760.0, 480.0]),
        ..Default::default()
    };
    let result = eframe::run_native(
        "Phoka",
        options,
        Box::new(|cc| {
            Ok(Box::new(ui::Ui::new(
                cc,
                #[cfg(windows)]
                only,
            )))
        }),
    );
    #[cfg(windows)]
    if let Err(e) = &result {
        windows_app::error_box(&format!("Phoka could not open its window: {e}"));
    }
    result
}
