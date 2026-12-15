//! Entry point: window creation, command line, crash log.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::PathBuf;

use eframe::egui;
use koko_pdf::App;
use koko_pdf::settings::Settings;

fn main() -> eframe::Result {
    write_crash_log();
    let settings = Settings::load();
    let (width, height) = settings.window.unwrap_or((1280.0, 860.0));
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("koko-pdf")
            .with_icon(eframe::icon_data::from_png_bytes(include_bytes!("../assets/koko-pdf.png")).unwrap_or_default())
            .with_inner_size([width, height])
            .with_min_inner_size([560.0, 400.0])
            .with_maximized(settings.maximized),
        persist_window: false,
        ..Default::default()
    };
    let files: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    eframe::run_native("koko-pdf", options, Box::new(|cc| Ok(Box::new(App::new(&cc.egui_ctx, files, settings)))))
}

/// A crash leaves a description in `koko-pdf-crash.log` next to the program.
fn write_crash_log() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if let Ok(exe) = std::env::current_exe() {
            let trace = std::backtrace::Backtrace::force_capture();
            let text = format!("koko-pdf {}\r\n{info}\r\n{trace}\r\n", env!("CARGO_PKG_VERSION"));
            let _ = std::fs::write(exe.with_file_name("koko-pdf-crash.log"), text);
        }
        default(info);
    }));
}
