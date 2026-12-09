#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod config;
mod custom_res;
mod display;
mod hotkeys;
mod integration;
mod presets;
mod toast;
mod updater;
mod window_stretch;

use std::ffi::c_void;
use std::mem::size_of;
use std::time::Duration;

use app::AspectShiftApp;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;

static ICON_RGBA_64: &[u8] = include_bytes!("../assets/icon_rgba.bin");

/// Activa el modo oscuro nativo de Windows en la barra de título de la ventana propia mediante DWM.
fn enable_dark_titlebar(cc: &eframe::CreationContext<'_>) {
    let Ok(handle) = cc.window_handle() else {
        return;
    };
    let RawWindowHandle::Win32(win32) = handle.as_raw() else {
        return;
    };
    let hwnd = win32.hwnd.get() as *mut c_void;
    unsafe {
        if !hwnd.is_null() {
            let dark: i32 = 1;
            let _ = DwmSetWindowAttribute(
                hwnd,
                20,
                &dark as *const i32 as *const c_void,
                size_of::<i32>() as u32,
            );
            let _ = DwmSetWindowAttribute(
                hwnd,
                19,
                &dark as *const i32 as *const c_void,
                size_of::<i32>() as u32,
            );
        }
    }
}

/// Lee el valor numérico que sigue a una bandera CLI (p. ej. `--wait-pid 1234`).
fn flag_value_u32(args: &[String], flag: &str) -> Option<u32> {
    args.iter()
        .position(|a| a == flag)
        .and_then(|i| args.get(i + 1))
        .and_then(|v| v.parse().ok())
}

fn main() -> eframe::Result<()> {
    let args: Vec<String> = std::env::args().collect();

    // Tras una actualización: espera a que cierre la versión anterior (libera atajos) y borra su respaldo
    if let Some(pid) = flag_value_u32(&args, "--wait-pid") {
        updater::wait_for_process_exit(pid, Duration::from_secs(10));
    }
    updater::cleanup_previous_update();

    if args.iter().any(|a| a == "--register-start-menu") {
        let _ = integration::register_in_start_menu();
        return Ok(());
    }
    // Modo de diagnóstico rápido para comprobar monitores detectados desde consola o pruebas.
    if args.iter().any(|a| a == "--verify") {
        let monitors = display::enumerate_monitors();
        let windows = window_stretch::scan_candidate_windows();
        let report = serde_json::json!({
            "status": "ok",
            "monitors_count": monitors.len(),
            "monitors": monitors.iter().map(|m| serde_json::json!({
                "device_name": m.device_name,
                "friendly_name": m.friendly_name,
                "is_primary": m.is_primary,
                "current_mode": format!("{}x{}@{}Hz", m.current_mode.width, m.current_mode.height, m.current_mode.hz),
                "native_mode": format!("{}x{}@{}Hz", m.native_mode.width, m.native_mode.height, m.native_mode.hz),
                "supported_resolutions_count": m.supported_resolutions.len(),
                "supported_hz": m.all_supported_hz,
            })).collect::<Vec<_>>(),
            "detected_windows_count": windows.len(),
        });
        if let Ok(text) = serde_json::to_string_pretty(&report) {
            // Se guarda junto a la configuración para no dejar archivos en el Escritorio
            let path = config::AppConfig::config_path().with_file_name("verify_report.json");
            let _ = std::fs::write(&path, &text);
            println!("{}", path.display());
        }
        return Ok(());
    }

    let just_updated = args.iter().any(|a| a == "--updated");
    let icon_data = egui::IconData {
        rgba: ICON_RGBA_64.to_vec(),
        width: 64,
        height: 64,
    };

    let window_title = "AspectShift";
    let config = config::AppConfig::load();
    let mut viewport = egui::ViewportBuilder::default()
        .with_title(window_title)
        .with_app_id("AspectShift")
        .with_inner_size([520.0, 440.0])
        .with_min_inner_size([340.0, 340.0])
        .with_icon(std::sync::Arc::new(icon_data));
    if config.always_on_top {
        viewport = viewport.with_always_on_top();
    }

    let native_options = eframe::NativeOptions {
        viewport,
        centered: true,
        ..Default::default()
    };

    eframe::run_native(
        window_title,
        native_options,
        Box::new(move |cc| {
            enable_dark_titlebar(cc);
            Ok(Box::new(AspectShiftApp::new(cc, ICON_RGBA_64, just_updated)))
        }),
    )
}
