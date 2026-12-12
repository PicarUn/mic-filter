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
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::{null, null_mut};
    use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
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
        CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData,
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
        VK_CONTROL, VK_ESCAPE, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
    };
    use windows_sys::Win32::UI::Shell::{
        ShellExecuteW, Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIIF_WARNING, NIM_ADD,
        NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        AllowSetForegroundWindow, AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW,
        DestroyIcon, DestroyMenu, DestroyWindow, DispatchMessageW, EnumWindows, FindWindowW, GetCursorPos, GetMessageW,
        GetWindowTextW, GetWindowThreadProcessId, IsWindow, IsWindowVisible, KillTimer, PostMessageW, PostQuitMessage,
        RegisterClassW, RegisterWindowMessageW, SetForegroundWindow, SetTimer, TrackPopupMenu, TranslateMessage, HICON,
        ICONINFO, MF_CHECKED, MF_POPUP, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, MSG, SW_SHOWNORMAL, TPM_BOTTOMALIGN,
        TPM_LEFTALIGN, TPM_RETURNCMD, WM_APP, WM_DESTROY, WM_HOTKEY, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_RBUTTONUP,
        WM_TIMER, WNDCLASSW,
    };

    const TRAY_CLASS_NAME: &str = "MicFilterTrayWndClass";
    const INSTANCE_MUTEX_NAME: &str = "Local\\MicFilter_SingleInstance_Mutex";

    const WM_TRAY: u32 = WM_APP + 1;
    const WM_SYNC: u32 = WM_APP + 2;
    const WM_STOP: u32 = WM_APP + 3;
    const WM_WAKE: u32 = WM_APP + 4;
    const WM_BALLOON: u32 = WM_APP + 5;
    const WM_DEVICECHANGE: u32 = 0x0219;
    static WM_TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

    const HK_MUTE: i32 = 1;
    const HK_BYPASS: i32 = 2;
    const HK_PRESET_NEXT: i32 = 3;
    const HK_PRESET_PREV: i32 = 4;
    const TIMER_PTT: usize = 1;

    const CMD_SHOW: u32 = 1001;
    const CMD_MUTE: u32 = 1002;
    const CMD_BYPASS: u32 = 1003;
    const CMD_MONITOR: u32 = 1004;
    const CMD_QUIT: u32 = 1005;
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
                    }
                }
            }
        }
    }

    /// Promote the calling thread to real-time audio scheduling via Windows MMCSS `"Pro Audio"`
    /// (`AVRT_PRIORITY_CRITICAL`), falling back to `THREAD_PRIORITY_TIME_CRITICAL`.
    pub fn boost_audio_thread_priority() -> AudioThreadGuard {
        unsafe {
            let tid = GetCurrentThreadId();
            if let Some(api) = avrt_api() {
                let task = wide("Pro Audio");
                let mut task_idx = 0u32;
                let h = (api.set_chars)(task.as_ptr(), &mut task_idx);
                if !h.is_null() {
                    if let Some(set_prio) = api.set_prio {
                        // AVRT_PRIORITY_CRITICAL = 2
                        let _ = set_prio(h, 2);
                    }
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

    const RUN_SUBKEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
    const RUN_VALUE: &str = "MicFilter";

    /// Check whether Mic Filter is registered to launch automatically at Windows login (HKCU Run).
    pub fn get_start_with_windows() -> bool {
        unsafe {
            let subkey = wide(RUN_SUBKEY);
            let mut key: HKEY = null_mut();
            if RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_READ, &mut key) != 0 {
                return false;
            }
            let val = wide(RUN_VALUE);
            let mut ty = 0u32;
            let mut len = 0u32;
            let status = RegQueryValueExW(key, val.as_ptr(), null(), &mut ty, null_mut(), &mut len);
            RegCloseKey(key);
            status == 0 && (ty == REG_SZ || ty == REG_EXPAND_SZ) && len > 2
        }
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
    // Tray + Global Hotkeys + PTT/PTM Timer + Device Change + Notifications
    // -----------------------------------------------------------------------
    struct SharedTray {
        state: Mutex<TrayState>,
        pending_balloon: Mutex<Option<(String, String, bool)>>,
        stop_requested: AtomicBool,
        tx: Sender<SysEvent>,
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
        ptt_last_held: Option<Instant>,
        ptt_last_sent_muted: Option<bool>,
    }

    // Stored in a thread-local because only this dedicated thread runs `wnd_proc`.
    thread_local! {
        static CTX: std::cell::RefCell<Option<ThreadCtx>> = const { std::cell::RefCell::new(None) };
    }

    pub struct SystemBridge {
        hwnd: Arc<AtomicIsize>,
        shared: Arc<SharedTray>,
        rx: Receiver<SysEvent>,
        last_state: TrayState,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl SystemBridge {
        pub fn new(ctx: egui::Context, initial: TrayState) -> Self {
            let (tx, rx) = mpsc::channel();
            let shared = Arc::new(SharedTray {
                state: Mutex::new(initial.clone()),
                pending_balloon: Mutex::new(None),
                stop_requested: AtomicBool::new(false),
                tx,
                ctx,
            });
            let hwnd_cell = Arc::new(AtomicIsize::new(0));

            let sh2 = shared.clone();
            let hw2 = hwnd_cell.clone();
            let thread = std::thread::Builder::new()
                .name("mic-filter-tray".into())
                .spawn(move || unsafe { run_thread(sh2, hw2) })
                .ok();

            Self { hwnd: hwnd_cell, shared, rx, last_state: initial, thread }
        }

        pub fn poll(&self) -> Vec<SysEvent> {
            let mut out = Vec::new();
            while let Ok(ev) = self.rx.try_recv() {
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

    /// Check whether the configured mute hotkey is currently held down (used for PTT / Push-to-Mute).
    unsafe fn is_hotkey_held(choice: HotkeyChoice) -> bool {
        let Some((mods, vk)) = choice.spec() else {
            return false;
        };
        if !key_down(vk as i32) {
            return false;
        }
        if mods & HK_MOD_CTRL != 0 && !key_down(VK_CONTROL as i32) {
            return false;
        }
        if mods & HK_MOD_ALT != 0 && !key_down(VK_MENU as i32) {
            return false;
        }
        if mods & HK_MOD_SHIFT != 0 && !key_down(VK_SHIFT as i32) {
            return false;
        }
        if mods & HK_MOD_WIN != 0 && !(key_down(VK_LWIN as i32) || key_down(VK_RWIN as i32)) {
            return false;
        }
        true
    }

    /// Poll for a newly pressed non-modifier key combo while the UI is recording a custom hotkey.
    /// Returns `Some(Ok(HotkeyChoice))` when a key is pressed, `Some(Err(()))` if Escape cancels.
    pub fn poll_hotkey_capture() -> Option<Result<HotkeyChoice, ()>> {
        unsafe {
            if key_down(VK_ESCAPE as i32) {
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
            for vk in 0x08u16..=0xDEu16 {
                if !is_bindable_vk(vk) {
                    continue;
                }
                if key_down(vk as i32) {
                    return Some(Ok(HotkeyChoice::Custom { mods, vk }));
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

    unsafe fn apply_tray_visual(hwnd: HWND, action: u32, icons: &Icons, st: &TrayState) {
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
        let tip = if !st.running {
            "Mic Filter — Stopped"
        } else if st.muted {
            "Mic Filter — MUTED"
        } else if st.bypass {
            "Mic Filter — Bypassed"
        } else {
            "Mic Filter — Active"
        };
        let w = wide(tip);
        let n = w.len().min(nid.szTip.len() - 1);
        nid.szTip[..n].copy_from_slice(&w[..n]);
        Shell_NotifyIconW(action, &nid);
    }

    unsafe fn sync_hotkeys(hwnd: HWND, tctx: &mut ThreadCtx, st: &TrayState) {
        let mute_changed = tctx.cur_mute_hk != st.mute_hotkey || tctx.cur_mute_mode != st.mute_mode;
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
            if mute_changed {
                tctx.ptt_last_held = None;
                // In Push-to-Mute, seed `Some(false)` when not actively held so a manually muted
                // mic is never unexpectedly live-unmuted by an unrelated hotkey change or unpause.
                tctx.ptt_last_sent_muted = match st.mute_mode {
                    MuteMode::PushToMute => Some(false),
                    _ => None,
                };
            }

            if !st.hotkeys_paused {
                match st.mute_mode {
                    MuteMode::Toggle => {
                        if let Some((mods, vk)) = hotkey_spec(st.mute_hotkey) {
                            RegisterHotKey(hwnd, HK_MUTE, mods, vk);
                        }
                    }
                    MuteMode::PushToMute | MuteMode::PushToTalk => {
                        if st.mute_hotkey != HotkeyChoice::None {
                            SetTimer(hwnd, TIMER_PTT, 20, None);
                        }
                    }
                }

                if !st.bypass_hotkey.conflicts_with(st.mute_hotkey) {
                    if let Some((mods, vk)) = hotkey_spec(st.bypass_hotkey) {
                        RegisterHotKey(hwnd, HK_BYPASS, mods, vk);
                    }
                }
                if !st.preset_next_hotkey.conflicts_with(st.mute_hotkey)
                    && !st.preset_next_hotkey.conflicts_with(st.bypass_hotkey)
                {
                    if let Some((mods, vk)) = hotkey_spec(st.preset_next_hotkey) {
                        RegisterHotKey(hwnd, HK_PRESET_NEXT, mods, vk);
                    }
                }
                if !st.preset_prev_hotkey.conflicts_with(st.mute_hotkey)
                    && !st.preset_prev_hotkey.conflicts_with(st.bypass_hotkey)
                    && !st.preset_prev_hotkey.conflicts_with(st.preset_next_hotkey)
                {
                    if let Some((mods, vk)) = hotkey_spec(st.preset_prev_hotkey) {
                        RegisterHotKey(hwnd, HK_PRESET_PREV, mods, vk);
                    }
                }
            }

            tctx.cur_mute_hk = st.mute_hotkey;
            tctx.cur_mute_mode = st.mute_mode;
            tctx.cur_bypass_hk = st.bypass_hotkey;
            tctx.cur_next_hk = st.preset_next_hotkey;
            tctx.cur_prev_hk = st.preset_prev_hotkey;
            tctx.cur_paused = st.hotkeys_paused;
        }
    }

    unsafe fn show_balloon(hwnd: HWND, title: &str, body: &str, warning: bool) {
        let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = 1;
        nid.uFlags = NIF_INFO;
        nid.dwInfoFlags = if warning { NIIF_WARNING } else { NIIF_INFO };
        let wt = wide(title);
        let nt = wt.len().min(nid.szInfoTitle.len() - 1);
        nid.szInfoTitle[..nt].copy_from_slice(&wt[..nt]);
        let wb = wide(body);
        let nb = wb.len().min(nid.szInfo.len() - 1);
        nid.szInfo[..nb].copy_from_slice(&wb[..nb]);
        Shell_NotifyIconW(NIM_MODIFY, &nid);
    }

    unsafe fn emit(shared: &SharedTray, ev: SysEvent) {
        let _ = shared.tx.send(ev);
        shared.ctx.request_repaint();
    }

    unsafe fn show_menu(hwnd: HWND, shared: &SharedTray) {
        let st = shared.state.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return;
        }
        let show_lbl = wide(if st.visible { "Hide Mic Filter" } else { "Show Mic Filter" });
        let mute_lbl = wide("Mute Mic");
        let bypass_lbl = wide("Bypass Filters");
        let mon_lbl = wide("Monitor Headphones");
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
                CMD_QUIT => emit(shared, SysEvent::Quit),
                _ => {}
            }
        }
    }

    unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        let tb_msg = WM_TASKBAR_CREATED.load(Ordering::Relaxed);
        if tb_msg != 0 && msg == tb_msg {
            let snap = CTX.with(|c| {
                c.try_borrow().ok().and_then(|g| {
                    g.as_ref().map(|t| {
                        let st = t.shared.state.lock().unwrap_or_else(|e| e.into_inner()).clone();
                        (t.icons, st)
                    })
                })
            });
            if let Some((icons, st)) = snap {
                apply_tray_visual(hwnd, NIM_ADD, &icons, &st);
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
            WM_DEVICECHANGE => {
                // DBT_DEVNODES_CHANGED (0x0007), DBT_DEVICEARRIVAL (0x8000), DBT_DEVICEREMOVECOMPLETE (0x8004)
                if matches!(wparam, 0x0007 | 0x8000 | 0x8004) {
                    let shared = CTX.with(|c| c.try_borrow().ok().and_then(|g| g.as_ref().map(|t| t.shared.clone())));
                    if let Some(shared) = shared {
                        emit(&shared, SysEvent::DevicesChanged);
                    }
                }
                1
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
                        let (mute_mode, mute_hk, ptt_ms, muted, paused) = {
                            let g = tctx.shared.state.lock().unwrap_or_else(|e| e.into_inner());
                            (g.mute_mode, g.mute_hotkey, g.ptt_release_ms, g.muted, g.hotkeys_paused)
                        };
                        if paused || mute_mode == MuteMode::Toggle || mute_hk == HotkeyChoice::None {
                            return None;
                        }
                        let held = is_hotkey_held(mute_hk);
                        let now = Instant::now();
                        let desired_muted = match mute_mode {
                            MuteMode::PushToMute => held,
                            MuteMode::PushToTalk => {
                                if held {
                                    tctx.ptt_last_held = Some(now);
                                    false
                                } else if let Some(t) = tctx.ptt_last_held {
                                    now.duration_since(t) >= Duration::from_millis(ptt_ms as u64)
                                } else {
                                    true
                                }
                            }
                            MuteMode::Toggle => return None,
                        };
                        if tctx.ptt_last_sent_muted != Some(desired_muted) {
                            tctx.ptt_last_sent_muted = Some(desired_muted);
                            if desired_muted != muted {
                                return Some((tctx.shared.clone(), desired_muted));
                            }
                        }
                        None
                    });
                    if let Some((shared, desired_muted)) = pending_emit {
                        emit(&shared, SysEvent::SetMuted(desired_muted));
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
                    sync_hotkeys(hwnd, tctx, &st);
                    Some((tctx.icons, st))
                });
                if let Some((icons, st)) = visual {
                    apply_tray_visual(hwnd, NIM_MODIFY, &icons, &st);
                }
                0
            }
            WM_STOP => {
                DestroyWindow(hwnd);
                0
            }
            WM_DESTROY => {
                KillTimer(hwnd, TIMER_PTT);
                UnregisterHotKey(hwnd, HK_MUTE);
                UnregisterHotKey(hwnd, HK_BYPASS);
                UnregisterHotKey(hwnd, HK_PRESET_NEXT);
                UnregisterHotKey(hwnd, HK_PRESET_PREV);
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
            ptt_last_held: None,
            ptt_last_sent_muted: None,
        };
        let latest = shared.state.lock().unwrap_or_else(|e| e.into_inner()).clone();
        apply_tray_visual(hwnd, NIM_ADD, &tctx.icons, &latest);
        sync_hotkeys(hwnd, &mut tctx, &latest);
        CTX.with(|c| *c.borrow_mut() = Some(tctx));

        // Publish hwnd only after CTX + tray icon are ready, then check for racing shutdown.
        hwnd_cell.store(hwnd as isize, Ordering::SeqCst);
        if shared.stop_requested.load(Ordering::SeqCst) {
            hwnd_cell.store(0, Ordering::SeqCst);
            DestroyWindow(hwnd);
        } else {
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

    // -----------------------------------------------------------------------
    // Windows WASAPI Isolated Render Stream (Screen-Share Loopback Isolation)
    // -----------------------------------------------------------------------
    const IID_IAUDIO_CLIENT: GUID = GUID::from_u128(0x1cb9ad4c_dbfa_4c32_b178_c2f568a703b2);
    const IID_IAUDIO_CLIENT2: GUID = GUID::from_u128(0x726778cd_f60a_4eda_82de_e47610cd78aa);
    const IID_IAUDIO_RENDER_CLIENT: GUID = GUID::from_u128(0xf294acfc_3146_4483_a7bf_addca7c260e2);
    const KSDATAFORMAT_SUBTYPE_PCM: GUID = GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);
    const KSDATAFORMAT_SUBTYPE_IEEE_FLOAT: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);

    const AUDCLNT_SHAREMODE_SHARED: i32 = 0;
    const AUDCLNT_SHAREMODE_EXCLUSIVE: i32 = 1;
    const AUDCLNT_STREAMFLAGS_EVENTCALLBACK: u32 = 0x0004_0000;
    const AUDCLNT_BUFFERFLAGS_SILENT: u32 = 0x0000_0002;
    const AUDIO_CATEGORY_COMMUNICATIONS: i32 = 3;
    const AUDCLNT_STREAMOPTIONS_NONE: i32 = 0;
    const AUDCLNT_STREAMOPTIONS_RAW: i32 = 1;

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
        fn pcm(sample_rate: u32, channels: u16, bits: u16) -> Self {
            let block_align = channels * (bits / 8);
            Self {
                format: WaveFormatEx {
                    w_format_tag: 0xFFFE,
                    n_channels: channels,
                    n_samples_per_sec: sample_rate,
                    n_avg_bytes_per_sec: sample_rate * block_align as u32,
                    n_block_align: block_align,
                    w_bits_per_sample: bits,
                    cb_size: 22,
                },
                w_valid_bits_per_sample: bits,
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
    enum SamplePacking {
        F32,
        I16,
        I24,
        I32,
    }

    impl SamplePacking {
        fn bytes_per_sample(self) -> usize {
            match self {
                Self::F32 | Self::I32 => 4,
                Self::I24 => 3,
                Self::I16 => 2,
            }
        }

        fn pack(self, src: &[f32], dst: &mut [u8]) {
            match self {
                Self::F32 => {
                    for (i, &s) in src.iter().enumerate() {
                        let b = s.clamp(-1.0, 1.0).to_le_bytes();
                        let off = i * 4;
                        dst[off..off + 4].copy_from_slice(&b);
                    }
                }
                Self::I16 => {
                    for (i, &s) in src.iter().enumerate() {
                        let q = (s.clamp(-1.0, 1.0) * 32_767.0).round() as i16;
                        let b = q.to_le_bytes();
                        let off = i * 2;
                        dst[off..off + 2].copy_from_slice(&b);
                    }
                }
                Self::I24 => {
                    for (i, &s) in src.iter().enumerate() {
                        let q = (s.clamp(-1.0, 1.0) * 8_388_607.0).round() as i32;
                        let b = q.to_le_bytes();
                        let off = i * 3;
                        dst[off] = b[0];
                        dst[off + 1] = b[1];
                        dst[off + 2] = b[2];
                    }
                }
                Self::I32 => {
                    for (i, &s) in src.iter().enumerate() {
                        let q = (s.clamp(-1.0, 1.0) as f64 * 2_147_483_647.0).round() as i32;
                        let b = q.to_le_bytes();
                        let off = i * 4;
                        dst[off..off + 4].copy_from_slice(&b);
                    }
                }
            }
        }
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
    }

    /// Event-driven Windows WASAPI render stream used to isolate Mic Filter's playback from
    /// Discord Whole-Screen Share (`VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK`).
    pub struct WasapiOutputStream {
        stop: Arc<AtomicBool>,
        stop_ev: Arc<WinEvent>,
        thread: Option<std::thread::JoinHandle<()>>,
        pub format: WasapiFormatInfo,
        pub mode: WasapiRenderMode,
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

    fn format_wasapi_hr(hr: i32, mode: WasapiRenderMode) -> String {
        match hr {
            AUDCLNT_E_EXCLUSIVE_MODE_NOT_ALLOWED => {
                "Exclusive Mode is disabled for this device in Windows Sound Panel (Advanced tab)".into()
            }
            AUDCLNT_E_DEVICE_IN_USE => "Another application is already using this device exclusively".into(),
            AUDCLNT_E_DEVICE_INVALIDATED => "Audio device was disconnected or invalidated".into(),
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
        Ok((
            WasapiFormatInfo {
                sample_rate: sr,
                channels: ch,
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
            let raw_id = cpal_device_id.strip_prefix("wasapi:").unwrap_or(cpal_device_id).to_string();
            let stop = Arc::new(AtomicBool::new(false));
            let stop_ev = Arc::new(WinEvent::new().ok_or_else(|| "Could not create WASAPI stop event".to_string())?);
            let (tx, rx) = mpsc::sync_channel::<Result<WasapiFormatInfo, String>>(1);

            let stop_t = stop.clone();
            let stop_ev_t = stop_ev.clone();
            let thread_name = match mode {
                WasapiRenderMode::SharedCommunications => "mic_filter_wasapi_comm",
                WasapiRenderMode::Exclusive => "mic_filter_wasapi_excl",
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
                    let mut enum_raw: *mut std::ffi::c_void = null_mut();
                    let hr = CoCreateInstance(
                        &CLSID_MM_DEVICE_ENUMERATOR,
                        null_mut(),
                        CLSCTX_ALL,
                        &IID_IMM_DEVICE_ENUMERATOR,
                        &mut enum_raw,
                    );
                    if hr < 0 || enum_raw.is_null() {
                        let _ = tx.send(Err(format_wasapi_hr(hr, mode)));
                        return;
                    }
                    let enum_ptr = ComPtr(enum_raw);
                    let enum_vtbl = *(enum_ptr.0 as *const *const usize);
                    let get_device: unsafe extern "system" fn(
                        *mut std::ffi::c_void,
                        *const u16,
                        *mut *mut std::ffi::c_void,
                    ) -> i32 = std::mem::transmute(*enum_vtbl.add(5));
                    let wid = wide(&raw_id);
                    let mut dev_raw: *mut std::ffi::c_void = null_mut();
                    let hr = get_device(enum_ptr.0, wid.as_ptr(), &mut dev_raw);
                    if hr < 0 || dev_raw.is_null() {
                        let _ = tx.send(Err(format_wasapi_hr(hr, mode)));
                        return;
                    }
                    let dev = ComPtr(dev_raw);
                    let dev_vtbl = *(dev.0 as *const *const usize);
                    let get_state: unsafe extern "system" fn(*mut std::ffi::c_void, *mut u32) -> i32 =
                        std::mem::transmute(*dev_vtbl.add(6));
                    let mut state = 0u32;
                    if get_state(dev.0, &mut state) < 0 || state != 1 {
                        let _ = tx.send(Err("Target output device is not active".into()));
                        return;
                    }

                    let Some(audio_ev) = WinEvent::new() else {
                        let _ = tx.send(Err("Could not create WASAPI buffer event".into()));
                        return;
                    };

                    // 2. Activate IAudioClient2 (SharedCommunications) or IAudioClient (Exclusive) and initialize
                    let (ac, fmt_info, packing) = match mode {
                        WasapiRenderMode::SharedCommunications => {
                            let ac = match activate_audio_client(dev.0, &IID_IAUDIO_CLIENT2) {
                                Ok(c) => c,
                                Err(e) => {
                                    let _ = tx.send(Err(format_wasapi_hr(e, mode)));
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
                            let get_mix_format: unsafe extern "system" fn(*mut std::ffi::c_void, *mut *mut u8) -> i32 =
                                std::mem::transmute(*ac_vtbl.add(8));
                            let get_period: unsafe extern "system" fn(*mut std::ffi::c_void, *mut i64, *mut i64) -> i32 =
                                std::mem::transmute(*ac_vtbl.add(9));
                            let set_props: unsafe extern "system" fn(
                                *mut std::ffi::c_void,
                                *const AudioClientProperties,
                            ) -> i32 = std::mem::transmute(*ac_vtbl.add(16));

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
                                let _ = tx.send(Err(format_wasapi_hr(hr_props, mode)));
                                return;
                            }

                            let mut mix_raw: *mut u8 = null_mut();
                            let hr_mix = get_mix_format(ac.0, &mut mix_raw);
                            if hr_mix < 0 || mix_raw.is_null() {
                                let _ = tx.send(Err(format_wasapi_hr(hr_mix, mode)));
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
                                let mut def_hns = 100_000i64;
                                let mut min_hns = 30_000i64;
                                let _ = get_period(ac.0, &mut def_hns, &mut min_hns);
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
                                let _ = tx.send(Err(format_wasapi_hr(hr_init, mode)));
                                return;
                            }
                            (ac, fmt_info, packing)
                        }
                        WasapiRenderMode::Exclusive => {
                            let mut ac = match activate_audio_client(dev.0, &IID_IAUDIO_CLIENT) {
                                Ok(c) => c,
                                Err(e) => {
                                    let _ = tx.send(Err(format_wasapi_hr(e, mode)));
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

                            let mut candidates = Vec::with_capacity(12);
                            for sr in [preferred_rate, 48_000, 44_100] {
                                if sr == 0 || candidates.iter().any(|&(r, _, _)| r == sr) {
                                    continue;
                                }
                                candidates.push((sr, 2u16, 24u16));
                                candidates.push((sr, 2u16, 16u16));
                                candidates.push((sr, 1u16, 24u16));
                                candidates.push((sr, 1u16, 16u16));
                            }
                            let mut chosen: Option<(WaveFormatExtensible, WasapiFormatInfo, SamplePacking)> = None;
                            for (sr, ch, bits) in candidates {
                                let wf = WaveFormatExtensible::pcm(sr, ch, bits);
                                let r = is_supported(
                                    ac.0,
                                    AUDCLNT_SHAREMODE_EXCLUSIVE,
                                    &wf as *const _ as *const u8,
                                    null_mut(),
                                );
                                if r == 0 {
                                    let pack = if bits == 24 { SamplePacking::I24 } else { SamplePacking::I16 };
                                    chosen = Some((
                                        wf,
                                        WasapiFormatInfo {
                                            sample_rate: sr,
                                            channels: ch as usize,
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
                                            let _ = tx.send(Err(format_wasapi_hr(e, mode)));
                                            return;
                                        }
                                    }
                                }
                            }
                            if hr_init < 0 {
                                let _ = tx.send(Err(format_wasapi_hr(hr_init, mode)));
                                return;
                            }
                            (ac, fmt_info, packing)
                        }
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
                    if set_ev_fn(ac.0, audio_ev.0) < 0 {
                        let _ = tx.send(Err("WASAPI SetEventHandle failed".into()));
                        return;
                    }
                    let mut rc_raw: *mut std::ffi::c_void = null_mut();
                    let hr_svc = get_svc_fn(ac.0, &IID_IAUDIO_RENDER_CLIENT, &mut rc_raw);
                    if hr_svc < 0 || rc_raw.is_null() {
                        let _ = tx.send(Err(format_wasapi_hr(hr_svc, mode)));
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
                        let flags = if mode == WasapiRenderMode::SharedCommunications {
                            AUDCLNT_BUFFERFLAGS_SILENT
                        } else {
                            0
                        };
                        let _ = release_buffer(rc.0, buf_frames, flags);
                    }
                    let hr_start = start_fn(ac.0);
                    if hr_start < 0 {
                        drop(rc);
                        drop(ac);
                        let _ = tx.send(Err(format_wasapi_hr(hr_start, mode)));
                        return;
                    }

                    let _ = tx.send(Ok(fmt_info));

                    let mut f32_buf = vec![0.0f32; max_samples];
                    let handles = [stop_ev_t.0, audio_ev.0];
                    while !stop_t.load(Ordering::Acquire) {
                        let wait = WaitForMultipleObjects(2, handles.as_ptr(), 0, 200);
                        if wait == 0 || stop_t.load(Ordering::Acquire) {
                            break;
                        }
                        if wait != 1 {
                            continue;
                        }
                        let frames_to_write = match mode {
                            WasapiRenderMode::SharedCommunications => {
                                let mut pad = 0u32;
                                let hr_pad = get_padding(ac.0, &mut pad);
                                if hr_pad < 0 {
                                    if !stop_t.load(Ordering::Acquire) {
                                        on_error(format_wasapi_hr(hr_pad, mode));
                                    }
                                    break;
                                }
                                let avail = buf_frames.saturating_sub(pad);
                                if avail == 0 {
                                    continue;
                                }
                                avail
                            }
                            WasapiRenderMode::Exclusive => buf_frames,
                        };
                        let mut ptr: *mut u8 = null_mut();
                        let hr_gb = get_buffer(rc.0, frames_to_write, &mut ptr);
                        if hr_gb == AUDCLNT_E_BUFFER_TOO_LARGE {
                            continue;
                        }
                        if hr_gb < 0 || ptr.is_null() {
                            if !stop_t.load(Ordering::Acquire) {
                                on_error(format_wasapi_hr(hr_gb, mode));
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
                            on_error(format_wasapi_hr(hr_rb, mode));
                            break;
                        }
                    }
                    let _ = stop_fn(ac.0);
                    // Release COM audio clients BEFORE `audio_ev` closes and BEFORE `CoUninitialize`.
                    drop(rc);
                    drop(ac);
                })
                .map_err(|e| format!("Could not spawn WASAPI output thread: {e}"))?;

            match rx.recv() {
                Ok(Ok(format)) => Ok(Self { stop, stop_ev, thread: Some(thread), format, mode }),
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
    pub fn get_mic_volume_pct(cpal_device_id: Option<&str>) -> Option<f32> {
        get_endpoint_volume_info(cpal_device_id, true).map(|i| i.volume_pct)
    }

    /// Ensure the Windows capture endpoint volume stays locked to `target_pct` (`1.0..=100.0`).
    /// Returns `Some((current_pct, corrected))` where `corrected` is `true` if another app had
    /// moved the volume slider and we restored it.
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
            if (scalar - target).abs() > 0.014 && set_scalar(vol.0, target, null()) >= 0 {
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
    // Off-thread WASAPI Mic Volume / Anti-AGC Guard Worker (zero UI blocking)
    // -----------------------------------------------------------------------
    #[derive(Clone, PartialEq)]
    struct VolTask {
        device_id: Option<String>,
        lock_enabled: bool,
        target_pct: f32,
        poll_live: bool,
        apply_now_silent: bool,
        reset_blocks: bool,
        stop: bool,
        gen: u64,
    }

    struct VolShared {
        task: Mutex<VolTask>,
        cv: std::sync::Condvar,
        live_pct: std::sync::atomic::AtomicU32, // f32 bits; < 0.0 means unavailable
        blocks: std::sync::atomic::AtomicU32,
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
                apply_now_silent: lock_enabled,
                reset_blocks: false,
                stop: false,
                gen: 1,
            };
            let shared = Arc::new(VolShared {
                task: Mutex::new(init.clone()),
                cv: std::sync::Condvar::new(),
                live_pct: std::sync::atomic::AtomicU32::new((-1.0f32).to_bits()),
                blocks: std::sync::atomic::AtomicU32::new(0),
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
            }
            if let Ok(mut g) = self.shared.task.lock() {
                g.device_id = dev;
                g.lock_enabled = lock_enabled;
                g.target_pct = target_pct;
                g.poll_live = poll_live;
                if slider_or_toggle {
                    g.apply_now_silent = true;
                }
                if dev_changed || !lock_enabled {
                    g.reset_blocks = true;
                }
                g.gen = g.gen.wrapping_add(1);
            }
            self.shared.cv.notify_one();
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
        // Keep COM initialized once for the worker thread's lifetime to avoid repeated teardown every 500 ms.
        let _thread_com = unsafe {
            let hr = CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32);
            ComInit(hr >= 0)
        };
        loop {
            let snap = {
                let mut g = match shared.task.lock() {
                    Ok(g) => g,
                    Err(_) => return,
                };
                if g.stop {
                    return;
                }
                let s = g.clone();
                g.apply_now_silent = false;
                g.reset_blocks = false;
                s
            };
            if snap.reset_blocks {
                shared.blocks.store(0, Ordering::Relaxed);
            }
            let result = if snap.lock_enabled {
                Some(enforce_mic_volume_lock(snap.device_id.as_deref(), snap.target_pct))
            } else if snap.poll_live {
                Some(get_mic_volume_pct(snap.device_id.as_deref()).map(|v| (v, false)))
            } else {
                None
            };

            let wait = if snap.lock_enabled {
                Duration::from_millis(500)
            } else if snap.poll_live {
                Duration::from_millis(2000)
            } else {
                Duration::from_secs(30)
            };
            let g = match shared.task.lock() {
                Ok(g) => g,
                Err(_) => return,
            };
            if g.stop {
                return;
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
            if g.stop || g.gen != snap.gen || g.apply_now_silent || g.reset_blocks {
                continue;
            }
            let _ = shared.cv.wait_timeout(g, wait);
        }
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
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum WasapiRenderMode {
        SharedCommunications,
        Exclusive,
    }
    #[derive(Clone, Copy, Debug)]
    pub struct WasapiFormatInfo {
        pub sample_rate: u32,
        pub channels: usize,
    }
    pub struct WasapiOutputStream {
        pub format: WasapiFormatInfo,
        pub mode: WasapiRenderMode,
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
    }

    pub struct SingleInstanceGuard;
    pub fn acquire_single_instance() -> Option<SingleInstanceGuard> {
        Some(SingleInstanceGuard)
    }
    pub fn release_single_instance() {}
    pub fn wait_for_pid_exit(_pid: u32, _timeout_ms: u32) {}
    pub fn open_url(_url: &str) {}
    pub fn open_folder(_path: &std::path::Path) {}
    pub fn open_windows_sound_settings() {}
    pub fn open_classic_sound_panel() {}
    pub fn detect_running_audio_apps() -> Vec<&'static str> {
        Vec::new()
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
        pub fn update(&mut self, _state: TrayState) {}
        pub fn notify(&self, _title: &str, _body: &str, _warning: bool) {}
        pub fn shutdown(&mut self) {}
    }
    pub fn poll_hotkey_capture() -> Option<Result<HotkeyChoice, ()>> {
        None
    }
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

pub use imp::{
    acquire_single_instance, apply_aero_glass, boost_audio_thread_priority, clipboard_get_text, clipboard_set_text,
    detect_running_audio_apps, enable_denormals_ftz_daz, fix_endpoint_volume, get_endpoint_volume_info,
    get_start_with_windows, get_windows_ducking_disabled, is_main_window_visible, open_classic_sound_panel,
    open_folder, open_url, open_windows_sound_settings, poll_hotkey_capture, release_single_instance,
    set_start_with_windows, wait_for_pid_exit, AudioThreadGuard, MicVolumeWorker, SystemBridge, WasapiOutputStream,
    WasapiRenderMode, WinEvent,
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
}
