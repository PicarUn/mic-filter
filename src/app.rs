//! Windows 7 Aero egui front-end with translucent frosted glass frame,
//! full-panel live visualizers, Auto-Calibrate, dual Peak+RMS meters,
//! and interactive EQ / Sibilance / Dynamics graphs.

use crate::api::{self, ApiCmd, ApiServer, ApiStatusSnapshot};
use crate::audio::{self, ActiveIsolation, ChimeKind, DeviceEntry, Engine, RecMode, Shared, MAX_RECORD_SECS};
use crate::dsp::{self, db_to_lin, lin_to_db, SpectrumAnalyzer, FFT_SIZE, SAMPLE_RATE};
use crate::settings::*;
use crate::sys_win::{self, SysEvent, SysExtEvent, SystemBridge, TrayState};
use crate::updater::{self, ReleaseInfo, UpdateManager, UpdateState};
use eframe::egui::{
    self, pos2, vec2, Align2, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Mesh, Pos2, Rect,
    RichText, Sense, Shape, Stroke, StrokeKind, Ui,
};
use std::collections::VecDeque;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

// ---------------------------------------------------------------------------
// Windows 7 Aero color palettes (Light Aero & Dark Aero Glass)
// ---------------------------------------------------------------------------
const WIN_WHITE: Color32 = Color32::from_rgb(255, 255, 255);
const AERO_CYAN: Color32 = Color32::from_rgb(52, 198, 244);
const AERO_GREEN: Color32 = Color32::from_rgb(30, 178, 56);
const AERO_AMBER: Color32 = Color32::from_rgb(222, 142, 16);
const AERO_RED: Color32 = Color32::from_rgb(208, 42, 42);

#[derive(Clone, Copy)]
struct ThemePalette {
    dark: bool,
    panel_bg: Color32,
    sidebar_bg: Color32,
    card_bg: Color32,
    card_sheen: Color32,
    border: Color32,
    border_strong: Color32,
    divider: Color32,
    heading: Color32,
    accent: Color32,
    text: Color32,
    text_muted: Color32,
    text_dim: Color32,
    text_sel: Color32,
    ok_text: Color32,
    warn_text: Color32,
    err_text: Color32,
    // Title & address bar
    title_text: Color32,
    title_glow: Color32,
    addr_top: Color32,
    addr_bot: Color32,
    addr_border: Color32,
    addr_sheen: Color32,
    // Command bar
    cmd_t1: Color32,
    cmd_t2: Color32,
    cmd_b1: Color32,
    cmd_b2: Color32,
    cmd_top_hi: Color32,
    cmd_bot_line: Color32,
    // Bottom details pane
    bot_top: Color32,
    bot_bot: Color32,
    bot_line: Color32,
    bot_sheen: Color32,
    // Interactive rows & flow tiles
    row_bg: Color32,
    row_border: Color32,
    row_off_bg: Color32,
    row_off_border: Color32,
    row_hover_t: Color32,
    row_hover_b: Color32,
    row_hover_border: Color32,
    row_sel_t1: Color32,
    row_sel_t2: Color32,
    row_sel_b1: Color32,
    row_sel_b2: Color32,
    row_sel_border: Color32,
    row_sel_sheen: Color32,
    // Meter & progress tracks
    track_top: Color32,
    track_bot: Color32,
    track_border: Color32,
    track_tick: Color32,
    // Signal flow strip
    flow_top: Color32,
    flow_bot: Color32,
    flow_bar_bg: Color32,
    // Semantic banners
    banner_info_bg: Color32,
    banner_info_border: Color32,
    banner_ok_bg: Color32,
    banner_ok_border: Color32,
    banner_warn_bg: Color32,
    banner_warn_border: Color32,
    banner_err_bg: Color32,
    banner_err_border: Color32,
    // Pills / badges / keycaps
    pill_bg: Color32,
    pill_border: Color32,
    // Segmented tab / header gradient
    acc_top: Color32,
    acc_bot: Color32,
    // Grip handle lines
    grip_a: Color32,
    grip_b: Color32,
    // Plot frame stroke
    plot_border: Color32,
}

static LIGHT_PAL: std::sync::LazyLock<ThemePalette> = std::sync::LazyLock::new(|| ThemePalette {
    dark: false,
    panel_bg: Color32::from_rgb(255, 255, 255),
    sidebar_bg: Color32::from_rgb(241, 245, 251),
    card_bg: Color32::from_rgb(247, 250, 254),
    card_sheen: Color32::from_rgba_unmultiplied(255, 255, 255, 210),
    border: Color32::from_rgb(194, 210, 227),
    border_strong: Color32::from_rgb(138, 166, 196),
    divider: Color32::from_rgb(212, 224, 238),
    heading: Color32::from_rgb(0, 51, 153),
    accent: Color32::from_rgb(0, 102, 204),
    text: Color32::from_rgb(24, 34, 46),
    text_muted: Color32::from_rgb(86, 104, 124),
    text_dim: Color32::from_rgb(138, 152, 168),
    text_sel: Color32::from_rgb(10, 42, 92),
    ok_text: Color32::from_rgb(16, 124, 34),
    warn_text: Color32::from_rgb(138, 78, 0),
    err_text: Color32::from_rgb(152, 24, 16),
    title_text: Color32::from_rgb(10, 24, 44),
    title_glow: Color32::from_rgba_unmultiplied(242, 250, 255, 175),
    addr_top: Color32::from_rgba_unmultiplied(248, 252, 255, 228),
    addr_bot: Color32::from_rgba_unmultiplied(232, 244, 254, 222),
    addr_border: Color32::from_rgba_unmultiplied(74, 114, 154, 210),
    addr_sheen: Color32::from_rgba_unmultiplied(255, 255, 255, 220),
    cmd_t1: Color32::from_rgb(248, 251, 255),
    cmd_t2: Color32::from_rgb(230, 240, 250),
    cmd_b1: Color32::from_rgb(214, 230, 246),
    cmd_b2: Color32::from_rgb(236, 244, 252),
    cmd_top_hi: Color32::from_rgb(255, 255, 255),
    cmd_bot_line: Color32::from_rgb(180, 200, 220),
    bot_top: Color32::from_rgb(242, 246, 252),
    bot_bot: Color32::from_rgb(214, 228, 244),
    bot_line: Color32::from_rgb(174, 194, 218),
    bot_sheen: Color32::from_rgba_unmultiplied(255, 255, 255, 210),
    row_bg: Color32::from_rgb(249, 251, 254),
    row_border: Color32::from_rgb(219, 229, 240),
    row_off_bg: Color32::from_rgb(238, 242, 246),
    row_off_border: Color32::from_rgb(206, 216, 226),
    row_hover_t: Color32::from_rgb(242, 249, 255),
    row_hover_b: Color32::from_rgb(225, 240, 255),
    row_hover_border: Color32::from_rgb(168, 204, 240),
    row_sel_t1: Color32::from_rgb(232, 244, 255),
    row_sel_t2: Color32::from_rgb(209, 233, 255),
    row_sel_b1: Color32::from_rgb(192, 224, 255),
    row_sel_b2: Color32::from_rgb(212, 235, 255),
    row_sel_border: Color32::from_rgb(125, 162, 206),
    row_sel_sheen: Color32::from_rgba_unmultiplied(255, 255, 255, 190),
    track_top: Color32::from_rgb(214, 222, 230),
    track_bot: Color32::from_rgb(242, 246, 250),
    track_border: Color32::from_rgb(154, 172, 190),
    track_tick: Color32::from_rgba_unmultiplied(60, 80, 100, 48),
    flow_top: Color32::from_rgb(244, 248, 253),
    flow_bot: Color32::from_rgb(232, 240, 250),
    flow_bar_bg: Color32::from_rgb(218, 228, 238),
    banner_info_bg: Color32::from_rgb(232, 245, 255),
    banner_info_border: Color32::from_rgb(122, 174, 222),
    banner_ok_bg: Color32::from_rgb(232, 249, 236),
    banner_ok_border: Color32::from_rgb(104, 184, 120),
    banner_warn_bg: Color32::from_rgb(255, 246, 214),
    banner_warn_border: Color32::from_rgb(218, 178, 76),
    banner_err_bg: Color32::from_rgb(255, 236, 234),
    banner_err_border: Color32::from_rgb(216, 122, 112),
    pill_bg: Color32::from_rgb(232, 240, 250),
    pill_border: Color32::from_rgb(184, 204, 226),
    acc_top: Color32::from_rgb(246, 250, 255),
    acc_bot: Color32::from_rgb(232, 240, 250),
    grip_a: Color32::from_rgb(142, 162, 184),
    grip_b: Color32::from_rgb(255, 255, 255),
    plot_border: Color32::from_rgb(138, 166, 196),
});

static DARK_PAL: std::sync::LazyLock<ThemePalette> = std::sync::LazyLock::new(|| ThemePalette {
    dark: true,
    panel_bg: Color32::from_rgb(15, 21, 31),
    sidebar_bg: Color32::from_rgb(19, 27, 39),
    card_bg: Color32::from_rgb(25, 35, 50),
    card_sheen: Color32::from_rgba_unmultiplied(168, 218, 255, 36),
    border: Color32::from_rgb(48, 67, 92),
    border_strong: Color32::from_rgb(76, 108, 146),
    divider: Color32::from_rgb(42, 58, 80),
    heading: Color32::from_rgb(126, 202, 255),
    accent: Color32::from_rgb(84, 186, 255),
    text: Color32::from_rgb(232, 241, 250),
    text_muted: Color32::from_rgb(148, 170, 196),
    text_dim: Color32::from_rgb(92, 112, 136),
    text_sel: Color32::from_rgb(242, 249, 255),
    ok_text: Color32::from_rgb(96, 228, 126),
    warn_text: Color32::from_rgb(255, 204, 96),
    err_text: Color32::from_rgb(255, 134, 134),
    title_text: Color32::from_rgb(238, 246, 255),
    title_glow: Color32::from_rgba_unmultiplied(12, 22, 36, 155),
    addr_top: Color32::from_rgba_unmultiplied(24, 35, 50, 224),
    addr_bot: Color32::from_rgba_unmultiplied(17, 26, 38, 228),
    addr_border: Color32::from_rgba_unmultiplied(84, 126, 170, 170),
    addr_sheen: Color32::from_rgba_unmultiplied(180, 222, 255, 42),
    cmd_t1: Color32::from_rgb(33, 45, 62),
    cmd_t2: Color32::from_rgb(26, 36, 51),
    cmd_b1: Color32::from_rgb(20, 29, 42),
    cmd_b2: Color32::from_rgb(25, 36, 51),
    cmd_top_hi: Color32::from_rgba_unmultiplied(180, 220, 255, 38),
    cmd_bot_line: Color32::from_rgb(44, 62, 86),
    bot_top: Color32::from_rgb(26, 36, 50),
    bot_bot: Color32::from_rgb(18, 25, 36),
    bot_line: Color32::from_rgb(52, 74, 102),
    bot_sheen: Color32::from_rgba_unmultiplied(168, 214, 255, 32),
    row_bg: Color32::from_rgb(28, 39, 54),
    row_border: Color32::from_rgb(44, 61, 84),
    row_off_bg: Color32::from_rgb(22, 30, 42),
    row_off_border: Color32::from_rgb(38, 52, 72),
    row_hover_t: Color32::from_rgb(38, 55, 78),
    row_hover_b: Color32::from_rgb(30, 44, 64),
    row_hover_border: Color32::from_rgb(82, 134, 188),
    row_sel_t1: Color32::from_rgb(48, 86, 130),
    row_sel_t2: Color32::from_rgb(36, 68, 108),
    row_sel_b1: Color32::from_rgb(28, 56, 92),
    row_sel_b2: Color32::from_rgb(36, 70, 112),
    row_sel_border: Color32::from_rgb(94, 166, 232),
    row_sel_sheen: Color32::from_rgba_unmultiplied(190, 230, 255, 64),
    track_top: Color32::from_rgb(13, 19, 28),
    track_bot: Color32::from_rgb(22, 31, 44),
    track_border: Color32::from_rgb(58, 80, 108),
    track_tick: Color32::from_rgba_unmultiplied(160, 200, 240, 42),
    flow_top: Color32::from_rgb(24, 34, 48),
    flow_bot: Color32::from_rgb(18, 26, 38),
    flow_bar_bg: Color32::from_rgb(36, 50, 70),
    banner_info_bg: Color32::from_rgb(22, 42, 66),
    banner_info_border: Color32::from_rgb(66, 124, 182),
    banner_ok_bg: Color32::from_rgb(20, 50, 34),
    banner_ok_border: Color32::from_rgb(54, 142, 84),
    banner_warn_bg: Color32::from_rgb(56, 44, 18),
    banner_warn_border: Color32::from_rgb(176, 132, 42),
    banner_err_bg: Color32::from_rgb(60, 24, 28),
    banner_err_border: Color32::from_rgb(176, 64, 68),
    pill_bg: Color32::from_rgb(32, 46, 64),
    pill_border: Color32::from_rgb(58, 82, 112),
    acc_top: Color32::from_rgb(31, 43, 60),
    acc_bot: Color32::from_rgb(24, 34, 48),
    grip_a: Color32::from_rgb(96, 120, 148),
    grip_b: Color32::from_rgb(16, 24, 34),
    plot_border: Color32::from_rgb(64, 96, 132),
});

impl ThemePalette {
    #[inline]
    fn get(dark: bool) -> &'static Self {
        if dark { &DARK_PAL } else { &LIGHT_PAL }
    }
}

#[inline]
fn pal(ui: &Ui) -> &'static ThemePalette {
    ThemePalette::get(ui.visuals().dark_mode)
}

const HIST_LEN: usize = 180; // ~6 seconds at 30 fps
const SPEC_W: usize = 160;   // ~5.3 seconds of spectrogram columns
const SPEC_BINS: usize = 96; // log-spaced vertical frequency bins

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SidebarTab {
    Chain,
    Devices,
    Customize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DiagSeverity {
    Ok,
    Warn,
    Error,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DiagAction {
    None,
    UnmuteMic,
    SetMicVol(u8),
    FixOutputVol,
    EnableAntiAgc,
    DisableDucking,
    BumpBuffer,
    SwitchRnNoise,
    OpenWizard,
    OpenClassicSound,
}

#[derive(Clone, Debug)]
struct DiagItem {
    title: String,
    detail: String,
    severity: DiagSeverity,
    action: DiagAction,
    action_label: String,
}

#[derive(Clone, Debug)]
struct DiagReport {
    items: Vec<DiagItem>,
    running_apps: Vec<&'static str>,
}

#[derive(Clone, Copy)]
struct AnalyzerTheme {
    bg_top: Color32,
    bg_bot: Color32,
    grid: Color32,
    label: Color32,
    primary: Color32,
    primary_fill: Color32,
    secondary: Color32,
    secondary_fill: Color32,
    vad_line: Color32,
    vad_fill: Color32,
    gr_line: Color32,
    gr_fill: Color32,
    limit_line: Color32,
    limit_fill: Color32,
}

impl AnalyzerTheme {
    fn get(p: AnalyzerPalette) -> Self {
        match p {
            AnalyzerPalette::AeroSapphire => Self {
                bg_top: Color32::from_rgb(14, 34, 56),
                bg_bot: Color32::from_rgb(24, 52, 82),
                grid: Color32::from_rgba_unmultiplied(130, 172, 214, 48),
                label: Color32::from_rgb(156, 192, 224),
                primary: Color32::from_rgb(108, 228, 255),
                primary_fill: Color32::from_rgba_unmultiplied(64, 206, 255, 40),
                secondary: Color32::from_rgba_unmultiplied(248, 184, 72, 165),
                secondary_fill: Color32::from_rgba_unmultiplied(248, 184, 72, 24),
                vad_line: Color32::from_rgb(104, 244, 134),
                vad_fill: Color32::from_rgba_unmultiplied(74, 234, 118, 42),
                gr_line: Color32::from_rgb(255, 202, 74),
                gr_fill: Color32::from_rgba_unmultiplied(248, 178, 44, 52),
                limit_line: Color32::from_rgb(255, 102, 102),
                limit_fill: Color32::from_rgba_unmultiplied(255, 84, 84, 72),
            },
            AnalyzerPalette::EmeraldStudio => Self {
                bg_top: Color32::from_rgb(10, 32, 26),
                bg_bot: Color32::from_rgb(18, 48, 38),
                grid: Color32::from_rgba_unmultiplied(110, 194, 164, 45),
                label: Color32::from_rgb(142, 214, 184),
                primary: Color32::from_rgb(86, 246, 178),
                primary_fill: Color32::from_rgba_unmultiplied(52, 226, 152, 40),
                secondary: Color32::from_rgba_unmultiplied(244, 204, 92, 160),
                secondary_fill: Color32::from_rgba_unmultiplied(244, 204, 92, 22),
                vad_line: Color32::from_rgb(138, 255, 148),
                vad_fill: Color32::from_rgba_unmultiplied(84, 238, 112, 42),
                gr_line: Color32::from_rgb(255, 194, 76),
                gr_fill: Color32::from_rgba_unmultiplied(244, 172, 44, 52),
                limit_line: Color32::from_rgb(255, 104, 108),
                limit_fill: Color32::from_rgba_unmultiplied(255, 84, 88, 70),
            },
            AnalyzerPalette::MidnightObsidian => Self {
                bg_top: Color32::from_rgb(12, 15, 21),
                bg_bot: Color32::from_rgb(20, 25, 34),
                grid: Color32::from_rgba_unmultiplied(140, 158, 184, 38),
                label: Color32::from_rgb(154, 172, 198),
                primary: Color32::from_rgb(112, 204, 255),
                primary_fill: Color32::from_rgba_unmultiplied(74, 176, 248, 38),
                secondary: Color32::from_rgba_unmultiplied(220, 172, 102, 150),
                secondary_fill: Color32::from_rgba_unmultiplied(220, 172, 102, 20),
                vad_line: Color32::from_rgb(92, 236, 152),
                vad_fill: Color32::from_rgba_unmultiplied(64, 216, 132, 38),
                gr_line: Color32::from_rgb(252, 186, 82),
                gr_fill: Color32::from_rgba_unmultiplied(244, 168, 52, 48),
                limit_line: Color32::from_rgb(252, 98, 104),
                limit_fill: Color32::from_rgba_unmultiplied(246, 78, 86, 68),
            },
            AnalyzerPalette::AmberBroadcast => Self {
                bg_top: Color32::from_rgb(30, 22, 14),
                bg_bot: Color32::from_rgb(46, 34, 20),
                grid: Color32::from_rgba_unmultiplied(216, 174, 118, 44),
                label: Color32::from_rgb(228, 194, 148),
                primary: Color32::from_rgb(255, 212, 102),
                primary_fill: Color32::from_rgba_unmultiplied(246, 184, 62, 42),
                secondary: Color32::from_rgba_unmultiplied(128, 206, 244, 155),
                secondary_fill: Color32::from_rgba_unmultiplied(128, 206, 244, 22),
                vad_line: Color32::from_rgb(154, 238, 114),
                vad_fill: Color32::from_rgba_unmultiplied(124, 220, 86, 40),
                gr_line: Color32::from_rgb(255, 146, 68),
                gr_fill: Color32::from_rgba_unmultiplied(246, 126, 48, 56),
                limit_line: Color32::from_rgb(255, 92, 88),
                limit_fill: Color32::from_rgba_unmultiplied(246, 74, 72, 72),
            },
            AnalyzerPalette::SunsetNeon => Self {
                bg_top: Color32::from_rgb(22, 14, 42),
                bg_bot: Color32::from_rgb(38, 20, 62),
                grid: Color32::from_rgba_unmultiplied(184, 134, 232, 46),
                label: Color32::from_rgb(206, 174, 238),
                primary: Color32::from_rgb(112, 238, 255),
                primary_fill: Color32::from_rgba_unmultiplied(84, 214, 252, 40),
                secondary: Color32::from_rgba_unmultiplied(255, 116, 198, 170),
                secondary_fill: Color32::from_rgba_unmultiplied(255, 116, 198, 28),
                vad_line: Color32::from_rgb(112, 246, 184),
                vad_fill: Color32::from_rgba_unmultiplied(82, 234, 164, 42),
                gr_line: Color32::from_rgb(255, 156, 212),
                gr_fill: Color32::from_rgba_unmultiplied(246, 122, 196, 52),
                limit_line: Color32::from_rgb(255, 96, 128),
                limit_fill: Color32::from_rgba_unmultiplied(255, 76, 112, 72),
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HotkeySlot {
    Mute,
    Bypass,
    PresetNext,
    PresetPrev,
}

#[derive(Clone, Copy)]
enum BtnIcon {
    None,
    Play,
    Stop,
    Mic,
    MicMuted,
    Headphones,
    Record,
    Refresh,
    Wand,
    Shield,
}

#[derive(Clone, Copy)]
enum BtnTone {
    Neutral,
    Blue,
    Green,
    Amber,
    Red,
}

#[derive(Clone, Debug)]
struct DiagEvent {
    elapsed_s: u64,
    category: &'static str,
    detail: String,
}

struct Meters {
    input_peak_db: f32,
    input_rms_db: f32,
    output_peak_db: f32,
    output_rms_db: f32,
    vad: f32,
    declick: f32,
    deharsh: f32,
    deplosive: f32,
    expander: f32,
    expander_in_db: f32,
    deesser: f32,
    debreath: f32,
    compressor: f32,
    compressor_in_db: f32,
    upward_boost: f32,
    mb_gr: [f32; 3],
    soft_clip: f32,
    limiter: f32,
    bypass_match_db: f32,
    eq_dyn_db: [f32; EQ_BANDS],
    aec_erle_db: f32,
    voiceprint_match: f32,
    voiceprint_red_db: f32,
}
impl Default for Meters {
    fn default() -> Self {
        Self {
            input_peak_db: -90.0,
            input_rms_db: -90.0,
            output_peak_db: -90.0,
            output_rms_db: -90.0,
            vad: 0.0,
            declick: 0.0,
            deharsh: 0.0,
            deplosive: 0.0,
            expander: 0.0,
            expander_in_db: -90.0,
            deesser: 0.0,
            debreath: 0.0,
            compressor: 0.0,
            compressor_in_db: -90.0,
            upward_boost: 0.0,
            mb_gr: [0.0; 3],
            soft_clip: 0.0,
            limiter: 0.0,
            bypass_match_db: 0.0,
            eq_dyn_db: [0.0; EQ_BANDS],
            aec_erle_db: 0.0,
            voiceprint_match: 0.0,
            voiceprint_red_db: 0.0,
        }
    }
}

struct History {
    pre_db: VecDeque<f32>,
    post_db: VecDeque<f32>,
    vad: VecDeque<f32>,
    expander_gr: VecDeque<f32>,
    compressor_gr: VecDeque<f32>,
    limiter_gr: VecDeque<f32>,
}
impl Default for History {
    fn default() -> Self {
        Self {
            pre_db: VecDeque::from(vec![-90.0; HIST_LEN]),
            post_db: VecDeque::from(vec![-90.0; HIST_LEN]),
            vad: VecDeque::from(vec![0.0; HIST_LEN]),
            expander_gr: VecDeque::from(vec![0.0; HIST_LEN]),
            compressor_gr: VecDeque::from(vec![0.0; HIST_LEN]),
            limiter_gr: VecDeque::from(vec![0.0; HIST_LEN]),
        }
    }
}
impl History {
    fn push(q: &mut VecDeque<f32>, v: f32) {
        if q.len() >= HIST_LEN {
            q.pop_front();
        }
        q.push_back(v);
    }
    fn record(&mut self, m: &Meters, running: bool) {
        if running {
            Self::push(&mut self.pre_db, m.input_peak_db);
            Self::push(&mut self.post_db, m.output_peak_db);
            Self::push(&mut self.vad, m.vad);
            Self::push(&mut self.expander_gr, m.expander);
            Self::push(&mut self.compressor_gr, m.compressor);
            Self::push(&mut self.limiter_gr, m.limiter);
        } else {
            Self::push(&mut self.pre_db, -90.0);
            Self::push(&mut self.post_db, -90.0);
            Self::push(&mut self.vad, 0.0);
            Self::push(&mut self.expander_gr, 0.0);
            Self::push(&mut self.compressor_gr, 0.0);
            Self::push(&mut self.limiter_gr, 0.0);
        }
    }
}

enum CalibState {
    Idle,
    PreCheck {
        muted: bool,
        volume_pct: f32,
        clipping: bool,
    },
    Noise {
        started: Instant,
        prev_chain: ChainSettings,
    },
    Voice {
        started: Instant,
        prev_chain: ChainSettings,
        quiet_samples: Vec<f32>,
    },
    Review {
        prev_chain: ChainSettings,
        analysis: Box<dsp::CalibAnalysis>,
        sel: dsp::CalibSelection,
        save_to_slot_b: bool,
        lock_anti_agc: bool,
        win_mic_pct: Option<f32>,
        preview_proposed: bool,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct TraySig {
    running: bool,
    muted: bool,
    bypass: bool,
    monitor: bool,
    visible: bool,
    mute_hotkey: HotkeyChoice,
    mute_mode: MuteMode,
    ptt_release_ms: u32,
    bypass_hotkey: HotkeyChoice,
    preset_next_hotkey: HotkeyChoice,
    preset_prev_hotkey: HotkeyChoice,
    hotkeys_paused: bool,
    presets_gen: u64,
}

pub struct MicFilterApp {
    config: AppConfig,
    saved: AppConfig,
    changed_at: Option<Instant>,
    shared: Arc<Shared>,
    engine: Option<Engine>,
    want_running: bool,
    next_reconnect: Option<Instant>,
    next_monitor_reconnect: Option<Instant>,
    status: String,
    error: Option<String>,
    notice: Option<(String, Instant)>,
    inputs: Vec<DeviceEntry>,
    outputs: Vec<DeviceEntry>,
    selected: ModuleKind,
    dragging: Option<usize>,
    dragging_eq: Option<usize>,
    selected_eq_band: usize,
    eq_table_view: bool,
    published: ChainSettings,
    meters: Meters,
    history: History,
    hist_accum: f32,
    spec_dt_accum: f32,
    calib: CalibState,
    calib_preview_prof_pushed: bool,
    pre_spec: SpectrumAnalyzer,
    post_spec: SpectrumAnalyzer,
    spec_scratch: [f32; FFT_SIZE],
    show_spectrogram: bool,
    spec_cols: VecDeque<[u8; SPEC_BINS]>,
    spec_pixels: Vec<Color32>,
    spec_dirty: bool,
    spec_tex: Option<egui::TextureHandle>,
    presets: Vec<String>,
    all_presets_cache: Vec<String>,
    preset_sel: String,
    preset_base_chain: Option<ChainSettings>,
    preset_name: String,
    renaming_preset: Option<(String, String)>,
    presets_gen: u64,
    last_tray_sig: Option<TraySig>,
    last_tray_meta_preset: String,
    last_tray_meta_input: String,
    last_tray_meta_agc: bool,
    // Backups & factory reset
    backups: Vec<String>,
    selected_backup: String,
    confirm_factory_reset: bool,
    // Setup Wizard (Discord / OBS)
    show_wizard: bool,
    wizard_mic: Option<String>,
    wizard_mon: Option<String>,
    wizard_app_tab: u8,
    wizard_run_calib_next: bool,
    // Hotkey recorder, conflict alerts, input clip warning, auto-refresh, default follow & off-thread Windows mic volume lock
    recording_hotkey: Option<(HotkeySlot, Instant)>,
    hotkey_conflict: Option<String>,
    suppress_shortcuts_until: Option<Instant>,
    input_clip_until: Option<Instant>,
    input_clip_events: u32,
    input_clip_rms_db: f32,
    input_max_peak_db: f32,
    output_max_peak_db: f32,
    devices_dirty_at: Option<Instant>,
    last_default_poll: Instant,
    last_def_in: Option<String>,
    last_def_out: Option<String>,
    vol_worker: sys_win::MicVolumeWorker,
    was_disconnected_hidden: bool,
    // Input stall watchdog, secondary output & AEC reconnect
    last_in_frames: u64,
    last_in_frames_at: Instant,
    next_secondary_reconnect: Option<Instant>,
    next_aec_reconnect: Option<Instant>,
    // Localhost JSON/HTTP Control API (Item 9)
    api_server: Option<ApiServer>,
    api_error: Option<String>,
    last_api_status_push: Instant,
    // Per-Mic & Per-App Auto-Profiles (Item 8)
    last_app_poll: Instant,
    last_matched_app_exe: Option<String>,
    pre_app_profile_snap: Option<(ChainSettings, String, Option<ChainSettings>)>,
    last_profile_mic_name: Option<String>,
    new_app_rule_exe: String,
    new_app_rule_preset: String,
    running_exes_cache: Vec<String>,
    // A/B chain comparison (independent undo/redo & preset context per slot)
    ab_is_b: bool,
    ab_other: ChainSettings,
    ab_other_undo: Vec<ChainSettings>,
    ab_other_redo: Vec<ChainSettings>,
    ab_other_preset_sel: String,
    ab_other_preset_base: Option<ChainSettings>,
    // Undo / Redo history (debounced for slider drags)
    undo_stack: Vec<ChainSettings>,
    redo_stack: Vec<ChainSettings>,
    undo_baseline: ChainSettings,
    undo_last_seen: ChainSettings,
    undo_dirty_at: Option<Instant>,
    // Sidebar tab, Shortcuts modal & Audio Diagnostics modal (#13 + Event Log)
    sidebar_tab: SidebarTab,
    show_diagnostics: bool,
    diag_report: Option<DiagReport>,
    diag_events: VecDeque<DiagEvent>,
    app_started_at: Instant,
    last_logged_underruns: u64,
    last_logged_agc_blocks: u32,
    show_shortcuts: bool,
    // Auto-updater (GitHub Releases + SHA-256 + Update & Restart) & Windows startup state
    updater: UpdateManager,
    startup_update_at: Option<Instant>,
    update_banner_dismissed_ver: Option<String>,
    update_notified_ver: Option<String>,
    show_release_notes: Option<ReleaseInfo>,
    old_binary_cleaned: bool,
    start_with_windows: bool,
    // Desktop Gadget Mini-Mode & Floating In-Game OSD
    mini_mode: bool,
    pre_mini_size: [f32; 2],
    last_mini_aot: bool,
    last_mini_slim: bool,
    osd_click_through_applied: Option<bool>,
    osd_init_frames: u8,
    osd_reset_pos: bool,
    // Mic-Check waveform scrubber state
    rec_wave_peaks: Vec<f32>,
    rec_wave_dur_ms: u32,
    dragging_loop_handle: Option<u8>,
    // Non-fatal inline status notes for AEC loopback & Voiceprint enrollment
    aec_last_error: Option<String>,
    vp_last_error: Option<String>,
    // System tray & live Aero glass state
    sys: SystemBridge,
    visible: bool,
    pending_start_hide: bool,
    vis_settle_until: Instant,
    quitting: bool,
    glass_reapply: u8,
    last_glass: ([u8; 3], u8, bool, bool),
    last_dark_mode: bool,
    last_icon_rgb: [u8; 3],
    last_analyzer_palette: AnalyzerPalette,
    last_win_theme_poll: Instant,
    last_logic: Instant,
}

impl MicFilterApp {
    pub fn new(cc: &eframe::CreationContext<'_>, force_show: bool, updated_from: Option<String>) -> Self {
        setup_win7_fonts(&cc.egui_ctx);
        let config_exists = config_path().exists();
        let mut config = AppConfig::load();
        apply_win7_theme(&cc.egui_ctx, config.dark_mode);
        cc.egui_ctx.options_mut(|o| o.zoom_with_keyboard = false);
        cc.egui_ctx.set_zoom_factor(config.ui_zoom.clamp(0.80, 1.50));
        // Existing users upgrading don't get interrupted by the first-run wizard (they can open it anytime)
        if config_exists && !config.setup_done {
            config.setup_done = true;
        }
        // If configured for Push-to-Talk with a hotkey assigned, start muted until the PTT key is held.
        if config.mute_mode == MuteMode::PushToTalk && config.mute_hotkey != HotkeyChoice::None {
            config.chain.muted = true;
        }
        let shared = Shared::new(&config);
        shared.set_voiceprint_profile(config.voiceprint_profile.clone());
        let (inputs, outputs) = audio::list_devices();
        let presets = list_presets();
        let mut all_presets: Vec<String> = built_in_presets().into_iter().map(|(n, _)| n.to_string()).collect();
        all_presets.extend(presets.iter().cloned());
        let start_visible = force_show || !config.start_minimized;
        let tray_sig_init = TraySig {
            running: false,
            muted: config.chain.muted,
            bypass: config.chain.bypass,
            monitor: config.monitor_enabled,
            visible: start_visible,
            mute_hotkey: config.mute_hotkey,
            mute_mode: config.mute_mode,
            ptt_release_ms: config.ptt_release_ms.round().clamp(0.0, 2000.0) as u32,
            bypass_hotkey: config.bypass_hotkey,
            preset_next_hotkey: config.preset_next_hotkey,
            preset_prev_hotkey: config.preset_prev_hotkey,
            hotkeys_paused: false,
            presets_gen: 0,
        };
        let tray_init = TrayState {
            running: tray_sig_init.running,
            muted: tray_sig_init.muted,
            bypass: tray_sig_init.bypass,
            monitor: tray_sig_init.monitor,
            visible: tray_sig_init.visible,
            mute_hotkey: tray_sig_init.mute_hotkey,
            mute_mode: tray_sig_init.mute_mode,
            ptt_release_ms: tray_sig_init.ptt_release_ms,
            bypass_hotkey: tray_sig_init.bypass_hotkey,
            preset_next_hotkey: tray_sig_init.preset_next_hotkey,
            preset_prev_hotkey: tray_sig_init.preset_prev_hotkey,
            hotkeys_paused: tray_sig_init.hotkeys_paused,
            active_preset: String::new(),
            presets: all_presets.clone(),
        };
        let sys = SystemBridge::new(cc.egui_ctx.clone(), tray_init);
        let initial_chain = config.chain;
        let tint_rgb = config.effective_tint_rgb();
        let glass_key = (
            tint_rgb,
            (config.aero_opacity * 100.0).round() as u8,
            config.dark_mode,
            config.aero_blur,
        );
        if start_visible {
            let _ = sys_win::apply_aero_glass(
                tint_rgb,
                config.aero_opacity,
                config.dark_mode,
                config.aero_blur,
            );
        }
        let glass_reapply = if start_visible { 3 } else { 0 };
        let (last_def_in, last_def_out) = audio::default_device_ids();
        let vol_worker = sys_win::MicVolumeWorker::new(
            config.input_device.clone(),
            config.mic_vol_lock_enabled,
            config.mic_vol_lock_pct,
            start_visible,
        );
        let pre_mini_size = config.window_size.unwrap_or([1200.0, 800.0]);
        let backups = list_settings_backups();
        let selected_backup = backups.first().cloned().unwrap_or_default();
        let show_wizard = !config.setup_done && start_visible;
        let wizard_mic = config.input_device.clone().or_else(|| {
            inputs
                .iter()
                .find(|d| !d.name.to_ascii_lowercase().contains("cable output") && d.is_default)
                .or_else(|| inputs.iter().find(|d| !d.name.to_ascii_lowercase().contains("cable output")))
                .map(|d| d.id.clone())
        });
        let wizard_mon = config.monitor_device.clone().or_else(|| {
            outputs
                .iter()
                .find(|d| !audio::is_virtual_cable_output(&d.name) && d.is_default)
                .or_else(|| outputs.iter().find(|d| !audio::is_virtual_cable_output(&d.name)))
                .map(|d| d.id.clone())
        });

        let pending_start_hide = !force_show && config.start_minimized;
        let now = Instant::now();
        let startup_update_at = if config.auto_check_updates {
            Some(now + Duration::from_secs(5))
        } else {
            None
        };
        let updater = UpdateManager::new(cc.egui_ctx.clone());
        let post_update_notice = updated_from.map(|old| {
            (
                format!("Updated Mic Filter v{old} -> v{}!", updater::CURRENT_VERSION),
                now,
            )
        });
        let mut app = Self {
            saved: config.clone(),
            published: initial_chain,
            config,
            changed_at: None,
            shared,
            engine: None,
            want_running: false,
            next_reconnect: None,
            next_monitor_reconnect: None,
            status: "Ready — click Start to activate microphone filtering".into(),
            error: None,
            notice: post_update_notice,
            inputs,
            outputs,
            selected: ModuleKind::NoiseSuppression,
            dragging: None,
            dragging_eq: None,
            selected_eq_band: 3,
            eq_table_view: false,
            meters: Meters::default(),
            history: History::default(),
            hist_accum: 0.0,
            spec_dt_accum: 0.0,
            calib: CalibState::Idle,
            calib_preview_prof_pushed: false,
            pre_spec: SpectrumAnalyzer::default(),
            post_spec: SpectrumAnalyzer::default(),
            spec_scratch: [0.0; FFT_SIZE],
            show_spectrogram: false,
            spec_cols: VecDeque::from(vec![[0u8; SPEC_BINS]; SPEC_W]),
            spec_pixels: Vec::with_capacity(SPEC_W * SPEC_BINS),
            spec_dirty: true,
            spec_tex: None,
            presets,
            all_presets_cache: all_presets,
            preset_sel: String::new(),
            preset_base_chain: None,
            preset_name: String::new(),
            renaming_preset: None,
            presets_gen: 0,
            last_tray_sig: Some(tray_sig_init),
            last_tray_meta_preset: String::new(),
            last_tray_meta_input: String::new(),
            last_tray_meta_agc: false,
            backups,
            selected_backup,
            confirm_factory_reset: false,
            show_wizard,
            wizard_mic,
            wizard_mon,
            wizard_app_tab: 0,
            wizard_run_calib_next: false,
            recording_hotkey: None,
            hotkey_conflict: None,
            suppress_shortcuts_until: None,
            input_clip_until: None,
            input_clip_events: 0,
            input_clip_rms_db: -90.0,
            input_max_peak_db: -90.0,
            output_max_peak_db: -90.0,
            devices_dirty_at: None,
            last_default_poll: now,
            last_def_in,
            last_def_out,
            vol_worker,
            was_disconnected_hidden: false,
            last_in_frames: 0,
            last_in_frames_at: now,
            next_secondary_reconnect: None,
            next_aec_reconnect: None,
            api_server: None,
            api_error: None,
            last_api_status_push: now,
            last_app_poll: now,
            last_matched_app_exe: None,
            pre_app_profile_snap: None,
            last_profile_mic_name: None,
            new_app_rule_exe: String::new(),
            new_app_rule_preset: "Discord Clean".into(),
            running_exes_cache: Vec::new(),
            ab_is_b: false,
            ab_other: initial_chain,
            ab_other_undo: Vec::new(),
            ab_other_redo: Vec::new(),
            ab_other_preset_sel: String::new(),
            ab_other_preset_base: None,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            undo_baseline: initial_chain,
            undo_last_seen: initial_chain,
            undo_dirty_at: None,
            sidebar_tab: SidebarTab::Chain,
            show_diagnostics: false,
            diag_report: None,
            diag_events: VecDeque::with_capacity(64),
            app_started_at: now,
            last_logged_underruns: 0,
            last_logged_agc_blocks: 0,
            show_shortcuts: false,
            updater,
            startup_update_at,
            update_banner_dismissed_ver: None,
            update_notified_ver: None,
            show_release_notes: None,
            old_binary_cleaned: false,
            start_with_windows: sys_win::get_start_with_windows(),
            mini_mode: false,
            pre_mini_size,
            last_mini_aot: true,
            last_mini_slim: false,
            osd_click_through_applied: None,
            osd_init_frames: 0,
            osd_reset_pos: false,
            rec_wave_peaks: Vec::new(),
            rec_wave_dur_ms: 0,
            dragging_loop_handle: None,
            aec_last_error: None,
            vp_last_error: None,
            sys,
            visible: start_visible,
            pending_start_hide,
            vis_settle_until: now + Duration::from_millis(400),
            quitting: false,
            glass_reapply,
            last_glass: glass_key,
            last_dark_mode: glass_key.2,
            last_icon_rgb: tint_rgb,
            last_analyzer_palette: AnalyzerPalette::AeroSapphire,
            last_win_theme_poll: now - Duration::from_secs(10),
            last_logic: now,
        };
        app.last_mini_aot = app.config.mini_always_on_top;
        app.last_mini_slim = app.config.mini_slim_bar;
        app.last_analyzer_palette = app.config.analyzer_palette;
        app.sync_device_names();
        app.sync_api_server(&cc.egui_ctx);
        if app.config.auto_start {
            app.start();
        }
        app
    }

    /// Record a timestamped diagnostic event (capped at 64 entries) for the Diagnostics Event Log.
    fn push_diag_event(&mut self, category: &'static str, detail: impl Into<String>) {
        if self.diag_events.len() >= 64 {
            self.diag_events.pop_front();
        }
        self.diag_events.push_back(DiagEvent {
            elapsed_s: self.app_started_at.elapsed().as_secs(),
            category,
            detail: detail.into(),
        });
    }

    /// Build a clean, copy-ready plaintext diagnostic & support report.
    fn build_support_report(&self) -> String {
        let mut out = String::with_capacity(1024);
        let up = self.app_started_at.elapsed().as_secs();
        out.push_str(&format!(
            "Mic Filter v{} — Diagnostic Report (uptime {}m {:02}s)\n",
            updater::CURRENT_VERSION,
            up / 60,
            up % 60
        ));
        out.push_str(&format!("Status: {}\n", self.status));
        if let Some(ref eng) = self.engine {
            let iso = match eng.output_isolation {
                ActiveIsolation::SharedCommunications => "SharedCommunications",
                ActiveIsolation::Exclusive => "Exclusive",
                ActiveIsolation::None => "None",
            };
            out.push_str(&format!(
                "Engine: in='{}' (raw={} ll={} failover={}) | out='{}' (iso={} ll={})\n",
                eng.active_input_name,
                eng.input_raw_active,
                eng.input_low_latency_active,
                eng.using_failover_input,
                eng.active_output_name,
                iso,
                eng.output_low_latency_active,
            ));
            out.push_str(&format!(
                "Telemetry: lat~{:.1}ms | cpu={:.1}% | underruns={} | drift={:+.0}ppm | lufs={:.1}\n",
                self.estimated_latency_ms(),
                self.shared.dsp_load_pct.load(),
                self.shared.underruns.load(Ordering::Relaxed),
                self.shared.drift_ppm.load(),
                self.shared.lufs_short_term.load(),
            ));
        } else {
            out.push_str("Engine: stopped\n");
        }
        out.push_str(&format!(
            "Chain: denoiser={:?} | aec={} | voiceprint={} | multiband={} | upward={} | soft_clip={} | voice_fx={:?}\n",
            self.config.chain.noise.engine,
            self.config.chain.aec.enabled,
            self.config.chain.voiceprint.enabled,
            self.config.chain.compressor.multiband_enabled,
            self.config.chain.compressor.upward_enabled,
            self.config.chain.limiter.soft_clip_enabled,
            if self.config.chain.voice_fx.enabled { self.config.chain.voice_fx.mode } else { VoiceFxMode::Off },
        ));
        if let Some(ref rep) = self.diag_report {
            out.push_str("\nHealth Checks:\n");
            for it in &rep.items {
                let sev = match it.severity {
                    DiagSeverity::Ok => "OK",
                    DiagSeverity::Warn => "WARN",
                    DiagSeverity::Error => "ERR",
                };
                out.push_str(&format!("  [{sev}] {} — {}\n", it.title, it.detail));
            }
        }
        if !self.diag_events.is_empty() {
            out.push_str("\nRecent Events:\n");
            for ev in self.diag_events.iter().rev().take(24) {
                out.push_str(&format!(
                    "  [+{:02}:{:02}] [{}] {}\n",
                    ev.elapsed_s / 60,
                    ev.elapsed_s % 60,
                    ev.category,
                    ev.detail
                ));
            }
        }
        out
    }

    /// Currently active physical capture device ID (prefers the live engine's active mic so
    /// Anti-AGC, Diagnostics, and Auto-Calibrate stay pointed at the failover mic during failover).
    fn active_input_id(&self) -> Option<&str> {
        self.engine
            .as_ref()
            .map(|e| e.active_input_id.as_str())
            .or(self.config.input_device.as_deref())
    }

    fn glass_style(&self) -> ([u8; 3], f32, f32) {
        (self.config.effective_tint_rgb(), self.config.aero_opacity, self.config.glass_sheen)
    }

    fn format_ll_periods(&self, eng: &Engine) -> Option<String> {
        let in_sr = self
            .inputs
            .iter()
            .find(|d| d.id == eng.active_input_id)
            .or_else(|| self.resolved_input_entry())
            .map(|d| d.sample_rate)
            .filter(|&r| r > 0)
            .unwrap_or(48_000) as f32;
        let out_sr = self
            .outputs
            .iter()
            .find(|d| d.id == eng.active_output_id)
            .or_else(|| self.resolved_output_entry())
            .map(|d| d.sample_rate)
            .filter(|&r| r > 0)
            .unwrap_or(48_000) as f32;
        let mut parts: Vec<String> = Vec::new();
        if eng.input_period_frames > 0 {
            let ms = eng.input_period_frames as f32 * 1000.0 / in_sr;
            parts.push(format!("In {ms:.1} ms"));
        }
        if eng.output_period_frames > 0 {
            let ms = eng.output_period_frames as f32 * 1000.0 / out_sr;
            parts.push(format!("Out {ms:.1} ms"));
        }
        if parts.is_empty() {
            None
        } else {
            Some(parts.join(" · "))
        }
    }

    fn run_diagnostics(&mut self) {
        self.refresh_devices_and_follow_defaults(false);
        let mut items: Vec<DiagItem> = Vec::new();
        let in_dev = self.resolved_input_entry().cloned();
        let out_dev = self.resolved_output_entry().cloned();
        let mon_dev = self.resolved_monitor_entry().cloned();

        // 1. Sample Rate Alignment (48 kHz recommended for RNNoise / DeepFilterNet3)
        let mut mismatches: Vec<String> = Vec::new();
        if let Some(ref d) = in_dev {
            if d.sample_rate > 0 && d.sample_rate != 48_000 {
                mismatches.push(format!("Input ({} Hz)", d.sample_rate));
            }
        }
        if let Some(ref d) = out_dev {
            if d.sample_rate > 0 && d.sample_rate != 48_000 {
                mismatches.push(format!("Output ({} Hz)", d.sample_rate));
            }
        }
        if self.config.monitor_enabled {
            if let Some(ref d) = mon_dev {
                if d.sample_rate > 0 && d.sample_rate != 48_000 {
                    mismatches.push(format!("Monitor ({} Hz)", d.sample_rate));
                }
            }
        }
        if mismatches.is_empty() {
            items.push(DiagItem {
                title: "Sample Rate (48 kHz Native)".into(),
                detail: "Input and output devices match Mic Filter's 48 kHz internal rate (lowest latency, zero resampling).".into(),
                severity: DiagSeverity::Ok,
                action: DiagAction::None,
                action_label: String::new(),
            });
        } else {
            items.push(DiagItem {
                title: "Sample Rate Mismatch Detected".into(),
                detail: format!(
                    "{} not running at 48,000 Hz. Mic Filter resamples automatically, but setting all devices to 48000 Hz in Windows Sound Panel reduces latency and clock drift.",
                    mismatches.join(", ")
                ),
                severity: DiagSeverity::Warn,
                action: DiagAction::OpenClassicSound,
                action_label: "Open Sound Panel".into(),
            });
        }

        // 2. Physical Microphone Windows Volume & Mute Check (WASAPI)
        if let Some(vol) = sys_win::get_endpoint_volume_info(self.active_input_id(), true) {
            if vol.muted {
                items.push(DiagItem {
                    title: "Microphone is Muted in Windows".into(),
                    detail: "Your selected microphone is hardware/OS muted inside Windows Sound Settings, so no audio can reach Mic Filter.".into(),
                    severity: DiagSeverity::Error,
                    action: DiagAction::UnmuteMic,
                    action_label: "Unmute Mic Now".into(),
                });
            } else if self.input_clip_until.is_some() {
                let advice = audio::recommend_mic_level_for_clip(
                    Some(vol.volume_pct),
                    self.input_clip_rms_db,
                    self.input_clip_events.max(1),
                );
                let (action, action_label) = match advice.suggested_os_pct {
                    Some(t) => (DiagAction::SetMicVol(t.round().clamp(1.0, 100.0) as u8), format!("Set Mic to {t:.0}%")),
                    None => (DiagAction::OpenClassicSound, "Open Sound Panel".into()),
                };
                items.push(DiagItem {
                    title: format!("Microphone Input Clipping ({:.0}% OS level)", vol.volume_pct),
                    detail: advice.summary,
                    severity: DiagSeverity::Warn,
                    action,
                    action_label,
                });
            } else if vol.volume_pct < 40.0 {
                items.push(DiagItem {
                    title: format!("Windows Mic Level is Low ({:.0}%)", vol.volume_pct),
                    detail: "Low Windows mic volume can starve noise suppression and distant speech (unless your mic has a high physical gain knob). Raising it to 75–85% usually gives cleaner signal-to-noise.".into(),
                    severity: DiagSeverity::Warn,
                    action: DiagAction::SetMicVol(85),
                    action_label: "Set Mic to 85%".into(),
                });
            } else {
                items.push(DiagItem {
                    title: format!("Windows Mic Endpoint OK ({:.0}%, unmuted)", vol.volume_pct),
                    detail: if self.config.mic_vol_lock_enabled {
                        format!("Anti-AGC Volume Lock is active at {:.0}%.", self.config.mic_vol_lock_pct)
                    } else {
                        "Mic is active. Enable Anti-AGC Lock if Discord, Chrome, or Steam ever moves your Windows mic slider.".into()
                    },
                    severity: DiagSeverity::Ok,
                    action: if self.config.mic_vol_lock_enabled { DiagAction::None } else { DiagAction::EnableAntiAgc },
                    action_label: "Enable Anti-AGC".into(),
                });
            }
        } else {
            items.push(DiagItem {
                title: "Windows Mic Endpoint Unavailable".into(),
                detail: "Could not read Windows endpoint volume for the selected input (device may be unplugged or virtual).".into(),
                severity: DiagSeverity::Warn,
                action: DiagAction::OpenClassicSound,
                action_label: "Open Sound Panel".into(),
            });
        }

        // 3. Virtual Cable Routing & Output Mute/Volume Check
        let has_cable = self.outputs.iter().any(|d| audio::is_virtual_cable_output(&d.name));
        let routing_to_cable = out_dev.as_ref().is_some_and(|d| audio::is_virtual_cable_output(&d.name));
        if self.has_feedback_loop() {
            items.push(DiagItem {
                title: "Virtual Cable Feedback Loop!".into(),
                detail: "CABLE Output is selected as Input while VB-Audio Virtual Cable is selected as Output. Select your physical microphone as Input.".into(),
                severity: DiagSeverity::Error,
                action: DiagAction::OpenWizard,
                action_label: "Open Setup Wizard".into(),
            });
        } else if !has_cable {
            items.push(DiagItem {
                title: "VB-Audio Virtual Cable Not Detected".into(),
                detail: "To feed cleaned audio into Discord, OBS, or games, install the free VB-Audio Virtual Cable driver and run Setup Wizard.".into(),
                severity: DiagSeverity::Warn,
                action: DiagAction::OpenWizard,
                action_label: "Open Setup Wizard".into(),
            });
        } else if !routing_to_cable {
            items.push(DiagItem {
                title: "Output Not Routed to Virtual Cable".into(),
                detail: format!(
                    "Currently outputting to {}. Use Setup Wizard if you want Discord/OBS to receive Mic Filter via VB-Cable.",
                    out_dev.as_ref().map(|d| d.name.as_str()).unwrap_or("System default")
                ),
                severity: DiagSeverity::Warn,
                action: DiagAction::OpenWizard,
                action_label: "Route to VB-Cable".into(),
            });
        } else if let Some(ovol) = sys_win::get_endpoint_volume_info(self.config.output_device.as_deref(), false) {
            if ovol.muted || ovol.volume_pct < 80.0 {
                items.push(DiagItem {
                    title: if ovol.muted {
                        "VB-Cable Output is Muted in Windows!".into()
                    } else {
                        format!("VB-Cable Output Volume is Low ({:.0}%)", ovol.volume_pct)
                    },
                    detail: "Windows playback volume for VB-Audio Virtual Cable directly scales what Discord/OBS hears. Keep it unmuted at 100%.".into(),
                    severity: DiagSeverity::Error,
                    action: DiagAction::FixOutputVol,
                    action_label: "Fix Cable to 100%".into(),
                });
            } else {
                items.push(DiagItem {
                    title: format!("Virtual Cable Routing OK ({:.0}%)", ovol.volume_pct),
                    detail: "VB-Audio Virtual Cable is active, unmuted, and receiving processed audio cleanly.".into(),
                    severity: DiagSeverity::Ok,
                    action: DiagAction::None,
                    action_label: String::new(),
                });
            }
        }

        // 3b. Discord Whole-Screen Share Isolation Check
        if let Some(ref eng) = self.engine {
            match eng.output_isolation {
                ActiveIsolation::SharedCommunications => {
                    if eng.windows_ducking_disabled {
                        items.push(DiagItem {
                            title: "Screen-Share Isolation Active (Shared · OBS-safe)".into(),
                            detail: "Mic Filter outputs in isolated Shared Communications mode so Discord Whole-Screen Share will not echo your mic while OBS and soundboards can still share VB-Cable.".into(),
                            severity: DiagSeverity::Ok,
                            action: DiagAction::None,
                            action_label: String::new(),
                        });
                    } else {
                        items.push(DiagItem {
                            title: "Screen-Share Isolated, but Windows Ducking is Enabled".into(),
                            detail: "Shared Isolated mode is active, but Windows Sound Panel → Communications is not set to \"Do nothing\" (other apps may drop in volume). Click below to disable Windows Ducking automatically.".into(),
                            severity: DiagSeverity::Warn,
                            action: DiagAction::DisableDucking,
                            action_label: "Disable Ducking".into(),
                        });
                    }
                }
                ActiveIsolation::Exclusive => {
                    items.push(DiagItem {
                        title: "Screen-Share Isolation Active (WASAPI Exclusive)".into(),
                        detail: "VB-Cable is running in WASAPI Exclusive Mode so Discord Whole-Screen Share cannot capture your mic output (and Windows never ducks other apps).".into(),
                        severity: DiagSeverity::Ok,
                        action: DiagAction::None,
                        action_label: String::new(),
                    });
                }
                ActiveIsolation::None => {
                    if let Some(ref note) = eng.output_isolation_note {
                        items.push(DiagItem {
                            title: "Screen-Share Isolation Fell Back to Standard".into(),
                            detail: note.clone(),
                            severity: DiagSeverity::Warn,
                            action: DiagAction::OpenClassicSound,
                            action_label: "Open Sound Panel".into(),
                        });
                    } else if routing_to_cable {
                        items.push(DiagItem {
                            title: "Screen-Share Isolation Disabled".into(),
                            detail: "Discord Whole-Screen Share (Windows 11 Process Loopback) may pick up your mic output on VB-Cable. Set Screen-share isolation to Auto in Devices.".into(),
                            severity: DiagSeverity::Warn,
                            action: DiagAction::None,
                            action_label: String::new(),
                        });
                    }
                }
            }
        }
        if self.config.monitor_enabled && mon_dev.as_ref().is_some_and(|d| d.is_default) {
            let mon_iso = self.engine.as_ref().is_some_and(|e| e.monitor_isolated);
            if !mon_iso {
                items.push(DiagItem {
                    title: "Headphone Monitor Uses Default Speakers".into(),
                    detail: "Monitor is active on your default Windows playback device, so screen shares or desktop recorders can pick up your monitored voice. Turn Monitor off while streaming or pick a separate headphone output.".into(),
                    severity: DiagSeverity::Warn,
                    action: DiagAction::None,
                    action_label: String::new(),
                });
            }
        }

        // 3c. WASAPI RAW Capture & IAudioClient3 Low-Latency Shared Mode Check
        if let Some(ref eng) = self.engine {
            let raw_txt = if eng.input_raw_active {
                "RAW active (OEM/Windows APOs bypassed)"
            } else if self.config.raw_capture {
                "RAW requested, driver fell back to standard capture"
            } else {
                "RAW disabled (Windows/OEM mic APOs may still run)"
            };
            let ll_txt = if eng.input_low_latency_active || eng.output_low_latency_active {
                match self.format_ll_periods(eng) {
                    Some(p) => format!("Low-Latency Shared active ({p})"),
                    None => "Low-Latency Shared active".into(),
                }
            } else if self.config.low_latency_shared {
                "Low-Latency Shared requested, driver used standard 10 ms period".into()
            } else {
                "Low-Latency Shared off (standard 10 ms shared period)".into()
            };
            let raw_fallback = self.config.raw_capture && !eng.input_raw_active;
            let ll_fallback = self.config.low_latency_shared
                && !eng.input_low_latency_active
                && !eng.output_low_latency_active;
            let severity = if raw_fallback || ll_fallback {
                DiagSeverity::Warn
            } else {
                DiagSeverity::Ok
            };
            let title = if eng.input_raw_active
                && (eng.input_low_latency_active || eng.output_low_latency_active)
            {
                "WASAPI RAW + Low-Latency Shared Active".into()
            } else if eng.input_raw_active {
                "WASAPI RAW Capture Active".into()
            } else if raw_fallback || ll_fallback {
                "WASAPI RAW / Low-Latency Fallback".into()
            } else {
                "WASAPI Capture Mode (Standard)".into()
            };
            items.push(DiagItem {
                title,
                detail: format!("{raw_txt}. {ll_txt}."),
                severity,
                action: DiagAction::None,
                action_label: String::new(),
            });
        }

        // 4. Running VoIP / Streaming / Competing DSP App Check
        let running_apps = sys_win::detect_running_audio_apps();
        if running_apps.is_empty() {
            items.push(DiagItem {
                title: "No Conflicting Audio Apps Detected".into(),
                detail: "No competing VoIP or DSP processes detected right now.".into(),
                severity: DiagSeverity::Ok,
                action: DiagAction::None,
                action_label: String::new(),
            });
        } else {
            let competing = running_apps.iter().any(|a| {
                matches!(
                    *a,
                    "NVIDIA Broadcast" | "VoiceMeeter" | "SteelSeries Sonar" | "Krisp" | "Elgato Wave Link"
                )
            });
            items.push(DiagItem {
                title: format!("Detected Active Apps: {}", running_apps.join(", ")),
                detail: if competing {
                    "Another audio DSP app is running alongside Mic Filter. Avoid double-filtering your mic (disable noise suppression in the other app or Discord Krisp).".into()
                } else {
                    "Remember to pick CABLE Output as your mic in these apps and turn OFF their built-in Krisp / Noise Suppression / AGC so your voice isn't double-processed.".into()
                },
                severity: DiagSeverity::Warn,
                action: DiagAction::None,
                action_label: String::new(),
            });
        }

        // 5. DSP Load, Buffer & Dropout Health
        let drops = self.shared.underruns.load(Ordering::Relaxed);
        let cpu = self.shared.dsp_load_pct.load();
        if self.engine.is_none() {
            items.push(DiagItem {
                title: "Audio Engine Stopped".into(),
                detail: "Click Start in the toolbar to test live latency, CPU load, and dropouts.".into(),
                severity: DiagSeverity::Warn,
                action: DiagAction::None,
                action_label: String::new(),
            });
        } else if cpu > 60.0 && self.config.chain.noise.engine == DenoiserEngine::DeepFilterNet3 {
            items.push(DiagItem {
                title: format!("High DSP CPU Load ({cpu:.1}%)"),
                detail: "DeepFilterNet3 is using heavy CPU on this machine. Switching to RNNoise (10 ms) drops CPU load drastically.".into(),
                severity: DiagSeverity::Warn,
                action: DiagAction::SwitchRnNoise,
                action_label: "Switch to RNNoise".into(),
            });
        } else if drops > 2 && self.config.buffer_ms < 80.0 {
            items.push(DiagItem {
                title: format!("Audio Dropouts Detected ({drops})"),
                detail: format!("Output buffer is {:.0} ms. Increasing Buffer by +10 ms absorbs scheduling jitter cleanly.", self.config.buffer_ms),
                severity: DiagSeverity::Warn,
                action: DiagAction::BumpBuffer,
                action_label: "Buffer +10 ms".into(),
            });
        } else {
            let lat = self.estimated_latency_ms();
            items.push(DiagItem {
                title: format!("DSP Health OK (~{lat:.0} ms · {cpu:.1}% CPU · {drops} drops)"),
                detail: format!(
                    "Engine: {} · Clock drift compensation: {:+.0} ppm.",
                    self.config.chain.noise.engine.label(),
                    self.shared.drift_ppm.load()
                ),
                severity: DiagSeverity::Ok,
                action: DiagAction::None,
                action_label: String::new(),
            });
        }

        self.diag_report = Some(DiagReport { items, running_apps });
    }

    fn hide_to_tray(&mut self, ctx: &egui::Context) {
        if self.recording_hotkey.take().is_some() {
            sys_win::reset_hotkey_capture();
        }
        self.visible = false;
        self.vis_settle_until = Instant::now() + Duration::from_millis(400);
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
    }

    fn show_window(&mut self, ctx: &egui::Context) {
        self.visible = true;
        self.vis_settle_until = Instant::now() + Duration::from_millis(400);
        self.glass_reapply = 3; // Re-apply DWM frosted Aero glass across frames after ShowWindow(SW_SHOW)
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
    }

    fn apply_update_and_restart(&mut self, ctx: &egui::Context, staged_path: &std::path::Path) {
        self.stop();
        self.save_config();
        self.sys.shutdown();
        sys_win::release_single_instance();
        match updater::swap_and_relaunch(staged_path) {
            Ok(()) => std::process::exit(0),
            Err(e) => {
                // Re-acquire the single-instance mutex and keep it held until `main()`'s guard drops.
                if let Some(guard) = sys_win::acquire_single_instance() {
                    std::mem::forget(guard);
                }
                // Restore system tray & global hotkeys if the swap failed so the app stays fully usable
                let tray_init = TrayState {
                    running: false,
                    muted: self.config.chain.muted,
                    bypass: self.config.chain.bypass,
                    monitor: self.config.monitor_enabled,
                    visible: self.visible,
                    mute_hotkey: self.config.mute_hotkey,
                    mute_mode: self.config.mute_mode,
                    ptt_release_ms: self.config.ptt_release_ms.round().clamp(0.0, 2000.0) as u32,
                    bypass_hotkey: self.config.bypass_hotkey,
                    preset_next_hotkey: self.config.preset_next_hotkey,
                    preset_prev_hotkey: self.config.preset_prev_hotkey,
                    hotkeys_paused: self.recording_hotkey.is_some(),
                    active_preset: self.preset_sel.clone(),
                    presets: self.all_presets_cache.clone(),
                };
                self.sys = SystemBridge::new(ctx.clone(), tray_init);
                self.last_tray_sig = None;
                self.error = Some(format!("Update failed (original binary kept safely): {e}"));
            }
        }
    }

    fn clear_clip_warning(&mut self) {
        self.input_clip_until = None;
        self.input_clip_events = 0;
        self.input_clip_rms_db = -90.0;
        self.shared.input_clipped.store(false, Ordering::Release);
        self.shared.input_clip_events.store(0, Ordering::Relaxed);
        self.shared.input_clip_rms.store(0.0);
    }

    /// Set the selected microphone's Windows OS endpoint volume (and unmute), keeping Anti-AGC
    /// Volume Lock in sync when enabled so the background guard never reverts the user's own click.
    fn apply_os_mic_level(&mut self, target_pct: f32) -> Result<f32, String> {
        let clamped = target_pct.clamp(1.0, 100.0).round();
        let active_in = self.active_input_id().map(str::to_owned);
        sys_win::fix_endpoint_volume(active_in.as_deref(), true, Some(clamped))?;
        if self.config.mic_vol_lock_enabled {
            self.config.mic_vol_lock_pct = clamped;
            self.vol_worker
                .sync(active_in.as_deref(), true, clamped, true);
        }
        self.vol_worker.set_live_pct_hint(clamped);
        self.clear_clip_warning();
        Ok(clamped)
    }

    fn show_notice(&mut self, msg: impl Into<String>) {
        self.notice = Some((msg.into(), Instant::now()));
    }

    fn play_cue(&self, kind: ChimeKind) {
        if self.config.sound_cues && self.engine.is_some() {
            audio::play_chime(kind, self.config.monitor_device.as_deref());
        }
    }

    fn set_muted(&mut self, muted: bool) {
        if self.config.chain.muted != muted {
            self.config.chain.muted = muted;
            self.play_cue(if muted { ChimeKind::Muted } else { ChimeKind::Unmuted });
        }
    }

    fn toggle_mute(&mut self) {
        let next = !self.config.chain.muted;
        self.set_muted(next);
    }

    fn toggle_bypass(&mut self) {
        self.config.chain.bypass = !self.config.chain.bypass;
        self.play_cue(if self.config.chain.bypass {
            ChimeKind::BypassOn
        } else {
            ChimeKind::BypassOff
        });
    }

    fn resolved_input_entry(&self) -> Option<&DeviceEntry> {
        self.config
            .input_device
            .as_ref()
            .and_then(|id| self.inputs.iter().find(|d| &d.id == id))
            .or_else(|| self.inputs.iter().find(|d| d.is_default))
    }

    fn resolved_output_entry(&self) -> Option<&DeviceEntry> {
        self.config
            .output_device
            .as_ref()
            .and_then(|id| self.outputs.iter().find(|d| &d.id == id))
            .or_else(|| self.outputs.iter().find(|d| d.is_default))
    }

    fn resolved_monitor_entry(&self) -> Option<&DeviceEntry> {
        self.config
            .monitor_device
            .as_ref()
            .and_then(|id| self.outputs.iter().find(|d| &d.id == id))
            .or_else(|| self.outputs.iter().find(|d| d.is_default))
    }

    fn has_feedback_loop(&self) -> bool {
        let Some(inp) = self.resolved_input_entry() else {
            return false;
        };
        if let Some(out) = self.resolved_output_entry() {
            if audio::is_feedback_loop_pair(&inp.name, &out.name) {
                return true;
            }
        }
        if self.config.monitor_enabled {
            if let Some(mon) = self.resolved_monitor_entry() {
                if audio::is_feedback_loop_pair(&inp.name, &mon.name) {
                    return true;
                }
            }
        }
        false
    }

    fn has_monitor_echo(&self) -> bool {
        if !self.config.monitor_enabled {
            return false;
        }
        if let (Some(out), Some(mon)) = (self.resolved_output_entry(), self.resolved_monitor_entry()) {
            out.id == mon.id
        } else {
            false
        }
    }

    fn norm_undo_snap(mut c: ChainSettings) -> ChainSettings {
        c.muted = false;
        c.deesser.audition = false;
        c.eq.solo = None;
        c
    }

    fn rebuild_presets_cache(&mut self) {
        self.presets = list_presets();
        let mut names: Vec<String> = built_in_presets().into_iter().map(|(n, _)| n.to_string()).collect();
        names.extend(self.presets.iter().cloned());
        self.all_presets_cache = names;
        self.presets_gen = self.presets_gen.wrapping_add(1);
    }

    fn load_preset_by_name(&mut self, name: &str) -> bool {
        let (canonical, loaded) = built_in_presets()
            .into_iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(n, c)| (n.to_string(), Ok(c)))
            .unwrap_or_else(|| (name.to_string(), load_preset(name)));
        match loaded {
            Ok(c) => {
                self.push_undo_checkpoint();
                self.config.apply_preset_chain(c, self.config.lock_calibration_on_preset);
                self.sync_undo_baseline();
                self.preset_sel = canonical.clone();
                self.preset_base_chain = Some(Self::norm_undo_snap(self.config.chain));
                self.renaming_preset = None;
                self.presets_gen = self.presets_gen.wrapping_add(1);
                let suffix = if self.config.lock_calibration_on_preset {
                    " (calibration preserved)"
                } else {
                    ""
                };
                self.show_notice(format!("Preset loaded: {canonical}{suffix}"));
                true
            }
            Err(e) => {
                self.error = Some(format!("Could not load preset: {e}"));
                false
            }
        }
    }

    fn is_preset_modified(&self) -> bool {
        !self.preset_sel.is_empty()
            && self
                .preset_base_chain
                .is_some_and(|base| base != Self::norm_undo_snap(self.config.chain))
    }

    fn ab_differs(&self) -> bool {
        Self::norm_undo_snap(self.config.chain) != Self::norm_undo_snap(self.ab_other)
    }

    fn ab_diff_summary(&self) -> Option<String> {
        let a = Self::norm_undo_snap(self.config.chain);
        let b = Self::norm_undo_snap(self.ab_other);
        if a == b {
            return None;
        }
        let mut diffs: Vec<&'static str> = Vec::new();
        if (a.input_gain_db - b.input_gain_db).abs() > 0.05 {
            diffs.push("Input Gain");
        }
        if (a.output_gain_db - b.output_gain_db).abs() > 0.05 {
            diffs.push("Output Gain");
        }
        if a.order != b.order {
            diffs.push("Order");
        }
        if a.noise != b.noise {
            diffs.push("Noise");
        }
        if a.highpass != b.highpass {
            diffs.push("HPF");
        }
        if a.expander != b.expander {
            diffs.push("Expander");
        }
        if a.deesser != b.deesser {
            diffs.push("De-Esser");
        }
        if a.eq != b.eq {
            diffs.push("EQ");
        }
        if a.compressor != b.compressor {
            diffs.push("Compressor");
        }
        if a.limiter != b.limiter {
            diffs.push("Limiter");
        }
        if a.aec != b.aec {
            diffs.push("AEC");
        }
        if a.voiceprint != b.voiceprint {
            diffs.push("Voiceprint");
        }
        if a.voice_fx != b.voice_fx {
            diffs.push("Voice FX");
        }
        if a.loudness_matched_bypass != b.loudness_matched_bypass {
            diffs.push("Bypass Match");
        }
        if diffs.is_empty() {
            Some("Slots A and B differ".into())
        } else {
            Some(format!("A ≠ B — differs in: {}", diffs.join(", ")))
        }
    }

    fn sync_device_names(&mut self) {
        let lookup = |id: &Option<String>, list: &[DeviceEntry]| -> Option<String> {
            id.as_ref()
                .and_then(|target| list.iter().find(|d| &d.id == target).map(|d| d.name.clone()))
        };
        if let Some(n) = lookup(&self.config.input_device, &self.inputs) {
            self.config.input_device_name = Some(n);
        } else if self.config.input_device.is_none() {
            self.config.input_device_name = None;
        }
        if let Some(n) = lookup(&self.config.output_device, &self.outputs) {
            self.config.output_device_name = Some(n);
        } else if self.config.output_device.is_none() {
            self.config.output_device_name = None;
        }
        if let Some(n) = lookup(&self.config.monitor_device, &self.outputs) {
            self.config.monitor_device_name = Some(n);
        } else if self.config.monitor_device.is_none() {
            self.config.monitor_device_name = None;
        }
        if let Some(n) = lookup(&self.config.secondary_output_device, &self.outputs) {
            self.config.secondary_output_device_name = Some(n);
        } else if self.config.secondary_output_device.is_none() {
            self.config.secondary_output_device_name = None;
        }
        if let Some(n) = lookup(&self.config.failover_input_device, &self.inputs) {
            self.config.failover_input_device_name = Some(n);
        } else if self.config.failover_input_device.is_none() {
            self.config.failover_input_device_name = None;
        }
        if let Some(n) = lookup(&self.config.aec_ref_device, &self.outputs) {
            self.config.aec_ref_device_name = Some(n);
        } else if self.config.aec_ref_device.is_none() {
            self.config.aec_ref_device_name = None;
        }
    }

    fn sync_api_server(&mut self, ctx: &egui::Context) {
        if !self.config.api_enabled {
            self.api_server = None;
            self.api_error = None;
            return;
        }
        let target_port = self.config.api_port.max(1024);
        if self.api_server.as_ref().is_some_and(|s| s.port() == target_port) {
            return;
        }
        self.api_server = None;
        match ApiServer::start(target_port, Some(ctx.clone())) {
            Ok(srv) => {
                self.api_server = Some(srv);
                self.api_error = None;
            }
            Err(e) => {
                self.api_error = Some(e);
            }
        }
    }

    fn dispatch_api_cmd(&mut self, cmd: ApiCmd) {
        match cmd {
            ApiCmd::ToggleMute => self.toggle_mute(),
            ApiCmd::SetMuted(m) => self.set_muted(m),
            ApiCmd::ToggleBypass => self.toggle_bypass(),
            ApiCmd::RestartEngine => {
                self.restart_engine_now();
            }
            ApiCmd::LoadPreset(name) => {
                self.load_preset_by_name(&name);
            }
        }
    }

    fn restart_engine_now(&mut self) {
        self.refresh_devices_and_follow_defaults(false);
        self.start();
        if self.engine.is_some() {
            self.show_notice("Audio engine restarted cleanly.");
        }
    }

    fn expected_input_device_name(&self) -> Option<String> {
        let find_by = |id: Option<&str>, name: Option<&str>| -> Option<String> {
            if let Some(id) = id {
                if let Some(d) = self.inputs.iter().find(|d| d.id == id) {
                    return Some(d.name.clone());
                }
            }
            if let Some(n) = name.filter(|s| !s.trim().is_empty()) {
                if let Some(d) = self.inputs.iter().find(|d| d.name.eq_ignore_ascii_case(n)) {
                    return Some(d.name.clone());
                }
            }
            None
        };
        if self.config.input_device.is_some()
            || self
                .config
                .input_device_name
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
        {
            if let Some(primary) = find_by(
                self.config.input_device.as_deref(),
                self.config.input_device_name.as_deref(),
            ) {
                return Some(primary);
            }
            if self.config.failover_input_device.is_some()
                || self
                    .config
                    .failover_input_device_name
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty())
            {
                return find_by(
                    self.config.failover_input_device.as_deref(),
                    self.config.failover_input_device_name.as_deref(),
                );
            }
            None
        } else {
            self.inputs.iter().find(|d| d.is_default).map(|d| d.name.clone())
        }
    }

    /// Applies any matching Per-Mic `DeviceProfile` for `name` (deduplicated via
    /// `self.last_profile_mic_name`). Returns `true` if `self.config.input_channel` changed.
    fn apply_mic_profile_for(&mut self, name: &str) -> bool {
        if !self.config.auto_switch_profiles || self.config.device_profiles.is_empty() {
            return false;
        }
        if self.last_profile_mic_name.as_deref() == Some(name) {
            return false;
        }
        self.last_profile_mic_name = Some(name.to_string());
        let found = self
            .config
            .device_profiles
            .iter()
            .find(|p| p.device_name.eq_ignore_ascii_case(name))
            .cloned();
        let mut channel_changed = false;
        if let Some(prof) = found {
            if !prof.preset_name.is_empty() && prof.preset_name != self.preset_sel {
                self.load_preset_by_name(&prof.preset_name);
            }
            if self.config.input_channel != prof.input_channel {
                self.config.input_channel = prof.input_channel;
                channel_changed = true;
            }
            if let Some(pct) = prof.mic_vol_lock_pct {
                self.config.mic_vol_lock_pct = pct.clamp(1.0, 100.0);
                self.config.mic_vol_lock_enabled = true;
                let active_in = self.active_input_id().map(str::to_owned);
                self.vol_worker.sync(
                    active_in.as_deref(),
                    true,
                    self.config.mic_vol_lock_pct,
                    true,
                );
            }
            self.show_notice(format!("Applied mic profile \"{}\" for {}", prof.preset_name, name));
        }
        channel_changed
    }

    /// Resolves and applies any matching Per-Mic `DeviceProfile` BEFORE `audio::start()` so
    /// `input_channel` takes effect on the live `CaptureIngest` stream. If `audio::start()` falls
    /// back to a failover mic whose profile changes `input_channel`, restarts the stream once
    /// (guarded against infinite loops).
    fn start_engine_with_mic_profile(&mut self) -> Result<Engine, String> {
        if let Some(expected_name) = self.expected_input_device_name() {
            self.apply_mic_profile_for(&expected_name);
        }
        let eng = audio::start(self.shared.clone(), &self.config)?;
        let active_name = eng.active_input_name.clone();
        if self.apply_mic_profile_for(&active_name) {
            drop(eng);
            return audio::start(self.shared.clone(), &self.config);
        }
        Ok(eng)
    }

    fn poll_app_profiles(&mut self) {
        if !self.config.auto_switch_profiles
            || self.config.app_profile_rules.is_empty()
            || self.last_app_poll.elapsed() < Duration::from_secs(3)
        {
            return;
        }
        self.last_app_poll = Instant::now();
        let running = sys_win::detect_running_exe_names();
        let matched = self
            .config
            .app_profile_rules
            .iter()
            .find(|r| {
                r.enabled
                    && !r.exe_name.trim().is_empty()
                    && !r.preset_name.trim().is_empty()
                    && running.iter().any(|e| e.eq_ignore_ascii_case(r.exe_name.trim()))
            })
            .cloned();
        match matched {
            Some(rule) => {
                let exe_lc = rule.exe_name.trim().to_ascii_lowercase();
                if self.last_matched_app_exe.as_deref() != Some(exe_lc.as_str()) {
                    // Snapshot the user's pre-rule chain once before the first auto-switch so closing
                    // the app restores their previous settings cleanly.
                    if self.pre_app_profile_snap.is_none() {
                        self.pre_app_profile_snap = Some((
                            Self::norm_undo_snap(self.config.chain),
                            self.preset_sel.clone(),
                            self.preset_base_chain,
                        ));
                    }
                    self.last_matched_app_exe = Some(exe_lc);
                    if !self.preset_sel.eq_ignore_ascii_case(&rule.preset_name)
                        && self.load_preset_by_name(&rule.preset_name)
                    {
                        self.show_notice(format!(
                            "Auto-switched to \"{}\" for {}",
                            rule.preset_name, rule.exe_name
                        ));
                    }
                }
            }
            None => {
                self.last_matched_app_exe = None;
                if let Some((prev_chain, prev_sel, prev_base)) = self.pre_app_profile_snap.take() {
                    let muted = self.config.chain.muted;
                    self.push_undo_checkpoint();
                    self.config.chain = prev_chain;
                    self.config.chain.muted = muted;
                    self.config.chain.deesser.audition = false;
                    self.config.chain.eq.solo = None;
                    self.preset_sel = prev_sel;
                    self.preset_base_chain = prev_base;
                    self.presets_gen = self.presets_gen.wrapping_add(1);
                    self.sync_undo_baseline();
                    self.show_notice("Reverted preset after app closed.");
                }
            }
        }
    }

    fn sync_secondary_live(&mut self) {
        self.next_secondary_reconnect = None;
        self.sync_device_names();
        if let Some(eng) = self.engine.as_mut() {
            if let Err(e) = eng.sync_secondary_output(
                self.config.secondary_output_enabled,
                self.config.secondary_output_device.as_deref(),
                self.config.secondary_output_device_name.as_deref(),
                self.config.secondary_output_tap,
                self.config.screen_share_isolation,
            ) {
                self.error = Some(e);
                if self.config.auto_reconnect && self.config.secondary_output_enabled {
                    self.next_secondary_reconnect = Some(Instant::now() + Duration::from_millis(1500));
                } else {
                    self.config.secondary_output_enabled = false;
                }
            }
        }
    }

    fn apply_aero_look(&mut self, ctx: &egui::Context, idx: usize) {
        self.config.match_windows_theme = false;
        match idx {
            // Classic Win7 Sky
            0 => {
                self.config.dark_mode = false;
                self.config.aero_tint = AeroTint::Sky;
                self.config.aero_opacity = 0.42;
                self.config.glass_sheen = 0.78;
                self.config.aero_blur = false;
                self.config.analyzer_palette = AnalyzerPalette::AeroSapphire;
                self.config.meter_style = MeterStyle::AeroGloss;
            }
            // Dark Sapphire Studio
            1 => {
                self.config.dark_mode = true;
                self.config.aero_tint = AeroTint::Sky;
                self.config.aero_opacity = 0.54;
                self.config.glass_sheen = 0.70;
                self.config.aero_blur = true;
                self.config.analyzer_palette = AnalyzerPalette::AeroSapphire;
                self.config.meter_style = MeterStyle::AeroGloss;
            }
            // Obsidian Broadcast
            2 => {
                self.config.dark_mode = true;
                self.config.aero_tint = AeroTint::Graphite;
                self.config.aero_opacity = 0.62;
                self.config.glass_sheen = 0.55;
                self.config.aero_blur = true;
                self.config.analyzer_palette = AnalyzerPalette::MidnightObsidian;
                self.config.meter_style = MeterStyle::SegmentedLed;
            }
            // Emerald Radio
            3 => {
                self.config.dark_mode = true;
                self.config.aero_tint = AeroTint::Emerald;
                self.config.aero_opacity = 0.50;
                self.config.glass_sheen = 0.72;
                self.config.aero_blur = true;
                self.config.analyzer_palette = AnalyzerPalette::EmeraldStudio;
                self.config.meter_style = MeterStyle::SegmentedLed;
            }
            // Amber Desk
            _ => {
                self.config.dark_mode = true;
                self.config.aero_tint = AeroTint::Amber;
                self.config.aero_opacity = 0.52;
                self.config.glass_sheen = 0.68;
                self.config.aero_blur = true;
                self.config.analyzer_palette = AnalyzerPalette::AmberBroadcast;
                self.config.meter_style = MeterStyle::AeroGloss;
            }
        }
        apply_win7_theme(ctx, self.config.dark_mode);
        self.last_dark_mode = self.config.dark_mode;
        self.glass_reapply = 2;
    }

    fn reset_visuals_only(&mut self, ctx: &egui::Context) {
        let d = AppConfig::default();
        self.config.dark_mode = d.dark_mode;
        self.config.match_windows_theme = d.match_windows_theme;
        self.config.aero_tint = d.aero_tint;
        self.config.custom_tint_rgb = d.custom_tint_rgb;
        self.config.aero_opacity = d.aero_opacity;
        self.config.aero_blur = d.aero_blur;
        self.config.glass_sheen = d.glass_sheen;
        self.config.analyzer_palette = d.analyzer_palette;
        self.config.meter_style = d.meter_style;
        self.config.meter_decay = d.meter_decay;
        self.config.ui_density = d.ui_density;
        self.config.show_signal_flow = d.show_signal_flow;
        self.config.mini_always_on_top = d.mini_always_on_top;
        self.config.mini_slim_bar = d.mini_slim_bar;
        self.config.sidebar_width = d.sidebar_width;
        self.config.sidebar_collapsed = d.sidebar_collapsed;
        apply_win7_theme(ctx, self.config.dark_mode);
        self.last_dark_mode = self.config.dark_mode;
        self.set_ui_zoom(ctx, d.ui_zoom);
        self.glass_reapply = 2;
        self.show_notice("Visual appearance reset to default Windows 7 Aero.");
    }

    fn cycle_preset(&mut self, delta: isize) {
        if self.all_presets_cache.is_empty() {
            return;
        }
        let cur = self.all_presets_cache.iter().position(|n| n == &self.preset_sel);
        let next = match cur {
            Some(i) => ((i as isize + delta).rem_euclid(self.all_presets_cache.len() as isize)) as usize,
            None => if delta >= 0 { 0 } else { self.all_presets_cache.len() - 1 },
        };
        let target = self.all_presets_cache[next].clone();
        self.load_preset_by_name(&target);
    }

    fn assign_hotkey(&mut self, slot: HotkeySlot, hk: HotkeyChoice) {
        // Clear any other slot using the same physical key combination
        let mut mute_cleared = false;
        if hk != HotkeyChoice::None {
            if slot != HotkeySlot::Mute && self.config.mute_hotkey.conflicts_with(hk) {
                self.config.mute_hotkey = HotkeyChoice::None;
                mute_cleared = true;
            }
            if slot != HotkeySlot::Bypass && self.config.bypass_hotkey.conflicts_with(hk) {
                self.config.bypass_hotkey = HotkeyChoice::None;
            }
            if slot != HotkeySlot::PresetNext && self.config.preset_next_hotkey.conflicts_with(hk) {
                self.config.preset_next_hotkey = HotkeyChoice::None;
            }
            if slot != HotkeySlot::PresetPrev && self.config.preset_prev_hotkey.conflicts_with(hk) {
                self.config.preset_prev_hotkey = HotkeyChoice::None;
            }
        }
        match slot {
            HotkeySlot::Mute => {
                let was_none = self.config.mute_hotkey == HotkeyChoice::None;
                self.config.mute_hotkey = hk;
                if hk == HotkeyChoice::None {
                    mute_cleared = true;
                } else if was_none && self.config.mute_mode == MuteMode::PushToTalk {
                    self.config.chain.muted = true;
                }
            }
            HotkeySlot::Bypass => self.config.bypass_hotkey = hk,
            HotkeySlot::PresetNext => self.config.preset_next_hotkey = hk,
            HotkeySlot::PresetPrev => self.config.preset_prev_hotkey = hk,
        }
        // Never leave the mic stranded muted in Push-to-Talk mode if the Mute hotkey was cleared/stolen
        if mute_cleared && self.config.mute_mode == MuteMode::PushToTalk {
            self.config.chain.muted = false;
        }
        self.hotkey_conflict = None;
    }

    fn refresh_devices_and_follow_defaults(&mut self, notify_switch: bool) {
        let (i, o) = audio::list_devices();
        self.inputs = i;
        self.outputs = o;

        let (def_in, def_out) = audio::default_device_ids();
        let def_in_changed = def_in != self.last_def_in;
        let def_out_changed = def_out != self.last_def_out;
        self.last_def_in = def_in.clone();
        self.last_def_out = def_out.clone();

        let Some(eng) = self.engine.as_ref() else {
            return;
        };
        // Automatic primary-mic failback: if currently running on the failover mic and the
        // preferred primary mic has come back online, switch back cleanly.
        if eng.using_failover_input {
            let primary_back = self
                .config
                .input_device
                .as_deref()
                .is_some_and(|id| self.inputs.iter().any(|d| d.id == id))
                || self
                    .config
                    .input_device_name
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .is_some_and(|n| self.inputs.iter().any(|d| d.name.eq_ignore_ascii_case(n)));
            if primary_back {
                self.start();
                if notify_switch && self.engine.as_ref().is_some_and(|e| !e.using_failover_input) {
                    self.push_diag_event("Failback", "Primary microphone reconnected — switched back from failover");
                    self.show_notice("Primary microphone reconnected — switched back from failover.");
                }
                return;
            }
        }
        let need_in = self.config.input_device.is_none()
            && def_in_changed
            && def_in.as_deref().is_some_and(|id| id != eng.active_input_id);
        let need_out = self.config.output_device.is_none()
            && def_out_changed
            && def_out.as_deref().is_some_and(|id| id != eng.active_output_id);
        if need_in || need_out {
            self.start();
            if notify_switch && self.engine.is_some() {
                self.show_notice("Followed new Windows default audio device.");
            }
            return;
        }
        let need_mon = self.config.monitor_enabled
            && self.config.monitor_device.is_none()
            && def_out_changed
            && eng.active_monitor_id.is_some()
            && def_out.is_some()
            && def_out != eng.active_monitor_id;
        if need_mon {
            let iso_mon = audio::should_isolate_monitor(self.config.screen_share_isolation);
            if let Some(eng) = self.engine.as_mut() {
                if eng.restart_monitor(None, iso_mon).is_ok() && notify_switch {
                    self.show_notice("Monitor followed new Windows default output.");
                }
            }
        }
        if self.config.chain.aec.enabled && self.config.aec_ref_device.is_none() && def_out_changed {
            if let Some(eng) = self.engine.as_mut() {
                eng.stop_aec();
            }
            self.sync_aec_live();
            if notify_switch && self.engine.as_ref().is_some_and(|e| e.aec_info.is_some()) {
                self.show_notice("AEC reference followed new Windows default speakers.");
            }
        }
    }

    /// Fast zero-allocation end-to-end latency estimate in milliseconds.
    fn estimated_latency_ms(&self) -> f32 {
        let in_cb = self.shared.in_callback_ms.load();
        let out_cb = self.shared.out_callback_ms.load();
        let buf = self.shared.buffered_ms.load();
        let block = 10.0;
        let aec_ms = if !self.config.chain.bypass
            && self.config.chain.aec.enabled
            && self.shared.aec_active.load(Ordering::Acquire)
        {
            10.7
        } else {
            0.0
        };
        let nr = if !self.config.chain.bypass && self.config.chain.noise.enabled {
            match self.config.chain.noise.engine {
                DenoiserEngine::RnNoise => 10.0,
                DenoiserEngine::DeepFilterNet3 => 30.0,
            }
        } else {
            0.0
        };
        let spec_active = !self.config.chain.bypass
            && self.config.chain.noise.enabled
            && dsp::spectral_is_active(&self.config.chain.noise, self.config.noise_profile.as_deref());
        let spec_ms = if spec_active { 10.7 } else { 0.0 };
        let exp_la = if !self.config.chain.bypass && self.config.chain.expander.enabled {
            self.config.chain.expander.lookahead_ms.clamp(0.0, 10.0)
        } else {
            0.0
        };
        let lim = if !self.config.chain.bypass && self.config.chain.limiter.enabled { 1.5 } else { 0.0 };
        in_cb + block + aec_ms + nr + spec_ms + exp_la + lim + buf + out_cb
    }

    /// Estimate end-to-end audio latency in milliseconds (with component breakdown for hover tooltip).
    fn estimated_latency(&self) -> (f32, String) {
        let in_cb = self.shared.in_callback_ms.load();
        let out_cb = self.shared.out_callback_ms.load();
        let buf = self.shared.buffered_ms.load();
        let block = 10.0;
        let aec_ms = if !self.config.chain.bypass
            && self.config.chain.aec.enabled
            && self.shared.aec_active.load(Ordering::Acquire)
        {
            10.7
        } else {
            0.0
        };
        let nr = if !self.config.chain.bypass && self.config.chain.noise.enabled {
            match self.config.chain.noise.engine {
                DenoiserEngine::RnNoise => 10.0,
                DenoiserEngine::DeepFilterNet3 => 30.0,
            }
        } else {
            0.0
        };
        let nr_label = match self.config.chain.noise.engine {
            DenoiserEngine::RnNoise => "RNNoise lookahead",
            DenoiserEngine::DeepFilterNet3 => "DeepFilterNet3 lookahead",
        };
        let spec_active = !self.config.chain.bypass
            && self.config.chain.noise.enabled
            && dsp::spectral_is_active(&self.config.chain.noise, self.config.noise_profile.as_deref());
        let spec_ms = if spec_active { 10.7 } else { 0.0 };
        let exp_la = if !self.config.chain.bypass && self.config.chain.expander.enabled {
            self.config.chain.expander.lookahead_ms.clamp(0.0, 10.0)
        } else {
            0.0
        };
        let lim = if !self.config.chain.bypass && self.config.chain.limiter.enabled { 1.5 } else { 0.0 };
        let total = in_cb + block + aec_ms + nr + spec_ms + exp_la + lim + buf + out_cb;
        let breakdown = format!(
            "Estimated end-to-end latency: {total:.1} ms\n\
             • Input device callback: {in_cb:.1} ms\n\
             • Processing frame: {block:.1} ms\n\
             • Echo Cancellation (AEC): {aec_ms:.1} ms\n\
             • {nr_label}: {nr:.1} ms\n\
             • Spectral Noise-Print / De-Reverb: {spec_ms:.1} ms\n\
             • Expander lookahead: {exp_la:.1} ms\n\
             • Limiter lookahead: {lim:.1} ms\n\
             • Output ring buffer: {buf:.1} ms\n\
             • Output device callback: {out_cb:.1} ms\n\
             • Clock-drift compensation: {:+.0} ppm",
            self.shared.drift_ppm.load()
        );
        (total, breakdown)
    }

    fn push_spectrogram_col(&mut self) {
        let bin_hz = SAMPLE_RATE / FFT_SIZE as f32;
        let (fmin, fmax) = (40.0_f32, 18_000.0_f32);
        let step = (fmax / fmin).powf(1.0 / SPEC_BINS as f32);
        let max_bin = self.post_spec.raw_db.len() - 1;
        let mut col = [0u8; SPEC_BINS];
        // Row SPEC_BINS-1 = lowest frequency (bottom), row 0 = highest frequency (top)
        let mut f0 = fmin;
        for row in (0..SPEC_BINS).rev() {
            let f1 = f0 * step;
            let b0 = ((f0 / bin_hz).floor() as usize).clamp(1, max_bin);
            let b1 = ((f1 / bin_hz).ceil() as usize).clamp(b0, max_bin);
            let mut peak = -90.0f32;
            for &v in &self.post_spec.raw_db[b0..=b1] {
                peak = peak.max(v);
            }
            let norm = ((peak + 84.0) / 84.0).clamp(0.0, 1.0);
            col[row] = (norm * 255.0).round() as u8;
            f0 = f1;
        }
        if self.spec_cols.len() >= SPEC_W {
            self.spec_cols.pop_front();
        }
        self.spec_cols.push_back(col);
        self.spec_dirty = true;
    }

    fn push_undo_snap(&mut self, snap: ChainSettings) {
        let snap = Self::norm_undo_snap(snap);
        if self.undo_stack.last() != Some(&snap) {
            if self.undo_stack.len() >= 64 {
                self.undo_stack.remove(0);
            }
            self.undo_stack.push(snap);
        }
    }

    fn push_undo_checkpoint(&mut self) {
        // Flush any uncommitted slider drag baseline first so rapid drag + preset/reset isn't lost.
        let base = Self::norm_undo_snap(self.undo_baseline);
        let cur = Self::norm_undo_snap(self.config.chain);
        if cur != base {
            self.push_undo_snap(base);
        }
        if self.undo_stack.last() != Some(&cur) {
            self.push_undo_snap(cur);
        }
        self.redo_stack.clear();
        self.undo_baseline = cur;
        self.undo_last_seen = cur;
        self.undo_dirty_at = None;
    }

    fn sync_undo_baseline(&mut self) {
        let cur = Self::norm_undo_snap(self.config.chain);
        self.undo_baseline = cur;
        self.undo_last_seen = cur;
        self.undo_dirty_at = None;
    }

    fn tick_undo_tracking(&mut self) {
        let cur = Self::norm_undo_snap(self.config.chain);
        let base = Self::norm_undo_snap(self.undo_baseline);
        let seen = Self::norm_undo_snap(self.undo_last_seen);
        if cur != seen {
            self.redo_stack.clear();
            self.undo_last_seen = cur;
            self.undo_dirty_at = Some(Instant::now());
        } else if cur == base {
            self.undo_dirty_at = None;
        } else if self.undo_dirty_at.is_some_and(|t| t.elapsed() >= Duration::from_millis(350)) {
            self.push_undo_snap(base);
            self.redo_stack.clear();
            self.undo_baseline = cur;
            self.undo_dirty_at = None;
        }
    }

    fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
            || Self::norm_undo_snap(self.config.chain) != Self::norm_undo_snap(self.undo_baseline)
    }

    fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    fn undo(&mut self) {
        let muted = self.config.chain.muted;
        let cur = Self::norm_undo_snap(self.config.chain);
        let base = Self::norm_undo_snap(self.undo_baseline);
        if cur != base {
            self.redo_stack.push(cur);
            self.config.chain = base;
            self.config.chain.muted = muted;
            self.config.chain.deesser.audition = false;
            self.sync_undo_baseline();
            return;
        }
        if let Some(prev) = self.undo_stack.pop() {
            self.redo_stack.push(cur);
            self.config.chain = prev;
            self.config.chain.muted = muted;
            self.config.chain.deesser.audition = false;
            self.sync_undo_baseline();
        }
    }

    fn redo(&mut self) {
        let muted = self.config.chain.muted;
        if let Some(next) = self.redo_stack.pop() {
            let cur = Self::norm_undo_snap(self.config.chain);
            self.push_undo_snap(cur);
            self.config.chain = next;
            self.config.chain.muted = muted;
            self.config.chain.deesser.audition = false;
            self.sync_undo_baseline();
        }
    }

    fn switch_ab(&mut self, to_b: bool) {
        if self.ab_is_b == to_b {
            return;
        }
        // Flush any uncommitted slider drag into the outgoing slot's undo stack first.
        let base = Self::norm_undo_snap(self.undo_baseline);
        let cur = Self::norm_undo_snap(self.config.chain);
        if cur != base {
            self.push_undo_snap(base);
        }
        let muted = self.config.chain.muted;
        let bypass = self.config.chain.bypass;
        std::mem::swap(&mut self.config.chain, &mut self.ab_other);
        std::mem::swap(&mut self.undo_stack, &mut self.ab_other_undo);
        std::mem::swap(&mut self.redo_stack, &mut self.ab_other_redo);
        std::mem::swap(&mut self.preset_sel, &mut self.ab_other_preset_sel);
        std::mem::swap(&mut self.preset_base_chain, &mut self.ab_other_preset_base);
        self.renaming_preset = None;
        self.config.chain.muted = muted;
        self.config.chain.bypass = bypass;
        self.config.chain.deesser.audition = false;
        self.config.chain.eq.solo = None;
        self.ab_is_b = to_b;
        self.presets_gen = self.presets_gen.wrapping_add(1);
        self.sync_undo_baseline();
    }

    fn copy_ab(&mut self) {
        self.ab_other = self.config.chain;
        self.ab_other.deesser.audition = false;
        self.ab_other.eq.solo = None;
        self.ab_other_undo.clear();
        self.ab_other_redo.clear();
        self.ab_other_preset_sel = self.preset_sel.clone();
        self.ab_other_preset_base = self.preset_base_chain;
        self.show_notice(if self.ab_is_b {
            "Copied Slot B → Slot A"
        } else {
            "Copied Slot A → Slot B"
        });
    }

    fn set_mini_mode(&mut self, ctx: &egui::Context, enable: bool) {
        if enable == self.mini_mode {
            return;
        }
        let z = ctx.zoom_factor().max(0.5);
        if enable {
            ctx.input(|i| {
                let vp = i.viewport();
                if !vp.maximized.unwrap_or(false) && !vp.minimized.unwrap_or(false) {
                    if let Some(r) = vp.inner_rect {
                        let nw = (r.width() * z).round();
                        let nh = (r.height() * z).round();
                        if nw >= 900.0 && nh >= 600.0 {
                            self.pre_mini_size = [nw, nh];
                        }
                    }
                    if let Some(r) = vp.outer_rect {
                        let pos = [(r.min.x * z).round(), (r.min.y * z).round()];
                        if pos[0] > -4000.0 && pos[1] > -4000.0 {
                            self.config.window_pos = Some(pos);
                        }
                    }
                }
            });
            if self.recording_hotkey.take().is_some() {
                sys_win::reset_hotkey_capture();
            }
            self.show_diagnostics = false;
            self.show_release_notes = None;
            self.show_shortcuts = false;
            self.mini_mode = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(false));
            self.apply_mini_viewport_size(ctx);
            if let Some([mx, my]) = self.config.mini_pos {
                if mx.is_finite() && my.is_finite() && mx > -4000.0 && mx < 7000.0 && my > -4000.0 && my < 4000.0 {
                    ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(pos2(mx / z, my / z)));
                }
            }
            self.last_mini_aot = self.config.mini_always_on_top;
            self.last_mini_slim = self.config.mini_slim_bar;
            let lvl = if self.config.mini_always_on_top {
                egui::WindowLevel::AlwaysOnTop
            } else {
                egui::WindowLevel::Normal
            };
            ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(lvl));
        } else {
            self.mini_mode = false;
            ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(egui::WindowLevel::Normal));
            ctx.send_viewport_cmd(egui::ViewportCommand::MinInnerSize(vec2(980.0 / z, 640.0 / z)));
            let [w, h] = self.pre_mini_size;
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(vec2(
                w.clamp(980.0, 3840.0) / z,
                h.clamp(640.0, 2160.0) / z,
            )));
            if let Some([wx, wy]) = self.config.window_pos {
                if wx.is_finite() && wy.is_finite() && wx > -3200.0 && wx < 7000.0 && wy > -100.0 && wy < 3000.0 {
                    ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(pos2(wx / z, wy / z)));
                }
            }
        }
    }

    fn apply_mini_viewport_size(&self, ctx: &egui::Context) {
        if self.config.mini_slim_bar {
            ctx.send_viewport_cmd(egui::ViewportCommand::MinInnerSize(vec2(430.0, 74.0)));
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(vec2(468.0, 78.0)));
        } else {
            ctx.send_viewport_cmd(egui::ViewportCommand::MinInnerSize(vec2(390.0, 178.0)));
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(vec2(432.0, 188.0)));
        }
    }

    fn set_ui_zoom(&mut self, ctx: &egui::Context, z: f32) {
        let clamped = (z.clamp(0.80, 1.50) * 20.0).round() / 20.0;
        self.config.ui_zoom = clamped;
        ctx.set_zoom_factor(clamped);
        if self.mini_mode {
            self.apply_mini_viewport_size(ctx);
        }
    }

    fn start(&mut self) {
        self.engine = None;
        self.next_reconnect = None;
        self.next_aec_reconnect = None;
        self.diag_report = None;

        // Feedback-loop safety guard: prevent routing VB-Audio CABLE Output back into VB-Audio Virtual Cable.
        if self.has_feedback_loop() {
            self.want_running = false;
            self.status = "Blocked — feedback loop detected".into();
            self.error = Some(
                "Feedback loop prevented: CABLE Output cannot be routed back into VB-Audio Virtual Cable. Select your physical microphone as Input."
                    .into(),
            );
            return;
        }

        self.want_running = true;
        self.sync_device_names();
        self.shared.buffer_ms.store(self.config.buffer_ms);
        self.shared.monitor_gain.store(db_to_lin(self.config.monitor_volume_db));
        match self.start_engine_with_mic_profile() {
            Ok(e) => {
                self.status = e.info.clone();
                self.error = None;
                self.aec_last_error = None;
                self.last_in_frames = self.shared.input_frames_count();
                self.last_in_frames_at = Instant::now();
                if e.using_failover_input {
                    self.push_diag_event("Failover", format!("Primary mic unavailable — using failover '{}'", e.active_input_name));
                } else {
                    self.push_diag_event("Engine", format!("Started: {}", e.info));
                }
                self.engine = Some(e);
            }
            Err(e) => {
                self.status = "Stopped".into();
                self.push_diag_event("Error", format!("Engine start failed: {e}"));
                self.error = Some(e);
                if self.config.auto_reconnect {
                    self.next_reconnect = Some(Instant::now() + Duration::from_millis(1500));
                } else {
                    self.want_running = false;
                }
            }
        }
    }

    fn stop(&mut self) {
        self.want_running = false;
        self.next_reconnect = None;
        self.next_monitor_reconnect = None;
        self.next_secondary_reconnect = None;
        self.next_aec_reconnect = None;
        self.diag_report = None;
        self.clear_clip_warning();
        self.cancel_calibration();
        self.shared.stop_loop();
        self.shared.cancel_noise_print_learn();
        self.shared.cancel_voiceprint_enroll();
        self.aec_last_error = None;
        self.shared.leveler_db.store(0.0);
        self.shared.lufs_momentary.store(-70.0);
        self.shared.lufs_short_term.store(-70.0);
        self.engine = None;
        self.status = "Ready — click Start to activate microphone filtering".into();
        self.pre_spec.reset();
        self.post_spec.reset();
        for col in &mut self.spec_cols {
            col.fill(0);
        }
        self.spec_dirty = true;
    }

    fn restart_if_running(&mut self) {
        if self.engine.is_some() || self.want_running {
            self.start();
        }
    }

    fn sync_monitor_live(&mut self) {
        self.next_monitor_reconnect = None;
        self.sync_device_names();
        self.shared.monitor_gain.store(db_to_lin(self.config.monitor_volume_db));
        let iso_mon = audio::should_isolate_monitor(self.config.screen_share_isolation);
        if let Some(eng) = self.engine.as_mut() {
            if let Err(e) = eng.sync_monitor_with_name(
                self.config.monitor_enabled,
                self.config.monitor_device.as_deref(),
                self.config.monitor_device_name.as_deref(),
                iso_mon,
            ) {
                self.error = Some(e);
                if self.config.auto_reconnect && self.config.monitor_enabled {
                    self.next_monitor_reconnect = Some(Instant::now() + Duration::from_millis(1500));
                } else {
                    self.config.monitor_enabled = false;
                }
            }
        }
    }

    fn sync_aec_live(&mut self) {
        self.next_aec_reconnect = None;
        self.sync_device_names();
        self.aec_last_error = None;
        self.shared.publish(&self.config.chain);
        self.published = self.config.chain;
        if let Some(eng) = self.engine.as_mut() {
            if let Err(e) = eng.sync_aec(
                self.config.chain.aec.enabled,
                self.config.aec_ref_device.as_deref(),
                self.config.aec_ref_device_name.as_deref(),
            ) {
                self.aec_last_error = Some(e.clone());
                if self.config.auto_reconnect && self.config.chain.aec.enabled {
                    self.next_aec_reconnect = Some(Instant::now() + Duration::from_millis(1500));
                }
                self.show_notice(format!("AEC unavailable: {e}"));
            }
        }
    }

    fn cancel_calibration(&mut self) {
        self.shared.stop_calib();
        self.calib = CalibState::Idle;
    }

    fn start_calibration(&mut self) {
        // Pre-check Windows mic mute/volume/clipping before calibrating so we never tune around a muted, starved, or clipping OS slider.
        if let Some(vol) = sys_win::get_endpoint_volume_info(self.active_input_id(), true) {
            let clipping = self.input_clip_until.is_some();
            if vol.muted || clipping || vol.volume_pct < 35.0 {
                self.calib = CalibState::PreCheck {
                    muted: vol.muted,
                    volume_pct: vol.volume_pct,
                    clipping,
                };
                return;
            }
        }
        self.begin_calibration_capture();
    }

    fn begin_calibration_capture(&mut self) {
        if self.engine.is_none() {
            self.start();
        }
        if self.engine.is_some() {
            self.shared.stop_loop();
            self.shared.cancel_noise_print_learn();
            self.shared.cancel_voiceprint_enroll();
            self.shared.start_calib_quiet();
            self.calib = CalibState::Noise {
                started: Instant::now(),
                prev_chain: self.config.chain,
            };
        } else {
            self.calib = CalibState::Idle;
        }
    }

    fn finish_calibration_voice(&mut self, force: bool) {
        let Some((voice_samples, clipped)) = self.shared.take_calib_voice_if_ready(force) else {
            return;
        };
        let (prev_chain, quiet_samples) = match std::mem::replace(&mut self.calib, CalibState::Idle) {
            CalibState::Voice { prev_chain, quiet_samples, .. } => (prev_chain, quiet_samples),
            other => {
                self.calib = other;
                return;
            }
        };
        match dsp::analyze_calibration(&quiet_samples, &voice_samples, clipped, &prev_chain) {
            Ok(analysis) => {
                let win_mic_pct = sys_win::get_endpoint_volume_info(self.active_input_id(), true)
                    .map(|v| v.volume_pct);
                self.calib = CalibState::Review {
                    prev_chain,
                    analysis: Box::new(analysis),
                    sel: dsp::CalibSelection::default(),
                    save_to_slot_b: true,
                    lock_anti_agc: !self.config.mic_vol_lock_enabled && win_mic_pct.is_some(),
                    win_mic_pct,
                    preview_proposed: false,
                };
            }
            Err(e) => {
                self.error = Some(format!("Auto-Calibrate canceled — {e}"));
                self.calib = CalibState::Idle;
            }
        }
    }

    fn step_calibration(&mut self) {
        match &self.calib {
            CalibState::Noise { started, prev_chain } => {
                if let Some(quiet_samples) = self.shared.take_calib_quiet_if_ready() {
                    let prev_chain = *prev_chain;
                    // Compute vocal-band (150–3500 Hz) speech-trigger threshold from settled quiet audio
                    // so 50/60 Hz mains hum or sub-100 Hz rumble never inflates the voice trigger.
                    let thresh_lin = dsp::estimate_voice_trigger_thresh(&quiet_samples);
                    self.shared.start_calib_voice(thresh_lin);
                    self.calib = CalibState::Voice {
                        started: Instant::now(),
                        prev_chain,
                        quiet_samples,
                    };
                } else if started.elapsed() >= Duration::from_secs(6) {
                    self.cancel_calibration();
                    self.error = Some("Auto-Calibrate timed out waiting for audio input from your microphone.".into());
                }
            }
            CalibState::Voice { started, .. } => {
                let timed_out = started.elapsed() >= Duration::from_secs(12);
                self.finish_calibration_voice(timed_out);
            }
            _ => {}
        }
    }

    fn handle_sys_events(&mut self, ctx: &egui::Context) {
        for ev in self.sys.poll() {
            match ev {
                SysEvent::Show => {
                    self.show_window(ctx);
                }
                SysEvent::ToggleVisible => {
                    if self.visible {
                        self.hide_to_tray(ctx);
                    } else {
                        self.show_window(ctx);
                    }
                }
                SysEvent::ToggleMute => {
                    self.toggle_mute();
                }
                SysEvent::SetMuted(m) => {
                    self.set_muted(m);
                }
                SysEvent::ToggleBypass => {
                    self.toggle_bypass();
                }
                SysEvent::ToggleMonitor => {
                    self.config.monitor_enabled = !self.config.monitor_enabled;
                    self.sync_monitor_live();
                }
                SysEvent::NextPreset => {
                    self.cycle_preset(1);
                }
                SysEvent::PrevPreset => {
                    self.cycle_preset(-1);
                }
                SysEvent::LoadPreset(name) => {
                    self.load_preset_by_name(&name);
                }
                SysEvent::DevicesChanged => {
                    self.devices_dirty_at = Some(Instant::now());
                }
                SysEvent::Quit => {
                    self.quitting = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }
        for ext in self.sys.poll_ext() {
            match ext {
                SysExtEvent::PowerResume => {
                    self.refresh_devices_and_follow_defaults(false);
                    if self.engine.is_some() || self.want_running {
                        self.start();
                        if self.engine.is_some() {
                            self.show_notice("Audio recovered after sleep/wake.");
                        }
                    }
                }
                SysExtEvent::RestartEngine => {
                    self.restart_engine_now();
                }
                SysExtEvent::ToggleAntiAgc => {
                    self.config.mic_vol_lock_enabled = !self.config.mic_vol_lock_enabled;
                    if self.config.mic_vol_lock_enabled {
                        if let Some(cur) = self.vol_worker.live_pct() {
                            self.config.mic_vol_lock_pct = cur.clamp(1.0, 100.0);
                        }
                    }
                    let active_in = self.active_input_id().map(str::to_owned);
                    self.vol_worker.sync(
                        active_in.as_deref(),
                        self.config.mic_vol_lock_enabled,
                        self.config.mic_vol_lock_pct,
                        true,
                    );
                    self.show_notice(if self.config.mic_vol_lock_enabled {
                        format!("Anti-AGC Volume Lock enabled ({:.0}%).", self.config.mic_vol_lock_pct)
                    } else {
                        "Anti-AGC Volume Lock disabled.".into()
                    });
                }
                SysExtEvent::HotkeyConflict(msg) => {
                    self.hotkey_conflict = Some(msg);
                }
                SysExtEvent::CliCommand(raw) => {
                    if let Some(cmd) = api::parse_cli_command(&raw) {
                        self.dispatch_api_cmd(cmd);
                    }
                }
            }
        }
        if let Some(ref srv) = self.api_server {
            let cmds = srv.poll();
            for cmd in cmds {
                self.dispatch_api_cmd(cmd);
            }
        }
    }

    fn poll_audio(&mut self, dt: f32, active_ui: bool) {
        // Debounced auto-refresh after Windows plug/unplug (WM_DEVICECHANGE)
        if self.devices_dirty_at.is_some_and(|t| t.elapsed() >= Duration::from_millis(350)) {
            self.devices_dirty_at = None;
            self.push_diag_event("Devices", "Windows audio device change detected");
            self.refresh_devices_and_follow_defaults(true);
        } else if self.engine.is_some()
            && self.last_default_poll.elapsed() >= Duration::from_millis(1500)
            && (self.config.input_device.is_none()
                || self.config.output_device.is_none()
                || (self.config.monitor_enabled && self.config.monitor_device.is_none())
                || (self.config.chain.aec.enabled && self.config.aec_ref_device.is_none()))
        {
            self.last_default_poll = Instant::now();
            let (def_in, def_out) = audio::default_device_ids();
            if def_in != self.last_def_in || def_out != self.last_def_out {
                self.refresh_devices_and_follow_defaults(true);
            }
        }

        // Complete 2-second Spectral Noise-Print room capture once ready
        if let Some(res) = self.shared.take_learned_noise_profile() {
            match res {
                Ok(prof) => {
                    self.config.noise_profile = Some(prof);
                    self.config.noise_profile_gain_db = Some(0.0);
                    self.config.chain.noise.noise_print_enabled = true;
                    self.config.chain.noise.enabled = true;
                    self.show_notice("Learned 2s room noise fingerprint — Spectral Noise-Print enabled!");
                }
                Err(e) => {
                    self.error = Some(e);
                }
            }
        }

        // Non-fatal AEC loopback stream error & auto-reconnect handling (never breaks main mic audio)
        if let Some(msg) = self.shared.take_aec_error() {
            if let Some(eng) = self.engine.as_mut() {
                eng.stop_aec();
            }
            self.aec_last_error = Some(msg.clone());
            if self.config.auto_reconnect && self.config.chain.aec.enabled {
                self.next_aec_reconnect = Some(Instant::now() + Duration::from_millis(1500));
                self.show_notice(format!("AEC paused ({msg}) — retrying…"));
            } else {
                self.show_notice(format!("AEC paused: {msg}"));
            }
        }
        if let Some(when) = self.next_aec_reconnect {
            if self.config.chain.aec.enabled && self.config.auto_reconnect && Instant::now() >= when {
                if let Some(eng) = self.engine.as_mut() {
                    let (i, o) = audio::list_devices();
                    self.inputs = i;
                    self.outputs = o;
                    match eng.sync_aec(
                        true,
                        self.config.aec_ref_device.as_deref(),
                        self.config.aec_ref_device_name.as_deref(),
                    ) {
                        Ok(()) => {
                            self.next_aec_reconnect = None;
                            self.aec_last_error = None;
                        }
                        Err(e) => {
                            self.aec_last_error = Some(e);
                            self.next_aec_reconnect = Some(Instant::now() + Duration::from_millis(1500));
                        }
                    }
                } else {
                    self.next_aec_reconnect = None;
                }
            } else if !self.config.chain.aec.enabled {
                self.next_aec_reconnect = None;
            }
        }

        // Complete 10-second target-speaker Voiceprint enrollment once ready
        if self.shared.is_voiceprint_enroll_ready() {
            if let Some(samples) = self.shared.take_voiceprint_enroll_samples() {
                match dsp::enroll_voiceprint(&samples) {
                    Ok(profile) => {
                        let pitch_txt = if profile.f0_valid {
                            format!("F0 ~{:.0} Hz", profile.f0_mean_hz)
                        } else {
                            "spectral profile".to_string()
                        };
                        let frames = profile.enrolled_frames;
                        self.config.voiceprint_profile = Some(profile.clone());
                        self.shared.set_voiceprint_profile(Some(profile));
                        self.config.chain.voiceprint.enabled = true;
                        self.shared.publish(&self.config.chain);
                        self.published = self.config.chain;
                        self.vp_last_error = None;
                        self.save_config();
                        self.show_notice(format!(
                            "Voiceprint enrolled ({pitch_txt} · {frames} frames) — Roommate Rejection enabled!"
                        ));
                    }
                    Err(msg) => {
                        self.vp_last_error = Some(msg.clone());
                        self.show_notice(format!("Voiceprint enrollment failed: {msg}"));
                    }
                }
            }
        }

        // Off-thread Windows Mic Volume Lock (Anti-AGC Guard) + optional hardware mute mirror
        let active_in = self.active_input_id().map(str::to_owned);
        self.vol_worker.sync(
            active_in.as_deref(),
            self.config.mic_vol_lock_enabled,
            self.config.mic_vol_lock_pct,
            active_ui,
        );
        self.vol_worker
            .sync_mute_mirror(self.config.sync_windows_mic_mute, self.config.chain.muted);
        if self.config.sync_windows_mic_mute {
            if let Some(ext_muted) = self.vol_worker.take_external_mute_change() {
                if self.config.chain.muted != ext_muted {
                    self.config.chain.muted = ext_muted;
                    self.show_notice(if ext_muted {
                        "Microphone muted from Windows hardware/OS."
                    } else {
                        "Microphone unmuted from Windows hardware/OS."
                    });
                }
            }
        }

        // Deferred .old rollback binary cleanup once GUI + audio start cleanly
        if !self.old_binary_cleaned && (self.engine.is_some() || !self.config.auto_start) {
            self.old_binary_cleaned = true;
            let _ = updater::cleanup_old_binary_after_healthy_start();
        }

        // Periodic background update check (6h ETag-cached)
        self.updater.maybe_periodic_check(
            self.config.auto_check_updates,
            updater::PERIODIC_CHECK_INTERVAL,
            self.config.auto_download_updates,
            &self.config.skipped_update_version,
        );

        // Per-App Auto-Profile polling (every 3 s)
        self.poll_app_profiles();

        // Speaking-while-muted VAD alert
        if self.engine.is_some()
            && self.config.muted_talk_alert
            && self.shared.take_muted_talk_alert()
        {
            audio::play_chime(ChimeKind::MutedTalk, self.config.monitor_device.as_deref());
            self.show_notice("You are talking while muted!");
        }

        // Capture stall watchdog: auto-restart if running with 0 new capture frames for >= 4.0 s
        if self.engine.is_some() {
            let frames = self.shared.input_frames_count();
            if frames != self.last_in_frames {
                self.last_in_frames = frames;
                self.last_in_frames_at = Instant::now();
            } else if self.config.auto_reconnect
                && self.last_in_frames_at.elapsed() >= Duration::from_secs(4)
            {
                self.last_in_frames_at = Instant::now();
                self.start();
                if self.engine.is_some() {
                    self.show_notice("Recovered stalled microphone capture stream.");
                }
            }
        }

        // Secondary output error & reconnect handling (Item 10)
        if let Some(msg) = self.shared.take_secondary_error() {
            if let Some(eng) = self.engine.as_mut() {
                eng.stop_secondary_output();
            }
            if self.config.auto_reconnect && self.config.secondary_output_enabled {
                self.error = Some(format!("{msg} — retrying…"));
                self.next_secondary_reconnect = Some(Instant::now() + Duration::from_millis(1500));
            } else {
                self.config.secondary_output_enabled = false;
                self.error = Some(msg);
            }
        }
        if let Some(when) = self.next_secondary_reconnect {
            if self.config.secondary_output_enabled && self.config.auto_reconnect && Instant::now() >= when {
                if let Some(eng) = self.engine.as_mut() {
                    let (i, o) = audio::list_devices();
                    self.inputs = i;
                    self.outputs = o;
                    match eng.sync_secondary_output(
                        true,
                        self.config.secondary_output_device.as_deref(),
                        self.config.secondary_output_device_name.as_deref(),
                        self.config.secondary_output_tap,
                        self.config.screen_share_isolation,
                    ) {
                        Ok(()) => {
                            self.next_secondary_reconnect = None;
                            self.error = None;
                        }
                        Err(_) => {
                            self.next_secondary_reconnect = Some(Instant::now() + Duration::from_millis(1500));
                        }
                    }
                } else {
                    self.next_secondary_reconnect = None;
                }
            }
        }

        // Push live status snapshot to Localhost API (~6 Hz when enabled)
        if let Some(ref srv) = self.api_server {
            if self.last_api_status_push.elapsed() >= Duration::from_millis(150) {
                self.last_api_status_push = Instant::now();
                let isolation = match self.engine.as_ref().map(|e| e.output_isolation) {
                    Some(ActiveIsolation::SharedCommunications) => "SharedCommunications",
                    Some(ActiveIsolation::Exclusive) => "Exclusive",
                    _ => "None",
                };
                srv.update_status(ApiStatusSnapshot {
                    running: self.engine.is_some(),
                    muted: self.config.chain.muted,
                    bypass: self.config.chain.bypass,
                    monitor: self.config.monitor_enabled,
                    preset: self.preset_sel.clone(),
                    input_clipping: self.input_clip_until.is_some(),
                    lufs_momentary: self.shared.lufs_momentary.load(),
                    dsp_load_pct: self.shared.dsp_load_pct.load(),
                    isolation: isolation.into(),
                    muted_vad: self.shared.muted_vad.load(),
                });
            }
        }

        // Delayed background update check on startup + optional tray balloon when an update is ready
        if self.startup_update_at.is_some_and(|t| Instant::now() >= t) {
            self.startup_update_at = None;
            if self.config.auto_check_updates {
                self.updater.check_now(
                    true,
                    self.config.auto_download_updates,
                    &self.config.skipped_update_version,
                );
            }
        }
        if !self.visible && self.config.tray_notifications {
            if let UpdateState::Ready { info, .. } = self.updater.snapshot() {
                if self.update_notified_ver.as_deref() != Some(info.version.as_str()) {
                    self.update_notified_ver = Some(info.version.clone());
                    self.sys.notify(
                        &format!("Mic Filter v{} Ready", info.version),
                        "Open Mic Filter and click Update & Restart whenever you're ready.",
                        false,
                    );
                }
            }
        }

        // Raw pre-gain microphone clip detection (consecutive flat-top / repeated rail hits)
        if self.shared.input_clipped.swap(false, Ordering::AcqRel) {
            let new_ev = self.shared.input_clip_events.swap(0, Ordering::Relaxed).max(1);
            let was_active = self.input_clip_until.is_some();
            self.input_clip_events = self.input_clip_events.saturating_add(new_ev);
            let clip_rms = self.shared.input_clip_rms.take();
            if clip_rms > 0.0 {
                self.input_clip_rms_db = self.input_clip_rms_db.max(lin_to_db(clip_rms));
            }
            if !was_active {
                self.push_diag_event("Clip", format!("Hardware ADC clipping detected (RMS {:.1} dBFS)", self.input_clip_rms_db));
            }
            self.input_clip_until = Some(Instant::now() + Duration::from_secs(8));
        }
        // Log new audio underruns & Anti-AGC blocks into Diagnostics Event Log
        let cur_drops = self.shared.underruns.load(Ordering::Relaxed);
        if cur_drops > self.last_logged_underruns {
            let delta = cur_drops - self.last_logged_underruns;
            self.last_logged_underruns = cur_drops;
            self.push_diag_event("Dropout", format!("+{delta} output underrun(s) (total {cur_drops}, buffer {:.0} ms)", self.config.buffer_ms));
        }
        let cur_agc = self.vol_worker.blocked_count();
        if cur_agc > self.last_logged_agc_blocks {
            let delta = cur_agc - self.last_logged_agc_blocks;
            self.last_logged_agc_blocks = cur_agc;
            self.push_diag_event("Anti-AGC", format!("Blocked +{delta} external Windows mic volume change(s) (locked at {:.0}%)", self.config.mic_vol_lock_pct));
        }
        if self.input_clip_until.is_some_and(|until| Instant::now() >= until) {
            self.clear_clip_warning();
        }

        if self.shared.failed.swap(false, Ordering::AcqRel) {
            let msg = self.shared.error.lock().unwrap_or_else(|e| e.into_inner()).take();
            self.push_diag_event("Stream", msg.clone().unwrap_or_else(|| "Audio stream interrupted".into()));
            self.engine = None;
            self.shared.stop_loop();
            self.shared.cancel_noise_print_learn();
            self.shared.cancel_voiceprint_enroll();
            if matches!(self.calib, CalibState::Noise { .. } | CalibState::Voice { .. }) {
                self.cancel_calibration();
            }
            if !self.visible && self.config.tray_notifications {
                self.sys.notify(
                    "Mic Filter — Device Disconnected",
                    msg.as_deref().unwrap_or("Audio device interrupted. Reconnecting automatically…"),
                    true,
                );
                self.was_disconnected_hidden = true;
            }
            if self.want_running && self.config.auto_reconnect {
                self.status = "Reconnecting…".into();
                self.error = Some(format!("{} — retrying…", msg.unwrap_or_else(|| "Audio stream interrupted".into())));
                self.next_reconnect = Some(Instant::now() + Duration::from_millis(1200));
            } else {
                self.want_running = false;
                self.status = "Stopped".into();
                self.error = Some(msg.unwrap_or_else(|| "Audio stream failed".into()));
            }
        }

        if self.shared.monitor_failed.swap(false, Ordering::AcqRel) {
            let msg = self.shared.monitor_error.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(eng) = self.engine.as_mut() {
                eng.stop_monitor();
            }
            if self.config.auto_reconnect && self.config.monitor_enabled {
                self.error = Some(format!("{} — retrying…", msg.unwrap_or_else(|| "Monitor stream interrupted".into())));
                self.next_monitor_reconnect = Some(Instant::now() + Duration::from_millis(1500));
            } else {
                self.config.monitor_enabled = false;
                self.error = Some(msg.unwrap_or_else(|| "Monitor stream failed".into()));
            }
        }

        if let Some(when) = self.next_monitor_reconnect {
            if self.config.monitor_enabled && self.config.auto_reconnect && Instant::now() >= when {
                if let Some(eng) = self.engine.as_mut() {
                    let (i, o) = audio::list_devices();
                    self.inputs = i;
                    self.outputs = o;
                    let iso_mon = audio::should_isolate_monitor(self.config.screen_share_isolation);
                    match eng.sync_monitor_with_name(
                        true,
                        self.config.monitor_device.as_deref(),
                        self.config.monitor_device_name.as_deref(),
                        iso_mon,
                    ) {
                        Ok(()) => {
                            self.next_monitor_reconnect = None;
                            self.error = None;
                        }
                        Err(_) => {
                            self.next_monitor_reconnect = Some(Instant::now() + Duration::from_millis(1500));
                        }
                    }
                } else {
                    self.next_monitor_reconnect = None;
                }
            }
        }

        if self.engine.is_none() && self.want_running && self.config.auto_reconnect {
            if let Some(when) = self.next_reconnect {
                if Instant::now() >= when {
                    let (i, o) = audio::list_devices();
                    self.inputs = i;
                    self.outputs = o;
                    if self.has_feedback_loop() {
                        self.want_running = false;
                        self.next_reconnect = None;
                        self.status = "Blocked — feedback loop detected".into();
                        self.error = Some("Feedback loop prevented: CABLE Output cannot be routed back into VB-Audio Virtual Cable.".into());
                    } else {
                        match self.start_engine_with_mic_profile() {
                            Ok(e) => {
                                self.status = e.info.clone();
                                self.error = None;
                                self.aec_last_error = None;
                                if self.was_disconnected_hidden && self.config.tray_notifications {
                                    self.sys.notify("Mic Filter — Reconnected", &e.info, false);
                                    self.was_disconnected_hidden = false;
                                }
                                self.last_in_frames = self.shared.input_frames_count();
                                self.last_in_frames_at = Instant::now();
                                self.engine = Some(e);
                                self.next_reconnect = None;
                            }
                            Err(e) => {
                                self.status = "Reconnecting…".into();
                                self.error = Some(format!("Reconnecting ({e})"));
                                self.next_reconnect = Some(Instant::now() + Duration::from_millis(1500));
                            }
                        }
                    }
                }
            }
        }

        let fall_peak = self.config.meter_decay.peak_db_per_sec() * dt;
        let fall_rms = (self.config.meter_decay.peak_db_per_sec() * 1.3) * dt;
        let sh = &self.shared;
        let m = &mut self.meters;
        let running = self.engine.is_some();
        let to_db = |v: f32| if running { lin_to_db(v).max(-90.0) } else { -90.0 };

        let raw_in_peak_db = to_db(sh.input_peak.take());
        let raw_out_peak_db = to_db(sh.output_peak.take());
        let raw_in_rms_db = to_db(sh.input_rms.take());
        m.input_peak_db = raw_in_peak_db.max(m.input_peak_db - fall_peak);
        m.input_rms_db = raw_in_rms_db.max(m.input_rms_db - fall_rms);
        m.output_peak_db = raw_out_peak_db.max(m.output_peak_db - fall_peak);
        m.output_rms_db = to_db(sh.output_rms.take()).max(m.output_rms_db - fall_rms);
        if running {
            if raw_in_peak_db > self.input_max_peak_db {
                self.input_max_peak_db = raw_in_peak_db;
            }
            if raw_out_peak_db > self.output_max_peak_db {
                self.output_max_peak_db = raw_out_peak_db;
            }
        }
        m.expander_in_db = to_db(sh.expander_in.take()).max(m.expander_in_db - fall_peak);
        m.compressor_in_db = to_db(sh.compressor_in.take()).max(m.compressor_in_db - fall_peak);

        let gr = |cur: f32, v: f32| if running { v.max(cur - fall_peak) } else { 0.0 };
        m.declick = gr(m.declick, sh.declick_red.take());
        m.deharsh = gr(m.deharsh, sh.deharsh_red.take());
        m.deplosive = gr(m.deplosive, sh.deplosive_red.take());
        m.expander = gr(m.expander, sh.expander_red.take());
        m.deesser = gr(m.deesser, sh.deesser_red.take());
        m.debreath = gr(m.debreath, sh.debreath_red.take());
        m.compressor = gr(m.compressor, sh.compressor_red.take());
        m.upward_boost = gr(m.upward_boost, sh.upward_boost.take());
        for i in 0..3 {
            m.mb_gr[i] = gr(m.mb_gr[i], sh.mb_gr[i].take());
        }
        m.soft_clip = gr(m.soft_clip, sh.soft_clip_red.take());
        m.limiter = gr(m.limiter, sh.limiter_red.take());
        m.bypass_match_db = if running && self.config.chain.loudness_matched_bypass {
            sh.bypass_match_db.load()
        } else {
            0.0
        };
        let v = sh.vad.take();
        m.vad = if running { v.max(m.vad - 2.0 * dt) } else { 0.0 };
        let dyn_alpha = (dt * 24.0).clamp(0.05, 1.0);
        for (dst, src) in m.eq_dyn_db.iter_mut().zip(sh.eq_dyn_db.iter()) {
            let target = if running && self.config.chain.eq.enabled && !self.config.chain.bypass {
                src.load().clamp(-18.0, 18.0)
            } else {
                0.0
            };
            *dst += (target - *dst) * dyn_alpha;
            if dst.abs() < 0.01 && target == 0.0 {
                *dst = 0.0;
            }
        }
        let aec_target = if running
            && self.config.chain.aec.enabled
            && !self.config.chain.bypass
            && sh.aec_active.load(Ordering::Relaxed)
        {
            sh.aec_erle_db.load().clamp(0.0, 40.0)
        } else {
            0.0
        };
        let aec_alpha = (dt * 10.0).clamp(0.05, 1.0);
        m.aec_erle_db += (aec_target - m.aec_erle_db) * aec_alpha;
        if m.aec_erle_db < 0.02 && aec_target == 0.0 {
            m.aec_erle_db = 0.0;
        }
        let vp_on = running
            && self.config.chain.voiceprint.enabled
            && !self.config.chain.bypass
            && self.config.voiceprint_profile.as_ref().is_some_and(|p| p.is_valid());
        let vp_match_target = if vp_on { sh.voiceprint_match.load().clamp(0.0, 1.0) } else { 0.0 };
        let vp_alpha = (dt * 12.0).clamp(0.05, 1.0);
        m.voiceprint_match += (vp_match_target - m.voiceprint_match) * vp_alpha;
        if m.voiceprint_match < 0.005 && vp_match_target == 0.0 {
            m.voiceprint_match = 0.0;
        }
        let vp_red_target = if vp_on { sh.voiceprint_red_db.load().clamp(0.0, 60.0) } else { 0.0 };
        m.voiceprint_red_db = if vp_red_target > m.voiceprint_red_db {
            m.voiceprint_red_db + (vp_red_target - m.voiceprint_red_db) * (dt * 20.0).clamp(0.1, 1.0)
        } else {
            (m.voiceprint_red_db - fall_peak).max(vp_red_target)
        };

        // Advance scrolling scope histories at a fixed 30 Hz cadence regardless of display FPS
        self.hist_accum = (self.hist_accum + dt).min(0.15);
        let mut pushed_hist = false;
        while self.hist_accum >= 1.0 / 30.0 {
            self.hist_accum -= 1.0 / 30.0;
            self.history.record(&self.meters, running);
            pushed_hist = true;
        }

        if running && matches!(self.calib, CalibState::Noise { .. } | CalibState::Voice { .. }) {
            self.step_calibration();
        }

        // Update FFT spectrum & spectrogram at 30 Hz whenever actively visible in full mode & viewing EQ / High-Pass / De-Esser
        if active_ui
            && !self.mini_mode
            && running
            && matches!(self.selected, ModuleKind::Eq | ModuleKind::HighPass | ModuleKind::DeEsser)
        {
            self.spec_dt_accum = (self.spec_dt_accum + dt).min(0.15);
            if pushed_hist {
                let decay = 38.0 * self.spec_dt_accum;
                self.spec_dt_accum = 0.0;
                self.shared.pre_tap.snapshot(&mut self.spec_scratch);
                self.pre_spec.update(&self.spec_scratch, decay);
                self.shared.post_tap.snapshot(&mut self.spec_scratch);
                self.post_spec.update(&self.spec_scratch, decay);
                if self.show_spectrogram {
                    self.push_spectrogram_col();
                }
            }
        }
    }

    fn sync_settings(&mut self) {
        self.tick_undo_tracking();

        // Auto-expire transient notice banners after 3.5 seconds
        if let Some((_, at)) = &self.notice {
            if at.elapsed() > Duration::from_millis(3500) {
                self.notice = None;
            }
        }

        // Live-update Windows DWM Aero glass color, see-through opacity, dark mode, and frosted blur
        let tint_rgb = self.config.effective_tint_rgb();
        let glass_key = (
            tint_rgb,
            (self.config.aero_opacity * 100.0).round() as u8,
            self.config.dark_mode,
            self.config.aero_blur,
        );
        if glass_key != self.last_glass {
            self.glass_reapply = self.glass_reapply.max(1);
            self.last_glass = glass_key;
        }
        if self.visible && self.glass_reapply > 0
            && sys_win::apply_aero_glass(
                tint_rgb,
                self.config.aero_opacity,
                self.config.dark_mode,
                self.config.aero_blur,
            )
        {
            self.glass_reapply -= 1;
        }
        if self.config.analyzer_palette != self.last_analyzer_palette {
            self.last_analyzer_palette = self.config.analyzer_palette;
            self.spec_dirty = true;
        }

        // Never leave voiceprint gate stranded enabled if no valid voiceprint profile exists
        if self.config.chain.voiceprint.enabled
            && !self
                .config
                .voiceprint_profile
                .as_ref()
                .is_some_and(|p| p.is_valid())
        {
            self.config.chain.voiceprint.enabled = false;
        }

        // Support live "Preview Proposed" audition inside Auto-Calibrate Review without mutating config.
        let mut effective_chain = self.config.chain;
        let mut want_preview_prof: Option<Vec<f32>> = None;
        if let CalibState::Review {
            prev_chain,
            analysis,
            sel,
            preview_proposed: true,
            ..
        } = &self.calib
        {
            let mut preview = *prev_chain;
            analysis.apply_selected(&mut preview, *sel);
            preview.muted = self.config.chain.muted;
            preview.deesser.audition = false;
            preview.eq.solo = None;
            effective_chain = preview;
            if sel.noise_cleanup {
                if let Some(ref prof) = analysis.noise_profile {
                    want_preview_prof = Some(prof.clone());
                }
            }
        }
        if let Some(prof) = want_preview_prof {
            if !self.calib_preview_prof_pushed {
                self.shared.publish_noise_profile(Some(prof), Some(0.0));
                self.calib_preview_prof_pushed = true;
            }
        } else if self.calib_preview_prof_pushed {
            self.shared
                .publish_noise_profile(self.config.noise_profile.clone(), self.config.noise_profile_gain_db);
            self.calib_preview_prof_pushed = false;
        }

        if effective_chain != self.published {
            let aec_toggled = effective_chain.aec.enabled != self.published.aec.enabled;
            self.shared.publish(&effective_chain);
            self.published = effective_chain;
            if aec_toggled {
                self.sync_aec_live();
            }
        }
        self.shared.buffer_ms.store(self.config.buffer_ms);
        self.shared.monitor_gain.store(db_to_lin(self.config.monitor_volume_db));
        let tray_sig = TraySig {
            running: self.engine.is_some(),
            muted: self.config.chain.muted,
            bypass: self.config.chain.bypass,
            monitor: self.config.monitor_enabled,
            visible: self.visible,
            mute_hotkey: self.config.mute_hotkey,
            mute_mode: self.config.mute_mode,
            ptt_release_ms: self.config.ptt_release_ms.round().clamp(0.0, 2000.0) as u32,
            bypass_hotkey: self.config.bypass_hotkey,
            preset_next_hotkey: self.config.preset_next_hotkey,
            preset_prev_hotkey: self.config.preset_prev_hotkey,
            hotkeys_paused: self.recording_hotkey.is_some(),
            presets_gen: self.presets_gen,
        };
        if self.last_tray_sig != Some(tray_sig) {
            self.last_tray_sig = Some(tray_sig);
            self.sys.update(TrayState {
                running: tray_sig.running,
                muted: tray_sig.muted,
                bypass: tray_sig.bypass,
                monitor: tray_sig.monitor,
                visible: tray_sig.visible,
                mute_hotkey: tray_sig.mute_hotkey,
                mute_mode: tray_sig.mute_mode,
                ptt_release_ms: tray_sig.ptt_release_ms,
                bypass_hotkey: tray_sig.bypass_hotkey,
                preset_next_hotkey: tray_sig.preset_next_hotkey,
                preset_prev_hotkey: tray_sig.preset_prev_hotkey,
                hotkeys_paused: tray_sig.hotkeys_paused,
                active_preset: self.preset_sel.clone(),
                presets: self.all_presets_cache.clone(),
            });
        }

        // Sync rich system tray tooltip & Anti-AGC menu checkmark (zero alloc on steady frames)
        let cur_in_name = self
            .engine
            .as_ref()
            .map(|e| e.active_input_name.as_str())
            .unwrap_or("");
        if self.last_tray_meta_preset != self.preset_sel
            || self.last_tray_meta_input != cur_in_name
            || self.last_tray_meta_agc != self.config.mic_vol_lock_enabled
        {
            self.last_tray_meta_preset.clear();
            self.last_tray_meta_preset.push_str(&self.preset_sel);
            self.last_tray_meta_input.clear();
            self.last_tray_meta_input.push_str(cur_in_name);
            self.last_tray_meta_agc = self.config.mic_vol_lock_enabled;
            let extra = match (self.preset_sel.is_empty(), cur_in_name.is_empty()) {
                (true, true) => String::new(),
                (false, true) => self.preset_sel.clone(),
                (true, false) => cur_in_name.to_string(),
                (false, false) => format!("{} · {}", self.preset_sel, cur_in_name),
            };
            self.sys.set_tray_meta(extra, self.config.mic_vol_lock_enabled);
        }

        if !config_persisted_eq(&self.config, &self.saved) {
            let now = Instant::now();
            let t = *self.changed_at.get_or_insert(now);
            if now.duration_since(t) > Duration::from_millis(800) {
                self.save_config();
            }
        } else {
            self.changed_at = None;
        }
    }

    fn save_config(&mut self) {
        if let Err(e) = self.config.save() {
            self.error = Some(format!("Could not save settings: {e}"));
        }
        self.saved = self.config.clone();
        self.changed_at = None;
    }

    // -----------------------------------------------------------------------
    // Top: Luminous Translucent Windows 7 Aero Glass Title Bar + Address Bar + Command Bar
    // -----------------------------------------------------------------------
    fn top_bar(&mut self, ui: &mut Ui) {
        let th = pal(ui);
        let dark = th.dark;
        ui.spacing_mut().item_spacing.y = 0.0;
        let running = self.engine.is_some();
        let (glass_rgb, glass_op, glass_sheen) = self.glass_style();

        let title_h = 30.0;
        let addr_h = 34.0;
        let glass_h = title_h + addr_h;
        let (glass_rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), glass_h), Sense::hover());
        paint_translucent_aero_glass(ui.painter(), glass_rect, glass_rgb, glass_op, glass_sheen, dark);

        // --- Row 1: Translucent Aero Glass Title Bar ---
        let title_rect = Rect::from_min_size(glass_rect.min, vec2(glass_rect.width(), title_h));
        let cap_cluster_w = 191.0; // Help + Theme + Mini + Min + Max + Close
        let cap_right = title_rect.right() - 7.0;
        let drag_rect = Rect::from_min_max(
            pos2(title_rect.left() + 6.0, title_rect.top() + 5.0),
            pos2(cap_right - cap_cluster_w - 6.0, title_rect.bottom()),
        );

        let drag_resp = ui.interact(drag_rect, ui.scope_id().with("win7_title_drag"), Sense::click_and_drag());
        if drag_resp.drag_started() {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }
        if drag_resp.double_clicked() {
            let is_max = ui.input(|i| i.viewport().maximized.unwrap_or(false));
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Maximized(!is_max));
        }

        let orb_color = if !running {
            if self.want_running { AERO_AMBER } else { Color32::from_rgb(96, 152, 206) }
        } else if self.config.chain.muted {
            AERO_RED
        } else if self.config.chain.bypass {
            AERO_AMBER
        } else {
            Color32::from_rgb(28, 168, 246)
        };
        paint_aero_orb(ui.painter(), pos2(title_rect.left() + 18.0, title_rect.center().y), 9.5, orb_color);

        let title_pos = pos2(title_rect.left() + 34.0, title_rect.center().y);
        let p = ui.painter();
        let title_str = format!("Mic Filter  v{}", updater::CURRENT_VERSION);
        let title_galley = p.layout_no_wrap(title_str, FontId::proportional(13.0), th.title_text);
        let glow_rect = Rect::from_min_size(
            pos2(title_pos.x - 7.0, title_pos.y - title_galley.size().y * 0.5 - 2.0),
            title_galley.size() + vec2(14.0, 4.0),
        );
        p.rect_filled(glow_rect, CornerRadius::same(8), th.title_glow);
        p.galley(pos2(title_pos.x, title_pos.y - title_galley.size().y * 0.5), title_galley, th.title_text);

        // Windows 7 Aero Caption Buttons (Help + Theme + Mini-Mode + Minimize + Maximize + Close)
        let cap_top = title_rect.top() + 1.0;
        let cap_h = 21.0;
        let close_w = 46.0;
        let std_w = 28.0;
        let close_rect = Rect::from_min_size(pos2(cap_right - close_w, cap_top), vec2(close_w, cap_h));
        let max_rect = Rect::from_min_size(pos2(close_rect.left() - std_w - 1.0, cap_top), vec2(std_w, cap_h));
        let min_rect = Rect::from_min_size(pos2(max_rect.left() - std_w - 1.0, cap_top), vec2(std_w, cap_h));
        let mini_rect = Rect::from_min_size(pos2(min_rect.left() - std_w - 1.0, cap_top), vec2(std_w, cap_h));
        let theme_rect = Rect::from_min_size(pos2(mini_rect.left() - std_w - 1.0, cap_top), vec2(std_w, cap_h));
        let help_rect = Rect::from_min_size(pos2(theme_rect.left() - std_w - 1.0, cap_top), vec2(std_w, cap_h));
        let is_max = ui.input(|i| i.viewport().maximized.unwrap_or(false));

        if aero_caption_button(
            ui,
            help_rect,
            "cap_help",
            CaptionKind::Help,
            Some("Keyboard Shortcuts & Quick Guide (F1)"),
        ) {
            self.show_shortcuts = !self.show_shortcuts;
        }
        if aero_caption_button(
            ui,
            theme_rect,
            "cap_theme",
            CaptionKind::ThemeToggle { dark: self.config.dark_mode },
            Some(if self.config.dark_mode { "Switch to Aero Light Mode" } else { "Switch to Aero Dark Mode" }),
        ) {
            self.config.match_windows_theme = false;
            self.config.dark_mode = !self.config.dark_mode;
            apply_win7_theme(ui.ctx(), self.config.dark_mode);
            self.last_dark_mode = self.config.dark_mode;
        }
        let mini_tip = if self.config.mini_always_on_top {
            "Compact Always-on-Top Mini-Mode"
        } else {
            "Compact Mini-Mode"
        };
        if aero_caption_button(ui, mini_rect, "cap_mini", CaptionKind::MiniCollapse, Some(mini_tip)) {
            self.set_mini_mode(ui.ctx(), true);
        }
        if aero_caption_button(
            ui,
            min_rect,
            "cap_min",
            CaptionKind::Minimize,
            Some(if self.config.minimize_button_to_tray { "Hide to System Tray" } else { "Minimize" }),
        ) {
            if self.config.minimize_button_to_tray {
                self.hide_to_tray(ui.ctx());
            } else {
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Minimized(true));
            }
        }
        if aero_caption_button(
            ui,
            max_rect,
            "cap_max",
            if is_max { CaptionKind::Restore } else { CaptionKind::Maximize },
            Some(if is_max { "Restore" } else { "Maximize" }),
        ) {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Maximized(!is_max));
        }
        if aero_caption_button(ui, close_rect, "cap_close", CaptionKind::Close, Some("Close")) {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
        }

        // --- Row 2: Semi-Translucent Explorer Address / Routing Pill with Live Status & Lock Badges ---
        let addr_zone = Rect::from_min_size(pos2(glass_rect.left(), glass_rect.top() + title_h), vec2(glass_rect.width(), addr_h));
        let addr_rect = Rect::from_min_max(
            pos2(addr_zone.left() + 8.0, addr_zone.top() + 3.0),
            pos2(addr_zone.right() - 8.0, addr_zone.bottom() - 6.0),
        );
        if addr_rect.width() > 80.0 {
            let p = ui.painter();
            let addr_scale = 0.48 + 0.52 * glass_op.clamp(0.0, 1.0);
            let scale_a = |c: Color32| {
                Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), (c.a() as f32 * addr_scale).round().clamp(55.0, 248.0) as u8)
            };
            paint_vgrad(p, addr_rect, scale_a(th.addr_top), scale_a(th.addr_bot));
            p.rect_stroke(addr_rect, CornerRadius::same(4), Stroke::new(1.0, th.addr_border), StrokeKind::Inside);
            p.line_segment(
                [pos2(addr_rect.left() + 2.0, addr_rect.top() + 1.5), pos2(addr_rect.right() - 2.0, addr_rect.top() + 1.5)],
                Stroke::new(1.0, th.addr_sheen),
            );

            // Live status pill on the left inside the address bar
            let (st_lbl, st_dot, st_bg, st_bdr, st_txt) = if !running {
                if self.want_running {
                    ("RECONNECT", AERO_AMBER, th.banner_warn_bg, th.banner_warn_border, th.warn_text)
                } else {
                    ("READY", th.text_muted, th.pill_bg, th.pill_border, th.text_muted)
                }
            } else if self.config.chain.muted {
                ("MUTED", AERO_RED, th.banner_err_bg, th.banner_err_border, th.err_text)
            } else if self.config.chain.bypass {
                ("BYPASS", AERO_AMBER, th.banner_warn_bg, th.banner_warn_border, th.warn_text)
            } else {
                ("LIVE", AERO_GREEN, th.banner_ok_bg, th.banner_ok_border, th.ok_text)
            };
            let st_g = p.layout_no_wrap(st_lbl.to_string(), FontId::proportional(10.0), st_txt);
            let st_w = st_g.size().x + 20.0;
            let st_rect = Rect::from_min_size(pos2(addr_rect.left() + 5.0, addr_rect.center().y - 8.5), vec2(st_w, 17.0));
            p.rect(st_rect, CornerRadius::same(8), st_bg, Stroke::new(1.0, st_bdr), StrokeKind::Inside);
            p.circle_filled(pos2(st_rect.left() + 8.0, st_rect.center().y), 3.0, st_dot);
            p.text(pos2(st_rect.left() + 14.0, st_rect.center().y), Align2::LEFT_CENTER, st_lbl, FontId::proportional(10.0), st_txt);

            // Interactive pills on the right edge: Health Check, Anti-AGC Lock, and Monitor toggle
            let mut right_clip = addr_rect.right() - 8.0;
            let mut open_diag_pill = false;
            let mut jump_devices_pill = false;
            let mut toggle_monitor_pill = false;
            {
                let counts = self.diag_report.as_ref().map(|r| {
                    let errs = r.items.iter().filter(|i| i.severity == DiagSeverity::Error).count();
                    let warns = r.items.iter().filter(|i| i.severity == DiagSeverity::Warn).count();
                    (errs, warns)
                });
                let (d_lbl, d_bg, d_bdr, d_txt) = match counts {
                    Some((0, 0)) => ("✓ Healthy".to_string(), th.banner_ok_bg, th.banner_ok_border, th.ok_text),
                    Some((e, _)) if e > 0 => (
                        format!("⚠ {e} {}", if e == 1 { "Issue" } else { "Issues" }),
                        th.banner_err_bg,
                        th.banner_err_border,
                        th.err_text,
                    ),
                    Some((_, w)) => (
                        format!("⚠ {w} {}", if w == 1 { "Check" } else { "Checks" }),
                        th.banner_warn_bg,
                        th.banner_warn_border,
                        th.warn_text,
                    ),
                    None => ("Health Check".to_string(), th.pill_bg, th.pill_border, th.heading),
                };
                let dg = p.layout_no_wrap(d_lbl.clone(), FontId::proportional(10.0), d_txt);
                let dw = dg.size().x + 14.0;
                let drect = Rect::from_min_size(pos2(right_clip - dw, addr_rect.center().y - 8.5), vec2(dw, 17.0));
                if drect.left() > st_rect.right() + 60.0 {
                    let dresp = ui
                        .interact(drect, ui.scope_id().with("addr_diag_pill"), Sense::click())
                        .on_hover_text("Run 1-Click Audio Diagnostics (sample rate, Windows mute/volume, VB-Cable, app conflicts)");
                    if dresp.hovered() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    if dresp.clicked() {
                        open_diag_pill = true;
                    }
                    p.rect(drect, CornerRadius::same(8), d_bg, Stroke::new(1.0, if dresp.hovered() { th.accent } else { d_bdr }), StrokeKind::Inside);
                    p.text(drect.center(), Align2::CENTER_CENTER, d_lbl, FontId::proportional(10.0), d_txt);
                    right_clip = drect.left() - 6.0;
                }
            }
            if self.config.mic_vol_lock_enabled {
                let lk_txt = format!("Anti-AGC {:.0}%", self.config.mic_vol_lock_pct);
                let lk_g = p.layout_no_wrap(lk_txt.clone(), FontId::monospace(9.8), th.ok_text);
                let lk_w = lk_g.size().x + 12.0;
                let lk_rect = Rect::from_min_size(pos2(right_clip - lk_w, addr_rect.center().y - 8.5), vec2(lk_w, 17.0));
                if lk_rect.left() > st_rect.right() + 40.0 {
                    let lresp = ui
                        .interact(lk_rect, ui.scope_id().with("addr_agc_pill"), Sense::click())
                        .on_hover_text("Anti-AGC Windows mic volume lock is active — click to open Devices tab");
                    if lresp.hovered() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    if lresp.clicked() {
                        jump_devices_pill = true;
                    }
                    p.rect(
                        lk_rect,
                        CornerRadius::same(8),
                        th.banner_ok_bg,
                        Stroke::new(1.0, if lresp.hovered() { th.accent } else { th.banner_ok_border }),
                        StrokeKind::Inside,
                    );
                    p.text(lk_rect.center(), Align2::CENTER_CENTER, lk_txt, FontId::monospace(9.8), th.ok_text);
                    right_clip = lk_rect.left() - 6.0;
                }
            }
            {
                let mon_on = self.config.monitor_enabled;
                let (m_lbl, m_bg, m_bdr, m_txt, m_dot) = if mon_on {
                    ("Mon: On", th.banner_info_bg, th.banner_info_border, th.heading, th.accent)
                } else {
                    ("Mon: Off", th.pill_bg, th.pill_border, th.text_muted, th.text_dim)
                };
                let mg = p.layout_no_wrap(m_lbl.to_string(), FontId::proportional(10.0), m_txt);
                let mw = mg.size().x + 20.0;
                let mrect = Rect::from_min_size(pos2(right_clip - mw, addr_rect.center().y - 8.5), vec2(mw, 17.0));
                if mrect.left() > st_rect.right() + 110.0 {
                    let mon_dev = self
                        .resolved_monitor_entry()
                        .map(|d| d.name.as_str())
                        .unwrap_or("System default");
                    let mtip = if mon_on {
                        format!("Headphone Monitor is ON ({mon_dev}) — click to mute monitor output")
                    } else {
                        format!("Headphone Monitor is OFF (target: {mon_dev}) — click to listen live")
                    };
                    let mresp = ui
                        .interact(mrect, ui.scope_id().with("addr_mon_pill"), Sense::click())
                        .on_hover_text(mtip);
                    if mresp.hovered() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    if mresp.clicked() {
                        toggle_monitor_pill = true;
                    }
                    p.rect(
                        mrect,
                        CornerRadius::same(8),
                        m_bg,
                        Stroke::new(1.0, if mresp.hovered() { th.accent } else { m_bdr }),
                        StrokeKind::Inside,
                    );
                    p.circle_filled(pos2(mrect.left() + 8.0, mrect.center().y), 2.8, m_dot);
                    p.text(pos2(mrect.left() + 14.0, mrect.center().y), Align2::LEFT_CENTER, m_lbl, FontId::proportional(10.0), m_txt);
                    right_clip = mrect.left() - 6.0;
                }
            }
            if open_diag_pill {
                self.run_diagnostics();
                self.show_diagnostics = true;
            }
            if jump_devices_pill {
                self.sidebar_tab = SidebarTab::Devices;
            }
            if toggle_monitor_pill {
                self.config.monitor_enabled = !self.config.monitor_enabled;
                self.sync_monitor_live();
            }

            let mut route_txt = self.status.clone();
            if let Some(mon_info) = self.engine.as_ref().and_then(|e| e.monitor_info.as_deref()) {
                route_txt.push_str(&format!("   ▸   Monitor: {mon_info}"));
            }
            let text_clip = Rect::from_min_max(pos2(st_rect.right() + 8.0, addr_rect.top()), pos2(right_clip, addr_rect.bottom()));
            p.with_clip_rect(text_clip).text(
                pos2(st_rect.right() + 10.0, addr_rect.center().y),
                Align2::LEFT_CENTER,
                route_txt,
                FontId::proportional(12.0),
                if running { th.text } else { th.text_muted },
            );
        }

        // --- Row 3: Windows 7 Explorer Command Bar (inset inside the 5px left/right Aero glass rim) ---
        let cmd_h = 38.0;
        let (crect_full, _) = ui.allocate_exact_size(vec2(ui.available_width(), cmd_h), Sense::hover());
        paint_side_glass_rims(ui.painter(), crect_full, glass_rgb, glass_op, dark);
        let crect = Rect::from_min_max(pos2(crect_full.left() + 5.0, crect_full.top()), pos2(crect_full.right() - 5.0, crect_full.bottom()));
        paint_command_bar(ui.painter(), crect, dark);

        let inner = crect.shrink2(vec2(8.0, 5.0));
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(inner).layout(egui::Layout::left_to_right(egui::Align::Center)));
        child.spacing_mut().item_spacing.x = 3.0;

        let reconnecting = !running && self.want_running;
        let (start_lbl, start_tone, start_icon) = if running || reconnecting {
            ("Stop", BtnTone::Red, BtnIcon::Stop)
        } else {
            ("Start", BtnTone::Green, BtnIcon::Play)
        };
        if aero_button(&mut child, start_lbl, start_icon, start_tone, running || reconnecting, 58.0).clicked() {
            if running || reconnecting {
                self.stop();
            } else {
                self.start();
            }
        }

        let muted = self.config.chain.muted;
        let mute_tip = format!(
            "Smoothly mute mic output (Mode: {}, Hotkey: {})",
            self.config.mute_mode.label(),
            self.config.mute_hotkey.label()
        );
        if aero_button(
            &mut child,
            if muted { "Muted" } else { "Mute" },
            if muted { BtnIcon::MicMuted } else { BtnIcon::Mic },
            if muted { BtnTone::Red } else { BtnTone::Neutral },
            muted,
            62.0,
        )
        .on_hover_text(mute_tip)
        .clicked()
        {
            self.toggle_mute();
        }

        let bypass = self.config.chain.bypass;
        let lmb = self.config.chain.loudness_matched_bypass;
        let bypass_lbl = if bypass && lmb && self.meters.bypass_match_db.abs() > 0.2 {
            format!("Bypass {:+.0}", self.meters.bypass_match_db)
        } else {
            "Bypass".to_string()
        };
        let bypass_tip = if lmb {
            format!(
                "Click-free Loudness-Matched Bypass ({:+.1} dB match active · Hotkey: {})\nRight-click to toggle Loudness-Matched Bypass",
                self.meters.bypass_match_db,
                self.config.bypass_hotkey.label()
            )
        } else {
            format!(
                "Click-free bypass of all filters (Hotkey: {})\nRight-click to enable Loudness-Matched Bypass (Auto-Gain Match)",
                self.config.bypass_hotkey.label()
            )
        };
        let bp_w = if bypass && lmb && self.meters.bypass_match_db.abs() > 0.2 { 76.0 } else { 52.0 };
        let bp_resp = aero_button(&mut child, &bypass_lbl, BtnIcon::None, if bypass { BtnTone::Amber } else { BtnTone::Neutral }, bypass, bp_w)
            .on_hover_text(bypass_tip);
        if bp_resp.clicked() {
            self.toggle_bypass();
        }
        bp_resp.context_menu(|ui| {
            ui.checkbox(
                &mut self.config.chain.loudness_matched_bypass,
                "Loudness-Matched Bypass (Auto-Gain Match)",
            )
            .on_hover_text("Automatically matches bypassed level to your processed speech loudness for honest A/B listening.");
        });

        let mon = self.config.monitor_enabled;
        if aero_button(&mut child, "Monitor", BtnIcon::Headphones, if mon { BtnTone::Blue } else { BtnTone::Neutral }, mon, 68.0)
            .on_hover_text("Listen to your filtered mic on your Monitor headphones without interrupting main output")
            .clicked()
        {
            self.config.monitor_enabled = !mon;
            self.sync_monitor_live();
        }

        cmd_divider(&mut child);
        self.mic_check_bar(&mut child);
        cmd_divider(&mut child);

        // Quick Auto-Calibrate, Health, A/B & Undo/Redo (responsive Win7 Explorer `»` overflow when narrow/zoomed)
        let calibrating = matches!(self.calib, CalibState::Noise { .. } | CalibState::Voice { .. });
        let narrow_cmd = inner.width() < 860.0;
        let ab_differs = self.ab_differs();
        let can_u = self.can_undo();
        let can_r = self.can_redo();

        if !narrow_cmd {
            if aero_button(
                &mut child,
                if calibrating { "Calibrating…" } else { "Calibrate" },
                BtnIcon::Wand,
                if calibrating { BtnTone::Blue } else { BtnTone::Neutral },
                calibrating,
                74.0,
            )
            .on_hover_text("Smart Auto-Calibrate: scans room noise, 50/60 Hz hum, whine, voice pitch, plosives, sibilance & distance, then previews changes before applying")
            .clicked()
            {
                if calibrating {
                    self.cancel_calibration();
                } else {
                    self.start_calibration();
                }
            }
            if aero_button(
                &mut child,
                "Health",
                BtnIcon::Shield,
                if self.show_diagnostics { BtnTone::Blue } else { BtnTone::Neutral },
                self.show_diagnostics,
                66.0,
            )
            .on_hover_text("1-Click Audio Diagnostics: check 48 kHz sample rates, Windows mic/VB-Cable mute & volume, and running app conflicts")
            .clicked()
            {
                self.run_diagnostics();
                self.show_diagnostics = true;
            }

            cmd_divider(&mut child);

            // A / B Chain Comparison controls with A≠B indicator & lazy diff tooltip
            let a_resp = aero_button(
                &mut child,
                "A",
                BtnIcon::None,
                if !self.ab_is_b { BtnTone::Blue } else { BtnTone::Neutral },
                !self.ab_is_b,
                24.0,
            )
            .on_hover_ui(|ui| {
                ui.label(match self.ab_diff_summary() {
                    Some(d) => format!("Switch to Filter Chain Slot A (Tab)\n{d}"),
                    None => "Switch to Filter Chain Slot A (Tab) — Slots A and B are currently identical".into(),
                });
            });
            if ab_differs && self.ab_is_b {
                child.painter().circle_filled(pos2(a_resp.rect.right() - 4.0, a_resp.rect.top() + 4.0), 2.5, AERO_AMBER);
            }
            if a_resp.clicked() {
                self.switch_ab(false);
            }
            let b_resp = aero_button(
                &mut child,
                "B",
                BtnIcon::None,
                if self.ab_is_b { BtnTone::Blue } else { BtnTone::Neutral },
                self.ab_is_b,
                24.0,
            )
            .on_hover_ui(|ui| {
                ui.label(match self.ab_diff_summary() {
                    Some(d) => format!("Switch to Filter Chain Slot B (Tab)\n{d}"),
                    None => "Switch to Filter Chain Slot B (Tab) — Slots A and B are currently identical".into(),
                });
            });
            if ab_differs && !self.ab_is_b {
                child.painter().circle_filled(pos2(b_resp.rect.right() - 4.0, b_resp.rect.top() + 4.0), 2.5, AERO_AMBER);
            }
            if b_resp.clicked() {
                self.switch_ab(true);
            }
            let copy_lbl = if self.ab_is_b { "B→A" } else { "A→B" };
            if aero_button(&mut child, copy_lbl, BtnIcon::None, BtnTone::Neutral, false, 36.0)
                .on_hover_text("Copy the active filter chain into the other A/B comparison slot")
                .clicked()
            {
                self.copy_ab();
            }

            cmd_divider(&mut child);

            // Undo / Redo buttons
            if child
                .add_enabled_ui(can_u, |ui| aero_button(ui, "↶", BtnIcon::None, BtnTone::Neutral, false, 24.0))
                .inner
                .on_hover_text("Undo filter chain change (Ctrl+Z)")
                .clicked()
            {
                self.undo();
            }
            if child
                .add_enabled_ui(can_r, |ui| aero_button(ui, "↷", BtnIcon::None, BtnTone::Neutral, false, 24.0))
                .inner
                .on_hover_text("Redo filter chain change (Ctrl+Y)")
                .clicked()
            {
                self.redo();
            }
        } else {
            // Authentic Windows 7 Explorer `»` overflow menu so narrow/zoomed windows never clip the right edge
            let mut ov_calib = false;
            let mut ov_health = false;
            let mut ov_ab: Option<bool> = None;
            let mut ov_copy_ab = false;
            let mut ov_undo = false;
            let mut ov_redo = false;
            child.menu_button(RichText::new("»").strong().size(13.0), |ui| {
                if ui.button(if calibrating { "Cancel Calibration" } else { "Smart Auto-Calibrate" }).clicked() {
                    ov_calib = true;
                    ui.close();
                }
                if ui.button("1-Click Audio Diagnostics").clicked() {
                    ov_health = true;
                    ui.close();
                }
                ui.separator();
                if ui.button(format!("Slot A{}", if !self.ab_is_b { " (Active)" } else { "" })).clicked() {
                    ov_ab = Some(false);
                    ui.close();
                }
                if ui.button(format!("Slot B{}{}", if self.ab_is_b { " (Active)" } else { "" }, if ab_differs { " •" } else { "" })).clicked() {
                    ov_ab = Some(true);
                    ui.close();
                }
                if ui.button(if self.ab_is_b { "Copy B → A" } else { "Copy A → B" }).clicked() {
                    ov_copy_ab = true;
                    ui.close();
                }
                ui.separator();
                if ui.add_enabled(can_u, egui::Button::new("Undo (Ctrl+Z)")).clicked() {
                    ov_undo = true;
                    ui.close();
                }
                if ui.add_enabled(can_r, egui::Button::new("Redo (Ctrl+Y)")).clicked() {
                    ov_redo = true;
                    ui.close();
                }
            });
            if ov_calib {
                if calibrating { self.cancel_calibration(); } else { self.start_calibration(); }
            }
            if ov_health {
                self.run_diagnostics();
                self.show_diagnostics = true;
            }
            if let Some(to_b) = ov_ab {
                self.switch_ab(to_b);
            }
            if ov_copy_ab {
                self.copy_ab();
            }
            if ov_undo {
                self.undo();
            }
            if ov_redo {
                self.redo();
            }
        }

        // Quick Presets dropdown right in the Command Bar (with `*` modified badge & built-in descriptions)
        let mut pick_preset: Option<String> = None;
        let is_mod = self.is_preset_modified();
        let mod_star = if is_mod { "*" } else { "" };
        child.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let combo_w = ui.available_width().clamp(72.0, 196.0);
            let cur_lbl = if self.preset_sel.is_empty() {
                "Presets".to_string()
            } else if combo_w < 145.0 {
                format!("{}{}", self.preset_sel, mod_star)
            } else {
                format!("Preset: {}{}", self.preset_sel, mod_star)
            };
            ui.allocate_ui(vec2(combo_w, 26.0), |ui| {
                egui::ComboBox::from_id_salt("cmd_presets")
                    .selected_text(cur_lbl)
                    .width(combo_w)
                    .truncate()
                    .show_ui(ui, |ui| {
                        ui.label(RichText::new("Built-in Presets").color(th.heading).strong().size(11.5));
                        for (name, _) in built_in_presets() {
                            let mut r = ui.selectable_label(self.preset_sel == name, name);
                            if let Some(desc) = built_in_preset_description(name) {
                                r = r.on_hover_text(desc);
                            }
                            if r.clicked() {
                                pick_preset = Some(name.to_string());
                            }
                        }
                        if !self.presets.is_empty() {
                            ui.separator();
                            ui.label(RichText::new("Saved Presets").color(th.heading).strong().size(11.5));
                            for p in self.presets.clone() {
                                if ui.selectable_label(self.preset_sel == p, &p).clicked() {
                                    pick_preset = Some(p);
                                }
                            }
                        }
                    });
            });
        });
        if let Some(name) = pick_preset {
            self.load_preset_by_name(&name);
        }

        // --- Banners (Mic-Check Clip Controls, Auto-Calibrate, Updates, Clipping, Monitor Echo, Solo/Audition, Notice, Errors) ---
        self.mic_check_banner(ui, glass_rgb, glass_op);
        self.calibration_banner(ui);
        self.update_banner(ui, glass_rgb, glass_op);

        if self.input_clip_until.is_some() {
            let advice = audio::recommend_mic_level_for_clip(
                self.vol_worker.live_pct(),
                self.input_clip_rms_db,
                self.input_clip_events.max(1),
            );
            let mut dismiss = false;
            let mut apply_pct: Option<f32> = None;
            let mut open_sound_panel = false;
            info_banner(ui, th.banner_err_bg, th.banner_err_border, glass_rgb, glass_op, |ui| {
                ui.label(RichText::new(&advice.summary).color(th.err_text).strong());
                if let Some(target) = advice.suggested_os_pct {
                    let lbl = format!("Set OS Mic {target:.0}%");
                    if aero_button(ui, &lbl, BtnIcon::None, BtnTone::Amber, false, 112.0)
                        .on_hover_text(if self.config.mic_vol_lock_enabled {
                            "Lower Windows mic volume and update Anti-AGC Lock to this level"
                        } else {
                            "Lower Windows mic volume to this recommended headroom level"
                        })
                        .clicked()
                    {
                        apply_pct = Some(target);
                    }
                }
                if (advice.likely_hardware_gain || advice.suggested_os_pct.is_none())
                    && aero_button(ui, "Sound Panel", BtnIcon::None, BtnTone::Neutral, false, 88.0)
                        .on_hover_text("Open classic Windows Sound Panel (mmsys.cpl) to check Levels & Microphone Boost")
                        .clicked()
                {
                    open_sound_panel = true;
                }
                if aero_button(ui, "Dismiss", BtnIcon::None, BtnTone::Neutral, false, 64.0).clicked() {
                    dismiss = true;
                }
            });
            if let Some(target) = apply_pct {
                match self.apply_os_mic_level(target) {
                    Ok(pct) => {
                        let extra = if self.config.mic_vol_lock_enabled {
                            " (Anti-AGC Lock updated)"
                        } else {
                            ""
                        };
                        self.show_notice(format!("Set Windows microphone volume to {pct:.0}%{extra}."));
                    }
                    Err(e) => self.error = Some(e),
                }
            }
            if open_sound_panel {
                sys_win::open_classic_sound_panel();
            }
            if dismiss {
                self.clear_clip_warning();
            }
        }

        if self.has_monitor_echo() {
            let mut turn_off = false;
            info_banner(ui, th.banner_warn_bg, th.banner_warn_border, glass_rgb, glass_op, |ui| {
                ui.label(
                    RichText::new("Echo warning: Monitor and Output are using the same device — pick your headphones for Monitor (or VB-Cable for Output).")
                        .color(th.warn_text)
                        .strong(),
                );
                if aero_button(ui, "Disable Monitor", BtnIcon::None, BtnTone::Amber, false, 108.0).clicked() {
                    turn_off = true;
                }
            });
            if turn_off {
                self.config.monitor_enabled = false;
                self.sync_monitor_live();
            }
        }

        let monitor_only_active = self.config.monitor_enabled
            && self.engine.as_ref().is_some_and(|e| e.monitor_info.is_some());

        if let Some(band_idx) = self.config.chain.eq.solo {
            let mut turn_off = false;
            let mut enable_mon = false;
            let (bg, bdr, col, msg) = if monitor_only_active {
                (
                    th.banner_info_bg,
                    th.banner_info_border,
                    th.heading,
                    format!("EQ Band {} solo — Monitor-only (live outputs muted).", band_idx + 1),
                )
            } else {
                (
                    th.banner_warn_bg,
                    th.banner_warn_border,
                    th.warn_text,
                    format!("EQ Band {} solo — Monitor is off (audible on live output).", band_idx + 1),
                )
            };
            info_banner(ui, bg, bdr, glass_rgb, glass_op, |ui| {
                ui.label(RichText::new(msg).color(col).strong());
                if !monitor_only_active
                    && aero_button(ui, "Enable Monitor-Only", BtnIcon::Headphones, BtnTone::Blue, false, 134.0)
                        .on_hover_text("Route EQ solo privately to your Monitor headphones and mute live Discord/OBS outputs")
                        .clicked()
                {
                    enable_mon = true;
                }
                if aero_button(ui, "Turn off", BtnIcon::None, BtnTone::Amber, false, 70.0).clicked() {
                    turn_off = true;
                }
            });
            if enable_mon {
                self.config.monitor_enabled = true;
                self.sync_monitor_live();
            }
            if turn_off {
                self.config.chain.eq.solo = None;
            }
        }

        if self.config.chain.deesser.audition {
            let mut turn_off = false;
            let mut enable_mon = false;
            let (bg, bdr, col, msg) = if monitor_only_active {
                (
                    th.banner_info_bg,
                    th.banner_info_border,
                    th.heading,
                    "De-Esser audition — Monitor-only (live outputs muted).",
                )
            } else {
                (
                    th.banner_warn_bg,
                    th.banner_warn_border,
                    th.warn_text,
                    "De-Esser audition — Monitor is off (audible on live output).",
                )
            };
            info_banner(ui, bg, bdr, glass_rgb, glass_op, |ui| {
                ui.label(RichText::new(msg).color(col).strong());
                if !monitor_only_active
                    && aero_button(ui, "Enable Monitor-Only", BtnIcon::Headphones, BtnTone::Blue, false, 134.0)
                        .on_hover_text("Route De-Esser audition privately to your Monitor headphones and mute live Discord/OBS outputs")
                        .clicked()
                {
                    enable_mon = true;
                }
                if aero_button(ui, "Turn off", BtnIcon::None, BtnTone::Amber, false, 70.0).clicked() {
                    turn_off = true;
                }
            });
            if enable_mon {
                self.config.monitor_enabled = true;
                self.sync_monitor_live();
            }
            if turn_off {
                self.config.chain.deesser.audition = false;
            }
        }
        if let Some(msg) = self.hotkey_conflict.clone() {
            let mut dismiss = false;
            info_banner(ui, th.banner_warn_bg, th.banner_warn_border, glass_rgb, glass_op, |ui| {
                ui.label(RichText::new(format!("Hotkey conflict: {msg}")).color(th.warn_text).strong());
                if aero_button(ui, "Dismiss", BtnIcon::None, BtnTone::Neutral, false, 64.0).clicked() {
                    dismiss = true;
                }
            });
            if dismiss {
                self.hotkey_conflict = None;
            }
        }
        if let Some(e) = self.error.clone() {
            let mut dismiss = false;
            info_banner(ui, th.banner_err_bg, th.banner_err_border, glass_rgb, glass_op, |ui| {
                ui.label(RichText::new(format!("Error: {e}")).color(th.err_text));
                if aero_button(ui, "Dismiss", BtnIcon::None, BtnTone::Neutral, false, 68.0).clicked() {
                    dismiss = true;
                }
            });
            if dismiss {
                self.error = None;
            }
        }
    }

    fn calibration_banner(&mut self, ui: &mut Ui) {
        let th = pal(ui);
        let mut cancel = false;
        let mut finish_early = false;
        let (glass_rgb, glass_op, _) = self.glass_style();
        match &self.calib {
            CalibState::Noise { .. } => {
                let (prog, captured) = self.shared.calib_quiet_progress();
                let settling = captured < dsp::CALIB_SETTLE_SAMPLES;
                let rem_s = ((audio::CALIB_QUIET_SAMPLES.saturating_sub(captured)) as f32 / SAMPLE_RATE).max(0.0);
                let msg = if settling {
                    "Step 1/2 — Hands off mouse & keyboard (settling…)" .to_string()
                } else {
                    format!("Step 1/2 — Stay quiet to scan room floor, 50/60 Hz hum & noise-print ({rem_s:.1}s left)…")
                };
                info_banner(ui, th.banner_info_bg, th.banner_info_border, glass_rgb, glass_op, |ui| {
                    ui.label(RichText::new(msg).color(th.heading).strong());
                    win7_mini_progress(ui, prog, BtnTone::Blue, 140.0);
                    if aero_button(ui, "Cancel", BtnIcon::None, BtnTone::Neutral, false, 64.0).clicked() {
                        cancel = true;
                    }
                });
            }
            CalibState::Voice { started, .. } => {
                let (voice_started, prog) = self.shared.calib_voice_status();
                let active_s = prog * (audio::CALIB_VOICE_TARGET_ACTIVE as f32 / SAMPLE_RATE);
                let target_s = audio::CALIB_VOICE_TARGET_ACTIVE as f32 / SAMPLE_RATE;
                let timeout_rem = (12.0 - started.elapsed().as_secs_f32()).max(0.0);
                let msg = if !voice_started {
                    format!("Step 2/2 — Speak normally at your desk distance (waiting for voice… {timeout_rem:.0}s)")
                } else {
                    format!("Step 2/2 — Analyzing voice ({active_s:.1}s / {target_s:.1}s) — keep reading normally…")
                };
                info_banner(ui, th.banner_ok_bg, th.banner_ok_border, glass_rgb, glass_op, |ui| {
                    ui.vertical(|ui| {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(msg).color(th.ok_text).strong());
                            win7_mini_progress(ui, prog, BtnTone::Green, 140.0);
                            if voice_started && active_s >= 1.5
                                && aero_button(ui, "Finish Now", BtnIcon::None, BtnTone::Green, false, 80.0).clicked()
                            {
                                finish_early = true;
                            }
                            if aero_button(ui, "Cancel", BtnIcon::None, BtnTone::Neutral, false, 64.0).clicked() {
                                cancel = true;
                            }
                        });
                        ui.label(
                            RichText::new("Read aloud:  \"Peter's podcast sounds super crisp and smooth across sixty-six sessions.\"")
                                .color(th.heading)
                                .strong()
                                .size(12.0),
                        );
                    });
                });
            }
            CalibState::Idle | CalibState::PreCheck { .. } | CalibState::Review { .. } => {}
        }
        if cancel {
            self.cancel_calibration();
        } else if finish_early {
            self.finish_calibration_voice(true);
        }
    }

    fn update_banner(&mut self, ui: &mut Ui, glass_rgb: [u8; 3], glass_op: f32) {
        let th = pal(ui);
        let upd = self.updater.snapshot();
        let mut do_download: Option<ReleaseInfo> = None;
        let mut do_cancel = false;
        let mut do_restart: Option<std::path::PathBuf> = None;
        let mut do_notes: Option<ReleaseInfo> = None;
        let mut do_dismiss: Option<String> = None;

        match upd {
            UpdateState::Available(info) => {
                if self.update_banner_dismissed_ver.as_deref() == Some(info.version.as_str()) {
                    return;
                }
                let ver = info.version.clone();
                let info_dl = info.clone();
                let info_notes = info.clone();
                info_banner(ui, th.banner_info_bg, th.banner_info_border, glass_rgb, glass_op, |ui| {
                    ui.label(RichText::new(format!("Update available: Mic Filter v{ver}")).color(th.heading).strong());
                    if aero_button(ui, "Download", BtnIcon::None, BtnTone::Blue, true, 82.0).clicked() {
                        do_download = Some(info_dl);
                    }
                    if aero_button(ui, "What's New", BtnIcon::None, BtnTone::Neutral, false, 84.0).clicked() {
                        do_notes = Some(info_notes);
                    }
                    if aero_button(ui, "Later", BtnIcon::None, BtnTone::Neutral, false, 52.0).clicked() {
                        do_dismiss = Some(ver);
                    }
                });
            }
            UpdateState::Downloading { info, downloaded, total } => {
                let mb_done = downloaded as f64 / (1024.0 * 1024.0);
                let frac = if total > 0 { (downloaded as f32 / total as f32).clamp(0.0, 1.0) } else { 0.0 };
                let lbl = if total > 0 {
                    let mb_tot = total as f64 / (1024.0 * 1024.0);
                    format!("Downloading Mic Filter v{} ({mb_done:.1} / {mb_tot:.1} MB)…", info.version)
                } else {
                    format!("Downloading Mic Filter v{} ({mb_done:.1} MB)…", info.version)
                };
                info_banner(ui, th.banner_info_bg, th.banner_info_border, glass_rgb, glass_op, |ui| {
                    ui.label(RichText::new(lbl).color(th.heading).strong());
                    win7_mini_progress(ui, frac, BtnTone::Blue, 130.0);
                    if aero_button(ui, "Cancel", BtnIcon::None, BtnTone::Neutral, false, 60.0).clicked() {
                        do_cancel = true;
                    }
                });
            }
            UpdateState::Ready { info, staged_path } => {
                if self.update_banner_dismissed_ver.as_deref() == Some(info.version.as_str()) {
                    return;
                }
                let ver = info.version.clone();
                let info_notes = info.clone();
                let staged = staged_path.clone();
                info_banner(ui, th.banner_ok_bg, th.banner_ok_border, glass_rgb, glass_op, |ui| {
                    ui.label(
                        RichText::new(format!("Mic Filter v{ver} is verified and ready to install"))
                            .color(th.ok_text)
                            .strong(),
                    );
                    if aero_button(ui, "Update & Restart", BtnIcon::Refresh, BtnTone::Green, true, 128.0)
                        .on_hover_text("Safely swaps MicFilter.exe and restarts immediately with your current settings")
                        .clicked()
                    {
                        do_restart = Some(staged);
                    }
                    if aero_button(ui, "What's New", BtnIcon::None, BtnTone::Neutral, false, 84.0).clicked() {
                        do_notes = Some(info_notes);
                    }
                    if aero_button(ui, "Later", BtnIcon::None, BtnTone::Neutral, false, 52.0).clicked() {
                        do_dismiss = Some(ver);
                    }
                });
            }
            _ => {}
        }

        if let Some(info) = do_download {
            self.updater.download(info);
        }
        if do_cancel {
            self.updater.cancel();
        }
        if let Some(info) = do_notes {
            self.show_release_notes = Some(info);
        }
        if let Some(ver) = do_dismiss {
            self.update_banner_dismissed_ver = Some(ver);
        }
        if let Some(path) = do_restart {
            self.apply_update_and_restart(ui.ctx(), &path);
        }
    }

    fn mic_check_bar(&mut self, ui: &mut Ui) {
        let mode = self.shared.rec_mode();
        let dur = self.shared.rec_duration_secs();
        match mode {
            RecMode::Idle => {
                if aero_button(ui, "Rec Check", BtnIcon::Record, BtnTone::Neutral, false, 84.0)
                    .on_hover_text("Record up to 15s of raw mic audio, then loop it through the live filters to tune hands-free")
                    .clicked()
                {
                    self.cancel_calibration();
                    self.shared.cancel_noise_print_learn();
                    self.shared.cancel_voiceprint_enroll();
                    if self.engine.is_none() {
                        self.start();
                    }
                    if self.engine.is_some() {
                        self.rec_wave_peaks.clear();
                        self.rec_wave_dur_ms = 0;
                        self.shared.start_recording();
                    }
                }
            }
            RecMode::Recording => {
                if aero_button(ui, &format!("Rec {dur:.1}/{MAX_RECORD_SECS}s"), BtnIcon::Stop, BtnTone::Red, true, 102.0)
                    .on_hover_text("Click to stop recording and start looping through the live filter chain")
                    .clicked()
                {
                    self.shared.stop_and_loop();
                }
            }
            RecMode::Looping => {
                if aero_button(ui, "Stop Loop", BtnIcon::Stop, BtnTone::Green, true, 84.0)
                    .on_hover_text("Stop looping and return to live microphone")
                    .clicked()
                {
                    self.shared.stop_loop();
                }
            }
        }
    }

    fn mic_check_banner(&mut self, ui: &mut Ui, glass_rgb: [u8; 3], glass_op: f32) {
        let mode = self.shared.rec_mode();
        let dur = self.shared.rec_duration_secs();
        if mode == RecMode::Recording || dur < 0.2 {
            self.dragging_loop_handle = None;
            if mode == RecMode::Recording {
                self.rec_wave_peaks.clear();
                self.rec_wave_dur_ms = 0;
            }
            return;
        }
        let dur_ms = (dur * 1000.0).round() as u32;
        if self.rec_wave_dur_ms != dur_ms || self.rec_wave_peaks.is_empty() {
            self.rec_wave_peaks = self.shared.rec_waveform_peaks(96);
            self.rec_wave_dur_ms = dur_ms;
        }
        let pos = self.shared.rec_play_secs();
        let raw = self.shared.rec_raw.load(Ordering::Acquire);
        let (mut loop_start, mut loop_end) = self.shared.rec_loop_range();
        let mut do_loop = false;
        let mut do_stop = false;
        let mut enable_mon = false;
        let mut set_raw: Option<bool> = None;
        let mut export_wav: Option<bool> = None; // Some(filtered)
        let mut do_open_rec = false;
        let mut do_clear = false;
        let mut reset_range = false;
        let mut seek_to: Option<f32> = None;
        let mut range_changed = false;

        let th = pal(ui);
        let monitor_only_active = self.config.monitor_enabled
            && self.engine.as_ref().is_some_and(|e| e.monitor_info.is_some());
        let peaks = self.rec_wave_peaks.clone();
        let dragging_slot = &mut self.dragging_loop_handle;
        info_banner(ui, th.banner_info_bg, th.banner_info_border, glass_rgb, glass_op, |ui| {
            let lbl = if mode == RecMode::Looping {
                format!("Mic Check ({pos:.1}s / {dur:.1}s)")
            } else {
                format!("Mic Check ({dur:.1}s)")
            };
            ui.label(RichText::new(lbl).color(th.heading).strong());
            if mode == RecMode::Looping {
                if aero_button(ui, "Stop", BtnIcon::Stop, BtnTone::Green, true, 58.0).clicked() {
                    do_stop = true;
                }
                if aero_button(ui, "Filtered", BtnIcon::None, if !raw { BtnTone::Blue } else { BtnTone::Neutral }, !raw, 58.0)
                    .on_hover_text("Hear the clip processed through your live filter chain")
                    .clicked()
                {
                    set_raw = Some(false);
                }
                if aero_button(ui, "Raw", BtnIcon::None, if raw { BtnTone::Amber } else { BtnTone::Neutral }, raw, 44.0)
                    .on_hover_text("Hear the unprocessed raw microphone recording without touching your main Bypass button")
                    .clicked()
                {
                    set_raw = Some(true);
                }
                if monitor_only_active {
                    paint_pill_badge(
                        ui,
                        "Monitor-only",
                        th.banner_ok_bg,
                        th.banner_ok_border,
                        th.ok_text,
                        Some("Live Discord/OBS outputs are muted while looping to your Monitor headphones"),
                    );
                } else if aero_button(ui, "Monitor-Only", BtnIcon::Headphones, BtnTone::Amber, false, 96.0)
                    .on_hover_text("Monitor is off so loop audio is going to your live output — click to switch to private Monitor-only")
                    .clicked()
                {
                    enable_mon = true;
                }
            } else if aero_button(ui, "Play Loop", BtnIcon::Play, BtnTone::Blue, false, 78.0).clicked() {
                do_loop = true;
            }

            // Glossy Aero Waveform Scrubber with draggable loop-range trim handles
            let wave_w = (ui.available_width() - 160.0).clamp(150.0, 340.0);
            let (wrect, wresp) = ui.allocate_exact_size(vec2(wave_w, 24.0), Sense::click_and_drag());
            let wresp = wresp.on_hover_text("Click to seek · Drag amber/cyan end handles to trim loop range · Double-click to reset range");
            if wresp.double_clicked() {
                reset_range = true;
            }
            if wresp.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            let sx = wrect.left() + wrect.width() * loop_start.clamp(0.0, 1.0);
            let ex = wrect.left() + wrect.width() * loop_end.clamp(0.0, 1.0);
            if wresp.drag_started() {
                let start_p = ui
                    .ctx()
                    .input(|i| i.pointer.press_origin())
                    .or_else(|| ui.ctx().pointer_interact_pos());
                if let Some(p) = start_p {
                    if (p.x - sx).abs() <= 9.0 {
                        *dragging_slot = Some(0);
                    } else if (p.x - ex).abs() <= 9.0 {
                        *dragging_slot = Some(1);
                    } else {
                        *dragging_slot = Some(2);
                    }
                }
            }
            if let Some(h) = *dragging_slot {
                if !ui.input(|i| i.pointer.primary_down()) {
                    *dragging_slot = None;
                } else if let Some(p) = ui.ctx().pointer_interact_pos() {
                    let frac = ((p.x - wrect.left()) / wrect.width().max(1.0)).clamp(0.0, 1.0);
                    match h {
                        0 => {
                            loop_start = frac.min(loop_end - 0.04).clamp(0.0, 0.96);
                            range_changed = true;
                        }
                        1 => {
                            loop_end = frac.max(loop_start + 0.04).clamp(0.04, 1.0);
                            range_changed = true;
                        }
                        _ => {
                            seek_to = Some(frac);
                        }
                    }
                }
            } else if wresp.clicked() {
                if let Some(p) = wresp.interact_pointer_pos() {
                    let frac = ((p.x - wrect.left()) / wrect.width().max(1.0)).clamp(0.0, 1.0);
                    seek_to = Some(frac);
                }
            }

            let p = ui.painter_at(wrect);
            paint_vgrad(&p, wrect, th.track_top, th.track_bot);
            let sel_rect = Rect::from_min_max(pos2(sx, wrect.top() + 1.0), pos2(ex, wrect.bottom() - 1.0));
            p.rect_filled(sel_rect, CornerRadius::ZERO, Color32::from_rgba_unmultiplied(54, 174, 240, if th.dark { 46 } else { 36 }));
            if !peaks.is_empty() {
                let n = peaks.len();
                let bw = (wrect.width() / n as f32).max(1.0);
                let cy = wrect.center().y;
                let max_half = (wrect.height() * 0.42).max(2.0);
                for (i, &pk) in peaks.iter().enumerate() {
                    let bx = wrect.left() + i as f32 * bw;
                    let frac = i as f32 / n as f32;
                    let in_range = frac >= loop_start && frac <= loop_end;
                    let h = (pk.sqrt().clamp(0.06, 1.0) * max_half).max(1.0);
                    let col = if in_range { th.accent } else { th.text_dim.gamma_multiply(0.55) };
                    p.line_segment([pos2(bx + bw * 0.5, cy - h), pos2(bx + bw * 0.5, cy + h)], Stroke::new((bw * 0.72).max(1.0), col));
                }
            }
            // Trim handles
            p.line_segment([pos2(sx, wrect.top()), pos2(sx, wrect.bottom())], Stroke::new(2.0, AERO_AMBER));
            p.line_segment([pos2(ex, wrect.top()), pos2(ex, wrect.bottom())], Stroke::new(2.0, AERO_AMBER));
            // Playhead
            let play_frac = (pos / dur.max(0.001)).clamp(0.0, 1.0);
            let px = wrect.left() + wrect.width() * play_frac;
            p.line_segment([pos2(px, wrect.top()), pos2(px, wrect.bottom())], Stroke::new(1.8, AERO_GREEN));
            p.rect_stroke(wrect, CornerRadius::same(3), Stroke::new(1.0, th.track_border), StrokeKind::Inside);

            // Compact Export ▾ dropdown menu
            ui.menu_button(RichText::new("Export ▾").size(12.0), |ui| {
                if ui.button("Export Filtered WAV").on_hover_text("Save processed 48 kHz WAV to recordings\\").clicked() {
                    export_wav = Some(true);
                    ui.close();
                }
                if ui.button("Export Raw WAV").on_hover_text("Save raw microphone 48 kHz WAV to recordings\\").clicked() {
                    export_wav = Some(false);
                    ui.close();
                }
                ui.separator();
                if ui.button("Open Recordings Folder").clicked() {
                    do_open_rec = true;
                    ui.close();
                }
            });
            if aero_button(ui, "Clear", BtnIcon::None, BtnTone::Neutral, false, 48.0).clicked() {
                do_clear = true;
            }
        });

        if reset_range {
            self.shared.set_rec_loop_range(0.0, 1.0);
        } else if range_changed {
            self.shared.set_rec_loop_range(loop_start, loop_end);
        }
        if let Some(f) = seek_to {
            self.shared.seek_rec_frac(f);
        }

        if do_open_rec {
            sys_win::open_folder(&recordings_dir());
        }

        if enable_mon {
            self.config.monitor_enabled = true;
            self.sync_monitor_live();
        }
        if do_loop {
            self.cancel_calibration();
            self.shared.cancel_noise_print_learn();
            self.shared.cancel_voiceprint_enroll();
            if self.engine.is_none() {
                self.start();
            }
            if self.engine.is_some() {
                self.shared.stop_and_loop();
            }
        }
        if do_stop {
            self.shared.stop_loop();
        }
        if let Some(r) = set_raw {
            self.shared.rec_raw.store(r, Ordering::Release);
        }
        if let Some(filtered) = export_wav {
            match self.shared.export_recording_wav(filtered, self.config.chain) {
                Ok(p) => {
                    let fname = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    self.show_notice(format!("Saved recordings\\{fname}"));
                }
                Err(e) => self.error = Some(format!("Could not export WAV: {e}")),
            }
        }
        if do_clear {
            self.shared.clear_recording();
            self.rec_wave_peaks.clear();
            self.rec_wave_dur_ms = 0;
            self.dragging_loop_handle = None;
        }
    }

    // -----------------------------------------------------------------------
    // Left panel: Overhauled Windows 7 Aero Segmented Navigation Pane
    //   [Filter Chain]  |  [Devices]  |  [Customize]
    // -----------------------------------------------------------------------
    fn left_rail_collapsed(&mut self, ui: &mut Ui) {
        let th = pal(ui);
        ui.vertical_centered(|ui| {
            if ui
                .add_sized(vec2(34.0, 24.0), egui::Button::new("»"))
                .on_hover_text("Expand sidebar")
                .clicked()
            {
                self.config.sidebar_collapsed = false;
            }
            ui.add_space(6.0);
            let order = self.config.chain.order;
            for (i, kind) in order.iter().copied().enumerate() {
                let on = self.config.chain.is_enabled(kind) && !self.config.chain.bypass;
                let sel = self.selected == kind;
                let (rect, resp) = ui.allocate_exact_size(vec2(34.0, 30.0), Sense::click());
                if resp.hovered() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                }
                if resp.clicked() {
                    self.selected = kind;
                }
                if resp.secondary_clicked() {
                    let next = !self.config.chain.is_enabled(kind);
                    *self.config.chain.enabled_mut(kind) = next;
                    if kind == ModuleKind::DeEsser && !next {
                        self.config.chain.deesser.audition = false;
                    }
                    if kind == ModuleKind::Eq && !next {
                        self.config.chain.eq.solo = None;
                    }
                }
                let resp = resp.on_hover_text(format!("{}: {} (click to select · right-click to toggle)", i + 1, kind.label()));
                let p = ui.painter();
                if sel {
                    paint_vgrad(p, rect, th.row_sel_t1, th.row_sel_b2);
                    p.rect_stroke(rect, CornerRadius::same(4), Stroke::new(1.1, th.accent), StrokeKind::Inside);
                } else if resp.hovered() {
                    paint_vgrad(p, rect, th.row_hover_t, th.row_hover_b);
                    p.rect_stroke(rect, CornerRadius::same(4), Stroke::new(1.0, th.row_hover_border), StrokeKind::Inside);
                } else {
                    p.rect(rect, CornerRadius::same(4), if on { th.row_bg } else { th.row_off_bg }, Stroke::new(1.0, th.row_border), StrokeKind::Inside);
                }
                let col = if on { if sel { th.text_sel } else { th.heading } } else { th.text_dim };
                p.text(pos2(rect.center().x, rect.center().y - 4.0), Align2::CENTER_CENTER, format!("{}", i + 1), FontId::proportional(11.0), col);
                p.circle_filled(pos2(rect.center().x, rect.bottom() - 6.0), 2.5, if on { AERO_GREEN } else { th.text_dim });
                ui.add_space(3.0);
            }
            ui.add_space(8.0);
            for (tab, short, tip) in [
                (SidebarTab::Devices, "IO", "Open Devices & Routing tab"),
                (SidebarTab::Customize, "UI", "Open Customize & Hotkeys tab"),
            ] {
                if ui.add_sized(vec2(34.0, 24.0), egui::Button::new(short)).on_hover_text(tip).clicked() {
                    self.sidebar_tab = tab;
                    self.config.sidebar_collapsed = false;
                }
                ui.add_space(2.0);
            }
        });
    }

    fn left_panel(&mut self, ui: &mut Ui) {
        let th = pal(ui);
        let upd_snap = self.updater.snapshot();
        let has_upd = matches!(upd_snap, UpdateState::Available(_) | UpdateState::Ready { .. });

        // Windows 7 Aero Segmented Tab Strip + Collapse button pinned cleanly at top of sidebar
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 3.0;
            let collapse_w = 24.0;
            let tab_w = ((ui.available_width() - collapse_w - 9.0) / 3.0).max(66.0);
            let tabs = [
                (SidebarTab::Chain, "Filter Chain", false),
                (SidebarTab::Devices, "Devices", false),
                (SidebarTab::Customize, "Customize", has_upd),
            ];
            for (tab, label, dot) in tabs {
                let active = self.sidebar_tab == tab;
                let (rect, resp) = ui.allocate_exact_size(vec2(tab_w, 27.0), Sense::click());
                if resp.hovered() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                }
                if resp.clicked() {
                    self.sidebar_tab = tab;
                }
                let p = ui.painter();
                if active {
                    let mid = rect.center().y;
                    paint_vgrad(p, Rect::from_min_max(rect.min, pos2(rect.right(), mid)), th.row_sel_t1, th.row_sel_t2);
                    paint_vgrad(p, Rect::from_min_max(pos2(rect.left(), mid), rect.max), th.row_sel_b1, th.row_sel_b2);
                    p.rect_stroke(rect, CornerRadius::same(4), Stroke::new(1.1, th.accent), StrokeKind::Inside);
                    p.rect_stroke(rect.shrink(1.0), CornerRadius::same(3), Stroke::new(1.0, th.row_sel_sheen), StrokeKind::Inside);
                } else if resp.hovered() {
                    paint_vgrad(p, rect, th.row_hover_t, th.row_hover_b);
                    p.rect_stroke(rect, CornerRadius::same(4), Stroke::new(1.0, th.row_hover_border), StrokeKind::Inside);
                } else {
                    paint_vgrad(p, rect, th.acc_top, th.acc_bot);
                    p.rect_stroke(rect, CornerRadius::same(4), Stroke::new(1.0, th.border), StrokeKind::Inside);
                }
                let col = if active { th.text_sel } else { th.heading };
                p.text(rect.center(), Align2::CENTER_CENTER, label, FontId::proportional(11.0), col);
                if dot {
                    p.circle_filled(pos2(rect.right() - 7.0, rect.top() + 7.0), 3.2, AERO_GREEN);
                }
            }
            if ui
                .add_sized(vec2(collapse_w, 27.0), egui::Button::new("«"))
                .on_hover_text("Collapse sidebar to slim stage rail")
                .clicked()
            {
                self.config.sidebar_collapsed = true;
            }
        });
        ui.add_space(6.0);

        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            let compact = self.config.ui_density == UiDensity::Compact;
            ui.spacing_mut().slider_width = if compact { 96.0 } else { 114.0 };
            match self.sidebar_tab {
                SidebarTab::Chain => {
                    // Compact active device route pill with 1-click jump to Devices tab
                    let in_name = self
                        .resolved_input_entry()
                        .map(|d| d.name.clone())
                        .unwrap_or_else(|| "System default".into());
                    let out_name = self
                        .resolved_output_entry()
                        .map(|d| d.name.clone())
                        .unwrap_or_else(|| "System default".into());
                    win7_card(ui, |ui| {
                        ui.set_width((ui.available_width() - 4.0).max(160.0));
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Active Route").color(th.heading).strong().size(11.5));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.small_button("Change…").clicked() {
                                    self.sidebar_tab = SidebarTab::Devices;
                                }
                            });
                        });
                        ui.label(RichText::new(format!("In: {in_name}")).color(th.text).size(11.0));
                        ui.label(RichText::new(format!("Out: {out_name}")).color(th.text_muted).size(11.0));
                    });

                    ui.add_space(7.0);
                    win7_section(ui, "7-Stage Filter Chain");
                    ui.label(RichText::new("Drag ≡ rows to reorder · keys 1–7 jump").color(th.text_muted).size(11.0));
                    ui.add_space(3.0);
                    self.chain_list(ui);

                    ui.add_space(8.0);
                    win7_section(ui, "Save & Share Preset");
                    win7_card(ui, |ui| {
                        ui.set_width((ui.available_width() - 4.0).max(160.0));
                        self.presets_sidebar_ui(ui);
                    });
                }
                SidebarTab::Devices => {
                    let mut restart = false;
                    let prev_in_dev = self.config.input_device.clone();

                    win7_section(ui, "Microphone Input");
                    win7_card(ui, |ui| {
                        ui.set_width((ui.available_width() - 4.0).max(160.0));
                        ui.label(RichText::new("Physical microphone:").color(th.text_muted).size(11.5));
                        restart |= device_combo(ui, "in_dev", &mut self.config.input_device, &self.inputs);
                        let channels = self
                            .resolved_input_entry()
                            .map(|d| d.channels)
                            .unwrap_or(0);
                        if channels > 1 {
                            ui.add_space(3.0);
                            let before = self.config.input_channel;
                            let text = match self.config.input_channel {
                                None => "Mix all channels".to_string(),
                                Some(c) => format!("Channel {}", c + 1),
                            };
                            egui::ComboBox::from_id_salt("in_ch").selected_text(text).width((ui.available_width() - 4.0).max(120.0)).show_ui(ui, |ui| {
                                ui.selectable_value(&mut self.config.input_channel, None, "Mix all channels");
                                for c in 0..channels {
                                    ui.selectable_value(&mut self.config.input_channel, Some(c), format!("Channel {}", c + 1));
                                }
                            });
                            restart |= before != self.config.input_channel;
                        }

                        // Windows Mic Volume Lock (Anti-AGC Guard — off-thread WASAPI worker)
                        ui.add_space(5.0);
                        let live_vol = self.vol_worker.live_pct();
                        let vol_blocks = self.vol_worker.blocked_count();
                        let prev = self.config.mic_vol_lock_enabled;
                        aero_toggle_switch(
                            ui,
                            &mut self.config.mic_vol_lock_enabled,
                            "Lock Win mic vol (Anti-AGC)",
                            false,
                            Some("Prevents Discord, Steam, Chrome, or Zoom from silently moving your Windows microphone volume slider."),
                        );
                        if self.config.mic_vol_lock_enabled && !prev {
                            if let Some(cur) = live_vol {
                                self.config.mic_vol_lock_pct = cur.clamp(1.0, 100.0);
                            }
                            self.vol_worker.reset_blocks();
                            let active_in = self.active_input_id().map(str::to_owned);
                            self.vol_worker.sync(
                                active_in.as_deref(),
                                true,
                                self.config.mic_vol_lock_pct,
                                true,
                            );
                        }
                        if self.config.mic_vol_lock_enabled {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("Lock at:").color(th.text_muted).size(11.5));
                                let r = ui.add(egui::Slider::new(&mut self.config.mic_vol_lock_pct, 1.0..=100.0).suffix("%").max_decimals(0));
                                if r.changed() {
                                    let active_in = self.active_input_id().map(str::to_owned);
                                    self.vol_worker.sync(
                                        active_in.as_deref(),
                                        true,
                                        self.config.mic_vol_lock_pct,
                                        true,
                                    );
                                }
                            });
                            let note = if vol_blocks > 0 {
                                format!("Active · blocked {vol_blocks} external AGC change(s)")
                            } else if let Some(p) = live_vol {
                                format!("Locked · Windows mic currently at {p:.0}%")
                            } else {
                                "Locked · watching Windows mic endpoint".to_string()
                            };
                            ui.label(RichText::new(note).color(th.ok_text).size(10.5));
                        } else if let Some(p) = live_vol {
                            ui.label(RichText::new(format!("Windows mic level: {p:.0}%")).color(th.text_muted).size(10.5));
                        }
                        ui.checkbox(&mut self.config.sync_windows_mic_mute, "Sync Windows mic mute (hardware LED)")
                            .on_hover_text("Mirrors Mic Filter's mute state bidirectionally with the Windows capture endpoint mute (works with USB/headset mute LEDs).");

                        ui.add_space(4.0);
                        let prev_raw = self.config.raw_capture;
                        aero_toggle_switch(
                            ui,
                            &mut self.config.raw_capture,
                            "RAW Capture (Bypass OEM/Windows Mic APOs)",
                            false,
                            Some("Opens the microphone via native WASAPI RAW mode (AUDCLNT_STREAMOPTIONS_RAW) to bypass hidden Windows, Realtek, Nahimic, or OEM audio enhancements and AGC."),
                        );
                        if self.config.raw_capture != prev_raw {
                            restart = true;
                        }
                        if let Some(ref eng) = self.engine {
                            if eng.input_raw_active {
                                ui.label(
                                    RichText::new("✓ Active: WASAPI RAW capture (OEM/Windows APOs bypassed)")
                                        .color(th.ok_text)
                                        .size(10.5),
                                );
                            } else if self.config.raw_capture {
                                ui.label(
                                    RichText::new("Fallback: driver declined RAW mode (using standard capture)")
                                        .color(th.warn_text)
                                        .size(10.5),
                                );
                            }
                        }

                        ui.add_space(4.0);
                        ui.label(RichText::new("Failover mic (if unplugged):").color(th.text_muted).size(11.0));
                        let prev_fail = self.config.failover_input_device.clone();
                        device_combo_optional(ui, "failover_in_dev", &mut self.config.failover_input_device, &self.inputs, "None (disabled)");
                        if self.config.failover_input_device != prev_fail {
                            self.sync_device_names();
                        }
                        if self.engine.as_ref().is_some_and(|e| e.using_failover_input) {
                            ui.label(RichText::new("⚠ Using Failover Mic right now").color(th.warn_text).strong().size(10.5));
                        }
                    });

                    ui.add_space(7.0);
                    win7_section(ui, "Output & Monitor");
                    win7_card(ui, |ui| {
                        ui.set_width((ui.available_width() - 4.0).max(160.0));
                        ui.label(RichText::new("Target output (VB-Cable / speakers):").color(th.text_muted).size(11.5));
                        restart |= device_combo(ui, "out_dev", &mut self.config.output_device, &self.outputs);

                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Screen-share isolation:").color(th.text_muted).size(11.0))
                                .on_hover_text(
                                    "Prevents Discord Whole-Screen Share (Windows 11 Process Loopback) from echoing your mic output.\n\
                                     • Auto: uses OBS-safe Shared Isolated mode when Windows ducking is 'Do nothing', else Exclusive on Virtual Cables.\n\
                                     • Shared Isolated: coexists with OBS & soundboards on VB-Cable and isolates Monitor too.\n\
                                     • Exclusive: locks VB-Cable directly (zero Windows ducking, blocks sharing VB-Cable).\n\
                                     • Off: standard shared output.",
                                );
                            let prev_iso = self.config.screen_share_isolation;
                            egui::ComboBox::from_id_salt("screen_share_iso")
                                .width((ui.available_width() - 6.0).max(120.0))
                                .selected_text(self.config.screen_share_isolation.label())
                                .show_ui(ui, |ui| {
                                    for &mode in ScreenShareIsolation::ALL {
                                        ui.selectable_value(&mut self.config.screen_share_isolation, mode, mode.label());
                                    }
                                });
                            if self.config.screen_share_isolation != prev_iso {
                                restart = true;
                            }
                        });
                        if let Some(ref eng) = self.engine {
                            match eng.output_isolation {
                                ActiveIsolation::SharedCommunications => {
                                    if eng.windows_ducking_disabled {
                                        ui.label(
                                            RichText::new("Active: Shared Isolated (hidden from screen share · OBS-safe)")
                                                .color(th.ok_text)
                                                .size(10.5),
                                        );
                                    } else {
                                        ui.label(
                                            RichText::new("Active: Shared Isolated (Windows ducking enabled)")
                                                .color(th.warn_text)
                                                .size(10.5),
                                        );
                                        if aero_button(ui, "Disable Windows Ducking (OBS-Safe)", BtnIcon::Shield, BtnTone::Amber, false, (ui.available_width() - 4.0).max(160.0))
                                            .on_hover_text("Sets Windows Sound → Communications to 'Do nothing' so Discord/OBS stay OBS-safe with zero volume ducking.")
                                            .clicked()
                                        {
                                            match sys_win::set_windows_ducking_disabled() {
                                                Ok(()) => {
                                                    self.show_notice("Disabled Windows communications ducking (OBS-safe).");
                                                    restart = true;
                                                }
                                                Err(e) => self.error = Some(e),
                                            }
                                        }
                                    }
                                }
                                ActiveIsolation::Exclusive => {
                                    ui.label(
                                        RichText::new("Active: WASAPI Exclusive on Virtual Cable (hidden from screen share)")
                                            .color(th.ok_text)
                                            .size(10.5),
                                    );
                                    if !eng.windows_ducking_disabled
                                        && self.config.screen_share_isolation == ScreenShareIsolation::Auto
                                        && aero_button(ui, "Disable Windows Ducking (OBS-Safe)", BtnIcon::Shield, BtnTone::Blue, false, (ui.available_width() - 4.0).max(160.0))
                                            .on_hover_text("Switches Auto isolation from Exclusive to OBS-safe Shared Isolated mode by setting Windows Communications to 'Do nothing'.")
                                            .clicked()
                                    {
                                        match sys_win::set_windows_ducking_disabled() {
                                            Ok(()) => {
                                                self.show_notice("Disabled Windows ducking — switching to OBS-safe Shared Isolated.");
                                                restart = true;
                                            }
                                            Err(e) => self.error = Some(e),
                                        }
                                    }
                                }
                                ActiveIsolation::None => {
                                    if let Some(ref note) = eng.output_isolation_note {
                                        ui.label(RichText::new(note).color(th.warn_text).size(10.5));
                                    }
                                }
                            }
                        }

                        ui.add_space(5.0);
                        let before = self.config.monitor_enabled;
                        aero_toggle_switch(
                            ui,
                            &mut self.config.monitor_enabled,
                            "Monitor (headphones)",
                            false,
                            Some("Listen to your processed microphone audio on a separate headphone device without interrupting your main output."),
                        );
                        if before != self.config.monitor_enabled {
                            self.sync_monitor_live();
                        }
                        let mon_changed = device_combo(ui, "mon_dev", &mut self.config.monitor_device, &self.outputs);
                        if mon_changed {
                            self.sync_device_names();
                            if self.config.monitor_enabled {
                                self.sync_monitor_live();
                            }
                        }
                        if self.config.monitor_enabled {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("Volume:").color(th.text_muted).size(11.5));
                                let r = ui.add(egui::Slider::new(&mut self.config.monitor_volume_db, -40.0..=12.0).suffix(" dB").max_decimals(1));
                                if r.double_clicked() {
                                    self.config.monitor_volume_db = 0.0;
                                }
                            });
                        }

                        // Dual-Output Routing (Item 10 — Simultaneous Discord / OBS Split)
                        ui.add_space(6.0);
                        ui.separator();
                        ui.add_space(4.0);
                        let prev_sec_on = self.config.secondary_output_enabled;
                        aero_toggle_switch(
                            ui,
                            &mut self.config.secondary_output_enabled,
                            "Secondary Output (Discord / OBS Split)",
                            false,
                            Some("Send a simultaneous second processed feed to another virtual cable (e.g. heavily processed for Discord + light denoised tap for OBS recording)."),
                        );
                        let mut sync_sec = prev_sec_on != self.config.secondary_output_enabled;
                        if self.config.secondary_output_enabled {
                            let sec_dev_changed = device_combo(ui, "sec_out_dev", &mut self.config.secondary_output_device, &self.outputs);
                            sync_sec |= sec_dev_changed;
                            ui.add_space(3.0);
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("Tap:").color(th.text_muted).size(11.0));
                                let prev_tap = self.config.secondary_output_tap;
                                egui::ComboBox::from_id_salt("sec_out_tap")
                                    .selected_text(self.config.secondary_output_tap.label())
                                    .width((ui.available_width() - 6.0).max(120.0))
                                    .show_ui(ui, |ui| {
                                        for tap in SecondaryTap::ALL {
                                            ui.selectable_value(&mut self.config.secondary_output_tap, tap, tap.label());
                                        }
                                    });
                                if self.config.secondary_output_tap != prev_tap {
                                    sync_sec = true;
                                }
                            });
                            if let Some(info) = self.engine.as_ref().and_then(|e| e.secondary_info.as_deref()) {
                                ui.label(RichText::new(format!("Active: {info}")).color(th.ok_text).size(10.5));
                            }
                        }
                        if sync_sec {
                            self.sync_secondary_live();
                        }
                    });

                    ui.add_space(7.0);
                    win7_section(ui, "Engine & Tools");
                    win7_card(ui, |ui| {
                        ui.set_width((ui.available_width() - 4.0).max(160.0));
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Buffer:").color(th.text_muted));
                            let r = ui
                                .add(egui::Slider::new(&mut self.config.buffer_ms, 10.0..=200.0).suffix(" ms").max_decimals(0))
                                .on_hover_text("Extra latency used to absorb timing jitter. Double-click to reset (30 ms).");
                            if r.double_clicked() {
                                self.config.buffer_ms = 30.0;
                            }
                        });
                        ui.add_space(3.0);
                        let prev_ll = self.config.low_latency_shared;
                        aero_toggle_switch(
                            ui,
                            &mut self.config.low_latency_shared,
                            "Low-Latency Shared Mode (IAudioClient3)",
                            false,
                            Some("Negotiates the minimum hardware-aligned Windows shared audio engine period (typically 2.7–5.3 ms instead of 10 ms) without locking devices in Exclusive mode."),
                        );
                        if self.config.low_latency_shared != prev_ll {
                            restart = true;
                        }
                        if let Some(ref eng) = self.engine {
                            if eng.input_low_latency_active || eng.output_low_latency_active {
                                let period_txt = self
                                    .format_ll_periods(eng)
                                    .unwrap_or_else(|| "low-latency period".into());
                                ui.label(
                                    RichText::new(format!("✓ Active: {period_txt}"))
                                        .color(th.ok_text)
                                        .size(10.5),
                                );
                            } else if self.config.low_latency_shared {
                                ui.label(
                                    RichText::new("Fallback: driver kept default 10 ms shared period")
                                        .color(th.warn_text)
                                        .size(10.5),
                                );
                            }
                        }
                        ui.add_space(2.0);
                        ui.horizontal(|ui| {
                            ui.checkbox(&mut self.config.auto_start, "Auto-start");
                            ui.checkbox(&mut self.config.auto_reconnect, "Auto-reconnect");
                        });
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            if aero_button(ui, "Refresh", BtnIcon::Refresh, BtnTone::Neutral, false, 72.0)
                                .on_hover_text("Rescan audio devices")
                                .clicked()
                            {
                                self.refresh_devices_and_follow_defaults(false);
                            }
                            if aero_button(ui, "Restart", BtnIcon::Refresh, BtnTone::Amber, false, 72.0)
                                .on_hover_text("Rebuild WASAPI input/output streams cleanly without quitting")
                                .clicked()
                            {
                                self.restart_engine_now();
                            }
                            if aero_button(ui, "Wizard", BtnIcon::Wand, BtnTone::Blue, false, 72.0)
                                .on_hover_text("Guided Discord / OBS virtual cable routing setup")
                                .clicked()
                            {
                                self.refresh_devices_and_follow_defaults(false);
                                self.wizard_mic = self.config.input_device.clone();
                                self.wizard_mon = self.config.monitor_device.clone();
                                self.show_wizard = true;
                            }
                        });
                        ui.add_space(4.0);
                        let diag_w = (ui.available_width() - 4.0).max(180.0);
                        if aero_button(ui, "Run 1-Click Audio Diagnostics", BtnIcon::Shield, BtnTone::Green, false, diag_w)
                            .on_hover_text("Check 48 kHz sample rates, Windows mic/VB-Cable mute & volume, and running app conflicts")
                            .clicked()
                        {
                            self.run_diagnostics();
                            self.show_diagnostics = true;
                        }
                    });

                    ui.add_space(7.0);
                    win7_section(ui, "Auto-Profiles (Per-Mic & Per-App)");
                    win7_card(ui, |ui| {
                        ui.set_width((ui.available_width() - 4.0).max(160.0));
                        self.auto_profiles_ui(ui);
                    });

                    if restart {
                        self.sync_device_names();
                        self.diag_report = None;
                        if prev_in_dev != self.config.input_device {
                            self.clear_clip_warning();
                            self.vol_worker.reset_blocks();
                            self.vol_worker.sync(
                                self.config.input_device.as_deref(),
                                self.config.mic_vol_lock_enabled,
                                self.config.mic_vol_lock_pct,
                                true,
                            );
                        }
                        self.restart_if_running();
                    }
                }
                SidebarTab::Customize => {
                    win7_section(ui, "Aero Glass & Studio Customization");
                    win7_card(ui, |ui| {
                        ui.set_width((ui.available_width() - 4.0).max(160.0));
                        self.window_glass_ui(ui);
                    });

                    ui.add_space(7.0);
                    win7_section(ui, "Tray, Startup, OSD & Hotkeys");
                    win7_card(ui, |ui| {
                        ui.set_width((ui.available_width() - 4.0).max(160.0));
                        self.tray_hotkeys_ui(ui);
                    });

                    ui.add_space(7.0);
                    win7_section(ui, "External Control (Stream Deck / CLI)");
                    win7_card(ui, |ui| {
                        ui.set_width((ui.available_width() - 4.0).max(160.0));
                        self.external_api_ui(ui);
                    });

                    ui.add_space(7.0);
                    win7_section(ui, "Updates");
                    win7_card(ui, |ui| {
                        ui.set_width((ui.available_width() - 4.0).max(160.0));
                        self.updates_sidebar_ui(ui);
                    });

                    ui.add_space(7.0);
                    win7_section(ui, "Backup & Data Folder");
                    win7_card(ui, |ui| {
                        ui.set_width((ui.available_width() - 4.0).max(160.0));
                        self.backup_reset_ui(ui);
                    });
                }
            }
            ui.add_space(4.0);
        });
    }

    fn module_badge(&self, kind: ModuleKind) -> Option<String> {
        if !self.config.chain.is_enabled(kind) || self.config.chain.bypass {
            return None;
        }
        let c = &self.config.chain;
        match kind {
            ModuleKind::NoiseSuppression => Some(c.noise.engine.short_badge().into()),
            ModuleKind::HighPass => {
                if c.highpass.deplosive_enabled && self.engine.is_some() && self.meters.deplosive > 0.4 {
                    Some(format!("-{:.0}dB", self.meters.deplosive))
                } else if c.highpass.deplosive_enabled {
                    Some("DePop".into())
                } else {
                    match c.highpass.hum_filter {
                        HumFilter::Hz60 => Some("60Hz".into()),
                        HumFilter::Hz50 => Some("50Hz".into()),
                        HumFilter::Off => Some(format!("{:.0}Hz", c.highpass.freq)),
                    }
                }
            }
            ModuleKind::Expander => {
                if self.engine.is_some() && self.meters.expander > 0.3 {
                    Some(format!("-{:.0}dB", self.meters.expander))
                } else {
                    None
                }
            }
            ModuleKind::DeEsser => {
                if c.deesser.audition {
                    Some("SOLO".into())
                } else if self.engine.is_some() && self.meters.deesser > 0.3 {
                    Some(format!("-{:.0}dB", self.meters.deesser))
                } else if c.deesser.debreath_enabled && self.engine.is_some() && self.meters.debreath > 0.3 {
                    Some(format!("Br-{:.0}", self.meters.debreath))
                } else if c.deesser.debreath_enabled {
                    Some("DeBr".into())
                } else {
                    None
                }
            }
            ModuleKind::Eq => {
                if let Some(b) = c.eq.solo {
                    Some(format!("S{}", b + 1))
                } else if c.voice_fx.enabled && c.voice_fx.mode != VoiceFxMode::Off {
                    Some("FX".into())
                } else {
                    let clr = c.eq.clarity_enabled && c.eq.clarity > 0.01;
                    let wrm = c.eq.warmth_enabled && c.eq.warmth > 0.01;
                    let sub = c.eq.sub_bass_enabled && c.eq.sub_bass > 0.01;
                    let dyn_on = c
                        .eq
                        .bands
                        .iter()
                        .any(|b| b.enabled && band_uses_gain(b.kind) && b.dyn_range_db.abs() > 0.05);
                    match (clr, wrm || sub, dyn_on) {
                        (true, true, _) => Some("Clr+W".into()),
                        (true, false, _) => Some("Clear".into()),
                        (false, true, _) => Some(if sub && !wrm { "Bass".into() } else { "Warm".into() }),
                        (false, false, true) => Some("Dyn".into()),
                        (false, false, false) => None,
                    }
                }
            }
            ModuleKind::Compressor => {
                let lev = self.shared.leveler_db.load();
                if c.compressor.leveler_enabled && self.engine.is_some() && lev.abs() > 0.2 {
                    Some(format!("{lev:+.1}dB"))
                } else if self.engine.is_some() && self.meters.compressor > 0.3 {
                    Some(format!("-{:.0}dB", self.meters.compressor))
                } else if c.compressor.multiband_enabled {
                    Some("MB3".into())
                } else if c.compressor.leveler_enabled {
                    Some("Lev".into())
                } else {
                    None
                }
            }
            ModuleKind::Limiter => {
                if self.engine.is_some() && self.meters.limiter > 0.2 {
                    Some(format!("-{:.1}dB", self.meters.limiter))
                } else if c.limiter.soft_clip_enabled {
                    Some("Clip".into())
                } else {
                    None
                }
            }
        }
    }

    fn chain_list(&mut self, ui: &mut Ui) {
        let th = pal(ui);
        let order = self.config.chain.order;
        let row_h = 32.0;
        let width = (ui.available_width() - 4.0).max(160.0);
        let mut rects = Vec::with_capacity(order.len());

        for (i, kind) in order.iter().copied().enumerate() {
            let (rect, _) = ui.allocate_exact_size(vec2(width, row_h), Sense::hover());
            rects.push(rect);

            let toggle_rect = Rect::from_center_size(pos2(rect.right() - 24.0, rect.center().y), vec2(32.0, 16.0));
            let row_drag_rect = Rect::from_min_max(rect.min, pos2(rect.right() - 46.0, rect.bottom()));
            let resp = ui.interact(row_drag_rect, ui.scope_id().with(("chain_row", kind)), Sense::click_and_drag());
            let tresp = ui.interact(toggle_rect, ui.scope_id().with(("chain_toggle", kind)), Sense::click());
            if tresp.clicked() {
                let on = !self.config.chain.is_enabled(kind);
                *self.config.chain.enabled_mut(kind) = on;
                if kind == ModuleKind::DeEsser && !on {
                    self.config.chain.deesser.audition = false;
                }
                if kind == ModuleKind::Eq && !on {
                    self.config.chain.eq.solo = None;
                }
            }
            if resp.clicked() {
                self.selected = kind;
            }
            if resp.drag_started() {
                self.dragging = Some(i);
                self.selected = kind;
            }
            if tresp.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            } else if resp.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
            }

            let enabled = self.config.chain.is_enabled(kind);
            let selected = self.selected == kind;
            let being_dragged = self.dragging == Some(i);
            let p = ui.painter();

            if selected || being_dragged {
                let mid = rect.center().y;
                paint_vgrad(p, Rect::from_min_max(rect.min, pos2(rect.right(), mid)), th.row_sel_t1, th.row_sel_t2);
                paint_vgrad(p, Rect::from_min_max(pos2(rect.left(), mid), rect.max), th.row_sel_b1, th.row_sel_b2);
                p.rect_stroke(rect, CornerRadius::same(4), Stroke::new(1.0, th.row_sel_border), StrokeKind::Inside);
                p.rect_stroke(rect.shrink(1.0), CornerRadius::same(3), Stroke::new(1.0, th.row_sel_sheen), StrokeKind::Inside);
            } else if resp.hovered() {
                paint_vgrad(p, rect, th.row_hover_t, th.row_hover_b);
                p.rect_stroke(rect, CornerRadius::same(4), Stroke::new(1.0, th.row_hover_border), StrokeKind::Inside);
            } else {
                p.rect(rect, CornerRadius::same(4), th.row_bg, Stroke::new(1.0, th.row_border), StrokeKind::Inside);
            }

            let hx = rect.left() + 8.0;
            for k in -1..=1 {
                let y = rect.center().y + k as f32 * 3.5;
                p.line_segment([pos2(hx, y), pos2(hx + 8.0, y)], Stroke::new(1.0, th.grip_a));
                p.line_segment([pos2(hx, y + 1.0), pos2(hx + 8.0, y + 1.0)], Stroke::new(1.0, th.grip_b));
            }

            // Crisp 1-7 shortcut keycap badge
            let krect = Rect::from_center_size(pos2(rect.left() + 26.5, rect.center().y), vec2(15.0, 15.0));
            p.rect(krect, CornerRadius::same(3), th.pill_bg, Stroke::new(1.0, th.pill_border), StrokeKind::Inside);
            p.text(
                krect.center(),
                Align2::CENTER_CENTER,
                format!("{}", i + 1),
                FontId::proportional(9.5),
                if selected { th.accent } else { th.text_muted },
            );

            let color = if enabled && !self.config.chain.bypass {
                if selected { th.text_sel } else { th.text }
            } else if selected {
                th.text_muted
            } else {
                th.text_dim
            };
            p.text(pos2(rect.left() + 39.0, rect.center().y), Align2::LEFT_CENTER, kind.label(), FontId::proportional(11.5), color);

            // Compact live status badge + activity LED
            let mut right_x = rect.right() - 48.0;
            let activity = self.module_activity(kind);
            if enabled && activity > 0.04 {
                let led = if matches!(kind, ModuleKind::NoiseSuppression) { AERO_GREEN } else { AERO_AMBER };
                p.circle_filled(pos2(right_x, rect.center().y), 3.4, led.gamma_multiply(activity.clamp(0.35, 1.0)));
                p.circle_filled(pos2(right_x - 1.0, rect.center().y - 1.0), 1.1, Color32::from_rgba_unmultiplied(255, 255, 255, 180));
                right_x -= 9.0;
            }
            if let Some(tag) = self.module_badge(kind) {
                let tg = p.layout_no_wrap(tag.clone(), FontId::monospace(9.2), th.text_muted);
                let tw = tg.size().x + 8.0;
                let trect = Rect::from_min_size(pos2(right_x - tw, rect.center().y - 7.5), vec2(tw, 15.0));
                if trect.left() > rect.left() + 148.0 {
                    p.rect(trect, CornerRadius::same(7), th.pill_bg, Stroke::new(1.0, th.pill_border), StrokeKind::Inside);
                    p.text(trect.center(), Align2::CENTER_CENTER, tag, FontId::monospace(9.2), th.accent);
                }
            }

            aero_toggle_paint(p, toggle_rect, enabled, tresp.hovered(), th.dark);
            ui.add_space(2.5);
        }

        if let Some(from) = self.dragging {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
            if let Some(pos) = ui.ctx().pointer_interact_pos() {
                let ins = rects.iter().filter(|r| r.center().y < pos.y).count();
                let y = if ins == 0 { rects[0].top() - 2.0 } else { rects[ins - 1].bottom() + 2.0 };
                if ins != from && ins != from + 1 {
                    ui.painter().line_segment([pos2(rects[0].left(), y), pos2(rects[0].right(), y)], Stroke::new(2.0, th.accent));
                }
                if ui.input(|i| i.pointer.any_released()) {
                    let mut v: Vec<ModuleKind> = order.to_vec();
                    let item = v.remove(from);
                    let to = if ins > from { ins - 1 } else { ins };
                    v.insert(to.min(v.len()), item);
                    self.config.chain.order.copy_from_slice(&v);
                    self.dragging = None;
                }
            }
            if !ui.input(|i| i.pointer.any_down()) {
                self.dragging = None;
            }
        }
    }

    fn module_activity(&self, kind: ModuleKind) -> f32 {
        match kind {
            ModuleKind::NoiseSuppression => self.meters.vad,
            ModuleKind::HighPass => (self.meters.deplosive / 14.0).clamp(0.0, 1.0),
            ModuleKind::Expander => (self.meters.expander / self.config.chain.expander.range_db.max(1.0)).clamp(0.0, 1.0),
            ModuleKind::DeEsser => (self.meters.deesser / self.config.chain.deesser.max_reduction_db.max(1.0))
                .max(self.meters.debreath / 14.0)
                .clamp(0.0, 1.0),
            ModuleKind::Compressor => (self.meters.compressor / 18.0).clamp(0.0, 1.0),
            ModuleKind::Limiter => (self.meters.limiter / 12.0).clamp(0.0, 1.0),
            ModuleKind::Eq => 0.0,
        }
    }

    fn presets_sidebar_ui(&mut self, ui: &mut Ui) {
        let th = pal(ui);
        ui.checkbox(&mut self.config.lock_calibration_on_preset, "Lock calibration on preset load")
            .on_hover_text("Preserves your Input Gain, Power-Hum & Whine Notches, and Spectral Noise-Print whenever loading presets or share codes.");
        ui.add_space(3.0);
        ui.horizontal(|ui| {
            let edit_w = (ui.available_width() - 96.0).clamp(108.0, 165.0);
            ui.add(egui::TextEdit::singleline(&mut self.preset_name).hint_text("Save current chain as…").desired_width(edit_w));
            if ui.add_enabled(!self.preset_name.trim().is_empty(), egui::Button::new("Save")).clicked() {
                match save_preset(&self.preset_name, &self.config.chain) {
                    Ok(name) => {
                        self.rebuild_presets_cache();
                        self.preset_sel = name.clone();
                        self.preset_base_chain = Some(Self::norm_undo_snap(self.config.chain));
                        self.preset_name.clear();
                        self.show_notice(format!("Saved preset \"{name}\"."));
                    }
                    Err(e) => self.error = Some(format!("Could not save preset: {e}")),
                }
            }
            let can_del = self.presets.iter().any(|p| p == &self.preset_sel);
            if ui.add_enabled(can_del, egui::Button::new("Del")).on_hover_text("Delete currently selected saved preset").clicked() {
                if let Err(e) = delete_preset(&self.preset_sel) {
                    self.error = Some(format!("Could not delete preset: {e}"));
                }
                self.preset_sel.clear();
                self.preset_base_chain = None;
                self.renaming_preset = None;
                self.rebuild_presets_cache();
            }
        });
        let is_saved_sel = self.presets.iter().any(|p| p == &self.preset_sel);
        if is_saved_sel {
            ui.add_space(3.0);
            if let Some((old_name, mut draft)) = self.renaming_preset.take() {
                let mut keep_editing = true;
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut draft).desired_width((ui.available_width() - 96.0).max(90.0)));
                    if ui.small_button("OK").clicked() {
                        match rename_preset(&old_name, &draft) {
                            Ok(clean) => {
                                self.rebuild_presets_cache();
                                self.preset_sel = clean.clone();
                                for p in &mut self.config.device_profiles {
                                    if p.preset_name.eq_ignore_ascii_case(&old_name) {
                                        p.preset_name = clean.clone();
                                    }
                                }
                                for r in &mut self.config.app_profile_rules {
                                    if r.preset_name.eq_ignore_ascii_case(&old_name) {
                                        r.preset_name = clean.clone();
                                    }
                                }
                                self.show_notice(format!("Renamed preset to \"{clean}\"."));
                            }
                            Err(e) => self.error = Some(e),
                        }
                        keep_editing = false;
                    }
                    if ui.small_button("Cancel").clicked() {
                        keep_editing = false;
                    }
                });
                if keep_editing {
                    self.renaming_preset = Some((old_name, draft));
                }
            } else {
                ui.horizontal(|ui| {
                    let dirty = self.is_preset_modified();
                    if ui
                        .small_button(if dirty { "Update*" } else { "Update" })
                        .on_hover_text(format!("Overwrite saved preset \"{}\" with current chain", self.preset_sel))
                        .clicked()
                    {
                        match save_preset(&self.preset_sel, &self.config.chain) {
                            Ok(name) => {
                                self.preset_base_chain = Some(Self::norm_undo_snap(self.config.chain));
                                self.show_notice(format!("Updated preset \"{name}\"."));
                            }
                            Err(e) => self.error = Some(format!("Could not update preset: {e}")),
                        }
                    }
                    if ui
                        .small_button("Rename")
                        .on_hover_text("Rename currently selected saved preset")
                        .clicked()
                    {
                        self.renaming_preset = Some((self.preset_sel.clone(), self.preset_sel.clone()));
                    }
                    if dirty {
                        ui.label(RichText::new("Modified").color(th.warn_text).size(10.5));
                    }
                });
            }
        }
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            if aero_button(ui, "Copy Share Code", BtnIcon::None, BtnTone::Neutral, false, 120.0)
                .on_hover_text("Copy your current filter chain as a compact MICFILTER1:... string to paste in Discord or chat")
                .clicked()
            {
                match encode_shareable_preset(&self.config.chain)
                    .and_then(|code| sys_win::clipboard_set_text(&code))
                {
                    Ok(()) => self.show_notice("Copied preset share code to clipboard!"),
                    Err(e) => self.error = Some(e),
                }
            }
            if aero_button(ui, "Paste Share Code", BtnIcon::None, BtnTone::Blue, false, 120.0)
                .on_hover_text("Load a MICFILTER1:... preset string from your clipboard")
                .clicked()
            {
                match sys_win::clipboard_get_text() {
                    Some(raw) => match decode_shareable_preset(&raw) {
                        Ok(chain) => {
                            self.push_undo_checkpoint();
                            self.config.apply_preset_chain(chain, self.config.lock_calibration_on_preset);
                            self.sync_undo_baseline();
                            self.preset_sel.clear();
                            self.preset_base_chain = None;
                            self.presets_gen = self.presets_gen.wrapping_add(1);
                            self.show_notice("Loaded preset from clipboard!");
                        }
                        Err(e) => self.error = Some(e),
                    },
                    None => self.error = Some("Clipboard is empty or does not contain text.".into()),
                }
            }
        });
    }

    fn auto_profiles_ui(&mut self, ui: &mut Ui) {
        let th = pal(ui);
        aero_toggle_switch(
            ui,
            &mut self.config.auto_switch_profiles,
            "Auto-switch presets by Mic / App",
            false,
            Some("Automatically apply saved per-microphone profiles on device switch and per-application rules while matching .exe apps are running."),
        );
        egui::CollapsingHeader::new(RichText::new(format!(
            "Per-Mic Profiles ({}) & App Rules ({})",
            self.config.device_profiles.len(),
            self.config.app_profile_rules.len()
        )).color(th.heading).size(11.5))
        .id_salt("auto_profiles_collapse")
        .default_open(false)
        .show(ui, |ui| {
            // Per-Mic Binding
            let cur_mic = self
                .resolved_input_entry()
                .map(|d| d.name.clone())
                .unwrap_or_else(|| "System default".into());
            let cur_preset = if self.preset_sel.is_empty() {
                "Discord Clean".to_string()
            } else {
                self.preset_sel.clone()
            };
            if aero_button(
                ui,
                "Bind Current Mic -> Preset",
                BtnIcon::None,
                BtnTone::Blue,
                false,
                (ui.available_width() - 4.0).max(160.0),
            )
            .on_hover_text(format!("Save profile: \"{cur_mic}\" -> \"{cur_preset}\" (plus channel & Anti-AGC lock if enabled)"))
            .clicked()
            {
                let prof = DeviceProfile {
                    device_name: cur_mic.clone(),
                    preset_name: cur_preset.clone(),
                    input_channel: self.config.input_channel,
                    mic_vol_lock_pct: self.config.mic_vol_lock_enabled.then_some(self.config.mic_vol_lock_pct),
                };
                if let Some(existing) = self
                    .config
                    .device_profiles
                    .iter_mut()
                    .find(|p| p.device_name.eq_ignore_ascii_case(&cur_mic))
                {
                    *existing = prof;
                } else {
                    self.config.device_profiles.push(prof);
                }
                self.show_notice(format!("Bound \"{cur_mic}\" -> \"{cur_preset}\"."));
            }
            let mut del_mic: Option<usize> = None;
            for (i, p) in self.config.device_profiles.iter().enumerate() {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(format!("{} → {}", p.device_name, p.preset_name)).size(10.5).color(th.text));
                    if ui.small_button("×").clicked() {
                        del_mic = Some(i);
                    }
                });
            }
            if let Some(i) = del_mic {
                self.config.device_profiles.remove(i);
            }

            ui.add_space(5.0);
            ui.separator();
            ui.add_space(3.0);
            ui.label(RichText::new("Per-App .exe Rules:").color(th.heading).strong().size(11.0));
            ui.horizontal(|ui| {
                let w = (ui.available_width() - 62.0).max(90.0);
                ui.add(egui::TextEdit::singleline(&mut self.new_app_rule_exe).hint_text("obs64.exe").desired_width(w));
                if ui.small_button("Scan").on_hover_text("List currently running .exe apps").clicked() {
                    self.running_exes_cache = sys_win::detect_running_exe_names();
                }
            });
            if !self.running_exes_cache.is_empty() {
                egui::ComboBox::from_id_salt("pick_running_exe")
                    .selected_text("Pick running app…")
                    .width((ui.available_width() - 4.0).max(120.0))
                    .show_ui(ui, |ui| {
                        for exe in &self.running_exes_cache {
                            if ui.selectable_label(self.new_app_rule_exe.eq_ignore_ascii_case(exe), exe).clicked() {
                                self.new_app_rule_exe = exe.clone();
                            }
                        }
                    });
            }
            ui.horizontal(|ui| {
                let all_p = self.all_presets_cache.clone();
                if self.new_app_rule_preset.is_empty() {
                    if let Some(first) = all_p.first() {
                        self.new_app_rule_preset = first.clone();
                    }
                }
                egui::ComboBox::from_id_salt("new_app_rule_preset")
                    .selected_text(&self.new_app_rule_preset)
                    .width((ui.available_width() - 52.0).max(100.0))
                    .truncate()
                    .show_ui(ui, |ui| {
                        for name in &all_p {
                            ui.selectable_value(&mut self.new_app_rule_preset, name.clone(), name);
                        }
                    });
                let can_add = !self.new_app_rule_exe.trim().is_empty() && !self.new_app_rule_preset.is_empty();
                if ui.add_enabled(can_add, egui::Button::new("Add")).clicked() {
                    let exe = self.new_app_rule_exe.trim().to_string();
                    let preset = self.new_app_rule_preset.clone();
                    if let Some(ex) = self
                        .config
                        .app_profile_rules
                        .iter_mut()
                        .find(|r| r.exe_name.eq_ignore_ascii_case(&exe))
                    {
                        ex.preset_name = preset;
                        ex.enabled = true;
                    } else {
                        self.config.app_profile_rules.push(AppProfileRule {
                            exe_name: exe,
                            preset_name: preset,
                            enabled: true,
                        });
                    }
                    self.new_app_rule_exe.clear();
                    self.last_matched_app_exe = None;
                }
            });
            let mut del_app: Option<usize> = None;
            for (i, r) in self.config.app_profile_rules.iter_mut().enumerate() {
                ui.horizontal(|ui| {
                    ui.checkbox(&mut r.enabled, "");
                    ui.label(RichText::new(format!("{} → {}", r.exe_name, r.preset_name)).size(10.5).color(th.text));
                    if ui.small_button("×").clicked() {
                        del_app = Some(i);
                    }
                });
            }
            if let Some(i) = del_app {
                self.config.app_profile_rules.remove(i);
                self.last_matched_app_exe = None;
            }
        });
    }

    fn external_api_ui(&mut self, ui: &mut Ui) {
        let th = pal(ui);
        aero_toggle_switch(
            ui,
            &mut self.config.api_enabled,
            "Enable localhost HTTP/JSON API",
            false,
            Some("Binds strictly to 127.0.0.1 (never exposed to LAN) for Stream Deck, Touch Portal, and OBS scripts."),
        );
        ui.horizontal(|ui| {
            ui.label(RichText::new("Port (127.0.0.1):").color(th.text_muted).size(11.5));
            ui.add(egui::DragValue::new(&mut self.config.api_port).range(1024..=65535).speed(1));
        });
        if self.config.api_enabled {
            if let Some(ref err) = self.api_error {
                ui.label(RichText::new(err).color(th.err_text).size(10.5));
            } else if let Some(ref srv) = self.api_server {
                let port = srv.port();
                ui.label(
                    RichText::new(format!("✓ Listening on http://127.0.0.1:{port}/status"))
                        .color(th.ok_text)
                        .size(10.5),
                );
                ui.add_space(3.0);
                ui.horizontal_wrapped(|ui| {
                    if ui.small_button("Copy Status URL").clicked() {
                        let url = format!("http://127.0.0.1:{port}/status");
                        let _ = sys_win::clipboard_set_text(&url);
                        self.show_notice("Copied API status URL.");
                    }
                    if ui.small_button("Copy POST Mute").clicked() {
                        let url = format!("http://127.0.0.1:{port}/toggle-mute");
                        let _ = sys_win::clipboard_set_text(&url);
                        self.show_notice("Copied POST /toggle-mute URL.");
                    }
                    if ui.small_button("Copy CLI Cmd").clicked() {
                        let exe = std::env::current_exe()
                            .map(|p| p.display().to_string())
                            .unwrap_or_else(|_| "MicFilter.exe".into());
                        let _ = sys_win::clipboard_set_text(&format!("\"{exe}\" --toggle-mute"));
                        self.show_notice("Copied CLI --toggle-mute command.");
                    }
                });
            }
        } else {
            ui.label(
                RichText::new("CLI flags work even with API off: --toggle-mute, --mute, --unmute, --bypass, --restart-engine, --preset <name>")
                    .color(th.text_muted)
                    .size(10.5),
            );
        }
    }

    fn tray_hotkeys_ui(&mut self, ui: &mut Ui) {
        let th = pal(ui);
        ui.horizontal(|ui| {
            ui.checkbox(&mut self.config.minimize_to_tray, "Minimize to tray on close");
            if ui.small_button("Hide now").clicked() {
                self.hide_to_tray(ui.ctx());
            }
        });
        ui.checkbox(&mut self.config.minimize_button_to_tray, "Minimize button sends to tray");
        let prev_startup = self.start_with_windows;
        ui.checkbox(&mut self.start_with_windows, "Start with Windows")
            .on_hover_text("Automatically launch Mic Filter when you sign into Windows (uses your current exe path, no admin needed).");
        if self.start_with_windows != prev_startup {
            match sys_win::set_start_with_windows(self.start_with_windows) {
                Ok(()) => self.show_notice(if self.start_with_windows {
                    "Mic Filter will now start automatically with Windows."
                } else {
                    "Removed Mic Filter from Windows startup."
                }),
                Err(e) => {
                    self.start_with_windows = prev_startup;
                    self.error = Some(e);
                }
            }
        }
        ui.checkbox(&mut self.config.start_minimized, "Start minimized to tray");
        ui.checkbox(&mut self.config.tray_notifications, "Tray notification on mic disconnect");
        ui.checkbox(&mut self.config.sound_cues, "Play subtle chime on Mute / Bypass")
            .on_hover_text("Plays a soft local two-tone chime on your Monitor headphones / default speakers (never sent to VB-Cable).");
        ui.checkbox(&mut self.config.muted_talk_alert, "Alert when speaking while muted")
            .on_hover_text("Uses live VAD while muted to play a gentle double-blip chime and toast if you start talking while muted.");
        ui.checkbox(&mut self.config.chain.loudness_matched_bypass, "Loudness-matched Bypass (Auto-Gain Match)")
            .on_hover_text("Matches Bypass output volume to your processed speech loudness so toggling Bypass compares true voice quality honestly (also right-click Bypass in toolbar).");
        ui.checkbox(&mut self.config.osd_enabled, "Show floating In-Game Status OSD")
            .on_hover_text("Compact always-on-top Aero Glass status pill or VU strip that stays visible even when minimized to tray.");
        if self.config.osd_enabled {
            ui.indent("osd_opts", |ui| {
                ui.horizontal(|ui| {
                    ui.checkbox(&mut self.config.osd_click_through, "Click-through")
                        .on_hover_text("Uncheck briefly to drag the OSD anywhere (in Free mode), then re-check to pass clicks through to games.");
                    if ui.small_button("Reset Pos").clicked() {
                        self.config.osd_pos = None;
                        self.config.osd_corner = OsdCorner::Custom;
                        self.osd_reset_pos = true;
                    }
                });
                egui::Grid::new("osd_cfg_grid").num_columns(2).spacing([6.0, 4.0]).show(ui, |ui| {
                    ui.label(RichText::new("OSD style:").color(th.text_muted).size(11.0));
                    egui::ComboBox::from_id_salt("osd_style_cb")
                        .selected_text(self.config.osd_style.label())
                        .width(128.0)
                        .show_ui(ui, |ui| {
                            for st in OsdStyle::ALL {
                                ui.selectable_value(&mut self.config.osd_style, st, st.label());
                            }
                        });
                    ui.end_row();

                    ui.label(RichText::new("OSD anchor:").color(th.text_muted).size(11.0));
                    egui::ComboBox::from_id_salt("osd_corner_cb")
                        .selected_text(self.config.osd_corner.label())
                        .width(128.0)
                        .show_ui(ui, |ui| {
                            for c in OsdCorner::ALL {
                                ui.selectable_value(&mut self.config.osd_corner, c, c.label());
                            }
                        });
                    ui.end_row();

                    ui.label(RichText::new("OSD scale:").color(th.text_muted).size(11.0));
                    let mut sc = self.config.osd_scale * 100.0;
                    let rs = ui.add(egui::Slider::new(&mut sc, 75.0..=160.0).suffix("%").max_decimals(0));
                    if rs.changed() {
                        self.config.osd_scale = (sc / 100.0).clamp(0.75, 1.60);
                    }
                    if rs.double_clicked() {
                        self.config.osd_scale = 1.0;
                    }
                    ui.end_row();

                    ui.label(RichText::new("OSD opacity:").color(th.text_muted).size(11.0));
                    let mut op = self.config.osd_opacity * 100.0;
                    let ro = ui.add(egui::Slider::new(&mut op, 35.0..=100.0).suffix("%").max_decimals(0));
                    if ro.changed() {
                        self.config.osd_opacity = (op / 100.0).clamp(0.35, 1.0);
                    }
                    if ro.double_clicked() {
                        self.config.osd_opacity = 0.85;
                    }
                    ui.end_row();
                });
                ui.horizontal_wrapped(|ui| {
                    ui.checkbox(&mut self.config.osd_show_lufs, "LUFS");
                    ui.checkbox(&mut self.config.osd_show_gr, "GR");
                    ui.checkbox(&mut self.config.osd_show_preset, "Preset");
                    ui.checkbox(&mut self.config.osd_show_app_profile, "App");
                });
            });
        }
        ui.add_space(4.0);

        egui::Grid::new("hotkeys_grid").num_columns(2).spacing([8.0, 5.0]).show(ui, |ui| {
            let prev_mode = self.config.mute_mode;
            ui.label(RichText::new("Mute mode:").color(th.text_muted).size(12.0));
            egui::ComboBox::from_id_salt("mute_mode")
                .selected_text(self.config.mute_mode.label())
                .width(156.0)
                .show_ui(ui, |ui| {
                    for mode in MuteMode::ALL {
                        ui.selectable_value(&mut self.config.mute_mode, mode, mode.label());
                    }
                });
            ui.end_row();
            if self.config.mute_mode != prev_mode {
                match self.config.mute_mode {
                    MuteMode::PushToTalk => {
                        if self.config.mute_hotkey != HotkeyChoice::None {
                            self.config.chain.muted = true;
                        }
                    }
                    MuteMode::Toggle | MuteMode::PushToMute => self.config.chain.muted = false,
                }
            }

            self.hotkey_recorder_row(ui, "Mute hotkey:", HotkeySlot::Mute, self.config.mute_hotkey);
            if self.config.mute_mode == MuteMode::PushToTalk && self.config.mute_hotkey == HotkeyChoice::None {
                ui.label("");
                ui.label(RichText::new("Record a Mute hotkey to use Push-to-Talk").color(th.warn_text).size(11.0));
                ui.end_row();
            }

            if self.config.mute_mode == MuteMode::PushToTalk {
                ui.label(RichText::new("PTT release:").color(th.text_muted).size(12.0));
                let r = ui
                    .add(egui::Slider::new(&mut self.config.ptt_release_ms, 0.0..=600.0).suffix(" ms").max_decimals(0))
                    .on_hover_text("Short release tail so the end of your sentence isn't cut off when releasing the Push-to-Talk key. Double-click to reset (150 ms).");
                if r.double_clicked() {
                    self.config.ptt_release_ms = 150.0;
                }
                ui.end_row();
            }

            self.hotkey_recorder_row(ui, "Bypass hotkey:", HotkeySlot::Bypass, self.config.bypass_hotkey);
            self.hotkey_recorder_row(ui, "Next preset:", HotkeySlot::PresetNext, self.config.preset_next_hotkey);
            self.hotkey_recorder_row(ui, "Prev preset:", HotkeySlot::PresetPrev, self.config.preset_prev_hotkey);
        });
    }

    fn hotkey_recorder_row(&mut self, ui: &mut Ui, label: &str, slot: HotkeySlot, current: HotkeyChoice) {
        let th = pal(ui);
        ui.label(RichText::new(label).color(th.text_muted).size(12.0));
        let recording = self.recording_hotkey.is_some_and(|(s, _)| s == slot);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            let text = if recording {
                "Press key… (Esc)".to_string()
            } else {
                current.label()
            };
            if aero_button(
                ui,
                &text,
                BtnIcon::None,
                if recording { BtnTone::Amber } else { BtnTone::Neutral },
                recording,
                128.0,
            )
            .on_hover_text("Click, then press any key, Mouse3/4/5, or Right Ctrl/Alt/Shift (Esc to cancel).")
            .clicked()
            {
                sys_win::reset_hotkey_capture();
                self.recording_hotkey = if recording { None } else { Some((slot, Instant::now())) };
            }
            if ui
                .add_enabled(current != HotkeyChoice::None, egui::Button::new("×"))
                .on_hover_text("Disable this hotkey")
                .clicked()
            {
                self.assign_hotkey(slot, HotkeyChoice::None);
                if recording {
                    sys_win::reset_hotkey_capture();
                    self.recording_hotkey = None;
                }
            }
        });
        ui.end_row();
    }

    fn backup_reset_ui(&mut self, ui: &mut Ui) {
        let th = pal(ui);
        let dir = data_dir();
        let dir_str = dir.display().to_string();
        let mode_lbl = if is_portable_mode() {
            "Storage: Portable (next to MicFilter.exe)"
        } else {
            "Storage: %LOCALAPPDATA%\\Mic Filter"
        };
        ui.horizontal(|ui| {
            if aero_button(ui, "Open Data Folder", BtnIcon::None, BtnTone::Blue, false, 128.0)
                .on_hover_text(format!("Open folder containing config, presets, backups, and recordings:\n{dir_str}"))
                .clicked()
            {
                sys_win::open_folder(&dir);
            }
            if aero_button(ui, "Export Backup", BtnIcon::None, BtnTone::Neutral, false, 114.0)
                .on_hover_text(format!("Export full settings (devices, hotkeys, filter chain, appearance) to {dir_str}\\backups"))
                .clicked()
            {
                match export_settings_backup(&self.config) {
                    Ok(p) => {
                        self.backups = list_settings_backups();
                        if let Some(name) = p.file_name().map(|n| n.to_string_lossy().into_owned()) {
                            self.selected_backup = name.clone();
                            self.show_notice(format!("Exported backups\\{name}"));
                        }
                    }
                    Err(e) => self.error = Some(format!("Could not export backup: {e}")),
                }
            }
        });
        ui.label(RichText::new(mode_lbl).color(th.text_muted).size(10.5));
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            if !self.confirm_factory_reset {
                if aero_button(ui, "Factory Reset", BtnIcon::None, BtnTone::Neutral, false, 110.0)
                    .on_hover_text("Reset all settings, hotkeys, and filter chain back to defaults")
                    .clicked()
                {
                    self.confirm_factory_reset = true;
                }
            } else {
                if aero_button(ui, "Confirm", BtnIcon::None, BtnTone::Red, true, 68.0).clicked() {
                    self.stop();
                    let fresh = AppConfig { setup_done: true, ..Default::default() };
                    self.config = fresh;
                    self.shared.publish_noise_profile(None, None);
                    self.shared.cancel_voiceprint_enroll();
                    self.shared.set_voiceprint_profile(None);
                    self.aec_last_error = None;
                    self.vp_last_error = None;
                    self.set_ui_zoom(ui.ctx(), self.config.ui_zoom);
                    self.vol_worker.reset_blocks();
                    let active_in = self.active_input_id().map(str::to_owned);
                    self.vol_worker.sync(
                        active_in.as_deref(),
                        self.config.mic_vol_lock_enabled,
                        self.config.mic_vol_lock_pct,
                        true,
                    );
                    self.clear_clip_warning();
                    self.diag_report = None;
                    self.error = None;
                    self.ab_is_b = false;
                    self.ab_other = self.config.chain;
                    self.ab_other_undo.clear();
                    self.ab_other_redo.clear();
                    self.ab_other_preset_sel.clear();
                    self.ab_other_preset_base = None;
                    self.pre_app_profile_snap = None;
                    self.undo_stack.clear();
                    self.redo_stack.clear();
                    self.sync_undo_baseline();
                    self.preset_sel.clear();
                    self.preset_base_chain = None;
                    self.renaming_preset = None;
                    self.presets_gen = self.presets_gen.wrapping_add(1);
                    self.confirm_factory_reset = false;
                    self.save_config();
                    self.show_notice("All settings reset to factory defaults.");
                }
                if aero_button(ui, "Cancel", BtnIcon::None, BtnTone::Neutral, false, 58.0).clicked() {
                    self.confirm_factory_reset = false;
                }
            }
        });

        if !self.backups.is_empty() {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let sel_lbl = if self.selected_backup.is_empty() {
                    "Choose backup…".to_string()
                } else {
                    self.selected_backup.clone()
                };
                let bw = (ui.available_width() - 68.0).clamp(110.0, 184.0);
                egui::ComboBox::from_id_salt("backup_combo")
                    .selected_text(sel_lbl)
                    .width(bw)
                    .truncate()
                    .show_ui(ui, |ui| {
                        for b in &self.backups {
                            ui.selectable_value(&mut self.selected_backup, b.clone(), b);
                        }
                    });
                if ui
                    .add_enabled(!self.selected_backup.is_empty(), egui::Button::new("Import"))
                    .on_hover_text("Restore full settings from this backup file")
                    .clicked()
                {
                    match load_settings_backup(&self.selected_backup) {
                        Ok(mut loaded) => {
                            self.push_undo_checkpoint();
                            self.cancel_calibration();
                            self.shared.cancel_noise_print_learn();
                            self.shared.cancel_voiceprint_enroll();
                            let prev_muted = self.config.chain.muted;
                            loaded.setup_done = true;
                            loaded.chain.muted = if loaded.mute_mode == MuteMode::PushToTalk
                                && loaded.mute_hotkey != HotkeyChoice::None
                            {
                                true
                            } else {
                                prev_muted
                            };
                            loaded.chain.deesser.audition = false;
                            loaded.chain.eq.solo = None;
                            self.config = loaded;
                            self.preset_sel.clear();
                            self.preset_base_chain = None;
                            self.renaming_preset = None;
                            self.pre_app_profile_snap = None;
                            self.presets_gen = self.presets_gen.wrapping_add(1);
                            self.shared.publish_noise_profile(
                                self.config.noise_profile.clone(),
                                self.config.noise_profile_gain_db,
                            );
                            self.shared
                                .set_voiceprint_profile(self.config.voiceprint_profile.clone());
                            self.aec_last_error = None;
                            self.vp_last_error = None;
                            self.set_ui_zoom(ui.ctx(), self.config.ui_zoom);
                            self.vol_worker.reset_blocks();
                            self.vol_worker.sync(
                                self.config.input_device.as_deref(),
                                self.config.mic_vol_lock_enabled,
                                self.config.mic_vol_lock_pct,
                                true,
                            );
                            self.clear_clip_warning();
                            self.diag_report = None;
                            self.sync_undo_baseline();
                            self.glass_reapply = 2;
                            self.restart_if_running();
                            self.save_config();
                            self.show_notice(format!("Imported settings from {}", self.selected_backup));
                        }
                        Err(e) => self.error = Some(e),
                    }
                }
            });
        }
    }

    fn window_glass_ui(&mut self, ui: &mut Ui) {
        let th = pal(ui);
        // Light / Dark Aero Glass Theme Switcher + Match Windows Theme/Accent
        ui.horizontal(|ui| {
            ui.label(RichText::new("Theme:").color(th.text_muted).size(12.0));
            let is_dark = self.config.dark_mode;
            if aero_button(
                ui,
                "Light Aero",
                BtnIcon::None,
                if !is_dark { BtnTone::Blue } else { BtnTone::Neutral },
                !is_dark,
                78.0,
            )
            .clicked()
            {
                self.config.match_windows_theme = false;
                self.config.dark_mode = false;
                apply_win7_theme(ui.ctx(), false);
                self.last_dark_mode = false;
            }
            if aero_button(
                ui,
                "Dark Aero",
                BtnIcon::None,
                if is_dark { BtnTone::Blue } else { BtnTone::Neutral },
                is_dark,
                78.0,
            )
            .clicked()
            {
                self.config.match_windows_theme = false;
                self.config.dark_mode = true;
                apply_win7_theme(ui.ctx(), true);
                self.last_dark_mode = true;
            }
        });
        if ui
            .checkbox(&mut self.config.match_windows_theme, "Match Windows theme & accent color")
            .on_hover_text("Automatically syncs Light/Dark Aero and the Aero glass tint to your Windows personalization settings.")
            .changed()
            && self.config.match_windows_theme
        {
            self.last_win_theme_poll = Instant::now() - Duration::from_secs(10);
        }
        ui.add_space(4.0);
        ui.label(RichText::new("1-Click Aero Studio Looks:").color(th.text_muted).size(11.0));
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(4.0, 3.0);
            for (idx, lbl) in ["Win7 Sky", "Dark Sapphire", "Obsidian LED", "Emerald", "Amber"].iter().enumerate() {
                if ui.small_button(*lbl).clicked() {
                    self.apply_aero_look(ui.ctx(), idx);
                }
            }
        });
        ui.add_space(5.0);
        ui.label(RichText::new("Aero glass tint (presets or custom color):").color(th.text_muted).size(11.0));
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 3.0;
            for tint in AeroTint::PRESETS {
                let rgb = tint.rgb();
                let selected = self.config.aero_tint == tint;
                let (rect, resp) = ui.allocate_exact_size(vec2(24.0, 20.0), Sense::click());
                if resp.hovered() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                }
                if resp.clicked() {
                    self.config.aero_tint = tint;
                }
                let p = ui.painter();
                let top = mix_rgb(rgb, [255, 255, 255], 0.40);
                let bot = mix_rgb(rgb, [10, 20, 34], 0.14);
                let mid = rect.center().y;
                let inner = rect.shrink(1.5);
                paint_vgrad(p, Rect::from_min_max(inner.min, pos2(inner.right(), mid)), Color32::from_rgb(top[0], top[1], top[2]), Color32::from_rgb(rgb[0], rgb[1], rgb[2]));
                paint_vgrad(p, Rect::from_min_max(pos2(inner.left(), mid), inner.max), Color32::from_rgb(bot[0], bot[1], bot[2]), Color32::from_rgb(rgb[0], rgb[1], rgb[2]));
                let border = if selected {
                    Stroke::new(2.0, th.accent)
                } else if resp.hovered() {
                    Stroke::new(1.2, th.row_hover_border)
                } else {
                    Stroke::new(1.0, th.border_strong)
                };
                p.rect_stroke(rect, CornerRadius::same(3), border, StrokeKind::Inside);
                p.rect_stroke(inner, CornerRadius::same(2), Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 165)), StrokeKind::Inside);
                resp.on_hover_text(tint.label());
            }
            // Custom RGB Aero glass tint color picker with active accent ring when selected
            let mut rgb = self.config.custom_tint_rgb;
            let pick = ui
                .color_edit_button_srgb(&mut rgb)
                .on_hover_text("Pick any custom Aero glass tint color (also updates taskbar orb)");
            if self.config.aero_tint == AeroTint::Custom {
                ui.painter().rect_stroke(pick.rect.expand(1.5), CornerRadius::same(3), Stroke::new(2.0, th.accent), StrokeKind::Outside);
            }
            if pick.changed() || (pick.clicked() && self.config.aero_tint != AeroTint::Custom) {
                self.config.custom_tint_rgb = rgb;
                self.config.aero_tint = AeroTint::Custom;
            }
        });

        let combo_w = if self.config.ui_density == UiDensity::Compact { 124.0 } else { 142.0 };
        ui.add_space(5.0);
        egui::Grid::new("cust_grid").num_columns(2).spacing([6.0, 5.0]).show(ui, |ui| {
            ui.label(RichText::new("See-through:").color(th.text_muted).size(11.5));
            let mut trans = (1.0 - self.config.aero_opacity.clamp(0.0, 1.0)) * 100.0;
            let r = ui
                .add(egui::Slider::new(&mut trans, 0.0..=100.0).suffix(" %").max_decimals(0))
                .on_hover_text("Adjust how clearly you can see windows behind the top glass bar (0% = solid, 100% = crystal clear). Double-click to reset.");
            if r.changed() {
                self.config.aero_opacity = (1.0 - trans / 100.0).clamp(0.0, 1.0);
            }
            if r.double_clicked() {
                self.config.aero_opacity = 0.42;
            }
            ui.end_row();

            ui.label(RichText::new("Glass sheen:").color(th.text_muted).size(11.5));
            let mut sh = self.config.glass_sheen.clamp(0.0, 1.0) * 100.0;
            let rs = ui
                .add(egui::Slider::new(&mut sh, 0.0..=100.0).suffix(" %").max_decimals(0))
                .on_hover_text("Intensity of Windows 7 diagonal glass light reflections on the top frame. Double-click to reset (75%).");
            if rs.changed() {
                self.config.glass_sheen = (sh / 100.0).clamp(0.0, 1.0);
            }
            if rs.double_clicked() {
                self.config.glass_sheen = 0.75;
            }
            ui.end_row();

            ui.label(RichText::new("Analyzer theme:").color(th.text_muted).size(11.5));
            egui::ComboBox::from_id_salt("analyzer_pal")
                .selected_text(self.config.analyzer_palette.label())
                .width(combo_w)
                .show_ui(ui, |ui| {
                    for p in AnalyzerPalette::ALL {
                        ui.selectable_value(&mut self.config.analyzer_palette, p, p.label());
                    }
                });
            ui.end_row();

            ui.label(RichText::new("Meter style:").color(th.text_muted).size(11.5));
            egui::ComboBox::from_id_salt("meter_sty")
                .selected_text(self.config.meter_style.label())
                .width(combo_w)
                .show_ui(ui, |ui| {
                    for m in MeterStyle::ALL {
                        ui.selectable_value(&mut self.config.meter_style, m, m.label());
                    }
                });
            ui.end_row();

            ui.label(RichText::new("Meter decay:").color(th.text_muted).size(11.5));
            egui::ComboBox::from_id_salt("meter_dec")
                .selected_text(self.config.meter_decay.label())
                .width(combo_w)
                .show_ui(ui, |ui| {
                    for d in MeterDecay::ALL {
                        ui.selectable_value(&mut self.config.meter_decay, d, d.label());
                    }
                });
            ui.end_row();

            ui.label(RichText::new("Layout density:").color(th.text_muted).size(11.5));
            egui::ComboBox::from_id_salt("ui_dens")
                .selected_text(self.config.ui_density.label())
                .width(combo_w)
                .show_ui(ui, |ui| {
                    for d in UiDensity::ALL {
                        ui.selectable_value(&mut self.config.ui_density, d, d.label());
                    }
                });
            ui.end_row();
        });

        ui.add_space(4.0);
        ui.checkbox(&mut self.config.aero_blur, "Frosted glass blur behind top bar")
            .on_hover_text("Unchecked = crystal-clear see-through glass (read text behind the top bar). Checked = Windows Aero frosted blur.");
        ui.checkbox(&mut self.config.show_signal_flow, "Show bottom Signal Flow strip")
            .on_hover_text("Uncheck to give extra vertical space to live spectrum analyzers and controls.");
        ui.checkbox(&mut self.config.mini_always_on_top, "Keep Mini-Mode always on top")
            .on_hover_text("When checked, compact Mini-Mode floats above games and other windows.");

        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("UI zoom:").color(th.text_muted).size(11.5));
            let cur = self.config.ui_zoom;
            if ui.small_button(" − ").on_hover_text("Zoom out (Ctrl + -)").clicked() {
                self.set_ui_zoom(ui.ctx(), cur - 0.10);
            }
            ui.label(RichText::new(format!("{:.0}%", cur * 100.0)).strong().size(12.0));
            if ui.small_button(" + ").on_hover_text("Zoom in (Ctrl + +)").clicked() {
                self.set_ui_zoom(ui.ctx(), cur + 0.10);
            }
            if (cur - 1.0).abs() > 0.01 && ui.small_button("Reset").on_hover_text("Reset zoom (Ctrl + 0)").clicked() {
                self.set_ui_zoom(ui.ctx(), 1.0);
            }
        });
        ui.add_space(4.0);
        if ui
            .small_button("Reset Visuals Only")
            .on_hover_text("Reset Aero theme, tint, analyzers, meters, and layout back to defaults without touching your DSP chain, devices, or hotkeys.")
            .clicked()
        {
            self.reset_visuals_only(ui.ctx());
        }
    }

    fn updates_sidebar_ui(&mut self, ui: &mut Ui) {
        let th = pal(ui);
        let upd = self.updater.snapshot();
        let mut do_check = false;
        let mut do_download: Option<ReleaseInfo> = None;
        let mut do_cancel = false;
        let mut do_restart: Option<std::path::PathBuf> = None;
        let mut do_notes: Option<ReleaseInfo> = None;
        let mut do_skip: Option<String> = None;

        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("Installed: v{}", updater::CURRENT_VERSION)).color(th.text).strong().size(11.5));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.small_button("GitHub").on_hover_text("Open GitHub Releases page in your browser").clicked() {
                    sys_win::open_url(updater::RELEASES_PAGE_URL);
                }
            });
        });

        match &upd {
            UpdateState::Idle => {
                ui.label(RichText::new("Checks GitHub Releases (SHA-256 verified)").color(th.text_muted).size(11.0));
            }
            UpdateState::Checking => {
                ui.label(RichText::new("Checking GitHub for updates…").color(th.heading).size(11.5));
            }
            UpdateState::UpToDate { checked_at } => {
                let secs = checked_at.elapsed().as_secs();
                let ago = if secs < 5 {
                    "just now".to_string()
                } else if secs < 60 {
                    format!("{secs}s ago")
                } else {
                    format!("{}m ago", secs / 60)
                };
                ui.label(RichText::new(format!("✓ Up to date ({ago})")).color(th.ok_text).strong().size(11.5));
            }
            UpdateState::Available(info) => {
                ui.label(RichText::new(format!("New version available: v{}", info.version)).color(th.heading).strong().size(11.5));
            }
            UpdateState::Downloading { info, downloaded, total } => {
                let mb_done = *downloaded as f64 / (1024.0 * 1024.0);
                let frac = if *total > 0 { (*downloaded as f32 / *total as f32).clamp(0.0, 1.0) } else { 0.0 };
                let lbl = if *total > 0 {
                    let mb_tot = *total as f64 / (1024.0 * 1024.0);
                    format!("Downloading v{} ({mb_done:.1} / {mb_tot:.1} MB)…", info.version)
                } else {
                    format!("Downloading v{} ({mb_done:.1} MB)…", info.version)
                };
                ui.label(RichText::new(lbl).color(th.heading).size(11.0));
                win7_mini_progress(ui, frac, BtnTone::Blue, (ui.available_width() - 6.0).max(120.0));
            }
            UpdateState::Ready { info, staged_path } => {
                ui.label(
                    RichText::new(format!("✓ v{} downloaded & SHA-256 verified", info.version))
                        .color(th.ok_text)
                        .strong()
                        .size(11.5),
                );
                if updater::is_fallback_staged_path(staged_path) {
                    ui.label(
                        RichText::new("Install folder is read-only — staged in AppData (may need Admin to replace exe).")
                            .color(th.warn_text)
                            .size(10.0),
                    );
                }
            }
            UpdateState::Error(msg) => {
                ui.label(RichText::new(msg).color(th.err_text).size(11.0));
            }
        }

        ui.add_space(4.0);
        ui.horizontal(|ui| {
            match &upd {
                UpdateState::Ready { info, staged_path } => {
                    if aero_button(ui, "Update & Restart", BtnIcon::Refresh, BtnTone::Green, true, 134.0)
                        .on_hover_text("Replace MicFilter.exe and restart immediately")
                        .clicked()
                    {
                        do_restart = Some(staged_path.clone());
                    }
                    if aero_button(ui, "Notes", BtnIcon::None, BtnTone::Neutral, false, 56.0).clicked() {
                        do_notes = Some(info.clone());
                    }
                }
                UpdateState::Downloading { .. } => {
                    if aero_button(ui, "Cancel Download", BtnIcon::None, BtnTone::Neutral, false, 120.0).clicked() {
                        do_cancel = true;
                    }
                }
                UpdateState::Available(info) => {
                    if aero_button(ui, "Download", BtnIcon::None, BtnTone::Blue, true, 82.0).clicked() {
                        do_download = Some(info.clone());
                    }
                    if aero_button(ui, "Notes", BtnIcon::None, BtnTone::Neutral, false, 52.0).clicked() {
                        do_notes = Some(info.clone());
                    }
                    if ui.small_button("Skip").on_hover_text("Skip startup alerts for this version").clicked() {
                        do_skip = Some(info.version.clone());
                    }
                }
                UpdateState::Checking => {
                    ui.add_enabled_ui(false, |ui| {
                        let _ = aero_button(ui, "Checking…", BtnIcon::Refresh, BtnTone::Neutral, false, 118.0);
                    });
                }
                _ => {
                    if aero_button(ui, "Check for Updates", BtnIcon::Refresh, BtnTone::Neutral, false, 132.0).clicked() {
                        do_check = true;
                    }
                }
            }
        });

        ui.add_space(4.0);
        ui.checkbox(&mut self.config.auto_check_updates, "Auto-check on startup");
        ui.checkbox(&mut self.config.auto_download_updates, "Auto-download updates in background")
            .on_hover_text("Downloads and verifies new releases quietly so Update & Restart is 1-click without interrupting your mic.");
        ui.checkbox(&mut self.config.install_update_on_exit, "Install staged update when quitting")
            .on_hover_text("If an update was downloaded while you were busy, automatically apply it when you close Mic Filter.");

        if !self.config.skipped_update_version.is_empty() {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!("Skipped v{}", self.config.skipped_update_version))
                        .color(th.text_muted)
                        .size(10.5),
                );
                if ui.small_button("Reset").clicked() {
                    self.config.skipped_update_version.clear();
                }
            });
        }

        if do_check {
            self.update_banner_dismissed_ver = None;
            self.updater.check_now(false, self.config.auto_download_updates, "");
        }
        if let Some(info) = do_download {
            self.update_banner_dismissed_ver = None;
            self.updater.download(info);
        }
        if do_cancel {
            self.updater.cancel();
        }
        if let Some(info) = do_notes {
            self.show_release_notes = Some(info);
        }
        if let Some(ver) = do_skip {
            self.config.skipped_update_version = ver.clone();
            self.update_banner_dismissed_ver = Some(ver);
            self.show_notice("Skipped this release for startup prompts.");
        }
        if let Some(path) = do_restart {
            self.apply_update_and_restart(ui.ctx(), &path);
        }
    }

    fn release_notes_modal(&mut self, ctx: &egui::Context) {
        let Some(info) = self.show_release_notes.clone() else {
            return;
        };
        let th = ThemePalette::get(self.config.dark_mode);
        let upd = self.updater.snapshot();
        let staged = match &upd {
            UpdateState::Ready { info: r, staged_path } if r.version == info.version => Some(staged_path.clone()),
            _ => None,
        };
        let is_dl = matches!(&upd, UpdateState::Downloading { info: r, .. } if r.version == info.version);
        let mut open = true;
        let mut do_download = false;
        let mut do_restart: Option<std::path::PathBuf> = None;

        egui::Window::new(format!("What's New in {}", info.name))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .fixed_size(vec2(480.0, 320.0))
            .show(ctx, |ui| {
                ui.label(
                    RichText::new(format!("Current: v{}  ->  New: v{}", updater::CURRENT_VERSION, info.version))
                        .color(th.heading)
                        .strong(),
                );
                ui.add_space(6.0);
                win7_card(ui, |ui| {
                    ui.set_width(ui.available_width());
                    egui::ScrollArea::vertical().max_height(195.0).show(ui, |ui| {
                        let body = if info.notes.is_empty() {
                            "No release notes were included for this tag."
                        } else {
                            info.notes.as_str()
                        };
                        ui.label(RichText::new(body).color(th.text).size(12.0));
                    });
                });
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if aero_button(ui, "View on GitHub", BtnIcon::None, BtnTone::Neutral, false, 112.0).clicked() {
                        sys_win::open_url(&info.html_url);
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if let Some(ref path) = staged {
                            if aero_button(ui, "Update & Restart", BtnIcon::Refresh, BtnTone::Green, true, 132.0).clicked() {
                                do_restart = Some(path.clone());
                            }
                        } else if !is_dl {
                            if aero_button(ui, "Download Update", BtnIcon::None, BtnTone::Blue, true, 122.0).clicked() {
                                do_download = true;
                            }
                        } else {
                            ui.label(RichText::new("Downloading…").color(th.heading));
                        }
                    });
                });
            });

        if !open {
            self.show_release_notes = None;
        }
        if do_download {
            self.update_banner_dismissed_ver = None;
            self.updater.download(info);
        }
        if let Some(path) = do_restart {
            self.show_release_notes = None;
            self.apply_update_and_restart(ctx, &path);
        }
    }

    // -----------------------------------------------------------------------
    // Bottom: Explorer Details Pane with Dual Peak + RMS Level Meters & Telemetry Pills
    // -----------------------------------------------------------------------
    fn bottom_panel(&mut self, ui: &mut Ui) {
        let th = pal(ui);
        let full = ui.max_rect();
        let (glass_rgb, glass_op, _) = self.glass_style();
        let mstyle = self.config.meter_style;
        let compact = self.config.ui_density == UiDensity::Compact;
        let p = ui.painter();
        // 5px translucent Aero glass outer bottom & side rim
        paint_side_glass_rims(p, full, glass_rgb, glass_op, th.dark);
        let glass_bot = Rect::from_min_max(pos2(full.left(), full.bottom() - 5.0), full.max);
        paint_rim_glass(p, glass_bot, glass_rgb, glass_op, th.dark);

        let inner_rect = Rect::from_min_max(pos2(full.left() + 5.0, full.top()), pos2(full.right() - 5.0, full.bottom() - 5.0));
        paint_vgrad(p, inner_rect, th.bot_top, th.bot_bot);
        p.line_segment([pos2(inner_rect.left(), inner_rect.top()), pos2(inner_rect.right(), inner_rect.top())], Stroke::new(1.0, th.bot_line));
        p.line_segment([pos2(inner_rect.left(), inner_rect.top() + 1.0), pos2(inner_rect.right(), inner_rect.top() + 1.0)], Stroke::new(1.0, th.bot_sheen));

        egui::Frame::new()
            .inner_margin(egui::Margin {
                left: if compact { 12 } else { 16 },
                right: if compact { 12 } else { 16 },
                top: if compact { 5 } else { 8 },
                bottom: if compact { 7 } else { 10 },
            })
            .show(ui, |ui| {
                ui.columns(2, |cols| {
                    let ui = &mut cols[0];
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Microphone Input").color(th.heading).strong().size(12.0));
                        if self.input_clip_until.is_some() {
                            paint_pill_badge(ui, "● CLIP", th.banner_err_bg, th.banner_err_border, th.err_text, None);
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let max_lbl = if self.input_max_peak_db <= -89.0 {
                                "Max —".to_string()
                            } else {
                                format!("Max {:.1} dB", self.input_max_peak_db)
                            };
                            let (m_bg, m_bdr, m_col) = if self.input_max_peak_db > -1.0 {
                                (th.banner_err_bg, th.banner_err_border, th.err_text)
                            } else {
                                (th.pill_bg, th.pill_border, th.text_muted)
                            };
                            if paint_clickable_mono_pill(ui, &max_lbl, m_bg, m_bdr, m_col, "Session max input peak — click to reset") {
                                self.input_max_peak_db = -90.0;
                            }
                            ui.label(RichText::new("Solid = RMS · Tick = Peak").color(th.text_muted).size(10.0));
                        });
                    });
                    win7_dual_meter(ui, self.meters.input_rms_db, self.meters.input_peak_db, false, true, mstyle);
                    let r = ui
                        .add(egui::Slider::new(&mut self.config.chain.input_gain_db, -24.0..=24.0).suffix(" dB").text("Input gain").max_decimals(1))
                        .on_hover_text("Pre-chain microphone gain. Double-click to reset to 0.0 dB.");
                    if r.double_clicked() {
                        self.config.chain.input_gain_db = 0.0;
                    }

                    let ui = &mut cols[1];
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Processed Output").color(th.heading).strong().size(12.0));
                        if self.engine.is_some() {
                            let lufs_s = self.shared.lufs_short_term.load();
                            let lufs_m = self.shared.lufs_momentary.load();
                            let lat_ms = self.estimated_latency_ms();
                            let cpu = self.shared.dsp_load_pct.load();
                            let drops = self.shared.underruns.load(Ordering::Relaxed);
                            let (lufs_bg, lufs_bdr, lufs_col) = if lufs_s <= -65.0 {
                                (th.pill_bg, th.pill_border, th.text_muted)
                            } else if (-20.0..=-12.0).contains(&lufs_s) {
                                (th.banner_ok_bg, th.banner_ok_border, th.ok_text)
                            } else if lufs_s > -12.0 {
                                (th.banner_warn_bg, th.banner_warn_border, th.warn_text)
                            } else {
                                (th.banner_info_bg, th.banner_info_border, th.heading)
                            };
                            let lufs_txt = if lufs_s <= -65.0 {
                                "LUFS —".to_string()
                            } else {
                                format!("{lufs_s:.1} LUFS")
                            };
                            let (cpu_bg, cpu_bdr, cpu_col) = if cpu > 65.0 {
                                (th.banner_err_bg, th.banner_err_border, th.err_text)
                            } else if cpu > 35.0 {
                                (th.banner_warn_bg, th.banner_warn_border, th.warn_text)
                            } else {
                                (th.pill_bg, th.pill_border, th.text_muted)
                            };
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.spacing_mut().item_spacing.x = 4.0;
                                paint_mono_pill_badge_lazy(
                                    ui,
                                    &format!("~{lat_ms:.0}ms · {cpu:.1}% · D:{drops}"),
                                    cpu_bg,
                                    cpu_bdr,
                                    cpu_col,
                                    || self.estimated_latency().1,
                                );
                                paint_mono_pill_badge_lazy(
                                    ui,
                                    &lufs_txt,
                                    lufs_bg,
                                    lufs_bdr,
                                    lufs_col,
                                    || {
                                        format!(
                                            "ITU-R BS.1770 K-weighted loudness\n• Short-term (3s): {lufs_s:.1} LUFS\n• Momentary (400ms): {lufs_m:.1} LUFS\n• Broadcast / Discord sweet spot: -18 to -14 LUFS"
                                        )
                                    },
                                );
                                let omax_lbl = if self.output_max_peak_db <= -89.0 {
                                    "Max —".to_string()
                                } else {
                                    format!("Max {:.1}", self.output_max_peak_db)
                                };
                                if paint_clickable_mono_pill(ui, &omax_lbl, th.pill_bg, th.pill_border, th.text_muted, "Session max output peak (dBFS) — click to reset") {
                                    self.output_max_peak_db = -90.0;
                                }
                            });
                        }
                    });
                    win7_dual_meter(ui, self.meters.output_rms_db, self.meters.output_peak_db, true, true, mstyle);
                    let r = ui
                        .add(egui::Slider::new(&mut self.config.chain.output_gain_db, -24.0..=24.0).suffix(" dB").text("Output gain").max_decimals(1))
                        .on_hover_text("Master post-chain output trim. Double-click to reset to 0.0 dB.");
                    if r.double_clicked() {
                        self.config.chain.output_gain_db = 0.0;
                    }
                });
            });
    }

    // -----------------------------------------------------------------------
    // Central: Full-Panel Module Editor + Always-Visible Signal Flow Strip
    // -----------------------------------------------------------------------
    fn editor(&mut self, ui: &mut Ui) {
        let th = pal(ui);
        let kind = self.selected;
        let defs = ChainSettings::default();
        let compact = self.config.ui_density == UiDensity::Compact;
        let card_gap = if compact { 5.0 } else { 8.0 };
        let az_pal = self.config.analyzer_palette;
        let az = AnalyzerTheme::get(az_pal);
        let mstyle = self.config.meter_style;
        let show_flow = self.config.show_signal_flow;

        // Reserve bottom space for the live signal-chain overview strip when enabled
        let flow_h = if show_flow { if compact { 58.0 } else { 68.0 } } else { 0.0 };
        let main_h = (ui.available_height() - if show_flow { flow_h + 8.0 } else { 0.0 }).max(200.0);

        ui.allocate_ui_with_layout(vec2(ui.available_width(), main_h), egui::Layout::top_down(egui::Align::LEFT), |ui| {
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                // Header
                ui.horizontal(|ui| {
                    ui.label(RichText::new(title_case(kind)).font(FontId::proportional(if compact { 19.5 } else { 22.0 })).color(th.heading));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if aero_button(ui, "Reset Defaults", BtnIcon::None, BtnTone::Neutral, false, 102.0).clicked() {
                            self.push_undo_checkpoint();
                            self.config.chain.reset_module(kind);
                            self.sync_undo_baseline();
                        }
                        ui.add_space(6.0);
                        let mut on = self.config.chain.is_enabled(kind);
                        let (r, resp) = ui.allocate_exact_size(vec2(42.0, 20.0), Sense::click());
                        if resp.clicked() {
                            on = !on;
                            *self.config.chain.enabled_mut(kind) = on;
                            if kind == ModuleKind::DeEsser && !on {
                                self.config.chain.deesser.audition = false;
                            }
                            if kind == ModuleKind::Eq && !on {
                                self.config.chain.eq.solo = None;
                            }
                        }
                        if resp.hovered() {
                            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                        }
                        aero_toggle_paint(ui.painter(), r, on, resp.hovered(), th.dark);
                        ui.label(
                            RichText::new(if on { "Enabled" } else { "Disabled" })
                                .strong()
                                .color(if on { th.ok_text } else { th.text_muted }),
                        );
                    });
                });
                ui.label(RichText::new(kind.description()).color(th.text_muted).size(12.0));
                let (sep, _) = ui.allocate_exact_size(vec2(ui.available_width(), 6.0), Sense::hover());
                ui.painter().line_segment(
                    [pos2(sep.left(), sep.center().y), pos2(sep.right(), sep.center().y)],
                    Stroke::new(1.0, th.divider),
                );
                ui.add_space(card_gap);

                let mut aec_ref_dev = self.config.aec_ref_device.clone();
                let aec_info = self.engine.as_ref().and_then(|e| e.aec_info.clone());
                let aec_last_error = self.aec_last_error.clone();
                let vp_last_error = self.vp_last_error.clone();
                let engine_running = self.engine.is_some();
                let has_vp = self.config.voiceprint_profile.as_ref().is_some_and(|p| p.is_valid());
                let vp_summary = self.config.voiceprint_profile.as_ref().filter(|p| p.is_valid()).map(|p| {
                    if p.f0_valid {
                        format!("Enrolled: F0 ~{:.0} Hz · {} frames", p.f0_mean_hz, p.enrolled_frames)
                    } else {
                        format!("Enrolled: {} frames", p.enrolled_frames)
                    }
                });
                let vp_prog = self.shared.voiceprint_enroll_progress();
                let mut sync_aec = false;
                let mut start_vp_enroll = false;
                let mut cancel_vp_enroll = false;
                let mut clear_vp = false;

                let c = &mut self.config.chain;
                let m = &self.meters;
                let mut start_np_learn = false;
                let mut cancel_np_learn = false;
                let mut clear_np = false;
                let np_prog = self.shared.noise_print_learning_progress();
                let has_np = self.config.noise_profile.is_some();
                let live_leveler_db = self.shared.leveler_db.load();
                if kind != ModuleKind::Eq {
                    self.dragging_eq = None;
                }
                match kind {
                    ModuleKind::NoiseSuppression => {
                        win7_card(ui, |ui| {
                            ui.set_width(ui.available_width());
                            params(ui, "ns", |ui| {
                                row(ui, "AI denoiser engine", |ui| {
                                    for eng in DenoiserEngine::ALL {
                                        let sel = c.noise.engine == eng;
                                        let tip = match eng {
                                            DenoiserEngine::RnNoise => {
                                                "Ultra-fast classic neural denoiser (~10 ms lookahead, minimal CPU). Best when lowest latency matters."
                                            }
                                            DenoiserEngine::DeepFilterNet3 => {
                                                "Studio-grade DeepFilterNet3 AI denoiser (~30 ms lookahead). Much clearer voice at 10+ inches and far better on keyboard clicks & fans."
                                            }
                                        };
                                        if aero_button(
                                            ui,
                                            eng.label(),
                                            BtnIcon::None,
                                            if sel { BtnTone::Blue } else { BtnTone::Neutral },
                                            sel,
                                            150.0,
                                        )
                                        .on_hover_text(tip)
                                        .clicked()
                                        {
                                            c.noise.engine = eng;
                                        }
                                    }
                                });
                                slider_def(
                                    ui,
                                    "Max reduction",
                                    &mut c.noise.max_reduction_db,
                                    0.0..=60.0,
                                    " dB",
                                    false,
                                    defs.noise.max_reduction_db,
                                    "Caps how many dB the AI denoiser can suppress (24–35 dB leaves a natural room floor; 60 dB = full suppression).",
                                );
                                pct_slider_def(
                                    ui,
                                    "Wet / dry blend",
                                    &mut c.noise.strength,
                                    defs.noise.strength,
                                    "Blend between raw mic (0%) and AI neural denoising (100%). Double-click to reset.",
                                );
                                row(ui, "Voice activity gate", |ui| {
                                    aero_toggle_switch(
                                        ui,
                                        &mut c.noise.vad_gate,
                                        "Mute when no voice is detected",
                                        false,
                                        Some("Automatically fades output to silence whenever the AI denoiser detects non-speech."),
                                    );
                                });
                                if c.noise.vad_gate {
                                    pct_slider_def(
                                        ui,
                                        "Gate sensitivity",
                                        &mut c.noise.vad_threshold,
                                        defs.noise.vad_threshold,
                                        "Higher = stricter voice detection required to keep mic open (or drag the line on the VAD plot below).",
                                    );
                                    slider_def(
                                        ui,
                                        "VAD gate floor",
                                        &mut c.noise.vad_gate_floor_db,
                                        -80.0..=-6.0,
                                        " dB",
                                        false,
                                        defs.noise.vad_gate_floor_db,
                                        "-80 dB = hard mute; -36 to -24 dB keeps a gentle natural room floor between sentences.",
                                    );
                                }
                            });
                            ui.add_space(6.0);
                            win7_bar(ui, "Live voice probability", m.vad, 1.0, BtnTone::Green, format!("{:.0}%", m.vad * 100.0), mstyle);
                        });
                        ui.add_space(card_gap);
                        win7_card(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(RichText::new("De-Click, Spectral Noise-Print & Room De-Reverb").color(th.heading).strong().size(12.5));
                            ui.add_space(4.0);
                            params(ui, "ns_spec", |ui| {
                                row(ui, "De-Click softener", |ui| {
                                    aero_toggle_switch(
                                        ui,
                                        &mut c.noise.declick_enabled,
                                        "Soften mouth clicks, lip smacks & sharp key ticks",
                                        false,
                                        Some("0 ms latency transient suppressor that targets brief high-frequency clicks (< 5 ms) without muffling speech or 's'/'t' consonants."),
                                    );
                                });
                                if c.noise.declick_enabled {
                                    pct_slider_def(
                                        ui,
                                        "De-Click strength",
                                        &mut c.noise.declick_amount,
                                        defs.noise.declick_amount,
                                        "How aggressively sharp mouth/key click transients are softened (45–65% is transparent).",
                                    );
                                    row(ui, "Keyboard thocks", |ui| {
                                        aero_toggle_switch(
                                            ui,
                                            &mut c.noise.declick_midband,
                                            "Mid-band De-Click (400–2400 Hz key thocks)",
                                            false,
                                            Some("VAD-aware 0 ms mid-band transient softener for mechanical keyboard thocks during silence without touching voiced consonants."),
                                        );
                                    });
                                }
                                row(ui, "Spectral Noise-Print", |ui| {
                                    aero_toggle_switch(
                                        ui,
                                        &mut c.noise.noise_print_enabled,
                                        "Subtract learned static room noise",
                                        false,
                                        Some("ReaFIR-style static noise fingerprint subtraction — ideal for steady fan, AC, or GPU coil whine without AI warble."),
                                    );
                                });
                                row(ui, "Room fingerprint", |ui| {
                                    if let Some(p) = np_prog {
                                        ui.label(RichText::new("Stay quiet — learning…").color(th.heading).strong());
                                        win7_mini_progress(ui, p, BtnTone::Blue, 110.0);
                                        if aero_button(ui, "Cancel", BtnIcon::None, BtnTone::Neutral, false, 60.0).clicked() {
                                            cancel_np_learn = true;
                                        }
                                    } else {
                                        if aero_button(ui, "Learn Room Noise (2s)", BtnIcon::Record, BtnTone::Blue, false, 152.0)
                                            .on_hover_text("Stay quiet for 2 seconds to capture your exact fan/AC/room noise spectrum")
                                            .clicked()
                                        {
                                            start_np_learn = true;
                                        }
                                        if has_np {
                                            ui.label(RichText::new("✓ Learned").color(th.ok_text).strong().size(11.5));
                                            if aero_button(ui, "Clear", BtnIcon::None, BtnTone::Neutral, false, 48.0).clicked() {
                                                clear_np = true;
                                            }
                                        } else {
                                            ui.label(RichText::new("Not learned yet").color(th.text_muted).size(11.5));
                                        }
                                    }
                                });
                                if c.noise.noise_print_enabled || has_np {
                                    pct_slider_def(
                                        ui,
                                        "Noise-print strength",
                                        &mut c.noise.noise_print_amount,
                                        defs.noise.noise_print_amount,
                                        "How strongly to subtract the learned static noise profile (60–85% is clean and transparent).",
                                    );
                                    row(ui, "Adaptive profile", |ui| {
                                        aero_toggle_switch(
                                            ui,
                                            &mut c.noise.noise_print_adaptive,
                                            "Slowly adapt to fan speed changes during silence",
                                            false,
                                            Some("Gently tracks drifting PC fan or AC noise only during confirmed silence (strictly clamped to 0.5x–2.5x of initial fingerprint)."),
                                        );
                                    });
                                }
                                row(ui, "Room De-Reverb", |ui| {
                                    aero_toggle_switch(
                                        ui,
                                        &mut c.noise.dereverb_enabled,
                                        "Tame room echo / reflections",
                                        false,
                                        Some("Gently reduces trailing room reflections in untreated rooms while preserving direct dry voice transients."),
                                    );
                                });
                                if c.noise.dereverb_enabled {
                                    pct_slider_def(
                                        ui,
                                        "De-reverb strength",
                                        &mut c.noise.dereverb_amount,
                                        defs.noise.dereverb_amount,
                                        "Higher = tighter, drier vocal sound (35–65% sounds natural).",
                                    );
                                    slider_def(
                                        ui,
                                        "Room decay time",
                                        &mut c.noise.dereverb_decay_ms,
                                        100.0..=800.0,
                                        " ms",
                                        false,
                                        defs.noise.dereverb_decay_ms,
                                        "Estimated reverb tail length of your room (200–350 ms for typical bedrooms/offices).",
                                    );
                                }
                                row(ui, "De-Harshness", |ui| {
                                    aero_toggle_switch(
                                        ui,
                                        &mut c.noise.deharsh_enabled,
                                        "Suppress ringing room modes & nasal resonance",
                                        false,
                                        Some("Automatic spectral resonance suppressor (280 Hz–5 kHz, Soothe-style): tracks narrow ringing room/desk resonances and smoothly notches them without dulling speech."),
                                    );
                                });
                                if c.noise.deharsh_enabled {
                                    pct_slider_def(
                                        ui,
                                        "De-harsh strength",
                                        &mut c.noise.deharsh_amount,
                                        defs.noise.deharsh_amount,
                                        "How strongly narrow resonant peaks are dynamically notched (35–60% is transparent and smooth).",
                                    );
                                }
                            });
                            if c.noise.declick_enabled {
                                ui.add_space(6.0);
                                win7_bar(ui, "De-Click attenuation", m.declick, 12.0, BtnTone::Amber, format!("-{:.1} dB", m.declick), mstyle);
                            }
                            if c.noise.deharsh_enabled {
                                ui.add_space(4.0);
                                win7_bar(ui, "Resonance suppression", m.deharsh, 10.0, BtnTone::Blue, format!("-{:.1} dB", m.deharsh), mstyle);
                            }
                        });
                        ui.add_space(card_gap);
                        win7_card(ui, |ui| {
                            ui.set_width(ui.available_width());
                            let prev_aec_on = c.aec.enabled;
                            aero_toggle_switch(
                                ui,
                                &mut c.aec.enabled,
                                "Speaker-Bleed Echo Cancellation (AEC)",
                                true,
                                Some("Cancels desktop, game, or music audio bleeding from speakers into your microphone via live WASAPI Loopback without interrupting your mic stream."),
                            );
                            if c.aec.enabled != prev_aec_on {
                                sync_aec = true;
                            }
                            ui.add_space(4.0);
                            params(ui, "ns_aec", |ui| {
                                row(ui, "Speaker reference", |ui| {
                                    let prev_ref = aec_ref_dev.clone();
                                    device_combo_optional(
                                        ui,
                                        "aec_ref_dev",
                                        &mut aec_ref_dev,
                                        &self.outputs,
                                        "System Default Speakers",
                                    );
                                    if aec_ref_dev != prev_ref {
                                        sync_aec = true;
                                    }
                                });
                                if c.aec.enabled {
                                    pct_slider_def(
                                        ui,
                                        "Strength",
                                        &mut c.aec.strength,
                                        defs.aec.strength,
                                        "How aggressively adaptive speaker-bleed echo cancellation suppresses speaker leakage (65–85% is natural).",
                                    );
                                    slider_def(
                                        ui,
                                        "Echo tail",
                                        &mut c.aec.tail_ms,
                                        60.0..=200.0,
                                        " ms",
                                        false,
                                        defs.aec.tail_ms,
                                        "Acoustic room echo tail length modeled by the partitioned-block filter (100–140 ms fits most desks).",
                                    );
                                    pct_slider_def(
                                        ui,
                                        "Residual suppression",
                                        &mut c.aec.residual_suppression,
                                        defs.aec.residual_suppression,
                                        "Post-filter suppression for lingering non-linear speaker echo tails (45–65% keeps double-talk crisp).",
                                    );
                                }
                            });
                            if c.aec.enabled {
                                ui.add_space(5.0);
                                if let Some(ref info) = aec_info {
                                    ui.label(
                                        RichText::new(format!("✓ Loopback active: {info}"))
                                            .color(th.ok_text)
                                            .size(11.0),
                                    );
                                } else if let Some(ref err) = aec_last_error {
                                    ui.label(
                                        RichText::new(format!("⚠ {err}"))
                                            .color(th.warn_text)
                                            .size(11.0),
                                    );
                                } else if !engine_running {
                                    ui.label(
                                        RichText::new("Will start automatically when audio engine starts")
                                            .color(th.text_muted)
                                            .size(11.0),
                                    );
                                } else {
                                    ui.label(
                                        RichText::new("Waiting for loopback reference stream…")
                                            .color(th.text_muted)
                                            .size(11.0),
                                    );
                                }
                                ui.add_space(4.0);
                                win7_bar(
                                    ui,
                                    "Echo cancellation (ERLE)",
                                    m.aec_erle_db,
                                    30.0,
                                    BtnTone::Blue,
                                    format!("{:.1} dB", m.aec_erle_db),
                                    mstyle,
                                );
                            }
                        });
                        ui.add_space(card_gap);
                        win7_card(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal_wrapped(|ui| {
                                ui.add_enabled_ui(has_vp, |ui| {
                                    aero_toggle_switch(
                                        ui,
                                        &mut c.voiceprint.enabled,
                                        "Roommate / Background-Voice Rejection (Voiceprint)",
                                        true,
                                        Some("0 ms latency target-speaker voiceprint gate that passes your enrolled voice and attenuates background voices or roommates."),
                                    );
                                });
                                if !has_vp {
                                    ui.label(
                                        RichText::new("Enroll your voice first")
                                            .color(th.text_muted)
                                            .size(11.0),
                                    );
                                }
                            });
                            ui.add_space(4.0);
                            params(ui, "ns_vp", |ui| {
                                row(ui, "Voiceprint enrollment", |ui| {
                                    if let Some(p) = vp_prog {
                                        ui.label(
                                            RichText::new("Speak naturally at your normal mic distance (10s)…")
                                                .color(th.heading)
                                                .strong(),
                                        );
                                        win7_mini_progress(ui, p, BtnTone::Blue, 120.0);
                                        ui.label(
                                            RichText::new(format!("{:.0}%", p * 100.0))
                                                .font(FontId::monospace(10.5))
                                                .color(th.text_muted),
                                        );
                                        if aero_button(ui, "Cancel", BtnIcon::None, BtnTone::Neutral, false, 60.0)
                                            .clicked()
                                        {
                                            cancel_vp_enroll = true;
                                        }
                                    } else {
                                        if aero_button(
                                            ui,
                                            "Enroll My Voice (10s)",
                                            BtnIcon::Mic,
                                            BtnTone::Blue,
                                            false,
                                            162.0,
                                        )
                                        .on_hover_text("Capture 10 seconds of your normal speaking voice so Mic Filter can lock onto your timbre, pitch, and proximity")
                                        .clicked()
                                        {
                                            start_vp_enroll = true;
                                        }
                                        if let Some(ref summary) = vp_summary {
                                            ui.label(
                                                RichText::new(format!("✓ {summary}"))
                                                    .color(th.ok_text)
                                                    .strong()
                                                    .size(11.0),
                                            );
                                            if aero_button(
                                                ui,
                                                "Clear Voiceprint",
                                                BtnIcon::None,
                                                BtnTone::Neutral,
                                                false,
                                                108.0,
                                            )
                                            .on_hover_text("Delete the enrolled voiceprint profile and disable background-voice rejection")
                                            .clicked()
                                            {
                                                clear_vp = true;
                                            }
                                        } else {
                                            ui.label(
                                                RichText::new("Not enrolled yet")
                                                    .color(th.text_muted)
                                                    .size(11.0),
                                            );
                                        }
                                    }
                                });
                                if has_vp {
                                    pct_slider_def(
                                        ui,
                                        "Strictness",
                                        &mut c.voiceprint.strictness,
                                        defs.voiceprint.strictness,
                                        "Higher = stricter target-voice match required to open the gate (50–65% balances roommate rejection and natural voice pass-through).",
                                    );
                                    slider_def(
                                        ui,
                                        "Background floor",
                                        &mut c.voiceprint.floor_db,
                                        -48.0..=-6.0,
                                        " dB",
                                        false,
                                        defs.voiceprint.floor_db,
                                        "Maximum attenuation applied to non-target background voices (-24 dB softens roommates; -48 dB strongly suppresses them).",
                                    );
                                }
                            });
                            if let Some(ref err) = vp_last_error {
                                ui.add_space(4.0);
                                ui.label(RichText::new(format!("⚠ {err}")).color(th.warn_text).size(11.0));
                            }
                            if has_vp && c.voiceprint.enabled {
                                ui.add_space(6.0);
                                win7_bar(
                                    ui,
                                    "Target voice match",
                                    m.voiceprint_match,
                                    1.0,
                                    BtnTone::Green,
                                    format!("{:.0}%", m.voiceprint_match * 100.0),
                                    mstyle,
                                );
                                ui.add_space(4.0);
                                win7_bar(
                                    ui,
                                    "Background rejection",
                                    m.voiceprint_red_db,
                                    48.0,
                                    BtnTone::Amber,
                                    format!("-{:.1} dB", m.voiceprint_red_db),
                                    mstyle,
                                );
                            }
                        });
                        ui.add_space(card_gap + 2.0);
                        waveform_compare_plot(ui, &self.history.pre_db, &self.history.post_db, az);
                        ui.add_space(card_gap);
                        vad_timeline_plot(
                            ui,
                            &self.history.vad,
                            if c.noise.vad_gate { Some(&mut c.noise.vad_threshold) } else { None },
                            c.noise.engine,
                            az,
                        );
                    }
                    ModuleKind::HighPass => {
                        win7_card(ui, |ui| {
                            ui.set_width(ui.available_width());
                            params(ui, "hp", |ui| {
                                slider_def(ui, "Cutoff frequency", &mut c.highpass.freq, 20.0..=400.0, " Hz", true, defs.highpass.freq, "Frequencies below this cutoff are rolled off (75–100 Hz removes desk rumble and AC hum).");
                                row(ui, "Filter slope", |ui| {
                                    ui.radio_value(&mut c.highpass.steep, false, "12 dB/oct (gentle)");
                                    ui.radio_value(&mut c.highpass.steep, true, "24 dB/oct (steep)");
                                });
                                row(ui, "Power-hum notch", |ui| {
                                    egui::ComboBox::from_id_salt("hum_filter")
                                        .selected_text(c.highpass.hum_filter.label())
                                        .width(176.0)
                                        .show_ui(ui, |ui| {
                                            for h in HumFilter::ALL {
                                                ui.selectable_value(&mut c.highpass.hum_filter, h, h.label());
                                            }
                                        });
                                });
                                if c.highpass.hum_filter != HumFilter::Off {
                                    row(ui, "Hum harmonics", |ui| {
                                        let base = c.highpass.hum_filter.base_hz().unwrap_or(60.0) as u32;
                                        ui.radio_value(&mut c.highpass.hum_harmonics, 1, format!("{base} Hz only"));
                                        ui.radio_value(&mut c.highpass.hum_harmonics, 2, format!("{base}, {} Hz", base * 2));
                                        ui.radio_value(&mut c.highpass.hum_harmonics, 3, format!("{base}, {}, {} Hz", base * 2, base * 3));
                                    });
                                }
                                row(ui, "Whine notches", |ui| {
                                    for (idx, hz) in c.highpass.whine_notches_hz.iter_mut().enumerate() {
                                        let prev = *hz;
                                        let r = ui
                                            .add(
                                                egui::DragValue::new(hz)
                                                    .range(0.0..=12000.0)
                                                    .speed(5.0)
                                                    .suffix(" Hz")
                                                    .max_decimals(0),
                                            )
                                            .on_hover_text(format!("Surgical Q=18 zero-latency tonal whine notch #{} (0 Hz = Off; 200–12000 Hz active)", idx + 1));
                                        if r.changed() && *hz > 0.0 && *hz < 200.0 {
                                            if prev <= 0.0 {
                                                *hz = 200.0;
                                            } else {
                                                *hz = 0.0;
                                            }
                                        }
                                    }
                                    if c.highpass.whine_notches_hz.iter().any(|&f| f > 0.0)
                                        && ui.small_button("Clear").clicked()
                                    {
                                        c.highpass.whine_notches_hz = [0.0; 3];
                                    }
                                });
                            });
                        });
                        ui.add_space(card_gap);
                        win7_card(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(RichText::new("Dynamic De-Plosive (P / B Pop Catcher)").color(th.heading).strong().size(12.5));
                            ui.add_space(4.0);
                            params(ui, "hp_pop", |ui| {
                                row(ui, "De-Plosive", |ui| {
                                    aero_toggle_switch(
                                        ui,
                                        &mut c.highpass.deplosive_enabled,
                                        "Catch sudden P / B / T air-blast pops dynamically",
                                        false,
                                        Some("0 ms latency dynamic low-end catcher: ducks 20–160 Hz ONLY when a sudden sub-bass air burst hits without vocal mid-range energy, keeping normal speech warm."),
                                    );
                                });
                                if c.highpass.deplosive_enabled {
                                    pct_slider_def(
                                        ui,
                                        "De-Plosive strength",
                                        &mut c.highpass.deplosive_amount,
                                        defs.highpass.deplosive_amount,
                                        "How strongly sudden low-end plosive thumps are attenuated (45–70% is natural).",
                                    );
                                }
                            });
                            if c.highpass.deplosive_enabled {
                                ui.add_space(6.0);
                                win7_bar(ui, "De-Plosive reduction", m.deplosive, 16.0, BtnTone::Amber, format!("-{:.1} dB", m.deplosive), mstyle);
                            }
                        });
                        ui.add_space(card_gap);
                        analyzer_mode_bar(ui, &mut self.show_spectrogram);
                        if self.show_spectrogram {
                            spectrogram_plot(ui, &self.spec_cols, &mut self.spec_pixels, &mut self.spec_dirty, &mut self.spec_tex, az_pal, 236.0);
                        } else {
                            response_plot(ui, c, &self.pre_spec, &self.post_spec, &mut self.dragging_eq, None, None, false, az, 236.0);
                        }
                    }
                    ModuleKind::Expander => {
                        win7_card(ui, |ui| {
                            let card_w = ui.available_width();
                            ui.set_width(card_w);
                            let side_by_side = card_w >= 520.0;
                            let render_controls = |ui: &mut Ui, c: &mut ChainSettings| {
                                ui.spacing_mut().slider_width = if side_by_side {
                                    (card_w - 375.0).clamp(110.0, 210.0)
                                } else {
                                    (card_w - 170.0).clamp(110.0, 240.0)
                                };
                                params(ui, "exp", |ui| {
                                    slider_def(ui, "Open threshold", &mut c.expander.threshold_db, -90.0..=-10.0, " dB", false, defs.expander.threshold_db, "Voice louder than this level opens the gate cleanly.");
                                    slider_def(ui, "Hysteresis", &mut c.expander.hysteresis_db, 0.0..=18.0, " dB", false, defs.expander.hysteresis_db, "Close threshold sits this many dB below Open threshold — eliminates gate chatter on quiet word endings.");
                                    slider_def(ui, "Ratio", &mut c.expander.ratio, 1.0..=10.0, " : 1", false, defs.expander.ratio, "How aggressively quiet sounds are turned down (2:1 is natural, 4:1+ acts like a gate).");
                                    slider_def(ui, "Max range", &mut c.expander.range_db, 0.0..=80.0, " dB", false, defs.expander.range_db, "Maximum volume cut applied during silence.");
                                    slider_def(ui, "Look-ahead", &mut c.expander.lookahead_ms, 0.0..=10.0, " ms", false, defs.expander.lookahead_ms, "Pre-opens the gate before consonants arrive so the first syllable of words is never clipped (3 ms recommended).");
                                    slider_def(ui, "Sidechain HPF", &mut c.expander.sc_hpf_hz, 0.0..=250.0, " Hz", false, defs.expander.sc_hpf_hz, "Ignores low desk rumble/fan thrum below this cutoff in the gate detector so you can use lower thresholds for distant 10-inch speech (< 20 Hz = Off).");
                                    slider_def(ui, "Attack", &mut c.expander.attack_ms, 0.1..=50.0, " ms", true, defs.expander.attack_ms, "How quickly the mic opens when you start speaking.");
                                    slider_def(ui, "Hold", &mut c.expander.hold_ms, 0.0..=500.0, " ms", false, defs.expander.hold_ms, "Keeps the mic open briefly during short pauses between words so the gate doesn't flutter.");
                                    slider_def(ui, "Release", &mut c.expander.release_ms, 10.0..=2000.0, " ms", true, defs.expander.release_ms, "How smoothly the mic fades down after you stop speaking.");
                                    row(ui, "VAD-assisted gate", |ui| {
                                        aero_toggle_switch(
                                            ui,
                                            &mut c.expander.vad_assist,
                                            "Smart speech/keyboard bias",
                                            false,
                                            Some("Raises gate threshold on non-speech (keyboards/taps) and lowers it during confirmed speech so quiet word endings never chop."),
                                        );
                                    });
                                    if c.expander.vad_assist {
                                        pct_slider_def(
                                            ui,
                                            "VAD bias strength",
                                            &mut c.expander.vad_assist_amount,
                                            defs.expander.vad_assist_amount,
                                            "How strongly AI voice probability shifts the expander threshold.",
                                        );
                                    }
                                });
                                ui.add_space(6.0);
                                win7_gr_bar(ui, m.expander, c.expander.range_db.max(1.0), mstyle);
                            };
                            let render_plot = |ui: &mut Ui, c: &mut ChainSettings| {
                                let exp_snap = c.expander;
                                transfer_plot_dual(
                                    ui,
                                    &format!("Expander (Open {:.0} · Close {:.0} dB)", exp_snap.threshold_db, exp_snap.threshold_db - exp_snap.hysteresis_db),
                                    m.expander_in_db,
                                    -90.0,
                                    |db| dsp::expander_transfer_db(db, &exp_snap),
                                    (exp_snap.hysteresis_db > 0.1).then_some(move |db: f32| dsp::expander_transfer_closed_db(db, &exp_snap)),
                                    Some((&mut c.expander.threshold_db, -90.0..=-10.0)),
                                    az,
                                );
                            };
                            if side_by_side {
                                ui.horizontal_top(|ui| {
                                    ui.vertical(|ui| render_controls(ui, c));
                                    ui.add_space(14.0);
                                    render_plot(ui, c);
                                });
                            } else {
                                render_controls(ui, c);
                                ui.add_space(8.0);
                                render_plot(ui, c);
                            }
                        });
                        ui.add_space(card_gap + 2.0);
                        gr_history_plot(ui, "Expander Gain Reduction History (last 6s)", &self.history.expander_gr, c.expander.range_db.max(12.0), az);
                    }
                    ModuleKind::DeEsser => {
                        win7_card(ui, |ui| {
                            ui.set_width(ui.available_width());
                            params(ui, "de", |ui| {
                                slider_def(ui, "Center frequency", &mut c.deesser.freq, 2000.0..=12000.0, " Hz", true, defs.deesser.freq, "Target sibilance frequency (typically 5.5–8.5 kHz for harsh 's'/'sh' sounds). You can also drag the line on the graph below.");
                                slider_def(ui, "Threshold", &mut c.deesser.threshold_db, -60.0..=0.0, " dB", false, defs.deesser.threshold_db, "Level of sibilant energy before the de-esser starts ducking highs.");
                                slider_def(ui, "Max reduction", &mut c.deesser.max_reduction_db, 0.0..=24.0, " dB", false, defs.deesser.max_reduction_db, "Caps how much high-frequency cut can be applied so speech never sounds lispy.");
                                row(ui, "Filter shape", |ui| {
                                    ui.horizontal(|ui| {
                                        if aero_button(
                                            ui,
                                            "Bell (Surgical)",
                                            BtnIcon::None,
                                            if !c.deesser.shelf_mode { BtnTone::Blue } else { BtnTone::Neutral },
                                            !c.deesser.shelf_mode,
                                            108.0,
                                        )
                                        .on_hover_text("Targets a focused band around Center frequency so air above 10 kHz stays sparkling.")
                                        .clicked()
                                        {
                                            c.deesser.shelf_mode = false;
                                        }
                                        if aero_button(
                                            ui,
                                            "High Shelf (Wide)",
                                            BtnIcon::None,
                                            if c.deesser.shelf_mode { BtnTone::Blue } else { BtnTone::Neutral },
                                            c.deesser.shelf_mode,
                                            118.0,
                                        )
                                        .on_hover_text("Tames everything above Center frequency together — great for bright mics with sharp 8–12 kHz 's' harmonics.")
                                        .clicked()
                                        {
                                            c.deesser.shelf_mode = true;
                                        }
                                    });
                                });
                                row(ui, "Voice-aware mode", |ui| {
                                    aero_toggle_switch(
                                        ui,
                                        &mut c.deesser.smart_detect,
                                        "Smart sibilance detection (recommended)",
                                        false,
                                        Some("Compares high-frequency sibilance against low-mid vocal body so normal spoken words are never muffled or cut, at any mic distance."),
                                    );
                                });
                                row(ui, "Audition", |ui| {
                                    let aud = c.deesser.audition;
                                    if aero_button(
                                        ui,
                                        if aud { "Solo Sibilance: ON" } else { "Listen to Sibilance Band" },
                                        BtnIcon::Headphones,
                                        if aud { BtnTone::Amber } else { BtnTone::Neutral },
                                        aud,
                                        186.0,
                                    )
                                    .on_hover_text("Hear ONLY the detected sibilance band so you can sweep Frequency right onto harsh 's'/'sh' sounds")
                                    .clicked()
                                    {
                                        c.deesser.audition = !aud;
                                        if c.deesser.audition {
                                            c.deesser.enabled = true;
                                        }
                                    }
                                });
                            });
                            if c.deesser.freq < 4500.0 {
                                ui.add_space(4.0);
                                ui.label(
                                    RichText::new("Tip: 2–4.5 kHz is core speech clarity — setting Center frequency below 4.5 kHz can dull normal talking. Most 's'/'sh' sibilance sits at 5.5–8.5 kHz.")
                                        .color(th.warn_text)
                                        .size(11.0),
                                );
                            }
                            ui.add_space(6.0);
                            win7_gr_bar(ui, m.deesser, c.deesser.max_reduction_db.max(1.0), mstyle);
                        });
                        ui.add_space(card_gap);
                        win7_card(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(RichText::new("Smart De-Breath Attenuator").color(th.heading).strong().size(12.5));
                            ui.add_space(4.0);
                            params(ui, "de_br", |ui| {
                                row(ui, "De-Breath", |ui| {
                                    aero_toggle_switch(
                                        ui,
                                        &mut c.deesser.debreath_enabled,
                                        "Soften loud inhales between phrases",
                                        false,
                                        Some("Detects sustained unvoiced breath air (~1.5–4 kHz without voiced chest fundamentals) and smoothly softens loud inhales without chopping words or quick consonants."),
                                    );
                                });
                                if c.deesser.debreath_enabled {
                                    pct_slider_def(
                                        ui,
                                        "De-Breath strength",
                                        &mut c.deesser.debreath_amount,
                                        defs.deesser.debreath_amount,
                                        "How much loud inhales are attenuated (45–65% keeps natural human phrasing without distracting gasps).",
                                    );
                                }
                            });
                            if c.deesser.debreath_enabled {
                                ui.add_space(6.0);
                                win7_bar(ui, "De-Breath reduction", m.debreath, 14.0, BtnTone::Blue, format!("-{:.1} dB", m.debreath), mstyle);
                            }
                        });
                        ui.add_space(card_gap);
                        analyzer_mode_bar(ui, &mut self.show_spectrogram);
                        if self.show_spectrogram {
                            spectrogram_plot(ui, &self.spec_cols, &mut self.spec_pixels, &mut self.spec_dirty, &mut self.spec_tex, az_pal, 196.0);
                        } else {
                            deesser_spectrum_plot(ui, &mut c.deesser, &self.pre_spec, &self.post_spec, az);
                        }
                    }
                    ModuleKind::Eq => {
                        let sel_idx = self.selected_eq_band.min(c.eq.bands.len().saturating_sub(1));
                        self.selected_eq_band = sel_idx;
                        let sel_band = c.eq.bands[sel_idx];
                        let sel_uses_gain = band_uses_gain(sel_band.kind);
                        let is_solo = c.eq.solo == Some(sel_idx as u8);
                        let narrow_eq_bar = ui.available_width() < 590.0;
                        let band_hud = if !sel_uses_gain {
                            if narrow_eq_bar {
                                if is_solo {
                                    format!("SOLO B{} · {} · {}", sel_idx + 1, sel_band.kind.label(), format_hz_short(sel_band.freq))
                                } else {
                                    format!("B{} · {} · Q {:.1}", sel_idx + 1, format_hz_short(sel_band.freq), sel_band.q)
                                }
                            } else if is_solo {
                                format!(
                                    "SOLO · Band {} ({}) · {} · Q {:.2}",
                                    sel_idx + 1,
                                    sel_band.kind.label(),
                                    format_hz_short(sel_band.freq),
                                    sel_band.q
                                )
                            } else {
                                format!(
                                    "Band {} ({}) · {} · Q {:.2}",
                                    sel_idx + 1,
                                    sel_band.kind.label(),
                                    format_hz_short(sel_band.freq),
                                    sel_band.q
                                )
                            }
                        } else if narrow_eq_bar {
                            if is_solo {
                                format!("SOLO B{} · {} · {:+.1} dB", sel_idx + 1, format_hz_short(sel_band.freq), sel_band.gain_db)
                            } else {
                                format!("B{} · {} · {:+.1} dB · Q {:.1}", sel_idx + 1, format_hz_short(sel_band.freq), sel_band.gain_db, sel_band.q)
                            }
                        } else if is_solo {
                            format!(
                                "SOLO · Band {} ({}) · {} · {:+.1} dB · Q {:.2}",
                                sel_idx + 1,
                                sel_band.kind.label(),
                                format_hz_short(sel_band.freq),
                                sel_band.gain_db,
                                sel_band.q
                            )
                        } else {
                            format!(
                                "Band {} ({}) · {} · {:+.1} dB · Q {:.2}",
                                sel_idx + 1,
                                sel_band.kind.label(),
                                format_hz_short(sel_band.freq),
                                sel_band.gain_db,
                                sel_band.q
                            )
                        };

                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            if aero_button(ui, "Spectrum", BtnIcon::None, if !self.show_spectrogram { BtnTone::Blue } else { BtnTone::Neutral }, !self.show_spectrogram, 78.0).clicked() {
                                self.show_spectrogram = false;
                            }
                            if aero_button(ui, "Spectrogram", BtnIcon::None, if self.show_spectrogram { BtnTone::Blue } else { BtnTone::Neutral }, self.show_spectrogram, 94.0)
                                .on_hover_text("Scrolling frequency-over-time heatmap to spot hum, fan tone, and sibilance")
                                .clicked()
                            {
                                self.show_spectrogram = true;
                            }
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.spacing_mut().item_spacing.x = 5.0;
                                let tbl_lbl = if self.eq_table_view { "Card View" } else { "All Bands" };
                                if aero_button(ui, tbl_lbl, BtnIcon::None, if self.eq_table_view { BtnTone::Blue } else { BtnTone::Neutral }, self.eq_table_view, 74.0)
                                    .on_hover_text("Toggle between compact 5-band cards and the full 5-row EQ slider table")
                                    .clicked()
                                {
                                    self.eq_table_view = !self.eq_table_view;
                                }
                                let (h_bg, h_bdr, h_col) = if is_solo {
                                    (th.banner_warn_bg, th.banner_warn_border, th.warn_text)
                                } else {
                                    (th.banner_info_bg, th.banner_info_border, th.heading)
                                };
                                paint_mono_pill_badge(
                                    ui,
                                    &band_hud,
                                    h_bg,
                                    h_bdr,
                                    h_col,
                                    Some("Active EQ band readout — click any band orb or card to switch"),
                                );
                            });
                        });
                        ui.add_space(4.0);

                        let eq_plot_h = if compact { 226.0 } else { 252.0 };
                        if self.show_spectrogram {
                            spectrogram_plot(ui, &self.spec_cols, &mut self.spec_pixels, &mut self.spec_dirty, &mut self.spec_tex, az_pal, eq_plot_h);
                        } else {
                            response_plot(
                                ui,
                                c,
                                &self.pre_spec,
                                &self.post_spec,
                                &mut self.dragging_eq,
                                Some(&mut self.selected_eq_band),
                                Some(&m.eq_dyn_db),
                                true,
                                az,
                                eq_plot_h,
                            );
                        }
                        ui.label(
                            RichText::new("Tip: drag glass orbs · scroll wheel adjusts Q · right-click solos a band · double-click resets gain")
                                .color(th.text_muted)
                                .size(11.0),
                        );
                        ui.add_space(card_gap);

                        win7_card(ui, |ui| {
                            ui.set_width(ui.available_width());
                            if self.eq_table_view {
                                eq_bands(ui, &mut c.eq, &defs.eq);
                            } else {
                                eq_band_cards_and_editor(ui, &mut c.eq, &defs.eq, &mut self.selected_eq_band, &m.eq_dyn_db);
                            }
                        });
                        ui.add_space(card_gap);
                        if ui.available_width() >= 660.0 {
                            ui.columns(3, |cols| {
                                aero_vocal_macro_card(
                                    &mut cols[0],
                                    "Vocal Clarity (De-Mud)",
                                    &mut c.eq.clarity_enabled,
                                    &mut c.eq.clarity,
                                    defs.eq.clarity,
                                    BtnTone::Blue,
                                    "Clears hollow room mud (~320 Hz) and lifts crisp consonant articulation (~3.2 kHz + gentle air) so speech stays clear even 10 inches away. Drag bar, scroll wheel, or double-click to reset.",
                                );
                                aero_vocal_macro_card(
                                    &mut cols[1],
                                    "Vocal Warmth (Tube)",
                                    &mut c.eq.warmth_enabled,
                                    &mut c.eq.warmth,
                                    defs.eq.warmth,
                                    BtnTone::Amber,
                                    "Zero-latency 1st-order ADAA anti-aliased tape/tube warmth — adds smooth harmonic broadcast richness without aliasing or changing baseline loudness. Drag bar, scroll wheel, or double-click to reset.",
                                );
                                aero_vocal_macro_card(
                                    &mut cols[2],
                                    "Proximity Bass (Sub)",
                                    &mut c.eq.sub_bass_enabled,
                                    &mut c.eq.sub_bass,
                                    defs.eq.sub_bass,
                                    BtnTone::Green,
                                    "Voiced-only Sub-Harmonic Proximity Bass Exciter (58–160 Hz) — adds natural close-mic radio chest depth to thin headsets or distant mics without boosting sibilance or noise.",
                                );
                            });
                        } else {
                            ui.columns(2, |cols| {
                                aero_vocal_macro_card(
                                    &mut cols[0],
                                    "Vocal Clarity (De-Mud & Presence)",
                                    &mut c.eq.clarity_enabled,
                                    &mut c.eq.clarity,
                                    defs.eq.clarity,
                                    BtnTone::Blue,
                                    "Clears hollow room mud (~320 Hz) and lifts crisp consonant articulation (~3.2 kHz + gentle air) so speech stays clear even 10 inches away. Drag bar, scroll wheel, or double-click to reset.",
                                );
                                aero_vocal_macro_card(
                                    &mut cols[1],
                                    "Vocal Warmth (Tape / Tube)",
                                    &mut c.eq.warmth_enabled,
                                    &mut c.eq.warmth,
                                    defs.eq.warmth,
                                    BtnTone::Amber,
                                    "Zero-latency 1st-order ADAA anti-aliased tape/tube warmth — adds smooth harmonic broadcast richness without aliasing or changing baseline loudness. Drag bar, scroll wheel, or double-click to reset.",
                                );
                            });
                            ui.add_space(card_gap);
                            aero_vocal_macro_card(
                                ui,
                                "Proximity Bass (Voiced Sub-Harmonic Exciter)",
                                &mut c.eq.sub_bass_enabled,
                                &mut c.eq.sub_bass,
                                defs.eq.sub_bass,
                                BtnTone::Green,
                                "Voiced-only Sub-Harmonic Proximity Bass Exciter (58–160 Hz) — adds natural close-mic radio chest depth to thin headsets or distant mics without boosting sibilance or noise.",
                            );
                        }
                        ui.add_space(card_gap);
                        // Opt-in Creative Voice FX card (compact single row when off -> zero clutter for broadcast users)
                        win7_card(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                aero_toggle_switch(
                                    ui,
                                    &mut c.voice_fx.enabled,
                                    "Creative Voice FX (Opt-in: Radio / Pitch / Subtle Room Air)",
                                    true,
                                    Some("Optional lightweight zero-bloat voice effects placed right before the safety limiter (0% CPU when off)."),
                                );
                                if c.voice_fx.enabled && c.voice_fx.mode != VoiceFxMode::Off {
                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                        paint_pill_badge(
                                            ui,
                                            c.voice_fx.mode.label(),
                                            th.banner_warn_bg,
                                            th.banner_warn_border,
                                            th.warn_text,
                                            Some("Creative Voice FX is currently active on your mic output"),
                                        );
                                    });
                                }
                            });
                            if c.voice_fx.enabled {
                                ui.add_space(5.0);
                                params(ui, "vfx_params", |ui| {
                                    row(ui, "Effect mode", |ui| {
                                        ui.horizontal_wrapped(|ui| {
                                            ui.spacing_mut().item_spacing = vec2(4.0, 3.0);
                                            for mode in VoiceFxMode::ALL {
                                                let sel = c.voice_fx.mode == mode;
                                                if aero_button(
                                                    ui,
                                                    mode.label(),
                                                    BtnIcon::None,
                                                    if sel { BtnTone::Blue } else { BtnTone::Neutral },
                                                    sel,
                                                    118.0,
                                                )
                                                .clicked()
                                                {
                                                    c.voice_fx.mode = mode;
                                                }
                                            }
                                        });
                                    });
                                    if c.voice_fx.mode != VoiceFxMode::Off {
                                        pct_slider_def(
                                            ui,
                                            "Wet / dry mix",
                                            &mut c.voice_fx.mix,
                                            defs.voice_fx.mix,
                                            "Blend between your normal voice (0%) and the active effect (100%).",
                                        );
                                        match c.voice_fx.mode {
                                            VoiceFxMode::Radio => {
                                                pct_slider_def(
                                                    ui,
                                                    "Radio grit",
                                                    &mut c.voice_fx.radio_grit,
                                                    defs.voice_fx.radio_grit,
                                                    "Walkie-talkie / comms saturation grit and squelch crunch.",
                                                );
                                            }
                                            VoiceFxMode::Pitch => {
                                                slider_def(
                                                    ui,
                                                    "Pitch shift",
                                                    &mut c.voice_fx.pitch_semitones,
                                                    -12.0..=12.0,
                                                    " st",
                                                    false,
                                                    defs.voice_fx.pitch_semitones,
                                                    "Real-time pitch shift in semitones (-12 = octave down, +12 = octave up).",
                                                );
                                            }
                                            VoiceFxMode::RoomAir => {
                                                pct_slider_def(
                                                    ui,
                                                    "Air decay",
                                                    &mut c.voice_fx.reverb_decay,
                                                    defs.voice_fx.reverb_decay,
                                                    "Length of the subtle high-passed vocal studio air tail.",
                                                );
                                            }
                                            VoiceFxMode::Off => {}
                                        }
                                    }
                                });
                            }
                        });
                    }
                    ModuleKind::Compressor => {
                        win7_card(ui, |ui| {
                            ui.set_width(ui.available_width());
                            aero_toggle_switch(
                                ui,
                                &mut c.compressor.leveler_enabled,
                                "VAD-Gated Auto-Leveler (K-Weighted LUFS Vocal Rider)",
                                true,
                                Some("Slowly rides gain toward your ITU-R BS.1770 K-weighted target loudness ONLY during voice — fast downward cut on shouts, freezes during silence, and gently drifts back to 0 dB during long pauses."),
                            );
                            if c.compressor.leveler_enabled {
                                ui.add_space(4.0);
                                params(ui, "lev", |ui| {
                                    slider_def(ui, "Target loudness", &mut c.compressor.leveler_target_lufs, -24.0..=-10.0, " LUFS", false, defs.compressor.leveler_target_lufs, "Desired speaking loudness (-18 to -14 LUFS is ideal for Discord / streams).");
                                    slider_def(ui, "Max boost", &mut c.compressor.leveler_max_boost_db, 0.0..=24.0, " dB", false, defs.compressor.leveler_max_boost_db, "Maximum gain boost when you lean back (up to 10+ inches) or speak softly.");
                                    slider_def(ui, "Max cut", &mut c.compressor.leveler_max_cut_db, 0.0..=18.0, " dB", false, defs.compressor.leveler_max_cut_db, "Maximum gain reduction when you lean close or speak loudly.");
                                    pct_slider_def(ui, "Ride speed", &mut c.compressor.leveler_speed, defs.compressor.leveler_speed, "How quickly the vocal rider adjusts gain (35–55% sounds invisible and smooth).");
                                });
                                ui.add_space(4.0);
                                let bar_span = c.compressor.leveler_max_boost_db.max(c.compressor.leveler_max_cut_db).max(18.0);
                                win7_bipolar_bar(ui, "Auto-leveler gain", live_leveler_db, bar_span, mstyle);
                            }
                            ui.add_space(5.0);
                            ui.separator();
                            ui.add_space(4.0);
                            aero_toggle_switch(
                                ui,
                                &mut c.compressor.upward_enabled,
                                "VAD-Gated Upward Compression (Whisper / Quiet Syllable Lift)",
                                true,
                                Some("Gently boosts quiet spoken syllables and trailing consonants (-52 to -20 dBFS) ONLY during confirmed speech — never lifts room noise."),
                            );
                            if c.compressor.upward_enabled {
                                ui.add_space(4.0);
                                params(ui, "upcomp", |ui| {
                                    pct_slider_def(
                                        ui,
                                        "Upward lift",
                                        &mut c.compressor.upward_amount,
                                        defs.compressor.upward_amount,
                                        "How aggressively quiet syllables are lifted toward conversational level (35–60% is transparent).",
                                    );
                                    slider_def(
                                        ui,
                                        "Max lift cap",
                                        &mut c.compressor.upward_max_boost_db,
                                        0.0..=16.0,
                                        " dB",
                                        false,
                                        defs.compressor.upward_max_boost_db,
                                        "Maximum upward boost applied to soft speech.",
                                    );
                                });
                                ui.add_space(4.0);
                                win7_bar(
                                    ui,
                                    "Upward syllable lift",
                                    m.upward_boost,
                                    c.compressor.upward_max_boost_db.max(4.0),
                                    BtnTone::Green,
                                    format!("+{:.1} dB", m.upward_boost),
                                    mstyle,
                                );
                            }
                        });
                        ui.add_space(card_gap);
                        win7_card(ui, |ui| {
                            let card_w = ui.available_width();
                            ui.set_width(card_w);
                            let side_by_side = card_w >= 520.0;
                            let render_controls = |ui: &mut Ui, c: &mut ChainSettings| {
                                ui.spacing_mut().slider_width = if side_by_side {
                                    (card_w - 375.0).clamp(110.0, 210.0)
                                } else {
                                    (card_w - 170.0).clamp(110.0, 240.0)
                                };
                                params(ui, "comp", |ui| {
                                    slider_def(ui, "Threshold", &mut c.compressor.threshold_db, -60.0..=0.0, " dB", false, defs.compressor.threshold_db, "Peaks louder than this level get compressed to even out your volume.");
                                    slider_def(ui, "Ratio", &mut c.compressor.ratio, 1.0..=20.0, " : 1", true, defs.compressor.ratio, "Strength of compression (2.5–4:1 is ideal for voice).");
                                    slider_def(ui, "Soft knee", &mut c.compressor.knee_db, 0.0..=24.0, " dB", false, defs.compressor.knee_db, "Smooths the transition around the threshold for transparent vocal compression.");
                                    slider_def(ui, "Sidechain HPF", &mut c.compressor.sc_hpf_hz, 0.0..=250.0, " Hz", false, defs.compressor.sc_hpf_hz, "Ignores low rumble/plosives below this cutoff in the detector so desk bumps don't pump your voice (< 20 Hz = Off).");
                                    slider_def(ui, "Attack", &mut c.compressor.attack_ms, 0.1..=100.0, " ms", true, defs.compressor.attack_ms, "How fast the compressor clamps down on loud syllables.");
                                    slider_def(ui, "Release", &mut c.compressor.release_ms, 10.0..=1000.0, " ms", true, defs.compressor.release_ms, "How quickly gain recovers after a loud syllable.");
                                    pct_slider_def(ui, "RMS / Opto blend", &mut c.compressor.rms_mix, defs.compressor.rms_mix, "0% = snappy peak detector; 100% = smooth 25 ms RMS/opto vocal leveling.");
                                    pct_slider_def(ui, "Parallel mix", &mut c.compressor.wet_mix, defs.compressor.wet_mix, "100% = full compression; 60–85% blends dry vocal punch back in (parallel compression).");
                                    let eff_makeup = dsp::compressor_effective_makeup_db(&c.compressor);
                                    row(ui, "Auto-makeup", |ui| {
                                        let auto_label = if c.compressor.auto_makeup {
                                            format!("Auto (+{eff_makeup:.1} dB active)")
                                        } else {
                                            "Auto (off — using manual makeup)".to_string()
                                        };
                                        aero_toggle_switch(
                                            ui,
                                            &mut c.compressor.auto_makeup,
                                            &auto_label,
                                            false,
                                            Some("Automatically computes makeup gain from Threshold & Ratio (capped at +12 dB), replacing manual Makeup gain while enabled."),
                                        );
                                    });
                                    let auto_on = c.compressor.auto_makeup;
                                    let makeup_tip = if auto_on {
                                        format!(
                                            "Disabled while Auto-makeup is ON (Auto-makeup computes +{eff_makeup:.1} dB automatically). Turn Auto-makeup OFF to adjust manual makeup gain."
                                        )
                                    } else {
                                        "Manual post-compressor output boost (active when Auto-makeup is OFF; Auto-makeup computes makeup gain automatically when enabled).".to_string()
                                    };
                                    let th = pal(ui);
                                    let modified = !auto_on && (c.compressor.makeup_db - defs.compressor.makeup_db).abs() > 0.05;
                                    let lbl_txt = if auto_on {
                                        RichText::new("Makeup gain").color(th.text_muted)
                                    } else if modified {
                                        RichText::new("• Makeup gain").color(th.heading)
                                    } else {
                                        RichText::new("Makeup gain").color(th.text)
                                    };
                                    ui.label(lbl_txt).on_hover_text(if modified {
                                        format!("{makeup_tip}\nModified from default ({:.1} dB) — double-click slider to reset.", defs.compressor.makeup_db)
                                    } else {
                                        makeup_tip.clone()
                                    });
                                    let mut shown_makeup = if auto_on { eff_makeup } else { c.compressor.makeup_db };
                                    let resp = ui
                                        .add_enabled(
                                            !auto_on,
                                            egui::Slider::new(&mut shown_makeup, 0.0..=24.0)
                                                .suffix(" dB")
                                                .max_decimals(1),
                                        )
                                        .on_disabled_hover_text(makeup_tip.clone())
                                        .on_hover_text(format!("{makeup_tip}\n(Double-click to reset to {:.1} dB)", defs.compressor.makeup_db));
                                    if !auto_on {
                                        c.compressor.makeup_db = shown_makeup;
                                        if resp.double_clicked() {
                                            c.compressor.makeup_db = defs.compressor.makeup_db;
                                        }
                                    }
                                    ui.end_row();
                                });
                                ui.add_space(8.0);
                                win7_gr_bar(ui, m.compressor, 24.0, mstyle);
                            };
                            let render_plot = |ui: &mut Ui, c: &mut ChainSettings| {
                                let comp_snap = c.compressor;
                                transfer_plot_dual(
                                    ui,
                                    "Compressor Transfer Curve (drag to set threshold)",
                                    m.compressor_in_db,
                                    -60.0,
                                    |db| dsp::compressor_transfer_db(db, &comp_snap),
                                    None::<fn(f32) -> f32>,
                                    Some((&mut c.compressor.threshold_db, -60.0..=0.0)),
                                    az,
                                );
                            };
                            if side_by_side {
                                ui.horizontal_top(|ui| {
                                    ui.vertical(|ui| render_controls(ui, c));
                                    ui.add_space(14.0);
                                    render_plot(ui, c);
                                });
                            } else {
                                render_controls(ui, c);
                                ui.add_space(8.0);
                                render_plot(ui, c);
                            }
                        });
                        ui.add_space(card_gap);
                        win7_card(ui, |ui| {
                            ui.set_width(ui.available_width());
                            aero_toggle_switch(
                                ui,
                                &mut c.compressor.multiband_enabled,
                                "3-Band Broadcast Multiband Compressor (Low / Mid / High)",
                                true,
                                Some("Phase-coherent 4th-order Linkwitz-Riley 3-band dynamics — controls boomy lows, steady vocal mids, and crisp highs independently without broadband pumping."),
                            );
                            if c.compressor.multiband_enabled {
                                ui.add_space(5.0);
                                params(ui, "mb3", |ui| {
                                    pct_slider_def(
                                        ui,
                                        "Multiband depth",
                                        &mut c.compressor.mb_amount,
                                        defs.compressor.mb_amount,
                                        "Overall compression ratio across Low, Mid, and High bands (45–65% gives classic broadcast radio polish).",
                                    );
                                    slider_def(
                                        ui,
                                        "Low/Mid split",
                                        &mut c.compressor.mb_low_hz,
                                        100.0..=600.0,
                                        " Hz",
                                        true,
                                        defs.compressor.mb_low_hz,
                                        "Crossover between chest/proximity bass and core vocal mids (220–280 Hz recommended).",
                                    );
                                    slider_def(
                                        ui,
                                        "Mid/High split",
                                        &mut c.compressor.mb_high_hz,
                                        1200.0..=8000.0,
                                        " Hz",
                                        true,
                                        defs.compressor.mb_high_hz,
                                        "Crossover between vocal mids and upper presence/air (2.8–4.0 kHz recommended).",
                                    );
                                    slider_def(
                                        ui,
                                        "Low band trim",
                                        &mut c.compressor.mb_low_trim_db,
                                        -6.0..=6.0,
                                        " dB",
                                        false,
                                        defs.compressor.mb_low_trim_db,
                                        "Output level trim for the Low band.",
                                    );
                                    slider_def(
                                        ui,
                                        "Mid band trim",
                                        &mut c.compressor.mb_mid_trim_db,
                                        -6.0..=6.0,
                                        " dB",
                                        false,
                                        defs.compressor.mb_mid_trim_db,
                                        "Output level trim for the Mid band.",
                                    );
                                    slider_def(
                                        ui,
                                        "High band trim",
                                        &mut c.compressor.mb_high_trim_db,
                                        -6.0..=6.0,
                                        " dB",
                                        false,
                                        defs.compressor.mb_high_trim_db,
                                        "Output level trim for the High band.",
                                    );
                                });
                                ui.add_space(5.0);
                                ui.columns(3, |cols| {
                                    win7_bar(&mut cols[0], "Low GR", m.mb_gr[0], 18.0, BtnTone::Amber, format!("-{:.1} dB", m.mb_gr[0]), mstyle);
                                    win7_bar(&mut cols[1], "Mid GR", m.mb_gr[1], 18.0, BtnTone::Blue, format!("-{:.1} dB", m.mb_gr[1]), mstyle);
                                    win7_bar(&mut cols[2], "High GR", m.mb_gr[2], 18.0, BtnTone::Green, format!("-{:.1} dB", m.mb_gr[2]), mstyle);
                                });
                            }
                        });
                        ui.add_space(card_gap + 2.0);
                        gr_history_plot(ui, "Compressor Gain Reduction History (last 6s)", &self.history.compressor_gr, 24.0, az);
                    }
                    ModuleKind::Limiter => {
                        win7_card(ui, |ui| {
                            ui.set_width(ui.available_width());
                            params(ui, "lim", |ui| {
                                slider_def(ui, "Output ceiling", &mut c.limiter.ceiling_db, -12.0..=0.0, " dB", false, defs.limiter.ceiling_db, "Hard maximum output level — your mic will never clip past this ceiling (or drag the red line below).");
                                slider_def(ui, "Release", &mut c.limiter.release_ms, 10.0..=500.0, " ms", true, defs.limiter.release_ms, "How quickly the limiter recovers after catching a shout or peak (auto-fast on brief transients).");
                                row(ui, "True-Peak (ISP)", |ui| {
                                    aero_toggle_switch(
                                        ui,
                                        &mut c.limiter.true_peak,
                                        "4x Oversampled Inter-Sample Peak detection (0 ms extra latency)",
                                        false,
                                        Some("Prevents inter-sample clipping after Opus/AAC encoding in Discord and OBS using 4x cubic interpolation inside the existing 1.5 ms lookahead."),
                                    );
                                });
                                row(ui, "Pre-Limiter Clipper", |ui| {
                                    aero_toggle_switch(
                                        ui,
                                        &mut c.limiter.soft_clip_enabled,
                                        "Analog Soft Clipper before brick-wall limiter",
                                        false,
                                        Some("Transparently shaves fast consonant and laugh transients with a smooth -4 dB soft knee right below ceiling so the limiter pumps less and voice stays punchier."),
                                    );
                                });
                                if c.limiter.soft_clip_enabled {
                                    slider_def(
                                        ui,
                                        "Soft-clip drive",
                                        &mut c.limiter.soft_clip_drive_db,
                                        0.0..=12.0,
                                        " dB",
                                        false,
                                        defs.limiter.soft_clip_drive_db,
                                        "Drive into the pre-limiter soft clipper (2–4 dB gives transparent vocal loudness boost).",
                                    );
                                }
                            });
                            if c.limiter.soft_clip_enabled {
                                ui.add_space(6.0);
                                win7_bar(ui, "Soft-Clip transient shave", m.soft_clip, 12.0, BtnTone::Amber, format!("-{:.1} dB", m.soft_clip), mstyle);
                            }
                            ui.add_space(8.0);
                            win7_gr_bar(ui, m.limiter, 12.0, mstyle);
                        });
                        ui.add_space(card_gap + 2.0);
                        limiter_scope_plot(ui, &self.history.post_db, &self.history.limiter_gr, &mut c.limiter.ceiling_db, az);
                    }
                }
                if start_np_learn {
                    self.cancel_calibration();
                    self.shared.stop_loop();
                    self.shared.cancel_voiceprint_enroll();
                    if self.engine.is_none() {
                        self.start();
                    }
                    if self.engine.is_some() {
                        self.shared.start_noise_print_learn();
                    }
                }
                if cancel_np_learn {
                    self.shared.cancel_noise_print_learn();
                }
                if clear_np {
                    self.config.noise_profile = None;
                    self.config.noise_profile_gain_db = None;
                    self.config.chain.noise.noise_print_enabled = false;
                    self.shared.publish_noise_profile(None, None);
                    self.show_notice("Cleared learned room noise fingerprint.");
                }
                if aec_ref_dev != self.config.aec_ref_device {
                    self.config.aec_ref_device = aec_ref_dev;
                    self.sync_device_names();
                    sync_aec = true;
                }
                if sync_aec {
                    self.sync_aec_live();
                }
                if start_vp_enroll {
                    self.cancel_calibration();
                    self.shared.stop_loop();
                    self.shared.cancel_noise_print_learn();
                    self.vp_last_error = None;
                    if self.engine.is_none() {
                        self.start();
                    }
                    if self.engine.is_some() {
                        self.shared.start_voiceprint_enroll();
                    }
                }
                if cancel_vp_enroll {
                    self.shared.cancel_voiceprint_enroll();
                }
                if clear_vp {
                    self.shared.cancel_voiceprint_enroll();
                    self.config.voiceprint_profile = None;
                    self.config.chain.voiceprint.enabled = false;
                    self.shared.set_voiceprint_profile(None);
                    self.vp_last_error = None;
                    self.show_notice("Cleared enrolled voiceprint profile.");
                }
            });
        });

        if show_flow {
            ui.add_space(6.0);
            self.signal_flow_strip(ui, flow_h);
        }
    }

    /// Always-visible horizontal signal chain strip pinned at the bottom of the central pane.
    fn signal_flow_strip(&mut self, ui: &mut Ui, height: f32) {
        let th = pal(ui);
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
        let p = ui.painter();
        paint_vgrad(p, rect, th.flow_top, th.flow_bot);
        p.rect_stroke(rect, CornerRadius::same(5), Stroke::new(1.0, th.border), StrokeKind::Inside);
        p.line_segment(
            [pos2(rect.left() + 4.0, rect.top() + 1.5), pos2(rect.right() - 4.0, rect.top() + 1.5)],
            Stroke::new(1.0, th.card_sheen),
        );

        p.text(pos2(rect.left() + 10.0, rect.top() + 7.0), Align2::LEFT_TOP, "Live Signal Flow", FontId::proportional(10.5), th.heading);
        p.text(
            pos2(rect.right() - 10.0, rect.top() + 7.0),
            Align2::RIGHT_TOP,
            "Click stage (1–7) · Right-click to toggle · Alt+↑/↓ reorder",
            FontId::proportional(10.0),
            th.text_muted,
        );

        let order = self.config.chain.order;
        let inner = Rect::from_min_max(pos2(rect.left() + 8.0, rect.top() + 23.0), pos2(rect.right() - 8.0, rect.bottom() - 6.0));
        let arrow_w = 14.0;
        let tile_w = ((inner.width() - arrow_w * (MODULE_COUNT as f32 - 1.0)) / MODULE_COUNT as f32).max(52.0);

        for (i, kind) in order.iter().copied().enumerate() {
            let x = inner.left() + i as f32 * (tile_w + arrow_w);
            let trect = Rect::from_min_size(pos2(x, inner.top()), vec2(tile_w, inner.height()));
            let resp = ui.interact(trect, ui.scope_id().with(("flow_tile", kind)), Sense::click());
            if resp.clicked() {
                self.selected = kind;
            }
            if resp.secondary_clicked() {
                let next = !self.config.chain.is_enabled(kind);
                *self.config.chain.enabled_mut(kind) = next;
                if kind == ModuleKind::DeEsser && !next {
                    self.config.chain.deesser.audition = false;
                }
                if kind == ModuleKind::Eq && !next {
                    self.config.chain.eq.solo = None;
                }
            }
            if resp.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            let badge_note = self.module_badge(kind).map(|b| format!(" · {b}")).unwrap_or_default();
            let stage_state = if !self.config.chain.is_enabled(kind) {
                "Disabled"
            } else if self.config.chain.bypass {
                "Global Bypass"
            } else {
                "Active"
            };
            let resp = resp.on_hover_text(format!(
                "{}. {} ({stage_state}{badge_note})\nLeft-click: edit · Right-click: enable/disable",
                i + 1,
                title_case(kind)
            ));

            let on = self.config.chain.is_enabled(kind) && !self.config.chain.bypass;
            let sel = self.selected == kind;
            if sel {
                let mid = trect.center().y;
                paint_vgrad(p, Rect::from_min_max(trect.min, pos2(trect.right(), mid)), th.row_sel_t1, th.row_sel_t2);
                paint_vgrad(p, Rect::from_min_max(pos2(trect.left(), mid), trect.max), th.row_sel_b1, th.row_sel_b2);
                p.rect_stroke(trect, CornerRadius::same(4), Stroke::new(1.2, th.accent), StrokeKind::Inside);
                p.rect_stroke(trect.shrink(1.0), CornerRadius::same(3), Stroke::new(1.0, th.row_sel_sheen), StrokeKind::Inside);
            } else if resp.hovered() {
                paint_vgrad(p, trect, th.row_hover_t, th.row_hover_b);
                p.rect_stroke(trect, CornerRadius::same(4), Stroke::new(1.0, th.row_hover_border), StrokeKind::Inside);
            } else if on {
                p.rect(trect, CornerRadius::same(4), th.row_bg, Stroke::new(1.0, th.row_border), StrokeKind::Inside);
            } else {
                p.rect(trect, CornerRadius::same(4), th.row_off_bg, Stroke::new(1.0, th.row_off_border), StrokeKind::Inside);
            }

            let txt_col = if on {
                if sel { th.text_sel } else { th.text }
            } else if sel {
                th.text_muted
            } else {
                th.text_dim
            };
            let title = format!("{}·{}", i + 1, kind.short_label());
            p.text(pos2(trect.center().x, trect.top() + 13.0), Align2::CENTER_CENTER, title, FontId::proportional(11.0), txt_col);

            // Mini live activity bar along bottom of each tile
            let bar_r = Rect::from_min_max(pos2(trect.left() + 6.0, trect.bottom() - 8.5), pos2(trect.right() - 6.0, trect.bottom() - 4.5));
            p.rect_filled(bar_r, CornerRadius::same(2), th.flow_bar_bg);
            if on {
                let act = self.module_activity(kind);
                let eq_active = self.config.chain.eq.bands.iter().any(|b| {
                    b.enabled && (!band_uses_gain(b.kind) || b.gain_db.abs() > 0.1 || b.dyn_range_db.abs() > 0.05)
                })
                    || self.config.chain.eq.clarity_enabled
                    || self.config.chain.eq.warmth_enabled;
                let (fill_col, w_frac) = match kind {
                    ModuleKind::HighPass if self.config.chain.highpass.deplosive_enabled && act > 0.04 => (AERO_AMBER, act.max(0.25)),
                    ModuleKind::HighPass => (AERO_GREEN, 1.0),
                    ModuleKind::Eq => (if eq_active { AERO_CYAN } else { AERO_GREEN.gamma_multiply(0.55) }, if eq_active { 1.0 } else { 0.35 }),
                    ModuleKind::NoiseSuppression => (AERO_GREEN, act),
                    _ => (AERO_AMBER, act),
                };
                let mut fr = bar_r;
                fr.set_width(bar_r.width() * w_frac.clamp(0.0, 1.0));
                p.rect_filled(fr, CornerRadius::same(2), fill_col);
            }

            if i + 1 < MODULE_COUNT {
                p.text(pos2(trect.right() + arrow_w * 0.5, trect.center().y), Align2::CENTER_CENTER, "▸", FontId::proportional(12.0), th.text_muted);
            }
        }
    }

    // -----------------------------------------------------------------------
    // Compact Windows 7 Desktop Gadget Mini-Mode 2.0 (Pin, Slim HUD, Presets, Clip Alert)
    // -----------------------------------------------------------------------
    fn mini_ui(&mut self, ui: &mut Ui) {
        let th = pal(ui);
        let dark = th.dark;
        let running = self.engine.is_some();
        let (glass_rgb, glass_op, glass_sheen) = self.glass_style();
        let mstyle = self.config.meter_style;
        let slim = self.config.mini_slim_bar;

        egui::Panel::top("mini_top")
            .frame(egui::Frame::new().fill(Color32::TRANSPARENT).inner_margin(0))
            .show_separator_line(false)
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                let title_h = 30.0;
                let (title_rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), title_h), Sense::hover());
                paint_translucent_aero_glass(ui.painter(), title_rect, glass_rgb, glass_op, glass_sheen, dark);

                let cap_right = title_rect.right() - 7.0;
                let close_w = 44.0;
                let std_w = 28.0;
                let cap_h = 21.0;
                let cap_top = title_rect.top() + 1.0;
                let close_rect = Rect::from_min_size(pos2(cap_right - close_w, cap_top), vec2(close_w, cap_h));
                let exp_rect = Rect::from_min_size(pos2(close_rect.left() - std_w - 1.0, cap_top), vec2(std_w, cap_h));
                let slim_rect = Rect::from_min_size(pos2(exp_rect.left() - std_w - 1.0, cap_top), vec2(std_w, cap_h));
                let pin_rect = Rect::from_min_size(pos2(slim_rect.left() - std_w - 1.0, cap_top), vec2(std_w, cap_h));
                let theme_rect = Rect::from_min_size(pos2(pin_rect.left() - std_w - 1.0, cap_top), vec2(std_w, cap_h));

                let drag_rect = Rect::from_min_max(
                    pos2(title_rect.left() + 6.0, title_rect.top() + 4.0),
                    pos2(theme_rect.left() - 6.0, title_rect.bottom()),
                );
                let drag_resp = ui.interact(drag_rect, ui.scope_id().with("mini_title_drag"), Sense::click_and_drag());
                if drag_resp.drag_started() {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
                }
                if drag_resp.double_clicked() {
                    self.set_mini_mode(ui.ctx(), false);
                }

                let orb_color = if !running {
                    if self.want_running { AERO_AMBER } else { Color32::from_rgb(96, 152, 206) }
                } else if self.config.chain.muted || self.input_clip_until.is_some() {
                    AERO_RED
                } else if self.config.chain.bypass {
                    AERO_AMBER
                } else {
                    Color32::from_rgb(28, 168, 246)
                };
                paint_aero_orb(ui.painter(), pos2(title_rect.left() + 17.0, title_rect.center().y), 8.8, orb_color);

                let title_pos = pos2(title_rect.left() + 32.0, title_rect.center().y);
                let p = ui.painter();
                let lufs_s = self.shared.lufs_short_term.load();
                let state_str = if !running {
                    "Stopped".to_string()
                } else if self.config.chain.muted {
                    "MUTED".to_string()
                } else if self.input_clip_until.is_some() {
                    "CLIP!".to_string()
                } else if self.config.chain.bypass {
                    "Bypassed".to_string()
                } else if lufs_s > -65.0 {
                    format!("Live · {lufs_s:.1} LUFS")
                } else {
                    "Live".to_string()
                };
                let title_txt = format!("Mic Filter · {state_str}");
                let galley = p.layout_no_wrap(title_txt, FontId::proportional(11.5), th.title_text);
                let clip_r = Rect::from_min_max(pos2(title_pos.x - 6.0, title_rect.top()), pos2(theme_rect.left() - 6.0, title_rect.bottom()));
                let glow = Rect::from_min_size(
                    pos2(title_pos.x - 6.0, title_pos.y - galley.size().y * 0.5 - 2.0),
                    galley.size() + vec2(12.0, 4.0),
                ).intersect(clip_r);
                p.rect_filled(glow, CornerRadius::same(7), th.title_glow);
                p.with_clip_rect(clip_r).galley(pos2(title_pos.x, title_pos.y - galley.size().y * 0.5), galley, th.title_text);

                if aero_caption_button(
                    ui,
                    theme_rect,
                    "cap_mini_theme",
                    CaptionKind::ThemeToggle { dark: self.config.dark_mode },
                    Some(if self.config.dark_mode { "Switch to Aero Light Mode" } else { "Switch to Aero Dark Mode" }),
                ) {
                    self.config.match_windows_theme = false;
                    self.config.dark_mode = !self.config.dark_mode;
                    apply_win7_theme(ui.ctx(), self.config.dark_mode);
                    self.last_dark_mode = self.config.dark_mode;
                }
                if aero_caption_button(
                    ui,
                    pin_rect,
                    "cap_mini_pin",
                    CaptionKind::Pin { pinned: self.config.mini_always_on_top },
                    Some(if self.config.mini_always_on_top { "Pinned Always-on-Top (click to unpin)" } else { "Pin Always-on-Top" }),
                ) {
                    self.config.mini_always_on_top = !self.config.mini_always_on_top;
                }
                if aero_caption_button(
                    ui,
                    slim_rect,
                    "cap_mini_slim",
                    CaptionKind::SlimToggle { slim },
                    Some(if slim { "Switch to Full Gadget (with dual meters & presets)" } else { "Collapse to 1-Row Slim HUD Bar" }),
                ) {
                    self.config.mini_slim_bar = !slim;
                }
                if aero_caption_button(ui, exp_rect, "cap_mini_exp", CaptionKind::MiniExpand, Some("Return to Full Window (Ctrl+M)")) {
                    self.set_mini_mode(ui.ctx(), false);
                }
                if aero_caption_button(ui, close_rect, "cap_mini_close", CaptionKind::Close, Some("Close")) {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });

        egui::Panel::bottom("mini_glass_bot")
            .exact_size(5.0)
            .frame(egui::Frame::new().fill(Color32::TRANSPARENT).inner_margin(0))
            .show_separator_line(false)
            .show(ui, |ui| paint_rim_glass(ui.painter(), ui.max_rect(), glass_rgb, glass_op, dark));

        egui::Panel::left("mini_glass_left")
            .exact_size(5.0)
            .frame(egui::Frame::new().fill(Color32::TRANSPARENT).inner_margin(0))
            .show_separator_line(false)
            .show(ui, |ui| paint_rim_glass(ui.painter(), ui.max_rect(), glass_rgb, glass_op, dark));

        egui::Panel::right("mini_glass_right")
            .exact_size(5.0)
            .frame(egui::Frame::new().fill(Color32::TRANSPARENT).inner_margin(0))
            .show_separator_line(false)
            .show(ui, |ui| paint_rim_glass(ui.painter(), ui.max_rect(), glass_rgb, glass_op, dark));

        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(th.sidebar_bg).inner_margin(egui::Margin::symmetric(8, 6)))
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing = vec2(4.0, 5.0);
                // Row 1: Essential quick controls (+ inline meter in Slim HUD mode)
                ui.horizontal(|ui| {
                    let reconnecting = !running && self.want_running;
                    let (start_lbl, start_tone, start_icon) = if running || reconnecting {
                        ("Stop", BtnTone::Red, BtnIcon::Stop)
                    } else {
                        ("Start", BtnTone::Green, BtnIcon::Play)
                    };
                    if aero_button(ui, start_lbl, start_icon, start_tone, running || reconnecting, 58.0).clicked() {
                        if running || reconnecting {
                            self.stop();
                        } else {
                            self.start();
                        }
                    }

                    let muted = self.config.chain.muted;
                    if aero_button(
                        ui,
                        if muted { "Muted" } else { "Mute" },
                        if muted { BtnIcon::MicMuted } else { BtnIcon::Mic },
                        if muted { BtnTone::Red } else { BtnTone::Neutral },
                        muted,
                        64.0,
                    )
                    .clicked()
                    {
                        self.toggle_mute();
                    }

                    let bypass = self.config.chain.bypass;
                    if aero_button(ui, "Bypass", BtnIcon::None, if bypass { BtnTone::Amber } else { BtnTone::Neutral }, bypass, 52.0)
                        .clicked()
                    {
                        self.toggle_bypass();
                    }

                    let mon = self.config.monitor_enabled;
                    if aero_button(ui, "Mon", BtnIcon::Headphones, if mon { BtnTone::Blue } else { BtnTone::Neutral }, mon, 50.0)
                        .on_hover_text("Toggle headphone Monitor (H)")
                        .clicked()
                    {
                        self.config.monitor_enabled = !mon;
                        self.sync_monitor_live();
                    }

                    if !slim {
                        if aero_button(
                            ui,
                            if self.ab_is_b { "Slot B" } else { "Slot A" },
                            BtnIcon::None,
                            BtnTone::Blue,
                            true,
                            48.0,
                        )
                        .on_hover_text("Toggle between A / B filter chains (Tab)")
                        .clicked()
                        {
                            self.switch_ab(!self.ab_is_b);
                        }
                        if self.input_clip_until.is_some() {
                            paint_pill_badge(ui, "● CLIP", th.banner_err_bg, th.banner_err_border, th.err_text, Some("Raw mic input is clipping — lower OS mic volume or gain"));
                        }
                    } else {
                        if self.input_clip_until.is_some() {
                            paint_pill_badge(ui, "CLIP", th.banner_err_bg, th.banner_err_border, th.err_text, None);
                        }
                        win7_dual_meter(ui, self.meters.output_rms_db, self.meters.output_peak_db, true, false, mstyle);
                    }
                });

                if !slim {
                    // Row 2: Active Preset Switcher inside Mini-Mode
                    let mut pick_preset: Option<String> = None;
                    let mod_star = if self.is_preset_modified() { "*" } else { "" };
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Preset:").color(th.text_muted).size(11.0));
                        let cw = (ui.available_width() - 4.0).max(120.0);
                        let sel_txt = if self.preset_sel.is_empty() {
                            "Choose preset…".to_string()
                        } else {
                            format!("{}{}", self.preset_sel, mod_star)
                        };
                        egui::ComboBox::from_id_salt("mini_presets")
                            .selected_text(sel_txt)
                            .width(cw)
                            .truncate()
                            .show_ui(ui, |ui| {
                                for (name, _) in built_in_presets() {
                                    if ui.selectable_label(self.preset_sel == name, name).clicked() {
                                        pick_preset = Some(name.to_string());
                                    }
                                }
                                if !self.presets.is_empty() {
                                    ui.separator();
                                    for p in self.presets.clone() {
                                        if ui.selectable_label(self.preset_sel == p, &p).clicked() {
                                            pick_preset = Some(p);
                                        }
                                    }
                                }
                            });
                    });
                    if let Some(name) = pick_preset {
                        self.load_preset_by_name(&name);
                    }

                    // Row 3: Compact dual Input + Output Win7 meters
                    ui.horizontal(|ui| {
                        ui.add_sized(vec2(28.0, 20.0), egui::Label::new(RichText::new("IN").color(th.heading).strong().size(11.0)));
                        win7_dual_meter(ui, self.meters.input_rms_db, self.meters.input_peak_db, false, false, mstyle);
                    });
                    ui.horizontal(|ui| {
                        ui.add_sized(vec2(28.0, 20.0), egui::Label::new(RichText::new("OUT").color(th.heading).strong().size(11.0)));
                        win7_dual_meter(ui, self.meters.output_rms_db, self.meters.output_peak_db, true, false, mstyle);
                    });
                }
            });
    }

    // -----------------------------------------------------------------------
    // Floating Click-Through In-Game Status OSD Pill (Secondary Aero Viewport)
    // -----------------------------------------------------------------------
    fn render_osd_viewport(&mut self, ctx: &egui::Context) {
        let th = ThemePalette::get(self.config.dark_mode);
        let running = self.engine.is_some();
        let muted = self.config.chain.muted;
        let bypass = self.config.chain.bypass;
        let clipping = self.input_clip_until.is_some();
        let muted_vad = self.shared.muted_vad.load();
        let ptt = self.config.mute_mode == MuteMode::PushToTalk;
        let out_rms = self.meters.output_rms_db;
        let out_peak = self.meters.output_peak_db;
        let lufs_s = self.shared.lufs_short_term.load();
        let max_gr = self.meters.compressor.max(self.meters.limiter);
        let click_through = self.config.osd_click_through;
        let style = self.config.osd_style;
        let corner = self.config.osd_corner;
        let scale = self.config.osd_scale.clamp(0.75, 1.60);
        let opacity = self.config.osd_opacity.clamp(0.35, 1.0);
        let show_lufs = self.config.osd_show_lufs;
        let show_preset = self.config.osd_show_preset && !self.preset_sel.is_empty();
        let show_gr = self.config.osd_show_gr;
        let app_tag = if self.config.osd_show_app_profile {
            self.last_matched_app_exe.clone()
        } else {
            None
        };
        let preset_tag = if show_preset { Some(self.preset_sel.clone()) } else { None };
        let (glass_rgb, glass_op, glass_sheen) = self.glass_style();
        let eff_glass_op = (glass_op.max(0.55) * opacity).clamp(0.22, 0.98);
        let dark = self.config.dark_mode;

        // Compute dynamic logical OSD dimensions based on style, active badges & scale
        let (base_w, base_h) = match style {
            OsdStyle::Pill => {
                let mut w = 178.0f32;
                if show_lufs { w += 64.0; }
                if show_gr { w += 52.0; }
                if let Some(ref p) = preset_tag {
                    w += (p.len().min(16) as f32 * 6.0 + 18.0).clamp(48.0, 120.0);
                }
                if let Some(ref a) = app_tag {
                    w += (a.len().min(14) as f32 * 6.0 + 16.0).clamp(44.0, 104.0);
                }
                (w, 34.0)
            }
            OsdStyle::VuStrip => {
                let mut w = 264.0f32;
                if show_lufs { w += 58.0; }
                if show_gr { w += 48.0; }
                (w, 26.0)
            }
        };
        let osd_w = (base_w * scale).round();
        let osd_h = (base_h * scale).round();

        let z = ctx.zoom_factor().max(0.5);
        let default_pos = pos2(24.0, 24.0);
        let anchored_pos: Option<[f32; 2]> = if corner != OsdCorner::Custom {
            let [wl, wt, wr, wb] = sys_win::primary_work_area();
            let margin = 16.0;
            let px = match corner {
                OsdCorner::TopLeft | OsdCorner::BottomLeft => wl + margin,
                OsdCorner::TopRight | OsdCorner::BottomRight => (wr - osd_w - margin).max(wl + margin),
                OsdCorner::Custom => default_pos.x,
            };
            let py = match corner {
                OsdCorner::TopLeft | OsdCorner::TopRight => wt + margin,
                OsdCorner::BottomLeft | OsdCorner::BottomRight => (wb - osd_h - margin).max(wt + margin),
                OsdCorner::Custom => default_pos.y,
            };
            Some([px.round(), py.round()])
        } else {
            None
        };
        let reset_pos = self.osd_reset_pos;
        let need_ct_update = (self.osd_click_through_applied != Some(click_through) && self.osd_init_frames < 8)
            || self.osd_init_frames < 4;

        let mut vb = egui::ViewportBuilder::default()
            .with_title("Mic Filter OSD")
            .with_decorations(false)
            .with_transparent(true)
            .with_always_on_top()
            .with_taskbar(false)
            .with_resizable(false)
            .with_mouse_passthrough(click_through)
            .with_inner_size([osd_w / z, osd_h / z]);
        if let Some([ax, ay]) = anchored_pos {
            vb = vb.with_position([ax / z, ay / z]);
        } else if let Some([x, y]) = self.config.osd_pos {
            if x.is_finite() && y.is_finite() && x > -4000.0 && x < 7000.0 && y > -4000.0 && y < 4000.0 {
                vb = vb.with_position([x / z, y / z]);
            }
        } else {
            vb = vb.with_position([default_pos.x / z, default_pos.y / z]);
        }

        let mut new_pos: Option<[f32; 2]> = None;
        let mut osd_closed = false;
        ctx.show_viewport_immediate(egui::ViewportId::from_hash_of("mic_filter_osd"), vb, |ui, _class| {
            let vctx = ui.ctx().clone();
            if vctx.input(|i| i.viewport().close_requested()) {
                osd_closed = true;
            }
            vctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(vec2(osd_w / z, osd_h / z)));
            if need_ct_update {
                vctx.send_viewport_cmd(egui::ViewportCommand::MousePassthrough(click_through));
            }
            if let Some([ax, ay]) = anchored_pos {
                vctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(pos2(ax / z, ay / z)));
            } else if reset_pos {
                vctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(pos2(default_pos.x / z, default_pos.y / z)));
            }
            if !click_through && !reset_pos && anchored_pos.is_none() {
                vctx.input(|i| {
                    if let Some(r) = i.viewport().outer_rect {
                        let p = [(r.min.x * z).round(), (r.min.y * z).round()];
                        if p[0] > -4000.0 && p[1] > -4000.0 {
                            new_pos = Some(p);
                        }
                    }
                });
            }
            egui::CentralPanel::default()
                .frame(egui::Frame::new().fill(Color32::TRANSPARENT).inner_margin(0))
                .show(ui, |ui| {
                    let rect = ui.max_rect();
                    let draggable = !click_through && anchored_pos.is_none();
                    let sense = if draggable { Sense::click_and_drag() } else { Sense::hover() };
                    let resp = ui.interact(rect, ui.scope_id().with("osd_drag"), sense);
                    if draggable && resp.drag_started() {
                        vctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
                    }
                    let p = ui.painter();
                    paint_translucent_aero_glass(p, rect, glass_rgb, eff_glass_op, glass_sheen * opacity, dark);
                    p.rect_stroke(
                        rect,
                        CornerRadius::same(if style == OsdStyle::VuStrip { 6 } else { 8 }),
                        Stroke::new(1.2, th.accent.gamma_multiply(opacity)),
                        StrokeKind::Inside,
                    );

                    let (orb_col, lbl, txt_col) = if !running {
                        (Color32::from_rgb(120, 148, 178), "STOPPED", th.text_muted)
                    } else if muted && muted_vad >= 0.45 {
                        (AERO_RED, "MUTED (!)", th.err_text)
                    } else if muted {
                        (AERO_RED, if ptt { "PTT MUTED" } else { "MUTED" }, th.err_text)
                    } else if clipping {
                        (AERO_RED, "CLIP!", th.err_text)
                    } else if bypass {
                        (AERO_AMBER, "BYPASS", th.warn_text)
                    } else {
                        (AERO_GREEN, if ptt { "PTT LIVE" } else { "LIVE" }, th.ok_text)
                    };
                    let font_sz = (11.0 * scale / z).clamp(8.5, 18.0);
                    let mono_sz = (9.8 * scale / z).clamp(8.0, 16.0);
                    let orb_r = (6.4 * scale / z).clamp(4.0, 11.0);
                    let pad = (8.0 * scale / z).clamp(4.0, 14.0);

                    paint_aero_orb(p, pos2(rect.left() + pad + orb_r, rect.center().y), orb_r, orb_col);
                    let mut left_x = rect.left() + pad + orb_r * 2.0 + 6.0;

                    match style {
                        OsdStyle::Pill => {
                            let g = p.layout_no_wrap(lbl.to_string(), FontId::proportional(font_sz), txt_col);
                            let lbl_w = g.size().x;
                            p.galley(pos2(left_x, rect.center().y - g.size().y * 0.5), g, txt_col);
                            left_x += lbl_w + 8.0;

                            // Mini output meter bar on right edge
                            let meter_w = (46.0 * scale / z).clamp(32.0, 82.0);
                            let mrect = Rect::from_min_max(
                                pos2(rect.right() - meter_w - pad, rect.center().y - 4.0 * scale / z),
                                pos2(rect.right() - pad, rect.center().y + 4.0 * scale / z),
                            );
                            let right_limit = mrect.left() - 6.0;

                            let mut draw_chip = |text: String, col: Color32| {
                                let cg = p.layout_no_wrap(text, FontId::monospace(mono_sz), col);
                                let cw = cg.size().x + 8.0;
                                if left_x + cw <= right_limit {
                                    let crect = Rect::from_min_size(
                                        pos2(left_x, rect.center().y - (cg.size().y + 4.0) * 0.5),
                                        vec2(cw, cg.size().y + 4.0),
                                    );
                                    p.rect(
                                        crect,
                                        CornerRadius::same(4),
                                        th.pill_bg.gamma_multiply(opacity),
                                        Stroke::new(0.8, th.pill_border.gamma_multiply(opacity)),
                                        StrokeKind::Inside,
                                    );
                                    p.galley(pos2(crect.left() + 4.0, crect.center().y - cg.size().y * 0.5), cg, col);
                                    left_x += cw + 4.0;
                                }
                            };
                            if show_lufs {
                                let t = if running && lufs_s > -65.0 { format!("{lufs_s:.1} LU") } else { "— LU".into() };
                                draw_chip(t, th.heading);
                            }
                            if show_gr {
                                let t = if running && max_gr > 0.2 { format!("-{max_gr:.0}dB") } else { "0dB".into() };
                                draw_chip(t, if max_gr > 0.5 { AERO_AMBER } else { th.text_muted });
                            }
                            if let Some(ref pn) = preset_tag {
                                let short: String = pn.chars().take(16).collect();
                                draw_chip(short, th.text);
                            }
                            if let Some(ref app) = app_tag {
                                let short: String = app.chars().take(14).collect();
                                draw_chip(short, th.ok_text);
                            }

                            p.rect_filled(mrect, CornerRadius::same(2), th.track_top);
                            let frac = if running && !muted { ((out_rms + 60.0) / 60.0).clamp(0.0, 1.0) } else { 0.0 };
                            if frac > 0.01 {
                                let mut f = mrect;
                                f.set_width(mrect.width() * frac);
                                p.rect_filled(f, CornerRadius::same(2), if clipping { AERO_RED } else { AERO_GREEN });
                            }
                            p.rect_stroke(mrect, CornerRadius::same(2), Stroke::new(1.0, th.track_border), StrokeKind::Inside);
                        }
                        OsdStyle::VuStrip => {
                            let mut right_x = rect.right() - pad;
                            if show_gr {
                                let t = if running && max_gr > 0.2 { format!("-{max_gr:.0}dB") } else { "0dB".into() };
                                let cg = p.layout_no_wrap(t, FontId::monospace(mono_sz), if max_gr > 0.5 { AERO_AMBER } else { th.text_muted });
                                right_x -= cg.size().x;
                                p.galley(pos2(right_x, rect.center().y - cg.size().y * 0.5), cg, if max_gr > 0.5 { AERO_AMBER } else { th.text_muted });
                                right_x -= 6.0;
                            }
                            if show_lufs {
                                let t = if running && lufs_s > -65.0 { format!("{lufs_s:.1} LU") } else { "— LU".into() };
                                let cg = p.layout_no_wrap(t, FontId::monospace(mono_sz), th.heading);
                                right_x -= cg.size().x;
                                p.galley(pos2(right_x, rect.center().y - cg.size().y * 0.5), cg, th.heading);
                                right_x -= 6.0;
                            }
                            let bar_rect = Rect::from_min_max(
                                pos2(left_x, rect.top() + 5.0 * scale / z),
                                pos2(right_x.max(left_x + 40.0), rect.bottom() - 5.0 * scale / z),
                            );
                            p.rect_filled(bar_rect, CornerRadius::same(3), th.track_top);
                            let rms_f = if running && !muted { ((out_rms + 60.0) / 60.0).clamp(0.0, 1.0) } else { 0.0 };
                            let pk_f = if running && !muted { ((out_peak + 60.0) / 60.0).clamp(0.0, 1.0) } else { 0.0 };
                            if rms_f > 0.01 {
                                let mut fr = bar_rect.shrink(1.0);
                                fr.set_width(fr.width() * rms_f);
                                let col = if clipping || out_peak > -1.0 {
                                    AERO_RED
                                } else if out_rms > -12.0 {
                                    AERO_AMBER
                                } else {
                                    AERO_GREEN
                                };
                                p.rect_filled(fr, CornerRadius::same(2), col);
                            }
                            if pk_f > 0.02 {
                                let px = bar_rect.left() + 1.0 + (bar_rect.width() - 2.0) * pk_f;
                                p.line_segment(
                                    [pos2(px, bar_rect.top() + 1.0), pos2(px, bar_rect.bottom() - 1.0)],
                                    Stroke::new(2.0, WIN_WHITE),
                                );
                            }
                            p.rect_stroke(bar_rect, CornerRadius::same(3), Stroke::new(1.0, th.track_border), StrokeKind::Inside);
                        }
                    }
                });
        });

        if osd_closed {
            self.config.osd_enabled = false;
            self.osd_click_through_applied = None;
            self.osd_init_frames = 0;
            return;
        }
        if reset_pos {
            self.osd_reset_pos = false;
            self.config.osd_pos = None;
        } else if let Some(pos) = new_pos {
            if self.config.osd_pos != Some(pos) {
                self.config.osd_pos = Some(pos);
            }
        }
        if need_ct_update {
            if sys_win::set_window_click_through("Mic Filter OSD", click_through) {
                self.osd_click_through_applied = Some(click_through);
            }
            self.osd_init_frames = self.osd_init_frames.saturating_add(1);
        }
    }

    // -----------------------------------------------------------------------
    // Non-Shifting Floating Aero Glass Toast Overlay (replaces top notice banner)
    // -----------------------------------------------------------------------
    fn render_floating_toast(&mut self, ctx: &egui::Context) {
        let Some((msg, _)) = self.notice.clone() else {
            return;
        };
        let th = ThemePalette::get(self.config.dark_mode);
        let mut dismiss = false;
        egui::Area::new(egui::Id::unique("aero_floating_toast"))
            .order(egui::Order::Foreground)
            .anchor(Align2::RIGHT_BOTTOM, vec2(-18.0, -96.0))
            .show(ctx, |ui| {
                let frame = egui::Frame::new()
                    .fill(th.banner_ok_bg.gamma_multiply(0.96))
                    .stroke(Stroke::new(1.2, th.banner_ok_border))
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(egui::Margin::symmetric(12, 7))
                    .shadow(egui::Shadow {
                        offset: [0, 3],
                        blur: 10,
                        spread: 0,
                        color: Color32::from_rgba_unmultiplied(0, 12, 28, 90),
                    });
                frame.show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(msg).color(th.ok_text).strong().size(12.0));
                        if ui.small_button("×").clicked() {
                            dismiss = true;
                        }
                    });
                });
            });
        if dismiss {
            self.notice = None;
        }
    }

    // -----------------------------------------------------------------------
    // Keyboard Shortcuts & Quick Tips Aero Modal (F1 or Title Bar `?`)
    // -----------------------------------------------------------------------
    fn shortcuts_modal(&mut self, ctx: &egui::Context) {
        if !self.show_shortcuts {
            return;
        }
        let th = ThemePalette::get(self.config.dark_mode);
        let mut open = self.show_shortcuts;
        let mut close_now = false;
        egui::Window::new("Keyboard Shortcuts & Quick Tips")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .min_width(470.0)
            .max_width(470.0)
            .show(ctx, |ui| {
                win7_card(ui, |ui| {
                    ui.set_width((ui.available_width() - 4.0).max(200.0));
                    egui::Grid::new("shortcuts_grid").num_columns(2).spacing([16.0, 5.0]).show(ui, |ui| {
                        let rows = [
                            ("1 – 7", "Jump to filter chain stage 1–7"),
                            ("Alt + ↑ / ↓", "Move selected stage up/down in chain"),
                            ("M / B / H", "Toggle Mute / Bypass / Headphone Monitor"),
                            ("Tab", "Instant A / B filter chain swap"),
                            ("Ctrl + Z / Ctrl + Y", "Undo / Redo filter chain changes"),
                            ("Ctrl + M", "Toggle Desktop Gadget Mini-Mode"),
                            ("Ctrl + + / − / 0", "Zoom UI in / out / reset 100%"),
                            ("F1 / Esc", "Open Shortcuts / Close active modal"),
                            ("Right-click Signal Flow", "Quick enable/disable any DSP stage"),
                            ("Double-click Slider", "Reset parameter to default value"),
                            ("Drag Plot Lines / Orbs", "Directly adjust EQ, De-Esser, VAD, Thresholds & Limiter"),
                        ];
                        for (k, desc) in rows {
                            ui.label(RichText::new(k).font(FontId::monospace(11.0)).strong().color(th.accent));
                            ui.label(RichText::new(desc).color(th.text).size(11.5));
                            ui.end_row();
                        }
                    });
                });
                ui.add_space(6.0);
                ui.label(
                    RichText::new(format!(
                        "Global Hotkeys — Mute: {} ({}) · Bypass: {}",
                        self.config.mute_hotkey.label(),
                        self.config.mute_mode.label(),
                        self.config.bypass_hotkey.label()
                    ))
                    .color(th.text_muted)
                    .size(11.0),
                );
                ui.add_space(8.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if aero_button(ui, "Close", BtnIcon::None, BtnTone::Blue, true, 72.0).clicked() {
                        close_now = true;
                    }
                });
            });
        self.show_shortcuts = open && !close_now;
    }

    // -----------------------------------------------------------------------
    // Discord / OBS Virtual Cable Setup Wizard Modal
    // -----------------------------------------------------------------------
    fn setup_wizard_modal(&mut self, ctx: &egui::Context) {
        if !self.show_wizard {
            return;
        }
        let th = ThemePalette::get(self.config.dark_mode);
        let vb_cable = self.outputs.iter().find(|d| audio::is_virtual_cable_output(&d.name)).cloned();
        let mut open = self.show_wizard;
        let mut apply_and_start = false;
        let mut close_now = false;

        let max_body_h = (ctx.content_rect().height() - 150.0).clamp(180.0, 420.0);
        egui::Window::new("Discord / OBS Setup Wizard")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .min_width(510.0)
            .max_width(510.0)
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().max_height(max_body_h).show(ui, |ui| {
                    ui.label(RichText::new("Route your cleaned microphone into Discord, OBS, Zoom, or games:").color(th.text).strong());
                    ui.add_space(6.0);

                    // Step 1: Virtual Cable detection
                    win7_card(ui, |ui| {
                        ui.set_width((ui.available_width() - 4.0).max(200.0));
                        if let Some(ref cable) = vb_cable {
                            ui.label(RichText::new(format!("✓ Virtual Cable detected: {}", cable.name)).color(th.ok_text).strong());
                            ui.label(RichText::new("Mic Filter can send processed audio directly into this virtual cable.").color(th.text_muted).size(11.5));
                        } else {
                            ui.label(RichText::new("⚠ VB-Audio Virtual Cable was not detected").color(th.warn_text).strong());
                            ui.label(
                                RichText::new("Install the free VB-Audio Virtual Cable (vb-audio.com/Cable), reboot if prompted, then click Rescan below.")
                                    .color(th.text_muted)
                                    .size(11.5),
                            );
                            ui.add_space(4.0);
                            ui.horizontal(|ui| {
                                if aero_button(ui, "Download VB-Cable", BtnIcon::None, BtnTone::Blue, true, 146.0)
                                    .on_hover_text("Open vb-audio.com/Cable in your browser to download the free Virtual Cable driver")
                                    .clicked()
                                {
                                    sys_win::open_url("https://vb-audio.com/Cable/");
                                }
                                if aero_button(ui, "Rescan Audio Devices", BtnIcon::Refresh, BtnTone::Neutral, false, 150.0).clicked() {
                                    self.refresh_devices_and_follow_defaults(false);
                                }
                            });
                        }
                    });

                    ui.add_space(8.0);
                    // Step 2: Pick physical mic & headphones + Live Mic Activity Preview
                    win7_card(ui, |ui| {
                        ui.set_width((ui.available_width() - 4.0).max(200.0));
                        ui.label(RichText::new("1. Choose your physical microphone:").color(th.heading).strong().size(12.0));
                        let phys_mics: Vec<DeviceEntry> = self
                            .inputs
                            .iter()
                            .filter(|d| !d.name.to_ascii_lowercase().contains("cable output"))
                            .cloned()
                            .collect();
                        let mic_changed = device_combo(ui, "wiz_mic", &mut self.wizard_mic, if phys_mics.is_empty() { &self.inputs } else { &phys_mics });
                        if mic_changed && self.engine.is_some() {
                            self.config.input_device = self.wizard_mic.clone();
                            self.sync_device_names();
                            self.start();
                        }
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            if self.engine.is_none() {
                                if aero_button(ui, "Test Mic Live", BtnIcon::Mic, BtnTone::Blue, false, 108.0)
                                    .on_hover_text("Start capturing briefly so you can verify your voice bounces the meter")
                                    .clicked()
                                {
                                    self.config.input_device = self.wizard_mic.clone();
                                    self.sync_device_names();
                                    self.start();
                                }
                                ui.label(RichText::new("Speak to confirm you picked the right mic").color(th.text_muted).size(10.5));
                            } else {
                                ui.label(RichText::new("Live mic:").color(th.ok_text).strong().size(11.0));
                                win7_dual_meter(ui, self.meters.input_rms_db, self.meters.input_peak_db, false, false, self.config.meter_style);
                            }
                        });

                        ui.add_space(6.0);
                        ui.label(RichText::new("2. Choose your headphones for optional Monitor listening:").color(th.heading).strong().size(12.0));
                        let non_cable_outs: Vec<DeviceEntry> = self
                            .outputs
                            .iter()
                            .filter(|d| !audio::is_virtual_cable_output(&d.name))
                            .cloned()
                            .collect();
                        device_combo(ui, "wiz_mon", &mut self.wizard_mon, if non_cable_outs.is_empty() { &self.outputs } else { &non_cable_outs });
                    });

                    ui.add_space(8.0);
                    // Step 3: App-specific Discord / OBS / Zoom checklists
                    win7_card(ui, |ui| {
                        ui.set_width((ui.available_width() - 4.0).max(200.0));
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("3. App Checklist:").color(th.heading).strong().size(12.0));
                            for (idx, lbl) in ["Discord", "OBS Studio", "Zoom / Teams"].iter().enumerate() {
                                let sel = self.wizard_app_tab == idx as u8;
                                if ui.selectable_label(sel, *lbl).clicked() {
                                    self.wizard_app_tab = idx as u8;
                                }
                            }
                        });
                        ui.add_space(3.0);
                        match self.wizard_app_tab {
                            0 => {
                                ui.label(RichText::new("• Voice & Video → Input Device: CABLE Output (VB-Audio Virtual Cable)").size(11.5));
                                ui.label(RichText::new("• Turn OFF: Krisp / Noise Suppression, Echo Cancellation, Automatic Gain Control.").color(th.text_muted).size(11.0));
                                ui.label(RichText::new("• Tip: Enable Screen-Share Isolation (Auto) so whole-screen shares never echo your mic.").color(th.text_muted).size(11.0));
                            }
                            1 => {
                                ui.label(RichText::new("• Settings → Audio → Mic/Auxiliary Audio: CABLE Output (VB-Audio Virtual Cable)").size(11.5));
                                ui.label(RichText::new("• Remove duplicate OBS Noise Suppression / Gate filters to avoid double-processing.").color(th.text_muted).size(11.0));
                                ui.label(RichText::new("• Pro tip: Use Secondary Output (Light Tap) in Devices to feed OBS separately from Discord!").color(th.text_muted).size(11.0));
                            }
                            _ => {
                                ui.label(RichText::new("• Audio Settings → Microphone: CABLE Output (VB-Audio Virtual Cable)").size(11.5));
                                ui.label(RichText::new("• Uncheck 'Automatically adjust microphone volume' (or enable Anti-AGC Lock in Devices).").color(th.text_muted).size(11.0));
                            }
                        }
                    });
                    ui.add_space(5.0);
                    ui.checkbox(&mut self.wizard_run_calib_next, "Run Smart Auto-Calibrate right after finishing (recommended)");
                });

                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let lbl = if vb_cable.is_some() { "Apply & Start" } else { "Save Mic & Close" };
                        if aero_button(ui, lbl, BtnIcon::Play, BtnTone::Green, true, 120.0).clicked() {
                            apply_and_start = true;
                        }
                        if aero_button(ui, "Skip for Now", BtnIcon::None, BtnTone::Neutral, false, 96.0).clicked() {
                            close_now = true;
                        }
                    });
                });
            });

        if apply_and_start {
            let input_changed = self.config.input_device != self.wizard_mic;
            let run_calib = self.wizard_run_calib_next;
            self.config.input_device = self.wizard_mic.clone();
            self.config.monitor_device = self.wizard_mon.clone();
            self.config.setup_done = true;
            self.show_wizard = false;
            self.sync_device_names();
            if input_changed {
                self.clear_clip_warning();
            }
            if let Some(cable) = vb_cable {
                self.config.output_device = Some(cable.id);
                self.sync_device_names();
                self.save_config();
                self.start();
                if self.engine.is_some() {
                    if run_calib {
                        self.start_calibration();
                    } else {
                        self.show_notice("Setup applied — Mic Filter is now routing to Virtual Cable!");
                    }
                }
            } else {
                self.save_config();
                if run_calib {
                    self.start_calibration();
                } else {
                    self.show_notice("Saved microphone selection — install VB-Audio Virtual Cable to route into Discord/OBS.");
                }
            }
        } else if close_now || !open {
            self.config.setup_done = true;
            self.show_wizard = false;
        }
    }

    // -----------------------------------------------------------------------
    // 1-Click Audio Health Diagnostics & Conflict Checker Modal
    // -----------------------------------------------------------------------
    fn diagnostics_modal(&mut self, ctx: &egui::Context) {
        if !self.show_diagnostics {
            return;
        }
        if self.diag_report.is_none() {
            self.run_diagnostics();
        }
        let th = ThemePalette::get(self.config.dark_mode);
        let report = match self.diag_report.clone() {
            Some(r) => r,
            None => return,
        };
        let mut open = self.show_diagnostics;
        let mut close_now = false;
        let mut clicked_action = DiagAction::None;
        let mut do_rescan = false;
        let mut do_copy_report = false;
        let mut do_clear_events = false;
        let mut open_win_sound = false;
        let mut open_classic_sound = false;
        let events_snap: Vec<DiagEvent> = self.diag_events.iter().rev().take(24).cloned().collect();

        let errs = report.items.iter().filter(|i| i.severity == DiagSeverity::Error).count();
        let warns = report.items.iter().filter(|i| i.severity == DiagSeverity::Warn).count();

        let diag_scroll_h = (ctx.content_rect().height() - 200.0).clamp(160.0, 290.0);
        egui::Window::new("Audio Health & Diagnostics")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .min_width(540.0)
            .max_width(540.0)
            .show(ctx, |ui| {
                // Summary header banner
                let (s_bg, s_bdr, s_col, s_txt) = if errs > 0 {
                    (
                        th.banner_err_bg,
                        th.banner_err_border,
                        th.err_text,
                        format!("⚠ {errs} critical issue(s) found — use the 1-click fixes below."),
                    )
                } else if warns > 0 {
                    (
                        th.banner_warn_bg,
                        th.banner_warn_border,
                        th.warn_text,
                        format!("ℹ {warns} recommendation(s) found to optimize latency & clarity."),
                    )
                } else {
                    (
                        th.banner_ok_bg,
                        th.banner_ok_border,
                        th.ok_text,
                        "✓ All audio routing, sample-rate, volume, and DSP checks passed!".into(),
                    )
                };
                egui::Frame::new()
                    .fill(s_bg)
                    .stroke(Stroke::new(1.0, s_bdr))
                    .corner_radius(CornerRadius::same(4))
                    .inner_margin(egui::Margin::symmetric(10, 6))
                    .show(ui, |ui| {
                        ui.set_width((ui.available_width() - 4.0).max(200.0));
                        ui.label(RichText::new(s_txt).color(s_col).strong().size(12.0));
                        if !report.running_apps.is_empty() {
                            ui.label(
                                RichText::new(format!("Active audio apps: {}", report.running_apps.join(" · ")))
                                    .color(th.text_muted)
                                    .size(10.5),
                            );
                        }
                    });

                ui.add_space(8.0);
                egui::ScrollArea::vertical().max_height(diag_scroll_h).show(ui, |ui| {
                    for item in &report.items {
                        let (badge_txt, b_bg, b_bdr, b_col) = match item.severity {
                            DiagSeverity::Ok => ("OK", th.banner_ok_bg, th.banner_ok_border, th.ok_text),
                            DiagSeverity::Warn => ("CHECK", th.banner_warn_bg, th.banner_warn_border, th.warn_text),
                            DiagSeverity::Error => ("ISSUE", th.banner_err_bg, th.banner_err_border, th.err_text),
                        };
                        win7_card(ui, |ui| {
                            ui.set_width((ui.available_width() - 4.0).max(200.0));
                            ui.horizontal(|ui| {
                                paint_pill_badge(ui, badge_txt, b_bg, b_bdr, b_col, None);
                                ui.label(RichText::new(&item.title).color(th.text).strong().size(12.0));
                                if item.action != DiagAction::None {
                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                        let tone = match item.severity {
                                            DiagSeverity::Error => BtnTone::Green,
                                            DiagSeverity::Warn => BtnTone::Blue,
                                            DiagSeverity::Ok => BtnTone::Neutral,
                                        };
                                        if aero_button(ui, &item.action_label, BtnIcon::None, tone, item.severity == DiagSeverity::Error, 108.0).clicked() {
                                            clicked_action = item.action;
                                        }
                                    });
                                }
                            });
                            ui.add_space(2.0);
                            ui.label(RichText::new(&item.detail).color(th.text_muted).size(11.0));
                        });
                        ui.add_space(5.0);
                    }
                    // Collapsible timestamped Event Log (underruns, clips, Anti-AGC blocks, hot-plugs, failovers)
                    ui.add_space(3.0);
                    egui::CollapsingHeader::new(
                        RichText::new(format!("Recent Audio Event Log ({})", events_snap.len()))
                            .color(th.heading)
                            .strong()
                            .size(11.5),
                    )
                    .default_open(false)
                    .show(ui, |ui| {
                        if events_snap.is_empty() {
                            ui.label(RichText::new("No runtime events recorded yet this session.").color(th.text_muted).size(10.5));
                        } else {
                            for ev in &events_snap {
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(
                                        RichText::new(format!("[+{:02}:{:02}]", ev.elapsed_s / 60, ev.elapsed_s % 60))
                                            .font(FontId::monospace(9.5))
                                            .color(th.text_muted),
                                    );
                                    ui.label(
                                        RichText::new(format!("[{}]", ev.category))
                                            .font(FontId::monospace(9.5))
                                            .strong()
                                            .color(th.accent),
                                    );
                                    ui.label(RichText::new(&ev.detail).color(th.text).size(10.5));
                                });
                            }
                            ui.add_space(3.0);
                            if ui.small_button("Clear Event Log").clicked() {
                                do_clear_events = true;
                            }
                        }
                    });
                });

                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if aero_button(ui, "Rescan", BtnIcon::Refresh, BtnTone::Blue, false, 78.0).clicked() {
                        do_rescan = true;
                    }
                    if aero_button(ui, "Copy Report", BtnIcon::None, BtnTone::Neutral, false, 94.0)
                        .on_hover_text("Copy a full diagnostics + event log summary to clipboard for troubleshooting")
                        .clicked()
                    {
                        do_copy_report = true;
                    }
                    if aero_button(ui, "Win Sound", BtnIcon::None, BtnTone::Neutral, false, 84.0)
                        .on_hover_text("Open Windows Sound Settings")
                        .clicked()
                    {
                        open_win_sound = true;
                    }
                    if aero_button(ui, "mmsys.cpl", BtnIcon::None, BtnTone::Neutral, false, 84.0)
                        .on_hover_text("Open classic Windows Sound Control Panel to verify 48000 Hz sample rate")
                        .clicked()
                    {
                        open_classic_sound = true;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if aero_button(ui, "Close", BtnIcon::None, BtnTone::Neutral, false, 64.0).clicked() {
                            close_now = true;
                        }
                    });
                });
            });

        self.show_diagnostics = open && !close_now;

        if do_clear_events {
            self.diag_events.clear();
        }
        if do_copy_report {
            let txt = self.build_support_report();
            match sys_win::clipboard_set_text(&txt) {
                Ok(()) => self.show_notice("Copied diagnostic support report to clipboard!"),
                Err(e) => self.error = Some(e),
            }
        }

        if open_win_sound {
            sys_win::open_windows_sound_settings();
        }
        if open_classic_sound {
            sys_win::open_classic_sound_panel();
        }
        match clicked_action {
            DiagAction::None => {}
            DiagAction::UnmuteMic => {
                let active_in = self.active_input_id().map(str::to_owned);
                let cur_pct = sys_win::get_endpoint_volume_info(active_in.as_deref(), true)
                    .map(|v| v.volume_pct);
                if cur_pct.is_some_and(|v| v >= 40.0) {
                    match sys_win::fix_endpoint_volume(active_in.as_deref(), true, None) {
                        Ok(()) => {
                            if self.config.sync_windows_mic_mute {
                                self.config.chain.muted = false;
                            }
                            self.show_notice("Unmuted Windows microphone (kept your current level).");
                            do_rescan = true;
                        }
                        Err(e) => self.error = Some(e),
                    }
                } else {
                    match self.apply_os_mic_level(85.0) {
                        Ok(pct) => {
                            if self.config.sync_windows_mic_mute {
                                self.config.chain.muted = false;
                            }
                            self.show_notice(format!("Unmuted Windows microphone and set level to {pct:.0}%."));
                            do_rescan = true;
                        }
                        Err(e) => self.error = Some(e),
                    }
                }
            }
            DiagAction::SetMicVol(target) => match self.apply_os_mic_level(target as f32) {
                Ok(pct) => {
                    let extra = if self.config.mic_vol_lock_enabled {
                        " (Anti-AGC Lock updated)"
                    } else {
                        ""
                    };
                    self.show_notice(format!("Set Windows microphone level to {pct:.0}%{extra}."));
                    do_rescan = true;
                }
                Err(e) => self.error = Some(e),
            },
            DiagAction::FixOutputVol => {
                match sys_win::fix_endpoint_volume(self.config.output_device.as_deref(), false, Some(100.0)) {
                    Ok(()) => {
                        self.show_notice("Unmuted VB-Audio Virtual Cable and set output to 100%.");
                        do_rescan = true;
                    }
                    Err(e) => self.error = Some(e),
                }
            }
            DiagAction::EnableAntiAgc => {
                let active_in = self.active_input_id().map(str::to_owned);
                let target = sys_win::get_endpoint_volume_info(active_in.as_deref(), true)
                    .map(|v| v.volume_pct.clamp(1.0, 100.0).round())
                    .unwrap_or(85.0);
                self.config.mic_vol_lock_pct = target;
                self.config.mic_vol_lock_enabled = true;
                self.vol_worker.sync(active_in.as_deref(), true, target, true);
                self.show_notice(format!("Enabled Anti-AGC Volume Lock at {target:.0}%."));
                do_rescan = true;
            }
            DiagAction::DisableDucking => match sys_win::set_windows_ducking_disabled() {
                Ok(()) => {
                    self.show_notice("Disabled Windows communications ducking (OBS-safe).");
                    self.restart_if_running();
                    do_rescan = true;
                }
                Err(e) => self.error = Some(e),
            },
            DiagAction::BumpBuffer => {
                self.config.buffer_ms = (self.config.buffer_ms + 10.0).min(120.0);
                self.shared.buffer_ms.store(self.config.buffer_ms);
                self.show_notice(format!("Increased output buffer to {:.0} ms.", self.config.buffer_ms));
                do_rescan = true;
            }
            DiagAction::SwitchRnNoise => {
                self.push_undo_checkpoint();
                self.config.chain.noise.engine = DenoiserEngine::RnNoise;
                self.sync_undo_baseline();
                self.show_notice("Switched AI denoiser to RNNoise (Fast · 10 ms).");
                do_rescan = true;
            }
            DiagAction::OpenWizard => {
                self.show_diagnostics = false;
                self.wizard_mic = self.config.input_device.clone();
                self.wizard_mon = self.config.monitor_device.clone();
                self.show_wizard = true;
            }
            DiagAction::OpenClassicSound => {
                sys_win::open_classic_sound_panel();
            }
        }
        if do_rescan {
            self.run_diagnostics();
        }
    }

    // -----------------------------------------------------------------------
    // Smart Auto-Calibrate 2.0: Pre-Check & Results / Selective Apply Modal
    // -----------------------------------------------------------------------
    fn calibration_modal(&mut self, ctx: &egui::Context) {
        let th = ThemePalette::get(self.config.dark_mode);
        match &mut self.calib {
            CalibState::PreCheck { muted, volume_pct, clipping } => {
                let is_muted = *muted;
                let vol = *volume_pct;
                let is_clip = *clipping;
                let clip_advice = is_clip.then(|| {
                    audio::recommend_mic_level_for_clip(
                        Some(vol),
                        self.input_clip_rms_db,
                        self.input_clip_events.max(1),
                    )
                });
                let mut open = true;
                let mut fix_target: Option<Option<f32>> = None; // Some(None) = unmute keeping volume
                let mut open_sound_panel = false;
                let mut continue_anyway = false;
                let mut cancel_now = false;

                egui::Window::new("Pre-Calibration Microphone Check")
                    .open(&mut open)
                    .collapsible(false)
                    .resizable(false)
                    .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
                    .min_width(470.0)
                    .max_width(470.0)
                    .show(ctx, |ui| {
                        let (title, body, target_action, btn_lbl): (&str, String, Option<Option<f32>>, String) = if is_muted {
                            if vol >= 40.0 {
                                (
                                    "Your microphone is currently muted in Windows",
                                    "Auto-Calibrate cannot hear your mic while Windows Sound Settings has it muted. Unmute it (keeping your current level) before calibrating?".into(),
                                    Some(None),
                                    "Unmute & Start".into(),
                                )
                            } else {
                                (
                                    "Your microphone is currently muted in Windows",
                                    "Auto-Calibrate cannot hear your mic while Windows Sound Settings has it muted. Unmute and set it to 85% before calibrating?".into(),
                                    Some(Some(85.0)),
                                    "Unmute & Set 85%, Then Start".into(),
                                )
                            }
                        } else if let Some(ref adv) = clip_advice {
                            let lbl = match adv.suggested_os_pct {
                                Some(t) => format!("Lower to {t:.0}% & Start"),
                                None => "Open Sound Panel".into(),
                            };
                            (
                                "Microphone input is clipping (0 dBFS)",
                                adv.summary.clone(),
                                adv.suggested_os_pct.map(Some),
                                lbl,
                            )
                        } else {
                            (
                                "Windows microphone level is very low",
                                "A low Windows slider can starve AI noise suppression and distant speech (unless your mic has a high physical gain dial). Raise it to 85% before calibrating?".into(),
                                Some(Some(85.0)),
                                "Set Mic to 85% & Start".into(),
                            )
                        };
                        egui::Frame::new()
                            .fill(if is_muted { th.banner_err_bg } else { th.banner_warn_bg })
                            .stroke(Stroke::new(1.0, if is_muted { th.banner_err_border } else { th.banner_warn_border }))
                            .corner_radius(CornerRadius::same(4))
                            .inner_margin(egui::Margin::symmetric(10, 8))
                            .show(ui, |ui| {
                                ui.set_width((ui.available_width() - 4.0).max(200.0));
                                ui.label(
                                    RichText::new(format!("{title} (currently {vol:.0}%)"))
                                        .color(if is_muted { th.err_text } else { th.warn_text })
                                        .strong()
                                        .size(12.5),
                                );
                                ui.add_space(4.0);
                                ui.label(RichText::new(body).color(th.text).size(11.5));
                            });

                        ui.add_space(12.0);
                        ui.horizontal(|ui| {
                            if aero_button(ui, "Cancel", BtnIcon::None, BtnTone::Neutral, false, 68.0).clicked() {
                                cancel_now = true;
                            }
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if let Some(t) = target_action {
                                    if aero_button(ui, &btn_lbl, BtnIcon::Wand, BtnTone::Green, true, 168.0).clicked() {
                                        fix_target = Some(t);
                                    }
                                } else if aero_button(ui, &btn_lbl, BtnIcon::None, BtnTone::Blue, true, 136.0).clicked() {
                                    open_sound_panel = true;
                                }
                                if !is_muted
                                    && aero_button(ui, "Continue Anyway", BtnIcon::None, BtnTone::Neutral, false, 118.0).clicked()
                                {
                                    continue_anyway = true;
                                }
                            });
                        });
                    });

                if open_sound_panel {
                    sys_win::open_classic_sound_panel();
                } else if let Some(maybe_pct) = fix_target {
                    let res = match maybe_pct {
                        Some(target) => self.apply_os_mic_level(target).map(|_| ()),
                        None => {
                            let active_in = self.active_input_id().map(str::to_owned);
                            sys_win::fix_endpoint_volume(active_in.as_deref(), true, None)
                        }
                    };
                    match res {
                        Ok(()) => {
                            if is_muted && self.config.sync_windows_mic_mute {
                                self.config.chain.muted = false;
                            }
                            self.begin_calibration_capture();
                        }
                        Err(e) => {
                            self.error = Some(e);
                            self.calib = CalibState::Idle;
                        }
                    }
                } else if continue_anyway {
                    self.begin_calibration_capture();
                } else if cancel_now || !open {
                    self.calib = CalibState::Idle;
                }
            }
            CalibState::Review {
                prev_chain,
                analysis,
                sel,
                save_to_slot_b,
                lock_anti_agc,
                win_mic_pct,
                preview_proposed,
            } => {
                let mut open = true;
                let mut do_apply = false;
                let mut do_recalib = false;
                let mut do_cancel = false;
                let mut do_lower_win_mic: Option<f32> = None;
                let mut do_open_sound_panel = false;
                let prev = *prev_chain;
                let prop = analysis.proposed;
                let clipped = analysis.hardware_clipped;
                let cur_win_pct = *win_mic_pct;
                let review_clip_advice = clipped.then(|| {
                    audio::recommend_mic_level_for_clip(cur_win_pct, analysis.voice_db, 2)
                });

                let rev_scroll_h = (ctx.content_rect().height() - 150.0).clamp(180.0, 440.0);
                egui::Window::new("Smart Auto-Calibrate Results")
                    .open(&mut open)
                    .collapsible(false)
                    .resizable(false)
                    .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
                    .min_width(560.0)
                    .max_width(560.0)
                    .show(ctx, |ui| {
                        egui::ScrollArea::vertical().max_height(rev_scroll_h).show(ui, |ui| {
                            // 1. Measured Room & Voice Profile Summary
                        win7_card(ui, |ui| {
                            ui.set_width((ui.available_width() - 4.0).max(200.0));
                            ui.label(RichText::new("Measured Room & Voice Profile").color(th.heading).strong().size(12.5));
                            ui.add_space(4.0);
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = vec2(5.0, 4.0);
                                paint_pill_badge(
                                    ui,
                                    &format!("Noise {:.0} dB", analysis.noise_db),
                                    th.pill_bg,
                                    th.pill_border,
                                    th.text,
                                    Some("Settled quiet room floor (first 300 ms mouse click ignored)"),
                                );
                                paint_pill_badge(
                                    ui,
                                    &format!("Voice {:.0} dB", analysis.voice_db),
                                    th.banner_info_bg,
                                    th.banner_info_border,
                                    th.heading,
                                    Some("75th-percentile active speech RMS"),
                                );
                                paint_pill_badge(
                                    ui,
                                    &format!("Peak {:.1} dB", analysis.peak_db),
                                    if clipped { th.banner_err_bg } else { th.pill_bg },
                                    if clipped { th.banner_err_border } else { th.pill_border },
                                    if clipped { th.err_text } else { th.text },
                                    Some("98th-percentile active speech peak"),
                                );
                                let (snr_bg, snr_bdr, snr_col) = if analysis.snr_db >= 24.0 {
                                    (th.banner_ok_bg, th.banner_ok_border, th.ok_text)
                                } else if analysis.snr_db >= 16.0 {
                                    (th.banner_info_bg, th.banner_info_border, th.heading)
                                } else {
                                    (th.banner_warn_bg, th.banner_warn_border, th.warn_text)
                                };
                                paint_pill_badge(
                                    ui,
                                    &format!("SNR +{:.0} dB", analysis.snr_db),
                                    snr_bg,
                                    snr_bdr,
                                    snr_col,
                                    Some("Voice-to-noise ratio"),
                                );
                                paint_pill_badge(
                                    ui,
                                    analysis.distance.label(),
                                    th.pill_bg,
                                    th.pill_border,
                                    th.heading,
                                    Some("Estimated speaking distance from raw mic level"),
                                );
                            });
                            ui.add_space(4.0);
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = vec2(5.0, 4.0);
                                let hum_txt = match analysis.detected_hum {
                                    HumFilter::Off => "Hum: Clean".to_string(),
                                    HumFilter::Hz60 => format!("Hum: 60 Hz ({}h)", analysis.detected_hum_harmonics),
                                    HumFilter::Hz50 => format!("Hum: 50 Hz ({}h)", analysis.detected_hum_harmonics),
                                };
                                paint_pill_badge(
                                    ui,
                                    &hum_txt,
                                    if analysis.detected_hum == HumFilter::Off { th.banner_ok_bg } else { th.banner_warn_bg },
                                    if analysis.detected_hum == HumFilter::Off { th.banner_ok_border } else { th.banner_warn_border },
                                    if analysis.detected_hum == HumFilter::Off { th.ok_text } else { th.warn_text },
                                    Some("16,384-pt FFT electrical power-hum scan"),
                                );
                                if let Some(f0) = analysis.voice_f0_hz {
                                    paint_pill_badge(
                                        ui,
                                        &format!("Voice Low ~{f0:.0} Hz"),
                                        th.pill_bg,
                                        th.pill_border,
                                        th.text,
                                        Some("Lowest measured vocal fundamental used to place High-Pass safely below your voice"),
                                    );
                                }
                                let sib_txt = match analysis.sibilance_hz {
                                    Some(hz) => format!("Sibilance {:.1} kHz", hz / 1000.0),
                                    None => "Sibilance: Natural".to_string(),
                                };
                                paint_pill_badge(
                                    ui,
                                    &sib_txt,
                                    th.pill_bg,
                                    th.pill_border,
                                    th.text,
                                    Some("Energy-weighted 's'/'sh' sibilance peak frequency"),
                                );
                                paint_pill_badge(
                                    ui,
                                    if analysis.plosives_detected { "Plosives: Detected" } else { "Plosives: Clean" },
                                    if analysis.plosives_detected { th.banner_warn_bg } else { th.banner_ok_bg },
                                    if analysis.plosives_detected { th.banner_warn_border } else { th.banner_ok_border },
                                    if analysis.plosives_detected { th.warn_text } else { th.ok_text },
                                    Some("Sub-150 Hz P/B air-blast burst scan"),
                                );
                                if analysis.mud_ratio_db > 10.0 {
                                    paint_pill_badge(
                                        ui,
                                        &format!("Room Mud +{:.0} dB", analysis.mud_ratio_db),
                                        th.banner_warn_bg,
                                        th.banner_warn_border,
                                        th.warn_text,
                                        Some("220–450 Hz boxy room resonance exceeded 2–4.5 kHz clarity — Vocal Clarity recommended"),
                                    );
                                }
                                if analysis.harsh_peak_db >= 9.0 {
                                    paint_pill_badge(
                                        ui,
                                        &format!("Harsh Ring +{:.0} dB", analysis.harsh_peak_db),
                                        th.banner_warn_bg,
                                        th.banner_warn_border,
                                        th.warn_text,
                                        Some("Narrowband 1.0–4.8 kHz resonant ringing detected — De-Harshness recommended"),
                                    );
                                }
                                if analysis.voice_spread_db >= 10.0 {
                                    paint_pill_badge(
                                        ui,
                                        &format!("Spread {:.0} dB", analysis.voice_spread_db),
                                        th.pill_bg,
                                        th.pill_border,
                                        th.heading,
                                        Some("Wide quiet-to-loud speech dynamic range — gentle Upward Compression proposed"),
                                    );
                                }
                                if let Some(rt60) = analysis.rt60_est_ms {
                                    paint_pill_badge(
                                        ui,
                                        &format!("RT60 ~{rt60:.0} ms"),
                                        if rt60 > 260.0 { th.banner_warn_bg } else { th.pill_bg },
                                        if rt60 > 260.0 { th.banner_warn_border } else { th.pill_border },
                                        if rt60 > 260.0 { th.warn_text } else { th.text },
                                        Some("Measured post-syllable room reflection decay time used to tune Room De-Reverb"),
                                    );
                                }
                                if let Some(prox) = analysis.prox_ratio_db {
                                    paint_pill_badge(
                                        ui,
                                        &format!("Proximity {prox:+.1} dB"),
                                        th.pill_bg,
                                        th.pill_border,
                                        th.text,
                                        Some("100–250 Hz vs 500–2000 Hz proximity bass ratio"),
                                    );
                                }
                                let whines: Vec<String> = analysis
                                    .detected_whine_hz
                                    .iter()
                                    .filter(|&&f| f > 0.0)
                                    .map(|&f| format_hz_short(f))
                                    .collect();
                                if !whines.is_empty() {
                                    paint_pill_badge(
                                        ui,
                                        &format!("Whine: {}", whines.join(", ")),
                                        th.banner_warn_bg,
                                        th.banner_warn_border,
                                        th.warn_text,
                                        Some("Tonal fan/coil-whine peaks detected — zero-latency surgical Q=18 notches proposed"),
                                    );
                                }
                            });
                            if let Some(ref adv) = review_clip_advice {
                                ui.add_space(5.0);
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(
                                        RichText::new(format!("⚠ {}", adv.summary))
                                            .color(th.err_text)
                                            .strong()
                                            .size(11.0),
                                    );
                                    if let Some(target) = adv.suggested_os_pct {
                                        let lbl = format!("Set OS Mic {target:.0}%");
                                        if aero_button(ui, &lbl, BtnIcon::None, BtnTone::Amber, false, 112.0).clicked() {
                                            do_lower_win_mic = Some(target);
                                        }
                                    }
                                    if (adv.likely_hardware_gain || adv.suggested_os_pct.is_none())
                                        && aero_button(ui, "Sound Panel", BtnIcon::None, BtnTone::Neutral, false, 88.0).clicked()
                                    {
                                        do_open_sound_panel = true;
                                    }
                                });
                            }
                        });

                        ui.add_space(7.0);
                        // 2. Selective Apply Checkboxes (Before -> After summary for each category)
                        win7_card(ui, |ui| {
                            ui.set_width((ui.available_width() - 4.0).max(200.0));
                            ui.label(RichText::new("Recommended Changes (uncheck any group to keep your current tuning)").color(th.heading).strong().size(12.0));
                            ui.add_space(4.0);

                            // Group 1: Gain & Dynamics
                            ui.checkbox(&mut sel.gain_dynamics, RichText::new("Gain, Expander, Compressor & Soft-Clip").strong().color(th.text));
                            let lev_note = if prop.compressor.leveler_enabled {
                                format!(" · Leveler ON (+{:.0} dB)", prop.compressor.leveler_max_boost_db)
                            } else {
                                " · Leveler OFF".to_string()
                            };
                            let up_note = if prop.compressor.upward_enabled {
                                format!(" · Upward +{:.0} dB", prop.compressor.upward_max_boost_db)
                            } else {
                                String::new()
                            };
                            let sc_note = if prop.limiter.soft_clip_enabled {
                                format!(" · Soft-Clip +{:.1} dB", prop.limiter.soft_clip_drive_db)
                            } else {
                                String::new()
                            };
                            ui.label(
                                RichText::new(format!(
                                    "   Input {:+.1} → {:+.1} dB · Exp {:.0} → {:.0} dB · Comp {:.0} dB ({:.1}:1){lev_note}{up_note}{sc_note}",
                                    prev.input_gain_db, prop.input_gain_db,
                                    prev.expander.threshold_db, prop.expander.threshold_db,
                                    prop.compressor.threshold_db, prop.compressor.ratio,
                                ))
                                .color(th.text_muted)
                                .size(11.0),
                            );

                            ui.add_space(3.0);
                            // Group 2: AI Denoiser & Room Cleanup
                            ui.checkbox(&mut sel.noise_cleanup, RichText::new("AI Denoiser, De-Click, De-Reverb, De-Harsh & Noise-Print").strong().color(th.text));
                            let np_note = if analysis.recommend_noise_print {
                                " · 2s Noise-Print ON"
                            } else if analysis.noise_profile.is_some() {
                                " · 2s Noise-Print saved (Off)"
                            } else {
                                ""
                            };
                            let dr_note = if prop.noise.dereverb_enabled { " · De-Reverb ON" } else { "" };
                            let dh_note = if prop.noise.deharsh_enabled { " · De-Harsh ON" } else { "" };
                            let dc_note = if prop.noise.declick_enabled { " · De-Click ON" } else { "" };
                            ui.label(
                                RichText::new(format!(
                                    "   {} → {} · Max {:.0} dB{dc_note}{dr_note}{dh_note}{np_note}",
                                    prev.noise.engine.short_badge(),
                                    prop.noise.engine.label(),
                                    prop.noise.max_reduction_db,
                                ))
                                .color(th.text_muted)
                                .size(11.0),
                            );

                            ui.add_space(3.0);
                            // Group 3: High-Pass, Hum & De-Plosive
                            ui.checkbox(&mut sel.hpf_hum_plosive, RichText::new("High-Pass Filter, Power-Hum Notch & De-Plosive").strong().color(th.text));
                            let hum_s = match prop.highpass.hum_filter {
                                HumFilter::Off => "Hum Off".to_string(),
                                HumFilter::Hz60 => format!("60 Hz ({}h)", prop.highpass.hum_harmonics),
                                HumFilter::Hz50 => format!("50 Hz ({}h)", prop.highpass.hum_harmonics),
                            };
                            let pop_s = if prop.highpass.deplosive_enabled {
                                format!("De-Plosive ON ({:.0}%)", prop.highpass.deplosive_amount * 100.0)
                            } else {
                                "De-Plosive Off".to_string()
                            };
                            let whine_cnt = prop.highpass.whine_notches_hz.iter().filter(|&&f| f > 0.0).count();
                            let whine_s = if whine_cnt > 0 {
                                format!(" · {whine_cnt} whine notch(es)")
                            } else {
                                String::new()
                            };
                            ui.label(
                                RichText::new(format!(
                                    "   HPF {:.0} → {:.0} Hz (24 dB/oct) · {hum_s}{whine_s} · {pop_s}",
                                    prev.highpass.freq, prop.highpass.freq
                                ))
                                .color(th.text_muted)
                                .size(11.0),
                            );

                            ui.add_space(3.0);
                            // Group 4: De-Esser, De-Breath, Vocal Clarity, Proximity Bass & Auto-EQ
                            ui.checkbox(&mut sel.deesser_clarity, RichText::new("De-Esser, De-Breath, Clarity, Proximity Bass & Auto-EQ").strong().color(th.text));
                            let clr_s = if prop.eq.clarity_enabled {
                                format!("Clarity {:.0}%", prop.eq.clarity * 100.0)
                            } else {
                                "Clarity Off".to_string()
                            };
                            let pb_s = if prop.eq.sub_bass_enabled {
                                format!(" · Prox Bass {:.0}%", prop.eq.sub_bass * 100.0)
                            } else {
                                String::new()
                            };
                            let br_s = if prop.deesser.debreath_enabled { "De-Breath ON" } else { "De-Breath Off" };
                            let mut eq_parts = Vec::new();
                            for (lbl, b) in [
                                ("Low", prop.eq.bands[0]),
                                ("Mud", prop.eq.bands[1]),
                                ("Pres", prop.eq.bands[3]),
                                ("Air", prop.eq.bands[4]),
                            ] {
                                if b.gain_db.abs() >= 0.25 {
                                    eq_parts.push(format!("{lbl} {:+.1}", b.gain_db));
                                }
                            }
                            let eq_s = if eq_parts.is_empty() {
                                String::new()
                            } else {
                                format!(" · Auto-EQ [{} dB]", eq_parts.join(", "))
                            };
                            ui.label(
                                RichText::new(format!(
                                    "   De-Esser {:.1} → {:.1} kHz (thresh {:.0} dB) · {br_s} · {clr_s}{pb_s}{eq_s}",
                                    prev.deesser.freq / 1000.0,
                                    prop.deesser.freq / 1000.0,
                                    prop.deesser.threshold_db,
                                ))
                                .color(th.text_muted)
                                .size(11.0),
                            );
                        });

                        ui.add_space(6.0);
                        // 3. Compare & Protect Options
                        ui.horizontal(|ui| {
                            ui.checkbox(save_to_slot_b, "Save previous chain into Slot B (instant A / B compare)");
                        });
                        if let Some(pct) = cur_win_pct {
                            ui.checkbox(
                                lock_anti_agc,
                                format!("Lock Windows mic volume at {pct:.0}% (Anti-AGC Guard)"),
                            )
                            .on_hover_text("Prevents Discord, Chrome, or Steam from silently moving your Windows mic slider after calibration.");
                        }
                        });

                        ui.add_space(8.0);
                        let any_sel = sel.gain_dynamics || sel.noise_cleanup || sel.hpf_hum_plosive || sel.deesser_clarity;
                        ui.horizontal(|ui| {
                            if aero_button(ui, "Recalibrate", BtnIcon::Refresh, BtnTone::Neutral, false, 96.0).clicked() {
                                do_recalib = true;
                            }
                            let prev_lbl = if *preview_proposed { "Preview: ON" } else { "Preview Live" };
                            if ui
                                .add_enabled_ui(any_sel, |ui| {
                                    aero_button(
                                        ui,
                                        prev_lbl,
                                        BtnIcon::Headphones,
                                        if *preview_proposed { BtnTone::Amber } else { BtnTone::Blue },
                                        *preview_proposed,
                                        112.0,
                                    )
                                })
                                .inner
                                .on_hover_text("Hear the selected calibrated settings live before applying (reverts instantly if toggled off or canceled).")
                                .clicked()
                            {
                                *preview_proposed = !*preview_proposed;
                            }
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui
                                    .add_enabled_ui(any_sel, |ui| {
                                        aero_button(ui, "Apply Selected", BtnIcon::Wand, BtnTone::Green, true, 122.0)
                                    })
                                    .inner
                                    .clicked()
                                {
                                    do_apply = true;
                                }
                                if aero_button(ui, "Cancel", BtnIcon::None, BtnTone::Neutral, false, 68.0).clicked() {
                                    do_cancel = true;
                                }
                            });
                        });
                    });

                if do_open_sound_panel {
                    sys_win::open_classic_sound_panel();
                } else if let Some(target) = do_lower_win_mic {
                    match self.apply_os_mic_level(target) {
                        Ok(pct) => {
                            if let CalibState::Review { win_mic_pct, analysis, .. } = &mut self.calib {
                                *win_mic_pct = Some(pct);
                                analysis.hardware_clipped = false;
                            }
                            self.show_notice(format!("Lowered Windows microphone volume to {pct:.0}%."));
                        }
                        Err(e) => self.error = Some(e),
                    }
                } else if do_apply {
                    if let CalibState::Review {
                        prev_chain,
                        analysis,
                        sel,
                        save_to_slot_b,
                        lock_anti_agc,
                        win_mic_pct,
                        ..
                    } = std::mem::replace(&mut self.calib, CalibState::Idle)
                    {
                        self.push_undo_snap(prev_chain);
                        self.redo_stack.clear();
                        if save_to_slot_b {
                            // Ensure Slot A holds the new calibrated chain and Slot B holds the previous chain
                            self.ab_is_b = false;
                            self.ab_other = Self::norm_undo_snap(prev_chain);
                        }
                        let muted = self.config.chain.muted;
                        analysis.apply_selected(&mut self.config.chain, sel);
                        self.config.chain.muted = muted;
                        self.config.chain.deesser.audition = false;
                        self.config.chain.eq.solo = None;
                        if sel.noise_cleanup {
                            if let Some(prof) = analysis.noise_profile {
                                self.config.noise_profile = Some(prof.clone());
                                self.config.noise_profile_gain_db = Some(0.0);
                                self.shared.publish_noise_profile(Some(prof), Some(0.0));
                                self.calib_preview_prof_pushed = false;
                            }
                        }
                        if lock_anti_agc {
                            if let Some(pct) = win_mic_pct {
                                let target = pct.clamp(1.0, 100.0);
                                self.config.mic_vol_lock_pct = target;
                                self.config.mic_vol_lock_enabled = true;
                                let active_in = self.active_input_id().map(str::to_owned);
                                self.vol_worker.sync(active_in.as_deref(), true, target, true);
                            }
                        }
                        self.diag_report = None;
                        self.preset_sel.clear();
                        self.preset_base_chain = None;
                        self.renaming_preset = None;
                        self.presets_gen = self.presets_gen.wrapping_add(1);
                        self.sync_undo_baseline();
                        self.show_notice(if save_to_slot_b {
                            "Calibration applied! Click A / B in the toolbar to compare before vs. after live."
                        } else {
                            "Calibration applied! Press Ctrl+Z anytime to undo."
                        });
                    }
                } else if do_recalib {
                    self.calib = CalibState::Idle;
                    self.start_calibration();
                } else if do_cancel || !open {
                    self.calib = CalibState::Idle;
                }
            }
            _ => {}
        }
    }
}

impl eframe::App for MicFilterApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0, 0.0, 0.0, 0.0]
    }

    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Optional Match Windows Light/Dark Theme & Accent Color polling (every 2 s)
        if self.config.match_windows_theme && self.last_win_theme_poll.elapsed() >= Duration::from_secs(2) {
            self.last_win_theme_poll = Instant::now();
            let (win_dark, win_accent) = sys_win::get_windows_theme_and_accent();
            if self.config.dark_mode != win_dark {
                self.config.dark_mode = win_dark;
            }
            if let Some(rgb) = win_accent {
                if self.config.aero_tint != AeroTint::Custom || self.config.custom_tint_rgb != rgb {
                    self.config.custom_tint_rgb = rgb;
                    self.config.aero_tint = AeroTint::Custom;
                }
            }
        }
        // Live-sync Light / Dark Aero theme whenever toggled, imported, or factory-reset
        if self.config.dark_mode != self.last_dark_mode {
            self.last_dark_mode = self.config.dark_mode;
            apply_win7_theme(ctx, self.config.dark_mode);
        }
        // Live-sync Localhost Control API server
        self.sync_api_server(ctx);
        // Live-update taskbar & Alt+Tab Aero orb icon whenever the user changes Aero glass tint (preset or custom RGB)
        let cur_rgb = self.config.effective_tint_rgb();
        if cur_rgb != self.last_icon_rgb {
            self.last_icon_rgb = cur_rgb;
            let icon = egui::IconData {
                rgba: sys_win::generate_aero_orb_rgba(64, cur_rgb),
                width: 64,
                height: 64,
            };
            ctx.send_viewport_cmd(egui::ViewportCommand::Icon(Some(Arc::new(icon))));
        }
        // Live-sync Mini-Mode Always-on-Top & Slim HUD toggles if changed while in Mini-Mode
        if self.mini_mode && self.config.mini_always_on_top != self.last_mini_aot {
            self.last_mini_aot = self.config.mini_always_on_top;
            let lvl = if self.config.mini_always_on_top {
                egui::WindowLevel::AlwaysOnTop
            } else {
                egui::WindowLevel::Normal
            };
            ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(lvl));
        }
        if self.mini_mode && self.config.mini_slim_bar != self.last_mini_slim {
            self.last_mini_slim = self.config.mini_slim_bar;
            self.apply_mini_viewport_size(ctx);
        }

        // Poll custom hotkey recorder when active (cancel if window loses focus so other apps don't hijack capture)
        if let Some((slot, started)) = self.recording_hotkey {
            let focused = ctx.input(|i| i.viewport().focused.unwrap_or(true));
            if !focused {
                self.recording_hotkey = None;
                sys_win::reset_hotkey_capture();
                self.suppress_shortcuts_until = Some(Instant::now() + Duration::from_millis(150));
            } else if started.elapsed() >= Duration::from_millis(120) {
                if let Some(res) = sys_win::poll_hotkey_capture() {
                    self.recording_hotkey = None;
                    self.suppress_shortcuts_until = Some(Instant::now() + Duration::from_millis(150));
                    if let Ok(hk) = res {
                        self.assign_hotkey(slot, hk);
                        self.show_notice(format!("Hotkey set to {}", hk.label()));
                    }
                }
            }
        }

        let now = Instant::now();
        let dt = now.duration_since(self.last_logic).as_secs_f32().clamp(0.001, 0.1);
        self.last_logic = now;

        // eframe 0.38 unconditionally calls window.set_visible(true) after frame 1;
        // issue Visible(false) inside frame 1 so start_minimized genuinely hides to the tray.
        if self.pending_start_hide {
            self.pending_start_hide = false;
            self.hide_to_tray(ctx);
        }

        self.handle_sys_events(ctx);

        // Keep self.visible synced with real OS window visibility so a visible window can never
        // get trapped in the hidden-tray 450 ms repaint throttle or skip DWM Aero glass blur.
        if !self.quitting && Instant::now() >= self.vis_settle_until {
            if let Some(os_vis) = sys_win::is_main_window_visible() {
                if os_vis != self.visible {
                    self.visible = os_vis;
                    if os_vis {
                        self.glass_reapply = 3;
                    }
                }
            }
        }

        // Remember full window size/pos and separate Mini-Mode pos in native logical pixels (zoom = 1.0)
        if self.visible {
            let z = ctx.zoom_factor().max(0.5);
            ctx.input(|i| {
                let vp = i.viewport();
                let maxed = vp.maximized.unwrap_or(false) || vp.minimized.unwrap_or(false);
                if !maxed {
                    if self.mini_mode {
                        if let Some(r) = vp.outer_rect {
                            let pos = [(r.min.x * z).round(), (r.min.y * z).round()];
                            if pos[0] > -4000.0 && pos[1] > -4000.0 && self.config.mini_pos != Some(pos) {
                                self.config.mini_pos = Some(pos);
                            }
                        }
                    } else {
                        if let Some(r) = vp.inner_rect {
                            let sz = [(r.width() * z).round(), (r.height() * z).round()];
                            if sz[0] >= 900.0 && sz[1] >= 600.0 && self.config.window_size != Some(sz) {
                                self.config.window_size = Some(sz);
                            }
                        }
                        if let Some(r) = vp.outer_rect {
                            let pos = [(r.min.x * z).round(), (r.min.y * z).round()];
                            if pos[0] > -4000.0 && pos[1] > -4000.0 && self.config.window_pos != Some(pos) {
                                self.config.window_pos = Some(pos);
                            }
                        }
                    }
                }
            });
        }

        if ctx.input(|i| i.viewport().close_requested()) && self.config.minimize_to_tray && !self.quitting {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.hide_to_tray(ctx);
        }

        let is_minimized = ctx.input(|i| i.viewport().minimized.unwrap_or(false));
        let active_ui = self.visible && !is_minimized;

        self.poll_audio(dt, active_ui);
        self.sync_settings();

        let now_tick = Instant::now();
        let needs_live_60fps = self.engine.is_some()
            || self.recording_hotkey.is_some()
            || self.glass_reapply > 0
            || self.shared.noise_print_learning_progress().is_some()
            || self.shared.voiceprint_enroll_progress().is_some();

        if active_ui && needs_live_60fps {
            ctx.request_repaint_after(Duration::from_millis(15));
        } else if self.config.osd_enabled && self.engine.is_some() {
            ctx.request_repaint_after(Duration::from_millis(33));
        } else {
            // Schedule only the nearest concrete deadline instead of spinning 66 FPS while idle.
            let mut next_delay: Option<Duration> = None;
            let mut push_delay = |d: Duration| {
                let d = d.max(Duration::from_millis(20));
                next_delay = Some(next_delay.map_or(d, |cur| cur.min(d)));
            };
            if let Some(t) = self.changed_at {
                push_delay(Duration::from_millis(820).saturating_sub(t.elapsed()));
            }
            if let Some(t) = self.undo_dirty_at {
                push_delay(Duration::from_millis(360).saturating_sub(t.elapsed()));
            }
            if let Some((_, t)) = &self.notice {
                push_delay(Duration::from_millis(3520).saturating_sub(t.elapsed()));
            }
            if let Some(t) = self.devices_dirty_at {
                push_delay(Duration::from_millis(460).saturating_sub(t.elapsed()));
            }
            if let Some(until) = self.input_clip_until {
                push_delay(until.saturating_duration_since(now_tick));
            }
            if let Some(at) = self.startup_update_at {
                push_delay(at.saturating_duration_since(now_tick));
            }
            if let Some(at) = self.next_reconnect {
                push_delay(at.saturating_duration_since(now_tick));
            }
            if let Some(at) = self.next_monitor_reconnect {
                push_delay(at.saturating_duration_since(now_tick));
            }
            if let Some(at) = self.next_secondary_reconnect {
                push_delay(at.saturating_duration_since(now_tick));
            }
            if let Some(at) = self.next_aec_reconnect {
                push_delay(at.saturating_duration_since(now_tick));
            }
            if self.updater.is_busy() {
                push_delay(Duration::from_millis(120));
            }
            if !active_ui && self.want_running {
                push_delay(Duration::from_millis(450));
            }
            if let Some(d) = next_delay {
                ctx.request_repaint_after(if active_ui { d } else { d.max(Duration::from_millis(250)) });
            }
        }
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        // Render floating In-Game Status OSD even when the main window is hidden to tray
        if self.config.osd_enabled {
            self.render_osd_viewport(ui.ctx());
        } else {
            self.osd_click_through_applied = None;
            self.osd_init_frames = 0;
            self.osd_reset_pos = false;
        }

        // On Windows, eframe still calls App::ui() on hidden/minimized ticks; skip full UI layout & GPU work when invisible.
        let is_minimized = ui.ctx().input(|i| i.viewport().minimized.unwrap_or(false));
        if !self.visible || is_minimized {
            return;
        }
        // Keyboard shortcuts: Esc to dismiss modals, F1 shortcuts guide, Undo/Redo, UI Zoom, Mini-Mode, Chain reorder & Quick Keys
        let shortcuts_cooled = self.suppress_shortcuts_until.is_none_or(|until| Instant::now() >= until);
        let modal_open = !self.mini_mode
            && (self.show_wizard
                || self.show_diagnostics
                || self.show_shortcuts
                || matches!(self.calib, CalibState::PreCheck { .. } | CalibState::Review { .. })
                || self.show_release_notes.is_some());

        if modal_open && self.recording_hotkey.is_none() && ui.ctx().input(|i| i.key_pressed(egui::Key::Escape)) {
            if self.show_shortcuts {
                self.show_shortcuts = false;
            } else if self.show_release_notes.is_some() {
                self.show_release_notes = None;
            } else if self.show_diagnostics {
                self.show_diagnostics = false;
            } else if matches!(self.calib, CalibState::PreCheck { .. } | CalibState::Review { .. }) {
                self.calib = CalibState::Idle;
            } else if self.show_wizard {
                self.config.setup_done = true;
                self.show_wizard = false;
            }
        }

        if !ui.ctx().egui_wants_keyboard_input()
            && self.recording_hotkey.is_none()
            && shortcuts_cooled
            && !modal_open
        {
            let (
                do_undo,
                do_redo,
                zoom_delta,
                zoom_reset,
                quick_mod,
                quick_mute,
                quick_bypass,
                quick_mon,
                quick_ab,
                toggle_mini,
                open_help,
                reorder_delta,
            ) = ui.ctx().input(|i| {
                let ctrl = i.modifiers.ctrl && !i.modifiers.alt;
                let alt = i.modifiers.alt && !i.modifiers.ctrl && !i.modifiers.shift;
                let bare = !i.modifiers.ctrl && !i.modifiers.alt && !i.modifiers.shift;
                let z = ctrl && i.key_pressed(egui::Key::Z);
                let y = ctrl && i.key_pressed(egui::Key::Y);
                let z_in = ctrl && (i.key_pressed(egui::Key::Plus) || i.key_pressed(egui::Key::Equals));
                let z_out = ctrl && i.key_pressed(egui::Key::Minus);
                let z_rst = ctrl && i.key_pressed(egui::Key::Num0);
                let c_m = ctrl && !i.modifiers.shift && i.key_pressed(egui::Key::M);
                let mut qm: Option<usize> = None;
                if bare {
                    for (idx, k) in [
                        egui::Key::Num1,
                        egui::Key::Num2,
                        egui::Key::Num3,
                        egui::Key::Num4,
                        egui::Key::Num5,
                        egui::Key::Num6,
                        egui::Key::Num7,
                    ]
                    .iter()
                    .enumerate()
                    {
                        if i.key_pressed(*k) {
                            qm = Some(idx);
                            break;
                        }
                    }
                }
                let r_dir = if alt && i.key_pressed(egui::Key::ArrowUp) {
                    -1isize
                } else if alt && i.key_pressed(egui::Key::ArrowDown) {
                    1isize
                } else {
                    0isize
                };
                (
                    z && !i.modifiers.shift,
                    y || (z && i.modifiers.shift),
                    if z_in { 0.10 } else if z_out { -0.10 } else { 0.0 },
                    z_rst,
                    qm,
                    bare && i.key_pressed(egui::Key::M),
                    bare && i.key_pressed(egui::Key::B),
                    bare && i.key_pressed(egui::Key::H),
                    bare && i.key_pressed(egui::Key::Tab),
                    c_m,
                    bare && i.key_pressed(egui::Key::F1),
                    r_dir,
                )
            });
            if do_undo {
                self.undo();
            } else if do_redo {
                self.redo();
            }
            if zoom_reset {
                self.set_ui_zoom(ui.ctx(), 1.0);
            } else if zoom_delta != 0.0 {
                self.set_ui_zoom(ui.ctx(), self.config.ui_zoom + zoom_delta);
            }
            if toggle_mini {
                self.set_mini_mode(ui.ctx(), !self.mini_mode);
            }
            let global_hks = [
                self.config.mute_hotkey,
                self.config.bypass_hotkey,
                self.config.preset_next_hotkey,
                self.config.preset_prev_hotkey,
            ];
            let conflicts_global = |vk: u16| -> bool {
                let probe = HotkeyChoice::Custom { mods: 0, vk };
                global_hks.iter().any(|hk| hk.conflicts_with(probe))
            };
            if !self.mini_mode {
                if open_help {
                    self.show_shortcuts = true;
                }
                if let Some(idx) = quick_mod {
                    let vk = b'1' as u16 + idx as u16;
                    if !conflicts_global(vk) {
                        if let Some(&kind) = self.config.chain.order.get(idx) {
                            self.selected = kind;
                        }
                    }
                }
                if reorder_delta != 0 {
                    if let Some(pos) = self.config.chain.order.iter().position(|&k| k == self.selected) {
                        let target = (pos as isize + reorder_delta).clamp(0, (MODULE_COUNT - 1) as isize) as usize;
                        if target != pos {
                            self.push_undo_checkpoint();
                            self.config.chain.order.swap(pos, target);
                            self.sync_undo_baseline();
                        }
                    }
                }
            }
            if quick_mute && !conflicts_global(b'M' as u16) {
                self.toggle_mute();
            }
            if quick_bypass && !conflicts_global(b'B' as u16) {
                self.toggle_bypass();
            }
            if quick_mon && !conflicts_global(b'H' as u16) {
                self.config.monitor_enabled = !self.config.monitor_enabled;
                self.sync_monitor_live();
            }
            if quick_ab && !conflicts_global(0x09) {
                self.switch_ab(!self.ab_is_b);
            }
        }

        let th = pal(ui);
        let dark = th.dark;
        let (glass_rgb, glass_op, _) = self.glass_style();
        let compact = self.config.ui_density == UiDensity::Compact;
        if self.mini_mode {
            self.mini_ui(ui);
        } else {
            egui::Panel::top("top")
                .frame(egui::Frame::new().fill(Color32::TRANSPARENT).inner_margin(0))
                .show_separator_line(false)
                .show(ui, |ui| self.top_bar(ui));

            egui::Panel::bottom("bottom")
                .frame(egui::Frame::new().fill(Color32::TRANSPARENT).inner_margin(0))
                .show_separator_line(false)
                .show(ui, |ui| self.bottom_panel(ui));

            // 5px translucent Aero glass outer side rims
            egui::Panel::left("glass_left")
                .exact_size(5.0)
                .frame(egui::Frame::new().fill(Color32::TRANSPARENT).inner_margin(0))
                .show_separator_line(false)
                .show(ui, |ui| paint_rim_glass(ui.painter(), ui.max_rect(), glass_rgb, glass_op, dark));

            egui::Panel::right("glass_right")
                .exact_size(5.0)
                .frame(egui::Frame::new().fill(Color32::TRANSPARENT).inner_margin(0))
                .show_separator_line(false)
                .show(ui, |ui| paint_rim_glass(ui.painter(), ui.max_rect(), glass_rgb, glass_op, dark));

            if self.config.sidebar_collapsed {
                egui::Panel::left("left_rail")
                    .exact_size(46.0)
                    .frame(egui::Frame::new().fill(th.sidebar_bg).inner_margin(4))
                    .show_separator_line(true)
                    .show(ui, |ui| self.left_rail_collapsed(ui));
            } else {
                let default_w = self.config.sidebar_width.clamp(260.0, 440.0);
                let resp = egui::Panel::left("left")
                    .resizable(true)
                    .default_size(default_w)
                    .size_range(260.0..=440.0)
                    .frame(egui::Frame::new().fill(th.sidebar_bg).inner_margin(if compact { 7 } else { 10 }))
                    .show_separator_line(true)
                    .show(ui, |ui| self.left_panel(ui));
                let cur_w = resp.response.rect.width().clamp(260.0, 440.0);
                if (cur_w - self.config.sidebar_width).abs() > 1.0 {
                    self.config.sidebar_width = cur_w.round();
                }
            }

            egui::CentralPanel::default()
                .frame(egui::Frame::new().fill(th.panel_bg).inner_margin(if compact { 11 } else { 16 }))
                .show(ui, |ui| self.editor(ui));

            self.setup_wizard_modal(ui.ctx());
            self.diagnostics_modal(ui.ctx());
            self.calibration_modal(ui.ctx());
            self.release_notes_modal(ui.ctx());
            self.shortcuts_modal(ui.ctx());
            self.render_floating_toast(ui.ctx());
        }

        handle_window_resize(ui, self.mini_mode);
        let screen = ui.ctx().content_rect();
        let fg = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Foreground, ui.scope_id().with("aero_border")));
        let bcol = if dark {
            mix_rgb(glass_rgb, [70, 118, 170], 0.55)
        } else {
            mix_rgb(glass_rgb, [16, 28, 44], 0.56)
        };
        fg.rect_stroke(
            screen,
            CornerRadius::same(6),
            Stroke::new(1.0, Color32::from_rgba_unmultiplied(bcol[0], bcol[1], bcol[2], 220)),
            StrokeKind::Inside,
        );
        fg.rect_stroke(
            screen.shrink(1.0),
            CornerRadius::same(5),
            Stroke::new(1.0, Color32::from_rgba_unmultiplied(210, 234, 255, if dark { 48 } else { 130 })),
            StrokeKind::Inside,
        );

        self.sync_settings();
    }
}

impl Drop for MicFilterApp {
    fn drop(&mut self) {
        self.engine = None;
        let _ = self.config.save();
        if self.config.install_update_on_exit {
            if let Some((_, staged)) = self.updater.staged_ready() {
                let _ = updater::swap_executable_in_place(&staged);
            }
        }
    }
}

/// Compare only the persisted portions of `AppConfig`, ignoring `#[serde(skip)]` transient
/// fields (`muted`, `deesser.audition`, `eq.solo`) so toggling mute/audition/solo never
/// triggers pointless disk writes every 800 ms.
fn config_persisted_eq(a: &AppConfig, b: &AppConfig) -> bool {
    let mut ca = a.chain;
    ca.muted = false;
    ca.deesser.audition = false;
    ca.eq.solo = None;
    let mut cb = b.chain;
    cb.muted = false;
    cb.deesser.audition = false;
    cb.eq.solo = None;
    if ca != cb {
        return false;
    }
    // Exhaustive destructuring guarantees zero-allocation comparison and compile-time coverage
    // if new fields are ever added to `AppConfig`.
    let AppConfig {
        chain: _,
        input_device,
        output_device,
        input_device_name,
        output_device_name,
        failover_input_device,
        failover_input_device_name,
        monitor_device,
        monitor_device_name,
        monitor_enabled,
        monitor_volume_db,
        secondary_output_enabled,
        secondary_output_device,
        secondary_output_device_name,
        secondary_output_tap,
        screen_share_isolation,
        raw_capture,
        low_latency_shared,
        aec_ref_device,
        aec_ref_device_name,
        input_channel,
        buffer_ms,
        auto_start,
        auto_reconnect,
        minimize_to_tray,
        mute_hotkey,
        mute_mode,
        ptt_release_ms,
        bypass_hotkey,
        preset_next_hotkey,
        preset_prev_hotkey,
        lock_calibration_on_preset,
        sound_cues,
        muted_talk_alert,
        osd_enabled,
        osd_click_through,
        osd_pos,
        osd_style,
        osd_corner,
        osd_scale,
        osd_opacity,
        osd_show_lufs,
        osd_show_preset,
        osd_show_gr,
        osd_show_app_profile,
        tray_notifications,
        start_minimized,
        minimize_button_to_tray,
        setup_done,
        mic_vol_lock_enabled,
        mic_vol_lock_pct,
        sync_windows_mic_mute,
        device_profiles,
        app_profile_rules,
        auto_switch_profiles,
        api_enabled,
        api_port,
        noise_profile,
        noise_profile_gain_db,
        voiceprint_profile,
        aero_tint,
        custom_tint_rgb,
        aero_opacity,
        aero_blur,
        glass_sheen,
        dark_mode,
        match_windows_theme,
        analyzer_palette,
        meter_style,
        meter_decay,
        ui_density,
        show_signal_flow,
        mini_always_on_top,
        mini_slim_bar,
        sidebar_width,
        sidebar_collapsed,
        ui_zoom,
        auto_check_updates,
        auto_download_updates,
        install_update_on_exit,
        skipped_update_version,
        window_pos,
        window_size,
        mini_pos,
    } = a;
    *input_device == b.input_device
        && *output_device == b.output_device
        && *input_device_name == b.input_device_name
        && *output_device_name == b.output_device_name
        && *failover_input_device == b.failover_input_device
        && *failover_input_device_name == b.failover_input_device_name
        && *monitor_device == b.monitor_device
        && *monitor_device_name == b.monitor_device_name
        && *monitor_enabled == b.monitor_enabled
        && *monitor_volume_db == b.monitor_volume_db
        && *secondary_output_enabled == b.secondary_output_enabled
        && *secondary_output_device == b.secondary_output_device
        && *secondary_output_device_name == b.secondary_output_device_name
        && *secondary_output_tap == b.secondary_output_tap
        && *screen_share_isolation == b.screen_share_isolation
        && *raw_capture == b.raw_capture
        && *low_latency_shared == b.low_latency_shared
        && *aec_ref_device == b.aec_ref_device
        && *aec_ref_device_name == b.aec_ref_device_name
        && *input_channel == b.input_channel
        && *buffer_ms == b.buffer_ms
        && *auto_start == b.auto_start
        && *auto_reconnect == b.auto_reconnect
        && *minimize_to_tray == b.minimize_to_tray
        && *mute_hotkey == b.mute_hotkey
        && *mute_mode == b.mute_mode
        && *ptt_release_ms == b.ptt_release_ms
        && *bypass_hotkey == b.bypass_hotkey
        && *preset_next_hotkey == b.preset_next_hotkey
        && *preset_prev_hotkey == b.preset_prev_hotkey
        && *lock_calibration_on_preset == b.lock_calibration_on_preset
        && *sound_cues == b.sound_cues
        && *muted_talk_alert == b.muted_talk_alert
        && *osd_enabled == b.osd_enabled
        && *osd_click_through == b.osd_click_through
        && *osd_pos == b.osd_pos
        && *osd_style == b.osd_style
        && *osd_corner == b.osd_corner
        && *osd_scale == b.osd_scale
        && *osd_opacity == b.osd_opacity
        && *osd_show_lufs == b.osd_show_lufs
        && *osd_show_preset == b.osd_show_preset
        && *osd_show_gr == b.osd_show_gr
        && *osd_show_app_profile == b.osd_show_app_profile
        && *tray_notifications == b.tray_notifications
        && *start_minimized == b.start_minimized
        && *minimize_button_to_tray == b.minimize_button_to_tray
        && *setup_done == b.setup_done
        && *mic_vol_lock_enabled == b.mic_vol_lock_enabled
        && *mic_vol_lock_pct == b.mic_vol_lock_pct
        && *sync_windows_mic_mute == b.sync_windows_mic_mute
        && *device_profiles == b.device_profiles
        && *app_profile_rules == b.app_profile_rules
        && *auto_switch_profiles == b.auto_switch_profiles
        && *api_enabled == b.api_enabled
        && *api_port == b.api_port
        && *noise_profile == b.noise_profile
        && *noise_profile_gain_db == b.noise_profile_gain_db
        && *voiceprint_profile == b.voiceprint_profile
        && *aero_tint == b.aero_tint
        && *custom_tint_rgb == b.custom_tint_rgb
        && *aero_opacity == b.aero_opacity
        && *aero_blur == b.aero_blur
        && *glass_sheen == b.glass_sheen
        && *dark_mode == b.dark_mode
        && *match_windows_theme == b.match_windows_theme
        && *analyzer_palette == b.analyzer_palette
        && *meter_style == b.meter_style
        && *meter_decay == b.meter_decay
        && *ui_density == b.ui_density
        && *show_signal_flow == b.show_signal_flow
        && *mini_always_on_top == b.mini_always_on_top
        && *mini_slim_bar == b.mini_slim_bar
        && *sidebar_width == b.sidebar_width
        && *sidebar_collapsed == b.sidebar_collapsed
        && *ui_zoom == b.ui_zoom
        && *auto_check_updates == b.auto_check_updates
        && *auto_download_updates == b.auto_download_updates
        && *install_update_on_exit == b.install_update_on_exit
        && *skipped_update_version == b.skipped_update_version
        && *window_pos == b.window_pos
        && *window_size == b.window_size
        && *mini_pos == b.mini_pos
}

// ---------------------------------------------------------------------------
// Windows 7 Aero styling & custom painters (Light + Dark Aero Glass)
// ---------------------------------------------------------------------------
fn setup_win7_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let mut loaded = false;
    let fonts_dir = std::env::var_os("WINDIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("C:\\Windows"))
        .join("Fonts");
    if let Ok(bytes) = std::fs::read(fonts_dir.join("segoeui.ttf")) {
        fonts.font_data.insert("segoe_ui".into(), Arc::new(FontData::from_owned(bytes)));
        fonts
            .families
            .entry(FontFamily::Proportional)
            .or_default()
            .insert(0, "segoe_ui".into());
        loaded = true;
    }
    if let Ok(bytes) = std::fs::read(fonts_dir.join("consola.ttf")) {
        fonts.font_data.insert("consolas".into(), Arc::new(FontData::from_owned(bytes)));
        fonts
            .families
            .entry(FontFamily::Monospace)
            .or_default()
            .insert(0, "consolas".into());
        loaded = true;
    }
    if loaded {
        ctx.set_fonts(fonts);
    }
}

fn apply_win7_theme(ctx: &egui::Context, dark: bool) {
    let th = ThemePalette::get(dark);
    let mode = if dark { egui::Theme::Dark } else { egui::Theme::Light };
    ctx.set_theme(mode);
    ctx.style_mut_of(mode, |style| {
        let v = &mut style.visuals;
        v.dark_mode = dark;
        v.panel_fill = th.panel_bg;
        v.window_fill = th.panel_bg;
        v.window_stroke = Stroke::new(1.0, th.border_strong);
        v.faint_bg_color = th.sidebar_bg;
        v.extreme_bg_color = if dark { Color32::from_rgb(13, 19, 28) } else { WIN_WHITE };
        v.override_text_color = Some(th.text);
        v.selection.bg_fill = if dark { Color32::from_rgb(44, 128, 214) } else { Color32::from_rgb(51, 153, 255) };
        v.selection.stroke = Stroke::new(1.0, if dark { Color32::from_rgb(112, 194, 255) } else { Color32::from_rgb(38, 122, 204) });

        v.widgets.noninteractive.bg_fill = th.sidebar_bg;
        v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, th.border);
        v.widgets.noninteractive.fg_stroke = Stroke::new(1.0, th.text);
        v.widgets.noninteractive.corner_radius = CornerRadius::same(3);

        if dark {
            v.widgets.inactive.bg_fill = Color32::from_rgb(34, 47, 66);
            v.widgets.inactive.weak_bg_fill = Color32::from_rgb(28, 39, 55);
            v.widgets.inactive.bg_stroke = Stroke::new(1.0, Color32::from_rgb(64, 88, 118));
            v.widgets.inactive.fg_stroke = Stroke::new(1.0, th.text);
            v.widgets.inactive.corner_radius = CornerRadius::same(3);

            v.widgets.hovered.bg_fill = Color32::from_rgb(44, 66, 94);
            v.widgets.hovered.weak_bg_fill = Color32::from_rgb(38, 56, 82);
            v.widgets.hovered.bg_stroke = Stroke::new(1.0, Color32::from_rgb(96, 168, 232));
            v.widgets.hovered.fg_stroke = Stroke::new(1.0, Color32::from_rgb(245, 250, 255));
            v.widgets.hovered.corner_radius = CornerRadius::same(3);

            v.widgets.active.bg_fill = Color32::from_rgb(52, 86, 128);
            v.widgets.active.weak_bg_fill = Color32::from_rgb(46, 76, 114);
            v.widgets.active.bg_stroke = Stroke::new(1.0, Color32::from_rgb(118, 194, 255));
            v.widgets.active.fg_stroke = Stroke::new(1.0, WIN_WHITE);
            v.widgets.active.corner_radius = CornerRadius::same(3);

            v.widgets.open.bg_fill = Color32::from_rgb(38, 58, 86);
            v.widgets.open.weak_bg_fill = Color32::from_rgb(34, 52, 76);
            v.widgets.open.bg_stroke = Stroke::new(1.0, Color32::from_rgb(96, 168, 232));
        } else {
            v.widgets.inactive.bg_fill = Color32::from_rgb(236, 241, 247);
            v.widgets.inactive.weak_bg_fill = Color32::from_rgb(240, 245, 250);
            v.widgets.inactive.bg_stroke = Stroke::new(1.0, Color32::from_rgb(166, 180, 196));
            v.widgets.inactive.fg_stroke = Stroke::new(1.0, th.text);
            v.widgets.inactive.corner_radius = CornerRadius::same(3);

            v.widgets.hovered.bg_fill = Color32::from_rgb(226, 242, 254);
            v.widgets.hovered.weak_bg_fill = Color32::from_rgb(232, 245, 255);
            v.widgets.hovered.bg_stroke = Stroke::new(1.0, Color32::from_rgb(60, 127, 177));
            v.widgets.hovered.fg_stroke = Stroke::new(1.0, Color32::from_rgb(12, 36, 68));
            v.widgets.hovered.corner_radius = CornerRadius::same(3);

            v.widgets.active.bg_fill = Color32::from_rgb(196, 229, 246);
            v.widgets.active.weak_bg_fill = Color32::from_rgb(206, 234, 250);
            v.widgets.active.bg_stroke = Stroke::new(1.0, Color32::from_rgb(44, 98, 139));
            v.widgets.active.fg_stroke = Stroke::new(1.0, Color32::from_rgb(10, 30, 56));
            v.widgets.active.corner_radius = CornerRadius::same(3);

            v.widgets.open.bg_fill = Color32::from_rgb(220, 238, 252);
            v.widgets.open.weak_bg_fill = Color32::from_rgb(220, 238, 252);
            v.widgets.open.bg_stroke = Stroke::new(1.0, Color32::from_rgb(60, 127, 177));
        }

        v.slider_trailing_fill = true;
        style.spacing.slider_width = 230.0;
        style.spacing.item_spacing = vec2(8.0, 6.0);
    });
}

fn title_case(k: ModuleKind) -> &'static str {
    match k {
        ModuleKind::NoiseSuppression => "Noise Suppression",
        ModuleKind::HighPass => "High-Pass Filter",
        ModuleKind::Expander => "Downward Expander",
        ModuleKind::DeEsser => "De-Esser & De-Breath",
        ModuleKind::Eq => "Parametric Equalizer (EQ)",
        ModuleKind::Compressor => "Compressor",
        ModuleKind::Limiter => "Safety Limiter",
    }
}

fn paint_vgrad(p: &egui::Painter, rect: Rect, top: Color32, bottom: Color32) {
    let mut mesh = Mesh::default();
    mesh.colored_vertex(rect.left_top(), top);
    mesh.colored_vertex(rect.right_top(), top);
    mesh.colored_vertex(rect.right_bottom(), bottom);
    mesh.colored_vertex(rect.left_bottom(), bottom);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    p.add(Shape::mesh(mesh));
}

fn mix_rgb(a: [u8; 3], b: [u8; 3], t: f32) -> [u8; 3] {
    let t = t.clamp(0.0, 1.0);
    [
        (a[0] as f32 * (1.0 - t) + b[0] as f32 * t).round() as u8,
        (a[1] as f32 * (1.0 - t) + b[1] as f32 * t).round() as u8,
        (a[2] as f32 * (1.0 - t) + b[2] as f32 * t).round() as u8,
    ]
}

fn paint_rim_glass(p: &egui::Painter, rect: Rect, rgb: [u8; 3], opacity: f32, dark: bool) {
    let base = if dark { mix_rgb(rgb, [10, 16, 26], 0.68) } else { rgb };
    let op = opacity.clamp(0.0, 1.0);
    let a = (op * 245.0).round().clamp(12.0, 245.0) as u8;
    p.rect_filled(rect, CornerRadius::ZERO, Color32::from_rgba_unmultiplied(base[0], base[1], base[2], a));
}

fn paint_side_glass_rims(p: &egui::Painter, rect: Rect, rgb: [u8; 3], opacity: f32, dark: bool) {
    paint_rim_glass(p, Rect::from_min_max(rect.min, pos2(rect.left() + 5.0, rect.bottom())), rgb, opacity, dark);
    paint_rim_glass(p, Rect::from_min_max(pos2(rect.right() - 5.0, rect.top()), rect.max), rgb, opacity, dark);
}

fn cmd_divider(ui: &mut Ui) {
    let th = pal(ui);
    let (sep, _) = ui.allocate_exact_size(vec2(6.0, 22.0), Sense::hover());
    ui.painter().line_segment([pos2(sep.center().x, sep.top()), pos2(sep.center().x, sep.bottom())], Stroke::new(1.0, th.border));
    ui.painter().line_segment([pos2(sep.center().x + 1.0, sep.top()), pos2(sep.center().x + 1.0, sep.bottom())], Stroke::new(1.0, th.cmd_top_hi));
}

#[derive(Clone, Copy)]
enum CaptionKind {
    Help,
    Pin { pinned: bool },
    SlimToggle { slim: bool },
    ThemeToggle { dark: bool },
    MiniCollapse,
    MiniExpand,
    Minimize,
    Maximize,
    Restore,
    Close,
}

fn aero_caption_button(ui: &mut Ui, rect: Rect, id: &str, kind: CaptionKind, tip: Option<&str>) -> bool {
    let mut resp = ui.interact(rect, ui.scope_id().with(id), Sense::click());
    if let Some(t) = tip {
        resp = resp.on_hover_text(t);
    }
    let hovered = resp.hovered();
    let pressed = resp.is_pointer_button_down_on();
    if hovered && ui.is_enabled() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let p = ui.painter();
    let mid = rect.top() + rect.height() * 0.48;
    let is_close = matches!(kind, CaptionKind::Close);
    let (t1, t2, b1, b2, border) = if is_close {
        if pressed {
            (
                Color32::from_rgba_unmultiplied(210, 92, 86, 235),
                Color32::from_rgba_unmultiplied(182, 42, 36, 235),
                Color32::from_rgba_unmultiplied(154, 18, 14, 240),
                Color32::from_rgba_unmultiplied(184, 44, 38, 235),
                Color32::from_rgba_unmultiplied(92, 22, 18, 220),
            )
        } else if hovered {
            (
                Color32::from_rgba_unmultiplied(255, 148, 138, 248),
                Color32::from_rgba_unmultiplied(240, 74, 62, 248),
                Color32::from_rgba_unmultiplied(216, 24, 16, 250),
                Color32::from_rgba_unmultiplied(246, 86, 64, 248),
                Color32::from_rgba_unmultiplied(128, 32, 26, 235),
            )
        } else {
            (
                Color32::from_rgba_unmultiplied(238, 142, 132, 200),
                Color32::from_rgba_unmultiplied(214, 82, 72, 200),
                Color32::from_rgba_unmultiplied(186, 42, 34, 210),
                Color32::from_rgba_unmultiplied(212, 84, 74, 200),
                Color32::from_rgba_unmultiplied(110, 42, 38, 200),
            )
        }
    } else if pressed {
        (
            Color32::from_rgba_unmultiplied(150, 204, 242, 225),
            Color32::from_rgba_unmultiplied(96, 174, 228, 225),
            Color32::from_rgba_unmultiplied(54, 146, 212, 230),
            Color32::from_rgba_unmultiplied(96, 184, 236, 225),
            Color32::from_rgba_unmultiplied(44, 92, 134, 210),
        )
    } else if hovered {
        (
            Color32::from_rgba_unmultiplied(212, 240, 255, 235),
            Color32::from_rgba_unmultiplied(144, 212, 252, 235),
            Color32::from_rgba_unmultiplied(86, 182, 246, 240),
            Color32::from_rgba_unmultiplied(148, 222, 255, 235),
            Color32::from_rgba_unmultiplied(64, 118, 164, 220),
        )
    } else {
        (
            Color32::from_rgba_unmultiplied(240, 248, 255, 130),
            Color32::from_rgba_unmultiplied(192, 222, 248, 120),
            Color32::from_rgba_unmultiplied(154, 198, 236, 130),
            Color32::from_rgba_unmultiplied(192, 222, 248, 125),
            Color32::from_rgba_unmultiplied(72, 112, 152, 180),
        )
    };

    let inner = rect.shrink(1.0);
    paint_vgrad(p, Rect::from_min_max(inner.min, pos2(inner.right(), mid)), t1, t2);
    paint_vgrad(p, Rect::from_min_max(pos2(inner.left(), mid), inner.max), b1, b2);
    p.rect_stroke(rect, CornerRadius::same(2), Stroke::new(1.0, border), StrokeKind::Inside);
    p.rect_stroke(inner, CornerRadius::same(1), Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 150)), StrokeKind::Inside);

    let c = rect.center();
    let shadow = Color32::from_rgba_unmultiplied(0, 20, 42, 150);
    let fg = WIN_WHITE;
    match kind {
        CaptionKind::Help => {
            p.text(c + vec2(0.0, 0.8), Align2::CENTER_CENTER, "?", FontId::proportional(13.0), shadow);
            p.text(c, Align2::CENTER_CENTER, "?", FontId::proportional(13.0), fg);
        }
        CaptionKind::Pin { pinned } => {
            let col = if pinned { AERO_CYAN } else { fg };
            p.circle_filled(c + vec2(0.0, -2.5), 3.0, col);
            p.line_segment([c + vec2(-3.5, 0.5), c + vec2(3.5, 0.5)], Stroke::new(1.6, col));
            p.line_segment([c + vec2(0.0, 0.5), c + vec2(0.0, 4.8)], Stroke::new(1.6, col));
        }
        CaptionKind::SlimToggle { slim } => {
            let r = Rect::from_center_size(c, vec2(9.0, if slim { 7.5 } else { 3.5 }));
            p.rect_stroke(r, CornerRadius::same(1), Stroke::new(1.4, fg), StrokeKind::Inside);
            if !slim {
                p.line_segment([c + vec2(-4.0, -3.5), c + vec2(4.0, -3.5)], Stroke::new(1.2, fg));
            }
        }
        CaptionKind::ThemeToggle { dark } => {
            if dark {
                // Crisp glowing Sun icon (click to switch to Light Aero)
                let sun = Color32::from_rgb(255, 224, 118);
                p.circle_filled(c, 2.9, sun);
                for k in 0..8 {
                    let a = k as f32 * std::f32::consts::FRAC_PI_4;
                    let dir = vec2(a.cos(), a.sin());
                    p.line_segment([c + dir * 4.3, c + dir * 5.9], Stroke::new(1.25, sun));
                }
            } else {
                // True crescent Moon arc (works cleanly over any translucent Aero glass tint)
                let arc = |off: egui::Vec2, r: f32, w: f32, col: Color32| {
                    let pts: Vec<Pos2> = (0..=10)
                        .map(|i| {
                            let t = i as f32 / 10.0;
                            let a = 0.72 + t * 4.25; // clean crescent C-curve facing upper-right
                            c + off + vec2(a.cos() * r, a.sin() * r)
                        })
                        .collect();
                    p.add(Shape::line(pts, Stroke::new(w, col)));
                };
                arc(vec2(0.0, 0.9), 4.1, 2.5, shadow);
                arc(vec2(0.0, 0.0), 4.1, 2.2, fg);
                p.circle_filled(c + vec2(2.6, -2.5), 1.0, fg);
            }
        }
        CaptionKind::MiniCollapse => {
            // Compact gadget icon: small floating bar + downward chevron
            let tri_sh = vec![c + vec2(-4.0, -1.0), c + vec2(4.0, -1.0), c + vec2(0.0, 3.8)];
            let tri = vec![c + vec2(-4.0, -2.0), c + vec2(4.0, -2.0), c + vec2(0.0, 2.8)];
            p.add(Shape::convex_polygon(tri_sh, shadow, Stroke::NONE));
            p.add(Shape::convex_polygon(tri, fg, Stroke::NONE));
            p.rect_filled(Rect::from_center_size(c + vec2(0.0, -4.5), vec2(8.0, 1.5)), CornerRadius::ZERO, fg);
        }
        CaptionKind::MiniExpand => {
            let tri_sh = vec![c + vec2(-4.0, 3.2), c + vec2(4.0, 3.2), c + vec2(0.0, -1.6)];
            let tri = vec![c + vec2(-4.0, 2.2), c + vec2(4.0, 2.2), c + vec2(0.0, -2.6)];
            p.add(Shape::convex_polygon(tri_sh, shadow, Stroke::NONE));
            p.add(Shape::convex_polygon(tri, fg, Stroke::NONE));
            p.rect_filled(Rect::from_center_size(c + vec2(0.0, 4.4), vec2(8.0, 1.5)), CornerRadius::ZERO, fg);
        }
        CaptionKind::Minimize => {
            p.rect_filled(Rect::from_center_size(c + vec2(0.0, 3.5), vec2(9.0, 2.5)), CornerRadius::ZERO, shadow);
            p.rect_filled(Rect::from_center_size(c + vec2(0.0, 2.5), vec2(9.0, 2.0)), CornerRadius::ZERO, fg);
        }
        CaptionKind::Maximize => {
            let r = Rect::from_center_size(c, vec2(9.0, 8.0));
            p.rect_stroke(r.translate(vec2(0.0, 1.0)), CornerRadius::ZERO, Stroke::new(1.5, shadow), StrokeKind::Inside);
            p.rect_stroke(r, CornerRadius::ZERO, Stroke::new(1.5, fg), StrokeKind::Inside);
            p.line_segment([r.left_top() + vec2(0.0, 1.0), r.right_top() + vec2(0.0, 1.0)], Stroke::new(2.0, fg));
        }
        CaptionKind::Restore => {
            let back = Rect::from_center_size(c + vec2(1.5, -1.5), vec2(7.0, 6.0));
            let front = Rect::from_center_size(c + vec2(-1.5, 1.5), vec2(7.0, 6.0));
            p.rect_stroke(back, CornerRadius::ZERO, Stroke::new(1.3, fg), StrokeKind::Inside);
            p.rect_stroke(front, CornerRadius::ZERO, Stroke::new(1.5, fg), StrokeKind::Inside);
        }
        CaptionKind::Close => {
            for (off, col) in [(vec2(0.0, 1.0), shadow), (vec2(0.0, 0.0), fg)] {
                p.line_segment([c + vec2(-4.0, -3.5) + off, c + vec2(4.0, 3.5) + off], Stroke::new(2.0, col));
                p.line_segment([c + vec2(4.0, -3.5) + off, c + vec2(-4.0, 3.5) + off], Stroke::new(2.0, col));
            }
        }
    }
    resp.clicked()
}

fn handle_window_resize(ui: &mut Ui, mini_mode: bool) {
    if ui.input(|i| i.viewport().maximized.unwrap_or(false)) || ui.ctx().dragged_id().is_some() {
        return;
    }
    let rect = ui.ctx().content_rect();
    let Some(pos) = ui.ctx().pointer_latest_pos() else {
        return;
    };
    let b = 5.0;
    let left = pos.x <= rect.left() + b;
    let right = pos.x >= rect.right() - b;
    // Don't hijack the top pixels of the Aero caption buttons (including Help / Theme / Pin / Slim)!
    let cap_zone = if mini_mode { 172.0 } else { 202.0 };
    let over_captions = pos.x >= rect.right() - cap_zone && pos.x < rect.right() - b;
    let top = pos.y <= rect.top() + b && !over_captions;
    let bottom = pos.y >= rect.bottom() - b;

    use egui::ResizeDirection as D;
    let dir = match (left, right, top, bottom) {
        (true, _, true, _) => Some((D::NorthWest, egui::CursorIcon::ResizeNwSe)),
        (_, true, true, _) => Some((D::NorthEast, egui::CursorIcon::ResizeNeSw)),
        (true, _, _, true) => Some((D::SouthWest, egui::CursorIcon::ResizeNeSw)),
        (_, true, _, true) => Some((D::SouthEast, egui::CursorIcon::ResizeNwSe)),
        (true, _, _, _) => Some((D::West, egui::CursorIcon::ResizeHorizontal)),
        (_, true, _, _) => Some((D::East, egui::CursorIcon::ResizeHorizontal)),
        (_, _, true, _) => Some((D::North, egui::CursorIcon::ResizeVertical)),
        (_, _, _, true) => Some((D::South, egui::CursorIcon::ResizeVertical)),
        _ => None,
    };
    if let Some((d, cursor)) = dir {
        ui.ctx().set_cursor_icon(cursor);
        if ui.input(|i| i.pointer.primary_pressed()) {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::BeginResize(d));
        }
    }
}

fn paint_translucent_aero_glass(p: &egui::Painter, rect: Rect, rgb: [u8; 3], opacity: f32, sheen_amt: f32, dark: bool) {
    // Translucent Windows 7 Aero Glass overlay — scales smoothly from crystal-clear see-through
    // glass (opacity = 0.0) to rich solid Aero tint (opacity = 1.0), with adjustable diagonal sheen.
    let op = opacity.clamp(0.0, 1.0);
    let sh_mul = sheen_amt.clamp(0.0, 1.0);
    let (c1, c2, c3, c4, edge, a1, a2, a3, a4, sheen_a, top_hi_a) = if dark {
        let base = mix_rgb(rgb, [10, 17, 28], 0.68);
        let c1 = mix_rgb(base, [130, 185, 240], 0.24);
        let c2 = base;
        let c3 = mix_rgb(base, [4, 8, 15], 0.42);
        let c4 = mix_rgb(base, [30, 48, 72], 0.28);
        let edge = mix_rgb(rgb, [80, 130, 185], 0.40);
        let a1 = (op * 232.0).round().clamp(0.0, 240.0) as u8;
        let a2 = (op * 242.0).round().clamp(0.0, 246.0) as u8;
        let a3 = (op * 250.0).round().clamp(0.0, 252.0) as u8;
        let a4 = (op * 246.0).round().clamp(0.0, 250.0) as u8;
        let sh = ((8.0 + op * 36.0) * sh_mul).round().clamp(0.0, 56.0) as u8;
        let hi = (34.0 + op * 64.0).round().clamp(30.0, 108.0) as u8;
        (c1, c2, c3, c4, edge, a1, a2, a3, a4, sh, hi)
    } else {
        let c1 = mix_rgb(rgb, [255, 255, 255], 0.34);
        let c2 = rgb;
        let c3 = mix_rgb(rgb, [0, 12, 28], 0.22);
        let c4 = mix_rgb(rgb, [235, 246, 255], 0.16);
        let edge = mix_rgb(rgb, [16, 36, 62], 0.45);
        let a1 = (op * 242.0).round().clamp(0.0, 245.0) as u8;
        let a2 = (op * 224.0).round().clamp(0.0, 232.0) as u8;
        let a3 = (op * 238.0).round().clamp(0.0, 244.0) as u8;
        let a4 = (op * 248.0).round().clamp(0.0, 250.0) as u8;
        let sh = ((16.0 + op * 64.0) * sh_mul).round().clamp(0.0, 92.0) as u8;
        let hi = (72.0 + op * 135.0).round().clamp(68.0, 210.0) as u8;
        (c1, c2, c3, c4, edge, a1, a2, a3, a4, sh, hi)
    };

    let mid = rect.top() + rect.height() * 0.45;
    paint_vgrad(
        p,
        Rect::from_min_max(rect.min, pos2(rect.right(), mid)),
        Color32::from_rgba_unmultiplied(c1[0], c1[1], c1[2], a1),
        Color32::from_rgba_unmultiplied(c2[0], c2[1], c2[2], a2),
    );
    paint_vgrad(
        p,
        Rect::from_min_max(pos2(rect.left(), mid), rect.max),
        Color32::from_rgba_unmultiplied(c3[0], c3[1], c3[2], a3),
        Color32::from_rgba_unmultiplied(c4[0], c4[1], c4[2], a4),
    );

    // Signature Windows 7 Aero diagonal light reflection streaks (user-adjustable sheen)
    if sheen_a >= 2 {
        let clip = p.with_clip_rect(rect);
        let sheen = Color32::from_rgba_unmultiplied(220, 242, 255, sheen_a);
        for (x0, w) in [(rect.left() + 72.0, 68.0), (rect.left() + 166.0, 22.0), (rect.right() - 290.0, 82.0)] {
            let poly = vec![
                pos2(x0 + 36.0, rect.top()),
                pos2(x0 + 36.0 + w, rect.top()),
                pos2(x0 + w, rect.bottom()),
                pos2(x0, rect.bottom()),
            ];
            clip.add(Shape::convex_polygon(poly, sheen, Stroke::NONE));
        }
    }

    // Crisp top specular gleam + bottom bevel border
    p.line_segment([pos2(rect.left(), rect.top() + 1.5), pos2(rect.right(), rect.top() + 1.5)], Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, top_hi_a)));
    p.line_segment(
        [pos2(rect.left() + 5.0, rect.bottom() - 0.5), pos2(rect.right() - 5.0, rect.bottom() - 0.5)],
        Stroke::new(1.0, Color32::from_rgba_unmultiplied(edge[0], edge[1], edge[2], 210)),
    );
}

fn paint_command_bar(p: &egui::Painter, rect: Rect, dark: bool) {
    let th = ThemePalette::get(dark);
    let mid = rect.top() + rect.height() * 0.48;
    paint_vgrad(p, Rect::from_min_max(rect.min, pos2(rect.right(), mid)), th.cmd_t1, th.cmd_t2);
    paint_vgrad(p, Rect::from_min_max(pos2(rect.left(), mid), rect.max), th.cmd_b1, th.cmd_b2);
    p.line_segment([pos2(rect.left(), rect.top() + 0.5), pos2(rect.right(), rect.top() + 0.5)], Stroke::new(1.0, th.cmd_top_hi));
    p.line_segment([pos2(rect.left(), rect.bottom() - 0.5), pos2(rect.right(), rect.bottom() - 0.5)], Stroke::new(1.0, th.cmd_bot_line));
}

fn paint_aero_orb(p: &egui::Painter, center: Pos2, radius: f32, color: Color32) {
    p.circle_filled(center, radius, Color32::from_rgb(44, 82, 120));
    p.circle_filled(center, radius - 1.2, Color32::from_rgb(234, 244, 255));
    p.circle_filled(center, radius - 2.3, color);
    p.circle_filled(center - vec2(0.0, radius * 0.3), radius * 0.45, Color32::from_rgba_unmultiplied(255, 255, 255, 140));
}

fn paint_btn_icon(p: &egui::Painter, icon: BtnIcon, center: Pos2, col: Color32) {
    match icon {
        BtnIcon::None => {}
        BtnIcon::Play => {
            let pts = vec![center + vec2(-3.5, -4.5), center + vec2(4.5, 0.0), center + vec2(-3.5, 4.5)];
            p.add(Shape::convex_polygon(pts, col, Stroke::NONE));
        }
        BtnIcon::Stop => {
            p.rect_filled(Rect::from_center_size(center, vec2(8.0, 8.0)), CornerRadius::same(1), col);
        }
        BtnIcon::Record => {
            p.circle(center, 4.5, AERO_RED, Stroke::new(1.0, Color32::from_rgb(138, 22, 22)));
            p.circle_filled(center - vec2(1.0, 1.3), 1.5, Color32::from_rgba_unmultiplied(255, 255, 255, 160));
        }
        BtnIcon::Mic | BtnIcon::MicMuted => {
            p.rect(Rect::from_center_size(center - vec2(0.0, 1.5), vec2(5.0, 7.5)), CornerRadius::same(3), col, Stroke::NONE, StrokeKind::Inside);
            p.line_segment([center + vec2(0.0, 2.5), center + vec2(0.0, 5.5)], Stroke::new(1.4, col));
            p.line_segment([center + vec2(-3.0, 5.5), center + vec2(3.0, 5.5)], Stroke::new(1.4, col));
            if matches!(icon, BtnIcon::MicMuted) {
                p.line_segment([center + vec2(-5.5, -5.0), center + vec2(5.5, 5.0)], Stroke::new(1.8, WIN_WHITE));
            }
        }
        BtnIcon::Headphones => {
            let pts: Vec<Pos2> = (0..=8)
                .map(|i| {
                    let a = std::f32::consts::PI * (1.0 + i as f32 / 8.0);
                    center + vec2(a.cos() * 4.8, a.sin() * 4.8 + 0.5)
                })
                .collect();
            p.add(Shape::line(pts, Stroke::new(1.5, col)));
            p.rect_filled(Rect::from_center_size(center + vec2(-4.8, 2.2), vec2(2.6, 5.0)), CornerRadius::same(1), col);
            p.rect_filled(Rect::from_center_size(center + vec2(4.8, 2.2), vec2(2.6, 5.0)), CornerRadius::same(1), col);
        }
        BtnIcon::Refresh => {
            let pts: Vec<Pos2> = (0..=10)
                .map(|i| {
                    let a = -0.5 + (i as f32 / 10.0) * 5.0;
                    center + vec2(a.cos() * 4.4, a.sin() * 4.4)
                })
                .collect();
            p.add(Shape::line(pts, Stroke::new(1.4, col)));
            p.circle_filled(center + vec2(3.8, -2.0), 1.6, col);
        }
        BtnIcon::Wand => {
            p.line_segment([center + vec2(-4.5, 4.5), center + vec2(2.5, -2.5)], Stroke::new(1.8, col));
            p.circle_filled(center + vec2(3.5, -3.5), 2.0, AERO_CYAN);
            p.circle_filled(center + vec2(-1.0, -4.5), 1.1, AERO_AMBER);
        }
        BtnIcon::Shield => {
            let pts = vec![
                center + vec2(0.0, -5.2),
                center + vec2(4.4, -3.4),
                center + vec2(3.8, 1.4),
                center + vec2(0.0, 5.2),
                center + vec2(-3.8, 1.4),
                center + vec2(-4.4, -3.4),
                center + vec2(0.0, -5.2),
            ];
            p.add(Shape::line(pts, Stroke::new(1.3, col)));
            p.line_segment([center + vec2(-2.0, 0.2), center + vec2(-0.4, 2.0)], Stroke::new(1.4, col));
            p.line_segment([center + vec2(-0.4, 2.0), center + vec2(2.4, -1.6)], Stroke::new(1.4, col));
        }
    }
}

fn aero_button(ui: &mut Ui, label: &str, icon: BtnIcon, tone: BtnTone, active: bool, min_w: f32) -> egui::Response {
    let th = pal(ui);
    let dark = th.dark;
    let has_icon = !matches!(icon, BtnIcon::None);
    let icon_pad = if has_icon { 16.0 } else { 0.0 };
    let galley = ui.painter().layout_no_wrap(label.to_string(), FontId::proportional(12.5), th.text);
    let w = (galley.size().x + 18.0 + icon_pad).max(min_w);
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 26.0), Sense::click());
    let hovered = resp.hovered();
    let pressed = resp.is_pointer_button_down_on();
    if hovered && ui.is_enabled() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }

    let (t1, t2, b1, b2, border, text_col) = if dark {
        match (tone, pressed, hovered || active) {
            (BtnTone::Green, true, _) => (
                Color32::from_rgb(44, 152, 66),
                Color32::from_rgb(28, 122, 48),
                Color32::from_rgb(18, 96, 36),
                Color32::from_rgb(28, 118, 46),
                Color32::from_rgb(74, 202, 102),
                WIN_WHITE,
            ),
            (BtnTone::Green, false, _) => (
                Color32::from_rgb(56, 174, 80),
                Color32::from_rgb(34, 138, 56),
                Color32::from_rgb(22, 110, 42),
                Color32::from_rgb(34, 136, 56),
                Color32::from_rgb(84, 212, 110),
                Color32::from_rgb(238, 255, 242),
            ),
            (BtnTone::Red, true, _) => (
                Color32::from_rgb(186, 56, 56),
                Color32::from_rgb(154, 34, 34),
                Color32::from_rgb(126, 20, 20),
                Color32::from_rgb(152, 36, 36),
                Color32::from_rgb(236, 106, 106),
                WIN_WHITE,
            ),
            (BtnTone::Red, false, _) => (
                Color32::from_rgb(212, 74, 74),
                Color32::from_rgb(178, 42, 42),
                Color32::from_rgb(148, 26, 26),
                Color32::from_rgb(176, 46, 46),
                Color32::from_rgb(242, 116, 116),
                WIN_WHITE,
            ),
            (BtnTone::Amber, _, _) => (
                Color32::from_rgb(192, 138, 34),
                Color32::from_rgb(156, 104, 18),
                Color32::from_rgb(128, 82, 10),
                Color32::from_rgb(158, 106, 20),
                Color32::from_rgb(246, 194, 82),
                Color32::from_rgb(255, 248, 232),
            ),
            (BtnTone::Blue, true, _) => (
                Color32::from_rgb(52, 114, 176),
                Color32::from_rgb(36, 88, 146),
                Color32::from_rgb(26, 70, 122),
                Color32::from_rgb(38, 92, 150),
                Color32::from_rgb(108, 186, 252),
                WIN_WHITE,
            ),
            (BtnTone::Blue, false, _) => (
                Color32::from_rgb(62, 132, 202),
                Color32::from_rgb(42, 102, 168),
                Color32::from_rgb(30, 82, 142),
                Color32::from_rgb(44, 106, 172),
                Color32::from_rgb(112, 192, 255),
                Color32::from_rgb(238, 248, 255),
            ),
            (BtnTone::Neutral, true, _) => (
                Color32::from_rgb(44, 68, 98),
                Color32::from_rgb(34, 54, 80),
                Color32::from_rgb(26, 44, 66),
                Color32::from_rgb(34, 56, 82),
                Color32::from_rgb(98, 164, 224),
                WIN_WHITE,
            ),
            (BtnTone::Neutral, false, true) => (
                Color32::from_rgb(54, 78, 108),
                Color32::from_rgb(42, 62, 88),
                Color32::from_rgb(32, 50, 74),
                Color32::from_rgb(42, 64, 92),
                Color32::from_rgb(98, 164, 226),
                Color32::from_rgb(242, 249, 255),
            ),
            (BtnTone::Neutral, false, false) => (
                Color32::from_rgb(44, 58, 78),
                Color32::from_rgb(34, 46, 64),
                Color32::from_rgb(26, 37, 52),
                Color32::from_rgb(33, 46, 63),
                Color32::from_rgb(66, 90, 120),
                th.text,
            ),
        }
    } else {
        match (tone, pressed, hovered || active) {
            (BtnTone::Green, true, _) => (
                Color32::from_rgb(104, 212, 120),
                Color32::from_rgb(56, 178, 72),
                Color32::from_rgb(28, 146, 44),
                Color32::from_rgb(48, 172, 64),
                Color32::from_rgb(28, 110, 42),
                WIN_WHITE,
            ),
            (BtnTone::Green, false, _) => (
                Color32::from_rgb(142, 236, 152),
                Color32::from_rgb(82, 206, 94),
                Color32::from_rgb(38, 168, 54),
                Color32::from_rgb(72, 204, 86),
                Color32::from_rgb(42, 136, 56),
                Color32::from_rgb(10, 48, 16),
            ),
            (BtnTone::Red, true, _) => (
                Color32::from_rgb(236, 126, 126),
                Color32::from_rgb(208, 66, 66),
                Color32::from_rgb(176, 30, 30),
                Color32::from_rgb(204, 54, 54),
                Color32::from_rgb(138, 28, 28),
                WIN_WHITE,
            ),
            (BtnTone::Red, false, _) => (
                Color32::from_rgb(252, 166, 166),
                Color32::from_rgb(236, 96, 96),
                Color32::from_rgb(204, 42, 42),
                Color32::from_rgb(228, 76, 76),
                Color32::from_rgb(164, 44, 44),
                WIN_WHITE,
            ),
            (BtnTone::Amber, _, _) => (
                Color32::from_rgb(255, 236, 168),
                Color32::from_rgb(248, 204, 84),
                Color32::from_rgb(232, 162, 24),
                Color32::from_rgb(248, 198, 74),
                Color32::from_rgb(178, 120, 18),
                Color32::from_rgb(72, 44, 0),
            ),
            (BtnTone::Blue, true, _) => (
                Color32::from_rgb(178, 222, 250),
                Color32::from_rgb(122, 192, 242),
                Color32::from_rgb(76, 158, 224),
                Color32::from_rgb(112, 188, 240),
                Color32::from_rgb(40, 102, 156),
                Color32::from_rgb(10, 38, 76),
            ),
            (BtnTone::Blue, false, _) => (
                Color32::from_rgb(218, 241, 255),
                Color32::from_rgb(168, 218, 252),
                Color32::from_rgb(116, 192, 246),
                Color32::from_rgb(162, 216, 252),
                Color32::from_rgb(60, 127, 177),
                Color32::from_rgb(12, 44, 84),
            ),
            (BtnTone::Neutral, true, _) => (
                Color32::from_rgb(210, 234, 248),
                Color32::from_rgb(174, 216, 240),
                Color32::from_rgb(142, 198, 232),
                Color32::from_rgb(174, 218, 244),
                Color32::from_rgb(44, 98, 139),
                th.text,
            ),
            (BtnTone::Neutral, false, true) => (
                Color32::from_rgb(236, 248, 255),
                Color32::from_rgb(216, 239, 253),
                Color32::from_rgb(190, 229, 252),
                Color32::from_rgb(214, 239, 253),
                Color32::from_rgb(60, 127, 177),
                Color32::from_rgb(12, 38, 72),
            ),
            (BtnTone::Neutral, false, false) => (
                Color32::from_rgb(250, 252, 254),
                Color32::from_rgb(236, 240, 245),
                Color32::from_rgb(220, 226, 233),
                Color32::from_rgb(234, 239, 245),
                Color32::from_rgb(146, 162, 180),
                th.text,
            ),
        }
    };

    let p = ui.painter();
    let mid = rect.top() + rect.height() * 0.48;
    let inner = rect.shrink(1.0);
    paint_vgrad(p, Rect::from_min_max(inner.min, pos2(inner.right(), mid)), t1, t2);
    paint_vgrad(p, Rect::from_min_max(pos2(inner.left(), mid), inner.max), b1, b2);
    p.rect_stroke(rect, CornerRadius::same(3), Stroke::new(1.0, border), StrokeKind::Inside);
    let inner_hi = if dark {
        Color32::from_rgba_unmultiplied(210, 236, 255, 48)
    } else {
        Color32::from_rgba_unmultiplied(255, 255, 255, 165)
    };
    p.rect_stroke(inner, CornerRadius::same(2), Stroke::new(1.0, inner_hi), StrokeKind::Inside);

    if has_icon {
        let total_w = 14.0 + galley.size().x;
        let x0 = rect.center().x - total_w * 0.5;
        paint_btn_icon(p, icon, pos2(x0 + 5.0, rect.center().y), text_col);
        p.text(pos2(x0 + 15.0, rect.center().y), Align2::LEFT_CENTER, label, FontId::proportional(12.5), text_col);
    } else {
        p.text(rect.center(), Align2::CENTER_CENTER, label, FontId::proportional(12.5), text_col);
    }
    resp
}

fn info_banner(ui: &mut Ui, fill: Color32, border: Color32, glass_rgb: [u8; 3], glass_op: f32, add: impl FnOnce(&mut Ui)) {
    let dark = ui.visuals().dark_mode;
    let w = ui.available_width();
    let mut r_outer = Rect::NOTHING;
    egui::Frame::new()
        .fill(Color32::TRANSPARENT)
        .inner_margin(egui::Margin { left: 5, right: 5, top: 0, bottom: 0 })
        .show(ui, |ui| {
            let resp = egui::Frame::new()
                .fill(fill)
                .stroke(Stroke::new(1.0, border))
                .inner_margin(egui::Margin::symmetric(10, 4))
                .show(ui, |ui| {
                    ui.set_width((w - 30.0).max(100.0));
                    ui.horizontal_wrapped(add);
                });
            r_outer = Rect::from_min_max(pos2(resp.response.rect.left() - 5.0, resp.response.rect.top()), pos2(resp.response.rect.right() + 5.0, resp.response.rect.bottom()));
        });
    if r_outer.is_positive() {
        paint_side_glass_rims(ui.painter(), r_outer, glass_rgb, glass_op, dark);
    }
}

fn win7_section(ui: &mut Ui, title: &str) {
    let th = pal(ui);
    ui.horizontal(|ui| {
        ui.label(RichText::new(title).font(FontId::proportional(13.0)).strong().color(th.heading));
        let avail = ui.available_width();
        if avail > 10.0 {
            let (r, _) = ui.allocate_exact_size(vec2(avail, 12.0), Sense::hover());
            ui.painter().line_segment(
                [pos2(r.left() + 4.0, r.center().y + 1.0), pos2(r.right(), r.center().y + 1.0)],
                Stroke::new(1.0, th.divider),
            );
        }
    });
    ui.add_space(2.0);
}

fn win7_card(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    let th = pal(ui);
    let resp = egui::Frame::new()
        .fill(th.card_bg)
        .stroke(Stroke::new(1.0, th.border))
        .corner_radius(CornerRadius::same(5))
        .inner_margin(12)
        .show(ui, add);
    let r = resp.response.rect;
    let p = ui.painter();
    p.line_segment(
        [pos2(r.left() + 4.0, r.top() + 1.5), pos2(r.right() - 4.0, r.top() + 1.5)],
        Stroke::new(1.0, th.card_sheen),
    );
    if th.dark {
        p.line_segment(
            [pos2(r.left() + 4.0, r.bottom() - 1.5), pos2(r.right() - 4.0, r.bottom() - 1.5)],
            Stroke::new(1.0, Color32::from_rgba_unmultiplied(6, 10, 18, 125)),
        );
    }
}

fn device_combo_optional(ui: &mut Ui, id: &str, sel: &mut Option<String>, list: &[DeviceEntry], none_label: &str) -> bool {
    let before = sel.clone();
    let text = match sel {
        None => none_label.to_string(),
        Some(s) => list.iter().find(|d| &d.id == s).map(|d| d.name.clone()).unwrap_or_else(|| "(missing device)".into()),
    };
    egui::ComboBox::from_id_salt(id)
        .selected_text(text)
        .width((ui.available_width() - 4.0).max(120.0))
        .truncate()
        .show_ui(ui, |ui| {
            ui.selectable_value(sel, None, none_label);
            for d in list {
                let label = if d.is_default { format!("{} (Default)", d.name) } else { d.name.clone() };
                ui.selectable_value(sel, Some(d.id.clone()), label);
            }
        });
    before != *sel
}

fn device_combo(ui: &mut Ui, id: &str, sel: &mut Option<String>, list: &[DeviceEntry]) -> bool {
    let before = sel.clone();
    let text = match sel {
        None => "System default".to_string(),
        Some(s) => list.iter().find(|d| &d.id == s).map(|d| d.name.clone()).unwrap_or_else(|| "(missing device)".into()),
    };
    egui::ComboBox::from_id_salt(id)
        .selected_text(text)
        .width((ui.available_width() - 4.0).max(120.0))
        .truncate()
        .show_ui(ui, |ui| {
        ui.selectable_value(sel, None, "System default");
        for d in list {
            let label = if d.is_default { format!("{} (Default)", d.name) } else { d.name.clone() };
            ui.selectable_value(sel, Some(d.id.clone()), label);
        }
    });
    before != *sel
}

fn aero_toggle_paint(p: &egui::Painter, rect: Rect, on: bool, hovered: bool, dark: bool) {
    let r = rect.height() / 2.0;
    let fill = if on {
        if hovered { Color32::from_rgb(56, 210, 82) } else { AERO_GREEN }
    } else if dark {
        if hovered { Color32::from_rgb(66, 86, 112) } else { Color32::from_rgb(48, 64, 86) }
    } else if hovered {
        Color32::from_rgb(196, 210, 226)
    } else {
        Color32::from_rgb(184, 196, 210)
    };
    let border = if on {
        if dark { Color32::from_rgb(76, 218, 104) } else { Color32::from_rgb(26, 130, 44) }
    } else if dark {
        Color32::from_rgb(78, 102, 132)
    } else {
        Color32::from_rgb(132, 148, 166)
    };
    p.rect(rect, CornerRadius::same(r as u8), fill, Stroke::new(1.0, border), StrokeKind::Inside);
    let sheen = Rect::from_min_max(pos2(rect.left() + 3.0, rect.top() + 1.5), pos2(rect.right() - 3.0, rect.center().y));
    p.rect_filled(sheen, CornerRadius::same((r * 0.5) as u8), Color32::from_rgba_unmultiplied(255, 255, 255, if dark { 55 } else { 95 }));
    let cx = if on { rect.right() - r } else { rect.left() + r };
    let c = pos2(cx, rect.center().y);
    p.circle(c, r - 2.2, Color32::from_rgb(244, 249, 255), Stroke::new(1.0, Color32::from_rgb(96, 118, 144)));
    p.circle_filled(c - vec2(0.0, 1.4), (r - 4.0).max(1.5), WIN_WHITE);
}

fn aero_toggle_mini(ui: &mut Ui, on: &mut bool, tip: Option<&str>) -> egui::Response {
    let th = pal(ui);
    let (rect, mut resp) = ui.allocate_exact_size(vec2(30.0, 15.0), Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if resp.clicked() {
        *on = !*on;
    }
    aero_toggle_paint(ui.painter(), rect, *on, resp.hovered(), th.dark);
    if let Some(t) = tip {
        resp = resp.on_hover_text(t);
    }
    resp
}

fn aero_toggle_switch(ui: &mut Ui, on: &mut bool, label: &str, heading_style: bool, tip: Option<&str>) -> egui::Response {
    let th = pal(ui);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 7.0;
        let (t_rect, mut t_resp) = ui.allocate_exact_size(vec2(30.0, 15.0), Sense::click());
        if t_resp.clicked() {
            *on = !*on;
        }
        let mut rt = RichText::new(label).color(if heading_style {
            th.heading
        } else if *on {
            th.text
        } else {
            th.text_muted
        });
        if heading_style {
            rt = rt.strong();
        }
        let mut l_resp = ui.add(egui::Label::new(rt).sense(Sense::click()));
        if l_resp.clicked() {
            *on = !*on;
            ui.ctx().request_repaint();
        }
        let hovered = t_resp.hovered() || l_resp.hovered();
        if hovered {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        aero_toggle_paint(ui.painter(), t_rect, *on, hovered, th.dark);
        if let Some(t) = tip {
            t_resp = t_resp.on_hover_text(t);
            l_resp = l_resp.on_hover_text(t);
        }
        t_resp.union(l_resp)
    })
    .inner
}

fn format_hz_short(hz: f32) -> String {
    if hz >= 10_000.0 {
        format!("{:.1} kHz", hz / 1000.0)
    } else if hz >= 1000.0 {
        format!("{:.2} kHz", hz / 1000.0)
    } else {
        format!("{hz:.0} Hz")
    }
}

fn params(ui: &mut Ui, id: &str, add: impl FnOnce(&mut Ui)) {
    egui::Grid::new(id).num_columns(2).spacing([14.0, 8.0]).show(ui, add);
}

fn row(ui: &mut Ui, label: &str, add: impl FnOnce(&mut Ui)) {
    let th = pal(ui);
    ui.label(RichText::new(label).color(th.text));
    ui.horizontal(add);
    ui.end_row();
}

#[allow(clippy::too_many_arguments)]
fn slider_def(
    ui: &mut Ui,
    label: &str,
    v: &mut f32,
    range: std::ops::RangeInclusive<f32>,
    suffix: &str,
    log: bool,
    default_val: f32,
    tip: &str,
) {
    let th = pal(ui);
    let modified = (*v - default_val).abs() > 0.05;
    let lbl_txt = if modified {
        RichText::new(format!("• {label}")).color(th.heading)
    } else {
        RichText::new(label).color(th.text)
    };
    ui.label(lbl_txt).on_hover_text(if modified {
        format!("{tip}\nModified from default ({default_val:.1}{suffix}) — double-click slider to reset.")
    } else {
        tip.to_string()
    });
    let resp = ui
        .add(egui::Slider::new(v, range).suffix(suffix).logarithmic(log).max_decimals(1))
        .on_hover_text(format!("{tip}\n(Double-click to reset to {default_val:.1}{suffix})"));
    if resp.double_clicked() {
        *v = default_val;
    }
    ui.end_row();
}

fn pct_slider_def(ui: &mut Ui, label: &str, v: &mut f32, default_val: f32, tip: &str) {
    let th = pal(ui);
    let modified = (*v - default_val).abs() > 0.015;
    let lbl_txt = if modified {
        RichText::new(format!("• {label}")).color(th.heading)
    } else {
        RichText::new(label).color(th.text)
    };
    ui.label(lbl_txt).on_hover_text(if modified {
        format!("{tip}\nModified from default ({:.0}%) — double-click slider to reset.", default_val * 100.0)
    } else {
        tip.to_string()
    });
    let mut pct = *v * 100.0;
    let resp = ui
        .add(egui::Slider::new(&mut pct, 0.0..=100.0).suffix(" %").max_decimals(0))
        .on_hover_text(format!("{tip}\n(Double-click to reset to {:.0}%)", default_val * 100.0));
    if resp.changed() {
        *v = pct / 100.0;
    }
    if resp.double_clicked() {
        *v = default_val;
    }
    ui.end_row();
}

/// Render segmented studio LED bars in ONE indexed GPU mesh (zero per-segment allocations).
fn paint_led_segments(p: &egui::Painter, rect: Rect, color_at: impl Fn(f32) -> Color32) {
    if rect.width() <= 1.5 || rect.height() <= 2.0 {
        return;
    }
    let seg_w = 4.0f32;
    let gap = 2.0f32;
    let est = ((rect.width() / (seg_w + gap)).ceil() as usize).max(1);
    let mut mesh = Mesh::default();
    mesh.vertices.reserve(est * 8);
    mesh.indices.reserve(est * 12);
    let sheen = Color32::from_rgba_unmultiplied(255, 255, 255, 110);
    let y0 = rect.top() + 1.0;
    let y1 = (rect.bottom() - 1.0).max(y0 + 1.0);
    let y_hi = (y0 + 1.5).min(y1);
    let mut push_quad = |x0: f32, x1: f32, top: f32, bot: f32, col: Color32| {
        let base = mesh.vertices.len() as u32;
        mesh.colored_vertex(pos2(x0, top), col);
        mesh.colored_vertex(pos2(x1, top), col);
        mesh.colored_vertex(pos2(x1, bot), col);
        mesh.colored_vertex(pos2(x0, bot), col);
        mesh.add_triangle(base, base + 1, base + 2);
        mesh.add_triangle(base, base + 2, base + 3);
    };
    let mut x = rect.left();
    while x + 1.5 < rect.right() {
        let x1 = (x + seg_w).min(rect.right());
        let col = color_at(x);
        push_quad(x, x1, y0, y1, col);
        push_quad(x, x1, y0, y_hi, sheen);
        x += seg_w + gap;
    }
    if !mesh.indices.is_empty() {
        p.add(Shape::mesh(mesh));
    }
}

fn paint_win7_bar_fill(p: &egui::Painter, rect: Rect, tone: BtnTone, style: MeterStyle) {
    if rect.width() <= 1.0 {
        return;
    }
    let (t1, t2, b1, b2, solid) = match tone {
        BtnTone::Green => (
            Color32::from_rgb(154, 246, 158),
            Color32::from_rgb(98, 228, 104),
            Color32::from_rgb(24, 198, 36),
            Color32::from_rgb(64, 226, 74),
            Color32::from_rgb(48, 204, 76),
        ),
        BtnTone::Amber => (
            Color32::from_rgb(255, 226, 134),
            Color32::from_rgb(248, 194, 62),
            Color32::from_rgb(228, 146, 8),
            Color32::from_rgb(248, 186, 48),
            Color32::from_rgb(240, 172, 34),
        ),
        BtnTone::Red => (
            Color32::from_rgb(255, 162, 162),
            Color32::from_rgb(242, 92, 92),
            Color32::from_rgb(212, 30, 30),
            Color32::from_rgb(236, 72, 72),
            Color32::from_rgb(226, 62, 62),
        ),
        _ => (
            Color32::from_rgb(164, 224, 255),
            Color32::from_rgb(98, 192, 246),
            Color32::from_rgb(38, 148, 226),
            Color32::from_rgb(78, 184, 242),
            Color32::from_rgb(56, 174, 240),
        ),
    };
    match style {
        MeterStyle::AeroGloss => {
            let mid = rect.top() + rect.height() * 0.48;
            paint_vgrad(p, Rect::from_min_max(rect.min, pos2(rect.right(), mid)), t1, t2);
            paint_vgrad(p, Rect::from_min_max(pos2(rect.left(), mid), rect.max), b1, b2);
        }
        MeterStyle::SegmentedLed => {
            paint_led_segments(p, rect, |_| solid);
        }
        MeterStyle::MinimalFlat => {
            p.rect_filled(rect, CornerRadius::same(1), solid);
            p.line_segment(
                [pos2(rect.left(), rect.top() + 0.5), pos2(rect.right(), rect.top() + 0.5)],
                Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 75)),
            );
        }
    }
}

fn paint_bar_readout(p: &egui::Painter, rect: Rect, text: String, th: &ThemePalette) {
    let font = FontId::monospace(10.5);
    let txt_col = if th.dark { Color32::from_rgb(242, 248, 255) } else { Color32::from_rgb(16, 30, 48) };
    let g = p.layout_no_wrap(text, font, txt_col);
    let pad_x = 6.0;
    let pill_w = (g.size().x + pad_x * 2.0).min((rect.width() - 6.0).max(20.0));
    let pill_h = (g.size().y + 3.0).min((rect.height() - 2.0).max(12.0));
    let bg = Rect::from_min_size(
        pos2(rect.right() - pill_w - 4.0, rect.center().y - pill_h * 0.5),
        vec2(pill_w, pill_h),
    );
    let (pill_fill, pill_stroke) = if th.dark {
        (
            Color32::from_rgba_unmultiplied(10, 16, 26, 212),
            Color32::from_rgba_unmultiplied(72, 114, 158, 132),
        )
    } else {
        (
            Color32::from_rgba_unmultiplied(247, 251, 255, 226),
            Color32::from_rgba_unmultiplied(128, 160, 194, 175),
        )
    };
    p.rect(bg, CornerRadius::same(3), pill_fill, Stroke::new(1.0, pill_stroke), StrokeKind::Inside);
    p.with_clip_rect(bg).galley(pos2(bg.right() - pad_x - g.size().x, bg.center().y - g.size().y * 0.5), g, txt_col);
}

fn win7_mini_progress(ui: &mut Ui, frac: f32, tone: BtnTone, width: f32) {
    let th = pal(ui);
    let (rect, _) = ui.allocate_exact_size(vec2(width, 14.0), Sense::hover());
    let p = ui.painter();
    paint_vgrad(p, rect, th.track_top, th.track_bot);
    let mut fill = rect.shrink(1.0);
    fill.set_width(fill.width() * frac.clamp(0.0, 1.0));
    paint_win7_bar_fill(p, fill, tone, MeterStyle::AeroGloss);
    p.rect_stroke(rect, CornerRadius::same(2), Stroke::new(1.0, th.track_border), StrokeKind::Inside);
}

fn win7_bar(ui: &mut Ui, label: &str, value: f32, max: f32, tone: BtnTone, text: String, style: MeterStyle) {
    let th = pal(ui);
    ui.label(RichText::new(label).color(th.text_muted).size(12.0));
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width().min(420.0), 17.0), Sense::hover());
    let p = ui.painter();
    paint_vgrad(p, rect, th.track_top, th.track_bot);
    let frac = (value / max).clamp(0.0, 1.0);
    let inner = rect.shrink(1.0);
    let mut fill = inner;
    fill.set_width(inner.width() * frac);
    paint_win7_bar_fill(p, fill, tone, style);
    p.rect_stroke(rect, CornerRadius::same(2), Stroke::new(1.0, th.track_border), StrokeKind::Inside);
    paint_bar_readout(p, rect, text, th);
}

fn win7_gr_bar(ui: &mut Ui, reduction_db: f32, max_db: f32, style: MeterStyle) {
    win7_bar(ui, "Gain reduction", reduction_db, max_db, BtnTone::Amber, format!("-{:.1} dB", reduction_db), style);
}

/// Center-zero bidirectional Win7 bar used for Auto-Leveler boost (+green) / cut (-amber).
fn win7_bipolar_bar(ui: &mut Ui, label: &str, db: f32, max_abs_db: f32, style: MeterStyle) {
    let th = pal(ui);
    ui.label(RichText::new(label).color(th.text_muted).size(12.0));
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width().min(420.0), 17.0), Sense::hover());
    let p = ui.painter();
    paint_vgrad(p, rect, th.track_top, th.track_bot);
    let inner = rect.shrink(1.0);
    let cx = inner.center().x;
    let frac = (db / max_abs_db.max(1.0)).clamp(-1.0, 1.0);
    if frac > 0.005 {
        let fill = Rect::from_min_max(pos2(cx, inner.top()), pos2(cx + inner.width() * 0.5 * frac, inner.bottom()));
        paint_win7_bar_fill(p, fill, BtnTone::Green, style);
    } else if frac < -0.005 {
        let fill = Rect::from_min_max(pos2(cx + inner.width() * 0.5 * frac, inner.top()), pos2(cx, inner.bottom()));
        paint_win7_bar_fill(p, fill, BtnTone::Amber, style);
    }
    p.line_segment([pos2(cx, inner.top()), pos2(cx, inner.bottom())], Stroke::new(1.0, th.border_strong));
    p.rect_stroke(rect, CornerRadius::same(2), Stroke::new(1.0, th.track_border), StrokeKind::Inside);
    paint_bar_readout(p, rect, format!("{db:+.1} dB"), th);
}

/// Dual Peak + RMS Windows 7 level meter supporting Aero Gloss, Studio LED, and Minimal Flat styles.
fn win7_dual_meter(ui: &mut Ui, rms_db: f32, peak_db: f32, show_target_zone: bool, show_scale: bool, style: MeterStyle) {
    let th = pal(ui);
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 20.0), Sense::hover());
    let p = ui.painter();
    paint_vgrad(p, rect, th.track_top, th.track_bot);

    let min = -60.0f32;
    let frac = |db: f32| ((db - min) / -min).clamp(0.0, 1.0);
    let inner = rect.shrink(1.0);

    // Subtle target loudness zone (-18 to -12 dB RMS) on Output meter
    if show_target_zone {
        let x0 = inner.left() + inner.width() * frac(-18.0);
        let x1 = inner.left() + inner.width() * frac(-12.0);
        p.rect_filled(
            Rect::from_min_max(pos2(x0, inner.top()), pos2(x1, inner.bottom())),
            CornerRadius::ZERO,
            Color32::from_rgba_unmultiplied(46, 206, 94, if th.dark { 42 } else { 28 }),
        );
    }

    // Translucent Peak range bar
    let peak_w = inner.width() * frac(peak_db);
    if peak_w > 1.0 {
        let mut pr = inner;
        pr.set_width(peak_w);
        let pcol = if peak_db > -1.0 {
            Color32::from_rgba_unmultiplied(238, 62, 62, 110)
        } else if peak_db > -9.0 {
            Color32::from_rgba_unmultiplied(244, 174, 34, 110)
        } else {
            Color32::from_rgba_unmultiplied(54, 210, 82, 95)
        };
        p.rect_filled(pr, CornerRadius::ZERO, pcol);
    }

    // Solid RMS loudness bar (clamped <= peak so it never visually overshoots the peak tick)
    let mut rms_r = inner;
    let rms_frac = frac(rms_db.min(peak_db));
    rms_r.set_width(inner.width() * rms_frac);
    if style == MeterStyle::SegmentedLed {
        // Multi-zone hardware VU LED segments in ONE GPU mesh: green -> amber (-12..-6 dB) -> red (> -6 dB)
        let inv_w = 1.0 / inner.width().max(1.0);
        paint_led_segments(p, rms_r, |x| {
            let pos_frac = ((x - inner.left()) * inv_w).clamp(0.0, 1.0);
            let seg_db = min + pos_frac * -min;
            if seg_db > -6.0 {
                Color32::from_rgb(236, 62, 62)
            } else if seg_db > -12.0 {
                Color32::from_rgb(246, 182, 34)
            } else {
                Color32::from_rgb(46, 214, 78)
            }
        });
    } else {
        let tone = if rms_db > -6.0 {
            BtnTone::Red
        } else if rms_db > -12.0 {
            BtnTone::Amber
        } else {
            BtnTone::Green
        };
        paint_win7_bar_fill(p, rms_r, tone, style);
    }

    // Bright peak hold tick line
    if peak_db > min + 0.5 {
        let px = inner.left() + peak_w;
        let tick_col = if peak_db > -1.0 {
            AERO_RED
        } else if peak_db > -9.0 {
            AERO_AMBER
        } else if th.dark {
            Color32::from_rgb(98, 244, 126)
        } else {
            Color32::from_rgb(14, 128, 34)
        };
        p.line_segment([pos2(px, inner.top()), pos2(px, inner.bottom())], Stroke::new(2.0, tick_col));
    }

    for mark in [-48.0, -36.0, -24.0, -18.0, -12.0, -6.0] {
        let x = rect.left() + rect.width() * frac(mark);
        p.line_segment([pos2(x, rect.top() + 1.0), pos2(x, rect.bottom() - 1.0)], Stroke::new(1.0, th.track_tick));
    }
    p.rect_stroke(rect, CornerRadius::same(3), Stroke::new(1.0, th.track_border), StrokeKind::Inside);

    let txt = if peak_db <= -89.0 {
        "-∞ dB".to_string()
    } else {
        format!("RMS {rms_db:.1} · Peak {peak_db:.1} dB")
    };
    paint_bar_readout(p, rect, txt, th);

    if show_scale {
        let (srect, _) = ui.allocate_exact_size(vec2(rect.width(), 11.0), Sense::hover());
        let sp = ui.painter();
        for mark in [-48.0, -36.0, -24.0, -18.0, -12.0, -6.0] {
            let x = srect.left() + srect.width() * frac(mark);
            sp.text(
                pos2(x, srect.center().y),
                Align2::CENTER_CENTER,
                format!("{mark:.0}"),
                FontId::monospace(8.8),
                th.text_muted,
            );
        }
        sp.text(
            pos2(srect.right() - 2.0, srect.center().y),
            Align2::RIGHT_CENTER,
            "0 dB",
            FontId::monospace(8.8),
            th.text_muted,
        );
    }
}

fn paint_pill_badge(ui: &mut Ui, text: &str, fill: Color32, border: Color32, text_col: Color32, tip: Option<&str>) {
    paint_pill_badge_font(ui, text, FontId::proportional(10.5), fill, border, text_col, tip);
}

fn paint_mono_pill_badge(ui: &mut Ui, text: &str, fill: Color32, border: Color32, text_col: Color32, tip: Option<&str>) {
    paint_pill_badge_font(ui, text, FontId::monospace(10.0), fill, border, text_col, tip);
}

fn paint_mono_pill_badge_lazy<F: FnOnce() -> String>(
    ui: &mut Ui,
    text: &str,
    fill: Color32,
    border: Color32,
    text_col: Color32,
    tip_fn: F,
) {
    let font = FontId::monospace(10.0);
    let g = ui.painter().layout_no_wrap(text.to_string(), font.clone(), text_col);
    let (rect, resp) = ui.allocate_exact_size(vec2(g.size().x + 12.0, 18.0), Sense::hover());
    let _ = resp.on_hover_ui(|ui| {
        ui.label(tip_fn());
    });
    let p = ui.painter();
    p.rect(rect, CornerRadius::same(9), fill, Stroke::new(1.0, border), StrokeKind::Inside);
    p.text(rect.center(), Align2::CENTER_CENTER, text, font, text_col);
}

fn paint_clickable_mono_pill(ui: &mut Ui, text: &str, fill: Color32, border: Color32, text_col: Color32, tip: &str) -> bool {
    let font = FontId::monospace(10.0);
    let g = ui.painter().layout_no_wrap(text.to_string(), font.clone(), text_col);
    let (rect, resp) = ui.allocate_exact_size(vec2(g.size().x + 12.0, 18.0), Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let resp = resp.on_hover_text(tip);
    let p = ui.painter();
    let bdr = if resp.hovered() { pal(ui).accent } else { border };
    p.rect(rect, CornerRadius::same(9), fill, Stroke::new(1.0, bdr), StrokeKind::Inside);
    p.text(rect.center(), Align2::CENTER_CENTER, text, font, text_col);
    resp.clicked()
}

fn paint_pill_badge_font(ui: &mut Ui, text: &str, font: FontId, fill: Color32, border: Color32, text_col: Color32, tip: Option<&str>) {
    let g = ui.painter().layout_no_wrap(text.to_string(), font.clone(), text_col);
    let (rect, mut resp) = ui.allocate_exact_size(vec2(g.size().x + 12.0, 18.0), Sense::hover());
    if let Some(t) = tip {
        resp = resp.on_hover_text(t);
    }
    let _ = resp;
    let p = ui.painter();
    p.rect(rect, CornerRadius::same(9), fill, Stroke::new(1.0, border), StrokeKind::Inside);
    p.text(rect.center(), Align2::CENTER_CENTER, text, font, text_col);
}

// ---------------------------------------------------------------------------
// Dedicated Full-Panel Visualizers (Customizable Studio Glass Analyzer Themes)
// ---------------------------------------------------------------------------
fn paint_analyzer_bg(p: &egui::Painter, rect: Rect, az: AnalyzerTheme) {
    paint_vgrad(p, rect, az.bg_top, az.bg_bot);
    let gloss_rect = Rect::from_min_max(rect.min, pos2(rect.right(), rect.top() + 24.0));
    paint_vgrad(p, gloss_rect, Color32::from_rgba_unmultiplied(255, 255, 255, 26), Color32::from_rgba_unmultiplied(255, 255, 255, 0));
}

/// Fill the area between a polyline and a horizontal baseline using ONE indexed GPU mesh
/// (avoids hundreds of per-segment `Shape::convex_polygon` allocations and tessellations per frame).
fn paint_area_fill(p: &egui::Painter, pts: &[Pos2], baseline_y: f32, fill: Color32) {
    let n = pts.len();
    if n < 2 || fill == Color32::TRANSPARENT {
        return;
    }
    let mut mesh = Mesh::default();
    mesh.vertices.reserve(n * 2);
    mesh.indices.reserve((n - 1) * 6);
    for &pt in pts {
        mesh.colored_vertex(pt, fill);
        mesh.colored_vertex(pos2(pt.x, baseline_y), fill);
    }
    for i in 0..(n - 1) as u32 {
        let a = i * 2;
        let b = a + 1;
        let c = a + 2;
        let d = a + 3;
        mesh.add_triangle(a, c, d);
        mesh.add_triangle(a, d, b);
    }
    p.add(Shape::mesh(mesh));
}

/// Noise Suppression: Live Pre (raw) vs Post (denoised) scrolling level scope.
fn waveform_compare_plot(ui: &mut Ui, pre: &VecDeque<f32>, post: &VecDeque<f32>, az: AnalyzerTheme) {
    let th = pal(ui);
    ui.horizontal(|ui| {
        ui.label(RichText::new("Live Pre vs. Post Noise Floor (last 6s)").color(th.heading).strong().size(12.0));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(RichText::new("■ Cleaned output").color(if th.dark { az.primary } else { Color32::from_rgb(20, 148, 198) }).size(11.0));
            ui.label(RichText::new("■ Raw mic input").color(if th.dark { az.secondary } else { Color32::from_rgb(204, 134, 36) }).size(11.0));
        });
    });
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 150.0), Sense::hover());
    let p = ui.painter_at(rect);
    paint_analyzer_bg(&p, rect, az);

    let min_db = -72.0f32;
    let y_of = |db: f32| {
        let f = ((db - min_db) / -min_db).clamp(0.0, 1.0);
        rect.bottom() - 8.0 - f * (rect.height() - 18.0)
    };
    let grid = Stroke::new(1.0, az.grid);
    let lbl = az.label;
    for db in [-60.0, -48.0, -36.0, -24.0, -12.0] {
        let y = y_of(db);
        p.line_segment([pos2(rect.left(), y), pos2(rect.right(), y)], grid);
        p.text(pos2(rect.left() + 4.0, y - 1.0), Align2::LEFT_BOTTOM, format!("{db:.0} dB"), FontId::proportional(9.5), lbl);
    }

    let n = pre.len().max(2);
    let draw_trace = |q: &VecDeque<f32>, stroke: Stroke, fill: Color32| {
        let pts: Vec<Pos2> = q
            .iter()
            .enumerate()
            .map(|(i, &db)| {
                let x = rect.left() + rect.width() * (i as f32 / (n - 1) as f32);
                pos2(x, y_of(db))
            })
            .collect();
        paint_area_fill(&p, &pts, rect.bottom(), fill);
        p.add(Shape::line(pts, stroke));
    };

    draw_trace(pre, Stroke::new(1.3, az.secondary), az.secondary_fill);
    draw_trace(post, Stroke::new(2.0, az.primary), az.primary_fill);
    p.rect_stroke(rect, CornerRadius::same(4), Stroke::new(1.0, th.plot_border), StrokeKind::Inside);
}

/// Noise Suppression: Scrolling AI Voice Activity probability timeline (draggable Gate threshold).
fn vad_timeline_plot(ui: &mut Ui, vad: &VecDeque<f32>, mut gate_thresh: Option<&mut f32>, engine: DenoiserEngine, az: AnalyzerTheme) {
    let th = pal(ui);
    let label = match engine {
        DenoiserEngine::RnNoise => {
            if gate_thresh.is_some() {
                "Voice Activity Timeline (RNNoise — drag amber line to tune Gate threshold)"
            } else {
                "Voice Activity Timeline (RNNoise Speech Detector)"
            }
        }
        DenoiserEngine::DeepFilterNet3 => {
            if gate_thresh.is_some() {
                "Voice Activity Timeline (DeepFilterNet3 — drag amber line to tune Gate threshold)"
            } else {
                "Voice Activity Timeline (DeepFilterNet3 Speech Detector)"
            }
        }
    };
    ui.label(RichText::new(label).color(th.heading).strong().size(12.0));
    let sense = if gate_thresh.is_some() { Sense::click_and_drag() } else { Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 92.0), sense);
    let p = ui.painter_at(rect);
    paint_analyzer_bg(&p, rect, az);

    let y_of = |v: f32| rect.bottom() - 6.0 - v.clamp(0.0, 1.0) * (rect.height() - 14.0);
    let v_of = |y: f32| ((rect.bottom() - 6.0 - y) / (rect.height() - 14.0).max(1.0)).clamp(0.0, 1.0);

    if let Some(gt) = gate_thresh.as_deref_mut() {
        if resp.hovered() || resp.dragged() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeVertical);
        }
        if resp.clicked() || resp.dragged() {
            if let Some(pos) = ui.ctx().pointer_interact_pos() {
                if resp.dragged() || rect.contains(pos) {
                    *gt = (v_of(pos.y) * 100.0).round() / 100.0;
                }
            }
        }
    }

    let grid = Stroke::new(1.0, az.grid);
    for v in [0.25, 0.5, 0.75] {
        let y = y_of(v);
        p.line_segment([pos2(rect.left(), y), pos2(rect.right(), y)], grid);
    }

    let n = vad.len().max(2);
    let pts: Vec<Pos2> = vad
        .iter()
        .enumerate()
        .map(|(i, &v)| pos2(rect.left() + rect.width() * (i as f32 / (n - 1) as f32), y_of(v)))
        .collect();
    paint_area_fill(&p, &pts, rect.bottom(), az.vad_fill);
    p.add(Shape::line(pts, Stroke::new(2.0, az.vad_line)));

    if let Some(gt) = gate_thresh.as_deref() {
        let y = y_of(*gt);
        p.line_segment([pos2(rect.left(), y), pos2(rect.right(), y)], Stroke::new(1.8, az.gr_line));
        p.text(pos2(rect.right() - 6.0, y - 2.0), Align2::RIGHT_BOTTOM, format!("Gate {:.0}%", *gt * 100.0), FontId::proportional(10.0), az.gr_line);
    }
    p.rect_stroke(rect, CornerRadius::same(4), Stroke::new(1.0, th.plot_border), StrokeKind::Inside);
}

/// Scrolling Gain Reduction History (Expander & Compressor).
fn gr_history_plot(ui: &mut Ui, title: &str, hist: &VecDeque<f32>, max_db: f32, az: AnalyzerTheme) {
    let th = pal(ui);
    ui.label(RichText::new(title).color(th.heading).strong().size(12.0));
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 140.0), Sense::hover());
    let p = ui.painter_at(rect);
    paint_analyzer_bg(&p, rect, az);

    // 0 dB at top, -max_db at bottom (classic studio GR trace hangs down from 0 dB)
    let y_of = |gr: f32| rect.top() + 8.0 + (gr / max_db).clamp(0.0, 1.0) * (rect.height() - 16.0);
    let grid = Stroke::new(1.0, az.grid);
    let lbl = az.label;
    for frac in [0.0, 0.25, 0.5, 0.75, 1.0] {
        let db = max_db * frac;
        let y = y_of(db);
        p.line_segment([pos2(rect.left(), y), pos2(rect.right(), y)], grid);
        p.text(pos2(rect.left() + 4.0, y - 1.0), Align2::LEFT_BOTTOM, format!("-{db:.0} dB"), FontId::proportional(9.5), lbl);
    }

    let n = hist.len().max(2);
    let top_y = y_of(0.0);
    let pts: Vec<Pos2> = hist
        .iter()
        .enumerate()
        .map(|(i, &gr)| pos2(rect.left() + rect.width() * (i as f32 / (n - 1) as f32), y_of(gr)))
        .collect();
    paint_area_fill(&p, &pts, top_y, az.gr_fill);
    p.add(Shape::line(pts, Stroke::new(2.0, az.gr_line)));
    p.rect_stroke(rect, CornerRadius::same(4), Stroke::new(1.0, th.plot_border), StrokeKind::Inside);
}

/// De-Esser: Live FFT Spectrum with interactive 2D drag (center frequency + red threshold line) + crosshair HUD.
fn deesser_spectrum_plot(ui: &mut Ui, de: &mut DeEsserSettings, pre_spec: &SpectrumAnalyzer, post_spec: &SpectrumAnalyzer, az: AnalyzerTheme) {
    let th = pal(ui);
    ui.horizontal(|ui| {
        ui.label(RichText::new("Live Sibilance Spectrum (drag horizontally for frequency · drag red line vertically for threshold)").color(th.heading).strong().size(12.0));
    });
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 205.0), Sense::click_and_drag());
    let p = ui.painter_at(rect);
    paint_analyzer_bg(&p, rect, az);

    let (fmin, fmax) = (500.0f32, 16_000.0f32);
    let ln_ratio = (fmax / fmin).ln();
    let rw = rect.width().max(1.0);
    let x_of = |f: f32| rect.left() + rw * ((f.clamp(fmin, fmax) / fmin).ln() / ln_ratio);
    let f_of = |x: f32| fmin * (ln_ratio * ((x - rect.left()) / rw).clamp(0.0, 1.0)).exp();
    let y_of = |db: f32| {
        let frac = ((db + 72.0) / 72.0).clamp(0.0, 1.0);
        rect.bottom() - 8.0 - frac * (rect.height() - 18.0)
    };
    let db_of = |y: f32| {
        let frac = ((rect.bottom() - 8.0 - y) / (rect.height() - 18.0).max(1.0)).clamp(0.0, 1.0);
        (-72.0 + frac * 72.0).clamp(-60.0, 0.0)
    };

    // Highlight active sibilance reduction region (Bell: ~freq/1.28..freq*1.28; Shelf: ~freq*0.78..16 kHz)
    let bx0 = if de.shelf_mode {
        x_of((de.freq * 0.78).max(fmin))
    } else {
        x_of((de.freq / 1.28).max(fmin))
    };
    let bx1 = if de.shelf_mode {
        rect.right()
    } else {
        x_of((de.freq * 1.28).min(fmax))
    };
    let on_thresh_line = |pos: Pos2, ty: f32| {
        (pos.y - ty).abs() < 10.0 && pos.x >= bx0 - 12.0 && pos.x <= bx1 + 12.0
    };

    // Direct manipulation: drag red threshold line vertically for threshold only;
    // drag anywhere else horizontally for center frequency without jumping threshold.
    let ty_cur = y_of(de.threshold_db);
    let drag_mode_id = resp.id.with("deesser_drag_mode");
    // 0 = none, 1 = threshold (vertical only), 2 = freq (horizontal only)
    let mut drag_mode: u8 = ui.ctx().data(|d| d.get_temp::<u8>(drag_mode_id).unwrap_or(0));
    if drag_mode != 0 && !ui.input(|i| i.pointer.primary_down()) {
        drag_mode = 0;
        ui.ctx().data_mut(|d| d.remove_temp::<u8>(drag_mode_id));
    }
    if resp.drag_started() {
        let start_pos = ui
            .ctx()
            .input(|i| i.pointer.press_origin())
            .or_else(|| ui.ctx().pointer_interact_pos());
        drag_mode = if start_pos.is_some_and(|p| on_thresh_line(p, ty_cur)) {
            1
        } else {
            2
        };
        ui.ctx().data_mut(|d| d.insert_temp(drag_mode_id, drag_mode));
    }
    if resp.dragged() {
        if let Some(pos) = ui.ctx().pointer_interact_pos() {
            match drag_mode {
                1 => {
                    de.threshold_db = (db_of(pos.y) * 2.0).round() * 0.5;
                }
                _ => {
                    de.freq = f_of(pos.x).clamp(2000.0, 12000.0);
                }
            }
        }
    } else if resp.clicked() {
        if let Some(pos) = ui.ctx().pointer_interact_pos() {
            if rect.contains(pos) {
                if on_thresh_line(pos, ty_cur) {
                    de.threshold_db = (db_of(pos.y) * 2.0).round() * 0.5;
                } else {
                    de.freq = f_of(pos.x).clamp(2000.0, 12000.0);
                }
            }
        }
    }
    if resp.drag_stopped() {
        drag_mode = 0;
        ui.ctx().data_mut(|d| d.remove_temp::<u8>(drag_mode_id));
    }
    if drag_mode == 1 {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeVertical);
    } else if drag_mode == 2 {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
    } else if resp.hovered() {
        if let Some(pos) = ui.ctx().pointer_latest_pos() {
            if on_thresh_line(pos, ty_cur) {
                ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeVertical);
            } else {
                ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
            }
        }
    }

    let bx0 = if de.shelf_mode {
        x_of((de.freq * 0.78).max(fmin))
    } else {
        x_of((de.freq / 1.28).max(fmin))
    };
    let bx1 = if de.shelf_mode {
        rect.right()
    } else {
        x_of((de.freq * 1.28).min(fmax))
    };
    p.rect_filled(Rect::from_min_max(pos2(bx0, rect.top()), pos2(bx1, rect.bottom())), CornerRadius::ZERO, az.gr_fill.gamma_multiply(0.7));

    // Grid
    let grid = Stroke::new(1.0, az.grid);
    let lbl = az.label;
    for f in [1000.0, 2000.0, 4000.0, 6000.0, 8000.0, 10000.0, 12000.0] {
        let x = x_of(f);
        p.line_segment([pos2(x, rect.top()), pos2(x, rect.bottom())], grid);
        p.text(pos2(x + 3.0, rect.bottom() - 3.0), Align2::LEFT_BOTTOM, format!("{}k", f / 1000.0), FontId::proportional(9.5), lbl);
    }
    for db in [-60.0, -45.0, -30.0, -15.0] {
        let y = y_of(db);
        p.line_segment([pos2(rect.left(), y), pos2(rect.right(), y)], grid);
        p.text(pos2(rect.left() + 4.0, y - 1.0), Align2::LEFT_BOTTOM, format!("{db:.0} dB"), FontId::proportional(9.5), lbl);
    }

    // Spectrum curves
    let bin_hz = SAMPLE_RATE / FFT_SIZE as f32;
    let draw_spec = |spec: &SpectrumAnalyzer, stroke: Stroke, fill: Option<Color32>| {
        let cols = 150;
        let step = (fmax / fmin).powf(1.0 / cols as f32);
        let dx = rect.width() / cols as f32;
        let max_bin = spec.db.len() - 1;
        let mut pts = Vec::with_capacity(cols + 1);
        let mut f = fmin;
        for i in 0..=cols {
            let f_next = f * step;
            let b0 = ((f / bin_hz).floor() as usize).clamp(1, max_bin);
            let b1 = ((f_next / bin_hz).ceil() as usize).clamp(b0, max_bin);
            let mut peak = -90.0f32;
            for &v in &spec.db[b0..=b1] {
                peak = peak.max(v);
            }
            pts.push(pos2(rect.left() + dx * i as f32, y_of(peak)));
            f = f_next;
        }
        if let Some(fc) = fill {
            paint_area_fill(&p, &pts, rect.bottom(), fc);
        }
        p.add(Shape::line(pts, stroke));
    };
    draw_spec(pre_spec, Stroke::new(1.2, az.secondary), None);
    draw_spec(post_spec, Stroke::new(1.8, az.primary), Some(az.primary_fill));

    // Center frequency vertical marker + Threshold horizontal marker (flip to left near right edge so labels never clip)
    let fx = x_of(de.freq);
    p.line_segment([pos2(fx, rect.top()), pos2(fx, rect.bottom())], Stroke::new(2.0, az.gr_line));
    let (fx_pos, fx_align) = if fx > rect.right() - 62.0 {
        (pos2(fx - 5.0, rect.top() + 6.0), Align2::RIGHT_TOP)
    } else {
        (pos2(fx + 5.0, rect.top() + 6.0), Align2::LEFT_TOP)
    };
    p.text(fx_pos, fx_align, format!("{:.1} kHz", de.freq / 1000.0), FontId::proportional(11.0), az.gr_line);

    let ty = y_of(de.threshold_db);
    p.line_segment([pos2(bx0, ty), pos2(bx1, ty)], Stroke::new(1.8, az.limit_line));
    let (th_pos, th_align) = if bx1 > rect.right() - 82.0 {
        (pos2(bx0 - 4.0, ty), Align2::RIGHT_CENTER)
    } else {
        (pos2(bx1 + 4.0, ty), Align2::LEFT_CENTER)
    };
    p.text(th_pos, th_align, format!("Thresh {:.0} dB", de.threshold_db), FontId::proportional(10.0), az.limit_line);

    if resp.hovered() {
        if let Some(pos) = ui.ctx().pointer_latest_pos() {
            if rect.contains(pos) {
                paint_crosshair_hud(&p, rect, pos, format!("{} · {:.1} dB", format_hz_short(f_of(pos.x)), db_of(pos.y)), az);
            }
        }
    }

    p.rect_stroke(rect, CornerRadius::same(4), Stroke::new(1.0, th.plot_border), StrokeKind::Inside);
}

/// Limiter: Output Peak Scope with draggable red brick-wall Ceiling Line + Gain Reduction trace.
fn limiter_scope_plot(ui: &mut Ui, post_db: &VecDeque<f32>, lim_gr: &VecDeque<f32>, ceiling_db: &mut f32, az: AnalyzerTheme) {
    let th = pal(ui);
    ui.horizontal(|ui| {
        ui.label(RichText::new("Live Output Level vs. Brick-Wall Ceiling (drag red line to set ceiling)").color(th.heading).strong().size(12.0));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(RichText::new("■ Limiting applied").color(if th.dark { az.limit_line } else { AERO_RED }).size(11.0));
            ui.label(RichText::new("■ Output peak").color(if th.dark { az.primary } else { Color32::from_rgb(20, 148, 198) }).size(11.0));
        });
    });
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 220.0), Sense::click_and_drag());
    let p = ui.painter_at(rect);
    paint_analyzer_bg(&p, rect, az);

    let min_db = -48.0f32;
    let y_of = |db: f32| {
        let frac = ((db - min_db) / (2.0 - min_db)).clamp(0.0, 1.0);
        rect.bottom() - 8.0 - frac * (rect.height() - 18.0)
    };
    let db_of = |y: f32| {
        let frac = ((rect.bottom() - 8.0 - y) / (rect.height() - 18.0).max(1.0)).clamp(0.0, 1.0);
        (min_db + frac * (2.0 - min_db)).clamp(-12.0, 0.0)
    };
    let cy_cur = y_of(*ceiling_db);
    let lim_drag_id = resp.id.with("lim_ceil_drag");
    let mut lim_dragging = ui.ctx().data(|d| d.get_temp::<bool>(lim_drag_id).unwrap_or(false));
    if lim_dragging && !ui.input(|i| i.pointer.primary_down()) {
        lim_dragging = false;
        ui.ctx().data_mut(|d| d.remove_temp::<bool>(lim_drag_id));
    }
    if resp.drag_started() {
        let start_pos = ui
            .ctx()
            .input(|i| i.pointer.press_origin())
            .or_else(|| ui.ctx().pointer_interact_pos());
        lim_dragging = start_pos.is_some_and(|p| (p.y - cy_cur).abs() <= 14.0);
        ui.ctx().data_mut(|d| d.insert_temp(lim_drag_id, lim_dragging));
    }
    if lim_dragging && resp.dragged() {
        if let Some(pos) = ui.ctx().pointer_interact_pos() {
            *ceiling_db = (db_of(pos.y) * 10.0).round() / 10.0;
        }
    } else if resp.clicked() {
        if let Some(pos) = ui.ctx().pointer_interact_pos() {
            if rect.contains(pos) && (pos.y - cy_cur).abs() <= 14.0 {
                *ceiling_db = (db_of(pos.y) * 10.0).round() / 10.0;
            }
        }
    }
    if resp.drag_stopped() {
        lim_dragging = false;
        ui.ctx().data_mut(|d| d.remove_temp::<bool>(lim_drag_id));
    }
    if lim_dragging
        || (resp.hovered() && ui.ctx().pointer_latest_pos().is_some_and(|p| (p.y - cy_cur).abs() <= 14.0))
    {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeVertical);
    }
    let ceil = *ceiling_db;
    let grid = Stroke::new(1.0, az.grid);
    let lbl = az.label;
    for db in [-36.0, -24.0, -12.0, -6.0, 0.0] {
        let y = y_of(db);
        p.line_segment([pos2(rect.left(), y), pos2(rect.right(), y)], grid);
        p.text(pos2(rect.left() + 4.0, y - 1.0), Align2::LEFT_BOTTOM, format!("{db:.0} dB"), FontId::proportional(9.5), lbl);
    }

    // Output peak trace
    let n = post_db.len().max(2);
    let pts: Vec<Pos2> = post_db
        .iter()
        .enumerate()
        .map(|(i, &db)| pos2(rect.left() + rect.width() * (i as f32 / (n - 1) as f32), y_of(db)))
        .collect();
    paint_area_fill(&p, &pts, rect.bottom(), az.primary_fill);
    p.add(Shape::line(pts, Stroke::new(2.0, az.primary)));

    // Brick-wall ceiling line + red limiting spikes hanging down from ceiling
    let cy = y_of(ceil);
    p.rect_filled(Rect::from_min_max(rect.min, pos2(rect.right(), cy)), CornerRadius::ZERO, az.limit_fill.gamma_multiply(0.38));
    let gr_pts: Vec<Pos2> = lim_gr
        .iter()
        .enumerate()
        .map(|(i, &gr)| pos2(rect.left() + rect.width() * (i as f32 / (n - 1) as f32), y_of(ceil - gr)))
        .collect();
    paint_area_fill(&p, &gr_pts, cy, az.limit_fill);
    p.line_segment([pos2(rect.left(), cy), pos2(rect.right(), cy)], Stroke::new(2.0, az.limit_line));
    p.text(pos2(rect.right() - 6.0, cy - 2.0), Align2::RIGHT_BOTTOM, format!("Ceiling {ceil:.1} dB"), FontId::proportional(10.5), az.limit_line);

    p.rect_stroke(rect, CornerRadius::same(4), Stroke::new(1.0, th.plot_border), StrokeKind::Inside);
}

// ---------------------------------------------------------------------------
// Full-Width Interactive EQ + High-Pass Plot with Live Pre/Post FFT Spectrum
// ---------------------------------------------------------------------------
#[inline]
fn band_uses_gain(kind: BandKind) -> bool {
    matches!(kind, BandKind::LowShelf | BandKind::Peak | BandKind::HighShelf)
}

#[allow(clippy::too_many_arguments)]
fn response_plot(
    ui: &mut Ui,
    c: &mut ChainSettings,
    pre_spec: &SpectrumAnalyzer,
    post_spec: &SpectrumAnalyzer,
    dragging_eq: &mut Option<usize>,
    mut selected_eq: Option<&mut usize>,
    eq_dyn_db: Option<&[f32; EQ_BANDS]>,
    interactive_eq: bool,
    az: AnalyzerTheme,
    height: f32,
) {
    let th = pal(ui);
    let w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(vec2(w, height), Sense::click_and_drag());
    let p = ui.painter_at(rect);
    paint_analyzer_bg(&p, rect, az);

    let (fmin, fmax) = (20f32, 20_000f32);
    let db_range = 18.0;
    let ln_ratio = (fmax / fmin).ln();
    let rw = rect.width().max(1.0);
    let half_h = (rect.height() / 2.0 - 10.0).max(1.0);
    let x_of = |f: f32| rect.left() + rw * ((f.clamp(fmin, fmax) / fmin).ln() / ln_ratio);
    let f_of = |x: f32| fmin * (ln_ratio * ((x - rect.left()) / rw).clamp(0.0, 1.0)).exp();
    let y_of = |db: f32| rect.center().y - (db.clamp(-db_range, db_range) / db_range) * half_h;
    let db_of = |y: f32| ((rect.center().y - y) / half_h * db_range).clamp(-db_range, db_range);

    let spec_y = |db: f32| {
        let frac = ((db + 84.0) / 84.0).clamp(0.0, 1.0);
        rect.bottom() - frac * (rect.height() - 12.0)
    };
    let bin_hz = SAMPLE_RATE / FFT_SIZE as f32;
    let draw_spec = |spec: &SpectrumAnalyzer, stroke: Stroke, fill: Option<Color32>| {
        let cols = 170;
        let step = (fmax / fmin).powf(1.0 / cols as f32);
        let dx = rect.width() / cols as f32;
        let max_bin = spec.db.len() - 1;
        let mut pts = Vec::with_capacity(cols + 1);
        let mut f = fmin;
        for i in 0..=cols {
            let f_next = f * step;
            let b0 = ((f / bin_hz).floor() as usize).clamp(1, max_bin);
            let b1 = ((f_next / bin_hz).ceil() as usize).clamp(b0, max_bin);
            let mut peak = -90.0f32;
            for &v in &spec.db[b0..=b1] {
                peak = peak.max(v);
            }
            pts.push(pos2(rect.left() + dx * i as f32, spec_y(peak)));
            f = f_next;
        }
        if let Some(fill_color) = fill {
            paint_area_fill(&p, &pts, rect.bottom(), fill_color);
        }
        p.add(Shape::line(pts, stroke));
    };
    draw_spec(pre_spec, Stroke::new(1.0, az.secondary.gamma_multiply(0.55)), None);
    draw_spec(post_spec, Stroke::new(1.2, az.primary.gamma_multiply(0.65)), Some(az.primary_fill.gamma_multiply(0.8)));

    let grid = Stroke::new(1.0, az.grid);
    let lbl_col = az.label;
    for f in [50.0, 100.0, 200.0, 500.0, 1000.0, 2000.0, 5000.0, 10000.0] {
        let x = x_of(f);
        p.line_segment([pos2(x, rect.top()), pos2(x, rect.bottom())], grid);
        let label = if f >= 1000.0 { format!("{}k", f / 1000.0) } else { format!("{f}") };
        p.text(pos2(x + 3.0, rect.bottom() - 3.0), Align2::LEFT_BOTTOM, label, FontId::monospace(9.0), lbl_col);
    }
    for db in [-12.0, -6.0, 0.0, 6.0, 12.0] {
        let y = y_of(db);
        p.line_segment(
            [pos2(rect.left(), y), pos2(rect.right(), y)],
            if db == 0.0 { Stroke::new(1.0, az.label.gamma_multiply(0.55)) } else { grid },
        );
        p.text(pos2(rect.left() + 4.0, y - 1.0), Align2::LEFT_BOTTOM, format!("{db:+}"), FontId::monospace(9.0), lbl_col);
    }

    let hit_band = |pos: Pos2, bands: &[EqBand; EQ_BANDS]| -> Option<usize> {
        if !rect.contains(pos) {
            return None;
        }
        let mut best = (None, 18.0f32);
        for (i, b) in bands.iter().enumerate() {
            if !b.enabled {
                continue;
            }
            let orb_db = if band_uses_gain(b.kind) { b.gain_db } else { 0.0 };
            let d = pos.distance(pos2(x_of(b.freq), y_of(orb_db)));
            if d < best.1 {
                best = (Some(i), d);
            }
        }
        best.0
    };
    let mut hovered_band: Option<usize> = None;
    if interactive_eq && c.eq.enabled {
        if let Some(pos) = ui.ctx().pointer_latest_pos() {
            hovered_band = hit_band(pos, &c.eq.bands);
        }
        if resp.drag_started() {
            let drag_hit = ui
                .ctx()
                .input(|i| i.pointer.press_origin())
                .and_then(|p| hit_band(p, &c.eq.bands))
                .or(hovered_band);
            *dragging_eq = drag_hit;
            if let (Some(idx), Some(sel)) = (drag_hit, selected_eq.as_deref_mut()) {
                if *sel != idx {
                    *sel = idx;
                    ui.ctx().request_repaint();
                }
            }
        }
        if let Some(idx) = *dragging_eq {
            if !ui.input(|i| i.pointer.primary_down()) {
                *dragging_eq = None;
            } else {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                if let Some(pos) = ui.ctx().pointer_interact_pos() {
                    let b = &mut c.eq.bands[idx];
                    b.freq = f_of(pos.x).clamp(20.0, 20_000.0);
                    if band_uses_gain(b.kind) {
                        b.gain_db = (db_of(pos.y) * 10.0).round() / 10.0;
                    }
                }
            }
        } else if let Some(idx) = hovered_band {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
            if resp.clicked() {
                if let Some(sel) = selected_eq.as_deref_mut() {
                    if *sel != idx {
                        *sel = idx;
                        ui.ctx().request_repaint();
                    }
                }
            }
            if resp.secondary_clicked() {
                if let Some(sel) = selected_eq.as_deref_mut() {
                    if *sel != idx {
                        *sel = idx;
                        ui.ctx().request_repaint();
                    }
                }
                c.eq.solo = if c.eq.solo == Some(idx as u8) { None } else { Some(idx as u8) };
                if c.eq.solo.is_some() {
                    c.eq.enabled = true;
                    c.eq.bands[idx].enabled = true;
                }
            }
            if resp.double_clicked() && band_uses_gain(c.eq.bands[idx].kind) {
                c.eq.bands[idx].gain_db = 0.0;
            }
            let scroll_y = ui.input(|i| i.smooth_scroll_delta.y);
            if scroll_y.abs() > 0.1 {
                ui.input_mut(|i| {
                    i.smooth_scroll_delta.y = 0.0;
                });
                let factor = (scroll_y * 0.0025).exp().clamp(0.75, 1.35);
                let b = &mut c.eq.bands[idx];
                b.q = (b.q * factor).clamp(0.1, 10.0);
                if let Some(sel) = selected_eq.as_deref_mut() {
                    if *sel != idx {
                        *sel = idx;
                        ui.ctx().request_repaint();
                    }
                }
            }
        }
    } else {
        *dragging_eq = None;
    }

    // Highlight soloed EQ band frequency region behind the EQ curve if Band Solo is active
    if let Some(sidx) = c.eq.solo {
        if let Some(sb) = c.eq.bands.get(sidx as usize) {
            let spread = 1.0 + (0.65 / sb.q.clamp(0.7, 6.0));
            let sx0 = x_of((sb.freq / spread).max(fmin));
            let sx1 = x_of((sb.freq * spread).min(fmax));
            p.rect_filled(
                Rect::from_min_max(pos2(sx0, rect.top()), pos2(sx1, rect.bottom())),
                CornerRadius::ZERO,
                az.gr_fill.gamma_multiply(0.7),
            );
        }
    }

    // Cache the 221-point combined HPF + EQ frequency response curve so steady 60 fps redraws
    // perform zero biquad/trig/log evaluations unless HPF or EQ parameters actually change.
    const CURVE_N: usize = 220;
    #[derive(PartialEq)]
    struct ResponseCurveKey {
        hp_on: bool,
        hp_freq: f32,
        hp_steep: bool,
        hp_hum: HumFilter,
        hp_harm: u8,
        hp_whine: [f32; 3],
        eq: EqSettings,
    }
    struct CurveCacheData {
        hp_dbs: [f32; CURVE_N + 1],
        static_dbs: [f32; CURVE_N + 1],
    }
    thread_local! {
        static CURVE_CACHE: std::cell::RefCell<Option<(ResponseCurveKey, CurveCacheData)>> =
            const { std::cell::RefCell::new(None) };
    }
    let key = ResponseCurveKey {
        hp_on: c.highpass.enabled,
        hp_freq: c.highpass.freq,
        hp_steep: c.highpass.steep,
        hp_hum: c.highpass.hum_filter,
        hp_harm: c.highpass.hum_harmonics,
        hp_whine: c.highpass.whine_notches_hz,
        eq: c.eq,
    };
    let dx = rect.width() / CURVE_N as f32;
    let dyn_active = c.eq.enabled
        && eq_dyn_db.is_some_and(|off| off.iter().any(|v| v.abs() > 0.05));
    let (pts, dyn_pts): (Vec<Pos2>, Option<Vec<Pos2>>) = CURVE_CACHE.with(|cell| {
        let mut guard = cell.borrow_mut();
        let needs_recompute = match guard.as_ref() {
            Some((k, _)) => *k != key,
            None => true,
        };
        let step = (fmax / fmin).powf(1.0 / CURVE_N as f32);
        if needs_recompute {
            let mut hp = dsp::HighPass::default();
            hp.configure(&c.highpass);
            let mut eq = dsp::Equalizer::default();
            eq.configure(&c.eq);
            let mut hp_dbs = [0.0f32; CURVE_N + 1];
            let mut static_dbs = [0.0f32; CURVE_N + 1];
            let mut f = fmin;
            for i in 0..=CURVE_N {
                let hp_db = if c.highpass.enabled { hp.response_db(f) } else { 0.0 };
                let eq_db = if c.eq.enabled {
                    eq.response_db(&c.eq, f)
                } else {
                    0.0
                };
                hp_dbs[i] = hp_db;
                static_dbs[i] = hp_db + eq_db;
                f *= step;
            }
            *guard = Some((key, CurveCacheData { hp_dbs, static_dbs }));
        }
        let data = &guard.as_ref().unwrap().1;
        let static_pts: Vec<Pos2> = data
            .static_dbs
            .iter()
            .enumerate()
            .map(|(i, &db)| pos2(rect.left() + dx * i as f32, y_of(db)))
            .collect();
        let live_pts = if dyn_active {
            let off = eq_dyn_db.unwrap();
            let dyn_eval = dsp::EqCurveEval::new(&c.eq, Some(off));
            let mut out = Vec::with_capacity(CURVE_N + 1);
            let mut f = fmin;
            for (i, &hp_db) in data.hp_dbs.iter().enumerate() {
                let db = hp_db + dyn_eval.response_db(f);
                out.push(pos2(rect.left() + dx * i as f32, y_of(db)));
                f *= step;
            }
            Some(out)
        } else {
            None
        };
        (static_pts, live_pts)
    });
    let dyn_col = if az.primary.r() > 200 && az.primary.g() > 160 && az.primary.b() < 150 {
        AERO_CYAN
    } else {
        Color32::from_rgb(255, 208, 76)
    };
    p.add(Shape::line(pts.clone(), Stroke::new(5.0, az.primary_fill.gamma_multiply(1.35))));
    p.add(Shape::line(pts, Stroke::new(2.0, az.primary)));
    if let Some(dpts) = dyn_pts {
        p.add(Shape::line(
            dpts.clone(),
            Stroke::new(5.5, Color32::from_rgba_unmultiplied(dyn_col.r(), dyn_col.g(), dyn_col.b(), 72)),
        ));
        p.add(Shape::line(dpts, Stroke::new(2.0, dyn_col)));
    }

    if c.eq.enabled {
        let sel_idx = selected_eq.as_deref().copied();
        let active_idx = dragging_eq.or(hovered_band);
        for (i, b) in c.eq.bands.iter().enumerate().filter(|(_, b)| b.enabled) {
            let uses_gain = band_uses_gain(b.kind);
            let orb_db = if uses_gain { b.gain_db } else { 0.0 };
            let pt = pos2(x_of(b.freq), y_of(orb_db));
            if uses_gain {
                if let Some(off) = eq_dyn_db {
                    let d = off[i];
                    if d.abs() > 0.05 {
                        let dyn_y = y_of((b.gain_db + d).clamp(-db_range, db_range));
                        let dyn_pt = pos2(pt.x, dyn_y);
                        p.line_segment(
                            [pt, dyn_pt],
                            Stroke::new(4.2, Color32::from_rgba_unmultiplied(dyn_col.r(), dyn_col.g(), dyn_col.b(), 84)),
                        );
                        p.line_segment([pt, dyn_pt], Stroke::new(2.0, dyn_col));
                        p.circle_filled(dyn_pt, 3.6, dyn_col);
                        p.circle_stroke(dyn_pt, 3.6, Stroke::new(1.0, WIN_WHITE));
                    }
                }
            }
            let is_active = active_idx == Some(i);
            let is_selected = sel_idx == Some(i);
            let is_solo = c.eq.solo == Some(i as u8);
            let rad = if is_active {
                10.5
            } else if is_selected {
                9.8
            } else {
                8.5
            };
            if is_selected || is_active {
                let halo_col = if is_solo {
                    Color32::from_rgba_unmultiplied(245, 178, 42, 68)
                } else {
                    Color32::from_rgba_unmultiplied(100, 198, 255, 68)
                };
                p.circle_filled(pt, rad + 4.0, halo_col);
            }
            let orb_col = if is_solo {
                AERO_AMBER
            } else if is_active || is_selected {
                az.primary
            } else {
                Color32::from_rgb(28, 132, 214)
            };
            let rim = if is_solo {
                Stroke::new(1.8, Color32::from_rgb(255, 240, 196))
            } else {
                Stroke::new(if is_selected || is_active { 1.8 } else { 1.4 }, WIN_WHITE)
            };
            p.circle(pt, rad, orb_col, rim);
            p.circle_filled(pt - vec2(0.0, rad * 0.32), rad * 0.45, Color32::from_rgba_unmultiplied(255, 255, 255, 115));
            let lum = 0.299 * orb_col.r() as f32 + 0.587 * orb_col.g() as f32 + 0.114 * orb_col.b() as f32;
            let digit_col = if lum > 145.0 { Color32::from_rgb(12, 24, 38) } else { WIN_WHITE };
            p.text(pt, Align2::CENTER_CENTER, format!("{}", i + 1), FontId::monospace(9.8), digit_col);
        }
        if let Some(idx) = active_idx {
            let b = c.eq.bands[idx];
            let hud = if band_uses_gain(b.kind) {
                let live_d = eq_dyn_db.map(|o| o[idx]).unwrap_or(0.0);
                if b.dyn_range_db.abs() > 0.05 {
                    format!(
                        "B{} {} · {} · {:+.1} dB (Dyn {:+.1}) · Q {:.2}",
                        idx + 1,
                        b.kind.label(),
                        format_hz_short(b.freq),
                        b.gain_db,
                        live_d,
                        b.q
                    )
                } else {
                    format!(
                        "B{} {} · {} · {:+.1} dB · Q {:.2}",
                        idx + 1,
                        b.kind.label(),
                        format_hz_short(b.freq),
                        b.gain_db,
                        b.q
                    )
                }
            } else {
                format!(
                    "B{} {} · {} · Q {:.2}",
                    idx + 1,
                    b.kind.label(),
                    format_hz_short(b.freq),
                    b.q
                )
            };
            let g = p.layout_no_wrap(hud, FontId::monospace(10.5), az.primary);
            let bg = Rect::from_min_size(
                pos2(rect.right() - g.size().x - 18.0, rect.top() + 6.0),
                g.size() + vec2(12.0, 5.0),
            );
            p.rect(
                bg,
                CornerRadius::same(4),
                Color32::from_rgba_unmultiplied(10, 18, 30, 205),
                Stroke::new(1.0, az.primary.gamma_multiply(0.55)),
                StrokeKind::Inside,
            );
            p.galley(pos2(bg.left() + 6.0, bg.center().y - g.size().y * 0.5), g, az.primary);
        } else if resp.hovered() {
            if let Some(pos) = ui.ctx().pointer_latest_pos() {
                if rect.contains(pos) {
                    paint_crosshair_hud(&p, rect, pos, format!("{} · {:+.1} dB", format_hz_short(f_of(pos.x)), db_of(pos.y)), az);
                }
            }
        }
    } else if resp.hovered() {
        if let Some(pos) = ui.ctx().pointer_latest_pos() {
            if rect.contains(pos) {
                paint_crosshair_hud(&p, rect, pos, format!("{} · {:+.1} dB", format_hz_short(f_of(pos.x)), db_of(pos.y)), az);
            }
        }
    }

    p.rect_stroke(rect, CornerRadius::same(4), Stroke::new(1.0, th.plot_border), StrokeKind::Inside);
}

fn paint_crosshair_hud(p: &egui::Painter, rect: Rect, pos: Pos2, hud: String, az: AnalyzerTheme) {
    let ch = Stroke::new(1.0, az.label.gamma_multiply(0.45));
    p.line_segment([pos2(pos.x, rect.top()), pos2(pos.x, rect.bottom())], ch);
    p.line_segment([pos2(rect.left(), pos.y), pos2(rect.right(), pos.y)], ch);
    let g = p.layout_no_wrap(hud, FontId::monospace(10.0), az.primary);
    let bg = Rect::from_min_size(
        pos2(rect.right() - g.size().x - 16.0, rect.top() + 6.0),
        g.size() + vec2(10.0, 4.0),
    );
    p.rect(
        bg,
        CornerRadius::same(4),
        Color32::from_rgba_unmultiplied(10, 18, 30, 205),
        Stroke::new(1.0, az.primary.gamma_multiply(0.55)),
        StrokeKind::Inside,
    );
    p.galley(pos2(bg.left() + 5.0, bg.center().y - g.size().y * 0.5), g, az.primary);
}

#[allow(clippy::too_many_arguments)]
fn transfer_plot_dual<F1, F2>(
    ui: &mut Ui,
    title: &str,
    live_in_db: f32,
    min_db: f32,
    transfer: F1,
    secondary: Option<F2>,
    mut threshold_edit: Option<(&mut f32, std::ops::RangeInclusive<f32>)>,
    az: AnalyzerTheme,
) where
    F1: Fn(f32) -> f32,
    F2: Fn(f32) -> f32,
{
    let th = pal(ui);
    ui.vertical(|ui| {
        ui.label(RichText::new(title).color(th.heading).size(12.0).strong());
        let size = 192.0;
        let sense = if threshold_edit.is_some() { Sense::click_and_drag() } else { Sense::hover() };
        let (rect, resp) = ui.allocate_exact_size(vec2(size, size), sense);
        let p = ui.painter_at(rect);
        paint_analyzer_bg(&p, rect, az);

        let min_db = min_db.min(-40.0);
        let max_db = 0.0f32;
        let inner = rect.shrink(12.0);
        let to_pt = |in_db: f32, out_db: f32| -> Pos2 {
            let fx = ((in_db - min_db) / (max_db - min_db)).clamp(0.0, 1.0);
            let fy = ((out_db - min_db) / (max_db - min_db)).clamp(0.0, 1.0);
            pos2(inner.left() + fx * inner.width(), inner.bottom() - fy * inner.height())
        };
        let in_db_of_x = |x: f32| -> f32 {
            let fx = ((x - inner.left()) / inner.width().max(1.0)).clamp(0.0, 1.0);
            min_db + fx * (max_db - min_db)
        };

        if let Some((thresh, range)) = threshold_edit.as_mut() {
            if resp.hovered() || resp.dragged() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
            }
            if resp.clicked() || resp.dragged() {
                if let Some(pos) = ui.ctx().pointer_interact_pos() {
                    if resp.dragged() || rect.contains(pos) {
                        let v = (in_db_of_x(pos.x) * 2.0).round() * 0.5;
                        **thresh = v.clamp(*range.start(), *range.end());
                    }
                }
            }
            let tx = to_pt(**thresh, min_db).x;
            p.line_segment([pos2(tx, inner.top()), pos2(tx, inner.bottom())], Stroke::new(1.2, az.gr_line.gamma_multiply(0.7)));
        }

        let grid = Stroke::new(1.0, az.grid);
        for db in [-80.0, -60.0, -40.0, -20.0, 0.0] {
            if db < min_db + 0.5 {
                continue;
            }
            p.line_segment([to_pt(db, min_db), to_pt(db, max_db)], grid);
            p.line_segment([to_pt(min_db, db), to_pt(max_db, db)], grid);
        }
        p.line_segment([to_pt(min_db, min_db), to_pt(max_db, max_db)], Stroke::new(1.0, az.label.gamma_multiply(0.5)));

        let steps = 80;
        if let Some(sec) = secondary {
            let pts2: Vec<Pos2> = (0..=steps)
                .map(|i| {
                    let x = min_db + (max_db - min_db) * (i as f32 / steps as f32);
                    let y = sec(x).clamp(min_db, max_db);
                    to_pt(x, y)
                })
                .collect();
            p.add(Shape::line(pts2, Stroke::new(1.4, az.gr_line)));
        }

        let pts: Vec<Pos2> = (0..=steps)
            .map(|i| {
                let x = min_db + (max_db - min_db) * (i as f32 / steps as f32);
                let y = transfer(x).clamp(min_db, max_db);
                to_pt(x, y)
            })
            .collect();
        p.add(Shape::line(pts.clone(), Stroke::new(4.5, az.primary_fill.gamma_multiply(1.35))));
        p.add(Shape::line(pts, Stroke::new(2.0, az.primary)));

        if live_in_db > min_db + 1.0 {
            let out_db = transfer(live_in_db).clamp(min_db, max_db);
            let dot = to_pt(live_in_db, out_db);
            p.circle_filled(dot, 8.0, az.vad_fill.gamma_multiply(1.4));
            p.circle(dot, 4.2, az.vad_line, Stroke::new(1.0, WIN_WHITE));
        }

        let lbl = az.label;
        p.text(pos2(rect.right() - 5.0, rect.bottom() - 3.0), Align2::RIGHT_BOTTOM, "IN dB", FontId::proportional(9.0), lbl);
        p.text(pos2(rect.left() + 5.0, rect.top() + 3.0), Align2::LEFT_TOP, "OUT dB", FontId::proportional(9.0), lbl);
        p.rect_stroke(rect, CornerRadius::same(4), Stroke::new(1.0, th.plot_border), StrokeKind::Inside);
    });
}

fn analyzer_mode_bar(ui: &mut Ui, show_spectrogram: &mut bool) {
    let th = pal(ui);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        if aero_button(ui, "Spectrum", BtnIcon::None, if !*show_spectrogram { BtnTone::Blue } else { BtnTone::Neutral }, !*show_spectrogram, 78.0).clicked() {
            *show_spectrogram = false;
        }
        if aero_button(ui, "Spectrogram", BtnIcon::None, if *show_spectrogram { BtnTone::Blue } else { BtnTone::Neutral }, *show_spectrogram, 94.0)
            .on_hover_text("Scrolling frequency-over-time heatmap to spot hum, fan tone, and sibilance")
            .clicked()
        {
            *show_spectrogram = true;
        }
        if *show_spectrogram {
            ui.label(RichText::new("Low (40 Hz) bottom · High (18 kHz) top · brighter = louder").color(th.text_muted).size(11.0));
        }
    });
    ui.add_space(4.0);
}

fn build_spec_lut(stops: [(f32, [f32; 3]); 5]) -> [Color32; 256] {
    let mut lut = [Color32::BLACK; 256];
    for (i, slot) in lut.iter_mut().enumerate() {
        let t = i as f32 / 255.0;
        let mut rgb = stops[4].1;
        for w in stops.windows(2) {
            let (t0, c0) = w[0];
            let (t1, c1) = w[1];
            if t <= t1 {
                let u = ((t - t0) / (t1 - t0).max(1e-6)).clamp(0.0, 1.0);
                rgb = [
                    c0[0] + (c1[0] - c0[0]) * u,
                    c0[1] + (c1[1] - c0[1]) * u,
                    c0[2] + (c1[2] - c0[2]) * u,
                ];
                break;
            }
        }
        *slot = Color32::from_rgb(
            rgb[0].clamp(0.0, 255.0) as u8,
            rgb[1].clamp(0.0, 255.0) as u8,
            rgb[2].clamp(0.0, 255.0) as u8,
        );
    }
    lut
}

static SPEC_LUTS: std::sync::LazyLock<[[Color32; 256]; 5]> = std::sync::LazyLock::new(|| {
    [
        // AeroSapphire: deep sapphire -> cyan -> emerald -> amber -> white
        build_spec_lut([
            (0.00, [14.0, 32.0, 56.0]),
            (0.25, [24.0, 76.0, 142.0]),
            (0.55, [42.0, 200.0, 238.0]),
            (0.80, [246.0, 218.0, 56.0]),
            (1.00, [255.0, 255.0, 255.0]),
        ]),
        // EmeraldStudio: dark pine -> emerald -> neon mint -> gold -> white
        build_spec_lut([
            (0.00, [10.0, 30.0, 24.0]),
            (0.25, [16.0, 92.0, 68.0]),
            (0.55, [54.0, 224.0, 148.0]),
            (0.80, [238.0, 224.0, 78.0]),
            (1.00, [255.0, 255.0, 248.0]),
        ]),
        // MidnightObsidian: obsidian -> slate -> crisp ice blue -> silver -> white
        build_spec_lut([
            (0.00, [12.0, 15.0, 21.0]),
            (0.25, [38.0, 56.0, 82.0]),
            (0.55, [86.0, 178.0, 246.0]),
            (0.80, [206.0, 230.0, 252.0]),
            (1.00, [255.0, 255.0, 255.0]),
        ]),
        // AmberBroadcast: dark wood -> copper -> warm amber -> bright gold -> cream
        build_spec_lut([
            (0.00, [28.0, 20.0, 14.0]),
            (0.25, [104.0, 52.0, 22.0]),
            (0.55, [218.0, 128.0, 34.0]),
            (0.80, [254.0, 214.0, 88.0]),
            (1.00, [255.0, 252.0, 236.0]),
        ]),
        // SunsetNeon: deep violet -> magenta -> hot coral -> electric cyan -> white
        build_spec_lut([
            (0.00, [22.0, 14.0, 42.0]),
            (0.25, [102.0, 30.0, 126.0]),
            (0.55, [238.0, 82.0, 168.0]),
            (0.80, [106.0, 234.0, 255.0]),
            (1.00, [255.0, 255.0, 255.0]),
        ]),
    ]
});

fn spec_lut_for(palette: AnalyzerPalette) -> &'static [Color32; 256] {
    let idx = match palette {
        AnalyzerPalette::AeroSapphire => 0,
        AnalyzerPalette::EmeraldStudio => 1,
        AnalyzerPalette::MidnightObsidian => 2,
        AnalyzerPalette::AmberBroadcast => 3,
        AnalyzerPalette::SunsetNeon => 4,
    };
    &SPEC_LUTS[idx]
}

#[allow(clippy::too_many_arguments)]
fn spectrogram_plot(
    ui: &mut Ui,
    cols: &VecDeque<[u8; SPEC_BINS]>,
    pixels: &mut Vec<Color32>,
    dirty: &mut bool,
    tex_slot: &mut Option<egui::TextureHandle>,
    palette: AnalyzerPalette,
    height: f32,
) {
    let w = cols.len().max(1);
    let tex = if *dirty || tex_slot.is_none() {
        let lut = spec_lut_for(palette);
        pixels.resize(w * SPEC_BINS, lut[0]);
        for (x, col) in cols.iter().enumerate() {
            for (y, &val) in col.iter().enumerate() {
                pixels[y * w + x] = lut[val as usize];
            }
        }
        *dirty = false;
        let img = egui::ColorImage::new([w, SPEC_BINS], pixels.clone());
        match tex_slot {
            Some(handle) => {
                handle.set(img, egui::TextureOptions::LINEAR);
                handle.id()
            }
            None => {
                let handle = ui.ctx().load_texture("mic_filter_spectrogram", img, egui::TextureOptions::LINEAR);
                let id = handle.id();
                *tex_slot = Some(handle);
                id
            }
        }
    } else {
        tex_slot.as_ref().unwrap().id()
    };

    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    let p = ui.painter_at(rect);
    p.image(
        tex,
        rect,
        Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
        Color32::WHITE,
    );

    // Log-frequency horizontal reference lines
    let (fmin, fmax) = (40.0_f32, 18_000.0_f32);
    let ln_ratio = (fmax / fmin).ln();
    let grid = Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 42));
    let lbl_col = Color32::from_rgba_unmultiplied(230, 244, 255, 210);
    for f in [100.0_f32, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 12000.0] {
        let frac = (f / fmin).ln() / ln_ratio;
        let y = rect.bottom() - frac * rect.height();
        p.line_segment([pos2(rect.left(), y), pos2(rect.right(), y)], grid);
        let label = if f >= 1000.0 { format!("{}k", f / 1000.0) } else { format!("{f:.0} Hz") };
        p.text(pos2(rect.left() + 5.0, y - 1.0), Align2::LEFT_BOTTOM, label, FontId::proportional(9.5), lbl_col);
    }
    if resp.hovered() {
        if let Some(pos) = ui.ctx().pointer_latest_pos() {
            if rect.contains(pos) {
                let frac = ((rect.bottom() - pos.y) / rect.height().max(1.0)).clamp(0.0, 1.0);
                let hz = fmin * (ln_ratio * frac).exp();
                let az = AnalyzerTheme::get(palette);
                paint_crosshair_hud(&p, rect, pos, format_hz_short(hz), az);
            }
        }
    }
    p.rect_stroke(rect, CornerRadius::same(4), Stroke::new(1.0, pal(ui).plot_border), StrokeKind::Inside);
}

fn eq_bands(ui: &mut Ui, eq: &mut EqSettings, defs: &EqSettings) {
    let th = pal(ui);
    let mut solo = eq.solo;
    let mut enable_eq = false;
    let avail = ui.available_width();
    let main_w = ((avail - 395.0) * 0.34).clamp(76.0, 130.0);
    let q_w = ((avail - 395.0) * 0.16).clamp(54.0, 82.0);
    let dyn_w = ((avail - 395.0) * 0.16).clamp(56.0, 86.0);
    egui::ScrollArea::horizontal().id_salt("eq_bands_hscroll").show(ui, |ui| {
        egui::Grid::new("eq_bands").num_columns(8).spacing([8.0, 8.0]).striped(false).show(ui, |ui| {
            for h in ["#", "On", "Solo", "Type", "Frequency", "Gain", "Q", "Dyn"] {
                ui.label(RichText::new(h).color(th.heading).strong().size(11.5));
            }
            ui.end_row();
            for (i, (b, d)) in eq.bands.iter_mut().zip(defs.bands.iter()).enumerate() {
                let uses_gain = band_uses_gain(b.kind);
                ui.label(RichText::new(format!("{}", i + 1)).strong().color(th.accent));
                if ui.checkbox(&mut b.enabled, "").changed() && !b.enabled && solo == Some(i as u8) {
                    solo = None;
                }
                let is_solo = solo == Some(i as u8);
                if aero_button(
                    ui,
                    "S",
                    BtnIcon::None,
                    if is_solo { BtnTone::Amber } else { BtnTone::Neutral },
                    is_solo,
                    24.0,
                )
                .on_hover_text("Solo this band's frequency region so you can hear what you're cutting or boosting")
                .clicked()
                {
                    solo = if is_solo { None } else { Some(i as u8) };
                    if solo.is_some() {
                        enable_eq = true;
                        b.enabled = true;
                    }
                }
                egui::ComboBox::from_id_salt(("band_kind", i)).selected_text(b.kind.label()).width(92.0).show_ui(ui, |ui| {
                    for k in BandKind::ALL {
                        ui.selectable_value(&mut b.kind, k, k.label());
                    }
                });
                ui.spacing_mut().slider_width = main_w;
                if ui.add(egui::Slider::new(&mut b.freq, 20.0..=20000.0).logarithmic(true).suffix(" Hz").max_decimals(0)).double_clicked() {
                    b.freq = d.freq;
                }
                if ui
                    .add_enabled(
                        uses_gain,
                        egui::Slider::new(&mut b.gain_db, -18.0..=18.0).suffix(" dB").max_decimals(1),
                    )
                    .double_clicked()
                {
                    b.gain_db = 0.0;
                }
                ui.spacing_mut().slider_width = q_w;
                if ui.add(egui::Slider::new(&mut b.q, 0.1..=10.0).logarithmic(true).max_decimals(2)).double_clicked() {
                    b.q = d.q;
                }
                ui.spacing_mut().slider_width = dyn_w;
                if ui
                    .add_enabled(
                        uses_gain,
                        egui::Slider::new(&mut b.dyn_range_db, -12.0..=12.0).suffix(" dB").max_decimals(1),
                    )
                    .on_hover_text("Dynamic EQ range (0.0 dB = Static; double-click to reset)")
                    .double_clicked()
                {
                    b.dyn_range_db = 0.0;
                }
                ui.end_row();
            }
        });
    });
    eq.solo = solo;
    if enable_eq {
        eq.enabled = true;
    }
}

fn eq_band_role_label(idx: usize, kind: BandKind) -> &'static str {
    match kind {
        BandKind::HighPass => return "High Pass",
        BandKind::LowPass => return "Low Pass",
        BandKind::Notch => return "Notch",
        _ => {}
    }
    match idx {
        0 => match kind {
            BandKind::LowShelf => "Low Shelf",
            _ => "Low",
        },
        1 => "De-Mud",
        2 => "Mid",
        3 => "Presence",
        4 => match kind {
            BandKind::HighShelf => "Air Shelf",
            _ => "Air",
        },
        _ => "Band",
    }
}

fn eq_band_cards_and_editor(
    ui: &mut Ui,
    eq: &mut EqSettings,
    defs: &EqSettings,
    selected_band: &mut usize,
    eq_dyn_db: &[f32; EQ_BANDS],
) {
    let th = pal(ui);
    let n = eq.bands.len();
    if n == 0 {
        return;
    }
    let sel = (*selected_band).min(n - 1);
    *selected_band = sel;

    // 5 equal-width Aero band cards
    let prev_selected = *selected_band;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        let gap_total = 6.0 * (n - 1) as f32;
        let card_w = ((ui.available_width() - gap_total) / n as f32).max(80.0);
        let card_h = 48.0;
        for i in 0..n {
            let (rect, resp) = ui.allocate_exact_size(vec2(card_w, card_h), Sense::click());
            if resp.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            if resp.clicked() {
                *selected_band = i;
            }
            if resp.secondary_clicked() {
                *selected_band = i;
                eq.solo = if eq.solo == Some(i as u8) { None } else { Some(i as u8) };
                if eq.solo.is_some() {
                    eq.enabled = true;
                    eq.bands[i].enabled = true;
                }
            }
            if resp.double_clicked() {
                *selected_band = i;
                eq.bands[i].enabled = !eq.bands[i].enabled;
                if !eq.bands[i].enabled && eq.solo == Some(i as u8) {
                    eq.solo = None;
                }
            }
            let resp = resp.on_hover_text("Click to edit · Right-click to Solo · Double-click to enable/disable");

            let b = eq.bands[i];
            let uses_gain = band_uses_gain(b.kind);
            let is_dyn = uses_gain && b.dyn_range_db.abs() > 0.05;
            let is_sel = *selected_band == i;
            let is_solo = eq.solo == Some(i as u8);
            let p = ui.painter();
            if is_sel {
                let mid = rect.center().y;
                paint_vgrad(p, Rect::from_min_max(rect.min, pos2(rect.right(), mid)), th.row_sel_t1, th.row_sel_t2);
                paint_vgrad(p, Rect::from_min_max(pos2(rect.left(), mid), rect.max), th.row_sel_b1, th.row_sel_b2);
                p.rect_stroke(rect, CornerRadius::same(5), Stroke::new(1.2, th.accent), StrokeKind::Inside);
                p.rect_stroke(rect.shrink(1.0), CornerRadius::same(4), Stroke::new(1.0, th.row_sel_sheen), StrokeKind::Inside);
            } else if resp.hovered() {
                paint_vgrad(p, rect, th.row_hover_t, th.row_hover_b);
                p.rect_stroke(rect, CornerRadius::same(5), Stroke::new(1.0, th.row_hover_border), StrokeKind::Inside);
            } else {
                let (bg, bdr) = if b.enabled { (th.row_bg, th.row_border) } else { (th.row_off_bg, th.row_off_border) };
                p.rect(rect, CornerRadius::same(5), bg, Stroke::new(1.0, bdr), StrokeKind::Inside);
            }

            let dim_col = if is_sel { th.text_muted } else { th.text_dim };
            let title = if card_w < 96.0 {
                format!("B{}", i + 1)
            } else {
                format!("B{} · {}", i + 1, eq_band_role_label(i, b.kind))
            };
            let title_col = if !b.enabled {
                dim_col
            } else if is_sel {
                th.text_sel
            } else {
                th.heading
            };
            p.text(pos2(rect.left() + 8.0, rect.top() + 14.0), Align2::LEFT_CENTER, title, FontId::proportional(11.0), title_col);

            if is_solo {
                let srect = Rect::from_min_size(pos2(rect.right() - 22.0, rect.top() + 6.0), vec2(15.0, 14.0));
                p.rect(srect, CornerRadius::same(3), th.banner_warn_bg, Stroke::new(1.0, th.banner_warn_border), StrokeKind::Inside);
                p.text(srect.center(), Align2::CENTER_CENTER, "S", FontId::monospace(9.5), th.warn_text);
            } else {
                let dot_col = if !b.enabled {
                    dim_col
                } else if is_dyn {
                    AERO_CYAN
                } else {
                    AERO_GREEN
                };
                p.circle_filled(pos2(rect.right() - 10.0, rect.top() + 13.0), 3.0, dot_col);
            }

            let freq_str = format_hz_short(b.freq);
            let gain_str = if !uses_gain {
                format!("Q {:.1}", b.q)
            } else if card_w < 114.0 {
                format!("{:+.1}", b.gain_db)
            } else {
                format!("{:+.1} dB", b.gain_db)
            };
            let freq_col = if b.enabled { if is_sel { th.text_sel } else { th.text } } else { dim_col };
            let gain_col = if !b.enabled {
                dim_col
            } else if !uses_gain || b.gain_db > 0.05 {
                th.accent
            } else if b.gain_db < -0.05 {
                th.warn_text
            } else {
                th.text_muted
            };
            p.text(pos2(rect.left() + 8.0, rect.bottom() - 13.0), Align2::LEFT_CENTER, freq_str, FontId::monospace(10.5), freq_col);
            p.text(pos2(rect.right() - 8.0, rect.bottom() - 13.0), Align2::RIGHT_CENTER, gain_str, FontId::monospace(10.5), gain_col);
        }
    });
    if *selected_band != prev_selected {
        ui.ctx().request_repaint();
    }

    ui.add_space(6.0);
    let (sep, _) = ui.allocate_exact_size(vec2(ui.available_width(), 2.0), Sense::hover());
    ui.painter().line_segment([pos2(sep.left(), sep.center().y), pos2(sep.right(), sep.center().y)], Stroke::new(1.0, th.divider));
    ui.add_space(6.0);

    // Selected Band Control Strip (roomy, zero-clutter single-band editor)
    let idx = *selected_band;
    let d = defs.bands[idx];
    let b = &mut eq.bands[idx];
    let is_solo = eq.solo == Some(idx as u8);
    let uses_gain = band_uses_gain(b.kind);
    let live_dyn = eq_dyn_db[idx];

    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        ui.label(
            RichText::new(format!("Band {} · {}", idx + 1, eq_band_role_label(idx, b.kind)))
                .color(th.heading)
                .strong()
                .size(12.0),
        );
        aero_toggle_switch(ui, &mut b.enabled, "Active", false, Some("Enable or bypass this EQ band"));
        if !b.enabled && eq.solo == Some(idx as u8) {
            eq.solo = None;
        }

        if aero_button(
            ui,
            if is_solo { "Solo: ON" } else { "Solo" },
            BtnIcon::Headphones,
            if is_solo { BtnTone::Amber } else { BtnTone::Neutral },
            is_solo,
            72.0,
        )
        .on_hover_text("Hear ONLY this band's frequency range so you can sweep right onto mud, resonance, or clarity")
        .clicked()
        {
            eq.solo = if is_solo { None } else { Some(idx as u8) };
            if eq.solo.is_some() {
                eq.enabled = true;
                b.enabled = true;
            }
        }

        ui.label(RichText::new("Type:").color(th.text_muted).size(11.5));
        egui::ComboBox::from_id_salt(("eq_sel_kind", idx))
            .selected_text(b.kind.label())
            .width(98.0)
            .show_ui(ui, |ui| {
                for k in BandKind::ALL {
                    ui.selectable_value(&mut b.kind, k, k.label());
                }
            });

        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if aero_button(ui, "Reset Band", BtnIcon::None, BtnTone::Neutral, false, 78.0)
                .on_hover_text("Reset this band's frequency, gain, Q, filter type, and dynamic EQ settings to default")
                .clicked()
            {
                *b = d;
            }
        });
    });

    ui.add_space(5.0);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 10.0;
        let avail = ui.available_width();
        let freq_w = (avail * 0.25).clamp(115.0, 185.0);
        let gain_w = (avail * 0.22).clamp(105.0, 165.0);
        let q_w = (avail * 0.16).clamp(80.0, 125.0);

        ui.label(RichText::new("Freq").color(th.text_muted).size(11.5));
        ui.spacing_mut().slider_width = freq_w;
        if ui
            .add(egui::Slider::new(&mut b.freq, 20.0..=20000.0).logarithmic(true).suffix(" Hz").max_decimals(0))
            .on_hover_text("Center or shelf frequency (double-click to reset)")
            .double_clicked()
        {
            b.freq = d.freq;
        }

        ui.label(
            RichText::new("Gain")
                .color(if uses_gain { th.text_muted } else { th.text_dim })
                .size(11.5),
        );
        ui.spacing_mut().slider_width = gain_w;
        if ui
            .add_enabled(
                uses_gain,
                egui::Slider::new(&mut b.gain_db, -18.0..=18.0).suffix(" dB").max_decimals(1),
            )
            .on_hover_text(if uses_gain {
                "Boost or cut in dB (double-click to flatten to 0.0 dB)"
            } else {
                "Gain does not apply to High-Pass, Low-Pass, or Notch filters"
            })
            .double_clicked()
        {
            b.gain_db = 0.0;
        }

        ui.label(RichText::new("Q").color(th.text_muted).size(11.5));
        ui.spacing_mut().slider_width = q_w;
        if ui
            .add(egui::Slider::new(&mut b.q, 0.1..=10.0).logarithmic(true).max_decimals(2))
            .on_hover_text("Bandwidth / resonance (higher Q = narrower surgical notch; double-click to reset)")
            .double_clicked()
        {
            b.q = d.q;
        }
    });

    ui.add_space(5.0);
    let dyn_enabled = uses_gain && b.dyn_range_db.abs() > 0.05;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 10.0;
        let avail = ui.available_width();
        let range_w = (avail * 0.22).clamp(100.0, 155.0);
        let thresh_w = (avail * 0.22).clamp(100.0, 155.0);

        ui.label(
            RichText::new("Dynamic Range")
                .color(if uses_gain { th.text_muted } else { th.text_dim })
                .size(11.5),
        );
        ui.spacing_mut().slider_width = range_w;
        if ui
            .add_enabled(
                uses_gain,
                egui::Slider::new(&mut b.dyn_range_db, -12.0..=12.0).suffix(" dB").max_decimals(1),
            )
            .on_hover_text(if uses_gain {
                "Maximum dynamic cut (negative) or boost (positive) when band energy exceeds threshold. 0.0 dB = Static EQ (double-click to reset)."
            } else {
                "Dynamic EQ applies only to Low Shelf, Peak, and High Shelf bands"
            })
            .double_clicked()
        {
            b.dyn_range_db = 0.0;
        }

        ui.label(
            RichText::new("Dynamic Threshold")
                .color(if dyn_enabled { th.text_muted } else { th.text_dim })
                .size(11.5),
        );
        ui.spacing_mut().slider_width = thresh_w;
        if ui
            .add_enabled(
                dyn_enabled,
                egui::Slider::new(&mut b.dyn_threshold_db, -60.0..=0.0).suffix(" dB").max_decimals(1),
            )
            .on_hover_text("Band level threshold where Dynamic EQ starts engaging (double-click to reset to -24 dB)")
            .double_clicked()
        {
            b.dyn_threshold_db = d.dyn_threshold_db;
        }

        if !uses_gain {
            paint_mono_pill_badge(
                ui,
                "Static Filter",
                th.pill_bg,
                th.pill_border,
                th.text_dim,
                Some("High-Pass, Low-Pass, and Notch filters do not use dynamic gain"),
            );
        } else if dyn_enabled {
            let active_now = live_dyn.abs() > 0.05;
            let (bg, bdr, col) = if active_now {
                (th.banner_warn_bg, th.banner_warn_border, th.warn_text)
            } else {
                (th.banner_info_bg, th.banner_info_border, th.heading)
            };
            paint_mono_pill_badge(
                ui,
                &format!("Dyn {:+.1} dB", live_dyn),
                bg,
                bdr,
                col,
                Some("Live TPT-SVF Dynamic EQ gain offset on this band"),
            );
        } else {
            paint_mono_pill_badge(
                ui,
                "0 = Static",
                th.pill_bg,
                th.pill_border,
                th.text_muted,
                Some("Move Dynamic Range away from 0.0 dB to enable dynamic cut/boost on this band"),
            );
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn aero_vocal_macro_card(
    ui: &mut Ui,
    title: &str,
    enabled: &mut bool,
    value: &mut f32,
    default_val: f32,
    tone: BtnTone,
    tip: &str,
) {
    let th = pal(ui);
    win7_card(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            aero_toggle_mini(ui, enabled, Some(tip));
            ui.add_space(2.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let pct_col = if !*enabled {
                    th.text_dim
                } else if matches!(tone, BtnTone::Amber) {
                    th.warn_text
                } else {
                    th.accent
                };
                ui.label(RichText::new(format!("{:.0}%", *value * 100.0)).font(FontId::monospace(11.5)).strong().color(pct_col));
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.add(
                        egui::Label::new(
                            RichText::new(title)
                                .color(if *enabled { th.heading } else { th.text_muted })
                                .strong()
                                .size(11.5),
                        )
                        .truncate(),
                    )
                    .on_hover_text(tip);
                });
            });
        });
        ui.add_space(6.0);

        let bar_h = 14.0;
        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), bar_h), Sense::click_and_drag());
        let resp = resp.on_hover_text(tip);
        if resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
            let scroll_y = ui.input(|i| i.smooth_scroll_delta.y);
            if scroll_y.abs() > 0.1 {
                ui.input_mut(|i| {
                    i.smooth_scroll_delta.y = 0.0;
                });
                // Proportional to integrated smooth_scroll_delta (~50 px/notch -> ~4% per notch, FPS-independent).
                *value = (*value + scroll_y * 0.0008).clamp(0.0, 1.0);
                *enabled = true;
            }
        }
        if resp.double_clicked() {
            *value = default_val;
        } else if (resp.clicked() || resp.dragged()) && rect.width() > 4.0 {
            if let Some(pos) = resp.interact_pointer_pos() {
                let frac = ((pos.x - rect.left()) / rect.width()).clamp(0.0, 1.0);
                *value = (frac * 100.0).round() / 100.0;
                *enabled = true;
            }
        }

        let p = ui.painter();
        paint_vgrad(p, rect, th.track_top, th.track_bot);
        let inner = rect.shrink(1.0);
        let fill_w = inner.width() * value.clamp(0.0, 1.0);
        if fill_w > 1.0 {
            let mut frect = inner;
            frect.set_width(fill_w);
            if *enabled {
                paint_win7_bar_fill(p, frect, tone, MeterStyle::AeroGloss);
            } else {
                p.rect_filled(frect, CornerRadius::same(2), th.pill_border.gamma_multiply(0.55));
            }
        }
        p.rect_stroke(
            rect,
            CornerRadius::same(3),
            Stroke::new(1.0, if resp.hovered() || resp.dragged() { th.accent } else { th.track_border }),
            StrokeKind::Inside,
        );
        // Subtle glossy Aero thumb notch at active fill position
        let tx = (inner.left() + fill_w).clamp(inner.left() + 3.0, inner.right() - 3.0);
        let thumb = Rect::from_center_size(pos2(tx, rect.center().y), vec2(5.0, bar_h - 2.0));
        let thumb_col = if *enabled { Color32::from_rgb(242, 248, 255) } else { th.text_muted };
        p.rect(thumb, CornerRadius::same(2), thumb_col, Stroke::new(1.0, th.border_strong), StrokeKind::Inside);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_persisted_eq_ignores_transient_flags() {
        let a = AppConfig::default();
        let mut b = a.clone();
        b.chain.muted = true;
        b.chain.deesser.audition = true;
        b.chain.eq.solo = Some(2);
        assert!(config_persisted_eq(&a, &b));

        b.chain.input_gain_db = 3.0;
        assert!(!config_persisted_eq(&a, &b));
    }

    #[test]
    fn config_persisted_eq_tracks_items_15_to_18_and_band_gain_rules() {
        let a = AppConfig::default();

        let mut b = a.clone();
        b.raw_capture = !a.raw_capture;
        assert!(!config_persisted_eq(&a, &b));

        let mut b = a.clone();
        b.low_latency_shared = !a.low_latency_shared;
        assert!(!config_persisted_eq(&a, &b));

        let mut b = a.clone();
        b.chain.eq.bands[2].dyn_range_db = -4.5;
        assert!(!config_persisted_eq(&a, &b));

        let mut b = a.clone();
        b.chain.aec.enabled = true;
        assert!(!config_persisted_eq(&a, &b));

        let mut b = a.clone();
        b.aec_ref_device = Some("speakers-1".into());
        assert!(!config_persisted_eq(&a, &b));

        let mut b = a.clone();
        b.chain.voiceprint.enabled = true;
        assert!(!config_persisted_eq(&a, &b));

        let mut b = a.clone();
        b.voiceprint_profile = Some(VoiceprintProfile {
            enrolled_frames: 120,
            ..Default::default()
        });
        assert!(!config_persisted_eq(&a, &b));

        assert!(band_uses_gain(BandKind::LowShelf));
        assert!(band_uses_gain(BandKind::Peak));
        assert!(band_uses_gain(BandKind::HighShelf));
        assert!(!band_uses_gain(BandKind::HighPass));
        assert!(!band_uses_gain(BandKind::LowPass));
        assert!(!band_uses_gain(BandKind::Notch));
    }
}
