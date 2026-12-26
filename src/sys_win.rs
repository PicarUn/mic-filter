//! Windows system tray icon, global hotkeys (including Push-to-Mute / Push-to-Talk),
//! single-instance guard, DWM frosted Aero glass, Aero orb icon generator, and clipboard I/O.
//! Uses `windows-sys` directly so no extra dependencies or external `.ico` files are needed.

use crate::settings::{is_bindable_vk, HotkeyChoice, MuteMode, HK_MOD_ALT, HK_MOD_CTRL, HK_MOD_SHIFT, HK_MOD_WIN};
use eframe::egui;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Mutex;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SysEvent {
    ToggleVisible,
    Show,
    ToggleMute,
    SetMuted(bool),
    ToggleBypass,
    ToggleMonitor,
    NextPreset,
    PrevPreset,
    LoadPreset(String),
    DevicesChanged,
    Quit,
}

#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SysExtEvent {
    PowerResume,
    HotkeyConflict(String),
    CliCommand(String),
    RestartEngine,
    ToggleAntiAgc,
}

/// Parse a `RAWKEYBOARD` event (`vkey`, `make_code`, `flags`) into `(normalized_vk, is_down)`.
/// Distinguishes left/right Shift (`0xA0`/`0xA1`), Ctrl (`0xA2`/`0xA3`), and Alt (`0xA4`/`0xA5`).
#[allow(dead_code)]
pub(crate) fn parse_raw_keyboard_vk(vkey: u16, make_code: u16, flags: u16) -> Option<(u16, bool)> {
    const RI_KEY_BREAK_U16: u16 = 0x0001;
    const RI_KEY_E0_U16: u16 = 0x0002;
    if vkey == 0 || vkey == 0xFF {
        return None;
    }
    let is_down = (flags & RI_KEY_BREAK_U16) == 0;
    let is_e0 = (flags & RI_KEY_E0_U16) != 0;
    let vk = match vkey {
        0x10 => {
            // VK_SHIFT: scancode 0x36 is Right Shift, 0x2A is Left Shift
            if make_code == 0x36 { 0xA1 } else { 0xA0 }
        }
        0x11 => {
            // VK_CONTROL: E0 flag marks Right Ctrl
            if is_e0 { 0xA3 } else { 0xA2 }
        }
        0x12 => {
            // VK_MENU (Alt): E0 flag marks Right Alt
            if is_e0 { 0xA5 } else { 0xA4 }
        }
        other => other,
    };
    Some((vk, is_down))
}

/// Parse `RAWMOUSE::usButtonFlags` into up to 6 `(vk, is_down)` transitions for
/// `Mouse3` (`0x04`), `Mouse4` (`0x05`), and `Mouse5` (`0x06`).
#[allow(dead_code)]
pub(crate) fn parse_raw_mouse_buttons(button_flags: u16) -> ([Option<(u16, bool)>; 6], usize) {
    const BTN3_DOWN: u16 = 0x0010;
    const BTN3_UP: u16 = 0x0020;
    const BTN4_DOWN: u16 = 0x0040;
    const BTN4_UP: u16 = 0x0080;
    const BTN5_DOWN: u16 = 0x0100;
    const BTN5_UP: u16 = 0x0200;

    let mut out = [None; 6];
    let mut len = 0usize;
    for (mask, vk, down) in [
        (BTN3_DOWN, 0x04u16, true),
        (BTN3_UP, 0x04u16, false),
        (BTN4_DOWN, 0x05u16, true),
        (BTN4_UP, 0x05u16, false),
        (BTN5_DOWN, 0x06u16, true),
        (BTN5_UP, 0x06u16, false),
    ] {
        if (button_flags & mask) != 0 {
            out[len] = Some((vk, down));
            len += 1;
        }
    }
    (out, len)
}

/// Convert a Windows DWM `AccentColor` DWORD (`0xAABBGGRR`) into `[r, g, b]`.
#[allow(dead_code)]
pub(crate) fn parse_dwm_accent_abgr(abgr: u32) -> [u8; 3] {
    [(abgr & 0xFF) as u8, ((abgr >> 8) & 0xFF) as u8, ((abgr >> 16) & 0xFF) as u8]
}

/// Normalize a Windows executable path or `HKCU\...\Run` command line for case-insensitive comparison.
#[allow(dead_code)]
pub(crate) fn normalize_exe_path(raw: &str) -> String {
    let trimmed = raw.trim();
    let exe_part = if let Some(rest) = trimmed.strip_prefix('"') {
        rest.split('"').next().unwrap_or(rest)
    } else {
        // Unquoted command line (e.g. `C:\Program Files\Mic Filter\MicFilter.exe --minimized`):
        // trim trailing arguments after `.exe` when followed by whitespace.
        let lower = trimmed.to_ascii_lowercase();
        let mut cut = trimmed.len();
        let mut search_from = 0usize;
        while let Some(rel) = lower[search_from..].find(".exe") {
            let end = search_from + rel + 4;
            if end == trimmed.len() || trimmed.as_bytes()[end].is_ascii_whitespace() {
                cut = end;
                break;
            }
            search_from = end;
        }
        &trimmed[..cut]
    };
    let clean = exe_part.trim().strip_prefix(r"\\?\").unwrap_or(exe_part.trim());
    clean.to_ascii_lowercase()
}

fn path_is_inside_dir(path: &std::path::Path, dir: &std::path::Path) -> bool {
    let p = normalize_exe_path(&path.to_string_lossy());
    let mut d = normalize_exe_path(&dir.to_string_lossy());
    while d.ends_with(['\\', '/']) {
        d.pop();
    }
    if p.is_empty() || d.is_empty() {
        return false;
    }
    p == d || p.starts_with(&format!("{d}\\")) || p.starts_with(&format!("{d}/"))
}

/// Decide whether `HKCU\...\Run\MicFilter` should be rewritten to `cur_exe`.
/// Never hijacks an intact existing install, never clobbers `REG_EXPAND_SZ` entries containing `%`,
/// and never registers temporary/fallback/staging/backup executables.
#[allow(dead_code)]
pub(crate) fn should_heal_run_entry(
    reg_val: &str,
    is_expand_sz: bool,
    reg_exe_exists: bool,
    cur_exe: &std::path::Path,
    fallback_dir: &std::path::Path,
    temp_dir: &std::path::Path,
) -> bool {
    if is_expand_sz && reg_val.contains('%') {
        return false;
    }
    let reg_norm = normalize_exe_path(reg_val);
    let cur_norm = normalize_exe_path(&cur_exe.to_string_lossy());
    if reg_norm.is_empty() || cur_norm.is_empty() || reg_norm == cur_norm {
        return false;
    }
    if reg_exe_exists {
        return false;
    }
    if let Some(ext) = cur_exe.extension().and_then(|e| e.to_str()) {
        if ext.eq_ignore_ascii_case("old")
            || ext.eq_ignore_ascii_case("new")
            || ext.eq_ignore_ascii_case("part")
        {
            return false;
        }
    }
    !(path_is_inside_dir(cur_exe, fallback_dir) || path_is_inside_dir(cur_exe, temp_dir))
}

/// Build the dynamic tray tooltip string combining base status, active preset, and extra metadata.
#[allow(dead_code)]
pub(crate) fn format_tray_tooltip(base: &str, active_preset: &str, tooltip_extra: &str) -> String {
    let extra = tooltip_extra.trim();
    let preset = active_preset.trim();
    if !extra.is_empty() {
        format!("{base}\n{extra}")
    } else if !preset.is_empty() {
        format!("{base} · {preset}")
    } else {
        base.to_string()
    }
}

/// Encode a string into a NUL-terminated fixed-size UTF-16 buffer without splitting surrogate pairs.
#[allow(dead_code)]
pub(crate) fn encode_utf16_bounded<const N: usize>(text: &str) -> [u16; N] {
    let mut buf = [0u16; N];
    if N <= 1 {
        return buf;
    }
    let max_units = N - 1;
    let mut pos = 0usize;
    for ch in text.chars() {
        let mut tmp = [0u16; 2];
        let enc = ch.encode_utf16(&mut tmp);
        if pos + enc.len() > max_units {
            break;
        }
        buf[pos..pos + enc.len()].copy_from_slice(enc);
        pos += enc.len();
    }
    buf[pos] = 0;
    buf
}

/// Encode a tray tooltip cleanly into a NUL-terminated `[u16; 128]` buffer (`NOTIFYICONDATAW::szTip`),
/// truncating on scalar character boundaries at most 127 UTF-16 code units.
#[allow(dead_code)]
pub(crate) fn encode_tray_tip_utf16(tip: &str) -> [u16; 128] {
    let mut buf = [0u16; 128];
    let mut pos = 0usize;
    let total_units: usize = tip.chars().map(char::len_utf16).sum();
    let max_units = if total_units > 127 { 126 } else { 127 };
    for ch in tip.chars() {
        let mut tmp = [0u16; 2];
        let enc = ch.encode_utf16(&mut tmp);
        if pos + enc.len() > max_units {
            break;
        }
        buf[pos..pos + enc.len()].copy_from_slice(enc);
        pos += enc.len();
    }
    if total_units > 127 && pos < 127 {
        buf[pos] = '\u{2026}' as u16; // '…'
        pos += 1;
    }
    buf[pos] = 0;
    buf
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrayState {
    pub running: bool,
    pub muted: bool,
    pub bypass: bool,
    pub monitor: bool,
    pub visible: bool,
    pub mute_hotkey: HotkeyChoice,
    pub mute_mode: MuteMode,
    pub ptt_release_ms: u32,
    pub bypass_hotkey: HotkeyChoice,
    pub preset_next_hotkey: HotkeyChoice,
    pub preset_prev_hotkey: HotkeyChoice,
    pub hotkeys_paused: bool,
    pub active_preset: String,
    pub presets: Vec<String>,
}

/// Generate a glossy Windows 7 Aero orb icon in straight (non-premultiplied) RGBA
/// suitable for `egui::IconData` (taskbar, Alt+Tab, window icon).
pub fn generate_aero_orb_rgba(size: u32, rgb: [u8; 3]) -> Vec<u8> {
    let s = size.max(16) as i32;
    let mut rgba = vec![0u8; (s * s * 4) as usize];
    let c = (s as f32 - 1.0) * 0.5;
    let r_outer = s as f32 * 0.47;
    let r_bezel = s as f32 * 0.43;
    let r_orb = s as f32 * 0.385;
    let scale = s as f32 / 64.0;

    for y in 0..s {
        for x in 0..s {
            let dx = x as f32 - c;
            let dy = y as f32 - c;
            let dist = (dx * dx + dy * dy).sqrt();
            let idx = ((y * s + x) * 4) as usize;

            let outer_a = (r_outer - dist).clamp(0.0, 1.0);
            if outer_a <= 0.001 {
                continue;
            }
            let bezel_a = (r_bezel - dist).clamp(0.0, 1.0);
            let orb_a = (r_orb - dist).clamp(0.0, 1.0);

            // Top-half Frutiger Aero glass specular reflection
            let gx = dx / (r_orb * 0.78);
            let gy = (dy + r_orb * 0.40) / (r_orb * 0.45);
            let gloss = if dy < r_orb * 0.06 {
                (1.0 - (gx * gx + gy * gy)).clamp(0.0, 1.0).powf(0.82) * 0.68
            } else {
                0.0
            };
            // Lower internal caustics bounce glow
            let bounce = if dy > r_orb * 0.14 {
                ((dy - r_orb * 0.14) / (r_orb * 0.85)).clamp(0.0, 1.0)
                    * (1.0 - (dist / r_orb).clamp(0.0, 1.0))
                    * 0.42
            } else {
                0.0
            };
            let shade = 0.68 + 0.32 * (1.0 - ((dy + r_orb) / (2.0 * r_orb)).clamp(0.0, 1.0)) + bounce;

            let mut cr = (rgb[0] as f32 * shade).min(255.0);
            let mut cg = (rgb[1] as f32 * shade).min(255.0);
            let mut cb = (rgb[2] as f32 * shade).min(255.0);

            cr = cr * (1.0 - gloss) + 255.0 * gloss;
            cg = cg * (1.0 - gloss) + 255.0 * gloss;
            cb = cb * (1.0 - gloss) + 255.0 * gloss;

            // Stylized white microphone silhouette inside the orb (capsule + cradle + stem + base)
            let mx = dx / scale;
            let my = dy / scale;
            let cap_y = my.clamp(-10.5, -1.5);
            let cap_d = ((mx * mx) + (my - cap_y) * (my - cap_y)).sqrt() - 5.2;
            // U-cradle arc around bottom of capsule
            let arc_d = if my >= -3.0 {
                let d_arc = ((mx * mx + (my + 2.5) * (my + 2.5)).sqrt() - 9.2).abs() - 1.5;
                if my > -3.0 { d_arc } else { 99.0 }
            } else {
                99.0
            };
            // Vertical stem
            let stem_d = if (6.0..=12.8).contains(&my) { mx.abs() - 1.55 } else { 99.0 };
            // Horizontal base foot
            let base_d = if (11.8..=14.5).contains(&my) { (mx.abs() - 6.2).max(0.0) } else { 99.0 };
            let mic_d = cap_d.min(arc_d).min(stem_d).min(base_d);
            let mic_a = (0.8 - mic_d / (1.15 / scale.max(0.5))).clamp(0.0, 1.0) * 0.94;
            // Subtle drop shadow directly below silhouette
            let sh_cap_y = (my - 1.4).clamp(-10.5, -1.5);
            let sh_d = ((mx * mx) + ((my - 1.4) - sh_cap_y) * ((my - 1.4) - sh_cap_y)).sqrt() - 5.4;
            let sh_a = (0.8 - sh_d).clamp(0.0, 1.0) * 0.28 * (1.0 - mic_a);
            cr = cr * (1.0 - sh_a) + 12.0 * sh_a;
            cg = cg * (1.0 - sh_a) + 26.0 * sh_a;
            cb = cb * (1.0 - sh_a) + 44.0 * sh_a;

            cr = cr * (1.0 - mic_a) + 252.0 * mic_a;
            cg = cg * (1.0 - mic_a) + 254.0 * mic_a;
            cb = cb * (1.0 - mic_a) + 255.0 * mic_a;

            // Metallic silver-blue bezel with subtle vertical sheen
            let b_sheen = 1.0 - ((dy + r_outer) / (2.0 * r_outer)).clamp(0.0, 1.0) * 0.16;
            let br = (48.0 * (1.0 - bezel_a) + (226.0 * b_sheen) * bezel_a).clamp(0.0, 255.0);
            let bg = (70.0 * (1.0 - bezel_a) + (238.0 * b_sheen) * bezel_a).clamp(0.0, 255.0);
            let bb = (98.0 * (1.0 - bezel_a) + (250.0 * b_sheen) * bezel_a).clamp(0.0, 255.0);

            let fr = (br * (1.0 - orb_a) + cr * orb_a).clamp(0.0, 255.0);
            let fg = (bg * (1.0 - orb_a) + cg * orb_a).clamp(0.0, 255.0);
            let fb = (bb * (1.0 - orb_a) + cb * orb_a).clamp(0.0, 255.0);

            rgba[idx] = fr as u8;
            rgba[idx + 1] = fg as u8;
            rgba[idx + 2] = fb as u8;
            rgba[idx + 3] = (outer_a * 255.0).round() as u8;
        }
    }
    rgba
}

#[cfg(windows)]
mod imp {
    use super::*;
    use crate::settings::{is_mouse_vk, is_standalone_mod_vk};
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::{null, null_mut};
    use std::sync::atomic::{AtomicBool, AtomicI8, AtomicIsize, AtomicU16, AtomicU32, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};
    use windows_sys::core::GUID;
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, GlobalFree, ERROR_ALREADY_EXISTS, HANDLE, HWND, LPARAM, LRESULT, POINT, WPARAM,
    };
    use windows_sys::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL, COINIT_APARTMENTTHREADED,
        COINIT_MULTITHREADED,
    };
    use windows_sys::Win32::Graphics::Dwm::{
        DwmEnableBlurBehindWindow, DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE,
        DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DWM_BB_BLURREGION, DWM_BB_ENABLE, DWM_BLURBEHIND,
    };
    use windows_sys::Win32::Graphics::Gdi::{
        CreateBitmap, CreateDIBSection, CreateRectRgn, DeleteObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
        DIB_RGB_COLORS, HBITMAP,
    };
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData, COPYDATASTRUCT,
    };
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
    use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE};
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY,
        HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_DWORD, REG_EXPAND_SZ, REG_OPTION_NON_VOLATILE, REG_SZ,
    };
    use windows_sys::Win32::System::Threading::{
        CreateEventW, CreateMutexW, GetCurrentProcessId, GetCurrentThread, GetCurrentThreadId, OpenProcess, SetEvent,
        SetThreadPriority, WaitForMultipleObjects, WaitForSingleObject, PROCESS_SYNCHRONIZE,
        THREAD_PRIORITY_TIME_CRITICAL,
    };
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, RegisterHotKey, UnregisterHotKey, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN,
        VK_CONTROL, VK_ESCAPE, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU, VK_RCONTROL, VK_RMENU, VK_RSHIFT,
        VK_RWIN, VK_SHIFT,
    };
    use windows_sys::Win32::UI::Input::{
        GetRawInputData, RegisterRawInputDevices, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER, RIDEV_INPUTSINK,
        RIDEV_REMOVE, RID_INPUT, RIM_TYPEKEYBOARD, RIM_TYPEMOUSE,
    };
    use windows_sys::Win32::UI::Shell::{
        ShellExecuteW, Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIIF_WARNING, NIM_ADD,
        NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        AllowSetForegroundWindow, AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW,
        DestroyIcon, DestroyMenu, DestroyWindow, DispatchMessageW, EnumWindows, FindWindowW, GetCursorPos,
        GetMessageW, GetSystemMetrics, GetWindowLongW, GetWindowTextW, GetWindowThreadProcessId, IsWindow,
        IsWindowVisible, KillTimer, MessageBoxW, PostMessageW, PostQuitMessage, RegisterClassW,
        RegisterWindowMessageW, SendMessageTimeoutW, SetForegroundWindow, SetTimer, SetWindowLongW, SetWindowPos,
        TrackPopupMenu, TranslateMessage, GWL_EXSTYLE, HICON, ICONINFO, MB_ICONERROR, MB_OK, MF_CHECKED, MF_POPUP,
        MF_SEPARATOR, MF_STRING, MF_UNCHECKED, MSG, SMTO_ABORTIFHUNG, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
        SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
        SWP_NOZORDER, SW_SHOWNORMAL, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RETURNCMD, WM_APP, WM_COPYDATA, WM_DESTROY,
        WM_HOTKEY, WM_INPUT, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_MBUTTONUP, WM_POWERBROADCAST, WM_RBUTTONUP, WM_TIMER,
        WNDCLASSW, WS_EX_LAYERED, WS_EX_TRANSPARENT,
    };

    #[link(name = "kernel32")]
    extern "system" {
        fn AttachConsole(dwProcessId: u32) -> i32;
    }

    const ATTACH_PARENT_PROCESS: u32 = u32::MAX;

    /// Attach to the parent console (if any) so CLI diagnostics print cleanly in `windows_subsystem = "windows"` builds.
    pub fn attach_parent_console() {
        unsafe {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }

    /// Show a native Windows error dialog (useful in `windows_subsystem = "windows"` release builds).
    pub fn show_error_dialog(title: &str, body: &str) {
        let t = wide(title);
        let b = wide(body);
        unsafe {
            let _ = MessageBoxW(null_mut(), b.as_ptr(), t.as_ptr(), MB_OK | MB_ICONERROR);
        }
    }

    /// Check whether a saved window top-left position `(x, y)` with size `(w, h)` overlaps the
    /// current Windows virtual desktop (guards against disconnected monitors).
    pub fn is_window_pos_visible(x: f32, y: f32, w: f32, h: f32) -> bool {
        if !x.is_finite() || !y.is_finite() || !w.is_finite() || !h.is_finite() {
            return false;
        }
        unsafe {
            let vx = GetSystemMetrics(SM_XVIRTUALSCREEN) as f32;
            let vy = GetSystemMetrics(SM_YVIRTUALSCREEN) as f32;
            let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN) as f32;
            let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN) as f32;
            if vw <= 0.0 || vh <= 0.0 {
                return x > -4000.0 && x < 7000.0 && y > -4000.0 && y < 4000.0;
            }
            let min_visible = 60.0f32;
            let right = vx + vw;
            let bottom = vy + vh;
            (x + w.max(200.0)) >= (vx + min_visible)
                && x <= (right - min_visible)
                && y >= (vy - 24.0)
                && y <= (bottom - min_visible)
        }
    }

    /// Primary monitor desktop work area (`[left, top, right, bottom]` in physical/logical px,
    /// excluding the Windows taskbar) for snapping corner-anchored OSD overlays cleanly.
    pub fn primary_work_area() -> [f32; 4] {
        use windows_sys::Win32::Foundation::RECT;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            SystemParametersInfoW, SM_CXSCREEN, SM_CYSCREEN, SPI_GETWORKAREA,
        };
        unsafe {
            let mut rc = RECT { left: 0, top: 0, right: 0, bottom: 0 };
            if SystemParametersInfoW(SPI_GETWORKAREA, 0, (&mut rc as *mut RECT).cast(), 0) != 0
                && rc.right > rc.left
                && rc.bottom > rc.top
            {
                return [rc.left as f32, rc.top as f32, rc.right as f32, rc.bottom as f32];
            }
            let w = GetSystemMetrics(SM_CXSCREEN).max(1024) as f32;
            let h = GetSystemMetrics(SM_CYSCREEN).max(768) as f32;
            [0.0, 0.0, w, h]
        }
    }

    const TRAY_CLASS_NAME: &str = "MicFilterTrayWndClass";
    const INSTANCE_MUTEX_NAME: &str = "Local\\MicFilter_SingleInstance_Mutex";

    const WM_TRAY: u32 = WM_APP + 1;
    const WM_SYNC: u32 = WM_APP + 2;
    const WM_STOP: u32 = WM_APP + 3;
    const WM_WAKE: u32 = WM_APP + 4;
    const WM_BALLOON: u32 = WM_APP + 5;
    const WM_DEV_NOTIFY: u32 = WM_APP + 6;
    const WM_DEVICECHANGE: u32 = 0x0219;
    const PBT_APMRESUMESUSPEND: usize = 0x0007;
    const PBT_APMRESUMEAUTOMATIC: usize = 0x0012;
    const COPYDATA_CLI_MAGIC: usize = 0x4D49_4346; // "MICF"
    static WM_TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

    const HK_MUTE: i32 = 1;
    const HK_BYPASS: i32 = 2;
    const HK_PRESET_NEXT: i32 = 3;
    const HK_PRESET_PREV: i32 = 4;
    const TIMER_PTT: usize = 1;
    const TIMER_DEV_DEBOUNCE: usize = 2;

    const CMD_SHOW: u32 = 1001;
    const CMD_MUTE: u32 = 1002;
    const CMD_BYPASS: u32 = 1003;
    const CMD_MONITOR: u32 = 1004;
    const CMD_QUIT: u32 = 1005;
    const CMD_ANTI_AGC: u32 = 1006;
    const CMD_RESTART_ENGINE: u32 = 1007;
    const CMD_PRESET_BASE: u32 = 2000;

    const CF_UNICODETEXT: u32 = 13;

    // -----------------------------------------------------------------------
    // Real-Time Audio Thread Priority (MMCSS "Pro Audio"), FTZ/DAZ & WinEvent
    // -----------------------------------------------------------------------
    type AvSetMmThreadCharacteristicsWFn = unsafe extern "system" fn(*const u16, *mut u32) -> HANDLE;
    type AvSetMmThreadPriorityFn = unsafe extern "system" fn(HANDLE, i32) -> i32;
    type AvRevertMmThreadCharacteristicsFn = unsafe extern "system" fn(HANDLE) -> i32;

    struct AvrtApi {
        set_chars: AvSetMmThreadCharacteristicsWFn,
        set_prio: Option<AvSetMmThreadPriorityFn>,
        revert: AvRevertMmThreadCharacteristicsFn,
    }

    static AVRT_API: std::sync::OnceLock<Option<AvrtApi>> = std::sync::OnceLock::new();

    fn avrt_api() -> Option<&'static AvrtApi> {
        AVRT_API
            .get_or_init(|| unsafe {
                let dll = wide("avrt.dll");
                let hmod = LoadLibraryW(dll.as_ptr());
                if hmod.is_null() {
                    return None;
                }
                let p_set = GetProcAddress(hmod, c"AvSetMmThreadCharacteristicsW".as_ptr().cast())?;
                let p_rev = GetProcAddress(hmod, c"AvRevertMmThreadCharacteristics".as_ptr().cast())?;
                let p_prio = GetProcAddress(hmod, c"AvSetMmThreadPriority".as_ptr().cast());
                Some(AvrtApi {
                    set_chars: std::mem::transmute::<unsafe extern "system" fn() -> isize, AvSetMmThreadCharacteristicsWFn>(p_set),
                    set_prio: p_prio.map(|f| {
                        std::mem::transmute::<unsafe extern "system" fn() -> isize, AvSetMmThreadPriorityFn>(f)
                    }),
                    revert: std::mem::transmute::<unsafe extern "system" fn() -> isize, AvRevertMmThreadCharacteristicsFn>(p_rev),
                })
            })
            .as_ref()
    }

    thread_local! {
        static MMCSS_REGISTERED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    /// RAII guard keeping an audio thread registered with Windows MMCSS `"Pro Audio"`.
    pub struct AudioThreadGuard {
        avrt_handle: HANDLE,
        owner_tid: u32,
    }

    // SAFETY: `avrt_handle` is only reverted on `Drop` when the calling thread matches `owner_tid`
    // (cpal moves stream callbacks onto the audio worker thread where they are also dropped).
    unsafe impl Send for AudioThreadGuard {}

    impl Drop for AudioThreadGuard {
        fn drop(&mut self) {
            if !self.avrt_handle.is_null() {
                unsafe {
                    if GetCurrentThreadId() == self.owner_tid {
                        if let Some(api) = avrt_api() {
                            (api.revert)(self.avrt_handle);
                        }
                        MMCSS_REGISTERED.with(|f| f.set(false));
                    }
                }
            }
        }
    }

    /// Promote the calling thread to real-time audio scheduling via Windows MMCSS `"Pro Audio"`
    /// (`AVRT_PRIORITY_CRITICAL`), falling back to `THREAD_PRIORITY_TIME_CRITICAL`.
    /// Idempotent per thread so nested audio callbacks never double-register with MMCSS.
    pub fn boost_audio_thread_priority() -> AudioThreadGuard {
        unsafe {
            let tid = GetCurrentThreadId();
            if MMCSS_REGISTERED.with(|f| f.get()) {
                return AudioThreadGuard { avrt_handle: null_mut(), owner_tid: tid };
            }
            if let Some(api) = avrt_api() {
                let task = wide("Pro Audio");
                let mut task_idx = 0u32;
                let h = (api.set_chars)(task.as_ptr(), &mut task_idx);
                if !h.is_null() {
                    if let Some(set_prio) = api.set_prio {
                        // AVRT_PRIORITY_CRITICAL = 2
                        let _ = set_prio(h, 2);
                    }
                    MMCSS_REGISTERED.with(|f| f.set(true));
                    return AudioThreadGuard { avrt_handle: h, owner_tid: tid };
                }
            }
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
            AudioThreadGuard { avrt_handle: null_mut(), owner_tid: tid }
        }
    }

    /// Enable x86_64 MXCSR Flush-To-Zero (FTZ) and Denormals-Are-Zero (DAZ) on the current
    /// audio thread so neural denoisers, FFTs, and recursive IIR filters never suffer subnormal stalls.
    pub fn enable_denormals_ftz_daz() {
        #[cfg(target_arch = "x86_64")]
        unsafe {
            let mut csr: u32 = 0;
            core::arch::asm!("stmxcsr [{}]", in(reg) &mut csr, options(nostack, preserves_flags));
            csr |= 0x8040;
            core::arch::asm!("ldmxcsr [{}]", in(reg) &csr, options(nostack, preserves_flags));
        }
    }

    /// Lightweight auto-reset Windows event for lock-free audio capture -> DSP thread wakeup.
    pub struct WinEvent(HANDLE);

    // SAFETY: Win32 Event handles are thread-safe for concurrent SetEvent / WaitForSingleObject.
    unsafe impl Send for WinEvent {}
    unsafe impl Sync for WinEvent {}

    impl WinEvent {
        pub fn new() -> Option<Self> {
            unsafe {
                let h = CreateEventW(null(), 0, 0, null());
                if h.is_null() { None } else { Some(Self(h)) }
            }
        }
        #[inline]
        pub fn signal(&self) {
            unsafe {
                let _ = SetEvent(self.0);
            }
        }
        #[inline]
        pub fn wait_ms(&self, ms: u32) {
            unsafe {
                let _ = WaitForSingleObject(self.0, ms);
            }
        }
    }

    impl Drop for WinEvent {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // Single-Instance Guard + Self-Update Handoff Helpers
    // -----------------------------------------------------------------------
    static INSTANCE_MUTEX: AtomicIsize = AtomicIsize::new(0);

    pub struct SingleInstanceGuard;

    impl Drop for SingleInstanceGuard {
        fn drop(&mut self) {
            release_single_instance();
        }
    }

    /// Explicitly release the single-instance mutex (used right before relaunching an updated binary).
    pub fn release_single_instance() {
        let h = INSTANCE_MUTEX.swap(0, Ordering::AcqRel) as HANDLE;
        if !h.is_null() {
            unsafe {
                CloseHandle(h);
            }
        }
    }

    /// Wait up to `timeout_ms` for an exiting parent PID to finish (used by a freshly updated binary).
    pub fn wait_for_pid_exit(pid: u32, timeout_ms: u32) {
        if pid == 0 || pid == unsafe { GetCurrentProcessId() } {
            return;
        }
        unsafe {
            let h = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
            if !h.is_null() {
                WaitForSingleObject(h, timeout_ms);
                CloseHandle(h);
            }
        }
    }

    /// Open an HTTPS URL in the user's default Windows browser.
    pub fn open_url(url: &str) {
        if !url.starts_with("https://") {
            return;
        }
        unsafe {
            let verb = wide("open");
            let target = wide(url);
            ShellExecuteW(null_mut(), verb.as_ptr(), target.as_ptr(), null(), null(), SW_SHOWNORMAL);
        }
    }

    /// Create `path` if needed and open it directly in Windows File Explorer.
    pub fn open_folder(path: &std::path::Path) {
        let _ = std::fs::create_dir_all(path);
        let Some(s) = path.to_str() else {
            return;
        };
        unsafe {
            let verb = wide("open");
            let target = wide(s);
            ShellExecuteW(null_mut(), verb.as_ptr(), target.as_ptr(), null(), null(), SW_SHOWNORMAL);
        }
    }

    /// Open Windows Sound Settings (`ms-settings:sound`).
    pub fn open_windows_sound_settings() {
        unsafe {
            let verb = wide("open");
            let target = wide("ms-settings:sound");
            ShellExecuteW(null_mut(), verb.as_ptr(), target.as_ptr(), null(), null(), SW_SHOWNORMAL);
        }
    }

    /// Open classic Windows Sound Control Panel (`mmsys.cpl`, Recording/Playback sample rates & enhancements).
    pub fn open_classic_sound_panel() {
        unsafe {
            let verb = wide("open");
            let target = wide("mmsys.cpl");
            ShellExecuteW(null_mut(), verb.as_ptr(), target.as_ptr(), null(), null(), SW_SHOWNORMAL);
        }
    }

    /// Scan active Windows processes for VoIP / streaming / competing audio DSP apps (used by Audio Diagnostics).
    pub fn detect_running_audio_apps() -> Vec<&'static str> {
        let mut found: Vec<&'static str> = Vec::new();
        let mut add = |label: &'static str| {
            if !found.contains(&label) {
                found.push(label);
            }
        };
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snap.is_null() || snap as isize == -1 {
                return found;
            }
            let mut pe: PROCESSENTRY32W = std::mem::zeroed();
            pe.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
            if Process32FirstW(snap, &mut pe) != 0 {
                loop {
                    let len = pe.szExeFile.iter().position(|&c| c == 0).unwrap_or(pe.szExeFile.len());
                    let name = String::from_utf16_lossy(&pe.szExeFile[..len]).to_ascii_lowercase();
                    match name.as_str() {
                        "discord.exe" | "discordptb.exe" | "discordcanary.exe" => add("Discord"),
                        "obs64.exe" | "obs32.exe" => add("OBS Studio"),
                        "zoom.exe" => add("Zoom"),
                        "ms-teams.exe" | "teams.exe" => add("Microsoft Teams"),
                        "nvidia broadcast.exe" => add("NVIDIA Broadcast"),
                        "voicemeeter.exe" | "voicemeeterpro.exe" | "voicemeeter8.exe" | "voicemeeter8x64.exe" => {
                            add("VoiceMeeter")
                        }
                        "steelseriessonar.exe" | "sonar.exe" => add("SteelSeries Sonar"),
                        "krisp.exe" => add("Krisp"),
                        "wavelink.exe" => add("Elgato Wave Link"),
                        _ => {}
                    }
                    if Process32NextW(snap, &mut pe) == 0 {
                        break;
                    }
                }
            }
            CloseHandle(snap);
        }
        found
    }

    /// Return a sorted, deduplicated list of unique lowercase `.exe` filenames of currently
    /// running Windows processes (used for per-app automatic profile switching).
    #[allow(dead_code)]
    pub fn detect_running_exe_names() -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snap.is_null() || snap as isize == -1 {
                return names;
            }
            let mut pe: PROCESSENTRY32W = std::mem::zeroed();
            pe.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
            if Process32FirstW(snap, &mut pe) != 0 {
                loop {
                    let len = pe.szExeFile.iter().position(|&c| c == 0).unwrap_or(pe.szExeFile.len());
                    if len > 0 {
                        let name = String::from_utf16_lossy(&pe.szExeFile[..len]).to_ascii_lowercase();
                        if !name.is_empty() {
                            names.push(name);
                        }
                    }
                    if Process32NextW(snap, &mut pe) == 0 {
                        break;
                    }
                }
            }
            CloseHandle(snap);
        }
        names.sort_unstable();
        names.dedup();
        names
    }

    const RUN_SUBKEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
    const RUN_VALUE: &str = "MicFilter";

    unsafe fn read_run_registry_value() -> Option<(String, u32)> {
        let subkey = wide(RUN_SUBKEY);
        let mut key: HKEY = null_mut();
        if RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_READ, &mut key) != 0 {
            return None;
        }
        let val = wide(RUN_VALUE);
        let mut ty = 0u32;
        let mut byte_len = 0u32;
        let status = RegQueryValueExW(key, val.as_ptr(), null(), &mut ty, null_mut(), &mut byte_len);
        if status != 0 || (ty != REG_SZ && ty != REG_EXPAND_SZ) || !(2..=8192).contains(&byte_len) {
            RegCloseKey(key);
            return None;
        }
        let mut buf = vec![0u16; (byte_len as usize).div_ceil(2)];
        let mut read_len = (buf.len() * std::mem::size_of::<u16>()) as u32;
        let status2 = RegQueryValueExW(key, val.as_ptr(), null(), &mut ty, buf.as_mut_ptr().cast(), &mut read_len);
        RegCloseKey(key);
        if status2 != 0 {
            return None;
        }
        let units = (read_len as usize / 2).min(buf.len());
        let nul_pos = buf[..units].iter().position(|&c| c == 0).unwrap_or(units);
        Some((String::from_utf16_lossy(&buf[..nul_pos]), ty))
    }

    fn current_exe_normalized() -> Option<String> {
        let exe = std::env::current_exe().ok()?;
        let s = exe.to_string_lossy();
        let norm = normalize_exe_path(&s);
        if norm.is_empty() { None } else { Some(norm) }
    }

    /// Check whether Mic Filter is registered to launch automatically at Windows login (HKCU Run)
    /// AND points to the currently running executable path.
    pub fn get_start_with_windows() -> bool {
        let Some((reg_val, _ty)) = (unsafe { read_run_registry_value() }) else {
            return false;
        };
        let reg_norm = normalize_exe_path(&reg_val);
        if reg_norm.is_empty() {
            return false;
        }
        match current_exe_normalized() {
            Some(cur) => reg_norm == cur,
            None => true,
        }
    }

    /// If `HKCU\...\Run\MicFilter` exists and points to a missing/moved executable path,
    /// rewrite it to the current executable path and return `true`. Never hijacks an intact
    /// existing installation, never clobbers `REG_EXPAND_SZ` with `%`, and never registers
    /// temporary/fallback/staging/backup binaries.
    #[allow(dead_code)]
    pub fn heal_start_with_windows_path() -> bool {
        let Some((reg_val, ty)) = (unsafe { read_run_registry_value() }) else {
            return false;
        };
        let Ok(cur_exe) = std::env::current_exe() else {
            return false;
        };
        let reg_norm = normalize_exe_path(&reg_val);
        let reg_exe_exists = !reg_norm.is_empty() && std::path::Path::new(&reg_norm).is_file();
        let fallback_dir = crate::updater::fallback_updates_dir();
        let temp_dir = std::env::temp_dir();
        if !should_heal_run_entry(&reg_val, ty == REG_EXPAND_SZ, reg_exe_exists, &cur_exe, &fallback_dir, &temp_dir) {
            return false;
        }
        set_start_with_windows(true).is_ok()
    }

    /// Enable or disable automatic launch at Windows login under `HKCU\...\Run` (no admin/UAC required).
    pub fn set_start_with_windows(enable: bool) -> Result<(), String> {
        unsafe {
            let subkey = wide(RUN_SUBKEY);
            let val = wide(RUN_VALUE);
            let mut key: HKEY = null_mut();
            if enable {
                let exe = std::env::current_exe().map_err(|e| format!("Could not locate executable: {e}"))?;
                let mut wide_path: Vec<u16> = exe.as_os_str().encode_wide().collect();
                // Strip verbatim prefix `\\?\` if present so Run key stays clean.
                if wide_path.starts_with(&[b'\\' as u16, b'\\' as u16, b'?' as u16, b'\\' as u16]) {
                    wide_path.drain(..4);
                }
                let mut data: Vec<u16> = Vec::with_capacity(wide_path.len() + 3);
                data.push(b'"' as u16);
                data.extend_from_slice(&wide_path);
                data.push(b'"' as u16);
                data.push(0);
                let byte_len = (data.len() * std::mem::size_of::<u16>()) as u32;
                let st = RegCreateKeyExW(
                    HKEY_CURRENT_USER,
                    subkey.as_ptr(),
                    0,
                    null(),
                    REG_OPTION_NON_VOLATILE,
                    KEY_SET_VALUE,
                    null(),
                    &mut key,
                    null_mut(),
                );
                if st != 0 {
                    return Err(format!("Could not open Windows startup registry key (err {st})."));
                }
                let wr = RegSetValueExW(key, val.as_ptr(), 0, REG_SZ, data.as_ptr().cast(), byte_len);
                RegCloseKey(key);
                if wr != 0 {
                    return Err(format!("Could not save startup entry (err {wr})."));
                }
            } else {
                let st = RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_SET_VALUE, &mut key);
                if st != 0 {
                    return Ok(());
                }
                let del = RegDeleteValueW(key, val.as_ptr());
                RegCloseKey(key);
                // ERROR_FILE_NOT_FOUND (2) is fine — already removed
                if del != 0 && del != 2 {
                    return Err(format!("Could not remove startup entry (err {del})."));
                }
            }
            Ok(())
        }
    }

    /// Acquire the named mutex so only one instance of Mic Filter runs at a time.
    /// If another instance is already running, wakes it (even from the system tray) and returns `None`.
    pub fn acquire_single_instance() -> Option<SingleInstanceGuard> {
        unsafe {
            let name = wide(INSTANCE_MUTEX_NAME);
            let h = CreateMutexW(null(), 0, name.as_ptr());
            if h.is_null() {
                // Fail-open if the OS refuses mutex creation.
                return Some(SingleInstanceGuard);
            }
            if GetLastError() == ERROR_ALREADY_EXISTS {
                CloseHandle(h);
                let cls = wide(TRAY_CLASS_NAME);
                let existing = FindWindowW(cls.as_ptr(), null());
                if !existing.is_null() {
                    let mut pid = 0u32;
                    GetWindowThreadProcessId(existing, &mut pid);
                    if pid != 0 {
                        AllowSetForegroundWindow(pid);
                    }
                    PostMessageW(existing, WM_WAKE, 0, 0);
                }
                return None;
            }
            let prev = INSTANCE_MUTEX.swap(h as isize, Ordering::AcqRel) as HANDLE;
            if !prev.is_null() && prev != h {
                CloseHandle(prev);
            }
            Some(SingleInstanceGuard)
        }
    }

    /// Forward a CLI control command (e.g. `"--toggle-mute"`, `"--preset Broadcast Warm"`) to an
    /// already-running Mic Filter instance over `WM_COPYDATA`. Returns `true` if acknowledged.
    #[allow(dead_code)]
    pub fn send_cli_to_running_instance(cmd: &str) -> bool {
        let trimmed = cmd.trim();
        if trimmed.is_empty() || trimmed.len() > 4096 {
            return false;
        }
        unsafe {
            let cls = wide(TRAY_CLASS_NAME);
            let existing = FindWindowW(cls.as_ptr(), null());
            if existing.is_null() {
                return false;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(existing, &mut pid);
            if pid != 0 {
                AllowSetForegroundWindow(pid);
            }
            let bytes = trimmed.as_bytes();
            let cds = COPYDATASTRUCT {
                dwData: COPYDATA_CLI_MAGIC,
                cbData: bytes.len() as u32,
                lpData: bytes.as_ptr() as *mut std::ffi::c_void,
            };
            let mut result: usize = 0;
            let ok = SendMessageTimeoutW(
                existing,
                WM_COPYDATA,
                0,
                &cds as *const COPYDATASTRUCT as LPARAM,
                SMTO_ABORTIFHUNG,
                2000,
                &mut result,
            );
            ok != 0 && result != 0
        }
    }

    unsafe fn read_hkcu_dword(subkey: &str, value_name: &str) -> Option<u32> {
        let sk = wide(subkey);
        let vn = wide(value_name);
        let mut hkey: HKEY = null_mut();
        if RegOpenKeyExW(HKEY_CURRENT_USER, sk.as_ptr(), 0, KEY_READ, &mut hkey) != 0 {
            return None;
        }
        let mut ty: u32 = 0;
        let mut data: u32 = 0;
        let mut cb: u32 = std::mem::size_of::<u32>() as u32;
        let rc = RegQueryValueExW(
            hkey,
            vn.as_ptr(),
            null_mut(),
            &mut ty,
            (&mut data as *mut u32).cast(),
            &mut cb,
        );
        RegCloseKey(hkey);
        if rc == 0 && ty == REG_DWORD { Some(data) } else { None }
    }

    /// Query Windows Dark Mode preference (`AppsUseLightTheme == 0` -> `true`) and the DWM
    /// system accent color (`HKCU\Software\Microsoft\Windows\DWM\AccentColor`, `0xAABBGGRR` -> `[r, g, b]`).
    #[allow(dead_code)]
    pub fn get_windows_theme_and_accent() -> (bool, Option<[u8; 3]>) {
        unsafe {
            let dark_mode = read_hkcu_dword(
                "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize",
                "AppsUseLightTheme",
            )
            .is_some_and(|v| v == 0);
            let accent = read_hkcu_dword("Software\\Microsoft\\Windows\\DWM", "AccentColor")
                .map(parse_dwm_accent_abgr);
            (dark_mode, accent)
        }
    }

    // -----------------------------------------------------------------------
    // Win32 Clipboard Helpers (zero external crates)
    // -----------------------------------------------------------------------
    pub fn clipboard_set_text(text: &str) -> Result<(), String> {
        unsafe {
            let w = wide(text);
            let bytes = w.len() * std::mem::size_of::<u16>();
            let hmem = GlobalAlloc(GMEM_MOVEABLE, bytes);
            if hmem.is_null() {
                return Err("Could not allocate clipboard buffer.".into());
            }
            let ptr = GlobalLock(hmem) as *mut u16;
            if ptr.is_null() {
                GlobalFree(hmem);
                return Err("Could not lock clipboard buffer.".into());
            }
            std::ptr::copy_nonoverlapping(w.as_ptr(), ptr, w.len());
            GlobalUnlock(hmem);

            let owner = find_main_hwnd();
            if OpenClipboard(owner) == 0 {
                GlobalFree(hmem);
                return Err("Could not open Windows clipboard.".into());
            }
            if EmptyClipboard() == 0 {
                GlobalFree(hmem);
                CloseClipboard();
                return Err("Could not clear Windows clipboard.".into());
            }
            if SetClipboardData(CF_UNICODETEXT, hmem).is_null() {
                GlobalFree(hmem);
                CloseClipboard();
                return Err("Could not write text to clipboard.".into());
            }
            // Ownership of hmem transfers to the OS after SetClipboardData succeeds.
            CloseClipboard();
            Ok(())
        }
    }

    pub fn clipboard_get_text() -> Option<String> {
        unsafe {
            if OpenClipboard(null_mut()) == 0 {
                return None;
            }
            let hmem = GetClipboardData(CF_UNICODETEXT);
            if hmem.is_null() {
                CloseClipboard();
                return None;
            }
            let max_units = (GlobalSize(hmem) / std::mem::size_of::<u16>()).min(65_536);
            if max_units == 0 {
                CloseClipboard();
                return None;
            }
            let ptr = GlobalLock(hmem) as *const u16;
            if ptr.is_null() {
                CloseClipboard();
                return None;
            }
            // Scan up to the actual HGLOBAL allocation size (capped at 64K UTF-16 code units).
            let mut len = 0usize;
            while len < max_units && *ptr.add(len) != 0 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(ptr, len);
            let text = String::from_utf16_lossy(slice);
            GlobalUnlock(hmem);
            CloseClipboard();
            Some(text)
        }
    }

    // -----------------------------------------------------------------------
    // Core Audio IMMNotificationClient (Zero-Polling Endpoint Notifications)
    // -----------------------------------------------------------------------
    const IID_IUNKNOWN: GUID = GUID::from_u128(0x00000000_0000_0000_c000_000000000046);
    const IID_IMM_NOTIFICATION_CLIENT: GUID = GUID::from_u128(0x7991eec9_7e89_4d85_8390_6c703cec60c0);
    const E_NOINTERFACE: i32 = -2_147_467_262; // 0x80004002
    const E_POINTER: i32 = -2_147_467_261; // 0x80004003

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct PropertyKey {
        fmtid: GUID,
        pid: u32,
    }

    #[repr(C)]
    struct ImmNotificationClientVtbl {
        query_interface:
            unsafe extern "system" fn(*mut DeviceNotifyClient, *const GUID, *mut *mut std::ffi::c_void) -> i32,
        add_ref: unsafe extern "system" fn(*mut DeviceNotifyClient) -> u32,
        release: unsafe extern "system" fn(*mut DeviceNotifyClient) -> u32,
        on_device_state_changed: unsafe extern "system" fn(*mut DeviceNotifyClient, *const u16, u32) -> i32,
        on_device_added: unsafe extern "system" fn(*mut DeviceNotifyClient, *const u16) -> i32,
        on_device_removed: unsafe extern "system" fn(*mut DeviceNotifyClient, *const u16) -> i32,
        on_default_device_changed: unsafe extern "system" fn(*mut DeviceNotifyClient, u32, u32, *const u16) -> i32,
        on_property_value_changed: unsafe extern "system" fn(*mut DeviceNotifyClient, *const u16, PropertyKey) -> i32,
    }

    #[repr(C)]
    struct DeviceNotifyClient {
        vtbl: *const ImmNotificationClientVtbl,
        ref_count: AtomicU32,
        hwnd: AtomicIsize,
    }

    static IMM_NOTIFY_VTBL: ImmNotificationClientVtbl = ImmNotificationClientVtbl {
        query_interface: dev_notify_qi,
        add_ref: dev_notify_add_ref,
        release: dev_notify_release,
        on_device_state_changed: dev_notify_state_changed,
        on_device_added: dev_notify_added,
        on_device_removed: dev_notify_removed,
        on_default_device_changed: dev_notify_default_changed,
        on_property_value_changed: dev_notify_prop_changed,
    };

    unsafe extern "system" fn dev_notify_qi(
        this: *mut DeviceNotifyClient,
        riid: *const GUID,
        ppv: *mut *mut std::ffi::c_void,
    ) -> i32 {
        if ppv.is_null() {
            return E_POINTER;
        }
        *ppv = null_mut();
        if this.is_null() || riid.is_null() {
            return E_NOINTERFACE;
        }
        if guid_eq(&*riid, &IID_IUNKNOWN) || guid_eq(&*riid, &IID_IMM_NOTIFICATION_CLIENT) {
            dev_notify_add_ref(this);
            *ppv = this.cast();
            0
        } else {
            E_NOINTERFACE
        }
    }

    unsafe extern "system" fn dev_notify_add_ref(this: *mut DeviceNotifyClient) -> u32 {
        if this.is_null() {
            return 0;
        }
        (*this).ref_count.fetch_add(1, Ordering::Relaxed) + 1
    }

    unsafe extern "system" fn dev_notify_release(this: *mut DeviceNotifyClient) -> u32 {
        if this.is_null() {
            return 0;
        }
        let prev = (*this).ref_count.fetch_sub(1, Ordering::AcqRel);
        if prev == 1 {
            drop(Box::from_raw(this));
            0
        } else {
            prev.saturating_sub(1)
        }
    }

    #[inline]
    unsafe fn dev_notify_ping(this: *mut DeviceNotifyClient) -> i32 {
        if !this.is_null() {
            let h = (*this).hwnd.load(Ordering::Acquire);
            if h != 0 {
                PostMessageW(h as HWND, WM_DEV_NOTIFY, 0, 0);
            }
        }
        0
    }

    unsafe extern "system" fn dev_notify_state_changed(
        this: *mut DeviceNotifyClient,
        _dev_id: *const u16,
        _new_state: u32,
    ) -> i32 {
        dev_notify_ping(this)
    }

    unsafe extern "system" fn dev_notify_added(this: *mut DeviceNotifyClient, _dev_id: *const u16) -> i32 {
        dev_notify_ping(this)
    }

    unsafe extern "system" fn dev_notify_removed(this: *mut DeviceNotifyClient, _dev_id: *const u16) -> i32 {
        dev_notify_ping(this)
    }

    unsafe extern "system" fn dev_notify_default_changed(
        this: *mut DeviceNotifyClient,
        _flow: u32,
        _role: u32,
        _dev_id: *const u16,
    ) -> i32 {
        dev_notify_ping(this)
    }

    const PKEY_DEVICE_FRIENDLY_NAME_FMTID: GUID = GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0);
    const PKEY_DEVICE_IFACE_FRIENDLY_NAME_FMTID: GUID = GUID::from_u128(0x026e516e_b814_414b_83cd_856d6fef4822);
    const PKEY_AUDIO_ENGINE_DEVICE_FORMAT_FMTID: GUID = GUID::from_u128(0xf19f064d_082c_4e27_bc73_6882a1bb8e4c);

    unsafe extern "system" fn dev_notify_prop_changed(
        this: *mut DeviceNotifyClient,
        _dev_id: *const u16,
        key: PropertyKey,
    ) -> i32 {
        // Ignore noisy unrelated endpoint property mutations (volume/metering/session tags);
        // only wake device refresh when a friendly name or audio mix format actually changes.
        let relevant = (key.pid == 14 && guid_eq(&key.fmtid, &PKEY_DEVICE_FRIENDLY_NAME_FMTID))
            || (key.pid == 2 && guid_eq(&key.fmtid, &PKEY_DEVICE_IFACE_FRIENDLY_NAME_FMTID))
            || (key.pid == 0 && guid_eq(&key.fmtid, &PKEY_AUDIO_ENGINE_DEVICE_FORMAT_FMTID));
        if relevant {
            dev_notify_ping(this)
        } else {
            0
        }
    }

    struct DeviceNotifyGuard {
        enumerator: ComPtr,
        client: *mut DeviceNotifyClient,
        registered: bool,
    }

    impl DeviceNotifyGuard {
        unsafe fn register(hwnd: HWND) -> Option<Self> {
            let mut enum_raw: *mut std::ffi::c_void = null_mut();
            let hr = CoCreateInstance(
                &CLSID_MM_DEVICE_ENUMERATOR,
                null_mut(),
                CLSCTX_ALL,
                &IID_IMM_DEVICE_ENUMERATOR,
                &mut enum_raw,
            );
            if hr < 0 || enum_raw.is_null() {
                return None;
            }
            let enumerator = ComPtr(enum_raw);
            let client = Box::into_raw(Box::new(DeviceNotifyClient {
                vtbl: &IMM_NOTIFY_VTBL,
                ref_count: AtomicU32::new(1),
                hwnd: AtomicIsize::new(hwnd as isize),
            }));
            let vtbl = *(enumerator.0 as *const *const usize);
            type RegFn = unsafe extern "system" fn(*mut std::ffi::c_void, *mut std::ffi::c_void) -> i32;
            let reg: RegFn = std::mem::transmute(*vtbl.add(6));
            let hr_reg = reg(enumerator.0, client.cast());
            if hr_reg < 0 {
                dev_notify_release(client);
                return None;
            }
            Some(Self { enumerator, client, registered: true })
        }
    }

    impl Drop for DeviceNotifyGuard {
        fn drop(&mut self) {
            unsafe {
                if !self.client.is_null() {
                    (*self.client).hwnd.store(0, Ordering::Release);
                    if self.registered && !self.enumerator.0.is_null() {
                        let vtbl = *(self.enumerator.0 as *const *const usize);
                        type UnregFn = unsafe extern "system" fn(*mut std::ffi::c_void, *mut std::ffi::c_void) -> i32;
                        let unreg: UnregFn = std::mem::transmute(*vtbl.add(7));
                        let _ = unreg(self.enumerator.0, self.client.cast());
                    }
                    dev_notify_release(self.client);
                    self.client = null_mut();
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // Tray + Global Hotkeys + Raw Input PTT/PTM + Power/Device/CLI Events
    // -----------------------------------------------------------------------
    #[derive(Clone, Debug, Default, PartialEq, Eq)]
    struct TrayMeta {
        tooltip_extra: String,
        anti_agc_enabled: bool,
    }

    struct SharedTray {
        state: Mutex<TrayState>,
        meta: Mutex<TrayMeta>,
        pending_balloon: Mutex<Option<(String, String, bool)>>,
        stop_requested: AtomicBool,
        tx: Sender<SysEvent>,
        ext_tx: Sender<SysExtEvent>,
        ctx: egui::Context,
    }

    #[derive(Clone, Copy)]
    struct Icons {
        active: HICON,
        muted: HICON,
        bypass: HICON,
        stopped: HICON,
    }

    struct ThreadCtx {
        shared: Arc<SharedTray>,
        icons: Icons,
        cur_mute_hk: HotkeyChoice,
        cur_mute_mode: MuteMode,
        cur_bypass_hk: HotkeyChoice,
        cur_next_hk: HotkeyChoice,
        cur_prev_hk: HotkeyChoice,
        cur_paused: bool,
        cur_muted: bool,
        cur_ptt_release_ms: u32,
        ptt_last_held: Option<Instant>,
        ptt_last_sent_muted: Option<bool>,
        raw_mouse_registered: bool,
        raw_kbd_registered: bool,
        raw_key_down: [bool; 256],
        pending_standalone_vk: u16,
        pending_standalone_combo: bool,
        dev_debounce_armed: bool,
        last_power_resume: Option<Instant>,
    }

    // Stored in a thread-local because only this dedicated thread runs `wnd_proc`.
    thread_local! {
        static CTX: std::cell::RefCell<Option<ThreadCtx>> = const { std::cell::RefCell::new(None) };
    }

    pub struct SystemBridge {
        hwnd: Arc<AtomicIsize>,
        shared: Arc<SharedTray>,
        rx: Receiver<SysEvent>,
        ext_rx: Receiver<SysExtEvent>,
        last_state: TrayState,
        last_meta: TrayMeta,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl SystemBridge {
        pub fn new(ctx: egui::Context, initial: TrayState) -> Self {
            let (tx, rx) = mpsc::channel();
            let (ext_tx, ext_rx) = mpsc::channel();
            let shared = Arc::new(SharedTray {
                state: Mutex::new(initial.clone()),
                meta: Mutex::new(TrayMeta::default()),
                pending_balloon: Mutex::new(None),
                stop_requested: AtomicBool::new(false),
                tx,
                ext_tx,
                ctx,
            });
            let hwnd_cell = Arc::new(AtomicIsize::new(0));

            let sh2 = shared.clone();
            let hw2 = hwnd_cell.clone();
            let thread = std::thread::Builder::new()
                .name("mic-filter-tray".into())
                .spawn(move || unsafe { run_thread(sh2, hw2) })
                .ok();

            Self {
                hwnd: hwnd_cell,
                shared,
                rx,
                ext_rx,
                last_state: initial,
                last_meta: TrayMeta::default(),
                thread,
            }
        }

        pub fn poll(&self) -> Vec<SysEvent> {
            let mut out = Vec::new();
            while let Ok(ev) = self.rx.try_recv() {
                out.push(ev);
            }
            out
        }

        #[allow(dead_code)]
        pub fn poll_ext(&self) -> Vec<SysExtEvent> {
            let mut out = Vec::new();
            while let Ok(ev) = self.ext_rx.try_recv() {
                out.push(ev);
            }
            out
        }

        pub fn update(&mut self, state: TrayState) {
            if state == self.last_state {
                return;
            }
            self.last_state = state.clone();
            if let Ok(mut guard) = self.shared.state.lock() {
                *guard = state;
            }
            let h = self.hwnd.load(Ordering::Acquire);
            if h != 0 {
                unsafe {
                    PostMessageW(h as HWND, WM_SYNC, 0, 0);
                }
            }
        }

        /// Update dynamic tray tooltip metadata (e.g. active preset / device status) and the
        /// Anti-AGC checkmark in the tray popup menu.
        #[allow(dead_code)]
        pub fn set_tray_meta(&mut self, tooltip_extra: String, anti_agc_enabled: bool) {
            let next = TrayMeta { tooltip_extra, anti_agc_enabled };
            if next == self.last_meta {
                return;
            }
            self.last_meta = next.clone();
            if let Ok(mut guard) = self.shared.meta.lock() {
                *guard = next;
            }
            let h = self.hwnd.load(Ordering::Acquire);
            if h != 0 {
                unsafe {
                    PostMessageW(h as HWND, WM_SYNC, 0, 0);
                }
            }
        }

        /// Show a native Windows tray balloon/toast notification.
        pub fn notify(&self, title: &str, body: &str, warning: bool) {
            if let Ok(mut b) = self.shared.pending_balloon.lock() {
                *b = Some((title.to_string(), body.to_string(), warning));
            }
            let h = self.hwnd.load(Ordering::Acquire);
            if h != 0 {
                unsafe {
                    PostMessageW(h as HWND, WM_BALLOON, 0, 0);
                }
            }
        }
        /// Cleanly unregister global hotkeys, remove the tray icon, and join the tray thread.
        pub fn shutdown(&mut self) {
            self.shared.stop_requested.store(true, Ordering::SeqCst);
            let h = self.hwnd.swap(0, Ordering::SeqCst);
            if h != 0 {
                unsafe {
                    PostMessageW(h as HWND, WM_STOP, 0, 0);
                }
            }
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
        }
    }

    impl Drop for SystemBridge {
        fn drop(&mut self) {
            self.shutdown();
        }
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn hotkey_spec(choice: HotkeyChoice) -> Option<(u32, u32)> {
        if choice.uses_raw_input() {
            return None;
        }
        let (m, vk) = choice.spec()?;
        let mut mods = MOD_NOREPEAT;
        if m & HK_MOD_CTRL != 0 {
            mods |= MOD_CONTROL;
        }
        if m & HK_MOD_ALT != 0 {
            mods |= MOD_ALT;
        }
        if m & HK_MOD_SHIFT != 0 {
            mods |= MOD_SHIFT;
        }
        if m & HK_MOD_WIN != 0 {
            mods |= MOD_WIN;
        }
        Some((mods, vk as u32))
    }

    unsafe fn key_down(vk: i32) -> bool {
        (GetAsyncKeyState(vk) as u16 & 0x8000) != 0
    }

    unsafe fn vk_down_with_override(vk: u16, ov: Option<(u16, bool)>) -> bool {
        if let Some((ov_vk, ov_down)) = ov {
            if ov_vk == vk {
                return ov_down;
            }
        }
        key_down(vk as i32)
    }

    unsafe fn mods_held_with_override(req_mods: u8, ov: Option<(u16, bool)>) -> bool {
        if req_mods & HK_MOD_CTRL != 0
            && !(vk_down_with_override(VK_LCONTROL, ov) || vk_down_with_override(VK_RCONTROL, ov))
        {
            return false;
        }
        if req_mods & HK_MOD_ALT != 0
            && !(vk_down_with_override(VK_LMENU, ov) || vk_down_with_override(VK_RMENU, ov))
        {
            return false;
        }
        if req_mods & HK_MOD_SHIFT != 0
            && !(vk_down_with_override(VK_LSHIFT, ov) || vk_down_with_override(VK_RSHIFT, ov))
        {
            return false;
        }
        if req_mods & HK_MOD_WIN != 0 && !(vk_down_with_override(VK_LWIN, ov) || vk_down_with_override(VK_RWIN, ov)) {
            return false;
        }
        true
    }

    /// Check whether the configured hotkey is currently held down (used for PTT / Push-to-Mute).
    unsafe fn is_hotkey_held_with_override(choice: HotkeyChoice, ov: Option<(u16, bool)>) -> bool {
        let Some((mods, vk)) = choice.spec() else {
            return false;
        };
        if !vk_down_with_override(vk, ov) {
            return false;
        }
        mods_held_with_override(mods, ov)
    }

    fn is_modifier_vk(vk: u16) -> bool {
        matches!(
            vk,
            0x10..=0x12 | 0x5B | 0x5C | 0xA0..=0xA5
        )
    }

    static PENDING_STANDALONE_MOD: AtomicU16 = AtomicU16::new(0);
    static PENDING_MOD_CANCELLED: AtomicBool = AtomicBool::new(false);

    /// Clear any pending standalone right-modifier hotkey capture state (call when starting/canceling capture).
    #[allow(dead_code)]
    pub fn reset_hotkey_capture() {
        PENDING_STANDALONE_MOD.store(0, Ordering::Relaxed);
        PENDING_MOD_CANCELLED.store(false, Ordering::Relaxed);
    }

    /// Poll for a newly pressed key/mouse combo while the UI is recording a custom hotkey.
    /// Supports keyboard keys, `Mouse3`/`Mouse4`/`Mouse5` (`0x04..=0x06`), and standalone
    /// right-side modifiers (`Right Shift` `0xA1`, `Right Ctrl` `0xA3`, `Right Alt` `0xA5`,
    /// captured cleanly on release when not combined with another key).
    /// Returns `Some(Ok(HotkeyChoice))` when captured, `Some(Err(()))` if Escape cancels.
    pub fn poll_hotkey_capture() -> Option<Result<HotkeyChoice, ()>> {
        unsafe {
            if key_down(VK_ESCAPE as i32) {
                PENDING_STANDALONE_MOD.store(0, Ordering::Relaxed);
                PENDING_MOD_CANCELLED.store(false, Ordering::Relaxed);
                return Some(Err(()));
            }
            let mut mods = 0u8;
            if key_down(VK_CONTROL as i32) {
                mods |= HK_MOD_CTRL;
            }
            if key_down(VK_MENU as i32) {
                mods |= HK_MOD_ALT;
            }
            if key_down(VK_SHIFT as i32) {
                mods |= HK_MOD_SHIFT;
            }
            if key_down(VK_LWIN as i32) || key_down(VK_RWIN as i32) {
                mods |= HK_MOD_WIN;
            }
            // Mouse3 / Mouse4 / Mouse5 (0x04..=0x06)
            for vk in 0x04u16..=0x06u16 {
                if is_bindable_vk(vk) && key_down(vk as i32) {
                    PENDING_STANDALONE_MOD.store(0, Ordering::Relaxed);
                    PENDING_MOD_CANCELLED.store(true, Ordering::Relaxed);
                    return Some(Ok(HotkeyChoice::Custom { mods, vk }));
                }
            }
            // Regular keyboard keys (skip standalone right-side modifiers so Right Ctrl + M still works)
            for vk in 0x08u16..=0xDEu16 {
                if !is_bindable_vk(vk) || is_standalone_mod_vk(vk) {
                    continue;
                }
                if key_down(vk as i32) {
                    PENDING_STANDALONE_MOD.store(0, Ordering::Relaxed);
                    PENDING_MOD_CANCELLED.store(true, Ordering::Relaxed);
                    return Some(Ok(HotkeyChoice::Custom { mods, vk }));
                }
            }
            // Standalone right-side modifiers (captured cleanly on release without combining)
            let right_mods = [VK_RSHIFT, VK_RCONTROL, VK_RMENU];
            let pending = PENDING_STANDALONE_MOD.load(Ordering::Relaxed);
            if pending != 0 {
                if !key_down(pending as i32) {
                    PENDING_STANDALONE_MOD.store(0, Ordering::Relaxed);
                    return Some(Ok(HotkeyChoice::Custom { mods: 0, vk: pending }));
                }
            } else {
                let any_right_down = right_mods.iter().copied().find(|&vk| key_down(vk as i32));
                if let Some(rvk) = any_right_down {
                    if !PENDING_MOD_CANCELLED.load(Ordering::Relaxed) {
                        PENDING_STANDALONE_MOD.store(rvk, Ordering::Relaxed);
                    }
                } else {
                    PENDING_MOD_CANCELLED.store(false, Ordering::Relaxed);
                }
            }
            None
        }
    }

    /// Generate a glossy Windows 7 Aero orb tray icon in 32x32 premultiplied BGRA.
    unsafe fn make_circle_icon(r: u8, g: u8, b: u8, glossy_dot: bool) -> HICON {
        const S: i32 = 32;
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: S,
                biHeight: -S, // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..std::mem::zeroed()
            },
            bmiColors: [std::mem::zeroed()],
        };
        let mut bits: *mut std::ffi::c_void = null_mut();
        let hbm_color: HBITMAP = CreateDIBSection(null_mut(), &bmi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        if !bits.is_null() {
            let pixels = std::slice::from_raw_parts_mut(bits as *mut u8, (S * S * 4) as usize);
            let c = (S as f32 - 1.0) * 0.5;
            for y in 0..S {
                for x in 0..S {
                    let dx = x as f32 - c;
                    let dy = y as f32 - c;
                    let dist = (dx * dx + dy * dy).sqrt();
                    let idx = ((y * S + x) * 4) as usize;
                    let outer_a = (14.5 - dist).clamp(0.0, 1.0);
                    let bezel_a = (13.4 - dist).clamp(0.0, 1.0);
                    let orb_a = (12.0 - dist).clamp(0.0, 1.0);

                    let gx = dx / 9.2;
                    let gy = (dy + 4.8) / 5.4;
                    let gloss = if dy < 0.5 {
                        (1.0 - (gx * gx + gy * gy)).clamp(0.0, 1.0).powf(0.85) * 0.62
                    } else {
                        0.0
                    };
                    let bounce = if dy > 2.0 {
                        ((dy - 2.0) / 10.0).clamp(0.0, 1.0) * (1.0 - (dist / 12.0).clamp(0.0, 1.0)) * 0.35
                    } else {
                        0.0
                    };
                    let shade = 0.72 + 0.28 * (1.0 - ((dy + 12.0) / 24.0).clamp(0.0, 1.0)) + bounce;

                    let mut cr = (r as f32 * shade).min(255.0);
                    let mut cg = (g as f32 * shade).min(255.0);
                    let mut cb = (b as f32 * shade).min(255.0);

                    cr = cr * (1.0 - gloss) + 255.0 * gloss;
                    cg = cg * (1.0 - gloss) + 255.0 * gloss;
                    cb = cb * (1.0 - gloss) + 255.0 * gloss;

                    if glossy_dot && dist < 3.6 {
                        let dot_a = (3.6 - dist).clamp(0.0, 1.0) * 0.9;
                        cr = cr * (1.0 - dot_a) + 250.0 * dot_a;
                        cg = cg * (1.0 - dot_a) + 254.0 * dot_a;
                        cb = cb * (1.0 - dot_a) + 255.0 * dot_a;
                    }

                    let br = 54.0 * (1.0 - bezel_a) + 218.0 * bezel_a;
                    let bg = 76.0 * (1.0 - bezel_a) + 232.0 * bezel_a;
                    let bb = 104.0 * (1.0 - bezel_a) + 246.0 * bezel_a;

                    let fr = br * (1.0 - orb_a) + cr * orb_a;
                    let fg = bg * (1.0 - orb_a) + cg * orb_a;
                    let fb = bb * (1.0 - orb_a) + cb * orb_a;

                    pixels[idx] = (fb * outer_a) as u8;
                    pixels[idx + 1] = (fg * outer_a) as u8;
                    pixels[idx + 2] = (fr * outer_a) as u8;
                    pixels[idx + 3] = (outer_a * 255.0) as u8;
                }
            }
        }
        let mask_bits = [0u8; (S * S / 8) as usize];
        let hbm_mask: HBITMAP = CreateBitmap(S, S, 1, 1, mask_bits.as_ptr().cast());
        let hicon = if !hbm_color.is_null() && !hbm_mask.is_null() {
            let info = ICONINFO { fIcon: 1, xHotspot: 0, yHotspot: 0, hbmMask: hbm_mask, hbmColor: hbm_color };
            CreateIconIndirect(&info)
        } else {
            null_mut()
        };
        if !hbm_color.is_null() {
            DeleteObject(hbm_color);
        }
        if !hbm_mask.is_null() {
            DeleteObject(hbm_mask);
        }
        hicon
    }

    unsafe fn apply_tray_visual(hwnd: HWND, action: u32, icons: &Icons, st: &TrayState, meta: &TrayMeta) {
        let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = 1;
        nid.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
        nid.uCallbackMessage = WM_TRAY;
        nid.hIcon = if !st.running {
            icons.stopped
        } else if st.muted {
            icons.muted
        } else if st.bypass {
            icons.bypass
        } else {
            icons.active
        };
        let base = if !st.running {
            "Mic Filter — Stopped"
        } else if st.muted {
            "Mic Filter — MUTED"
        } else if st.bypass {
            "Mic Filter — Bypassed"
        } else {
            "Mic Filter — Active"
        };
        let tip = format_tray_tooltip(base, &st.active_preset, &meta.tooltip_extra);
        nid.szTip = encode_tray_tip_utf16(&tip);
        Shell_NotifyIconW(action, &nid);
    }

    unsafe fn sync_raw_input(hwnd: HWND, tctx: &mut ThreadCtx, need_mouse: bool, need_kbd: bool) {
        let rid_size = std::mem::size_of::<RAWINPUTDEVICE>() as u32;
        if need_mouse != tctx.raw_mouse_registered {
            let dev = RAWINPUTDEVICE {
                usUsagePage: 0x01,
                usUsage: 0x02,
                dwFlags: if need_mouse { RIDEV_INPUTSINK } else { RIDEV_REMOVE },
                hwndTarget: if need_mouse { hwnd } else { null_mut() },
            };
            let ok = RegisterRawInputDevices(&dev, 1, rid_size) != 0;
            tctx.raw_mouse_registered = if need_mouse { ok } else { false };
        }
        if need_kbd != tctx.raw_kbd_registered {
            let dev = RAWINPUTDEVICE {
                usUsagePage: 0x01,
                usUsage: 0x06,
                dwFlags: if need_kbd { RIDEV_INPUTSINK } else { RIDEV_REMOVE },
                hwndTarget: if need_kbd { hwnd } else { null_mut() },
            };
            let ok = RegisterRawInputDevices(&dev, 1, rid_size) != 0;
            tctx.raw_kbd_registered = if need_kbd { ok } else { false };
        }
        if !tctx.raw_mouse_registered && !tctx.raw_kbd_registered {
            tctx.raw_key_down = [false; 256];
        }
    }

    fn raw_input_covers_choice(tctx: &ThreadCtx, choice: HotkeyChoice) -> bool {
        let Some((mods, vk)) = choice.spec() else {
            return false;
        };
        if is_mouse_vk(vk) {
            tctx.raw_mouse_registered && (mods == 0 || tctx.raw_kbd_registered)
        } else {
            tctx.raw_kbd_registered
        }
    }

    unsafe fn evaluate_ptt_state_cached(
        hwnd: HWND,
        tctx: &mut ThreadCtx,
        ov: Option<(u16, bool)>,
    ) -> Option<(Arc<SharedTray>, bool)> {
        if tctx.cur_paused || tctx.cur_mute_mode == MuteMode::Toggle || tctx.cur_mute_hk == HotkeyChoice::None {
            KillTimer(hwnd, TIMER_PTT);
            return None;
        }
        let held = is_hotkey_held_with_override(tctx.cur_mute_hk, ov);
        let now = Instant::now();
        let raw_active = raw_input_covers_choice(tctx, tctx.cur_mute_hk);
        let desired_muted = match tctx.cur_mute_mode {
            MuteMode::PushToMute => {
                if raw_active {
                    if held {
                        SetTimer(hwnd, TIMER_PTT, 250, None);
                    } else {
                        KillTimer(hwnd, TIMER_PTT);
                    }
                }
                held
            }
            MuteMode::PushToTalk => {
                if held {
                    tctx.ptt_last_held = Some(now);
                    if raw_active {
                        SetTimer(hwnd, TIMER_PTT, 250, None);
                    }
                    false
                } else if let Some(t) = tctx.ptt_last_held {
                    let release_dur = Duration::from_millis(tctx.cur_ptt_release_ms as u64);
                    let elapsed = now.duration_since(t);
                    if elapsed >= release_dur {
                        if raw_active {
                            KillTimer(hwnd, TIMER_PTT);
                        }
                        true
                    } else {
                        if raw_active {
                            let rem_ms = release_dur
                                .saturating_sub(elapsed)
                                .as_millis()
                                .clamp(10, 5000) as u32;
                            SetTimer(hwnd, TIMER_PTT, rem_ms, None);
                        }
                        false
                    }
                } else {
                    if raw_active {
                        KillTimer(hwnd, TIMER_PTT);
                    }
                    true
                }
            }
            MuteMode::Toggle => return None,
        };
        if tctx.ptt_last_sent_muted != Some(desired_muted) {
            tctx.ptt_last_sent_muted = Some(desired_muted);
            if desired_muted != tctx.cur_muted {
                return Some((tctx.shared.clone(), desired_muted));
            }
        }
        None
    }

    fn raw_toggle_candidates(tctx: &ThreadCtx) -> [(Option<(u8, u16)>, SysEvent); 4] {
        [
            (
                if tctx.cur_mute_mode == MuteMode::Toggle && tctx.cur_mute_hk.uses_raw_input() {
                    tctx.cur_mute_hk.spec()
                } else {
                    None
                },
                SysEvent::ToggleMute,
            ),
            (
                if tctx.cur_bypass_hk.uses_raw_input() && !tctx.cur_bypass_hk.conflicts_with(tctx.cur_mute_hk) {
                    tctx.cur_bypass_hk.spec()
                } else {
                    None
                },
                SysEvent::ToggleBypass,
            ),
            (
                if tctx.cur_next_hk.uses_raw_input()
                    && !tctx.cur_next_hk.conflicts_with(tctx.cur_mute_hk)
                    && !tctx.cur_next_hk.conflicts_with(tctx.cur_bypass_hk)
                {
                    tctx.cur_next_hk.spec()
                } else {
                    None
                },
                SysEvent::NextPreset,
            ),
            (
                if tctx.cur_prev_hk.uses_raw_input()
                    && !tctx.cur_prev_hk.conflicts_with(tctx.cur_mute_hk)
                    && !tctx.cur_prev_hk.conflicts_with(tctx.cur_bypass_hk)
                    && !tctx.cur_prev_hk.conflicts_with(tctx.cur_next_hk)
                {
                    tctx.cur_prev_hk.spec()
                } else {
                    None
                },
                SysEvent::PrevPreset,
            ),
        ]
    }

    unsafe fn handle_raw_input_event(
        hwnd: HWND,
        tctx: &mut ThreadCtx,
        vk: u16,
        is_down: bool,
    ) -> Option<(Arc<SharedTray>, SysEvent)> {
        let idx = vk as usize;
        if idx >= tctx.raw_key_down.len() {
            return None;
        }
        let was_down = tctx.raw_key_down[idx];
        tctx.raw_key_down[idx] = is_down;

        // Fast zero-allocation path: read cached Copy fields on ThreadCtx (no Mutex lock or TrayState clone!)
        if tctx.cur_paused {
            tctx.pending_standalone_vk = 0;
            tctx.pending_standalone_combo = false;
            return None;
        }

        // Zero-jitter Push-to-Talk / Push-to-Mute transitions
        if tctx.cur_mute_mode != MuteMode::Toggle {
            if let Some((req_mods, mute_vk)) = tctx.cur_mute_hk.spec() {
                if vk == mute_vk || (req_mods != 0 && is_modifier_vk(vk)) {
                    if let Some((sh, desired_muted)) = evaluate_ptt_state_cached(hwnd, tctx, Some((vk, is_down))) {
                        return Some((sh, SysEvent::SetMuted(desired_muted)));
                    }
                }
            }
        }

        // Standalone right-side modifiers used as Toggle hotkeys fire on UNCOMBINED key-up so
        // combos like `Right Shift + A` or `Right Ctrl + C` never misfire a toggle.
        if is_standalone_mod_vk(vk) {
            if is_down {
                if !was_down {
                    tctx.pending_standalone_vk = vk;
                    tctx.pending_standalone_combo = false;
                }
                return None;
            } else {
                let fire_solo = tctx.pending_standalone_vk == vk && !tctx.pending_standalone_combo;
                if tctx.pending_standalone_vk == vk {
                    tctx.pending_standalone_vk = 0;
                    tctx.pending_standalone_combo = false;
                }
                if fire_solo {
                    let candidates = raw_toggle_candidates(tctx);
                    for (spec_opt, ev) in candidates {
                        if let Some((req_mods, req_vk)) = spec_opt {
                            if req_vk == vk && req_mods == 0 {
                                return Some((tctx.shared.clone(), ev));
                            }
                        }
                    }
                }
                return None;
            }
        }

        // Any other key press cancels a pending standalone right-modifier tap
        if is_down && tctx.pending_standalone_vk != 0 {
            tctx.pending_standalone_combo = true;
        }

        // Toggle bindings handled via Raw Input (Mouse3/4/5)
        if !is_down || was_down {
            return None;
        }

        let candidates = raw_toggle_candidates(tctx);

        // Check bindings that require modifiers before unmodified bindings on the same VK.
        let ov = Some((vk, true));
        for require_mods in [true, false] {
            for (spec_opt, ev) in &candidates {
                let Some((req_mods, req_vk)) = *spec_opt else {
                    continue;
                };
                if is_standalone_mod_vk(req_vk) || (req_mods != 0) != require_mods {
                    continue;
                }
                if req_vk == vk && mods_held_with_override(req_mods, ov) {
                    return Some((tctx.shared.clone(), ev.clone()));
                }
            }
        }
        None
    }

    unsafe fn sync_hotkeys(hwnd: HWND, tctx: &mut ThreadCtx, st: &TrayState) {
        tctx.cur_muted = st.muted;
        tctx.cur_ptt_release_ms = st.ptt_release_ms;
        let mute_changed = tctx.cur_mute_hk != st.mute_hotkey || tctx.cur_mute_mode != st.mute_mode;
        let unpaused = tctx.cur_paused && !st.hotkeys_paused;
        if mute_changed
            || tctx.cur_bypass_hk != st.bypass_hotkey
            || tctx.cur_next_hk != st.preset_next_hotkey
            || tctx.cur_prev_hk != st.preset_prev_hotkey
            || tctx.cur_paused != st.hotkeys_paused
        {
            UnregisterHotKey(hwnd, HK_MUTE);
            UnregisterHotKey(hwnd, HK_BYPASS);
            UnregisterHotKey(hwnd, HK_PRESET_NEXT);
            UnregisterHotKey(hwnd, HK_PRESET_PREV);
            KillTimer(hwnd, TIMER_PTT);
            tctx.pending_standalone_vk = 0;
            tctx.pending_standalone_combo = false;
            if mute_changed || unpaused {
                tctx.ptt_last_held = None;
                // In Push-to-Mute, seed `Some(false)` when not actively held so a manually muted
                // mic is never unexpectedly live-unmuted by an unrelated hotkey change or unpause.
                tctx.ptt_last_sent_muted = match st.mute_mode {
                    MuteMode::PushToMute => Some(false),
                    _ => None,
                };
            }

            let mut need_raw_mouse = false;
            let mut need_raw_kbd = false;
            let mut mark_raw = |choice: HotkeyChoice| {
                if let Some((mods, vk)) = choice.spec() {
                    if is_mouse_vk(vk) {
                        need_raw_mouse = true;
                        if mods != 0 {
                            need_raw_kbd = true;
                        }
                    } else {
                        need_raw_kbd = true;
                    }
                }
            };

            if !st.hotkeys_paused {
                let try_reg = |id: i32, slot_name: &str, choice: HotkeyChoice| {
                    if let Some((mods, vk)) = hotkey_spec(choice) {
                        if RegisterHotKey(hwnd, id, mods, vk) == 0 {
                            emit_ext(
                                &tctx.shared,
                                SysExtEvent::HotkeyConflict(format!(
                                    "{slot_name} ({}) is already in use by another app",
                                    choice.label()
                                )),
                            );
                        }
                    }
                };

                match st.mute_mode {
                    MuteMode::Toggle => {
                        if st.mute_hotkey.uses_raw_input() {
                            mark_raw(st.mute_hotkey);
                        } else {
                            try_reg(HK_MUTE, "Mute hotkey", st.mute_hotkey);
                        }
                    }
                    MuteMode::PushToMute | MuteMode::PushToTalk => {
                        if st.mute_hotkey != HotkeyChoice::None {
                            mark_raw(st.mute_hotkey);
                        }
                    }
                }

                if !st.bypass_hotkey.conflicts_with(st.mute_hotkey) {
                    if st.bypass_hotkey.uses_raw_input() {
                        mark_raw(st.bypass_hotkey);
                    } else {
                        try_reg(HK_BYPASS, "Bypass hotkey", st.bypass_hotkey);
                    }
                }
                if !st.preset_next_hotkey.conflicts_with(st.mute_hotkey)
                    && !st.preset_next_hotkey.conflicts_with(st.bypass_hotkey)
                {
                    if st.preset_next_hotkey.uses_raw_input() {
                        mark_raw(st.preset_next_hotkey);
                    } else {
                        try_reg(HK_PRESET_NEXT, "Next Preset hotkey", st.preset_next_hotkey);
                    }
                }
                if !st.preset_prev_hotkey.conflicts_with(st.mute_hotkey)
                    && !st.preset_prev_hotkey.conflicts_with(st.bypass_hotkey)
                    && !st.preset_prev_hotkey.conflicts_with(st.preset_next_hotkey)
                {
                    if st.preset_prev_hotkey.uses_raw_input() {
                        mark_raw(st.preset_prev_hotkey);
                    } else {
                        try_reg(HK_PRESET_PREV, "Previous Preset hotkey", st.preset_prev_hotkey);
                    }
                }
            }

            sync_raw_input(hwnd, tctx, need_raw_mouse, need_raw_kbd);

            tctx.cur_mute_hk = st.mute_hotkey;
            tctx.cur_mute_mode = st.mute_mode;
            tctx.cur_bypass_hk = st.bypass_hotkey;
            tctx.cur_next_hk = st.preset_next_hotkey;
            tctx.cur_prev_hk = st.preset_prev_hotkey;
            tctx.cur_paused = st.hotkeys_paused;

            if !st.hotkeys_paused
                && st.mute_mode != MuteMode::Toggle
                && st.mute_hotkey != HotkeyChoice::None
            {
                if raw_input_covers_choice(tctx, st.mute_hotkey) {
                    if let Some((sh, desired_muted)) = evaluate_ptt_state_cached(hwnd, tctx, None) {
                        emit(&sh, SysEvent::SetMuted(desired_muted));
                    }
                } else {
                    // Fallback 20 ms polling if Raw Input registration was denied by the OS.
                    SetTimer(hwnd, TIMER_PTT, 20, None);
                }
            }
        }
    }

    unsafe fn show_balloon(hwnd: HWND, title: &str, body: &str, warning: bool) {
        let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = 1;
        nid.uFlags = NIF_INFO;
        nid.dwInfoFlags = if warning { NIIF_WARNING } else { NIIF_INFO };
        nid.szInfoTitle = encode_utf16_bounded::<64>(title);
        nid.szInfo = encode_utf16_bounded::<256>(body);
        Shell_NotifyIconW(NIM_MODIFY, &nid);
    }

    unsafe fn emit(shared: &SharedTray, ev: SysEvent) {
        let _ = shared.tx.send(ev);
        shared.ctx.request_repaint();
    }

    unsafe fn emit_ext(shared: &SharedTray, ev: SysExtEvent) {
        let _ = shared.ext_tx.send(ev);
        shared.ctx.request_repaint();
    }

    unsafe fn show_menu(hwnd: HWND, shared: &SharedTray) {
        let st = shared.state.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let meta = shared.meta.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return;
        }
        let show_lbl = wide(if st.visible { "Hide Mic Filter" } else { "Show Mic Filter" });
        let mute_lbl = wide("Mute Mic");
        let bypass_lbl = wide("Bypass Filters");
        let mon_lbl = wide("Monitor Headphones");
        let anti_agc_lbl = wide("Anti-AGC Lock");
        let restart_lbl = wide("Restart Audio Engine");
        let presets_lbl = wide("Presets");
        let quit_lbl = wide("Quit");

        AppendMenuW(menu, MF_STRING, CMD_SHOW as usize, show_lbl.as_ptr());
        AppendMenuW(menu, MF_SEPARATOR, 0, null());
        AppendMenuW(
            menu,
            MF_STRING | if st.muted { MF_CHECKED } else { MF_UNCHECKED },
            CMD_MUTE as usize,
            mute_lbl.as_ptr(),
        );
        AppendMenuW(
            menu,
            MF_STRING | if st.bypass { MF_CHECKED } else { MF_UNCHECKED },
            CMD_BYPASS as usize,
            bypass_lbl.as_ptr(),
        );
        AppendMenuW(
            menu,
            MF_STRING | if st.monitor { MF_CHECKED } else { MF_UNCHECKED },
            CMD_MONITOR as usize,
            mon_lbl.as_ptr(),
        );
        AppendMenuW(
            menu,
            MF_STRING | if meta.anti_agc_enabled { MF_CHECKED } else { MF_UNCHECKED },
            CMD_ANTI_AGC as usize,
            anti_agc_lbl.as_ptr(),
        );

        // Native Presets submenu
        let sub = if !st.presets.is_empty() {
            let s = CreatePopupMenu();
            if !s.is_null() {
                for (i, name) in st.presets.iter().take(64).enumerate() {
                    let escaped = name.replace('&', "&&");
                    let w = wide(&escaped);
                    let flags = MF_STRING | if st.active_preset == *name { MF_CHECKED } else { MF_UNCHECKED };
                    AppendMenuW(s, flags, (CMD_PRESET_BASE + i as u32) as usize, w.as_ptr());
                }
                if AppendMenuW(menu, MF_POPUP, s as usize, presets_lbl.as_ptr()) == 0 {
                    DestroyMenu(s);
                    null_mut()
                } else {
                    s
                }
            } else {
                null_mut()
            }
        } else {
            null_mut()
        };

        AppendMenuW(menu, MF_SEPARATOR, 0, null());
        AppendMenuW(menu, MF_STRING, CMD_RESTART_ENGINE as usize, restart_lbl.as_ptr());
        AppendMenuW(menu, MF_STRING, CMD_QUIT as usize, quit_lbl.as_ptr());

        let mut pt = POINT { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(menu, TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RETURNCMD, pt.x, pt.y, 0, hwnd, null());
        let _ = sub; // owned and destroyed by parent `menu`
        DestroyMenu(menu);
        PostMessageW(hwnd, 0, 0, 0);

        let cmd_u = cmd as u32;
        if cmd_u >= CMD_PRESET_BASE {
            let idx = (cmd_u - CMD_PRESET_BASE) as usize;
            if let Some(name) = st.presets.get(idx) {
                emit(shared, SysEvent::LoadPreset(name.clone()));
            }
        } else {
            match cmd_u {
                CMD_SHOW => emit(shared, SysEvent::ToggleVisible),
                CMD_MUTE => emit(shared, SysEvent::ToggleMute),
                CMD_BYPASS => emit(shared, SysEvent::ToggleBypass),
                CMD_MONITOR => emit(shared, SysEvent::ToggleMonitor),
                CMD_ANTI_AGC => emit_ext(shared, SysExtEvent::ToggleAntiAgc),
                CMD_RESTART_ENGINE => emit_ext(shared, SysExtEvent::RestartEngine),
                CMD_QUIT => emit(shared, SysEvent::Quit),
                _ => {}
            }
        }
    }

    unsafe fn arm_device_debounce(hwnd: HWND) {
        let should_arm = CTX.with(|c| {
            let Ok(mut guard) = c.try_borrow_mut() else {
                return false;
            };
            let Some(tctx) = guard.as_mut() else {
                return false;
            };
            if tctx.dev_debounce_armed {
                false
            } else {
                tctx.dev_debounce_armed = true;
                true
            }
        });
        if should_arm {
            SetTimer(hwnd, TIMER_DEV_DEBOUNCE, 250, None);
        }
    }

    unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        let tb_msg = WM_TASKBAR_CREATED.load(Ordering::Relaxed);
        if tb_msg != 0 && msg == tb_msg {
            let snap = CTX.with(|c| {
                c.try_borrow().ok().and_then(|g| {
                    g.as_ref().map(|t| {
                        let st = t.shared.state.lock().unwrap_or_else(|e| e.into_inner()).clone();
                        let meta = t.shared.meta.lock().unwrap_or_else(|e| e.into_inner()).clone();
                        (t.icons, st, meta)
                    })
                })
            });
            if let Some((icons, st, meta)) = snap {
                apply_tray_visual(hwnd, NIM_ADD, &icons, &st, &meta);
            }
            return 0;
        }
        match msg {
            WM_TRAY => {
                let mouse_msg = (lparam as u32) & 0xFFFF;
                // Clone Arc & drop RefCell borrow BEFORE TrackPopupMenu (nested modal loop).
                let shared = CTX.with(|c| c.try_borrow().ok().and_then(|g| g.as_ref().map(|t| t.shared.clone())));
                if let Some(shared) = shared {
                    match mouse_msg {
                        WM_LBUTTONUP | WM_LBUTTONDBLCLK => emit(&shared, SysEvent::Show),
                        WM_MBUTTONUP => emit(&shared, SysEvent::ToggleMute),
                        WM_RBUTTONUP => show_menu(hwnd, &shared),
                        _ => {}
                    }
                }
                0
            }
            WM_WAKE => {
                let shared = CTX.with(|c| c.try_borrow().ok().and_then(|g| g.as_ref().map(|t| t.shared.clone())));
                if let Some(shared) = shared {
                    emit(&shared, SysEvent::Show);
                }
                0
            }
            WM_COPYDATA => {
                if lparam == 0 {
                    return 0;
                }
                let cds = &*(lparam as *const COPYDATASTRUCT);
                if cds.dwData != COPYDATA_CLI_MAGIC || cds.lpData.is_null() || cds.cbData == 0 || cds.cbData > 4096 {
                    return 0;
                }
                let slice = std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize);
                let Ok(cmd) = std::str::from_utf8(slice) else {
                    return 0;
                };
                let cmd = cmd.trim().to_string();
                if cmd.is_empty() {
                    return 0;
                }
                let shared = CTX.with(|c| c.try_borrow().ok().and_then(|g| g.as_ref().map(|t| t.shared.clone())));
                if let Some(shared) = shared {
                    emit_ext(&shared, SysExtEvent::CliCommand(cmd));
                    1
                } else {
                    0
                }
            }
            WM_BALLOON => {
                let pending = CTX.with(|c| {
                    c.try_borrow()
                        .ok()
                        .and_then(|g| g.as_ref().and_then(|t| t.shared.pending_balloon.lock().ok().and_then(|mut b| b.take())))
                });
                if let Some((title, body, warn)) = pending {
                    show_balloon(hwnd, &title, &body, warn);
                }
                0
            }
            WM_POWERBROADCAST => {
                if wparam == PBT_APMRESUMESUSPEND || wparam == PBT_APMRESUMEAUTOMATIC {
                    let shared = CTX.with(|c| {
                        let Ok(mut guard) = c.try_borrow_mut() else {
                            return None;
                        };
                        let tctx = guard.as_mut()?;
                        let now = Instant::now();
                        if tctx
                            .last_power_resume
                            .is_some_and(|prev| now.duration_since(prev) < Duration::from_millis(1000))
                        {
                            return None;
                        }
                        tctx.last_power_resume = Some(now);
                        Some(tctx.shared.clone())
                    });
                    if let Some(shared) = shared {
                        emit_ext(&shared, SysExtEvent::PowerResume);
                    }
                }
                1
            }
            WM_DEV_NOTIFY => {
                arm_device_debounce(hwnd);
                0
            }
            WM_DEVICECHANGE => {
                // DBT_DEVNODES_CHANGED (0x0007), DBT_DEVICEARRIVAL (0x8000), DBT_DEVICEREMOVECOMPLETE (0x8004)
                if matches!(wparam, 0x0007 | 0x8000 | 0x8004) {
                    arm_device_debounce(hwnd);
                }
                1
            }
            WM_INPUT => {
                let mut raw: RAWINPUT = std::mem::zeroed();
                let mut size = std::mem::size_of::<RAWINPUT>() as u32;
                let hdr_size = std::mem::size_of::<RAWINPUTHEADER>() as u32;
                let n = GetRawInputData(
                    lparam as HRAWINPUT,
                    RID_INPUT,
                    (&mut raw as *mut RAWINPUT).cast(),
                    &mut size,
                    hdr_size,
                );
                if n != u32::MAX && (n as usize) >= std::mem::size_of::<RAWINPUTHEADER>() {
                    if raw.header.dwType == RIM_TYPEMOUSE {
                        let btn_flags = raw.data.mouse.Anonymous.Anonymous.usButtonFlags;
                        if btn_flags != 0 {
                            let (events, count) = parse_raw_mouse_buttons(btn_flags);
                            for ev_opt in events.iter().take(count) {
                                if let Some((vk, is_down)) = *ev_opt {
                                    let out = CTX.with(|c| {
                                        let Ok(mut guard) = c.try_borrow_mut() else {
                                            return None;
                                        };
                                        let tctx = guard.as_mut()?;
                                        handle_raw_input_event(hwnd, tctx, vk, is_down)
                                    });
                                    if let Some((shared, ev)) = out {
                                        emit(&shared, ev);
                                    }
                                }
                            }
                        }
                    } else if raw.header.dwType == RIM_TYPEKEYBOARD {
                        let kb = raw.data.keyboard;
                        if let Some((vk, is_down)) = parse_raw_keyboard_vk(kb.VKey, kb.MakeCode, kb.Flags) {
                            let out = CTX.with(|c| {
                                let Ok(mut guard) = c.try_borrow_mut() else {
                                    return None;
                                };
                                let tctx = guard.as_mut()?;
                                handle_raw_input_event(hwnd, tctx, vk, is_down)
                            });
                            if let Some((shared, ev)) = out {
                                emit(&shared, ev);
                            }
                        }
                    }
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_HOTKEY => {
                let shared = CTX.with(|c| c.try_borrow().ok().and_then(|g| g.as_ref().map(|t| t.shared.clone())));
                if let Some(shared) = shared {
                    match wparam as i32 {
                        HK_MUTE => emit(&shared, SysEvent::ToggleMute),
                        HK_BYPASS => emit(&shared, SysEvent::ToggleBypass),
                        HK_PRESET_NEXT => emit(&shared, SysEvent::NextPreset),
                        HK_PRESET_PREV => emit(&shared, SysEvent::PrevPreset),
                        _ => {}
                    }
                }
                0
            }
            WM_TIMER => {
                if wparam == TIMER_PTT {
                    let pending_emit: Option<(Arc<SharedTray>, bool)> = CTX.with(|c| {
                        let Ok(mut guard) = c.try_borrow_mut() else {
                            return None;
                        };
                        let tctx = guard.as_mut()?;
                        evaluate_ptt_state_cached(hwnd, tctx, None)
                    });
                    if let Some((shared, desired_muted)) = pending_emit {
                        emit(&shared, SysEvent::SetMuted(desired_muted));
                    }
                } else if wparam == TIMER_DEV_DEBOUNCE {
                    KillTimer(hwnd, TIMER_DEV_DEBOUNCE);
                    let shared = CTX.with(|c| {
                        let Ok(mut guard) = c.try_borrow_mut() else {
                            return None;
                        };
                        let tctx = guard.as_mut()?;
                        tctx.dev_debounce_armed = false;
                        Some(tctx.shared.clone())
                    });
                    if let Some(shared) = shared {
                        emit(&shared, SysEvent::DevicesChanged);
                    }
                }
                0
            }
            WM_SYNC => {
                // Drop CTX RefCell borrow BEFORE calling Shell_NotifyIconW (apply_tray_visual),
                // because Shell_NotifyIconW pumps sent messages like WM_DEVICECHANGE re-entrantly.
                let visual = CTX.with(|c| {
                    let Ok(mut guard) = c.try_borrow_mut() else {
                        return None;
                    };
                    let tctx = guard.as_mut()?;
                    let st = tctx.shared.state.lock().unwrap_or_else(|e| e.into_inner()).clone();
                    let meta = tctx.shared.meta.lock().unwrap_or_else(|e| e.into_inner()).clone();
                    sync_hotkeys(hwnd, tctx, &st);
                    Some((tctx.icons, st, meta))
                });
                if let Some((icons, st, meta)) = visual {
                    apply_tray_visual(hwnd, NIM_MODIFY, &icons, &st, &meta);
                }
                0
            }
            WM_STOP => {
                DestroyWindow(hwnd);
                0
            }
            WM_DESTROY => {
                KillTimer(hwnd, TIMER_PTT);
                KillTimer(hwnd, TIMER_DEV_DEBOUNCE);
                UnregisterHotKey(hwnd, HK_MUTE);
                UnregisterHotKey(hwnd, HK_BYPASS);
                UnregisterHotKey(hwnd, HK_PRESET_NEXT);
                UnregisterHotKey(hwnd, HK_PRESET_PREV);
                CTX.with(|c| {
                    if let Ok(mut guard) = c.try_borrow_mut() {
                        if let Some(tctx) = guard.as_mut() {
                            sync_raw_input(hwnd, tctx, false, false);
                        }
                    }
                });
                let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
                nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
                nid.hWnd = hwnd;
                nid.uID = 1;
                Shell_NotifyIconW(NIM_DELETE, &nid);
                PostQuitMessage(0);
                0
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }

    unsafe fn run_thread(shared: Arc<SharedTray>, hwnd_cell: Arc<AtomicIsize>) {
        if shared.stop_requested.load(Ordering::SeqCst) {
            return;
        }
        // Initialize STA COM on the tray message-pump thread for IMMNotificationClient.
        let hr_com = CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32);
        let _com = ComInit(hr_com >= 0);

        let tb = RegisterWindowMessageW(wide("TaskbarCreated").as_ptr());
        if tb != 0 {
            WM_TASKBAR_CREATED.store(tb, Ordering::Relaxed);
        }
        let hinst = GetModuleHandleW(null());
        let cls_name = wide(TRAY_CLASS_NAME);
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinst,
            lpszClassName: cls_name.as_ptr(),
            ..std::mem::zeroed()
        };
        RegisterClassW(&wc);

        let hwnd = CreateWindowExW(
            0,
            cls_name.as_ptr(),
            cls_name.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            hinst,
            null(),
        );
        if hwnd.is_null() {
            return;
        }

        let _dev_notify = DeviceNotifyGuard::register(hwnd);

        let icons = Icons {
            active: make_circle_icon(34, 152, 232, true),
            muted: make_circle_icon(216, 48, 48, false),
            bypass: make_circle_icon(235, 162, 28, false),
            stopped: make_circle_icon(126, 144, 164, false),
        };

        let mut tctx = ThreadCtx {
            shared: shared.clone(),
            icons,
            cur_mute_hk: HotkeyChoice::None,
            cur_mute_mode: MuteMode::Toggle,
            cur_bypass_hk: HotkeyChoice::None,
            cur_next_hk: HotkeyChoice::None,
            cur_prev_hk: HotkeyChoice::None,
            cur_paused: false,
            cur_muted: false,
            cur_ptt_release_ms: 150,
            ptt_last_held: None,
            ptt_last_sent_muted: None,
            raw_mouse_registered: false,
            raw_kbd_registered: false,
            raw_key_down: [false; 256],
            pending_standalone_vk: 0,
            pending_standalone_combo: false,
            dev_debounce_armed: false,
            last_power_resume: None,
        };
        let latest = shared.state.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let meta = shared.meta.lock().unwrap_or_else(|e| e.into_inner()).clone();
        apply_tray_visual(hwnd, NIM_ADD, &tctx.icons, &latest, &meta);
        sync_hotkeys(hwnd, &mut tctx, &latest);
        CTX.with(|c| *c.borrow_mut() = Some(tctx));

        // Publish hwnd only after CTX + tray icon are ready, then post a sync so any
        // early `update()`/`set_tray_meta()` that raced before hwnd publication is applied.
        hwnd_cell.store(hwnd as isize, Ordering::SeqCst);
        if shared.stop_requested.load(Ordering::SeqCst) {
            hwnd_cell.store(0, Ordering::SeqCst);
            DestroyWindow(hwnd);
        } else {
            PostMessageW(hwnd, WM_SYNC, 0, 0);
            // Drain any notification queued before the tray thread finished initializing.
            let early_balloon = shared.pending_balloon.lock().ok().and_then(|mut b| b.take());
            if let Some((title, body, warn)) = early_balloon {
                show_balloon(hwnd, &title, &body, warn);
            }
            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        // Unregister IMMNotificationClient before destroying icons and calling CoUninitialize.
        drop(_dev_notify);

        CTX.with(|c| {
            if let Some(tctx) = c.borrow_mut().take() {
                for icon in [tctx.icons.active, tctx.icons.muted, tctx.icons.bypass, tctx.icons.stopped] {
                    if !icon.is_null() {
                        DestroyIcon(icon);
                    }
                }
            }
        });
        hwnd_cell.store(0, Ordering::SeqCst);
    }

    // -----------------------------------------------------------------------
    // Windows 10/11 DWM Frosted Aero Glass Backdrop for our main window
    // -----------------------------------------------------------------------
    #[repr(C)]
    struct AccentPolicy {
        accent_state: u32,
        accent_flags: u32,
        gradient_color: u32,
        animation_id: u32,
    }
    #[repr(C)]
    struct WindowCompositionAttribData {
        attrib: u32,
        pv_data: *mut std::ffi::c_void,
        cb_data: usize,
    }

    struct FindMainCtx {
        pid: u32,
        found: HWND,
    }

    unsafe extern "system" fn enum_find_main(hwnd: HWND, lparam: LPARAM) -> i32 {
        let ctx = &mut *(lparam as *mut FindMainCtx);
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == ctx.pid {
            let mut buf = [0u16; 64];
            let len = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
            if len > 0 {
                let title = String::from_utf16_lossy(&buf[..len as usize]);
                if title == "Mic Filter" {
                    ctx.found = hwnd;
                    return 0;
                }
            }
        }
        1
    }

    static MAIN_HWND: AtomicIsize = AtomicIsize::new(0);

    unsafe fn find_main_hwnd() -> HWND {
        let cached = MAIN_HWND.load(Ordering::Acquire) as HWND;
        if !cached.is_null() && IsWindow(cached) != 0 {
            return cached;
        }
        let mut ctx = FindMainCtx { pid: GetCurrentProcessId(), found: null_mut() };
        EnumWindows(Some(enum_find_main), &mut ctx as *mut _ as LPARAM);
        if !ctx.found.is_null() {
            MAIN_HWND.store(ctx.found as isize, Ordering::Release);
        }
        ctx.found
    }

    /// Query the real OS visibility (`IsWindowVisible`) of the main `"Mic Filter"` window.
    pub fn is_main_window_visible() -> Option<bool> {
        unsafe {
            let hwnd = find_main_hwnd();
            if hwnd.is_null() {
                None
            } else {
                Some(IsWindowVisible(hwnd) != 0)
            }
        }
    }

    /// Enable or live-update translucent Aero glass (either crystal-clear see-through glass or
    /// hardware frosted blur) + rounded corners on the main `"Mic Filter"` window. Returns `true` once applied.
    pub fn apply_aero_glass(rgb: [u8; 3], opacity: f32, dark_mode: bool, blur: bool) -> bool {
        unsafe {
            let hwnd = find_main_hwnd();
            if hwnd.is_null() {
                return false;
            }

            let dark: u32 = if dark_mode { 1 } else { 0 };
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
                &dark as *const _ as *const _,
                std::mem::size_of::<u32>() as u32,
            );
            let corner = DWMWCP_ROUND;
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE as u32,
                &corner as *const _ as *const _,
                std::mem::size_of_val(&corner) as u32,
            );

            let user32 = GetModuleHandleW(wide("user32.dll").as_ptr());
            if !user32.is_null() {
                if let Some(proc_addr) = GetProcAddress(user32, c"SetWindowCompositionAttribute".as_ptr().cast()) {
                    type SetWcaFn = unsafe extern "system" fn(HWND, *mut WindowCompositionAttribData) -> i32;
                    let set_wca: SetWcaFn = std::mem::transmute(proc_addr);
                    let mut policy = if blur {
                        // ACCENT_ENABLE_BLURBEHIND = 3 gives frosted Windows Aero glass blur
                        // without Windows 10/11 Acrylic's DWM window-drag stuttering bug.
                        let op = opacity.clamp(0.0, 1.0);
                        let (tr, tg, tb, a) = if dark_mode {
                            let mix = |c: u8, d: f32| (c as f32 * 0.28 + d * 0.72).round().clamp(0.0, 255.0) as u32;
                            let alpha = (op * 190.0).round().clamp(0.0, 190.0) as u32;
                            (mix(rgb[0], 10.0), mix(rgb[1], 16.0), mix(rgb[2], 26.0), alpha)
                        } else {
                            let alpha = (op * 165.0).round().clamp(0.0, 165.0) as u32;
                            (rgb[0] as u32, rgb[1] as u32, rgb[2] as u32, alpha)
                        };
                        let grad = (a << 24) | (tb << 16) | (tg << 8) | tr;
                        AccentPolicy {
                            accent_state: 3, // ACCENT_ENABLE_BLURBEHIND
                            accent_flags: 2,
                            gradient_color: grad,
                            animation_id: 0,
                        }
                    } else {
                        // ACCENT_DISABLED = 0 keeps the top bar crystal-clear so windows & text
                        // behind it remain sharp and readable through our alpha-blended glass tint.
                        AccentPolicy {
                            accent_state: 0,
                            accent_flags: 0,
                            gradient_color: 0,
                            animation_id: 0,
                        }
                    };
                    let mut data = WindowCompositionAttribData {
                        attrib: 19, // WCA_ACCENT_POLICY
                        pv_data: &mut policy as *mut _ as *mut _,
                        cb_data: std::mem::size_of::<AccentPolicy>(),
                    };
                    set_wca(hwnd, &mut data);
                }
            }
            if !blur {
                // Re-assert winit's empty-region DwmEnableBlurBehindWindow so per-pixel OpenGL
                // alpha stays transparent after toggling frosted blur off.
                let region = CreateRectRgn(0, 0, -1, -1);
                if !region.is_null() {
                    let bb = DWM_BLURBEHIND {
                        dwFlags: DWM_BB_ENABLE | DWM_BB_BLURREGION,
                        fEnable: 1,
                        hRgnBlur: region,
                        fTransitionOnMaximized: 0,
                    };
                    let _ = DwmEnableBlurBehindWindow(hwnd, &bb);
                    DeleteObject(region);
                }
            }
            true
        }
    }

    struct FindTitleCtx<'a> {
        pid: u32,
        target: &'a str,
        found: HWND,
    }

    unsafe extern "system" fn enum_find_by_title(hwnd: HWND, lparam: LPARAM) -> i32 {
        let ctx = &mut *(lparam as *mut FindTitleCtx<'_>);
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == ctx.pid {
            let mut buf = [0u16; 128];
            let len = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
            if len > 0 {
                let title = String::from_utf16_lossy(&buf[..len as usize]);
                if title == ctx.target {
                    ctx.found = hwnd;
                    return 0;
                }
            }
        }
        1
    }

    /// Enable or disable OS-level click-through (`WS_EX_TRANSPARENT | WS_EX_LAYERED`) on a
    /// top-level window belonging to this process whose title matches `window_title`
    /// (used for floating status OSD overlays). Returns `true` if the window was found.
    #[allow(dead_code)]
    pub fn set_window_click_through(window_title: &str, click_through: bool) -> bool {
        if window_title.is_empty() {
            return false;
        }
        unsafe {
            let mut ctx = FindTitleCtx {
                pid: GetCurrentProcessId(),
                target: window_title,
                found: null_mut(),
            };
            EnumWindows(Some(enum_find_by_title), &mut ctx as *mut _ as LPARAM);
            if ctx.found.is_null() {
                return false;
            }
            let ex = GetWindowLongW(ctx.found, GWL_EXSTYLE) as u32;
            // winit uses DwmEnableBlurBehindWindow (not WS_EX_LAYERED) for transparent viewports,
            // and toggles WS_EX_LAYERED | WS_EX_TRANSPARENT together for click-through.
            let next = if click_through {
                ex | WS_EX_LAYERED | WS_EX_TRANSPARENT
            } else {
                ex & !(WS_EX_LAYERED | WS_EX_TRANSPARENT)
            };
            if next != ex {
                SetWindowLongW(ctx.found, GWL_EXSTYLE, next as i32);
                SetWindowPos(
                    ctx.found,
                    null_mut(),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                );
            }
            true
        }
    }

    // -----------------------------------------------------------------------
    // Windows WASAPI Native Render, Capture (RAW + IAudioClient3) & Loopback
    // -----------------------------------------------------------------------
    const IID_IAUDIO_CLIENT: GUID = GUID::from_u128(0x1cb9ad4c_dbfa_4c32_b178_c2f568a703b2);
    const IID_IAUDIO_CLIENT2: GUID = GUID::from_u128(0x726778cd_f60a_4eda_82de_e47610cd78aa);
    const IID_IAUDIO_CLIENT3: GUID = GUID::from_u128(0x7ed4ee07_8e67_4cd4_8c1a_2b7a5987ad42);
    const IID_IAUDIO_RENDER_CLIENT: GUID = GUID::from_u128(0xf294acfc_3146_4483_a7bf_addca7c260e2);
    const IID_IAUDIO_CAPTURE_CLIENT: GUID = GUID::from_u128(0xc8adbd64_e71e_48a0_a4de_185c395cd317);
    const KSDATAFORMAT_SUBTYPE_PCM: GUID = GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);
    const KSDATAFORMAT_SUBTYPE_IEEE_FLOAT: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);

    const AUDCLNT_SHAREMODE_SHARED: i32 = 0;
    const AUDCLNT_SHAREMODE_EXCLUSIVE: i32 = 1;
    const AUDCLNT_STREAMFLAGS_LOOPBACK: u32 = 0x0002_0000;
    const AUDCLNT_STREAMFLAGS_EVENTCALLBACK: u32 = 0x0004_0000;
    const AUDCLNT_BUFFERFLAGS_SILENT: u32 = 0x0000_0002;
    const AUDIO_CATEGORY_OTHER: i32 = 0;
    const AUDIO_CATEGORY_COMMUNICATIONS: i32 = 3;
    const AUDCLNT_STREAMOPTIONS_NONE: i32 = 0;
    const AUDCLNT_STREAMOPTIONS_RAW: i32 = 1;

    const AUDCLNT_S_BUFFER_EMPTY: i32 = 0x0889_0001;
    const AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED: i32 = -2_004_287_463; // 0x88890019
    const AUDCLNT_E_BUFFER_TOO_LARGE: i32 = -2_004_287_482; // 0x88890006
    const AUDCLNT_E_DEVICE_IN_USE: i32 = -2_004_287_478; // 0x8889000A
    const AUDCLNT_E_EXCLUSIVE_MODE_NOT_ALLOWED: i32 = -2_004_287_474; // 0x8889000E
    const AUDCLNT_E_DEVICE_INVALIDATED: i32 = -2_004_287_484; // 0x88890004

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct AudioClientProperties {
        cb_size: u32,
        b_is_offload: i32,
        e_category: i32,
        options: i32,
    }

    #[repr(C, packed)]
    #[derive(Clone, Copy)]
    struct WaveFormatEx {
        w_format_tag: u16,
        n_channels: u16,
        n_samples_per_sec: u32,
        n_avg_bytes_per_sec: u32,
        n_block_align: u16,
        w_bits_per_sample: u16,
        cb_size: u16,
    }

    #[repr(C, packed)]
    #[derive(Clone, Copy)]
    struct WaveFormatExtensible {
        format: WaveFormatEx,
        w_valid_bits_per_sample: u16,
        dw_channel_mask: u32,
        sub_format: GUID,
    }

    impl WaveFormatExtensible {
        fn pcm_with_valid(sample_rate: u32, channels: u16, container_bits: u16, valid_bits: u16) -> Self {
            let block_align = channels * (container_bits / 8);
            Self {
                format: WaveFormatEx {
                    w_format_tag: 0xFFFE,
                    n_channels: channels,
                    n_samples_per_sec: sample_rate,
                    n_avg_bytes_per_sec: sample_rate * block_align as u32,
                    n_block_align: block_align,
                    w_bits_per_sample: container_bits,
                    cb_size: 22,
                },
                w_valid_bits_per_sample: valid_bits,
                dw_channel_mask: if channels == 1 { 0x4 } else { 0x3 },
                sub_format: KSDATAFORMAT_SUBTYPE_PCM,
            }
        }
    }

    struct CoTaskMemGuard(*mut u8);
    impl Drop for CoTaskMemGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    CoTaskMemFree(self.0.cast());
                }
            }
        }
    }

    fn guid_eq(a: &GUID, b: &GUID) -> bool {
        a.data1 == b.data1 && a.data2 == b.data2 && a.data3 == b.data3 && a.data4 == b.data4
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) enum SamplePacking {
        F32,
        I16,
        I24,
        I32,
    }

    impl SamplePacking {
        pub(super) fn bytes_per_sample(self) -> usize {
            match self {
                Self::F32 | Self::I32 => 4,
                Self::I24 => 3,
                Self::I16 => 2,
            }
        }

        pub(super) fn pack(self, src: &[f32], dst: &mut [u8]) {
            #[inline]
            fn clean(s: f32) -> f32 {
                if s.is_finite() { s.clamp(-1.0, 1.0) } else { 0.0 }
            }
            match self {
                Self::F32 => {
                    for (i, &s) in src.iter().enumerate() {
                        let b = clean(s).to_le_bytes();
                        let off = i * 4;
                        dst[off..off + 4].copy_from_slice(&b);
                    }
                }
                Self::I16 => {
                    for (i, &s) in src.iter().enumerate() {
                        let q = (clean(s) * 32_767.0).round() as i16;
                        let b = q.to_le_bytes();
                        let off = i * 2;
                        dst[off..off + 2].copy_from_slice(&b);
                    }
                }
                Self::I24 => {
                    for (i, &s) in src.iter().enumerate() {
                        let q = (clean(s) * 8_388_607.0).round() as i32;
                        let b = q.to_le_bytes();
                        let off = i * 3;
                        dst[off] = b[0];
                        dst[off + 1] = b[1];
                        dst[off + 2] = b[2];
                    }
                }
                Self::I32 => {
                    for (i, &s) in src.iter().enumerate() {
                        let q = (clean(s) as f64 * 2_147_483_647.0).round() as i32;
                        let b = q.to_le_bytes();
                        let off = i * 4;
                        dst[off..off + 4].copy_from_slice(&b);
                    }
                }
            }
        }

        pub(super) fn unpack(&self, src: &[u8], dst: &mut [f32]) {
            match self {
                Self::F32 => {
                    let (chunks, _) = src.as_chunks::<4>();
                    for (out, chunk) in dst.iter_mut().zip(chunks) {
                        let v = f32::from_le_bytes(*chunk);
                        *out = if v.is_finite() { v } else { 0.0 };
                    }
                }
                Self::I16 => {
                    const INV_I16: f32 = 1.0 / 32_768.0;
                    let (chunks, _) = src.as_chunks::<2>();
                    for (out, chunk) in dst.iter_mut().zip(chunks) {
                        let q = i16::from_le_bytes(*chunk);
                        *out = q as f32 * INV_I16;
                    }
                }
                Self::I24 => {
                    const INV_I24: f64 = 1.0 / 8_388_608.0;
                    let (chunks, _) = src.as_chunks::<3>();
                    for (out, chunk) in dst.iter_mut().zip(chunks) {
                        let u = ((chunk[0] as u32) << 8)
                            | ((chunk[1] as u32) << 16)
                            | ((chunk[2] as u32) << 24);
                        let q = (u as i32) >> 8;
                        *out = (q as f64 * INV_I24) as f32;
                    }
                }
                Self::I32 => {
                    const INV_I32: f64 = 1.0 / 2_147_483_648.0;
                    let (chunks, _) = src.as_chunks::<4>();
                    for (out, chunk) in dst.iter_mut().zip(chunks) {
                        let q = i32::from_le_bytes(*chunk);
                        *out = (q as f64 * INV_I32) as f32;
                    }
                }
            }
        }
    }

    /// Compute a valid `IAudioClient3::InitializeSharedAudioStream` period in frames:
    /// `min_p.max(128).min(default_p)`, aligned to a multiple of `fundamental_p` (if `> 0`)
    /// and clamped to `[min_p, max_p]`.
    pub(super) fn choose_shared_period(
        default_p: u32,
        fundamental_p: u32,
        min_p: u32,
        max_p: u32,
    ) -> Option<u32> {
        if min_p == 0 || max_p == 0 || min_p > max_p {
            return None;
        }
        let upper = if default_p >= min_p {
            default_p.min(max_p)
        } else {
            max_p
        };
        let mut chosen = min_p.max(128).min(upper);
        if fundamental_p > 0 {
            let up = chosen.div_ceil(fundamental_p).saturating_mul(fundamental_p);
            if up >= min_p && up <= upper {
                chosen = up;
            } else {
                let down = (chosen / fundamental_p).saturating_mul(fundamental_p);
                if down >= min_p && down <= max_p {
                    chosen = down;
                } else {
                    chosen = min_p;
                }
            }
        }
        Some(chosen.clamp(min_p, max_p))
    }

    /// Returns `true` when Windows Sound Panel -> Communications -> "When Windows detects
    /// communications activity" is set to "Do nothing" (`UserDuckingPreference == 3`), meaning
    /// `AudioCategory_Communications` will never duck other apps' volume.
    pub fn get_windows_ducking_disabled() -> bool {
        unsafe {
            let subkey = wide("Software\\Microsoft\\Multimedia\\Audio");
            let val_name = wide("UserDuckingPreference");
            let mut hkey: HKEY = null_mut();
            if RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_READ, &mut hkey) != 0 {
                return false;
            }
            let mut ty: u32 = 0;
            let mut data: u32 = 0;
            let mut cb: u32 = std::mem::size_of::<u32>() as u32;
            let rc = RegQueryValueExW(
                hkey,
                val_name.as_ptr(),
                null_mut(),
                &mut ty,
                (&mut data as *mut u32).cast(),
                &mut cb,
            );
            RegCloseKey(hkey);
            rc == 0 && ty == REG_DWORD && data == 3
        }
    }

    /// Set Windows Sound Panel -> Communications -> "When Windows detects communications activity"
    /// to "Do nothing" (`REG_DWORD = 3` at `HKCU\Software\Microsoft\Multimedia\Audio\UserDuckingPreference`).
    #[allow(dead_code)]
    pub fn set_windows_ducking_disabled() -> Result<(), String> {
        unsafe {
            let subkey = wide("Software\\Microsoft\\Multimedia\\Audio");
            let val_name = wide("UserDuckingPreference");
            let mut hkey: HKEY = null_mut();
            let st = RegCreateKeyExW(
                HKEY_CURRENT_USER,
                subkey.as_ptr(),
                0,
                null(),
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                null(),
                &mut hkey,
                null_mut(),
            );
            if st != 0 {
                return Err(format!("Could not open Windows audio ducking registry key (err {st})."));
            }
            let val: u32 = 3;
            let bytes = val.to_le_bytes();
            let wr = RegSetValueExW(
                hkey,
                val_name.as_ptr(),
                0,
                REG_DWORD,
                bytes.as_ptr(),
                bytes.len() as u32,
            );
            RegCloseKey(hkey);
            if wr != 0 {
                return Err(format!("Could not write UserDuckingPreference (err {wr})."));
            }
            Ok(())
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum WasapiRenderMode {
        /// Shared-mode WASAPI stream tagged `AudioCategory_Communications`. Windows 11 Process
        /// Loopback (`VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK`, used by Discord Whole-Screen Share)
        /// excludes Communications streams while OBS/soundboards can still share the device.
        SharedCommunications,
        /// Hardware-direct WASAPI Exclusive Mode. Bypasses the Windows shared audio engine
        /// completely (never ducks other apps and invisible to both Process and device loopback),
        /// but locks the endpoint exclusively.
        Exclusive,
    }

    #[derive(Clone, Copy, Debug)]
    pub struct WasapiFormatInfo {
        pub sample_rate: u32,
        pub channels: usize,
        #[allow(dead_code)]
        pub low_latency_active: bool,
        #[allow(dead_code)]
        pub period_frames: u32,
    }

    /// Event-driven Windows WASAPI render stream used for isolated playback
    /// (Screen-Share Loopback Isolation) and low-latency `IAudioClient3` shared output.
    pub struct WasapiOutputStream {
        stop: Arc<AtomicBool>,
        stop_ev: Arc<WinEvent>,
        thread: Option<std::thread::JoinHandle<()>>,
        pub format: WasapiFormatInfo,
        pub mode: WasapiRenderMode,
        #[allow(dead_code)]
        pub shared_normal: bool,
    }

    impl Drop for WasapiOutputStream {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
            self.stop_ev.signal();
            if let Some(h) = self.thread.take() {
                let _ = h.join();
            }
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum AudioClientLevel {
        V3,
        V2,
        V1,
    }

    unsafe fn activate_audio_client(dev_ptr: *mut std::ffi::c_void, iid: &GUID) -> Result<ComPtr, i32> {
        let dev_vtbl = *(dev_ptr as *const *const usize);
        let activate: unsafe extern "system" fn(
            *mut std::ffi::c_void,
            *const GUID,
            u32,
            *mut std::ffi::c_void,
            *mut *mut std::ffi::c_void,
        ) -> i32 = std::mem::transmute(*dev_vtbl.add(3));
        let mut raw: *mut std::ffi::c_void = null_mut();
        let hr = activate(dev_ptr, iid, CLSCTX_ALL, null_mut(), &mut raw);
        if hr < 0 || raw.is_null() {
            Err(hr)
        } else {
            Ok(ComPtr(raw))
        }
    }

    unsafe fn activate_best_audio_client(
        dev_ptr: *mut std::ffi::c_void,
        try_v3: bool,
        allow_v1: bool,
    ) -> Result<(ComPtr, AudioClientLevel), i32> {
        if try_v3 {
            if let Ok(ac) = activate_audio_client(dev_ptr, &IID_IAUDIO_CLIENT3) {
                return Ok((ac, AudioClientLevel::V3));
            }
        }
        match activate_audio_client(dev_ptr, &IID_IAUDIO_CLIENT2) {
            Ok(ac) => Ok((ac, AudioClientLevel::V2)),
            Err(e2) => {
                if allow_v1 {
                    activate_audio_client(dev_ptr, &IID_IAUDIO_CLIENT).map(|ac| (ac, AudioClientLevel::V1))
                } else {
                    Err(e2)
                }
            }
        }
    }

    /// Resolve an active `IMMDevice` by CPAL device ID or Windows default endpoint (`data_flow`:
    /// `0` = `eRender`, `1` = `eCapture`; `eConsole = 0`). Returns `(enumerator, device)`.
    unsafe fn open_mm_device(cpal_device_id: Option<&str>, data_flow: u32) -> Result<(ComPtr, ComPtr), i32> {
        let mut enum_raw: *mut std::ffi::c_void = null_mut();
        let hr = CoCreateInstance(
            &CLSID_MM_DEVICE_ENUMERATOR,
            null_mut(),
            CLSCTX_ALL,
            &IID_IMM_DEVICE_ENUMERATOR,
            &mut enum_raw,
        );
        if hr < 0 || enum_raw.is_null() {
            return Err(hr);
        }
        let enum_ptr = ComPtr(enum_raw);
        let enum_vtbl = *(enum_ptr.0 as *const *const usize);
        let mut dev_raw: *mut std::ffi::c_void = null_mut();
        let hr_dev = if let Some(id) = cpal_device_id.map(|s| s.strip_prefix("wasapi:").unwrap_or(s)).filter(|s| !s.is_empty()) {
            let get_device: unsafe extern "system" fn(
                *mut std::ffi::c_void,
                *const u16,
                *mut *mut std::ffi::c_void,
            ) -> i32 = std::mem::transmute(*enum_vtbl.add(5));
            let wid = wide(id);
            get_device(enum_ptr.0, wid.as_ptr(), &mut dev_raw)
        } else {
            let get_default: unsafe extern "system" fn(
                *mut std::ffi::c_void,
                u32,
                u32,
                *mut *mut std::ffi::c_void,
            ) -> i32 = std::mem::transmute(*enum_vtbl.add(4));
            get_default(enum_ptr.0, data_flow, 0, &mut dev_raw)
        };
        if hr_dev < 0 || dev_raw.is_null() {
            return Err(hr_dev);
        }
        Ok((enum_ptr, ComPtr(dev_raw)))
    }

    unsafe fn is_mm_device_active(dev: &ComPtr) -> bool {
        let dev_vtbl = *(dev.0 as *const *const usize);
        let get_state: unsafe extern "system" fn(*mut std::ffi::c_void, *mut u32) -> i32 =
            std::mem::transmute(*dev_vtbl.add(6));
        let mut state = 0u32;
        get_state(dev.0, &mut state) >= 0 && state == 1
    }

    /// Initialize an event-driven shared WASAPI stream, preferring `IAudioClient3::InitializeSharedAudioStream`
    /// when `low_latency_shared` is `true` and `IAudioClient3` is available, falling back cleanly to
    /// standard `IAudioClient::Initialize` on failure. Returns `(low_latency_active, period_frames)`.
    unsafe fn init_shared_event_stream(
        ac: &ComPtr,
        level: AudioClientLevel,
        mix_raw: *const u8,
        sample_rate: u32,
        low_latency_shared: bool,
    ) -> Result<(bool, u32), i32> {
        let ac_vtbl = *(ac.0 as *const *const usize);
        let initialize: unsafe extern "system" fn(
            *mut std::ffi::c_void,
            i32,
            u32,
            i64,
            i64,
            *const u8,
            *const GUID,
        ) -> i32 = std::mem::transmute(*ac_vtbl.add(3));
        let get_period: unsafe extern "system" fn(*mut std::ffi::c_void, *mut i64, *mut i64) -> i32 =
            std::mem::transmute(*ac_vtbl.add(9));

        let mut default_p = 0u32;
        if low_latency_shared && level == AudioClientLevel::V3 {
            let get_shared_period: unsafe extern "system" fn(
                *mut std::ffi::c_void,
                *const u8,
                *mut u32,
                *mut u32,
                *mut u32,
                *mut u32,
            ) -> i32 = std::mem::transmute(*ac_vtbl.add(18));
            let init_shared_stream: unsafe extern "system" fn(
                *mut std::ffi::c_void,
                u32,
                u32,
                *const u8,
                *const GUID,
            ) -> i32 = std::mem::transmute(*ac_vtbl.add(20));

            let mut fund_p = 0u32;
            let mut min_p = 0u32;
            let mut max_p = 0u32;
            if get_shared_period(ac.0, mix_raw, &mut default_p, &mut fund_p, &mut min_p, &mut max_p) >= 0 {
                if let Some(chosen_period) = choose_shared_period(default_p, fund_p, min_p, max_p) {
                    // Only engage IAudioClient3::InitializeSharedAudioStream when it genuinely achieves
                    // a lower period than the default engine period (avoids false `· LL` badges).
                    if (default_p == 0 || chosen_period < default_p)
                        && init_shared_stream(
                            ac.0,
                            AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                            chosen_period,
                            mix_raw,
                            null(),
                        ) >= 0
                    {
                        return Ok((true, chosen_period));
                    }
                }
            }
        }

        let mut def_hns = 100_000i64;
        let mut min_hns = 30_000i64;
        let _ = get_period(ac.0, &mut def_hns, &mut min_hns);

        let mut hr_init = initialize(
            ac.0,
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
            0,
            0,
            mix_raw,
            null(),
        );
        if hr_init < 0 {
            hr_init = initialize(
                ac.0,
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                def_hns.max(100_000),
                0,
                mix_raw,
                null(),
            );
        }
        if hr_init < 0 {
            return Err(hr_init);
        }
        let period_frames = if default_p > 0 {
            default_p
        } else {
            ((def_hns.max(0) as f64 * sample_rate as f64) / 10_000_000.0).round() as u32
        };
        Ok((false, period_frames))
    }

    fn format_wasapi_hr(hr: i32, mode: WasapiRenderMode, shared_normal: bool) -> String {
        match hr {
            AUDCLNT_E_EXCLUSIVE_MODE_NOT_ALLOWED => {
                "Exclusive Mode is disabled for this device in Windows Sound Panel (Advanced tab)".into()
            }
            AUDCLNT_E_DEVICE_IN_USE => "Another application is already using this device exclusively".into(),
            AUDCLNT_E_DEVICE_INVALIDATED => "Audio device was disconnected or invalidated".into(),
            _ if shared_normal => {
                format!("WASAPI Shared mode unavailable (HRESULT 0x{:08X})", hr as u32)
            }
            _ => match mode {
                WasapiRenderMode::Exclusive => {
                    format!("WASAPI Exclusive Mode unavailable (HRESULT 0x{:08X})", hr as u32)
                }
                WasapiRenderMode::SharedCommunications => {
                    format!("WASAPI Shared Communications mode unavailable (HRESULT 0x{:08X})", hr as u32)
                }
            },
        }
    }

    unsafe fn parse_mix_format(mix_ptr: *const u8) -> Result<(WasapiFormatInfo, SamplePacking), String> {
        let wf = std::ptr::read_unaligned(mix_ptr as *const WaveFormatEx);
        let sr = wf.n_samples_per_sec;
        let ch = wf.n_channels as usize;
        let bits = wf.w_bits_per_sample;
        let tag = wf.w_format_tag;
        let cb_size = wf.cb_size;
        if sr == 0 || ch == 0 {
            return Err("Invalid WASAPI mix format".into());
        }
        let packing = if tag == 3 && bits == 32 {
            SamplePacking::F32
        } else if tag == 1 {
            match bits {
                16 => SamplePacking::I16,
                24 => SamplePacking::I24,
                32 => SamplePacking::I32,
                _ => return Err(format!("Unsupported WASAPI PCM mix bit depth ({bits}-bit)")),
            }
        } else if tag == 0xFFFE && cb_size >= 22 {
            let ext = std::ptr::read_unaligned(mix_ptr as *const WaveFormatExtensible);
            let sub = ext.sub_format;
            if guid_eq(&sub, &KSDATAFORMAT_SUBTYPE_IEEE_FLOAT) && bits == 32 {
                SamplePacking::F32
            } else if guid_eq(&sub, &KSDATAFORMAT_SUBTYPE_PCM) {
                match bits {
                    16 => SamplePacking::I16,
                    24 => SamplePacking::I24,
                    32 => SamplePacking::I32,
                    _ => return Err(format!("Unsupported WASAPI extensible PCM bit depth ({bits}-bit)")),
                }
            } else {
                return Err("Unsupported WASAPI extensible mix subformat".into());
            }
        } else {
            return Err(format!("Unsupported WASAPI mix format tag 0x{tag:04X}"));
        };
        let block_align = wf.n_block_align;
        if block_align as usize != ch.saturating_mul(packing.bytes_per_sample()) {
            return Err(format!(
                "Unexpected WASAPI block alignment ({block_align} bytes for {} ch × {} B)",
                ch,
                packing.bytes_per_sample()
            ));
        }
        Ok((
            WasapiFormatInfo {
                sample_rate: sr,
                channels: ch,
                low_latency_active: false,
                period_frames: 0,
            },
            packing,
        ))
    }

    impl WasapiOutputStream {
        /// Start an isolated Windows WASAPI render stream on `cpal_device_id`.
        /// `make_cb` receives `(sample_rate, channels)` and returns the render callback that fills
        /// interleaved `f32` frames (`-1.0..=1.0`).
        pub fn start<F, E>(
            cpal_device_id: &str,
            preferred_rate: u32,
            mode: WasapiRenderMode,
            make_cb: F,
            on_error: E,
        ) -> Result<Self, String>
        where
            F: FnOnce(u32, usize) -> Box<dyn FnMut(&mut [f32]) + Send> + Send + 'static,
            E: Fn(String) + Send + 'static,
        {
            Self::start_with_opts(cpal_device_id, preferred_rate, mode, false, make_cb, on_error)
        }

        /// Start a Windows WASAPI render stream with optional `IAudioClient3` low-latency shared mode.
        #[allow(dead_code)]
        pub fn start_with_opts<F, E>(
            cpal_device_id: &str,
            preferred_rate: u32,
            mode: WasapiRenderMode,
            low_latency_shared: bool,
            make_cb: F,
            on_error: E,
        ) -> Result<Self, String>
        where
            F: FnOnce(u32, usize) -> Box<dyn FnMut(&mut [f32]) + Send> + Send + 'static,
            E: Fn(String) + Send + 'static,
        {
            Self::start_internal(
                cpal_device_id,
                preferred_rate,
                mode,
                false,
                low_latency_shared,
                make_cb,
                on_error,
            )
        }

        /// Start a standard non-isolated shared WASAPI render stream (`AudioCategory_Other`, no RAW),
        /// optionally using `IAudioClient3` low-latency shared mode (`InitializeSharedAudioStream`).
        #[allow(dead_code)]
        pub fn start_shared_normal<F, E>(
            cpal_device_id: &str,
            preferred_rate: u32,
            low_latency_shared: bool,
            make_cb: F,
            on_error: E,
        ) -> Result<Self, String>
        where
            F: FnOnce(u32, usize) -> Box<dyn FnMut(&mut [f32]) + Send> + Send + 'static,
            E: Fn(String) + Send + 'static,
        {
            Self::start_internal(
                cpal_device_id,
                preferred_rate,
                WasapiRenderMode::SharedCommunications,
                true,
                low_latency_shared,
                make_cb,
                on_error,
            )
        }

        fn start_internal<F, E>(
            cpal_device_id: &str,
            preferred_rate: u32,
            mode: WasapiRenderMode,
            shared_normal: bool,
            low_latency_shared: bool,
            make_cb: F,
            on_error: E,
        ) -> Result<Self, String>
        where
            F: FnOnce(u32, usize) -> Box<dyn FnMut(&mut [f32]) + Send> + Send + 'static,
            E: Fn(String) + Send + 'static,
        {
            let raw_id = cpal_device_id.strip_prefix("wasapi:").unwrap_or(cpal_device_id).to_string();
            let stop = Arc::new(AtomicBool::new(false));
            let stop_ev = Arc::new(WinEvent::new().ok_or_else(|| "Could not create WASAPI stop event".to_string())?);
            let (tx, rx) = mpsc::sync_channel::<Result<WasapiFormatInfo, String>>(1);

            let stop_t = stop.clone();
            let stop_ev_t = stop_ev.clone();
            let is_shared = shared_normal || mode == WasapiRenderMode::SharedCommunications;
            let thread_name = if shared_normal {
                "mic_filter_wasapi_shared"
            } else {
                match mode {
                    WasapiRenderMode::SharedCommunications => "mic_filter_wasapi_comm",
                    WasapiRenderMode::Exclusive => "mic_filter_wasapi_excl",
                }
            };
            let thread = std::thread::Builder::new()
                .name(thread_name.into())
                .spawn(move || unsafe {
                    const RPC_E_CHANGED_MODE: i32 = -2_147_417_850;
                    let hr_com = CoInitializeEx(null(), COINIT_MULTITHREADED as u32);
                    if hr_com < 0 && hr_com != RPC_E_CHANGED_MODE {
                        let _ = tx.send(Err(format!("COM init failed (0x{:08X})", hr_com as u32)));
                        return;
                    }
                    let _com = ComInit(hr_com >= 0);
                    let _rt = boost_audio_thread_priority();
                    enable_denormals_ftz_daz();

                    // 1. Open IMMDevice by ID and verify active
                    let (enum_ptr, dev) = match open_mm_device(Some(&raw_id), 0) {
                        Ok(pair) => pair,
                        Err(hr) => {
                            let _ = tx.send(Err(format_wasapi_hr(hr, mode, shared_normal)));
                            return;
                        }
                    };
                    if !is_mm_device_active(&dev) {
                        let _ = tx.send(Err("Target output device is not active".into()));
                        return;
                    }

                    let Some(audio_ev) = WinEvent::new() else {
                        let _ = tx.send(Err("Could not create WASAPI buffer event".into()));
                        return;
                    };

                    // 2. Activate IAudioClient3/2/1 and initialize
                    let (ac, mut fmt_info, packing) = if is_shared {
                        let (ac, level) = match activate_best_audio_client(dev.0, low_latency_shared, shared_normal) {
                            Ok(pair) => pair,
                            Err(e) => {
                                let _ = tx.send(Err(format_wasapi_hr(e, mode, shared_normal)));
                                return;
                            }
                        };
                        let ac_vtbl = *(ac.0 as *const *const usize);
                        let get_mix_format: unsafe extern "system" fn(*mut std::ffi::c_void, *mut *mut u8) -> i32 =
                            std::mem::transmute(*ac_vtbl.add(8));

                        if level != AudioClientLevel::V1 {
                            let set_props: unsafe extern "system" fn(
                                *mut std::ffi::c_void,
                                *const AudioClientProperties,
                            ) -> i32 = std::mem::transmute(*ac_vtbl.add(16));
                            if shared_normal {
                                let props = AudioClientProperties {
                                    cb_size: std::mem::size_of::<AudioClientProperties>() as u32,
                                    b_is_offload: 0,
                                    e_category: AUDIO_CATEGORY_OTHER,
                                    options: AUDCLNT_STREAMOPTIONS_NONE,
                                };
                                let _ = set_props(ac.0, &props);
                            } else {
                                // Tag as AudioCategory_Communications (with RAW if supported so Windows APOs
                                // do not alter Mic Filter's DSP chain).
                                let mut props = AudioClientProperties {
                                    cb_size: std::mem::size_of::<AudioClientProperties>() as u32,
                                    b_is_offload: 0,
                                    e_category: AUDIO_CATEGORY_COMMUNICATIONS,
                                    options: AUDCLNT_STREAMOPTIONS_RAW,
                                };
                                let mut hr_props = set_props(ac.0, &props);
                                if hr_props < 0 {
                                    props.options = AUDCLNT_STREAMOPTIONS_NONE;
                                    hr_props = set_props(ac.0, &props);
                                }
                                if hr_props < 0 {
                                    let _ = tx.send(Err(format_wasapi_hr(hr_props, mode, shared_normal)));
                                    return;
                                }
                            }
                        }

                        let mut mix_raw: *mut u8 = null_mut();
                        let hr_mix = get_mix_format(ac.0, &mut mix_raw);
                        if hr_mix < 0 || mix_raw.is_null() {
                            let _ = tx.send(Err(format_wasapi_hr(hr_mix, mode, shared_normal)));
                            return;
                        }
                        let _mix_guard = CoTaskMemGuard(mix_raw);
                        let (mut fmt_info, packing) = match parse_mix_format(mix_raw) {
                            Ok(parsed) => parsed,
                            Err(e) => {
                                let _ = tx.send(Err(e));
                                return;
                            }
                        };

                        let (low_latency_active, period_frames) = match init_shared_event_stream(
                            &ac,
                            level,
                            mix_raw,
                            fmt_info.sample_rate,
                            low_latency_shared,
                        ) {
                            Ok(res) => res,
                            Err(hr_init) => {
                                let _ = tx.send(Err(format_wasapi_hr(hr_init, mode, shared_normal)));
                                return;
                            }
                        };
                        fmt_info.low_latency_active = low_latency_active;
                        fmt_info.period_frames = period_frames;
                        (ac, fmt_info, packing)
                    } else {
                        let mut ac = match activate_audio_client(dev.0, &IID_IAUDIO_CLIENT) {
                            Ok(c) => c,
                            Err(e) => {
                                let _ = tx.send(Err(format_wasapi_hr(e, mode, shared_normal)));
                                return;
                            }
                        };
                        let ac_vtbl = *(ac.0 as *const *const usize);
                        let is_supported: unsafe extern "system" fn(
                            *mut std::ffi::c_void,
                            i32,
                            *const u8,
                            *mut *mut u8,
                        ) -> i32 = std::mem::transmute(*ac_vtbl.add(7));
                        let get_period: unsafe extern "system" fn(*mut std::ffi::c_void, *mut i64, *mut i64) -> i32 =
                            std::mem::transmute(*ac_vtbl.add(9));

                        let mut def_hns = 100_000i64; // 10 ms default
                        let mut min_hns = 30_000i64;
                        let _ = get_period(ac.0, &mut def_hns, &mut min_hns);
                        let period_hns = def_hns.max(min_hns).max(20_000);

                        let mut candidates = Vec::with_capacity(24);
                        for sr in [preferred_rate, 48_000, 44_100] {
                            if sr == 0 || candidates.iter().any(|&(r, _, _, _)| r == sr) {
                                continue;
                            }
                            // Prefer 24-in-24, then 24-in-32 (widely required by USB DACs/VB-Cable), then 16/32
                            candidates.push((sr, 2u16, 24u16, 24u16));
                            candidates.push((sr, 2u16, 32u16, 24u16));
                            candidates.push((sr, 2u16, 16u16, 16u16));
                            candidates.push((sr, 2u16, 32u16, 32u16));
                            candidates.push((sr, 1u16, 24u16, 24u16));
                            candidates.push((sr, 1u16, 32u16, 24u16));
                            candidates.push((sr, 1u16, 16u16, 16u16));
                            candidates.push((sr, 1u16, 32u16, 32u16));
                        }
                        let mut chosen: Option<(WaveFormatExtensible, WasapiFormatInfo, SamplePacking)> = None;
                        for (sr, ch, container_bits, valid_bits) in candidates {
                            let wf = WaveFormatExtensible::pcm_with_valid(sr, ch, container_bits, valid_bits);
                            let r = is_supported(
                                ac.0,
                                AUDCLNT_SHAREMODE_EXCLUSIVE,
                                &wf as *const _ as *const u8,
                                null_mut(),
                            );
                            if r == 0 {
                                let pack = match container_bits {
                                    32 => SamplePacking::I32,
                                    24 => SamplePacking::I24,
                                    _ => SamplePacking::I16,
                                };
                                chosen = Some((
                                    wf,
                                    WasapiFormatInfo {
                                        sample_rate: sr,
                                        channels: ch as usize,
                                        low_latency_active: false,
                                        period_frames: 0,
                                    },
                                    pack,
                                ));
                                break;
                            }
                        }
                        let Some((wf, fmt_info, packing)) = chosen else {
                            let _ = tx.send(Err("No supported WASAPI Exclusive PCM format found".into()));
                            return;
                        };

                        let initialize: unsafe extern "system" fn(
                            *mut std::ffi::c_void,
                            i32,
                            u32,
                            i64,
                            i64,
                            *const u8,
                            *const GUID,
                        ) -> i32 = std::mem::transmute(*ac_vtbl.add(3));
                        let get_buf_size: unsafe extern "system" fn(*mut std::ffi::c_void, *mut u32) -> i32 =
                            std::mem::transmute(*ac_vtbl.add(4));

                        let mut hr_init = initialize(
                            ac.0,
                            AUDCLNT_SHAREMODE_EXCLUSIVE,
                            AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                            period_hns,
                            period_hns,
                            &wf as *const _ as *const u8,
                            null(),
                        );
                        if hr_init == AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED {
                            let mut aligned_frames = 0u32;
                            if get_buf_size(ac.0, &mut aligned_frames) >= 0 && aligned_frames > 0 {
                                let aligned_hns = ((10_000_000.0 * aligned_frames as f64
                                    / fmt_info.sample_rate as f64)
                                    + 0.5) as i64;
                                drop(ac);
                                match activate_audio_client(dev.0, &IID_IAUDIO_CLIENT) {
                                    Ok(fresh) => {
                                        ac = fresh;
                                        let vtbl2 = *(ac.0 as *const *const usize);
                                        let init2: unsafe extern "system" fn(
                                            *mut std::ffi::c_void,
                                            i32,
                                            u32,
                                            i64,
                                            i64,
                                            *const u8,
                                            *const GUID,
                                        ) -> i32 = std::mem::transmute(*vtbl2.add(3));
                                        hr_init = init2(
                                            ac.0,
                                            AUDCLNT_SHAREMODE_EXCLUSIVE,
                                            AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                                            aligned_hns,
                                            aligned_hns,
                                            &wf as *const _ as *const u8,
                                            null(),
                                        );
                                    }
                                    Err(e) => {
                                        let _ = tx.send(Err(format_wasapi_hr(e, mode, shared_normal)));
                                        return;
                                    }
                                }
                            }
                        }
                        if hr_init < 0 {
                            let _ = tx.send(Err(format_wasapi_hr(hr_init, mode, shared_normal)));
                            return;
                        }
                        (ac, fmt_info, packing)
                    };

                    // 3. Wire event handle, render client, and pre-fill initial silence buffer
                    let ac_vtbl = *(ac.0 as *const *const usize);
                    let get_buf_size: unsafe extern "system" fn(*mut std::ffi::c_void, *mut u32) -> i32 =
                        std::mem::transmute(*ac_vtbl.add(4));
                    let get_padding: unsafe extern "system" fn(*mut std::ffi::c_void, *mut u32) -> i32 =
                        std::mem::transmute(*ac_vtbl.add(6));
                    let start_fn: unsafe extern "system" fn(*mut std::ffi::c_void) -> i32 =
                        std::mem::transmute(*ac_vtbl.add(10));
                    let stop_fn: unsafe extern "system" fn(*mut std::ffi::c_void) -> i32 =
                        std::mem::transmute(*ac_vtbl.add(11));
                    let set_ev_fn: unsafe extern "system" fn(*mut std::ffi::c_void, HANDLE) -> i32 =
                        std::mem::transmute(*ac_vtbl.add(13));
                    let get_svc_fn: unsafe extern "system" fn(
                        *mut std::ffi::c_void,
                        *const GUID,
                        *mut *mut std::ffi::c_void,
                    ) -> i32 = std::mem::transmute(*ac_vtbl.add(14));

                    let mut buf_frames = 0u32;
                    if get_buf_size(ac.0, &mut buf_frames) < 0 || buf_frames == 0 {
                        let _ = tx.send(Err("WASAPI GetBufferSize failed".into()));
                        return;
                    }
                    if fmt_info.period_frames == 0 {
                        fmt_info.period_frames = buf_frames;
                    }
                    if set_ev_fn(ac.0, audio_ev.0) < 0 {
                        let _ = tx.send(Err("WASAPI SetEventHandle failed".into()));
                        return;
                    }
                    let mut rc_raw: *mut std::ffi::c_void = null_mut();
                    let hr_svc = get_svc_fn(ac.0, &IID_IAUDIO_RENDER_CLIENT, &mut rc_raw);
                    if hr_svc < 0 || rc_raw.is_null() {
                        let _ = tx.send(Err(format_wasapi_hr(hr_svc, mode, shared_normal)));
                        return;
                    }
                    let rc = ComPtr(rc_raw);
                    let rc_vtbl = *(rc.0 as *const *const usize);
                    let get_buffer: unsafe extern "system" fn(*mut std::ffi::c_void, u32, *mut *mut u8) -> i32 =
                        std::mem::transmute(*rc_vtbl.add(3));
                    let release_buffer: unsafe extern "system" fn(*mut std::ffi::c_void, u32, u32) -> i32 =
                        std::mem::transmute(*rc_vtbl.add(4));

                    // Build render callback BEFORE Start() so the very first buffer event is never delayed
                    let mut fill_cb = make_cb(fmt_info.sample_rate, fmt_info.channels);

                    let bytes_per_sample = packing.bytes_per_sample();
                    let max_samples = buf_frames as usize * fmt_info.channels;
                    let max_bytes = max_samples * bytes_per_sample;
                    let mut p_data: *mut u8 = null_mut();
                    if get_buffer(rc.0, buf_frames, &mut p_data) >= 0 && !p_data.is_null() {
                        std::ptr::write_bytes(p_data, 0, max_bytes);
                        let flags = if is_shared { AUDCLNT_BUFFERFLAGS_SILENT } else { 0 };
                        let _ = release_buffer(rc.0, buf_frames, flags);
                    }
                    let hr_start = start_fn(ac.0);
                    if hr_start < 0 {
                        drop(rc);
                        drop(ac);
                        let _ = tx.send(Err(format_wasapi_hr(hr_start, mode, shared_normal)));
                        return;
                    }

                    let _ = tx.send(Ok(fmt_info));

                    let mut f32_buf = vec![0.0f32; max_samples];
                    let handles = [stop_ev_t.0, audio_ev.0];
                    const WAIT_TIMEOUT_U32: u32 = 0x0000_0102;
                    let mut consecutive_timeouts: u32 = 0;
                    while !stop_t.load(Ordering::Acquire) {
                        let wait = WaitForMultipleObjects(2, handles.as_ptr(), 0, 200);
                        if wait == 0 || stop_t.load(Ordering::Acquire) {
                            break;
                        }
                        if wait == WAIT_TIMEOUT_U32 {
                            consecutive_timeouts = consecutive_timeouts.saturating_add(1);
                            if consecutive_timeouts >= 15 {
                                if !stop_t.load(Ordering::Acquire) {
                                    on_error("WASAPI output stream stalled (no buffer events)".into());
                                }
                                break;
                            }
                            continue;
                        }
                        if wait != 1 {
                            if !stop_t.load(Ordering::Acquire) {
                                on_error(format!("WASAPI output wait failed (code 0x{wait:08X})"));
                            }
                            break;
                        }
                        consecutive_timeouts = 0;
                        let frames_to_write = if is_shared {
                            let mut pad = 0u32;
                            let hr_pad = get_padding(ac.0, &mut pad);
                            if hr_pad < 0 {
                                if !stop_t.load(Ordering::Acquire) {
                                    on_error(format_wasapi_hr(hr_pad, mode, shared_normal));
                                }
                                break;
                            }
                            let avail = buf_frames.saturating_sub(pad);
                            if avail == 0 {
                                continue;
                            }
                            avail
                        } else {
                            buf_frames
                        };
                        let mut ptr: *mut u8 = null_mut();
                        let hr_gb = get_buffer(rc.0, frames_to_write, &mut ptr);
                        if hr_gb == AUDCLNT_E_BUFFER_TOO_LARGE {
                            continue;
                        }
                        if hr_gb < 0 || ptr.is_null() {
                            if !stop_t.load(Ordering::Acquire) {
                                on_error(format_wasapi_hr(hr_gb, mode, shared_normal));
                            }
                            break;
                        }
                        let sample_count = frames_to_write as usize * fmt_info.channels;
                        let byte_count = sample_count * bytes_per_sample;
                        let slice = &mut f32_buf[..sample_count];
                        fill_cb(slice);
                        let dst = std::slice::from_raw_parts_mut(ptr, byte_count);
                        packing.pack(slice, dst);
                        let hr_rb = release_buffer(rc.0, frames_to_write, 0);
                        if hr_rb < 0 && !stop_t.load(Ordering::Acquire) {
                            on_error(format_wasapi_hr(hr_rb, mode, shared_normal));
                            break;
                        }
                    }
                    let _ = stop_fn(ac.0);
                    // Release COM audio clients BEFORE `audio_ev` closes and BEFORE `CoUninitialize`.
                    drop(rc);
                    drop(ac);
                    drop(dev);
                    drop(enum_ptr);
                })
                .map_err(|e| format!("Could not spawn WASAPI output thread: {e}"))?;

            match rx.recv() {
                Ok(Ok(format)) => Ok(Self {
                    stop,
                    stop_ev,
                    thread: Some(thread),
                    format,
                    mode,
                    shared_normal,
                }),
                Ok(Err(e)) => {
                    let _ = thread.join();
                    Err(e)
                }
                Err(_) => {
                    let _ = thread.join();
                    Err("WASAPI output thread exited during setup".into())
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // Native WASAPI Capture (AUDCLNT_STREAMOPTIONS_RAW + IAudioClient3)
    // -----------------------------------------------------------------------
    #[allow(dead_code)]
    #[derive(Clone, Copy, Debug)]
    pub struct WasapiCaptureInfo {
        pub sample_rate: u32,
        pub channels: usize,
        pub raw_active: bool,
        pub low_latency_active: bool,
        pub period_frames: u32,
    }

    /// Event-driven native Windows WASAPI capture stream supporting `AUDCLNT_STREAMOPTIONS_RAW`
    /// (bypassing Windows capture APOs) and `IAudioClient3` low-latency shared mode.
    #[allow(dead_code)]
    pub struct WasapiInputStream {
        stop: Arc<AtomicBool>,
        stop_ev: Arc<WinEvent>,
        thread: Option<std::thread::JoinHandle<()>>,
        pub info: WasapiCaptureInfo,
    }

    impl Drop for WasapiInputStream {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
            self.stop_ev.signal();
            if let Some(h) = self.thread.take() {
                let _ = h.join();
            }
        }
    }

    impl WasapiInputStream {
        #[allow(dead_code)]
        pub fn start<F, E>(
            cpal_device_id: &str,
            raw_mode: bool,
            low_latency_shared: bool,
            make_cb: F,
            on_error: E,
        ) -> Result<Self, String>
        where
            F: FnOnce(WasapiCaptureInfo) -> Box<dyn FnMut(&[f32]) + Send> + Send + 'static,
            E: Fn(String) + Send + 'static,
        {
            let raw_id = cpal_device_id.strip_prefix("wasapi:").unwrap_or(cpal_device_id).to_string();
            let stop = Arc::new(AtomicBool::new(false));
            let stop_ev =
                Arc::new(WinEvent::new().ok_or_else(|| "Could not create WASAPI capture stop event".to_string())?);
            let (tx, rx) = mpsc::sync_channel::<Result<WasapiCaptureInfo, String>>(1);

            let stop_t = stop.clone();
            let stop_ev_t = stop_ev.clone();
            let thread = std::thread::Builder::new()
                .name("mic_filter_wasapi_in".into())
                .spawn(move || unsafe {
                    const RPC_E_CHANGED_MODE: i32 = -2_147_417_850;
                    let hr_com = CoInitializeEx(null(), COINIT_MULTITHREADED as u32);
                    if hr_com < 0 && hr_com != RPC_E_CHANGED_MODE {
                        let _ = tx.send(Err(format!("COM init failed (0x{:08X})", hr_com as u32)));
                        return;
                    }
                    let _com = ComInit(hr_com >= 0);
                    let _rt = boost_audio_thread_priority();
                    enable_denormals_ftz_daz();

                    let id_opt = if raw_id.is_empty() { None } else { Some(raw_id.as_str()) };
                    let (enum_ptr, dev) = match open_mm_device(id_opt, 1 /* eCapture */) {
                        Ok(pair) => pair,
                        Err(hr) => {
                            let _ = tx.send(Err(format!(
                                "WASAPI capture device unavailable (HRESULT 0x{:08X})",
                                hr as u32
                            )));
                            return;
                        }
                    };
                    if !is_mm_device_active(&dev) {
                        let _ = tx.send(Err("Target capture device is not active".into()));
                        return;
                    }

                    let Some(audio_ev) = WinEvent::new() else {
                        let _ = tx.send(Err("Could not create WASAPI capture buffer event".into()));
                        return;
                    };

                    // Activate IAudioClient3 -> IAudioClient2 -> IAudioClient
                    let (ac, level) = match activate_best_audio_client(dev.0, true, true) {
                        Ok(pair) => pair,
                        Err(hr) => {
                            let _ = tx.send(Err(format!(
                                "WASAPI capture Activate failed (HRESULT 0x{:08X})",
                                hr as u32
                            )));
                            return;
                        }
                    };
                    let ac_vtbl = *(ac.0 as *const *const usize);

                    // Optional AUDCLNT_STREAMOPTIONS_RAW via IAudioClient2::SetClientProperties
                    let mut raw_active = false;
                    if raw_mode && level != AudioClientLevel::V1 {
                        let set_props: unsafe extern "system" fn(
                            *mut std::ffi::c_void,
                            *const AudioClientProperties,
                        ) -> i32 = std::mem::transmute(*ac_vtbl.add(16));
                        let mut props = AudioClientProperties {
                            cb_size: std::mem::size_of::<AudioClientProperties>() as u32,
                            b_is_offload: 0,
                            e_category: AUDIO_CATEGORY_OTHER,
                            options: AUDCLNT_STREAMOPTIONS_RAW,
                        };
                        if set_props(ac.0, &props) >= 0 {
                            raw_active = true;
                        } else {
                            props.options = AUDCLNT_STREAMOPTIONS_NONE;
                            let _ = set_props(ac.0, &props);
                        }
                    }

                    let get_mix_format: unsafe extern "system" fn(*mut std::ffi::c_void, *mut *mut u8) -> i32 =
                        std::mem::transmute(*ac_vtbl.add(8));
                    let mut mix_raw: *mut u8 = null_mut();
                    let hr_mix = get_mix_format(ac.0, &mut mix_raw);
                    if hr_mix < 0 || mix_raw.is_null() {
                        let _ = tx.send(Err(format!(
                            "WASAPI capture GetMixFormat failed (HRESULT 0x{:08X})",
                            hr_mix as u32
                        )));
                        return;
                    }
                    let _mix_guard = CoTaskMemGuard(mix_raw);
                    let (fmt_info, packing) = match parse_mix_format(mix_raw) {
                        Ok(parsed) => parsed,
                        Err(e) => {
                            let _ = tx.send(Err(e));
                            return;
                        }
                    };

                    let (low_latency_active, mut period_frames) = match init_shared_event_stream(
                        &ac,
                        level,
                        mix_raw,
                        fmt_info.sample_rate,
                        low_latency_shared,
                    ) {
                        Ok(res) => res,
                        Err(hr_init) => {
                            let _ = tx.send(Err(format!(
                                "WASAPI capture Initialize failed (HRESULT 0x{:08X})",
                                hr_init as u32
                            )));
                            return;
                        }
                    };

                    let get_buf_size: unsafe extern "system" fn(*mut std::ffi::c_void, *mut u32) -> i32 =
                        std::mem::transmute(*ac_vtbl.add(4));
                    let start_fn: unsafe extern "system" fn(*mut std::ffi::c_void) -> i32 =
                        std::mem::transmute(*ac_vtbl.add(10));
                    let stop_fn: unsafe extern "system" fn(*mut std::ffi::c_void) -> i32 =
                        std::mem::transmute(*ac_vtbl.add(11));
                    let set_ev_fn: unsafe extern "system" fn(*mut std::ffi::c_void, HANDLE) -> i32 =
                        std::mem::transmute(*ac_vtbl.add(13));
                    let get_svc_fn: unsafe extern "system" fn(
                        *mut std::ffi::c_void,
                        *const GUID,
                        *mut *mut std::ffi::c_void,
                    ) -> i32 = std::mem::transmute(*ac_vtbl.add(14));

                    let mut buf_frames = 0u32;
                    if get_buf_size(ac.0, &mut buf_frames) < 0 || buf_frames == 0 {
                        let _ = tx.send(Err("WASAPI capture GetBufferSize failed".into()));
                        return;
                    }
                    if period_frames == 0 {
                        period_frames = buf_frames;
                    }
                    if set_ev_fn(ac.0, audio_ev.0) < 0 {
                        let _ = tx.send(Err("WASAPI capture SetEventHandle failed".into()));
                        return;
                    }
                    let mut cc_raw: *mut std::ffi::c_void = null_mut();
                    let hr_svc = get_svc_fn(ac.0, &IID_IAUDIO_CAPTURE_CLIENT, &mut cc_raw);
                    if hr_svc < 0 || cc_raw.is_null() {
                        let _ = tx.send(Err(format!(
                            "WASAPI GetService(IAudioCaptureClient) failed (HRESULT 0x{:08X})",
                            hr_svc as u32
                        )));
                        return;
                    }
                    let cc = ComPtr(cc_raw);
                    let cc_vtbl = *(cc.0 as *const *const usize);
                    let get_buffer: unsafe extern "system" fn(
                        *mut std::ffi::c_void,
                        *mut *mut u8,
                        *mut u32,
                        *mut u32,
                        *mut u64,
                        *mut u64,
                    ) -> i32 = std::mem::transmute(*cc_vtbl.add(3));
                    let release_buffer: unsafe extern "system" fn(*mut std::ffi::c_void, u32) -> i32 =
                        std::mem::transmute(*cc_vtbl.add(4));
                    let get_next_packet_size: unsafe extern "system" fn(*mut std::ffi::c_void, *mut u32) -> i32 =
                        std::mem::transmute(*cc_vtbl.add(5));

                    let info = WasapiCaptureInfo {
                        sample_rate: fmt_info.sample_rate,
                        channels: fmt_info.channels,
                        raw_active,
                        low_latency_active,
                        period_frames,
                    };
                    let mut on_data = make_cb(info);

                    let hr_start = start_fn(ac.0);
                    if hr_start < 0 {
                        drop(cc);
                        drop(ac);
                        let _ = tx.send(Err(format!(
                            "WASAPI capture Start failed (HRESULT 0x{:08X})",
                            hr_start as u32
                        )));
                        return;
                    }
                    let _ = tx.send(Ok(info));

                    let bytes_per_sample = packing.bytes_per_sample();
                    let mut f32_buf = vec![0.0f32; (buf_frames as usize).max(1024) * info.channels];
                    let handles = [stop_ev_t.0, audio_ev.0];
                    const WAIT_TIMEOUT_U32: u32 = 0x0000_0102;
                    let mut consecutive_timeouts: u32 = 0;

                    while !stop_t.load(Ordering::Acquire) {
                        let wait = WaitForMultipleObjects(2, handles.as_ptr(), 0, 200);
                        if wait == 0 || stop_t.load(Ordering::Acquire) {
                            break;
                        }
                        if wait == WAIT_TIMEOUT_U32 {
                            consecutive_timeouts = consecutive_timeouts.saturating_add(1);
                            if consecutive_timeouts >= 20 {
                                if !stop_t.load(Ordering::Acquire) {
                                    on_error("WASAPI capture stream stalled (no buffer events for 4 s)".into());
                                }
                                break;
                            }
                            continue;
                        }
                        if wait != 1 {
                            if !stop_t.load(Ordering::Acquire) {
                                on_error(format!("WASAPI capture wait failed (code 0x{wait:08X})"));
                            }
                            break;
                        }
                        consecutive_timeouts = 0;

                        let mut failed = false;
                        loop {
                            if stop_t.load(Ordering::Acquire) {
                                break;
                            }
                            let mut packet_frames = 0u32;
                            let hr_next = get_next_packet_size(cc.0, &mut packet_frames);
                            if hr_next < 0 {
                                if !stop_t.load(Ordering::Acquire) {
                                    on_error(format!(
                                        "WASAPI capture GetNextPacketSize failed (0x{:08X})",
                                        hr_next as u32
                                    ));
                                }
                                failed = true;
                                break;
                            }
                            if packet_frames == 0 {
                                break;
                            }
                            let mut data_ptr: *mut u8 = null_mut();
                            let mut num_frames = 0u32;
                            let mut flags = 0u32;
                            let mut dev_pos = 0u64;
                            let mut qpc_pos = 0u64;
                            let hr_gb = get_buffer(
                                cc.0,
                                &mut data_ptr,
                                &mut num_frames,
                                &mut flags,
                                &mut dev_pos,
                                &mut qpc_pos,
                            );
                            if hr_gb == AUDCLNT_S_BUFFER_EMPTY {
                                break;
                            }
                            if hr_gb < 0 {
                                if !stop_t.load(Ordering::Acquire) {
                                    on_error(format!("WASAPI capture GetBuffer failed (0x{:08X})", hr_gb as u32));
                                }
                                failed = true;
                                break;
                            }
                            if num_frames > 0 {
                                let sample_count = num_frames as usize * info.channels;
                                if f32_buf.len() < sample_count {
                                    f32_buf.resize(sample_count, 0.0);
                                }
                                let slice = &mut f32_buf[..sample_count];
                                if (flags & AUDCLNT_BUFFERFLAGS_SILENT) != 0 || data_ptr.is_null() {
                                    slice.fill(0.0);
                                } else {
                                    let byte_count = sample_count * bytes_per_sample;
                                    let src = std::slice::from_raw_parts(data_ptr, byte_count);
                                    packing.unpack(src, slice);
                                }
                                on_data(slice);
                            }
                            let hr_rb = release_buffer(cc.0, num_frames);
                            if hr_rb < 0 {
                                if !stop_t.load(Ordering::Acquire) {
                                    on_error(format!(
                                        "WASAPI capture ReleaseBuffer failed (0x{:08X})",
                                        hr_rb as u32
                                    ));
                                }
                                failed = true;
                                break;
                            }
                        }
                        if failed {
                            break;
                        }
                    }

                    let _ = stop_fn(ac.0);
                    // Release COM pointers BEFORE `audio_ev` closes and BEFORE `CoUninitialize`.
                    drop(cc);
                    drop(ac);
                    drop(dev);
                    drop(enum_ptr);
                })
                .map_err(|e| format!("Could not spawn WASAPI capture thread: {e}"))?;

            match rx.recv() {
                Ok(Ok(info)) => Ok(Self {
                    stop,
                    stop_ev,
                    thread: Some(thread),
                    info,
                }),
                Ok(Err(e)) => {
                    let _ = thread.join();
                    Err(e)
                }
                Err(_) => {
                    let _ = thread.join();
                    Err("WASAPI capture thread exited during setup".into())
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // Windows WASAPI Speaker Loopback Capture (AEC Far-End Reference)
    // -----------------------------------------------------------------------
    #[allow(dead_code)]
    #[derive(Clone, Copy, Debug)]
    pub struct WasapiLoopbackInfo {
        pub sample_rate: u32,
        pub channels: usize,
    }

    /// Polled Windows WASAPI loopback stream capturing the speaker/headphone render endpoint
    /// (`AUDCLNT_STREAMFLAGS_LOOPBACK`) as a time-aligned AEC far-end reference.
    #[allow(dead_code)]
    pub struct WasapiLoopbackStream {
        stop: Arc<AtomicBool>,
        stop_ev: Arc<WinEvent>,
        thread: Option<std::thread::JoinHandle<()>>,
        pub info: WasapiLoopbackInfo,
    }

    impl Drop for WasapiLoopbackStream {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
            self.stop_ev.signal();
            if let Some(h) = self.thread.take() {
                let _ = h.join();
            }
        }
    }

    impl WasapiLoopbackStream {
        #[allow(dead_code)]
        pub fn start<F, E>(cpal_device_id: Option<&str>, make_cb: F, on_error: E) -> Result<Self, String>
        where
            F: FnOnce(WasapiLoopbackInfo) -> Box<dyn FnMut(&[f32]) + Send> + Send + 'static,
            E: Fn(String) + Send + 'static,
        {
            let device_id_owned = cpal_device_id
                .map(|s| s.strip_prefix("wasapi:").unwrap_or(s).to_string())
                .filter(|s| !s.is_empty());
            let stop = Arc::new(AtomicBool::new(false));
            let stop_ev =
                Arc::new(WinEvent::new().ok_or_else(|| "Could not create WASAPI loopback stop event".to_string())?);
            let (tx, rx) = mpsc::sync_channel::<Result<WasapiLoopbackInfo, String>>(1);

            let stop_t = stop.clone();
            let stop_ev_t = stop_ev.clone();
            let thread = std::thread::Builder::new()
                .name("mic_filter_wasapi_loopback".into())
                .spawn(move || unsafe {
                    const RPC_E_CHANGED_MODE: i32 = -2_147_417_850;
                    let hr_com = CoInitializeEx(null(), COINIT_MULTITHREADED as u32);
                    if hr_com < 0 && hr_com != RPC_E_CHANGED_MODE {
                        let _ = tx.send(Err(format!("COM init failed (0x{:08X})", hr_com as u32)));
                        return;
                    }
                    let _com = ComInit(hr_com >= 0);
                    let _rt = boost_audio_thread_priority();
                    enable_denormals_ftz_daz();

                    let (enum_ptr, dev) = match open_mm_device(device_id_owned.as_deref(), 0 /* eRender */) {
                        Ok(pair) => pair,
                        Err(hr) => {
                            let _ = tx.send(Err(format!(
                                "WASAPI loopback render device unavailable (HRESULT 0x{:08X})",
                                hr as u32
                            )));
                            return;
                        }
                    };
                    if !is_mm_device_active(&dev) {
                        let _ = tx.send(Err("Target loopback render device is not active".into()));
                        return;
                    }

                    let ac = match activate_audio_client(dev.0, &IID_IAUDIO_CLIENT) {
                        Ok(c) => c,
                        Err(hr) => {
                            let _ = tx.send(Err(format!(
                                "WASAPI loopback Activate failed (HRESULT 0x{:08X})",
                                hr as u32
                            )));
                            return;
                        }
                    };
                    let ac_vtbl = *(ac.0 as *const *const usize);
                    let initialize: unsafe extern "system" fn(
                        *mut std::ffi::c_void,
                        i32,
                        u32,
                        i64,
                        i64,
                        *const u8,
                        *const GUID,
                    ) -> i32 = std::mem::transmute(*ac_vtbl.add(3));
                    let get_buf_size: unsafe extern "system" fn(*mut std::ffi::c_void, *mut u32) -> i32 =
                        std::mem::transmute(*ac_vtbl.add(4));
                    let get_mix_format: unsafe extern "system" fn(*mut std::ffi::c_void, *mut *mut u8) -> i32 =
                        std::mem::transmute(*ac_vtbl.add(8));
                    let start_fn: unsafe extern "system" fn(*mut std::ffi::c_void) -> i32 =
                        std::mem::transmute(*ac_vtbl.add(10));
                    let stop_fn: unsafe extern "system" fn(*mut std::ffi::c_void) -> i32 =
                        std::mem::transmute(*ac_vtbl.add(11));
                    let get_svc_fn: unsafe extern "system" fn(
                        *mut std::ffi::c_void,
                        *const GUID,
                        *mut *mut std::ffi::c_void,
                    ) -> i32 = std::mem::transmute(*ac_vtbl.add(14));

                    let mut mix_raw: *mut u8 = null_mut();
                    let hr_mix = get_mix_format(ac.0, &mut mix_raw);
                    if hr_mix < 0 || mix_raw.is_null() {
                        let _ = tx.send(Err(format!(
                            "WASAPI loopback GetMixFormat failed (HRESULT 0x{:08X})",
                            hr_mix as u32
                        )));
                        return;
                    }
                    let _mix_guard = CoTaskMemGuard(mix_raw);
                    let (fmt_info, packing) = match parse_mix_format(mix_raw) {
                        Ok(parsed) => parsed,
                        Err(e) => {
                            let _ = tx.send(Err(e));
                            return;
                        }
                    };

                    // Loopback streams MUST NOT use EVENTCALLBACK because Windows does not fire
                    // buffer events while the render endpoint is silent/idle.
                    let mut hr_init = initialize(
                        ac.0,
                        AUDCLNT_SHAREMODE_SHARED,
                        AUDCLNT_STREAMFLAGS_LOOPBACK,
                        500_000, // 50 ms buffer headroom for 5 ms polling
                        0,
                        mix_raw,
                        null(),
                    );
                    if hr_init < 0 {
                        hr_init = initialize(
                            ac.0,
                            AUDCLNT_SHAREMODE_SHARED,
                            AUDCLNT_STREAMFLAGS_LOOPBACK,
                            0,
                            0,
                            mix_raw,
                            null(),
                        );
                    }
                    if hr_init < 0 {
                        let _ = tx.send(Err(format!(
                            "WASAPI loopback Initialize failed (HRESULT 0x{:08X})",
                            hr_init as u32
                        )));
                        return;
                    }

                    let mut buf_frames = 0u32;
                    if get_buf_size(ac.0, &mut buf_frames) < 0 || buf_frames == 0 {
                        let _ = tx.send(Err("WASAPI loopback GetBufferSize failed".into()));
                        return;
                    }

                    let mut cc_raw: *mut std::ffi::c_void = null_mut();
                    let hr_svc = get_svc_fn(ac.0, &IID_IAUDIO_CAPTURE_CLIENT, &mut cc_raw);
                    if hr_svc < 0 || cc_raw.is_null() {
                        let _ = tx.send(Err(format!(
                            "WASAPI loopback GetService(IAudioCaptureClient) failed (HRESULT 0x{:08X})",
                            hr_svc as u32
                        )));
                        return;
                    }
                    let cc = ComPtr(cc_raw);
                    let cc_vtbl = *(cc.0 as *const *const usize);
                    let get_buffer: unsafe extern "system" fn(
                        *mut std::ffi::c_void,
                        *mut *mut u8,
                        *mut u32,
                        *mut u32,
                        *mut u64,
                        *mut u64,
                    ) -> i32 = std::mem::transmute(*cc_vtbl.add(3));
                    let release_buffer: unsafe extern "system" fn(*mut std::ffi::c_void, u32) -> i32 =
                        std::mem::transmute(*cc_vtbl.add(4));
                    let get_next_packet_size: unsafe extern "system" fn(*mut std::ffi::c_void, *mut u32) -> i32 =
                        std::mem::transmute(*cc_vtbl.add(5));

                    let info = WasapiLoopbackInfo {
                        sample_rate: fmt_info.sample_rate,
                        channels: fmt_info.channels,
                    };
                    let mut on_data = make_cb(info);

                    let hr_start = start_fn(ac.0);
                    if hr_start < 0 {
                        drop(cc);
                        drop(ac);
                        let _ = tx.send(Err(format!(
                            "WASAPI loopback Start failed (HRESULT 0x{:08X})",
                            hr_start as u32
                        )));
                        return;
                    }
                    let _ = tx.send(Ok(info));

                    let bytes_per_sample = packing.bytes_per_sample();
                    let mut f32_buf = vec![0.0f32; (buf_frames as usize).max(1024) * info.channels];
                    const WAIT_TIMEOUT_U32: u32 = 0x0000_0102;

                    while !stop_t.load(Ordering::Acquire) {
                        let wait = WaitForSingleObject(stop_ev_t.0, 5);
                        if wait == 0 || stop_t.load(Ordering::Acquire) {
                            break;
                        }
                        if wait != WAIT_TIMEOUT_U32 {
                            if !stop_t.load(Ordering::Acquire) {
                                on_error(format!("WASAPI loopback wait failed (code 0x{wait:08X})"));
                            }
                            break;
                        }

                        let mut failed = false;
                        loop {
                            if stop_t.load(Ordering::Acquire) {
                                break;
                            }
                            let mut packet_frames = 0u32;
                            let hr_next = get_next_packet_size(cc.0, &mut packet_frames);
                            if hr_next < 0 {
                                if !stop_t.load(Ordering::Acquire) {
                                    on_error(format!(
                                        "WASAPI loopback GetNextPacketSize failed (0x{:08X})",
                                        hr_next as u32
                                    ));
                                }
                                failed = true;
                                break;
                            }
                            if packet_frames == 0 {
                                break;
                            }
                            let mut data_ptr: *mut u8 = null_mut();
                            let mut num_frames = 0u32;
                            let mut flags = 0u32;
                            let mut dev_pos = 0u64;
                            let mut qpc_pos = 0u64;
                            let hr_gb = get_buffer(
                                cc.0,
                                &mut data_ptr,
                                &mut num_frames,
                                &mut flags,
                                &mut dev_pos,
                                &mut qpc_pos,
                            );
                            if hr_gb == AUDCLNT_S_BUFFER_EMPTY {
                                break;
                            }
                            if hr_gb < 0 {
                                if !stop_t.load(Ordering::Acquire) {
                                    on_error(format!("WASAPI loopback GetBuffer failed (0x{:08X})", hr_gb as u32));
                                }
                                failed = true;
                                break;
                            }
                            if num_frames > 0 {
                                let sample_count = num_frames as usize * info.channels;
                                if f32_buf.len() < sample_count {
                                    f32_buf.resize(sample_count, 0.0);
                                }
                                let slice = &mut f32_buf[..sample_count];
                                if (flags & AUDCLNT_BUFFERFLAGS_SILENT) != 0 || data_ptr.is_null() {
                                    slice.fill(0.0);
                                } else {
                                    let byte_count = sample_count * bytes_per_sample;
                                    let src = std::slice::from_raw_parts(data_ptr, byte_count);
                                    packing.unpack(src, slice);
                                }
                                on_data(slice);
                            }
                            let hr_rb = release_buffer(cc.0, num_frames);
                            if hr_rb < 0 {
                                if !stop_t.load(Ordering::Acquire) {
                                    on_error(format!(
                                        "WASAPI loopback ReleaseBuffer failed (0x{:08X})",
                                        hr_rb as u32
                                    ));
                                }
                                failed = true;
                                break;
                            }
                        }
                        if failed {
                            break;
                        }
                    }

                    let _ = stop_fn(ac.0);
                    // Release COM pointers BEFORE `CoUninitialize`.
                    drop(cc);
                    drop(ac);
                    drop(dev);
                    drop(enum_ptr);
                })
                .map_err(|e| format!("Could not spawn WASAPI loopback thread: {e}"))?;

            match rx.recv() {
                Ok(Ok(info)) => Ok(Self {
                    stop,
                    stop_ev,
                    thread: Some(thread),
                    info,
                }),
                Ok(Err(e)) => {
                    let _ = thread.join();
                    Err(e)
                }
                Err(_) => {
                    let _ = thread.join();
                    Err("WASAPI loopback thread exited during setup".into())
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // Windows WASAPI Mic Volume Lock (Anti-AGC Guard via IAudioEndpointVolume)
    // -----------------------------------------------------------------------
    const CLSID_MM_DEVICE_ENUMERATOR: GUID = GUID::from_u128(0xbcde0395_e52f_467c_8e3d_c4579291692e);
    const IID_IMM_DEVICE_ENUMERATOR: GUID = GUID::from_u128(0xa95664d2_9614_4f35_a746_de8db63617e6);
    const IID_IAUDIO_ENDPOINT_VOLUME: GUID = GUID::from_u128(0x5cdf2c82_841e_4546_9722_0cf74078229a);

    struct ComPtr(*mut std::ffi::c_void);
    impl Drop for ComPtr {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    let vtbl = *(self.0 as *const *const usize);
                    let release: unsafe extern "system" fn(*mut std::ffi::c_void) -> u32 =
                        std::mem::transmute(*vtbl.add(2));
                    release(self.0);
                }
            }
        }
    }

    struct ComInit(bool);
    impl Drop for ComInit {
        fn drop(&mut self) {
            if self.0 {
                unsafe {
                    CoUninitialize();
                }
            }
        }
    }

    #[derive(Clone, Copy, Debug)]
    pub struct EndpointVolumeInfo {
        pub volume_pct: f32,
        pub muted: bool,
    }

    /// Owns an `IAudioEndpointVolume` COM pointer and its `CoInitializeEx` scope in guaranteed
    /// drop order (`vol` releases BEFORE `_com` calls `CoUninitialize`).
    struct EndpointVolGuard {
        vol: ComPtr,
        _com: ComInit,
    }

    unsafe fn open_endpoint_volume(cpal_device_id: Option<&str>, is_capture: bool) -> Option<EndpointVolGuard> {
        let hr_init = CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32);
        // S_OK (0) or S_FALSE (1) -> we own a ref to uninitialize; RPC_E_CHANGED_MODE -> already initialized as MTA.
        const RPC_E_CHANGED_MODE: i32 = -2_147_417_850; // 0x80010106
        if hr_init < 0 && hr_init != RPC_E_CHANGED_MODE {
            return None;
        }
        let guard = ComInit(hr_init >= 0);

        let mut enum_raw: *mut std::ffi::c_void = null_mut();
        let hr = CoCreateInstance(
            &CLSID_MM_DEVICE_ENUMERATOR,
            null_mut(),
            CLSCTX_ALL,
            &IID_IMM_DEVICE_ENUMERATOR,
            &mut enum_raw,
        );
        if hr < 0 || enum_raw.is_null() {
            return None;
        }
        let enumerator = ComPtr(enum_raw);
        let enum_vtbl = *(enumerator.0 as *const *const usize);

        let mut dev_raw: *mut std::ffi::c_void = null_mut();
        if let Some(id) = cpal_device_id {
            let mm_id = id.strip_prefix("wasapi:").unwrap_or(id);
            let w = wide(mm_id);
            type GetDevFn =
                unsafe extern "system" fn(*mut std::ffi::c_void, *const u16, *mut *mut std::ffi::c_void) -> i32;
            let get_dev: GetDevFn = std::mem::transmute(*enum_vtbl.add(5));
            let hr_dev = get_dev(enumerator.0, w.as_ptr(), &mut dev_raw);
            // If an explicit device ID was selected and is unplugged/missing, do NOT fall back to
            // modifying a different device's Windows volume.
            if hr_dev < 0 || dev_raw.is_null() {
                return None;
            }
        } else {
            type GetDefFn = unsafe extern "system" fn(*mut std::ffi::c_void, u32, u32, *mut *mut std::ffi::c_void) -> i32;
            let get_def: GetDefFn = std::mem::transmute(*enum_vtbl.add(4));
            // eRender = 0, eCapture = 1; eConsole = 0
            let flow = if is_capture { 1u32 } else { 0u32 };
            let hr_def = get_def(enumerator.0, flow, 0, &mut dev_raw);
            if hr_def < 0 || dev_raw.is_null() {
                return None;
            }
        }
        let device = ComPtr(dev_raw);
        let dev_vtbl = *(device.0 as *const *const usize);

        // Verify the endpoint is actually DEVICE_STATE_ACTIVE (1), not unplugged or disabled.
        type GetStateFn = unsafe extern "system" fn(*mut std::ffi::c_void, *mut u32) -> i32;
        let get_state: GetStateFn = std::mem::transmute(*dev_vtbl.add(6));
        let mut dev_state = 0u32;
        if get_state(device.0, &mut dev_state) < 0 || dev_state != 1 {
            return None;
        }

        let mut vol_raw: *mut std::ffi::c_void = null_mut();
        type ActivateFn = unsafe extern "system" fn(
            *mut std::ffi::c_void,
            *const GUID,
            u32,
            *mut std::ffi::c_void,
            *mut *mut std::ffi::c_void,
        ) -> i32;
        let activate: ActivateFn = std::mem::transmute(*dev_vtbl.add(3));
        let hr_act = activate(device.0, &IID_IAUDIO_ENDPOINT_VOLUME, CLSCTX_ALL, null_mut(), &mut vol_raw);
        if hr_act < 0 || vol_raw.is_null() {
            return None;
        }
        drop(device);
        drop(enumerator);
        Some(EndpointVolGuard { vol: ComPtr(vol_raw), _com: guard })
    }

    /// Read both volume percentage (`0..=100`) and hardware mute state of a Windows audio endpoint.
    pub fn get_endpoint_volume_info(cpal_device_id: Option<&str>, is_capture: bool) -> Option<EndpointVolumeInfo> {
        unsafe {
            let guard = open_endpoint_volume(cpal_device_id, is_capture)?;
            let vol = &guard.vol;
            let vtbl = *(vol.0 as *const *const usize);
            type GetScalarFn = unsafe extern "system" fn(*mut std::ffi::c_void, *mut f32) -> i32;
            type GetMuteFn = unsafe extern "system" fn(*mut std::ffi::c_void, *mut i32) -> i32;
            let get_scalar: GetScalarFn = std::mem::transmute(*vtbl.add(9));
            let get_mute: GetMuteFn = std::mem::transmute(*vtbl.add(15));
            let mut scalar = 0.0f32;
            let mut muted = 0i32;
            if get_scalar(vol.0, &mut scalar) >= 0 && scalar.is_finite() {
                let _ = get_mute(vol.0, &mut muted);
                Some(EndpointVolumeInfo {
                    volume_pct: (scalar.clamp(0.0, 1.0) * 100.0).round(),
                    muted: muted != 0,
                })
            } else {
                None
            }
        }
    }

    /// Unmute a Windows audio endpoint and optionally set its volume percentage (1-click Diagnostics fix).
    pub fn fix_endpoint_volume(cpal_device_id: Option<&str>, is_capture: bool, target_pct: Option<f32>) -> Result<(), String> {
        unsafe {
            let guard = open_endpoint_volume(cpal_device_id, is_capture)
                .ok_or_else(|| "Could not access Windows audio endpoint.".to_string())?;
            let vol = &guard.vol;
            let vtbl = *(vol.0 as *const *const usize);
            type SetScalarFn = unsafe extern "system" fn(*mut std::ffi::c_void, f32, *const GUID) -> i32;
            type SetMuteFn = unsafe extern "system" fn(*mut std::ffi::c_void, i32, *const GUID) -> i32;
            let set_mute: SetMuteFn = std::mem::transmute(*vtbl.add(14));
            let hr_m = set_mute(vol.0, 0, null());
            if hr_m < 0 {
                return Err(format!("Could not unmute Windows device (HRESULT 0x{:08X}).", hr_m as u32));
            }
            if let Some(pct) = target_pct {
                let set_scalar: SetScalarFn = std::mem::transmute(*vtbl.add(7));
                let hr_v = set_scalar(vol.0, (pct.clamp(1.0, 100.0)) / 100.0, null());
                if hr_v < 0 {
                    return Err(format!("Could not set Windows device volume (HRESULT 0x{:08X}).", hr_v as u32));
                }
            }
            Ok(())
        }
    }

    /// Read the Windows capture endpoint volume percentage (`0.0..=100.0`).
    #[allow(dead_code)]
    pub fn get_mic_volume_pct(cpal_device_id: Option<&str>) -> Option<f32> {
        get_endpoint_volume_info(cpal_device_id, true).map(|i| i.volume_pct)
    }

    /// Ensure the Windows capture endpoint volume stays locked to `target_pct` (`1.0..=100.0`).
    /// Returns `Some((current_pct, corrected))` where `corrected` is `true` if another app had
    /// moved the volume slider and we restored it.
    #[allow(dead_code)]
    pub fn enforce_mic_volume_lock(cpal_device_id: Option<&str>, target_pct: f32) -> Option<(f32, bool)> {
        unsafe {
            let guard = open_endpoint_volume(cpal_device_id, true)?;
            let vol = &guard.vol;
            let vtbl = *(vol.0 as *const *const usize);
            type GetScalarFn = unsafe extern "system" fn(*mut std::ffi::c_void, *mut f32) -> i32;
            type SetScalarFn = unsafe extern "system" fn(*mut std::ffi::c_void, f32, *const GUID) -> i32;
            let get_scalar: GetScalarFn = std::mem::transmute(*vtbl.add(9));
            let set_scalar: SetScalarFn = std::mem::transmute(*vtbl.add(7));
            let mut scalar = 0.0f32;
            if get_scalar(vol.0, &mut scalar) < 0 || !scalar.is_finite() {
                return None;
            }
            let target = (target_pct.clamp(1.0, 100.0)) / 100.0;
            if (scalar - target).abs() > 0.014 && set_scalar(vol.0, target, &MIC_FILTER_VOL_EVENT_CTX) >= 0 {
                let mut after = target;
                let _ = get_scalar(vol.0, &mut after);
                if !after.is_finite() {
                    after = target;
                }
                // Only count as an external AGC block if the hardware step actually moved
                let moved = (after - scalar).abs() >= 0.005;
                return Some(((after.clamp(0.0, 1.0) * 100.0).round(), moved));
            }
            Some(((scalar.clamp(0.0, 1.0) * 100.0).round(), false))
        }
    }

    // -----------------------------------------------------------------------
    // Event-Driven WASAPI Mic Volume / Anti-AGC + Hardware Mute Sync Worker
    // (`IAudioEndpointVolumeCallback`, <5 ms hijack revert, zero 500 ms poll)
    // -----------------------------------------------------------------------
    const IID_IAUDIO_ENDPOINT_VOLUME_CALLBACK: GUID = GUID::from_u128(0x657804fa_d6ad_4496_8a60_352752af4f89);
    const MIC_FILTER_VOL_EVENT_CTX: GUID = GUID::from_u128(0x6d696366_696c_7465_725f_766f6c637478);

    #[repr(C)]
    struct AudioVolumeNotificationData {
        guid_event_context: GUID,
        b_muted: i32,
        f_master_volume: f32,
        n_channels: u32,
        af_channel_volumes: [f32; 1],
    }

    #[repr(C)]
    struct EndpointVolCallbackVtbl {
        query_interface:
            unsafe extern "system" fn(*mut EndpointVolCallback, *const GUID, *mut *mut std::ffi::c_void) -> i32,
        add_ref: unsafe extern "system" fn(*mut EndpointVolCallback) -> u32,
        release: unsafe extern "system" fn(*mut EndpointVolCallback) -> u32,
        on_notify: unsafe extern "system" fn(*mut EndpointVolCallback, *mut AudioVolumeNotificationData) -> i32,
    }

    #[repr(C)]
    struct EndpointVolCallback {
        vtbl: *const EndpointVolCallbackVtbl,
        ref_count: AtomicU32,
        active: AtomicBool,
        shared: Arc<VolShared>,
    }

    static ENDPOINT_VOL_CB_VTBL: EndpointVolCallbackVtbl = EndpointVolCallbackVtbl {
        query_interface: endpoint_vol_cb_qi,
        add_ref: endpoint_vol_cb_add_ref,
        release: endpoint_vol_cb_release,
        on_notify: endpoint_vol_cb_on_notify,
    };

    unsafe extern "system" fn endpoint_vol_cb_qi(
        this: *mut EndpointVolCallback,
        riid: *const GUID,
        ppv: *mut *mut std::ffi::c_void,
    ) -> i32 {
        if ppv.is_null() {
            return E_POINTER;
        }
        *ppv = null_mut();
        if this.is_null() || riid.is_null() {
            return E_NOINTERFACE;
        }
        if guid_eq(&*riid, &IID_IUNKNOWN) || guid_eq(&*riid, &IID_IAUDIO_ENDPOINT_VOLUME_CALLBACK) {
            endpoint_vol_cb_add_ref(this);
            *ppv = this.cast();
            0
        } else {
            E_NOINTERFACE
        }
    }

    unsafe extern "system" fn endpoint_vol_cb_add_ref(this: *mut EndpointVolCallback) -> u32 {
        if this.is_null() {
            return 0;
        }
        (*this).ref_count.fetch_add(1, Ordering::Relaxed) + 1
    }

    unsafe extern "system" fn endpoint_vol_cb_release(this: *mut EndpointVolCallback) -> u32 {
        if this.is_null() {
            return 0;
        }
        let prev = (*this).ref_count.fetch_sub(1, Ordering::AcqRel);
        if prev == 1 {
            drop(Box::from_raw(this));
            0
        } else {
            prev.saturating_sub(1)
        }
    }

    unsafe extern "system" fn endpoint_vol_cb_on_notify(
        this: *mut EndpointVolCallback,
        p_notify: *mut AudioVolumeNotificationData,
    ) -> i32 {
        if this.is_null() || p_notify.is_null() || !(*this).active.load(Ordering::Acquire) {
            return 0;
        }
        let notify = &*p_notify;
        let shared = &(*this).shared;
        if notify.f_master_volume.is_finite() {
            let pct = (notify.f_master_volume.clamp(0.0, 1.0) * 100.0).round();
            shared.live_pct.store(pct.to_bits(), Ordering::Relaxed);
        }
        let is_self = guid_eq(&notify.guid_event_context, &MIC_FILTER_VOL_EVENT_CTX);
        let new_muted = notify.b_muted != 0;
        let new_mute_i8 = if new_muted { 1i8 } else { 0i8 };
        let prev_hw = shared.last_known_hw_mute.swap(new_mute_i8, Ordering::AcqRel);
        if !is_self {
            if prev_hw != -1 && (prev_hw != 0) != new_muted && shared.mute_mirror_active.load(Ordering::Acquire) {
                shared.ext_mute_change.store(new_mute_i8, Ordering::Release);
            }
            if let Ok(mut g) = shared.task.lock() {
                g.callback_fired = true;
            }
            // Wake the worker thread immediately (<1 ms) to revert any external AGC volume hijack.
            shared.cv.notify_one();
        }
        0
    }

    unsafe fn open_capture_endpoint_vol_and_id(cpal_device_id: Option<&str>) -> Option<(ComPtr, String)> {
        let mut enum_raw: *mut std::ffi::c_void = null_mut();
        let hr = CoCreateInstance(
            &CLSID_MM_DEVICE_ENUMERATOR,
            null_mut(),
            CLSCTX_ALL,
            &IID_IMM_DEVICE_ENUMERATOR,
            &mut enum_raw,
        );
        if hr < 0 || enum_raw.is_null() {
            return None;
        }
        let enumerator = ComPtr(enum_raw);
        let enum_vtbl = *(enumerator.0 as *const *const usize);

        let mut dev_raw: *mut std::ffi::c_void = null_mut();
        if let Some(id) = cpal_device_id {
            let mm_id = id.strip_prefix("wasapi:").unwrap_or(id);
            let w = wide(mm_id);
            type GetDevFn =
                unsafe extern "system" fn(*mut std::ffi::c_void, *const u16, *mut *mut std::ffi::c_void) -> i32;
            let get_dev: GetDevFn = std::mem::transmute(*enum_vtbl.add(5));
            if get_dev(enumerator.0, w.as_ptr(), &mut dev_raw) < 0 || dev_raw.is_null() {
                return None;
            }
        } else {
            type GetDefFn =
                unsafe extern "system" fn(*mut std::ffi::c_void, u32, u32, *mut *mut std::ffi::c_void) -> i32;
            let get_def: GetDefFn = std::mem::transmute(*enum_vtbl.add(4));
            // eCapture = 1, eConsole = 0
            if get_def(enumerator.0, 1, 0, &mut dev_raw) < 0 || dev_raw.is_null() {
                return None;
            }
        }
        let device = ComPtr(dev_raw);
        let dev_vtbl = *(device.0 as *const *const usize);

        type GetStateFn = unsafe extern "system" fn(*mut std::ffi::c_void, *mut u32) -> i32;
        let get_state: GetStateFn = std::mem::transmute(*dev_vtbl.add(6));
        let mut dev_state = 0u32;
        if get_state(device.0, &mut dev_state) < 0 || dev_state != 1 {
            return None;
        }

        // Resolve the actual endpoint ID so default-mic switches can be detected cleanly.
        let mut resolved_id = String::new();
        type GetIdFn = unsafe extern "system" fn(*mut std::ffi::c_void, *mut *mut u16) -> i32;
        let get_id: GetIdFn = std::mem::transmute(*dev_vtbl.add(5));
        let mut id_ptr: *mut u16 = null_mut();
        if get_id(device.0, &mut id_ptr) >= 0 && !id_ptr.is_null() {
            let _id_guard = CoTaskMemGuard(id_ptr.cast());
            let mut len = 0usize;
            while len < 512 && *id_ptr.add(len) != 0 {
                len += 1;
            }
            resolved_id = String::from_utf16_lossy(std::slice::from_raw_parts(id_ptr, len));
        }

        let mut vol_raw: *mut std::ffi::c_void = null_mut();
        type ActivateFn = unsafe extern "system" fn(
            *mut std::ffi::c_void,
            *const GUID,
            u32,
            *mut std::ffi::c_void,
            *mut *mut std::ffi::c_void,
        ) -> i32;
        let activate: ActivateFn = std::mem::transmute(*dev_vtbl.add(3));
        if activate(device.0, &IID_IAUDIO_ENDPOINT_VOLUME, CLSCTX_ALL, null_mut(), &mut vol_raw) < 0
            || vol_raw.is_null()
        {
            return None;
        }
        Some((ComPtr(vol_raw), resolved_id))
    }

    unsafe fn default_capture_endpoint_id() -> Option<String> {
        let mut enum_raw: *mut std::ffi::c_void = null_mut();
        let hr = CoCreateInstance(
            &CLSID_MM_DEVICE_ENUMERATOR,
            null_mut(),
            CLSCTX_ALL,
            &IID_IMM_DEVICE_ENUMERATOR,
            &mut enum_raw,
        );
        if hr < 0 || enum_raw.is_null() {
            return None;
        }
        let enumerator = ComPtr(enum_raw);
        let enum_vtbl = *(enumerator.0 as *const *const usize);
        type GetDefFn = unsafe extern "system" fn(*mut std::ffi::c_void, u32, u32, *mut *mut std::ffi::c_void) -> i32;
        let get_def: GetDefFn = std::mem::transmute(*enum_vtbl.add(4));
        let mut dev_raw: *mut std::ffi::c_void = null_mut();
        if get_def(enumerator.0, 1, 0, &mut dev_raw) < 0 || dev_raw.is_null() {
            return None;
        }
        let device = ComPtr(dev_raw);
        let dev_vtbl = *(device.0 as *const *const usize);
        type GetIdFn = unsafe extern "system" fn(*mut std::ffi::c_void, *mut *mut u16) -> i32;
        let get_id: GetIdFn = std::mem::transmute(*dev_vtbl.add(5));
        let mut id_ptr: *mut u16 = null_mut();
        if get_id(device.0, &mut id_ptr) < 0 || id_ptr.is_null() {
            return None;
        }
        let _id_guard = CoTaskMemGuard(id_ptr.cast());
        let mut len = 0usize;
        while len < 512 && *id_ptr.add(len) != 0 {
            len += 1;
        }
        Some(String::from_utf16_lossy(std::slice::from_raw_parts(id_ptr, len)))
    }

    struct EndpointVolSub {
        requested_device_id: Option<String>,
        resolved_endpoint_id: String,
        vol: ComPtr,
        cb: *mut EndpointVolCallback,
        registered: bool,
    }

    impl EndpointVolSub {
        unsafe fn open(device_id: Option<String>, shared: Arc<VolShared>) -> Option<Self> {
            let (vol, resolved_endpoint_id) = open_capture_endpoint_vol_and_id(device_id.as_deref())?;
            let vtbl = *(vol.0 as *const *const usize);

            // Seed initial hardware mute state so the first volume-only callback isn't misread as a mute flip.
            type GetMuteFn = unsafe extern "system" fn(*mut std::ffi::c_void, *mut i32) -> i32;
            let get_mute: GetMuteFn = std::mem::transmute(*vtbl.add(15));
            let mut muted = 0i32;
            if get_mute(vol.0, &mut muted) >= 0 {
                shared
                    .last_known_hw_mute
                    .store(if muted != 0 { 1 } else { 0 }, Ordering::Release);
            } else {
                shared.last_known_hw_mute.store(-1, Ordering::Release);
            }

            let cb = Box::into_raw(Box::new(EndpointVolCallback {
                vtbl: &ENDPOINT_VOL_CB_VTBL,
                ref_count: AtomicU32::new(1),
                active: AtomicBool::new(true),
                shared,
            }));
            type RegFn = unsafe extern "system" fn(*mut std::ffi::c_void, *mut std::ffi::c_void) -> i32;
            let reg: RegFn = std::mem::transmute(*vtbl.add(3));
            let registered = reg(vol.0, cb.cast()) >= 0;
            if !registered {
                (*cb).active.store(false, Ordering::Release);
                endpoint_vol_cb_release(cb);
                return Some(Self {
                    requested_device_id: device_id,
                    resolved_endpoint_id,
                    vol,
                    cb: null_mut(),
                    registered: false,
                });
            }
            Some(Self {
                requested_device_id: device_id,
                resolved_endpoint_id,
                vol,
                cb,
                registered: true,
            })
        }

        unsafe fn get_scalar(&self) -> Result<f32, i32> {
            let vtbl = *(self.vol.0 as *const *const usize);
            type GetScalarFn = unsafe extern "system" fn(*mut std::ffi::c_void, *mut f32) -> i32;
            let get_scalar: GetScalarFn = std::mem::transmute(*vtbl.add(9));
            let mut scalar = 0.0f32;
            let hr = get_scalar(self.vol.0, &mut scalar);
            if hr >= 0 && scalar.is_finite() { Ok(scalar) } else { Err(hr) }
        }

        unsafe fn set_scalar(&self, scalar: f32) -> Result<(), i32> {
            let vtbl = *(self.vol.0 as *const *const usize);
            type SetScalarFn = unsafe extern "system" fn(*mut std::ffi::c_void, f32, *const GUID) -> i32;
            let set_scalar: SetScalarFn = std::mem::transmute(*vtbl.add(7));
            let hr = set_scalar(self.vol.0, scalar, &MIC_FILTER_VOL_EVENT_CTX);
            if hr >= 0 { Ok(()) } else { Err(hr) }
        }

        unsafe fn set_mute(&self, muted: bool) -> Result<(), i32> {
            let vtbl = *(self.vol.0 as *const *const usize);
            type SetMuteFn = unsafe extern "system" fn(*mut std::ffi::c_void, i32, *const GUID) -> i32;
            let set_mute: SetMuteFn = std::mem::transmute(*vtbl.add(14));
            let hr = set_mute(self.vol.0, if muted { 1 } else { 0 }, &MIC_FILTER_VOL_EVENT_CTX);
            if hr >= 0 { Ok(()) } else { Err(hr) }
        }
    }

    impl Drop for EndpointVolSub {
        fn drop(&mut self) {
            unsafe {
                if !self.cb.is_null() {
                    (*self.cb).active.store(false, Ordering::Release);
                    if self.registered && !self.vol.0.is_null() {
                        let vtbl = *(self.vol.0 as *const *const usize);
                        type UnregFn = unsafe extern "system" fn(*mut std::ffi::c_void, *mut std::ffi::c_void) -> i32;
                        let unreg: UnregFn = std::mem::transmute(*vtbl.add(4));
                        let _ = unreg(self.vol.0, self.cb.cast());
                    }
                    endpoint_vol_cb_release(self.cb);
                    self.cb = null_mut();
                }
            }
        }
    }

    #[derive(Clone, PartialEq)]
    struct VolTask {
        device_id: Option<String>,
        lock_enabled: bool,
        target_pct: f32,
        poll_live: bool,
        mute_mirror_enabled: bool,
        app_muted: bool,
        apply_now_silent: bool,
        apply_mute_now: bool,
        reset_blocks: bool,
        callback_fired: bool,
        stop: bool,
        gen: u64,
    }

    struct VolShared {
        task: Mutex<VolTask>,
        cv: std::sync::Condvar,
        live_pct: AtomicU32, // f32 bits; < 0.0 means unavailable
        blocks: AtomicU32,
        mute_mirror_active: AtomicBool,
        ext_mute_change: AtomicI8,    // -1 = none, 0 = unmuted, 1 = muted
        last_known_hw_mute: AtomicI8, // -1 = unknown, 0 = unmuted, 1 = muted
    }

    pub struct MicVolumeWorker {
        shared: Arc<VolShared>,
        last_sent: VolTask,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl MicVolumeWorker {
        pub fn new(device_id: Option<String>, lock_enabled: bool, target_pct: f32, poll_live: bool) -> Self {
            let init = VolTask {
                device_id,
                lock_enabled,
                target_pct,
                poll_live,
                mute_mirror_enabled: false,
                app_muted: false,
                apply_now_silent: lock_enabled,
                apply_mute_now: false,
                reset_blocks: false,
                callback_fired: false,
                stop: false,
                gen: 1,
            };
            let shared = Arc::new(VolShared {
                task: Mutex::new(init.clone()),
                cv: std::sync::Condvar::new(),
                live_pct: AtomicU32::new((-1.0f32).to_bits()),
                blocks: AtomicU32::new(0),
                mute_mirror_active: AtomicBool::new(false),
                ext_mute_change: AtomicI8::new(-1),
                last_known_hw_mute: AtomicI8::new(-1),
            });
            let sh = shared.clone();
            let thread = std::thread::Builder::new()
                .name("mic-filter-vol".into())
                .spawn(move || run_vol_worker(sh))
                .ok();
            Self { shared, last_sent: init, thread }
        }

        pub fn sync(&mut self, device_id: Option<&str>, lock_enabled: bool, target_pct: f32, poll_live: bool) {
            if self.last_sent.device_id.as_deref() == device_id
                && self.last_sent.lock_enabled == lock_enabled
                && (self.last_sent.target_pct - target_pct).abs() < 0.05
                && self.last_sent.poll_live == poll_live
            {
                return;
            }
            let dev = device_id.map(|s| s.to_string());
            let dev_changed = self.last_sent.device_id != dev;
            let slider_or_toggle =
                lock_enabled && (dev_changed || !self.last_sent.lock_enabled || (self.last_sent.target_pct - target_pct).abs() >= 0.05);
            self.last_sent.device_id = dev.clone();
            self.last_sent.lock_enabled = lock_enabled;
            self.last_sent.target_pct = target_pct;
            self.last_sent.poll_live = poll_live;
            if dev_changed {
                self.shared.live_pct.store((-1.0f32).to_bits(), Ordering::Relaxed);
                self.shared.last_known_hw_mute.store(-1, Ordering::Release);
                self.shared.ext_mute_change.store(-1, Ordering::Release);
            }
            if let Ok(mut g) = self.shared.task.lock() {
                g.device_id = dev;
                g.lock_enabled = lock_enabled;
                g.target_pct = target_pct;
                g.poll_live = poll_live;
                if slider_or_toggle {
                    g.apply_now_silent = true;
                }
                if dev_changed && g.mute_mirror_enabled {
                    g.apply_mute_now = true;
                }
                if dev_changed || !lock_enabled {
                    g.reset_blocks = true;
                }
                g.gen = g.gen.wrapping_add(1);
            }
            self.shared.cv.notify_one();
        }

        /// Mirror Mic Filter's mute state to the Windows capture endpoint (`SetMute`) when
        /// `enabled` is true, and track external hardware/OS mute changes via `take_external_mute_change`.
        #[allow(dead_code)]
        pub fn sync_mute_mirror(&mut self, enabled: bool, app_muted: bool) {
            if self.last_sent.mute_mirror_enabled == enabled && self.last_sent.app_muted == app_muted {
                return;
            }
            self.last_sent.mute_mirror_enabled = enabled;
            self.last_sent.app_muted = app_muted;
            self.shared.mute_mirror_active.store(enabled, Ordering::Release);
            if !enabled {
                self.shared.ext_mute_change.store(-1, Ordering::Release);
            }
            if let Ok(mut g) = self.shared.task.lock() {
                g.mute_mirror_enabled = enabled;
                g.app_muted = app_muted;
                if enabled {
                    g.apply_mute_now = true;
                }
                g.gen = g.gen.wrapping_add(1);
            }
            self.shared.cv.notify_one();
        }

        /// Consume the latest external Windows capture endpoint mute state change (e.g. USB headset
        /// hardware mute button or Windows Sound Mixer toggle) when mute mirroring is enabled.
        #[allow(dead_code)]
        pub fn take_external_mute_change(&self) -> Option<bool> {
            match self.shared.ext_mute_change.swap(-1, Ordering::AcqRel) {
                0 => Some(false),
                1 => Some(true),
                _ => None,
            }
        }

        pub fn reset_blocks(&self) {
            self.shared.blocks.store(0, Ordering::Relaxed);
        }

        pub fn live_pct(&self) -> Option<f32> {
            let v = f32::from_bits(self.shared.live_pct.load(Ordering::Relaxed));
            if v >= 0.0 && v.is_finite() { Some(v) } else { None }
        }

        /// Immediately update the cached live percentage after an explicit 1-click OS volume change
        /// so the UI reflects the new Windows mic level without waiting for the next poll cycle.
        pub fn set_live_pct_hint(&self, pct: f32) {
            if let Ok(mut g) = self.shared.task.lock() {
                self.shared
                    .live_pct
                    .store(pct.clamp(0.0, 100.0).round().to_bits(), Ordering::Relaxed);
                g.gen = g.gen.wrapping_add(1);
            }
            self.shared.cv.notify_one();
        }

        pub fn blocked_count(&self) -> u32 {
            self.shared.blocks.load(Ordering::Relaxed)
        }
    }

    impl Drop for MicVolumeWorker {
        fn drop(&mut self) {
            if let Ok(mut g) = self.shared.task.lock() {
                g.stop = true;
                g.gen = g.gen.wrapping_add(1);
            }
            self.shared.cv.notify_one();
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
        }
    }

    fn run_vol_worker(shared: Arc<VolShared>) {
        // MTA COM allows IAudioEndpointVolumeCallback::OnNotify to fire immediately with zero STA message-pump blocking.
        let _thread_com = unsafe {
            let hr = CoInitializeEx(null(), COINIT_MULTITHREADED as u32);
            ComInit(hr >= 0)
        };
        let mut sub: Option<EndpointVolSub> = None;

        loop {
            let snap = {
                let mut g = match shared.task.lock() {
                    Ok(g) => g,
                    Err(_) => break,
                };
                if g.stop {
                    break;
                }
                let s = g.clone();
                g.apply_now_silent = false;
                g.apply_mute_now = false;
                g.reset_blocks = false;
                g.callback_fired = false;
                s
            };

            if snap.reset_blocks {
                shared.blocks.store(0, Ordering::Relaxed);
            }

            let want_sub = snap.lock_enabled || snap.poll_live || snap.mute_mirror_enabled;
            let mut result: Option<Option<(f32, bool)>> = None;

            if !want_sub {
                sub = None;
            } else {
                // Re-acquire if device selection changed or (for default mic) the Windows default endpoint changed.
                let need_reopen = match sub.as_ref() {
                    None => true,
                    Some(s) => {
                        if s.requested_device_id != snap.device_id {
                            true
                        } else if s.requested_device_id.is_none() && !s.resolved_endpoint_id.is_empty() {
                            unsafe { default_capture_endpoint_id() }
                                .is_some_and(|cur| cur != s.resolved_endpoint_id)
                        } else {
                            false
                        }
                    }
                };
                if need_reopen {
                    drop(sub.take());
                    sub = unsafe { EndpointVolSub::open(snap.device_id.clone(), shared.clone()) };
                }

                if let Some(s) = sub.as_ref() {
                    let mut handle_broken = false;
                    if snap.mute_mirror_enabled && (snap.apply_mute_now || need_reopen) {
                        unsafe {
                            if s.set_mute(snap.app_muted).is_err() {
                                handle_broken = true;
                            } else {
                                shared
                                    .last_known_hw_mute
                                    .store(if snap.app_muted { 1 } else { 0 }, Ordering::Release);
                            }
                        }
                    }

                    if !handle_broken {
                        if snap.lock_enabled {
                            let res = unsafe {
                                match s.get_scalar() {
                                    Ok(scalar) => {
                                        let target = (snap.target_pct.clamp(1.0, 100.0)) / 100.0;
                                        if (scalar - target).abs() > 0.014 {
                                            if s.set_scalar(target).is_ok() {
                                                let after = s.get_scalar().unwrap_or(target);
                                                let moved = (after - scalar).abs() >= 0.005;
                                                Some(((after.clamp(0.0, 1.0) * 100.0).round(), moved))
                                            } else {
                                                handle_broken = true;
                                                None
                                            }
                                        } else {
                                            Some(((scalar.clamp(0.0, 1.0) * 100.0).round(), false))
                                        }
                                    }
                                    Err(_) => {
                                        handle_broken = true;
                                        None
                                    }
                                }
                            };
                            result = Some(res);
                        } else if snap.poll_live {
                            let res = unsafe {
                                match s.get_scalar() {
                                    Ok(scalar) => Some(((scalar.clamp(0.0, 1.0) * 100.0).round(), false)),
                                    Err(_) => {
                                        handle_broken = true;
                                        None
                                    }
                                }
                            };
                            result = Some(res);
                        }
                    }

                    if handle_broken {
                        sub = None;
                    }
                } else if snap.lock_enabled || snap.poll_live {
                    result = Some(None);
                }
            }

            let wait = if !want_sub {
                Duration::from_secs(30)
            } else if sub.as_ref().is_some_and(|s| s.registered) {
                // Event-driven via IAudioEndpointVolumeCallback; only run a slow 5 s sanity check.
                Duration::from_secs(5)
            } else if snap.lock_enabled {
                // Callback registration failed or device unplugged; retry periodically.
                Duration::from_millis(1000)
            } else {
                Duration::from_millis(2000)
            };

            let g = match shared.task.lock() {
                Ok(g) => g,
                Err(_) => break,
            };
            if g.stop {
                break;
            }
            // Only apply COM results if no newer sync/hint superseded this generation.
            if g.gen == snap.gen {
                if let Some(res) = result {
                    match res {
                        Some((pct, corrected)) => {
                            shared.live_pct.store(pct.to_bits(), Ordering::Relaxed);
                            if corrected && !snap.apply_now_silent {
                                shared.blocks.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                        None => {
                            shared.live_pct.store((-1.0f32).to_bits(), Ordering::Relaxed);
                        }
                    }
                }
            }
            if g.stop
                || g.gen != snap.gen
                || g.apply_now_silent
                || g.apply_mute_now
                || g.reset_blocks
                || g.callback_fired
            {
                continue;
            }
            let _ = shared.cv.wait_timeout(g, wait);
        }
        // Release COM subscription outside `shared.task` lock so `UnregisterControlChangeNotify`
        // can never deadlock with an in-flight `OnNotify` callback acquiring `shared.task`.
        drop(sub);
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;
    pub struct AudioThreadGuard;
    pub fn boost_audio_thread_priority() -> AudioThreadGuard {
        AudioThreadGuard
    }
    pub fn enable_denormals_ftz_daz() {}
    pub struct WinEvent(std::sync::Mutex<bool>, std::sync::Condvar);
    impl WinEvent {
        pub fn new() -> Option<Self> {
            Some(Self(std::sync::Mutex::new(false), std::sync::Condvar::new()))
        }
        pub fn signal(&self) {
            if let Ok(mut g) = self.0.lock() {
                *g = true;
                self.1.notify_one();
            }
        }
        pub fn wait_ms(&self, ms: u32) {
            if let Ok(mut g) = self.0.lock() {
                if !*g {
                    let _ = self.1.wait_timeout(g, std::time::Duration::from_millis(ms as u64));
                } else {
                    *g = false;
                }
            }
        }
    }

    pub fn get_windows_ducking_disabled() -> bool {
        false
    }
    #[allow(dead_code)]
    pub fn set_windows_ducking_disabled() -> Result<(), String> {
        Err("Windows audio ducking setting is only supported on Windows.".into())
    }
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum WasapiRenderMode {
        SharedCommunications,
        Exclusive,
    }
    #[derive(Clone, Copy, Debug)]
    pub struct WasapiFormatInfo {
        pub sample_rate: u32,
        pub channels: usize,
        #[allow(dead_code)]
        pub low_latency_active: bool,
        #[allow(dead_code)]
        pub period_frames: u32,
    }
    pub struct WasapiOutputStream {
        pub format: WasapiFormatInfo,
        pub mode: WasapiRenderMode,
        #[allow(dead_code)]
        pub shared_normal: bool,
    }
    impl WasapiOutputStream {
        pub fn start<F, E>(
            _cpal_device_id: &str,
            _preferred_rate: u32,
            _mode: WasapiRenderMode,
            _make_cb: F,
            _on_error: E,
        ) -> Result<Self, String>
        where
            F: FnOnce(u32, usize) -> Box<dyn FnMut(&mut [f32]) + Send> + Send + 'static,
            E: Fn(String) + Send + 'static,
        {
            Err("WASAPI isolated output is only supported on Windows.".into())
        }
        #[allow(dead_code)]
        pub fn start_with_opts<F, E>(
            _cpal_device_id: &str,
            _preferred_rate: u32,
            _mode: WasapiRenderMode,
            _low_latency_shared: bool,
            _make_cb: F,
            _on_error: E,
        ) -> Result<Self, String>
        where
            F: FnOnce(u32, usize) -> Box<dyn FnMut(&mut [f32]) + Send> + Send + 'static,
            E: Fn(String) + Send + 'static,
        {
            Err("WASAPI isolated output is only supported on Windows.".into())
        }
        #[allow(dead_code)]
        pub fn start_shared_normal<F, E>(
            _cpal_device_id: &str,
            _preferred_rate: u32,
            _low_latency_shared: bool,
            _make_cb: F,
            _on_error: E,
        ) -> Result<Self, String>
        where
            F: FnOnce(u32, usize) -> Box<dyn FnMut(&mut [f32]) + Send> + Send + 'static,
            E: Fn(String) + Send + 'static,
        {
            Err("WASAPI shared output is only supported on Windows.".into())
        }
    }

    #[allow(dead_code)]
    #[derive(Clone, Copy, Debug)]
    pub struct WasapiCaptureInfo {
        pub sample_rate: u32,
        pub channels: usize,
        pub raw_active: bool,
        pub low_latency_active: bool,
        pub period_frames: u32,
    }
    #[allow(dead_code)]
    pub struct WasapiInputStream {
        pub info: WasapiCaptureInfo,
    }
    impl WasapiInputStream {
        #[allow(dead_code)]
        pub fn start<F, E>(
            _cpal_device_id: &str,
            _raw_mode: bool,
            _low_latency_shared: bool,
            _make_cb: F,
            _on_error: E,
        ) -> Result<Self, String>
        where
            F: FnOnce(WasapiCaptureInfo) -> Box<dyn FnMut(&[f32]) + Send> + Send + 'static,
            E: Fn(String) + Send + 'static,
        {
            Err("WASAPI native capture is only supported on Windows.".into())
        }
    }

    #[allow(dead_code)]
    #[derive(Clone, Copy, Debug)]
    pub struct WasapiLoopbackInfo {
        pub sample_rate: u32,
        pub channels: usize,
    }
    #[allow(dead_code)]
    pub struct WasapiLoopbackStream {
        pub info: WasapiLoopbackInfo,
    }
    impl WasapiLoopbackStream {
        #[allow(dead_code)]
        pub fn start<F, E>(_cpal_device_id: Option<&str>, _make_cb: F, _on_error: E) -> Result<Self, String>
        where
            F: FnOnce(WasapiLoopbackInfo) -> Box<dyn FnMut(&[f32]) + Send> + Send + 'static,
            E: Fn(String) + Send + 'static,
        {
            Err("WASAPI loopback capture is only supported on Windows.".into())
        }
    }

    pub fn attach_parent_console() {}
    pub fn show_error_dialog(_title: &str, _body: &str) {}
    pub fn is_window_pos_visible(x: f32, y: f32, _w: f32, _h: f32) -> bool {
        x.is_finite() && y.is_finite() && x > -4000.0 && x < 7000.0 && y > -4000.0 && y < 4000.0
    }
    pub fn primary_work_area() -> [f32; 4] {
        [0.0, 0.0, 1920.0, 1040.0]
    }
    pub struct SingleInstanceGuard;
    pub fn acquire_single_instance() -> Option<SingleInstanceGuard> {
        Some(SingleInstanceGuard)
    }
    pub fn release_single_instance() {}
    pub fn wait_for_pid_exit(_pid: u32, _timeout_ms: u32) {}
    #[allow(dead_code)]
    pub fn send_cli_to_running_instance(_cmd: &str) -> bool {
        false
    }
    pub fn open_url(_url: &str) {}
    pub fn open_folder(_path: &std::path::Path) {}
    pub fn open_windows_sound_settings() {}
    pub fn open_classic_sound_panel() {}
    pub fn detect_running_audio_apps() -> Vec<&'static str> {
        Vec::new()
    }
    #[allow(dead_code)]
    pub fn detect_running_exe_names() -> Vec<String> {
        Vec::new()
    }
    #[allow(dead_code)]
    pub fn get_windows_theme_and_accent() -> (bool, Option<[u8; 3]>) {
        (false, None)
    }
    #[allow(dead_code)]
    pub fn set_window_click_through(_window_title: &str, _click_through: bool) -> bool {
        false
    }
    #[derive(Clone, Copy, Debug)]
    pub struct EndpointVolumeInfo {
        pub volume_pct: f32,
        pub muted: bool,
    }
    pub fn get_endpoint_volume_info(_cpal_device_id: Option<&str>, _is_capture: bool) -> Option<EndpointVolumeInfo> {
        None
    }
    pub fn fix_endpoint_volume(_cpal_device_id: Option<&str>, _is_capture: bool, _target_pct: Option<f32>) -> Result<(), String> {
        Err("Audio endpoint control is only supported on Windows.".into())
    }
    pub fn get_start_with_windows() -> bool {
        false
    }
    #[allow(dead_code)]
    pub fn heal_start_with_windows_path() -> bool {
        false
    }
    pub fn set_start_with_windows(_enable: bool) -> Result<(), String> {
        Err("Start with Windows is only supported on Windows.".into())
    }
    pub fn clipboard_set_text(_text: &str) -> Result<(), String> {
        Err("Clipboard unavailable on this platform.".into())
    }
    pub fn clipboard_get_text() -> Option<String> {
        None
    }
    pub struct SystemBridge;
    impl SystemBridge {
        pub fn new(_ctx: egui::Context, _initial: TrayState) -> Self {
            Self
        }
        pub fn poll(&self) -> Vec<SysEvent> {
            Vec::new()
        }
        #[allow(dead_code)]
        pub fn poll_ext(&self) -> Vec<SysExtEvent> {
            Vec::new()
        }
        pub fn update(&mut self, _state: TrayState) {}
        #[allow(dead_code)]
        pub fn set_tray_meta(&mut self, _tooltip_extra: String, _anti_agc_enabled: bool) {}
        pub fn notify(&self, _title: &str, _body: &str, _warning: bool) {}
        pub fn shutdown(&mut self) {}
    }
    pub fn poll_hotkey_capture() -> Option<Result<HotkeyChoice, ()>> {
        None
    }
    #[allow(dead_code)]
    pub fn reset_hotkey_capture() {}
    pub fn is_main_window_visible() -> Option<bool> {
        None
    }
    pub fn apply_aero_glass(_rgb: [u8; 3], _opacity: f32, _dark_mode: bool, _blur: bool) -> bool {
        true
    }
    #[allow(dead_code)]
    pub fn get_mic_volume_pct(_cpal_device_id: Option<&str>) -> Option<f32> {
        None
    }
    pub struct MicVolumeWorker;
    impl MicVolumeWorker {
        pub fn new(_device_id: Option<String>, _lock_enabled: bool, _target_pct: f32, _poll_live: bool) -> Self {
            Self
        }
        pub fn sync(&mut self, _device_id: Option<&str>, _lock_enabled: bool, _target_pct: f32, _poll_live: bool) {}
        #[allow(dead_code)]
        pub fn sync_mute_mirror(&mut self, _enabled: bool, _app_muted: bool) {}
        #[allow(dead_code)]
        pub fn take_external_mute_change(&self) -> Option<bool> {
            None
        }
        pub fn reset_blocks(&self) {}
        pub fn live_pct(&self) -> Option<f32> {
            None
        }
        pub fn set_live_pct_hint(&self, _pct: f32) {}
        pub fn blocked_count(&self) -> u32 {
            0
        }
    }
}

#[allow(unused_imports)]
pub use imp::{
    acquire_single_instance, apply_aero_glass, attach_parent_console, boost_audio_thread_priority, clipboard_get_text,
    clipboard_set_text, detect_running_audio_apps, detect_running_exe_names, enable_denormals_ftz_daz,
    fix_endpoint_volume, get_endpoint_volume_info, get_start_with_windows, get_windows_ducking_disabled,
    get_windows_theme_and_accent, heal_start_with_windows_path, is_main_window_visible, is_window_pos_visible,
    open_classic_sound_panel, open_folder, open_url, open_windows_sound_settings, poll_hotkey_capture,
    primary_work_area, release_single_instance, reset_hotkey_capture, send_cli_to_running_instance,
    set_start_with_windows,
    set_window_click_through, set_windows_ducking_disabled, show_error_dialog, wait_for_pid_exit, AudioThreadGuard, MicVolumeWorker,
    SystemBridge, WasapiCaptureInfo, WasapiFormatInfo, WasapiInputStream, WasapiLoopbackInfo, WasapiLoopbackStream,
    WasapiOutputStream, WasapiRenderMode, WinEvent,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aero_orb_icon_dimensions_and_alpha() {
        let rgba = generate_aero_orb_rgba(64, [96, 184, 244]);
        assert_eq!(rgba.len(), 64 * 64 * 4);
        // Corner pixel should be transparent
        assert_eq!(rgba[3], 0);
        // Center pixel should be opaque (inside the glossy mic orb)
        let center = (32 * 64 + 32) * 4;
        assert_eq!(rgba[center + 3], 255);
    }

    #[cfg(windows)]
    #[test]
    fn wasapi_mic_volume_read_works() {
        if let Some(pct) = imp::get_mic_volume_pct(None) {
            assert!((0.0..=100.0).contains(&pct), "unexpected mic vol {pct}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn pro_audio_priority_and_win_event_work() {
        let ev = WinEvent::new().expect("CreateEventW should succeed");
        ev.signal();
        let t0 = std::time::Instant::now();
        ev.wait_ms(500);
        assert!(t0.elapsed() < std::time::Duration::from_millis(100), "signaled WinEvent blocked");

        let jh = std::thread::spawn(|| {
            use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadPriority};
            let before = unsafe { GetThreadPriority(GetCurrentThread()) };
            let guard = boost_audio_thread_priority();
            let during = unsafe { GetThreadPriority(GetCurrentThread()) };
            enable_denormals_ftz_daz();
            assert!(during > before, "expected boosted audio thread priority: before={before} during={during}");
            drop(guard);
        });
        jh.join().expect("pro audio thread should exit cleanly");
    }

    #[cfg(windows)]
    #[test]
    fn windows_ducking_pref_query_does_not_panic() {
        let _ = get_windows_ducking_disabled();
    }

    #[test]
    fn raw_input_vk_and_mouse_button_parsing() {
        // Left vs Right Shift via MakeCode
        assert_eq!(parse_raw_keyboard_vk(0x10, 0x2A, 0), Some((0xA0, true)));
        assert_eq!(parse_raw_keyboard_vk(0x10, 0x36, 0), Some((0xA1, true)));
        assert_eq!(parse_raw_keyboard_vk(0x10, 0x36, 0x0001), Some((0xA1, false)));
        // Left vs Right Ctrl / Alt via RI_KEY_E0
        assert_eq!(parse_raw_keyboard_vk(0x11, 0x1D, 0), Some((0xA2, true)));
        assert_eq!(parse_raw_keyboard_vk(0x11, 0x1D, 0x0002), Some((0xA3, true)));
        assert_eq!(parse_raw_keyboard_vk(0x12, 0x38, 0), Some((0xA4, true)));
        assert_eq!(parse_raw_keyboard_vk(0x12, 0x38, 0x0003), Some((0xA5, false)));
        // Regular key and ignored fake/prefix keys
        assert_eq!(parse_raw_keyboard_vk(0x4D, 0x32, 0), Some((0x4D, true)));
        assert_eq!(parse_raw_keyboard_vk(0xFF, 0, 0), None);
        assert_eq!(parse_raw_keyboard_vk(0, 0, 0), None);

        // Mouse3 / Mouse4 / Mouse5 transitions
        let (evs, n) = parse_raw_mouse_buttons(0x0040 | 0x0200); // Mouse4 down + Mouse5 up
        assert_eq!(n, 2);
        assert_eq!(evs[0], Some((0x05, true)));
        assert_eq!(evs[1], Some((0x06, false)));

        let (evs2, n2) = parse_raw_mouse_buttons(0x0010); // Middle button down
        assert_eq!(n2, 1);
        assert_eq!(evs2[0], Some((0x04, true)));

        let (_, n3) = parse_raw_mouse_buttons(0x0001); // Left button ignored
        assert_eq!(n3, 0);
    }

    #[test]
    fn dwm_accent_path_norm_and_tray_tooltip_helpers() {
        assert_eq!(parse_dwm_accent_abgr(0xFF_E0_88_22), [0x22, 0x88, 0xE0]);
        assert_eq!(
            normalize_exe_path(r#""\\?\C:\Portable Apps\MicFilter.exe""#),
            r"c:\portable apps\micfilter.exe"
        );
        assert_eq!(
            normalize_exe_path(r#""C:\Tools\MicFilter.exe" --minimized"#),
            r"c:\tools\micfilter.exe"
        );
        assert_eq!(
            normalize_exe_path(r"C:\Program Files\Mic Filter\MicFilter.exe --minimized"),
            r"c:\program files\mic filter\micfilter.exe"
        );

        let fb = std::path::Path::new(r"C:\Users\Me\AppData\Local\Mic Filter\updates");
        let tmp = std::path::Path::new(r"C:\Users\Me\AppData\Local\Temp");
        let moved_exe = std::path::Path::new(r"C:\Apps\MicFilter.exe");
        // Heal only when registered exe is missing and current exe is a normal install
        assert!(should_heal_run_entry(r#""C:\Old\MicFilter.exe""#, false, false, moved_exe, fb, tmp));
        // Never hijack intact existing registration
        assert!(!should_heal_run_entry(r#""C:\Old\MicFilter.exe""#, false, true, moved_exe, fb, tmp));
        // Never clobber REG_EXPAND_SZ with %ENV%
        assert!(!should_heal_run_entry(r#""%LOCALAPPDATA%\MicFilter.exe""#, true, false, moved_exe, fb, tmp));
        // Never register .old / .new / .part / fallback / temp binaries
        assert!(!should_heal_run_entry(
            r#""C:\Old\MicFilter.exe""#,
            false,
            false,
            std::path::Path::new(r"C:\Apps\MicFilter.exe.old"),
            fb,
            tmp
        ));
        assert!(!should_heal_run_entry(
            r#""C:\Old\MicFilter.exe""#,
            false,
            false,
            &fb.join("MicFilter-v1.7.1.exe"),
            fb,
            tmp
        ));
        assert!(!should_heal_run_entry(
            r#""C:\Old\MicFilter.exe""#,
            false,
            false,
            &tmp.join("MicFilter.exe"),
            fb,
            tmp
        ));

        assert_eq!(format_tray_tooltip("Mic Filter — Active", "Studio", ""), "Mic Filter — Active · Studio");
        assert_eq!(
            format_tray_tooltip("Mic Filter — Active", "Studio", "Preset: Studio | Shure MV7"),
            "Mic Filter — Active\nPreset: Studio | Shure MV7"
        );

        let long_tip = "Mic Filter — Active\n".to_string() + &"🎙️".repeat(80);
        let enc = encode_tray_tip_utf16(&long_tip);
        assert_eq!(enc[127], 0, "tray tooltip must be NUL-terminated");
        let nul_pos = enc.iter().position(|&u| u == 0).unwrap();
        assert!(nul_pos <= 127);
        assert_eq!(enc[nul_pos - 1], '\u{2026}' as u16);
        assert!(String::from_utf16(&enc[..nul_pos]).is_ok(), "must not split UTF-16 surrogate pairs");

        // Surrogate-safe balloon UTF-16 truncation
        let b64 = encode_utf16_bounded::<64>(&long_tip);
        assert_eq!(b64[63], 0);
        let b_nul = b64.iter().position(|&u| u == 0).unwrap();
        assert!(String::from_utf16(&b64[..b_nul]).is_ok(), "balloon title must not split surrogate pairs");
    }

    #[cfg(windows)]
    #[test]
    fn windows_theme_accent_and_running_exes_work() {
        let (_dark, accent) = get_windows_theme_and_accent();
        if let Some(rgb) = accent {
            assert_eq!(rgb.len(), 3);
        }
        let exes = detect_running_exe_names();
        assert!(!exes.is_empty(), "expected at least one running process");
        assert!(exes.windows(2).all(|w| w[0] < w[1]), "expected sorted, unique process names");
        assert!(exes.iter().all(|n| *n == n.to_ascii_lowercase()));
        assert!(!set_window_click_through("__MicFilter_NonExistent_Test_Window__", true));

        // Verify set_window_click_through toggles WS_EX_LAYERED | WS_EX_TRANSPARENT cleanly
        // and clears both flags when disabled.
        unsafe {
            use windows_sys::Win32::UI::WindowsAndMessaging::{
                CreateWindowExW, DestroyWindow, GetWindowLongW, GWL_EXSTYLE, WS_EX_LAYERED, WS_EX_TRANSPARENT,
                WS_OVERLAPPEDWINDOW,
            };
            let title = format!("__MicFilter_ClickThrough_Test_{}__", std::process::id());
            let cls: Vec<u16> = "STATIC".encode_utf16().chain(std::iter::once(0)).collect();
            let title_w: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
            let hwnd = CreateWindowExW(
                0,
                cls.as_ptr(),
                title_w.as_ptr(),
                WS_OVERLAPPEDWINDOW,
                0,
                0,
                64,
                32,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            );
            assert!(!hwnd.is_null(), "expected test window creation to succeed");
            assert!(set_window_click_through(&title, true));
            let ex_on = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
            assert_eq!(ex_on & (WS_EX_LAYERED | WS_EX_TRANSPARENT), WS_EX_LAYERED | WS_EX_TRANSPARENT);
            assert!(set_window_click_through(&title, false));
            let ex_off = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
            assert_eq!(ex_off & (WS_EX_LAYERED | WS_EX_TRANSPARENT), 0);
            DestroyWindow(hwnd);
        }
    }

    #[cfg(windows)]
    #[test]
    fn sys_ext_event_plumbing_and_volume_worker_lifecycle() {
        let initial = TrayState {
            running: false,
            muted: false,
            bypass: false,
            monitor: false,
            visible: false,
            mute_hotkey: HotkeyChoice::None,
            mute_mode: MuteMode::Toggle,
            ptt_release_ms: 0,
            bypass_hotkey: HotkeyChoice::None,
            preset_next_hotkey: HotkeyChoice::None,
            preset_prev_hotkey: HotkeyChoice::None,
            hotkeys_paused: true,
            active_preset: "Default".into(),
            presets: vec!["Default".into()],
        };

        assert!(!send_cli_to_running_instance(""), "empty CLI command must be rejected");

        // Check whether a real Mic Filter tray window is already running on this machine.
        let existing_hwnd = unsafe {
            let cls: Vec<u16> = "MicFilterTrayWndClass".encode_utf16().chain(std::iter::once(0)).collect();
            windows_sys::Win32::UI::WindowsAndMessaging::FindWindowW(cls.as_ptr(), std::ptr::null())
        };

        let mut bridge = SystemBridge::new(egui::Context::default(), initial);
        bridge.set_tray_meta("Test Preset".into(), true);
        if existing_hwnd.is_null() {
            // Wait briefly for our test tray HWND to register, then verify end-to-end WM_COPYDATA delivery.
            let mut delivered = false;
            for _ in 0..25 {
                if send_cli_to_running_instance("--toggle-mute") {
                    delivered = true;
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            assert!(delivered, "WM_COPYDATA CLI command should be acknowledged by test SystemBridge");
            let mut got_cli = false;
            for _ in 0..10 {
                if bridge
                    .poll_ext()
                    .into_iter()
                    .any(|e| e == SysExtEvent::CliCommand("--toggle-mute".into()))
                {
                    got_cli = true;
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            assert!(got_cli, "SystemBridge::poll_ext should receive CliCommand from WM_COPYDATA");
        } else {
            let _ = bridge.poll_ext();
        }
        bridge.shutdown();

        // Verify MicVolumeWorker event-driven COM lifecycle + mute mirror API without altering host mic state.
        let mut worker = MicVolumeWorker::new(None, false, 80.0, true);
        worker.sync_mute_mirror(false, false);
        assert_eq!(worker.take_external_mute_change(), None);
        drop(worker);
    }

    /// Live hardware verification: renders a quiet 997 Hz test tone through `WasapiOutputStream`
    /// (`SharedCommunications`) into VB-Audio Virtual Cable and verifies `CABLE Output` receives it
    /// cleanly with steady callbacks and zero errors. Run manually with `--ignored --nocapture`.
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn live_wasapi_shared_communications_vbcable_roundtrip() {
        use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
        use std::sync::atomic::{AtomicU32, Ordering};
        use std::sync::{Arc, Mutex};

        let host = cpal::default_host();
        let vb_out = host
            .output_devices()
            .unwrap()
            .find(|d| {
                d.description()
                    .map(|x| x.name().to_ascii_lowercase().contains("vb-audio"))
                    .unwrap_or(false)
            })
            .expect("VB-Audio Virtual Cable output not found");
        let vb_out_id = vb_out.id().unwrap().to_string();

        let vb_in = host
            .input_devices()
            .unwrap()
            .find(|d| {
                d.description()
                    .map(|x| x.name().to_ascii_lowercase().contains("cable output"))
                    .unwrap_or(false)
            })
            .expect("CABLE Output capture device not found");
        let in_cfg = vb_in.default_input_config().unwrap();
        let cap_peak = Arc::new(Mutex::new(0.0f32));
        let cap_peak_c = cap_peak.clone();
        let cap_stream = vb_in
            .build_input_stream(
                in_cfg.config(),
                move |data: &[f32], _| {
                    let pk = data.iter().fold(0.0f32, |a, &x| a.max(x.abs()));
                    let mut g = cap_peak_c.lock().unwrap();
                    if pk > *g {
                        *g = pk;
                    }
                },
                |e| panic!("capture error: {e}"),
                None,
            )
            .unwrap();
        cap_stream.play().unwrap();

        let cb_count = Arc::new(AtomicU32::new(0));
        let cb_count_c = cb_count.clone();
        let err_msg = Arc::new(Mutex::new(None::<String>));
        let err_msg_c = err_msg.clone();

        let stream = WasapiOutputStream::start(
            &vb_out_id,
            48_000,
            WasapiRenderMode::SharedCommunications,
            move |sr, ch| {
                let mut phase = 0.0f64;
                let step = 2.0 * std::f64::consts::PI * 997.0 / sr as f64;
                Box::new(move |buf: &mut [f32]| {
                    cb_count_c.fetch_add(1, Ordering::Relaxed);
                    for frame in buf.chunks_exact_mut(ch) {
                        let v = 0.12 * (phase.sin() as f32);
                        phase += step;
                        frame.fill(v);
                    }
                })
            },
            move |e| {
                *err_msg_c.lock().unwrap() = Some(e);
            },
        )
        .expect("WasapiOutputStream::start(SharedCommunications) should succeed");

        std::thread::sleep(std::time::Duration::from_millis(350));
        let t_drop = std::time::Instant::now();
        drop(stream);
        let drop_ms = t_drop.elapsed().as_millis();
        drop(cap_stream);

        let calls = cb_count.load(Ordering::Relaxed);
        let peak = *cap_peak.lock().unwrap();
        let err = err_msg.lock().unwrap().clone();
        eprintln!(
            "LIVE SharedCommunications VB-Cable: calls={calls} cable_out_peak={peak:.4} drop_ms={drop_ms} err={err:?} ducking_disabled={}",
            get_windows_ducking_disabled()
        );
        assert!(err.is_none(), "unexpected render error: {err:?}");
        assert!(calls >= 15, "expected steady WASAPI events, got only {calls}");
        assert!(peak > 0.08, "expected CABLE Output to receive ~0.12 sine, got peak={peak}");
        assert!(drop_ms < 250, "drop took too long: {drop_ms} ms");
    }

    #[cfg(windows)]
    #[test]
    fn sample_packing_unpack_roundtrip() {
        use imp::SamplePacking;

        let input = [-1.0f32, -0.75, -0.5, -0.125, 0.0, 0.125, 0.5, 0.75, 1.0];
        let cases = [
            (SamplePacking::F32, 1e-6f32),
            (SamplePacking::I16, 1e-4f32),
            (SamplePacking::I24, 1e-6f32),
            (SamplePacking::I32, 1e-6f32),
        ];
        for (packing, tol) in cases {
            let mut packed = vec![0u8; input.len() * packing.bytes_per_sample()];
            packing.pack(&input, &mut packed);
            let mut unpacked = vec![0.0f32; input.len()];
            packing.unpack(&packed, &mut unpacked);
            for (i, (&orig, &got)) in input.iter().zip(unpacked.iter()).enumerate() {
                assert!(
                    (orig - got).abs() <= tol,
                    "packing={packing:?} idx={i}: orig={orig} got={got} diff={}",
                    (orig - got).abs()
                );
            }
        }

        // Non-finite F32 bytes must sanitize cleanly to 0.0
        let mut f32_bad = Vec::new();
        f32_bad.extend_from_slice(&f32::NAN.to_le_bytes());
        f32_bad.extend_from_slice(&f32::INFINITY.to_le_bytes());
        f32_bad.extend_from_slice(&(-0.25f32).to_le_bytes());
        let mut out_bad = [1.0f32; 3];
        SamplePacking::F32.unpack(&f32_bad, &mut out_bad);
        assert_eq!(out_bad, [0.0, 0.0, -0.25]);

        // Full-scale negative edge values and I24 sign extension
        let mut out1 = [0.0f32; 1];
        SamplePacking::I16.unpack(&i16::MIN.to_le_bytes(), &mut out1);
        assert!((out1[0] + 1.0).abs() < 1e-6);

        SamplePacking::I24.unpack(&[0x00, 0x00, 0x80], &mut out1);
        assert!((out1[0] + 1.0).abs() < 1e-6);
        SamplePacking::I24.unpack(&[0xFF, 0xFF, 0xFF], &mut out1);
        assert!((out1[0] + (1.0 / 8_388_608.0)).abs() < 1e-7);

        SamplePacking::I32.unpack(&i32::MIN.to_le_bytes(), &mut out1);
        assert!((out1[0] + 1.0).abs() < 1e-6);
    }

    #[cfg(windows)]
    #[test]
    fn shared_period_alignment_math() {
        use imp::choose_shared_period;

        assert_eq!(choose_shared_period(480, 128, 128, 480), Some(128));
        assert_eq!(choose_shared_period(480, 64, 64, 480), Some(128));
        assert_eq!(choose_shared_period(480, 96, 96, 480), Some(192));
        assert_eq!(choose_shared_period(480, 480, 480, 480), Some(480));
        assert_eq!(choose_shared_period(480, 48, 96, 480), Some(144));
        assert_eq!(choose_shared_period(160, 160, 160, 480), Some(160));
        assert_eq!(choose_shared_period(480, 0, 0, 0), None);
        assert_eq!(choose_shared_period(480, 128, 500, 400), None);
    }

    /// Live hardware smoke test for `WasapiInputStream` (RAW + `IAudioClient3` low-latency)
    /// and `WasapiLoopbackStream` (default render endpoint). Run manually with `--ignored --nocapture`.
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn live_wasapi_input_and_loopback_smoke() {
        use cpal::traits::{DeviceTrait, HostTrait};
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::sync::{Arc, Mutex};

        let host = cpal::default_host();
        if let Some(in_dev) = host.default_input_device() {
            let in_id = in_dev.id().unwrap().to_string();
            let in_samples = Arc::new(AtomicU64::new(0));
            let in_samples_c = in_samples.clone();
            let in_err = Arc::new(Mutex::new(None::<String>));
            let in_err_c = in_err.clone();
            let in_stream = WasapiInputStream::start(
                &in_id,
                true,
                true,
                move |_info| {
                    Box::new(move |buf: &[f32]| {
                        in_samples_c.fetch_add(buf.len() as u64, Ordering::Relaxed);
                    })
                },
                move |e| {
                    *in_err_c.lock().unwrap() = Some(e);
                },
            )
            .expect("WasapiInputStream::start should succeed on default input device");
            let info = in_stream.info;
            std::thread::sleep(std::time::Duration::from_millis(250));
            let t_drop = std::time::Instant::now();
            drop(in_stream);
            let drop_ms = t_drop.elapsed().as_millis();
            let total = in_samples.load(Ordering::Relaxed);
            let err = in_err.lock().unwrap().clone();
            eprintln!(
                "LIVE WasapiInputStream: info={info:?} samples={total} drop_ms={drop_ms} err={err:?}"
            );
            assert!(err.is_none(), "unexpected capture error: {err:?}");
            assert!(info.sample_rate > 0 && info.channels > 0 && info.period_frames > 0);
            assert!(total > 0, "expected captured audio samples, got 0");
            assert!(drop_ms < 250, "capture drop took too long: {drop_ms} ms");
        }

        let lb_samples = Arc::new(AtomicU64::new(0));
        let lb_samples_c = lb_samples.clone();
        let lb_err = Arc::new(Mutex::new(None::<String>));
        let lb_err_c = lb_err.clone();
        let lb_stream = WasapiLoopbackStream::start(
            None,
            move |_info| {
                Box::new(move |buf: &[f32]| {
                    lb_samples_c.fetch_add(buf.len() as u64, Ordering::Relaxed);
                })
            },
            move |e| {
                *lb_err_c.lock().unwrap() = Some(e);
            },
        )
        .expect("WasapiLoopbackStream::start(None) should succeed on default render device");
        let lb_info = lb_stream.info;
        std::thread::sleep(std::time::Duration::from_millis(250));
        let t_drop = std::time::Instant::now();
        drop(lb_stream);
        let drop_ms = t_drop.elapsed().as_millis();
        let total = lb_samples.load(Ordering::Relaxed);
        let err = lb_err.lock().unwrap().clone();
        eprintln!(
            "LIVE WasapiLoopbackStream: info={lb_info:?} samples={total} drop_ms={drop_ms} err={err:?}"
        );
        assert!(err.is_none(), "unexpected loopback error: {err:?}");
        assert!(lb_info.sample_rate > 0 && lb_info.channels > 0);
        assert!(total > 0, "expected loopback samples (audio or idle silence), got 0");
        assert!(drop_ms < 250, "loopback drop took too long: {drop_ms} ms");
    }
}
