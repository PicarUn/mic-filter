#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")] // no console window in release builds

mod app;
mod audio;
mod dsp;
mod settings;
mod sys_win;

fn main() -> eframe::Result {
    // Prevent duplicate instances: if Mic Filter is already running (even in the tray),
    // wake and focus the existing window and exit cleanly.
    let Some(_instance_guard) = sys_win::acquire_single_instance() else {
        return Ok(());
    };

    let cfg = settings::AppConfig::load();
    let icon = eframe::egui::IconData {
        rgba: sys_win::generate_aero_orb_rgba(64, cfg.aero_tint.rgb()),
        width: 64,
        height: 64,
    };

    let mut vp = eframe::egui::ViewportBuilder::default()
        .with_title("Mic Filter")
        .with_icon(icon)
        .with_min_inner_size([980.0, 640.0])
        .with_decorations(false)
        .with_transparent(true)
        .with_visible(!cfg.start_minimized);

    if let Some([w, h]) = cfg.window_size {
        vp = vp.with_inner_size([w.clamp(980.0, 3840.0), h.clamp(640.0, 2160.0)]);
    } else {
        vp = vp.with_inner_size([1200.0, 800.0]);
    }
    if let Some([x, y]) = cfg.window_pos {
        if x.is_finite() && y.is_finite() && x > -3200.0 && x < 7000.0 && y > -100.0 && y < 3000.0 {
            vp = vp.with_position([x, y]);
        }
    }

    let options = eframe::NativeOptions { viewport: vp, persist_window: false, ..Default::default() };
    eframe::run_native("Mic Filter", options, Box::new(|cc| Ok(Box::new(app::MicFilterApp::new(cc)))))
}
