#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")] // no console window in release builds

mod app;
mod audio;
mod dsp;
mod settings;
mod sys_win;
mod updater;

fn parse_launch_flags() -> (Option<u32>, Option<String>, bool) {
    let mut args = std::env::args().skip(1);
    let mut wait_pid: Option<u32> = None;
    let mut updated_from: Option<String> = None;
    let mut force_show = false;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--wait-pid" => {
                if let Some(v) = args.next() {
                    wait_pid = v.parse::<u32>().ok();
                }
            }
            "--updated-from" => {
                updated_from = args.next();
            }
            "--show" => {
                force_show = true;
            }
            _ => {}
        }
    }
    (wait_pid, updated_from, force_show)
}

fn main() -> eframe::Result {
    let (wait_pid, updated_from, force_show) = parse_launch_flags();
    if let Some(pid) = wait_pid {
        sys_win::wait_for_pid_exit(pid, 4000);
    }

    // Prevent duplicate instances: if Mic Filter is already running (even in the tray),
    // wake and focus the existing window and exit cleanly BEFORE touching staged update files.
    let Some(_instance_guard) = sys_win::acquire_single_instance() else {
        return Ok(());
    };
    updater::cleanup_old_binary_on_startup();

    let cfg = settings::AppConfig::load();
    let start_visible = force_show || !cfg.start_minimized;
    let icon = eframe::egui::IconData {
        rgba: sys_win::generate_aero_orb_rgba(64, cfg.effective_tint_rgb()),
        width: 64,
        height: 64,
    };

    let mut vp = eframe::egui::ViewportBuilder::default()
        .with_title("Mic Filter")
        .with_icon(icon)
        .with_min_inner_size([980.0, 640.0])
        .with_decorations(false)
        .with_transparent(true)
        .with_visible(start_visible);

    if let Some([w, h]) = cfg.window_size {
        vp = vp.with_inner_size([w.clamp(980.0, 3840.0), h.clamp(640.0, 2160.0)]);
    } else {
        vp = vp.with_inner_size([1200.0, 800.0]);
    }
    if let Some([x, y]) = cfg.window_pos {
        if x.is_finite() && y.is_finite() && x > -4000.0 && x < 7000.0 && y > -4000.0 && y < 4000.0 {
            vp = vp.with_position([x, y]);
        }
    }

    let options = eframe::NativeOptions { viewport: vp, persist_window: false, ..Default::default() };
    eframe::run_native(
        "Mic Filter",
        options,
        Box::new(move |cc| Ok(Box::new(app::MicFilterApp::new(cc, force_show, updated_from)))),
    )
}
