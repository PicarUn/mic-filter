#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")] // no console window in release builds

mod api;
mod app;
mod audio;
mod dsp;
mod settings;
mod sys_win;
mod updater;

#[derive(Debug, Default, PartialEq, Eq)]
struct LaunchFlags {
    wait_pid: Option<u32>,
    updated_from: Option<String>,
    force_show: bool,
    cli_commands: Vec<String>,
}

fn parse_launch_flags_from<I, S>(iter: I) -> Result<LaunchFlags, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut args = iter.into_iter().peekable();
    let mut flags = LaunchFlags::default();
    while let Some(raw) = args.next() {
        let arg = raw.as_ref();
        if let Some(v) = arg.strip_prefix("--wait-pid=") {
            flags.wait_pid = Some(
                v.parse::<u32>()
                    .map_err(|_| format!("Invalid --wait-pid value: '{v}'"))?,
            );
            continue;
        }
        if let Some(v) = arg.strip_prefix("--updated-from=") {
            if !v.trim().is_empty() {
                flags.updated_from = Some(v.trim().to_string());
            }
            continue;
        }
        if let Some(v) = arg.strip_prefix("--preset=") {
            let name = v.trim();
            if name.is_empty() {
                return Err("Missing preset name after --preset=.".into());
            }
            flags.cli_commands.push(format!("preset:{name}"));
            continue;
        }
        match arg {
            "--wait-pid" => {
                let v = args
                    .next()
                    .ok_or_else(|| "Missing PID after --wait-pid.".to_string())?;
                flags.wait_pid = Some(
                    v.as_ref()
                        .parse::<u32>()
                        .map_err(|_| format!("Invalid --wait-pid value: '{}'", v.as_ref()))?,
                );
            }
            "--updated-from" => {
                if let Some(v) = args.next() {
                    let s = v.as_ref().trim();
                    if !s.is_empty() {
                        flags.updated_from = Some(s.to_string());
                    }
                }
            }
            "--show" => {
                flags.force_show = true;
            }
            "--toggle-mute" => flags.cli_commands.push("toggle-mute".into()),
            "--mute" => flags.cli_commands.push("mute".into()),
            "--unmute" => flags.cli_commands.push("unmute".into()),
            "--bypass" => flags.cli_commands.push("bypass".into()),
            "--restart-engine" => flags.cli_commands.push("restart-engine".into()),
            "--preset" => {
                let next_is_flag = args.peek().is_some_and(|p| p.as_ref().starts_with("--"));
                if next_is_flag {
                    return Err("Missing preset name after --preset.".into());
                }
                let name = args
                    .next()
                    .ok_or_else(|| "Missing preset name after --preset.".to_string())?;
                let trimmed = name.as_ref().trim();
                if trimmed.is_empty() {
                    return Err("Missing preset name after --preset.".into());
                }
                flags.cli_commands.push(format!("preset:{trimmed}"));
            }
            _ => {}
        }
    }
    Ok(flags)
}

fn append_crash_log(entry: &str) -> Option<std::path::PathBuf> {
    use std::io::Write;
    let dir = settings::data_dir();
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("crash.log");
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(f, "[unix:{ts} v{}] {entry}", updater::CURRENT_VERSION);
        return Some(path);
    }
    None
}

fn install_panic_hook() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let loc = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "<unknown>".to_string());
        let payload = if let Some(s) = info.payload().downcast_ref::<&str>() {
            (*s).to_string()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "panic".to_string()
        };
        let _ = append_crash_log(&format!("PANIC at {loc}: {payload}"));
        prev(info);
    }));
}

fn main() -> eframe::Result {
    install_panic_hook();

    let flags = match parse_launch_flags_from(std::env::args().skip(1)) {
        Ok(f) => f,
        Err(err) => {
            sys_win::attach_parent_console();
            eprintln!("Mic Filter CLI error: {err}");
            std::process::exit(2);
        }
    };

    if !flags.cli_commands.is_empty() {
        for cmd in &flags.cli_commands {
            if !sys_win::send_cli_to_running_instance(cmd) {
                sys_win::attach_parent_console();
                eprintln!("Mic Filter is not currently running (could not deliver '{cmd}').");
                std::process::exit(1);
            }
        }
        return Ok(());
    }

    if let Some(pid) = flags.wait_pid {
        sys_win::wait_for_pid_exit(pid, 4000);
    }

    // Prevent duplicate instances: if Mic Filter is already running (even in the tray),
    // wake and focus the existing window and exit cleanly BEFORE touching staged update files.
    let Some(_instance_guard) = sys_win::acquire_single_instance() else {
        return Ok(());
    };
    updater::cleanup_stale_downloads_on_startup();
    sys_win::heal_start_with_windows_path();

    let cfg = settings::AppConfig::load();
    let start_visible = flags.force_show || !cfg.start_minimized;
    let icon = eframe::egui::IconData {
        rgba: sys_win::generate_aero_orb_rgba(64, cfg.effective_tint_rgb()),
        width: 64,
        height: 64,
    };

    let (win_w, win_h) = match cfg.window_size {
        Some([w, h]) => (w.clamp(980.0, 3840.0), h.clamp(640.0, 2160.0)),
        None => (1200.0, 800.0),
    };

    let mut vp = eframe::egui::ViewportBuilder::default()
        .with_title("Mic Filter")
        .with_icon(icon)
        .with_min_inner_size([980.0, 640.0])
        .with_inner_size([win_w, win_h])
        .with_decorations(false)
        .with_transparent(true)
        .with_visible(start_visible);

    if let Some([x, y]) = cfg.window_pos {
        if sys_win::is_window_pos_visible(x, y, win_w, win_h) {
            vp = vp.with_position([x, y]);
        }
    }

    let options = eframe::NativeOptions { viewport: vp, persist_window: false, ..Default::default() };
    let res = eframe::run_native(
        "Mic Filter",
        options,
        Box::new(move |cc| Ok(Box::new(app::MicFilterApp::new(cc, flags.force_show, flags.updated_from)))),
    );
    if let Err(ref e) = res {
        let log_path = append_crash_log(&format!("Startup error: {e}"));
        let mut msg = format!("Mic Filter failed to start:\n\n{e}");
        if let Some(p) = log_path {
            msg.push_str(&format!("\n\nDetails were saved to:\n{}", p.display()));
        }
        if updater::has_rollback_backup() {
            msg.push_str(
                "\n\nA backup of your previous version (MicFilter.exe.old) is still beside MicFilter.exe if you need to roll back.",
            );
        }
        sys_win::show_error_dialog("Mic Filter Startup Error", &msg);
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_flag_parsing_handles_multiple_commands_equals_and_errors() {
        let f = parse_launch_flags_from(["--preset=Studio", "--unmute", "--show"]).unwrap();
        assert!(f.force_show);
        assert_eq!(f.cli_commands, vec!["preset:Studio".to_string(), "unmute".to_string()]);

        let f2 = parse_launch_flags_from(["--wait-pid=4242", "--updated-from=1.6.0", "--preset", "Clean Voice"]).unwrap();
        assert_eq!(f2.wait_pid, Some(4242));
        assert_eq!(f2.updated_from.as_deref(), Some("1.6.0"));
        assert_eq!(f2.cli_commands, vec!["preset:Clean Voice".to_string()]);

        // Missing or flag-like --preset value must error instead of silently launching GUI
        assert!(parse_launch_flags_from(["--preset"]).is_err());
        assert!(parse_launch_flags_from(["--preset", "--mute"]).is_err());
        assert!(parse_launch_flags_from(["--preset="]).is_err());
        assert!(parse_launch_flags_from(["--wait-pid=abc"]).is_err());
    }
}
