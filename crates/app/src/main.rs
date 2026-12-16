//! Entry point: window creation and command line.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::PathBuf;
use std::sync::Arc;

use eframe::{egui, egui_wgpu, wgpu};
use kokodoc::settings::Settings;
use kokodoc::{App, crash};

mod launch;

fn main() {
    crash::watch();
    let files: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    let launch::Launch::Start(mut listener) = launch::start(&files) else { return };
    let settings = Settings::load();
    // Direct3D 12 is a part of Windows and works without a graphics card, too. The others are for computers
    // whose driver cannot cope with it.
    let mut problem = String::new();
    for backends in [wgpu::Backends::DX12, wgpu::Backends::VULKAN | wgpu::Backends::GL] {
        let (files, settings) = (files.clone(), settings.clone());
        let options = window(&settings, graphics(backends));
        let create = |cc: &eframe::CreationContext| {
            let mut app = App::new(&cc.egui_ctx, files, settings);
            if let Some(pipe) = listener.take() {
                app.receive_windows(pipe.listen(&cc.egui_ctx));
            }
            app
        };
        match eframe::run_native("kokodoc", options, Box::new(|cc| Ok(Box::new(create(cc))))) {
            Ok(()) => return,
            Err(e) => problem = e.to_string(),
        }
    }
    crash::show_message(&format!("Не удалось создать окно. Возможно, поможет новый драйвер видеокарты.\n\n{problem}"));
}

fn window(settings: &Settings, wgpu_options: egui_wgpu::WgpuConfiguration) -> eframe::NativeOptions {
    let (width, height) = settings.window.unwrap_or((1280.0, 860.0));
    eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("kokodoc")
            .with_icon(eframe::icon_data::from_png_bytes(include_bytes!("../assets/kokodoc.png")).unwrap_or_default())
            .with_inner_size([width, height])
            .with_min_inner_size([560.0, 400.0])
            .with_maximized(settings.maximized),
        persist_window: false,
        // Pages are shown exactly as they were drawn, and there are no gradients in the interface.
        dithering: false,
        wgpu_options,
        ..Default::default()
    }
}

fn graphics(backends: wgpu::Backends) -> egui_wgpu::WgpuConfiguration {
    let mut setup = egui_wgpu::WgpuSetupCreateNew::without_display_handle();
    setup.instance_descriptor.backends = backends;
    // The card that the main screen is connected to: there is no need to wake up another one.
    setup.power_preference = wgpu::PowerPreference::None;
    // For tests: the way the program works on a computer without a graphics card.
    if std::env::var_os("KOKODOC_SOFTWARE").is_some() {
        setup.native_adapter_selector = Some(Arc::new(|adapters, _| {
            let software = adapters.iter().find(|a| a.get_info().device_type == wgpu::DeviceType::Cpu);
            software.cloned().ok_or_else(|| "there is no software renderer".to_owned())
        }));
    }
    egui_wgpu::WgpuConfiguration { wgpu_setup: egui_wgpu::WgpuSetup::CreateNew(setup), ..Default::default() }
}
