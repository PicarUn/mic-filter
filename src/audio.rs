//! Audio I/O: opens the chosen input + output (+ optional headphone monitor)
//! devices with cpal and runs the filter chain on a dedicated real-time `"Pro Audio"`
//! worker thread so WASAPI capture callbacks never block behind neural DSP.
//!
//! input device (Pro Audio) ──► mono ──► raw_ring + WinEvent ──►
//!   DSP worker (Pro Audio + FTZ/DAZ): resample to 48k ──► [Recorder / Looper] ──►
//!     [Chain, 10 ms blocks] ──┬──► out_ring ──► resample to output rate ──► output device (Pro Audio)
//!                             └──► monitor_ring ──► resample ──► monitor headphones (Pro Audio)

use crate::dsp::{
    self, db_to_lin, Biquad, Chain, DcBlocker, LoudnessMeter, Resampler, BLOCK, DFN3_DELAY, FFT_SIZE, STFT_N,
};
use crate::settings::{
    self, AppConfig, ChainSettings, DenoiserEngine, ScreenShareIsolation, SecondaryTap, VoiceprintProfile, EQ_BANDS,
};
use crate::sys_win;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

const INTERNAL_RATE: u32 = 48_000;
pub const MAX_RECORD_SECS: usize = 15;
const MAX_RECORD_SAMPLES: usize = INTERNAL_RATE as usize * MAX_RECORD_SECS;
const NOISE_LEARN_SAMPLES: usize = INTERNAL_RATE as usize * 2; // 2 seconds of room noise
/// Duration (seconds) of target-speaker voiceprint enrollment capture at 48 kHz.
#[allow(dead_code)]
pub const VOICEPRINT_ENROLL_SECS: usize = 10;
#[allow(dead_code)]
pub const VOICEPRINT_ENROLL_SAMPLES: usize = INTERNAL_RATE as usize * VOICEPRINT_ENROLL_SECS;
/// 0.3s settle (ignores mouse-click release) + 2.0s clean quiet measurement.
pub const CALIB_QUIET_SAMPLES: usize = (INTERNAL_RATE as usize * 23) / 10;
/// Active talking duration collected during Step 2 before completing analysis.
pub const CALIB_VOICE_TARGET_ACTIVE: usize = (INTERNAL_RATE as usize * 35) / 10;
/// Hard ceiling on total samples buffered during Step 2 (12s safety cap).
const CALIB_VOICE_MAX_SAMPLES: usize = INTERNAL_RATE as usize * 12;

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CalibCapMode {
    Idle = 0,
    Quiet = 1,
    Voice = 2,
}
impl CalibCapMode {
    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Quiet,
            2 => Self::Voice,
            _ => Self::Idle,
        }
    }
}

// ---------------------------------------------------------------------------
// Small lock-free helpers
// ---------------------------------------------------------------------------
#[derive(Default)]
pub struct AtomicF32(AtomicU32);
impl AtomicF32 {
    pub fn load(&self) -> f32 {
        f32::from_bits(self.0.load(Ordering::Relaxed))
    }
    pub fn store(&self, v: f32) {
        self.0.store(v.to_bits(), Ordering::Relaxed)
    }
    /// Keep the maximum (used for peak-hold meters that the UI resets).
    pub fn fetch_max(&self, v: f32) {
        let mut cur = self.0.load(Ordering::Relaxed);
        while v > f32::from_bits(cur) {
            match self.0.compare_exchange_weak(cur, v.to_bits(), Ordering::Relaxed, Ordering::Relaxed) {
                Ok(_) => break,
                Err(x) => cur = x,
            }
        }
    }
    pub fn take(&self) -> f32 {
        f32::from_bits(self.0.swap(0, Ordering::Relaxed))
    }
}

/// Lock-free single-producer / single-consumer ring buffer of f32 samples (power-of-two capacity).
struct Ring {
    buf: Box<[AtomicU32]>,
    mask: usize,
    write: AtomicUsize,
    read: AtomicUsize,
}
impl Ring {
    fn new(min_cap: usize) -> Self {
        let cap = min_cap.max(2).next_power_of_two();
        Self {
            buf: (0..cap).map(|_| AtomicU32::new(0)).collect(),
            mask: cap - 1,
            write: AtomicUsize::new(0),
            read: AtomicUsize::new(0),
        }
    }
    fn cap(&self) -> usize {
        self.buf.len()
    }
    fn len(&self) -> usize {
        // Load `read` before `write` so concurrent consumer advances can never underflow `w - r`.
        let r = self.read.load(Ordering::Acquire);
        let w = self.write.load(Ordering::Acquire);
        w.wrapping_sub(r)
    }
    fn clear(&self) {
        let w = self.write.load(Ordering::Acquire);
        self.read.store(w, Ordering::Release);
    }
    fn push(&self, data: &[f32]) -> usize {
        let cap = self.buf.len();
        let w = self.write.load(Ordering::Relaxed);
        let r = self.read.load(Ordering::Acquire);
        let free = cap.saturating_sub(w.wrapping_sub(r));
        let n = data.len().min(free);
        let mask = self.mask;
        for (i, v) in data[..n].iter().enumerate() {
            self.buf[w.wrapping_add(i) & mask].store(v.to_bits(), Ordering::Relaxed);
        }
        self.write.store(w.wrapping_add(n), Ordering::Release);
        n
    }
    fn pop(&self, out: &mut [f32]) -> usize {
        let r = self.read.load(Ordering::Relaxed);
        let w = self.write.load(Ordering::Acquire);
        let n = out.len().min(w.wrapping_sub(r));
        let mask = self.mask;
        for (i, o) in out[..n].iter_mut().enumerate() {
            *o = f32::from_bits(self.buf[r.wrapping_add(i) & mask].load(Ordering::Relaxed));
        }
        self.read.store(r.wrapping_add(n), Ordering::Release);
        n
    }
    fn skip(&self, n: usize) {
        let r = self.read.load(Ordering::Relaxed);
        let n = n.min(self.write.load(Ordering::Acquire).wrapping_sub(r));
        self.read.store(r.wrapping_add(n), Ordering::Release);
    }
}

/// Lock-free overwriting circular buffer for the UI FFT spectrum analyzer.
pub struct SpectrumTap {
    buf: Box<[AtomicU32]>,
    write: AtomicUsize,
}
impl Default for SpectrumTap {
    fn default() -> Self {
        Self {
            buf: (0..FFT_SIZE).map(|_| AtomicU32::new(0)).collect(),
            write: AtomicUsize::new(0),
        }
    }
}
impl SpectrumTap {
    pub fn push(&self, samples: &[f32]) {
        let mut w = self.write.load(Ordering::Relaxed);
        for &s in samples {
            self.buf[w % FFT_SIZE].store(s.to_bits(), Ordering::Relaxed);
            w = w.wrapping_add(1);
        }
        self.write.store(w, Ordering::Release);
    }
    pub fn snapshot(&self, out: &mut [f32; FFT_SIZE]) {
        let w = self.write.load(Ordering::Acquire);
        let start = w.wrapping_sub(FFT_SIZE);
        for i in 0..FFT_SIZE {
            out[i] = f32::from_bits(self.buf[start.wrapping_add(i) % FFT_SIZE].load(Ordering::Relaxed));
        }
    }
}

/// Detects genuine hardware/ADC clipping (consecutive flat-topped samples or dense rail hits)
/// while ignoring isolated 1-2 sample transient spikes that are not audible distortion.
#[derive(Default)]
pub struct ClipDetector {
    consec: usize,
    recent_hard: u32,
    window_samples: usize,
}

impl ClipDetector {
    /// Threshold for consecutive flat-topped rail samples (-0.043 dBFS).
    pub const RAIL_CONSEC: f32 = 0.995;
    /// Threshold for repeated hard full-scale rail hits (-0.017 dBFS).
    pub const RAIL_HARD: f32 = 0.998;
    /// Rolling window (~250 ms at 48 kHz) for counting repeated hard rail hits.
    const HARD_WINDOW_SAMPLES: usize = 12_000;

    /// Feed a slice of raw mono samples (`-1.0..=1.0`).
    /// Returns the number of clipped samples detected if true clipping occurred in this slice,
    /// or `0` if clean (isolated 1-2 sample spikes are ignored).
    pub fn feed(&mut self, samples: &[f32]) -> usize {
        let mut max_run = 0usize;
        let mut total_rail = 0usize;
        let mut crossed_three = false;
        let mut triggered_hard = false;
        for &v in samples {
            let a = v.abs();
            if a >= Self::RAIL_CONSEC {
                self.consec += 1;
                total_rail += 1;
                if self.consec == 3 {
                    crossed_three = true;
                }
                if self.consec > max_run {
                    max_run = self.consec;
                }
                if a >= Self::RAIL_HARD {
                    self.recent_hard = self.recent_hard.saturating_add(1);
                    if self.recent_hard >= 6 {
                        triggered_hard = true;
                    }
                }
            } else {
                self.consec = 0;
            }
            self.window_samples += 1;
            if self.window_samples >= Self::HARD_WINDOW_SAMPLES {
                self.window_samples = 0;
                // Decay window count cleanly so sparse clicks seconds apart never accumulate.
                self.recent_hard /= 2;
            }
        }
        if max_run >= 3 {
            // Reset dense hard-rail counter too so a flat-top clip doesn't immediately double-fire.
            self.recent_hard = 0;
            self.window_samples = 0;
            if crossed_three { total_rail.max(3) } else { total_rail }
        } else if triggered_hard {
            self.recent_hard = 0;
            self.window_samples = 0;
            total_rail.max(6)
        } else {
            0
        }
    }

    pub fn reset(&mut self) {
        self.consec = 0;
        self.recent_hard = 0;
        self.window_samples = 0;
    }
}

/// Actionable microphone gain recommendation produced when genuine input clipping occurs.
#[derive(Clone, Debug, PartialEq)]
pub struct ClipAdvice {
    /// Suggested Windows OS microphone volume percentage (`10..=80`), strictly lower than
    /// the current Windows level whenever lowering the OS slider is still meaningful.
    pub suggested_os_pct: Option<f32>,
    /// True when Windows OS mic is already `<= 45%` yet the signal still clips (indicating
    /// a physical gain knob on the mic/interface, Windows Mic Boost, or very close distance).
    pub likely_hardware_gain: bool,
    /// Clear explanation telling the user what level to try and where to adjust it.
    pub summary: String,
}

/// Recommend a safer Windows microphone level (and hardware preamp guidance when OS gain is already low)
/// based on the live Windows OS mic percentage, active AC speech RMS during clipping, and clip count.
pub fn recommend_mic_level_for_clip(
    current_os_pct: Option<f32>,
    clip_rms_db: f32,
    clip_events: u32,
) -> ClipAdvice {
    let heavy = clip_rms_db > -16.0 || clip_events >= 3;
    let moderate = clip_rms_db > -24.0 || clip_events >= 2;

    if let Some(raw_cur) = current_os_pct.filter(|v| v.is_finite()) {
        let cur = raw_cur.clamp(1.0, 100.0).round();
        let likely_hardware_gain = cur <= 45.0;

        if likely_hardware_gain {
            if cur <= 15.0 {
                return ClipAdvice {
                    suggested_os_pct: None,
                    likely_hardware_gain: true,
                    summary: format!(
                        "Input clipping (0 dBFS) even at {cur:.0}% Windows mic — clipping is happening before Windows. Lower your mic's physical gain dial, disable Mic Boost in Sound Panel, or step slightly back."
                    ),
                };
            }
            let drop = if heavy {
                15.0
            } else if cur >= 30.0 {
                10.0
            } else {
                5.0
            };
            let raw_target = (cur - drop).max(10.0);
            let mut target = (raw_target / 5.0).floor() * 5.0;
            if target >= cur {
                target = (cur - 5.0).max(10.0);
            }
            target = target.clamp(10.0, 40.0);
            return ClipAdvice {
                suggested_os_pct: Some(target),
                likely_hardware_gain: true,
                summary: format!(
                    "Input clipping (0 dBFS) even at {cur:.0}% Windows mic — try ~{target:.0}% in Windows, and lower your mic's physical gain dial (or turn off Mic Boost in Sound Panel)."
                ),
            };
        }

        let drop = if cur >= 80.0 {
            if heavy {
                25.0
            } else if moderate {
                20.0
            } else {
                15.0
            }
        } else if heavy {
            20.0
        } else if moderate {
            15.0
        } else {
            10.0
        };
        let raw_target = (cur - drop).max(15.0);
        let mut target = (raw_target / 5.0).round() * 5.0;
        if target >= cur {
            target = (cur - 5.0).max(15.0);
        }
        target = target.clamp(15.0, 80.0);
        ClipAdvice {
            suggested_os_pct: Some(target),
            likely_hardware_gain: false,
            summary: format!(
                "Input clipping (0 dBFS) at {cur:.0}% Windows mic — try ~{target:.0}% for clean headroom (filters cannot fix hardware clipping)."
            ),
        }
    } else {
        ClipAdvice {
            suggested_os_pct: None,
            likely_hardware_gain: false,
            summary: "Input clipping (0 dBFS) — lower your Windows mic level (try ~65–75%) or turn down your mic's physical gain dial (aim for peaks around -6 to -3 dB).".into(),
        }
    }
}

/// Compute DC-removed AC RMS for a slice of audio samples so a USB ADC DC offset
/// does not inflate loudness or noise-floor measurements.
pub fn ac_rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let mean = samples.iter().copied().sum::<f32>() / samples.len() as f32;
    let var = samples
        .iter()
        .map(|&x| {
            let d = x - mean;
            d * d
        })
        .sum::<f32>()
        / samples.len() as f32;
    var.sqrt()
}

// ---------------------------------------------------------------------------
// Recorder / mic-check looper state
// ---------------------------------------------------------------------------
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum RecMode {
    Idle = 0,
    Recording = 1,
    Looping = 2,
}
impl RecMode {
    fn from_u8(v: u8) -> Self {
        match v {
            1 => RecMode::Recording,
            2 => RecMode::Looping,
            _ => RecMode::Idle,
        }
    }
}

// ---------------------------------------------------------------------------
// State shared between the UI thread and the audio callbacks
// ---------------------------------------------------------------------------
pub struct Shared {
    pub settings: Mutex<ChainSettings>,
    pub version: AtomicU64,
    pub buffer_ms: AtomicF32,

    // secondary headphone monitor controls
    pub monitor_active: AtomicBool,
    pub monitor_gain: AtomicF32,
    monitor_ring: Arc<Ring>,
    pub monitor_failed: AtomicBool,
    pub monitor_error: Mutex<Option<String>>,

    // dual-output routing (secondary output stream + optional light denoised tap)
    pub secondary_active: AtomicBool,
    pub secondary_tap_light: AtomicBool,
    secondary_ring: Arc<Ring>,
    #[allow(dead_code)]
    pub secondary_failed: AtomicBool,
    #[allow(dead_code)]
    pub secondary_error: Mutex<Option<String>>,

    // speaker-bleed AEC loopback reference stream
    pub aec_active: AtomicBool,
    aec_ref_ring: Arc<Ring>,
    #[allow(dead_code)]
    pub aec_erle_db: AtomicF32,
    #[allow(dead_code)]
    pub aec_failed: AtomicBool,
    #[allow(dead_code)]
    pub aec_error: Mutex<Option<String>>,

    // mic-check recorder / looper
    rec_mode: AtomicU8,
    pub rec_raw: AtomicBool,
    rec_buf: Mutex<Vec<f32>>,
    rec_len: AtomicUsize,
    rec_pos: AtomicUsize,
    rec_loop_start: AtomicUsize,
    rec_loop_end: AtomicUsize,

    // learned 257-bin room noise fingerprint (+ reference gain_db) & live 2-second capture
    noise_profile: Mutex<Option<(Vec<f32>, Option<f32>)>>,
    noise_profile_ver: AtomicU64,
    np_learning: AtomicBool,
    np_ready: AtomicBool,
    np_buf: Mutex<Vec<f32>>,
    np_len: AtomicUsize,

    // target-speaker voiceprint profile & live 10-second enrollment capture
    voiceprint_profile: Mutex<Option<VoiceprintProfile>>,
    voiceprint_ver: AtomicU64,
    vp_enrolling: AtomicBool,
    vp_ready: AtomicBool,
    vp_buf: Mutex<Vec<f32>>,
    vp_len: AtomicUsize,

    // smart auto-calibrate 48 kHz raw pre-gain capture (quiet + speech-triggered voice)
    calib_mode: AtomicU8,
    calib_quiet_ready: AtomicBool,
    calib_voice_ready: AtomicBool,
    calib_voice_started: AtomicBool,
    calib_quiet_buf: Mutex<Vec<f32>>,
    calib_voice_buf: Mutex<Vec<f32>>,
    calib_quiet_len: AtomicUsize,
    calib_voice_active: AtomicUsize,
    calib_voice_tail: AtomicUsize,
    calib_voice_thresh_lin: AtomicF32,
    calib_clipped_samples: AtomicUsize,

    // spectrum taps (pre-chain and post-chain at 48 kHz)
    pub pre_tap: SpectrumTap,
    pub post_tap: SpectrumTap,

    // meters (peak-hold, the UI resets them with take())
    pub input_peak: AtomicF32,
    pub input_rms: AtomicF32,
    pub input_clipped: AtomicBool,
    pub input_clip_events: AtomicU32,
    pub input_clip_rms: AtomicF32,
    pub output_peak: AtomicF32,
    pub output_rms: AtomicF32,
    pub lufs_momentary: AtomicF32,
    pub lufs_short_term: AtomicF32,
    pub vad: AtomicF32,
    #[allow(dead_code)]
    pub muted_vad: AtomicF32,
    muted_talk_alert: AtomicBool,
    pub declick_red: AtomicF32,
    pub deharsh_red: AtomicF32,
    pub deplosive_red: AtomicF32,
    pub expander_red: AtomicF32,
    pub expander_in: AtomicF32,
    pub deesser_red: AtomicF32,
    pub debreath_red: AtomicF32,
    #[allow(dead_code)]
    pub eq_dyn_db: [AtomicF32; EQ_BANDS],
    pub compressor_red: AtomicF32,
    pub compressor_in: AtomicF32,
    pub leveler_db: AtomicF32,
    pub upward_boost: AtomicF32,
    pub mb_gr: [AtomicF32; 3],
    pub soft_clip_red: AtomicF32,
    pub limiter_red: AtomicF32,
    pub bypass_match_db: AtomicF32,
    #[allow(dead_code)]
    pub voiceprint_match: AtomicF32,
    #[allow(dead_code)]
    pub voiceprint_red_db: AtomicF32,

    // diagnostics (latency, CPU load, drift compensation, capture stall watchdog)
    pub underruns: AtomicU64,
    in_frames_total: AtomicU64,
    pub buffered_ms: AtomicF32,
    pub in_callback_ms: AtomicF32,
    pub out_callback_ms: AtomicF32,
    pub dsp_load_pct: AtomicF32,
    pub drift_ppm: AtomicF32,
    pub failed: AtomicBool,
    pub error: Mutex<Option<String>>,
}

impl Shared {
    pub fn new(cfg: &AppConfig) -> Arc<Self> {
        let s = Self {
            settings: Mutex::new(cfg.chain),
            version: AtomicU64::new(0),
            buffer_ms: AtomicF32::default(),
            monitor_active: AtomicBool::new(false),
            monitor_gain: AtomicF32::default(),
            monitor_ring: Arc::new(Ring::new(INTERNAL_RATE as usize * 2)),
            monitor_failed: AtomicBool::new(false),
            monitor_error: Mutex::new(None),
            secondary_active: AtomicBool::new(false),
            secondary_tap_light: AtomicBool::new(cfg.secondary_output_tap == SecondaryTap::LightDenoised),
            secondary_ring: Arc::new(Ring::new(INTERNAL_RATE as usize * 2)),
            secondary_failed: AtomicBool::new(false),
            secondary_error: Mutex::new(None),
            aec_active: AtomicBool::new(false),
            aec_ref_ring: Arc::new(Ring::new(INTERNAL_RATE as usize)),
            aec_erle_db: AtomicF32::default(),
            aec_failed: AtomicBool::new(false),
            aec_error: Mutex::new(None),
            rec_mode: AtomicU8::new(RecMode::Idle as u8),
            rec_raw: AtomicBool::new(false),
            rec_buf: Mutex::new(Vec::with_capacity(MAX_RECORD_SAMPLES)),
            rec_len: AtomicUsize::new(0),
            rec_pos: AtomicUsize::new(0),
            rec_loop_start: AtomicUsize::new(0),
            rec_loop_end: AtomicUsize::new(0),
            noise_profile: Mutex::new(cfg.noise_profile.clone().map(|p| (p, cfg.noise_profile_gain_db))),
            noise_profile_ver: AtomicU64::new(if cfg.noise_profile.is_some() { 1 } else { 0 }),
            np_learning: AtomicBool::new(false),
            np_ready: AtomicBool::new(false),
            np_buf: Mutex::new(Vec::new()),
            np_len: AtomicUsize::new(0),
            voiceprint_profile: Mutex::new(cfg.voiceprint_profile.clone()),
            voiceprint_ver: AtomicU64::new(if cfg.voiceprint_profile.is_some() { 1 } else { 0 }),
            vp_enrolling: AtomicBool::new(false),
            vp_ready: AtomicBool::new(false),
            vp_buf: Mutex::new(Vec::new()),
            vp_len: AtomicUsize::new(0),
            calib_mode: AtomicU8::new(CalibCapMode::Idle as u8),
            calib_quiet_ready: AtomicBool::new(false),
            calib_voice_ready: AtomicBool::new(false),
            calib_voice_started: AtomicBool::new(false),
            calib_quiet_buf: Mutex::new(Vec::new()),
            calib_voice_buf: Mutex::new(Vec::new()),
            calib_quiet_len: AtomicUsize::new(0),
            calib_voice_active: AtomicUsize::new(0),
            calib_voice_tail: AtomicUsize::new(0),
            calib_voice_thresh_lin: AtomicF32::default(),
            calib_clipped_samples: AtomicUsize::new(0),
            pre_tap: SpectrumTap::default(),
            post_tap: SpectrumTap::default(),
            input_peak: AtomicF32::default(),
            input_rms: AtomicF32::default(),
            input_clipped: AtomicBool::new(false),
            input_clip_events: AtomicU32::new(0),
            input_clip_rms: AtomicF32::default(),
            output_peak: AtomicF32::default(),
            output_rms: AtomicF32::default(),
            lufs_momentary: AtomicF32::default(),
            lufs_short_term: AtomicF32::default(),
            vad: AtomicF32::default(),
            muted_vad: AtomicF32::default(),
            muted_talk_alert: AtomicBool::new(false),
            declick_red: AtomicF32::default(),
            deharsh_red: AtomicF32::default(),
            deplosive_red: AtomicF32::default(),
            expander_red: AtomicF32::default(),
            expander_in: AtomicF32::default(),
            deesser_red: AtomicF32::default(),
            debreath_red: AtomicF32::default(),
            eq_dyn_db: std::array::from_fn(|_| AtomicF32::default()),
            compressor_red: AtomicF32::default(),
            compressor_in: AtomicF32::default(),
            leveler_db: AtomicF32::default(),
            upward_boost: AtomicF32::default(),
            mb_gr: std::array::from_fn(|_| AtomicF32::default()),
            soft_clip_red: AtomicF32::default(),
            limiter_red: AtomicF32::default(),
            bypass_match_db: AtomicF32::default(),
            voiceprint_match: AtomicF32::default(),
            voiceprint_red_db: AtomicF32::default(),
            underruns: AtomicU64::new(0),
            in_frames_total: AtomicU64::new(0),
            buffered_ms: AtomicF32::default(),
            in_callback_ms: AtomicF32::default(),
            out_callback_ms: AtomicF32::default(),
            dsp_load_pct: AtomicF32::default(),
            drift_ppm: AtomicF32::default(),
            failed: AtomicBool::new(false),
            error: Mutex::new(None),
        };
        s.buffer_ms.store(cfg.buffer_ms);
        s.monitor_gain.store(db_to_lin(cfg.monitor_volume_db));
        s.lufs_momentary.store(-70.0);
        s.lufs_short_term.store(-70.0);
        Arc::new(s)
    }

    pub fn publish(&self, chain: &ChainSettings) {
        *self.settings.lock().unwrap_or_else(|e| e.into_inner()) = *chain;
        self.version.fetch_add(1, Ordering::Release);
    }

    pub fn publish_noise_profile(&self, prof: Option<Vec<f32>>, profile_gain_db: Option<f32>) {
        *self.noise_profile.lock().unwrap_or_else(|e| e.into_inner()) = prof.map(|p| (p, profile_gain_db));
        self.noise_profile_ver.fetch_add(1, Ordering::Release);
    }

    /// Hot-swap the active target-speaker voiceprint profile on the live DSP chain.
    #[allow(dead_code)]
    pub fn set_voiceprint_profile(&self, profile: Option<VoiceprintProfile>) {
        *self.voiceprint_profile.lock().unwrap_or_else(|e| e.into_inner()) = profile;
        self.voiceprint_ver.fetch_add(1, Ordering::Release);
    }

    /// Begin capturing 10 seconds of pre-gain 48 kHz DC-blocked speech for voiceprint enrollment.
    #[allow(dead_code)]
    pub fn start_voiceprint_enroll(&self) {
        self.vp_enrolling.store(false, Ordering::Release);
        self.vp_ready.store(false, Ordering::Release);
        if let Ok(mut b) = self.vp_buf.lock() {
            b.clear();
            b.reserve(VOICEPRINT_ENROLL_SAMPLES);
        }
        self.vp_len.store(0, Ordering::Relaxed);
        self.vp_enrolling.store(true, Ordering::Release);
    }

    /// Abort an in-progress voiceprint enrollment capture and release its buffer.
    #[allow(dead_code)]
    pub fn cancel_voiceprint_enroll(&self) {
        self.vp_enrolling.store(false, Ordering::Release);
        self.vp_ready.store(false, Ordering::Release);
        self.vp_len.store(0, Ordering::Relaxed);
        if let Ok(mut b) = self.vp_buf.lock() {
            b.clear();
            b.shrink_to_fit();
        }
    }

    /// Progress (`0.0..=1.0`) while 10-second voiceprint enrollment capture is running, or `None` when idle.
    #[allow(dead_code)]
    pub fn voiceprint_enroll_progress(&self) -> Option<f32> {
        if self.vp_enrolling.load(Ordering::Acquire) {
            Some((self.vp_len.load(Ordering::Relaxed) as f32 / VOICEPRINT_ENROLL_SAMPLES as f32).clamp(0.0, 1.0))
        } else {
            None
        }
    }

    /// Returns `true` once 10 seconds of speech have been buffered and are ready to enroll.
    #[allow(dead_code)]
    pub fn is_voiceprint_enroll_ready(&self) -> bool {
        self.vp_ready.load(Ordering::Acquire)
    }

    /// Atomically consume the completed 10-second enrollment sample buffer (`48_000 * 10` samples).
    #[allow(dead_code)]
    pub fn take_voiceprint_enroll_samples(&self) -> Option<Vec<f32>> {
        if !self.vp_ready.swap(false, Ordering::AcqRel) {
            return None;
        }
        self.vp_len.store(0, Ordering::Relaxed);
        self.vp_buf.lock().ok().map(|mut b| std::mem::take(&mut *b))
    }

    pub fn start_noise_print_learn(&self) {
        self.np_learning.store(false, Ordering::Release);
        self.np_ready.store(false, Ordering::Release);
        if let Ok(mut b) = self.np_buf.lock() {
            b.clear();
            b.reserve(NOISE_LEARN_SAMPLES);
        }
        self.np_len.store(0, Ordering::Relaxed);
        self.np_learning.store(true, Ordering::Release);
    }

    pub fn cancel_noise_print_learn(&self) {
        self.np_learning.store(false, Ordering::Release);
        self.np_ready.store(false, Ordering::Release);
        self.np_len.store(0, Ordering::Relaxed);
    }

    pub fn noise_print_learning_progress(&self) -> Option<f32> {
        if self.np_learning.load(Ordering::Acquire) {
            Some((self.np_len.load(Ordering::Relaxed) as f32 / NOISE_LEARN_SAMPLES as f32).clamp(0.0, 1.0))
        } else {
            None
        }
    }

    /// Once 2 seconds of room noise have been captured, compute and return the 257-bin profile.
    /// Returns `Some(Ok(profile))` on success, or `Some(Err(msg))` if the captured audio was pure digital silence.
    pub fn take_learned_noise_profile(&self) -> Option<Result<Vec<f32>, String>> {
        if !self.np_ready.swap(false, Ordering::AcqRel) {
            return None;
        }
        let raw = {
            let mut b = self.np_buf.lock().ok()?;
            std::mem::take(&mut *b)
        };
        if raw.len() < 1024 {
            return Some(Err("Room noise capture was too short.".into()));
        }
        let prof = dsp::learn_noise_profile(&raw);
        if !prof.iter().any(|&v| v > 1e-7) {
            return Some(Err(
                "No room noise detected (mic signal was completely silent — check if your microphone is hardware-muted)."
                    .into(),
            ));
        }
        self.publish_noise_profile(Some(prof.clone()), Some(0.0));
        Some(Ok(prof))
    }

    pub fn start_calib_quiet(&self) {
        self.calib_mode.store(CalibCapMode::Idle as u8, Ordering::Release);
        self.calib_quiet_ready.store(false, Ordering::Release);
        self.calib_voice_ready.store(false, Ordering::Release);
        self.calib_voice_started.store(false, Ordering::Release);
        self.calib_quiet_len.store(0, Ordering::Relaxed);
        self.calib_voice_active.store(0, Ordering::Relaxed);
        self.calib_voice_tail.store(0, Ordering::Relaxed);
        self.calib_clipped_samples.store(0, Ordering::Relaxed);
        if let Ok(mut b) = self.calib_quiet_buf.lock() {
            b.clear();
            b.reserve(CALIB_QUIET_SAMPLES);
        }
        if let Ok(mut b) = self.calib_voice_buf.lock() {
            b.clear();
        }
        self.calib_mode.store(CalibCapMode::Quiet as u8, Ordering::Release);
    }

    pub fn start_calib_voice(&self, speech_thresh_lin: f32) {
        self.calib_mode.store(CalibCapMode::Idle as u8, Ordering::Release);
        self.calib_voice_ready.store(false, Ordering::Release);
        self.calib_voice_started.store(false, Ordering::Release);
        self.calib_voice_active.store(0, Ordering::Relaxed);
        self.calib_voice_tail.store(0, Ordering::Relaxed);
        self.calib_clipped_samples.store(0, Ordering::Relaxed);
        self.calib_voice_thresh_lin.store(speech_thresh_lin.clamp(1e-5, 0.25));
        if let Ok(mut b) = self.calib_voice_buf.lock() {
            b.clear();
            b.reserve(CALIB_VOICE_MAX_SAMPLES);
        }
        self.calib_mode.store(CalibCapMode::Voice as u8, Ordering::Release);
    }

    pub fn stop_calib(&self) {
        self.calib_mode.store(CalibCapMode::Idle as u8, Ordering::Release);
        self.calib_quiet_ready.store(false, Ordering::Release);
        self.calib_voice_ready.store(false, Ordering::Release);
        self.calib_voice_started.store(false, Ordering::Release);
        self.calib_quiet_len.store(0, Ordering::Relaxed);
        self.calib_voice_active.store(0, Ordering::Relaxed);
        self.calib_voice_tail.store(0, Ordering::Relaxed);
        if let Ok(mut b) = self.calib_quiet_buf.lock() {
            b.clear();
            b.shrink_to_fit();
        }
        if let Ok(mut b) = self.calib_voice_buf.lock() {
            b.clear();
            b.shrink_to_fit();
        }
    }

    pub fn calib_quiet_progress(&self) -> (f32, usize) {
        let len = self.calib_quiet_len.load(Ordering::Relaxed);
        ((len as f32 / CALIB_QUIET_SAMPLES as f32).clamp(0.0, 1.0), len)
    }

    pub fn calib_voice_status(&self) -> (bool, f32) {
        let started = self.calib_voice_started.load(Ordering::Acquire);
        let active = self.calib_voice_active.load(Ordering::Relaxed);
        (started, (active as f32 / CALIB_VOICE_TARGET_ACTIVE as f32).clamp(0.0, 1.0))
    }

    pub fn take_calib_quiet_if_ready(&self) -> Option<Vec<f32>> {
        if !self.calib_quiet_ready.swap(false, Ordering::AcqRel) {
            return None;
        }
        self.calib_quiet_buf.lock().ok().map(|mut b| std::mem::take(&mut *b))
    }

    pub fn take_calib_voice_if_ready(&self, force: bool) -> Option<(Vec<f32>, usize)> {
        if !force && !self.calib_voice_ready.swap(false, Ordering::AcqRel) {
            return None;
        }
        self.calib_mode.store(CalibCapMode::Idle as u8, Ordering::Release);
        self.calib_voice_ready.store(false, Ordering::Release);
        let clipped = self.calib_clipped_samples.load(Ordering::Relaxed);
        self.calib_voice_buf.lock().ok().map(|mut b| (std::mem::take(&mut *b), clipped))
    }

    /// Atomically consume a pending "speaking while muted" alert flag.
    #[allow(dead_code)]
    pub fn take_muted_talk_alert(&self) -> bool {
        self.muted_talk_alert.swap(false, Ordering::AcqRel)
    }

    /// Monotonic total capture frame counter used by the UI capture-stall watchdog.
    #[allow(dead_code)]
    pub fn input_frames_count(&self) -> u64 {
        self.in_frames_total.load(Ordering::Relaxed)
    }

    /// Atomically take any pending secondary-output error message and clear the failed flag.
    #[allow(dead_code)]
    pub fn take_secondary_error(&self) -> Option<String> {
        self.secondary_failed.store(false, Ordering::Release);
        self.secondary_error.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    /// Atomically take any pending AEC loopback error message and clear the failed flag.
    #[allow(dead_code)]
    pub fn take_aec_error(&self) -> Option<String> {
        self.aec_failed.store(false, Ordering::Release);
        self.aec_error.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    fn effective_rec_bounds(&self, len: usize) -> (usize, usize) {
        if len == 0 {
            return (0, 0);
        }
        let raw_start = self.rec_loop_start.load(Ordering::Relaxed);
        let raw_end = self.rec_loop_end.load(Ordering::Relaxed);
        let end = if raw_end == 0 || raw_end > len { len } else { raw_end };
        let start = raw_start.min(end.saturating_sub(1));
        let end = end.max(start + 1).min(len);
        (start, end)
    }

    /// Set trimmed loop playback bounds as fractions in `0.0..=1.0` of the recorded clip.
    #[allow(dead_code)]
    pub fn set_rec_loop_range(&self, start_frac: f32, end_frac: f32) {
        let len = self.rec_len.load(Ordering::Relaxed);
        if len == 0 {
            self.rec_loop_start.store(0, Ordering::Relaxed);
            self.rec_loop_end.store(0, Ordering::Relaxed);
            return;
        }
        let sf = if start_frac.is_finite() { start_frac.clamp(0.0, 1.0) } else { 0.0 };
        let ef = if end_frac.is_finite() { end_frac.clamp(0.0, 1.0) } else { 1.0 };
        let (sf, ef) = if sf <= ef { (sf, ef) } else { (ef, sf) };
        let start = ((sf * len as f32).round() as usize).min(len.saturating_sub(1));
        let end = ((ef * len as f32).round() as usize).clamp((start + 1).min(len), len);
        self.rec_loop_start.store(start, Ordering::Relaxed);
        self.rec_loop_end.store(if end >= len { 0 } else { end }, Ordering::Relaxed);
        let pos = self.rec_pos.load(Ordering::Relaxed);
        if pos < start || pos >= end {
            self.rec_pos.store(start, Ordering::Relaxed);
        }
    }

    /// Current trimmed loop playback bounds as `(start_frac, end_frac)` in `0.0..=1.0`.
    #[allow(dead_code)]
    pub fn rec_loop_range(&self) -> (f32, f32) {
        let len = self.rec_len.load(Ordering::Relaxed);
        if len == 0 {
            return (0.0, 1.0);
        }
        let (start, end) = self.effective_rec_bounds(len);
        (
            (start as f32 / len as f32).clamp(0.0, 1.0),
            (end as f32 / len as f32).clamp(0.0, 1.0),
        )
    }

    /// Seek the mic-check looper playhead to `frac` (`0.0..=1.0`), clamped within the active loop range.
    #[allow(dead_code)]
    pub fn seek_rec_frac(&self, frac: f32) {
        let len = self.rec_len.load(Ordering::Relaxed);
        if len == 0 {
            return;
        }
        let f = if frac.is_finite() { frac.clamp(0.0, 1.0) } else { 0.0 };
        let (start, end) = self.effective_rec_bounds(len);
        let target = ((f * len as f32).round() as usize).clamp(start, end.saturating_sub(1));
        self.rec_pos.store(target, Ordering::Relaxed);
    }

    /// Downsample the recorded mic-check clip into `bins` peak amplitude buckets (`0.0..=1.0`)
    /// for rendering a waveform envelope in the UI.
    #[allow(dead_code)]
    pub fn rec_waveform_peaks(&self, bins: usize) -> Vec<f32> {
        if bins == 0 {
            return Vec::new();
        }
        let Ok(buf) = self.rec_buf.lock() else {
            return vec![0.0; bins];
        };
        let len = buf.len();
        if len == 0 {
            return vec![0.0; bins];
        }
        let mut peaks = Vec::with_capacity(bins);
        for i in 0..bins {
            let lo = (i * len) / bins;
            let hi = (((i + 1) * len) / bins).max(lo + 1).min(len);
            let mut pk = 0.0f32;
            for &s in &buf[lo..hi] {
                if s.is_finite() {
                    let a = s.abs();
                    if a > pk {
                        pk = a;
                    }
                }
            }
            peaks.push(pk.clamp(0.0, 1.0));
        }
        peaks
    }

    pub fn rec_mode(&self) -> RecMode {
        RecMode::from_u8(self.rec_mode.load(Ordering::Acquire))
    }
    pub fn rec_duration_secs(&self) -> f32 {
        self.rec_len.load(Ordering::Relaxed) as f32 / INTERNAL_RATE as f32
    }
    pub fn rec_play_secs(&self) -> f32 {
        self.rec_pos.load(Ordering::Relaxed) as f32 / INTERNAL_RATE as f32
    }
    pub fn start_recording(&self) {
        self.rec_mode.store(RecMode::Idle as u8, Ordering::Release);
        if let Ok(mut b) = self.rec_buf.lock() {
            b.clear();
        }
        self.rec_len.store(0, Ordering::Relaxed);
        self.rec_pos.store(0, Ordering::Relaxed);
        self.rec_loop_start.store(0, Ordering::Relaxed);
        self.rec_loop_end.store(0, Ordering::Relaxed);
        self.rec_mode.store(RecMode::Recording as u8, Ordering::Release);
    }
    pub fn stop_and_loop(&self) {
        let len = self.rec_len.load(Ordering::Relaxed);
        if len >= BLOCK {
            let (start, _) = self.effective_rec_bounds(len);
            self.rec_pos.store(start, Ordering::Relaxed);
            self.rec_mode.store(RecMode::Looping as u8, Ordering::Release);
        } else {
            self.rec_mode.store(RecMode::Idle as u8, Ordering::Release);
        }
    }
    pub fn stop_loop(&self) {
        self.rec_mode.store(RecMode::Idle as u8, Ordering::Release);
    }
    pub fn clear_recording(&self) {
        self.rec_mode.store(RecMode::Idle as u8, Ordering::Release);
        self.rec_raw.store(false, Ordering::Release);
        if let Ok(mut b) = self.rec_buf.lock() {
            b.clear();
        }
        self.rec_len.store(0, Ordering::Relaxed);
        self.rec_pos.store(0, Ordering::Relaxed);
        self.rec_loop_start.store(0, Ordering::Relaxed);
        self.rec_loop_end.store(0, Ordering::Relaxed);
    }

    /// Export the recorded mic-check clip as a 48 kHz 16-bit mono WAV inside `recordings\`.
    pub fn export_recording_wav(&self, filtered: bool, mut chain_settings: ChainSettings) -> Result<PathBuf, String> {
        let mut samples = self
            .rec_buf
            .lock()
            .map_err(|_| "Recording buffer unavailable".to_string())?
            .clone();
        if samples.len() < BLOCK {
            return Err("No mic-check clip recorded yet.".into());
        }
        if filtered {
            chain_settings.muted = false;
            chain_settings.bypass = false;
            chain_settings.deesser.audition = false;
            chain_settings.eq.solo = None;
            let orig_len = samples.len();
            let prof = self.noise_profile.lock().ok().and_then(|g| g.clone());
            let use_spectral = chain_settings.noise.enabled
                && dsp::spectral_is_active(&chain_settings.noise, prof.as_ref().map(|(p, _)| p.as_slice()));
            // Compensate for pipeline lookahead latency so Raw and Filtered exports stay aligned.
            let nr_delay = if !chain_settings.noise.enabled {
                0
            } else if chain_settings.noise.engine == DenoiserEngine::DeepFilterNet3 {
                DFN3_DELAY
            } else {
                BLOCK
            };
            let skip = nr_delay
                + (if use_spectral { STFT_N } else { 0 })
                + (if chain_settings.expander.enabled {
                    (chain_settings.expander.lookahead_ms.clamp(0.0, 10.0) * 48.0).round() as usize
                } else {
                    0
                })
                + (if chain_settings.limiter.enabled { dsp::LIMITER_LOOKAHEAD } else { 0 });
            let mut chain = Chain::new(chain_settings);
            if let Some((ref p, g)) = prof {
                chain.set_noise_profile(Some(p.as_slice()), g);
            }
            if let Ok(vp) = self.voiceprint_profile.lock() {
                if let Some(ref profile) = *vp {
                    chain.set_voiceprint_profile(Some(profile.clone()));
                }
            }
            let mut full = Vec::with_capacity(orig_len + skip + BLOCK * 2);
            for chunk in samples.chunks(BLOCK) {
                let mut block = [0.0f32; BLOCK];
                block[..chunk.len()].copy_from_slice(chunk);
                chain.process(&mut block);
                full.extend_from_slice(&block);
            }
            // Flush trailing latency samples out of RNNoise / DeepFilterNet3 / Limiter delay lines
            let flush_blocks = skip.div_ceil(BLOCK);
            for _ in 0..flush_blocks {
                let mut block = [0.0f32; BLOCK];
                chain.process(&mut block);
                full.extend_from_slice(&block);
            }
            let start = skip.min(full.len());
            let end = (start + orig_len).min(full.len());
            samples = full[start..end].to_vec();
        }
        let dir = settings::recordings_dir();
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let prefix = if filtered { "MicCheck_Filtered" } else { "MicCheck_Raw" };
        let path = settings::next_numbered_path(&dir, prefix, ".wav");
        let wav = encode_wav_i16_mono(&samples, INTERNAL_RATE);
        std::fs::write(&path, wav).map_err(|e| e.to_string())?;
        Ok(path)
    }

    fn report_error(&self, msg: String) {
        if let Ok(mut e) = self.error.lock() {
            if e.is_none() {
                *e = Some(msg);
            }
        }
        self.failed.store(true, Ordering::Release);
    }
    fn report_monitor_error(&self, msg: String) {
        if let Ok(mut e) = self.monitor_error.lock() {
            if e.is_none() {
                *e = Some(msg);
            }
        }
        self.monitor_failed.store(true, Ordering::Release);
    }
    fn report_secondary_error(&self, msg: String) {
        if let Ok(mut e) = self.secondary_error.lock() {
            if e.is_none() {
                *e = Some(msg);
            }
        }
        self.secondary_failed.store(true, Ordering::Release);
    }
    fn report_aec_error(&self, msg: String) {
        if let Ok(mut e) = self.aec_error.lock() {
            if e.is_none() {
                *e = Some(msg);
            }
        }
        self.aec_failed.store(true, Ordering::Release);
    }
}

// ---------------------------------------------------------------------------
// Device enumeration
// ---------------------------------------------------------------------------
#[derive(Clone, Debug)]
pub struct DeviceEntry {
    pub id: String,
    pub name: String,
    pub channels: u16,
    pub sample_rate: u32,
    pub is_default: bool,
}

fn entry(d: &cpal::Device, input: bool, default_id: Option<&str>) -> Option<DeviceEntry> {
    let id = d.id().ok()?.to_string();
    let name = d.description().map(|x| x.name().to_string()).unwrap_or_else(|_| id.clone());
    let cfg = if input { d.default_input_config() } else { d.default_output_config() };
    let (channels, sample_rate) = cfg.map(|c| (c.channels(), c.sample_rate())).unwrap_or((0, 0));
    let is_default = default_id == Some(id.as_str());
    Some(DeviceEntry { id, name, channels, sample_rate, is_default })
}

pub fn default_device_ids() -> (Option<String>, Option<String>) {
    let host = cpal::default_host();
    let def_in = host.default_input_device().and_then(|d| d.id().ok()).map(|id| id.to_string());
    let def_out = host.default_output_device().and_then(|d| d.id().ok()).map(|id| id.to_string());
    (def_in, def_out)
}

pub fn list_devices() -> (Vec<DeviceEntry>, Vec<DeviceEntry>) {
    let host = cpal::default_host();
    let (def_in, def_out) = default_device_ids();
    let ins = host
        .input_devices()
        .map(|it| it.filter_map(|d| entry(&d, true, def_in.as_deref())).collect())
        .unwrap_or_default();
    let outs = host
        .output_devices()
        .map(|it| it.filter_map(|d| entry(&d, false, def_out.as_deref())).collect())
        .unwrap_or_default();
    (ins, outs)
}

/// Resolve a `cpal::Device` by exact `id` first; if missing (e.g. USB port changed endpoint GUID),
/// fall back to a case-insensitive exact match on `fallback_name` before returning an error.
/// When both `id` and `fallback_name` are `None` (or empty), returns the system default device.
pub fn find_device_resilient(
    host: &cpal::Host,
    id: Option<&str>,
    fallback_name: Option<&str>,
    input: bool,
) -> Result<cpal::Device, String> {
    let kind_label = if input { "Input" } else { "Output" };
    if let Some(id_str) = id {
        if let Ok(parsed) = id_str.parse() {
            if let Some(d) = host.device_by_id(&parsed) {
                return Ok(d);
            }
        }
        if let Some(name) = fallback_name.map(str::trim).filter(|s| !s.is_empty()) {
            let devs = if input { host.input_devices() } else { host.output_devices() };
            if let Ok(iter) = devs {
                for d in iter {
                    if let Ok(desc) = d.description() {
                        if desc.name().trim().eq_ignore_ascii_case(name) {
                            return Ok(d);
                        }
                    }
                }
            }
        }
        return Err(format!("{kind_label} device not found (unplugged?)"));
    }
    if let Some(name) = fallback_name.map(str::trim).filter(|s| !s.is_empty()) {
        let devs = if input { host.input_devices() } else { host.output_devices() };
        if let Ok(iter) = devs {
            for d in iter {
                if let Ok(desc) = d.description() {
                    if desc.name().trim().eq_ignore_ascii_case(name) {
                        return Ok(d);
                    }
                }
            }
        }
        return Err(format!("{kind_label} device \"{name}\" not found (unplugged?)"));
    }
    let d = if input { host.default_input_device() } else { host.default_output_device() };
    d.ok_or_else(|| format!("No default {} device", if input { "input" } else { "output" }))
}

// ---------------------------------------------------------------------------
// Engine (main input/output + hot-swappable secondary monitor)
// ---------------------------------------------------------------------------
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActiveIsolation {
    None,
    SharedCommunications,
    Exclusive,
}

enum InputStream {
    Shared(cpal::Stream),
    #[allow(dead_code)]
    Native(sys_win::WasapiInputStream),
}

impl InputStream {
    fn play(&self) -> Result<(), String> {
        match self {
            Self::Shared(s) => s.play().map_err(|e| e.to_string()),
            Self::Native(_) => Ok(()),
        }
    }
}

enum OutputStream {
    Shared(cpal::Stream),
    #[allow(dead_code)]
    Wasapi(sys_win::WasapiOutputStream),
}

impl OutputStream {
    fn play(&self) -> Result<(), String> {
        match self {
            Self::Shared(s) => s.play().map_err(|e| e.to_string()),
            Self::Wasapi(_) => Ok(()),
        }
    }
}

pub fn should_isolate_monitor(mode: ScreenShareIsolation) -> bool {
    match mode {
        ScreenShareIsolation::SharedCommunications => true,
        ScreenShareIsolation::Auto => sys_win::get_windows_ducking_disabled(),
        ScreenShareIsolation::Exclusive | ScreenShareIsolation::Off => false,
    }
}

pub struct Engine {
    input: Option<InputStream>,
    dsp_stop: Arc<AtomicBool>,
    dsp_wake: Arc<sys_win::WinEvent>,
    dsp_thread: Option<std::thread::JoinHandle<()>>,
    _output: OutputStream,
    low_latency_shared: bool,
    monitor: Option<OutputStream>,
    monitor_dev_id: Option<String>,
    monitor_dev_name: Option<String>,
    monitor_isolate_wanted: bool,
    secondary: Option<OutputStream>,
    secondary_dev_id: Option<String>,
    secondary_dev_name: Option<String>,
    secondary_iso_wanted: ScreenShareIsolation,
    aec_loopback: Option<sys_win::WasapiLoopbackStream>,
    aec_dev_id: Option<String>,
    aec_dev_name: Option<String>,
    shared: Arc<Shared>,
    pub active_input_id: String,
    pub active_output_id: String,
    #[allow(dead_code)]
    pub active_input_name: String,
    #[allow(dead_code)]
    pub active_output_name: String,
    #[allow(dead_code)]
    pub using_failover_input: bool,
    pub active_monitor_id: Option<String>,
    #[allow(dead_code)]
    pub active_secondary_id: Option<String>,
    pub output_isolation: ActiveIsolation,
    pub output_isolation_note: Option<String>,
    pub windows_ducking_disabled: bool,
    pub monitor_isolated: bool,
    #[allow(dead_code)]
    pub secondary_isolated: bool,
    #[allow(dead_code)]
    pub input_raw_active: bool,
    #[allow(dead_code)]
    pub input_low_latency_active: bool,
    #[allow(dead_code)]
    pub input_period_frames: u32,
    #[allow(dead_code)]
    pub output_low_latency_active: bool,
    #[allow(dead_code)]
    pub output_period_frames: u32,
    pub info: String,
    pub monitor_info: Option<String>,
    #[allow(dead_code)]
    pub secondary_info: Option<String>,
    #[allow(dead_code)]
    pub aec_info: Option<String>,
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.shared.monitor_active.store(false, Ordering::Release);
        self.shared.secondary_active.store(false, Ordering::Release);
        self.shared.aec_active.store(false, Ordering::Release);
        // Stop capture & AEC loopback first so no new raw/reference samples arrive, then wake and join the DSP worker cleanly.
        self.aec_loopback.take();
        self.input.take();
        self.dsp_stop.store(true, Ordering::Release);
        self.dsp_wake.signal();
        if let Some(h) = self.dsp_thread.take() {
            let _ = h.join();
        }
    }
}

impl Engine {
    /// Start, stop, or switch the secondary headphone monitor without touching
    /// the main output stream.
    pub fn sync_monitor(&mut self, enabled: bool, device_id: Option<&str>, isolate: bool) -> Result<(), String> {
        self.sync_monitor_with_name(enabled, device_id, None, isolate)
    }

    /// Start, stop, or switch the secondary headphone monitor with friendly-name fallback matching.
    pub fn sync_monitor_with_name(
        &mut self,
        enabled: bool,
        device_id: Option<&str>,
        fallback_name: Option<&str>,
        isolate: bool,
    ) -> Result<(), String> {
        if !enabled {
            self.stop_monitor();
            return Ok(());
        }
        let wanted = device_id.map(|s| s.to_string());
        let wanted_name = fallback_name.map(|s| s.to_string());
        if self.monitor.is_some()
            && self.monitor_dev_id == wanted
            && self.monitor_dev_name == wanted_name
            && self.monitor_isolate_wanted == isolate
            && !self.shared.monitor_failed.load(Ordering::Acquire)
        {
            return Ok(());
        }
        // Close existing monitor stream first
        self.stop_monitor();
        self.shared.monitor_ring.clear();

        let host = cpal::default_host();
        let dev = find_device_resilient(&host, device_id, fallback_name, false)?;
        let actual_mon_id = dev.id().ok().map(|id| id.to_string());
        let name = dev.description().map(|x| x.name().to_string()).unwrap_or_default();
        if is_feedback_loop_pair(&self.active_input_name, &name) {
            return Err(format!(
                "Blocked feedback loop: monitor output \"{name}\" loops back into input \"{}\".",
                self.active_input_name
            ));
        }
        let cfg = dev.default_output_config().map_err(|e| format!("Monitor device: {e}"))?;
        let out_rate = cfg.sample_rate();
        let out_ch = cfg.channels() as usize;

        let make_monitor_player = |shared: Arc<Shared>, sr: u32, ch: usize| MonitorPlayer {
            ring: shared.monitor_ring.clone(),
            last_gain: shared.monitor_gain.load(),
            shared,
            channels: ch,
            out_rate: sr,
            to_output: Resampler::new_adaptive(INTERNAL_RATE, sr),
            primed: false,
            raw_scratch: Vec::with_capacity(8192),
            resampled: Vec::with_capacity(16_384),
            err_smooth: 0.0,
            err_int: 0.0,
            rt_guard: None,
            last_sample: 0.0,
            fade_in_rem: 0,
        };

        let mut wasapi_stream: Option<sys_win::WasapiOutputStream> = None;
        if isolate {
            if let Some(ref mon_id) = actual_mon_id {
                let sh_p = self.shared.clone();
                let sh_e = self.shared.clone();
                if let Ok(s) = sys_win::WasapiOutputStream::start_with_opts(
                    mon_id,
                    out_rate,
                    sys_win::WasapiRenderMode::SharedCommunications,
                    self.low_latency_shared,
                    move |sr, ch| {
                        let mut p = make_monitor_player(sh_p, sr, ch);
                        Box::new(move |buf: &mut [f32]| p.fill(buf))
                    },
                    move |msg| sh_e.report_monitor_error(format!("Monitor stream error: {msg}")),
                ) {
                    wasapi_stream = Some(s);
                }
            }
        }
        if wasapi_stream.is_none() && self.low_latency_shared {
            if let Some(ref mon_id) = actual_mon_id {
                let sh_p = self.shared.clone();
                let sh_e = self.shared.clone();
                if let Ok(s) = sys_win::WasapiOutputStream::start_shared_normal(
                    mon_id,
                    out_rate,
                    true,
                    move |sr, ch| {
                        let mut p = make_monitor_player(sh_p, sr, ch);
                        Box::new(move |buf: &mut [f32]| p.fill(buf))
                    },
                    move |msg| sh_e.report_monitor_error(format!("Monitor stream error: {msg}")),
                ) {
                    wasapi_stream = Some(s);
                }
            }
        }

        let (stream, actual_rate, monitor_isolated, monitor_ll) = if let Some(s) = wasapi_stream {
            let sr = s.format.sample_rate;
            let iso = !s.shared_normal;
            let ll = s.format.low_latency_active;
            (OutputStream::Wasapi(s), sr, iso, ll)
        } else {
            let player = make_monitor_player(self.shared.clone(), out_rate, out_ch);
            let oc = cfg.config();
            let s = match cfg.sample_format() {
                SampleFormat::F32 => build_monitor::<f32>(&dev, oc, player),
                SampleFormat::I16 => build_monitor::<i16>(&dev, oc, player),
                SampleFormat::I32 => build_monitor::<i32>(&dev, oc, player),
                SampleFormat::U16 => build_monitor::<u16>(&dev, oc, player),
                SampleFormat::U8 => build_monitor::<u8>(&dev, oc, player),
                SampleFormat::F64 => build_monitor::<f64>(&dev, oc, player),
                f => return Err(format!("Unsupported monitor sample format {f}")),
            }
            .map_err(|e| format!("Could not open monitor: {e}"))?;
            s.play().map_err(|e| format!("Could not start monitor: {e}"))?;
            (OutputStream::Shared(s), out_rate, false, false)
        };

        self.monitor = Some(stream);
        self.monitor_dev_id = wanted;
        self.monitor_dev_name = wanted_name;
        self.monitor_isolate_wanted = isolate;
        self.monitor_isolated = monitor_isolated;
        self.active_monitor_id = actual_mon_id;
        let iso_tag = if monitor_isolated { " · Isolated" } else { "" };
        let ll_tag = if monitor_ll { " · LL" } else { "" };
        self.monitor_info = Some(format!("{name} ({actual_rate} Hz{iso_tag}{ll_tag})"));
        self.shared.monitor_active.store(true, Ordering::Release);
        Ok(())
    }

    pub fn stop_monitor(&mut self) {
        self.shared.monitor_active.store(false, Ordering::Release);
        self.monitor = None;
        self.monitor_dev_id = None;
        self.monitor_dev_name = None;
        self.monitor_isolate_wanted = false;
        self.monitor_isolated = false;
        self.active_monitor_id = None;
        self.monitor_info = None;
        self.shared.monitor_failed.store(false, Ordering::Release);
        *self.shared.monitor_error.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// Force-reopen the monitor stream (used when System default playback device changes).
    pub fn restart_monitor(&mut self, device_id: Option<&str>, isolate: bool) -> Result<(), String> {
        self.stop_monitor();
        self.sync_monitor(true, device_id, isolate)
    }

    /// Start, stop, or switch the dual-output secondary feed (`PostChain` or `LightDenoised`)
    /// without interrupting the primary output stream.
    pub fn sync_secondary_output(
        &mut self,
        enabled: bool,
        device_id: Option<&str>,
        fallback_name: Option<&str>,
        tap: SecondaryTap,
        isolation: ScreenShareIsolation,
    ) -> Result<(), String> {
        self.shared
            .secondary_tap_light
            .store(tap == SecondaryTap::LightDenoised, Ordering::Release);
        if !enabled {
            self.stop_secondary_output();
            return Ok(());
        }
        let wanted = device_id.map(|s| s.to_string());
        let wanted_name = fallback_name.map(|s| s.to_string());
        if self.secondary.is_some()
            && self.secondary_dev_id == wanted
            && self.secondary_dev_name == wanted_name
            && self.secondary_iso_wanted == isolation
            && !self.shared.secondary_failed.load(Ordering::Acquire)
        {
            return Ok(());
        }
        self.stop_secondary_output();
        self.shared.secondary_ring.clear();

        let host = cpal::default_host();
        let dev = find_device_resilient(&host, device_id, fallback_name, false)?;
        let actual_sec_id = dev.id().ok().map(|id| id.to_string());
        let sec_name = dev.description().map(|x| x.name().to_string()).unwrap_or_default();

        if actual_sec_id.as_deref() == Some(self.active_output_id.as_str()) {
            return Err("Secondary output cannot be the same device as the main output.".into());
        }
        if is_feedback_loop_pair(&self.active_input_name, &sec_name) {
            return Err(format!(
                "Blocked feedback loop: secondary output \"{sec_name}\" loops back into input \"{}\".",
                self.active_input_name
            ));
        }

        let cfg = dev.default_output_config().map_err(|e| format!("Secondary output: {e}"))?;
        let out_rate = cfg.sample_rate();
        let out_ch = cfg.channels() as usize;

        let make_secondary_player = |shared: Arc<Shared>, sr: u32, ch: usize| SecondaryPlayer {
            ring: shared.secondary_ring.clone(),
            shared,
            channels: ch,
            out_rate: sr,
            to_output: Resampler::new_adaptive(INTERNAL_RATE, sr),
            primed: false,
            raw_scratch: Vec::with_capacity(8192),
            resampled: Vec::with_capacity(16_384),
            err_smooth: 0.0,
            err_int: 0.0,
            rt_guard: None,
            last_sample: 0.0,
            fade_in_rem: 0,
        };

        let is_vc = is_virtual_cable_output(&sec_name);
        let ducking_disabled = sys_win::get_windows_ducking_disabled();

        let ll_shared = self.low_latency_shared;
        let try_wasapi = |mode: sys_win::WasapiRenderMode| -> Result<sys_win::WasapiOutputStream, String> {
            let Some(ref sec_id) = actual_sec_id else {
                return Err("Secondary output device ID unavailable".into());
            };
            let sh_p = self.shared.clone();
            let sh_e = self.shared.clone();
            sys_win::WasapiOutputStream::start_with_opts(
                sec_id,
                out_rate,
                mode,
                ll_shared,
                move |sr, ch| {
                    let mut p = make_secondary_player(sh_p, sr, ch);
                    Box::new(move |buf: &mut [f32]| p.fill(buf))
                },
                move |msg| sh_e.report_secondary_error(format!("Secondary output stream error: {msg}")),
            )
        };

        let mut wasapi_stream: Option<sys_win::WasapiOutputStream> = None;
        match isolation {
            ScreenShareIsolation::Off => {}
            ScreenShareIsolation::Auto => {
                if ducking_disabled {
                    if let Ok(s) = try_wasapi(sys_win::WasapiRenderMode::SharedCommunications) {
                        wasapi_stream = Some(s);
                    } else if is_vc {
                        if let Ok(s) = try_wasapi(sys_win::WasapiRenderMode::Exclusive) {
                            wasapi_stream = Some(s);
                        }
                    }
                } else if is_vc {
                    if let Ok(s) = try_wasapi(sys_win::WasapiRenderMode::Exclusive) {
                        wasapi_stream = Some(s);
                    }
                }
            }
            ScreenShareIsolation::SharedCommunications => {
                if let Ok(s) = try_wasapi(sys_win::WasapiRenderMode::SharedCommunications) {
                    wasapi_stream = Some(s);
                }
            }
            ScreenShareIsolation::Exclusive => {
                if is_vc {
                    if let Ok(s) = try_wasapi(sys_win::WasapiRenderMode::Exclusive) {
                        wasapi_stream = Some(s);
                    }
                }
            }
        }
        if wasapi_stream.is_none() && ll_shared {
            if let Some(ref sec_id) = actual_sec_id {
                let sh_p = self.shared.clone();
                let sh_e = self.shared.clone();
                if let Ok(s) = sys_win::WasapiOutputStream::start_shared_normal(
                    sec_id,
                    out_rate,
                    true,
                    move |sr, ch| {
                        let mut p = make_secondary_player(sh_p, sr, ch);
                        Box::new(move |buf: &mut [f32]| p.fill(buf))
                    },
                    move |msg| sh_e.report_secondary_error(format!("Secondary output stream error: {msg}")),
                ) {
                    wasapi_stream = Some(s);
                }
            }
        }

        let (stream, actual_rate, secondary_isolated, iso_tag, sec_ll) = if let Some(s) = wasapi_stream {
            let sr = s.format.sample_rate;
            let ll = s.format.low_latency_active;
            if s.shared_normal {
                (OutputStream::Wasapi(s), sr, false, "", ll)
            } else {
                let tag = match s.mode {
                    sys_win::WasapiRenderMode::SharedCommunications => " · Isolated",
                    sys_win::WasapiRenderMode::Exclusive => " · Exclusive",
                };
                (OutputStream::Wasapi(s), sr, true, tag, ll)
            }
        } else {
            let player = make_secondary_player(self.shared.clone(), out_rate, out_ch);
            let oc = cfg.config();
            let s = match cfg.sample_format() {
                SampleFormat::F32 => build_secondary::<f32>(&dev, oc, player),
                SampleFormat::I16 => build_secondary::<i16>(&dev, oc, player),
                SampleFormat::I32 => build_secondary::<i32>(&dev, oc, player),
                SampleFormat::U16 => build_secondary::<u16>(&dev, oc, player),
                SampleFormat::U8 => build_secondary::<u8>(&dev, oc, player),
                SampleFormat::F64 => build_secondary::<f64>(&dev, oc, player),
                f => return Err(format!("Unsupported secondary output sample format {f}")),
            }
            .map_err(|e| format!("Could not open secondary output: {e}"))?;
            s.play().map_err(|e| format!("Could not start secondary output: {e}"))?;
            (OutputStream::Shared(s), out_rate, false, "", false)
        };

        let ll_tag = if sec_ll { " · LL" } else { "" };
        self.secondary = Some(stream);
        self.secondary_dev_id = wanted;
        self.secondary_dev_name = wanted_name;
        self.secondary_iso_wanted = isolation;
        self.secondary_isolated = secondary_isolated;
        self.active_secondary_id = actual_sec_id;
        self.secondary_info = Some(format!("{sec_name} ({actual_rate} Hz{iso_tag}{ll_tag})"));
        self.shared.secondary_active.store(true, Ordering::Release);
        Ok(())
    }

    pub fn stop_secondary_output(&mut self) {
        self.shared.secondary_active.store(false, Ordering::Release);
        self.secondary = None;
        self.secondary_dev_id = None;
        self.secondary_dev_name = None;
        self.secondary_iso_wanted = ScreenShareIsolation::Auto;
        self.secondary_isolated = false;
        self.active_secondary_id = None;
        self.secondary_info = None;
        self.shared.secondary_failed.store(false, Ordering::Release);
        *self.shared.secondary_error.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// Start, stop, or switch the speaker-bleed AEC loopback reference stream without
    /// interrupting the main microphone input or output streams.
    #[allow(dead_code)]
    pub fn sync_aec(
        &mut self,
        enabled: bool,
        ref_device_id: Option<&str>,
        ref_fallback_name: Option<&str>,
    ) -> Result<(), String> {
        if !enabled {
            self.stop_aec();
            return Ok(());
        }
        let wanted_id = ref_device_id.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
        let wanted_name = ref_fallback_name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        if self.aec_loopback.is_some()
            && self.aec_dev_id == wanted_id
            && self.aec_dev_name == wanted_name
            && !self.shared.aec_failed.load(Ordering::Acquire)
        {
            return Ok(());
        }
        self.stop_aec();

        let (resolved_id, label_name): (Option<String>, String) = if wanted_id.is_some() || wanted_name.is_some() {
            let host = cpal::default_host();
            let dev = find_device_resilient(&host, wanted_id.as_deref(), wanted_name.as_deref(), false)?;
            let dev_id = dev.id().ok().map(|id| id.to_string());
            let dev_name = dev
                .description()
                .map(|d| d.name().to_string())
                .unwrap_or_else(|_| "Playback Device".into());
            (dev_id, dev_name)
        } else {
            let host = cpal::default_host();
            let def_name = host
                .default_output_device()
                .and_then(|d| d.description().ok().map(|x| x.name().to_string()))
                .unwrap_or_else(|| "System Default Playback".into());
            (None, def_name)
        };

        let ref_ring = self.shared.aec_ref_ring.clone();
        let sh_err = self.shared.clone();
        let stream = sys_win::WasapiLoopbackStream::start(
            resolved_id.as_deref(),
            move |info: sys_win::WasapiLoopbackInfo| {
                let ch = info.channels.max(1);
                let inv_ch = 1.0 / ch as f32;
                let mut resampler = Resampler::new(info.sample_rate.max(8_000), INTERNAL_RATE);
                let mut mono = Vec::with_capacity(4096);
                let mut out48 = Vec::with_capacity(8192);
                let max_buffered = BLOCK * 16;
                Box::new(move |samples: &[f32]| {
                    mono.clear();
                    for frame in samples.chunks_exact(ch) {
                        let sum: f32 = frame.iter().copied().sum();
                        let v = sum * inv_ch;
                        mono.push(if v.is_finite() { v } else { 0.0 });
                    }
                    if mono.is_empty() {
                        return;
                    }
                    out48.clear();
                    resampler.process(&mono, &mut out48);
                    if !out48.is_empty() {
                        let cur = ref_ring.len();
                        let overflow = cur.saturating_add(out48.len()).saturating_sub(max_buffered);
                        if overflow > 0 {
                            ref_ring.skip(overflow.min(cur));
                        }
                        let start = out48.len().saturating_sub(max_buffered);
                        ref_ring.push(&out48[start..]);
                    }
                })
            },
            move |msg| sh_err.report_aec_error(format!("AEC loopback stream error: {msg}")),
        )?;

        let sr = stream.info.sample_rate;
        self.aec_loopback = Some(stream);
        self.aec_dev_id = wanted_id;
        self.aec_dev_name = wanted_name;
        self.aec_info = Some(format!("{label_name} ({sr} Hz)"));
        self.shared.aec_active.store(true, Ordering::Release);
        Ok(())
    }

    #[allow(dead_code)]
    pub fn stop_aec(&mut self) {
        self.shared.aec_active.store(false, Ordering::Release);
        self.aec_loopback = None;
        self.aec_dev_id = None;
        self.aec_dev_name = None;
        self.aec_info = None;
        self.shared.aec_erle_db.store(0.0);
        self.shared.aec_failed.store(false, Ordering::Release);
        *self.shared.aec_error.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

/// Ultra-lightweight WASAPI capture callback: converts input frames to mono,
/// checks for hardware clipping, pushes into the lock-free `raw_ring`, and wakes the
/// dedicated `"Pro Audio"` DSP thread so `IAudioCaptureClient::ReleaseBuffer` returns in <5 us.
struct CaptureIngest {
    shared: Arc<Shared>,
    in_rate: f32,
    channels: usize,
    pick_channel: Option<usize>,
    mono: Vec<f32>,
    clip_peaks: Vec<f32>,
    clip_det: ClipDetector,
    raw_ring: Arc<Ring>,
    dsp_wake: Arc<sys_win::WinEvent>,
    rt_guard: Option<sys_win::AudioThreadGuard>,
}

impl CaptureIngest {
    fn handle<T>(&mut self, data: &[T])
    where
        T: SizedSample,
        f32: FromSample<T>,
    {
        if self.rt_guard.is_none() {
            self.rt_guard = Some(sys_win::boost_audio_thread_priority());
            sys_win::enable_denormals_ftz_daz();
        }
        self.mono.clear();
        self.clip_peaks.clear();
        let ch = self.channels.max(1);
        let frames = data.len() / ch;
        if frames > 0 {
            self.shared.in_callback_ms.store(frames as f32 * 1000.0 / self.in_rate);
            self.shared.in_frames_total.fetch_add(frames as u64, Ordering::Relaxed);
        }
        for frame in data.chunks_exact(ch) {
            let (v, pk) = match self.pick_channel {
                Some(c) if c < frame.len() => {
                    let s = frame[c].to_sample::<f32>();
                    let clean = if s.is_finite() { s } else { 0.0 };
                    (clean, clean)
                }
                _ => {
                    let mut sum = 0.0f32;
                    let mut max_s = 0.0f32;
                    for s in frame {
                        let f = s.to_sample::<f32>();
                        let clean = if f.is_finite() { f } else { 0.0 };
                        sum += clean;
                        if clean.abs() > max_s.abs() {
                            max_s = clean;
                        }
                    }
                    (sum / frame.len() as f32, max_s)
                }
            };
            self.mono.push(v);
            self.clip_peaks.push(pk);
        }
        if self.shared.rec_mode() != RecMode::Looping {
            if self.clip_det.feed(&self.clip_peaks) > 0 {
                let rms = ac_rms(&self.mono);
                self.shared.input_clip_rms.fetch_max(rms);
                self.shared.input_clip_events.fetch_add(1, Ordering::Relaxed);
                self.shared.input_clipped.store(true, Ordering::Release);
            }
        } else {
            self.clip_det.reset();
        }

        if !self.mono.is_empty() {
            let pushed = self.raw_ring.push(&self.mono);
            if pushed < self.mono.len() {
                self.shared.underruns.fetch_add(1, Ordering::Relaxed);
            }
            self.dsp_wake.signal();
        }
    }
}

/// Tracks sustained speech while muted (450 ms / 45 blocks with 3.5 s / 350-block cooldown)
/// to trigger a gentle "You're muted!" alert without false-triggering on clicks or brief breaths.
#[derive(Default)]
struct MutedTalkTracker {
    streak: u32,
    cooldown: u32,
}

impl MutedTalkTracker {
    const TRIGGER_BLOCKS: u32 = 45;   // 450 ms at 10 ms/block
    const COOLDOWN_BLOCKS: u32 = 350; // 3.5 s at 10 ms/block
    const SPEECH_ON: f32 = 0.55;
    const SPEECH_RESET: f32 = 0.35;

    fn update(&mut self, muted: bool, muted_vad: f32) -> bool {
        if self.cooldown > 0 {
            self.cooldown -= 1;
        }
        if !muted || !muted_vad.is_finite() || muted_vad < Self::SPEECH_RESET {
            self.streak = 0;
            return false;
        }
        if muted_vad >= Self::SPEECH_ON {
            self.streak = self.streak.saturating_add(1);
            if self.streak >= Self::TRIGGER_BLOCKS && self.cooldown == 0 {
                self.streak = 0;
                self.cooldown = Self::COOLDOWN_BLOCKS;
                return true;
            }
        }
        false
    }
}

/// Returns `true` when any local audition/tuning mode is active (Mic-Check Loop,
/// De-Esser Audition, or EQ Band Solo). When headphone Monitor is active, live outputs
/// (Discord / OBS / Secondary Output) are smoothly muted so these diagnostic feeds never leak live.
pub fn is_auditioning(rec_mode: RecMode, s: &ChainSettings) -> bool {
    rec_mode == RecMode::Looping
        || (!s.bypass
            && ((s.deesser.enabled && s.deesser.audition) || (s.eq.enabled && s.eq.solo.is_some())))
}

const CALIB_PREROLL_BLOCKS: usize = 20; // 200 ms @ 48 kHz pre-roll for first-syllable plosive/onset capture

/// Vocal-band (150–3500 Hz) speech-onset trigger with 200 ms pre-roll ring for Auto-Calibrate.
/// Rejects sub-100 Hz desk thumps and brief <30 ms mouse/key clicks while capturing full word onsets.
struct CalibVoiceTrigger {
    hp1: Biquad,
    hp2: Biquad,
    lp: Biquad,
    preroll: Box<[[f32; BLOCK]; CALIB_PREROLL_BLOCKS]>,
    pos: usize,
    filled: usize,
    streak: u8,
    in_voice: bool,
}
impl Default for CalibVoiceTrigger {
    fn default() -> Self {
        let mut hp1 = Biquad::default();
        hp1.highpass(150.0, 0.541_196_1);
        let mut hp2 = Biquad::default();
        hp2.highpass(150.0, 1.306_563);
        let mut lp = Biquad::default();
        lp.lowpass(3500.0, std::f32::consts::FRAC_1_SQRT_2);
        Self {
            hp1,
            hp2,
            lp,
            preroll: Box::new([[0.0; BLOCK]; CALIB_PREROLL_BLOCKS]),
            pos: 0,
            filled: 0,
            streak: 0,
            in_voice: false,
        }
    }
}
impl CalibVoiceTrigger {
    fn reset(&mut self) {
        self.hp1.reset_state();
        self.hp2.reset_state();
        self.lp.reset_state();
        self.pos = 0;
        self.filled = 0;
        self.streak = 0;
        self.in_voice = false;
    }
    fn vocal_rms(&mut self, block: &[f32; BLOCK]) -> f32 {
        let mut sq = 0.0f64;
        for &x in block {
            let y = self.lp.process(self.hp2.process(self.hp1.process(x))) as f64;
            sq += y * y;
        }
        (sq / BLOCK as f64).sqrt() as f32
    }
    fn push_preroll(&mut self, block: &[f32; BLOCK]) {
        self.preroll[self.pos] = *block;
        self.pos = (self.pos + 1) % CALIB_PREROLL_BLOCKS;
        self.filled = (self.filled + 1).min(CALIB_PREROLL_BLOCKS);
    }
    fn flush_preroll(&mut self, dst: &mut Vec<f32>, max_samples: usize) {
        if self.filled == 0 {
            return;
        }
        let start = if self.filled < CALIB_PREROLL_BLOCKS {
            0
        } else {
            self.pos
        };
        for i in 0..self.filled {
            let rem = max_samples.saturating_sub(dst.len());
            if rem == 0 {
                break;
            }
            let idx = (start + i) % CALIB_PREROLL_BLOCKS;
            let take = rem.min(BLOCK);
            dst.extend_from_slice(&self.preroll[idx][..take]);
        }
        self.pos = 0;
        self.filled = 0;
    }
}

/// Dedicated real-time DSP worker thread: drains `raw_ring`, resamples to 48 kHz,
/// runs the full filter chain (including DeepFilterNet3 / RNNoise), and feeds output & monitor rings.
struct Processor {
    shared: Arc<Shared>,
    raw_ring: Arc<Ring>,
    raw_scratch: Vec<f32>,
    to_internal: Resampler,
    dc_blocker: DcBlocker,
    pending: Vec<f32>,
    chain: Chain,
    loudness: LoudnessMeter,
    last_settings: ChainSettings,
    seen_version: u64,
    seen_prof_ver: u64,
    seen_vp_ver: u64,
    last_raw_override: bool,
    was_live_muted_for_audition: bool,
    dsp_load_smooth: f32,
    calib_clip_det: ClipDetector,
    calib_trig: CalibVoiceTrigger,
    muted_talk: MutedTalkTracker,
    aec_ref_buf: [f32; BLOCK],
    light_buf: [f32; BLOCK],
    ring: Arc<Ring>,
}

impl Processor {
    fn run_worker(mut self, stop: Arc<AtomicBool>, wake: Arc<sys_win::WinEvent>) {
        let _rt = sys_win::boost_audio_thread_priority();
        sys_win::enable_denormals_ftz_daz();
        loop {
            let mut progressed = false;
            loop {
                let got = self.raw_ring.pop(&mut self.raw_scratch);
                if got == 0 {
                    break;
                }
                progressed = true;
                self.to_internal.process(&self.raw_scratch[..got], &mut self.pending);
                let mut offset = 0;
                while self.pending.len() - offset >= BLOCK {
                    let mut block = [0f32; BLOCK];
                    block.copy_from_slice(&self.pending[offset..offset + BLOCK]);
                    offset += BLOCK;
                    self.process_block(&mut block);
                }
                if offset > 0 {
                    self.pending.drain(..offset);
                }
            }
            if stop.load(Ordering::Acquire) {
                break;
            }
            if !progressed {
                wake.wait_ms(20);
            }
        }
    }

    fn process_block(&mut self, block: &mut [f32; BLOCK]) {
        let t0 = Instant::now();
        // Recorder / Looper hook (operates on DC-blocked 48 kHz mono pre-chain)
        let rec_mode = self.shared.rec_mode();
        let calib_mode = CalibCapMode::from_u8(self.shared.calib_mode.load(Ordering::Acquire));
        // Check raw hardware rail clipping before DC blocking shifts asymmetric rail peaks.
        let calib_clips = if rec_mode != RecMode::Looping
            && calib_mode == CalibCapMode::Voice
            && self.shared.calib_voice_started.load(Ordering::Acquire)
        {
            self.calib_clip_det.feed(block)
        } else {
            if calib_mode != CalibCapMode::Voice {
                self.calib_clip_det.reset();
            }
            0
        };
        if rec_mode != RecMode::Looping {
            // Strip any USB ADC DC offset right away so input meters, Noise-Print learning,
            // pre-spectrum FFT, calibration, and DeepFilterNet3 all receive clean AC audio.
            self.dc_blocker.process_block(block);
        }
        match rec_mode {
            RecMode::Recording => {
                if let Ok(mut buf) = self.shared.rec_buf.try_lock() {
                    let rem = MAX_RECORD_SAMPLES.saturating_sub(buf.len());
                    let take = rem.min(BLOCK);
                    buf.extend_from_slice(&block[..take]);
                    self.shared.rec_len.store(buf.len(), Ordering::Relaxed);
                    if buf.len() >= MAX_RECORD_SAMPLES {
                        self.shared.rec_pos.store(0, Ordering::Relaxed);
                        let _ = self.shared.rec_mode.compare_exchange(
                            RecMode::Recording as u8,
                            RecMode::Looping as u8,
                            Ordering::AcqRel,
                            Ordering::Relaxed,
                        );
                    }
                }
            }
            RecMode::Looping => {
                let mut filled = false;
                if let Ok(buf) = self.shared.rec_buf.try_lock() {
                    if !buf.is_empty() {
                        let (start, end) = self.shared.effective_rec_bounds(buf.len());
                        let mut pos = self.shared.rec_pos.load(Ordering::Relaxed);
                        if pos < start || pos >= end {
                            pos = start;
                        }
                        for x in block.iter_mut() {
                            *x = buf[pos];
                            pos += 1;
                            if pos >= end {
                                pos = start;
                            }
                        }
                        self.shared.rec_pos.store(pos, Ordering::Relaxed);
                        filled = true;
                    }
                }
                if !filled {
                    // Never leak live microphone audio during WAV export lock contention or empty buffer.
                    block.fill(0.0);
                }
            }
            RecMode::Idle => {}
        }

        let sh = &self.shared;
        let is_looping = rec_mode == RecMode::Looping;

        // Capture raw pre-gain room noise (profile_gain_db = 0.0) so SpectralProcessor
        // automatically tracks any future Input Gain changes or Auto-Calibrate adjustments.
        // Skip while Mic-Check Loop is playing so looped audio never poisons live calibration captures.
        if !is_looping && sh.np_learning.load(Ordering::Acquire) {
            if let Ok(mut buf) = sh.np_buf.try_lock() {
                let rem = NOISE_LEARN_SAMPLES.saturating_sub(buf.len());
                let take = rem.min(BLOCK);
                buf.extend_from_slice(&block[..take]);
                sh.np_len.store(buf.len(), Ordering::Relaxed);
                if buf.len() >= NOISE_LEARN_SAMPLES
                    && sh.np_learning.compare_exchange(true, false, Ordering::AcqRel, Ordering::Relaxed).is_ok()
                {
                    sh.np_ready.store(true, Ordering::Release);
                }
            }
        }

        // Capture raw pre-gain 48 kHz DC-blocked speech for 10-second voiceprint enrollment.
        if !is_looping && sh.vp_enrolling.load(Ordering::Acquire) {
            if let Ok(mut buf) = sh.vp_buf.try_lock() {
                let rem = VOICEPRINT_ENROLL_SAMPLES.saturating_sub(buf.len());
                let take = rem.min(BLOCK);
                buf.extend_from_slice(&block[..take]);
                sh.vp_len.store(buf.len(), Ordering::Relaxed);
                if buf.len() >= VOICEPRINT_ENROLL_SAMPLES
                    && sh.vp_enrolling.compare_exchange(true, false, Ordering::AcqRel, Ordering::Relaxed).is_ok()
                {
                    sh.vp_ready.store(true, Ordering::Release);
                }
            }
        }

        let in_peak = block.iter().fold(0f32, |a, x| a.max(x.abs()));
        let in_rms = ac_rms(block);
        sh.input_peak.fetch_max(in_peak);
        sh.input_rms.fetch_max(in_rms);
        sh.pre_tap.push(block);

        // Smart Auto-Calibrate 48 kHz raw pre-gain capture (zero-cost single atomic check when idle)
        if !is_looping {
            if calib_mode != CalibCapMode::Voice && self.calib_trig.in_voice {
                self.calib_trig.reset();
            }
            match calib_mode {
                CalibCapMode::Idle => {}
                CalibCapMode::Quiet => {
                    if let Ok(mut buf) = sh.calib_quiet_buf.try_lock() {
                        let rem = CALIB_QUIET_SAMPLES.saturating_sub(buf.len());
                        let take = rem.min(BLOCK);
                        buf.extend_from_slice(&block[..take]);
                        sh.calib_quiet_len.store(buf.len(), Ordering::Relaxed);
                        if buf.len() >= CALIB_QUIET_SAMPLES
                            && sh
                                .calib_mode
                                .compare_exchange(
                                    CalibCapMode::Quiet as u8,
                                    CalibCapMode::Idle as u8,
                                    Ordering::AcqRel,
                                    Ordering::Relaxed,
                                )
                                .is_ok()
                        {
                            sh.calib_quiet_ready.store(true, Ordering::Release);
                        }
                    }
                }
                CalibCapMode::Voice => {
                    if !self.calib_trig.in_voice {
                        self.calib_trig.reset();
                        self.calib_trig.in_voice = true;
                    }
                    let thresh = sh.calib_voice_thresh_lin.load();
                    let vocal_rms = self.calib_trig.vocal_rms(block);
                    let mut started = sh.calib_voice_started.load(Ordering::Acquire);
                    let above = if started {
                        vocal_rms >= thresh * 0.85
                    } else {
                        vocal_rms >= thresh
                    };
                    if !started {
                        if above {
                            self.calib_trig.streak = self.calib_trig.streak.saturating_add(1);
                            if self.calib_trig.streak >= 3 {
                                // 30 ms of sustained 150–3500 Hz speech: trigger and prepend 200 ms pre-roll
                                // so the very first word's plosive & consonant onset are preserved intact.
                                sh.calib_voice_started.store(true, Ordering::Release);
                                sh.calib_voice_tail.store(18, Ordering::Relaxed);
                                if let Ok(mut buf) = sh.calib_voice_buf.try_lock() {
                                    self.calib_trig.flush_preroll(&mut buf, CALIB_VOICE_MAX_SAMPLES);
                                }
                                started = true;
                            } else {
                                self.calib_trig.push_preroll(block);
                            }
                        } else {
                            self.calib_trig.streak = 0;
                            self.calib_trig.push_preroll(block);
                        }
                    } else if above {
                        sh.calib_voice_tail.store(18, Ordering::Relaxed); // 180 ms syllable tail
                    }
                    if started {
                        if calib_clips > 0 {
                            sh.calib_clipped_samples.fetch_add(calib_clips, Ordering::Relaxed);
                        }
                        if let Ok(mut buf) = sh.calib_voice_buf.try_lock() {
                            let rem = CALIB_VOICE_MAX_SAMPLES.saturating_sub(buf.len());
                            let take = rem.min(BLOCK);
                            buf.extend_from_slice(&block[..take]);
                            let active_now = if above {
                                sh.calib_voice_active.fetch_add(take, Ordering::Relaxed) + take
                            } else {
                                let tail = sh.calib_voice_tail.load(Ordering::Relaxed);
                                if tail > 0 {
                                    sh.calib_voice_tail.store(tail - 1, Ordering::Relaxed);
                                    sh.calib_voice_active.fetch_add(take, Ordering::Relaxed) + take
                                } else {
                                    sh.calib_voice_active.load(Ordering::Relaxed)
                                }
                            };
                            if (active_now >= CALIB_VOICE_TARGET_ACTIVE || buf.len() >= CALIB_VOICE_MAX_SAMPLES)
                                && sh
                                    .calib_mode
                                    .compare_exchange(
                                        CalibCapMode::Voice as u8,
                                        CalibCapMode::Idle as u8,
                                        Ordering::AcqRel,
                                        Ordering::Relaxed,
                                    )
                                    .is_ok()
                            {
                                self.calib_trig.reset();
                                sh.calib_voice_ready.store(true, Ordering::Release);
                            }
                        }
                    }
                }
            }
        }

        let pv = sh.noise_profile_ver.load(Ordering::Acquire);
        if pv != self.seen_prof_ver {
            if let Ok(p) = sh.noise_profile.try_lock() {
                match p.as_ref() {
                    Some((prof, ref_gain)) => self.chain.set_noise_profile(Some(prof.as_slice()), *ref_gain),
                    None => self.chain.set_noise_profile(None, None),
                }
                self.seen_prof_ver = pv;
            }
        }

        let vv = sh.voiceprint_ver.load(Ordering::Acquire);
        if vv != self.seen_vp_ver {
            if let Ok(vp) = sh.voiceprint_profile.try_lock() {
                self.chain.set_voiceprint_profile(vp.clone());
                self.seen_vp_ver = vv;
            }
        }

        let v = sh.version.load(Ordering::Acquire);
        let raw_override = rec_mode == RecMode::Looping && sh.rec_raw.load(Ordering::Acquire);
        if v != self.seen_version || raw_override != self.last_raw_override {
            if v != self.seen_version {
                if let Ok(s) = sh.settings.try_lock() {
                    self.last_settings = *s;
                    self.seen_version = v;
                }
            }
            let mut eff = self.last_settings;
            if raw_override {
                eff.bypass = true;
            }
            self.chain.update(eff);
            self.last_raw_override = raw_override;
        }

        let aec_active = sh.aec_active.load(Ordering::Acquire);
        let aec_ref_opt = if aec_active && !is_looping {
            let avail = sh.aec_ref_ring.len();
            if avail > BLOCK * 5 {
                sh.aec_ref_ring.skip(avail - BLOCK * 2);
            }
            if sh.aec_ref_ring.len() >= BLOCK {
                let got = sh.aec_ref_ring.pop(&mut self.aec_ref_buf);
                if got < BLOCK {
                    self.aec_ref_buf[got..].fill(0.0);
                }
            } else {
                self.aec_ref_buf.fill(0.0);
            }
            Some(&self.aec_ref_buf)
        } else {
            if sh.aec_ref_ring.len() > 0 {
                sh.aec_ref_ring.clear();
            }
            None
        };

        let sec_active = sh.secondary_active.load(Ordering::Acquire);
        let sec_light = sec_active && sh.secondary_tap_light.load(Ordering::Acquire);
        let light_tap_opt = if sec_light { Some(&mut self.light_buf) } else { None };
        let m = match aec_ref_opt {
            Some(aec_ref) => self.chain.process_full(block, Some(aec_ref), light_tap_opt),
            None => self.chain.process_with_tap(block, light_tap_opt),
        };
        if is_looping {
            sh.muted_vad.store(0.0);
        } else {
            sh.muted_vad.store(m.muted_vad);
            if self.muted_talk.update(self.last_settings.muted, m.muted_vad) {
                sh.muted_talk_alert.store(true, Ordering::Release);
            }
        }

        self.loudness.process(block);
        sh.lufs_momentary.store(self.loudness.momentary);
        sh.lufs_short_term.store(self.loudness.short_term);

        sh.post_tap.push(block);
        let out_peak = block.iter().fold(0f32, |a, x| a.max(x.abs()));
        let out_rms = (block.iter().map(|x| x * x).sum::<f32>() / BLOCK as f32).sqrt();
        sh.output_peak.fetch_max(out_peak);
        sh.output_rms.fetch_max(out_rms);
        sh.vad.fetch_max(m.vad);
        sh.declick_red.fetch_max(-m.declick_db);
        sh.deharsh_red.fetch_max(m.deharsh_db);
        sh.deplosive_red.fetch_max(-m.deplosive_db);
        sh.expander_red.fetch_max(-m.expander_db);
        sh.expander_in.fetch_max(db_to_lin(m.expander_in_db));
        sh.deesser_red.fetch_max(-m.deesser_db);
        sh.debreath_red.fetch_max(-m.debreath_db);
        for i in 0..EQ_BANDS {
            sh.eq_dyn_db[i].store(m.eq_dyn_db[i]);
        }
        sh.compressor_red.fetch_max(-m.compressor_db);
        sh.compressor_in.fetch_max(db_to_lin(m.compressor_in_db));
        sh.leveler_db.store(m.leveler_db);
        sh.upward_boost.fetch_max(m.upward_boost_db);
        for i in 0..3 {
            sh.mb_gr[i].fetch_max(m.mb_gr_db[i]);
        }
        sh.soft_clip_red.fetch_max(m.soft_clip_db);
        sh.limiter_red.fetch_max(-m.limiter_db);
        sh.bypass_match_db.store(m.bypass_match_db);
        sh.aec_erle_db.store(m.aec_erle_db);
        sh.voiceprint_match.store(m.voiceprint_match);
        sh.voiceprint_red_db.store(m.voiceprint_red_db);

        // Push 48 kHz processed audio to optional monitor ring, main output ring, and optional secondary ring.
        // When headphone Monitor is active during Mic-Check Loop, De-Esser Audition, or EQ Solo,
        // smoothly mute main & secondary live outputs so diagnostic feeds stay private to Monitor.
        let monitor_on = sh.monitor_active.load(Ordering::Acquire);
        if monitor_on {
            sh.monitor_ring.push(block);
        }
        let mute_live = monitor_on && is_auditioning(rec_mode, &self.last_settings);
        let prev_mute_live = self.was_live_muted_for_audition;
        self.was_live_muted_for_audition = mute_live;

        if mute_live && prev_mute_live {
            let silence = [0.0f32; BLOCK];
            if sec_active {
                sh.secondary_ring.push(&silence);
            }
            self.ring.push(&silence);
        } else if mute_live != prev_mute_live {
            let inv = 1.0 / BLOCK as f32;
            let mut main_fade = *block;
            for (i, x) in main_fade.iter_mut().enumerate() {
                let t = i as f32 * inv;
                let g = if mute_live { 1.0 - t } else { t };
                *x *= g;
            }
            if sec_active {
                if sec_light {
                    let mut light_fade = self.light_buf;
                    for (i, x) in light_fade.iter_mut().enumerate() {
                        let t = i as f32 * inv;
                        let g = if mute_live { 1.0 - t } else { t };
                        *x *= g;
                    }
                    sh.secondary_ring.push(&light_fade);
                } else {
                    sh.secondary_ring.push(&main_fade);
                }
            }
            self.ring.push(&main_fade);
        } else {
            if sec_active {
                if sec_light {
                    sh.secondary_ring.push(&self.light_buf);
                } else {
                    sh.secondary_ring.push(block);
                }
            }
            self.ring.push(block);
        }

        // Track DSP CPU load as % of the 10 ms (10_000 µs) real-time block budget
        let load = t0.elapsed().as_secs_f32() * 100.0 * 100.0; // elapsed_s / 0.01s * 100%
        self.dsp_load_smooth = self.dsp_load_smooth * 0.9 + load * 0.1;
        sh.dsp_load_pct.store(self.dsp_load_smooth);
    }
}

/// Main output callback: reads 48 kHz mono from `ring` and uses a drift-compensating
/// windowed-sinc resampler so clock mismatch between input & output devices stays click-free.
struct Player {
    shared: Arc<Shared>,
    ring: Arc<Ring>,
    channels: usize,
    out_rate: u32,
    to_output: Resampler,
    primed: bool,
    raw_scratch: Vec<f32>,
    resampled: Vec<f32>,
    err_smooth: f32,
    err_int: f32,
    rt_guard: Option<sys_win::AudioThreadGuard>,
    last_sample: f32,
    fade_in_rem: usize,
}

impl Player {
    fn fill<T>(&mut self, data: &mut [T])
    where
        T: SizedSample + FromSample<f32>,
    {
        if self.rt_guard.is_none() {
            self.rt_guard = Some(sys_win::boost_audio_thread_priority());
            sys_win::enable_denormals_ftz_daz();
        }
        let ch = self.channels.max(1);
        let frames = data.len() / ch;
        if frames > 0 {
            self.shared.out_callback_ms.store(frames as f32 * 1000.0 / self.out_rate as f32);
        }
        let target_48k = ((self.shared.buffer_ms.load().clamp(5.0, 500.0) / 1000.0) * INTERNAL_RATE as f32).round() as usize;
        let target_eff = target_48k.max(BLOCK);
        let need_48k = ((frames as f64 * INTERNAL_RATE as f64 / self.out_rate as f64).ceil() as usize) + 16;

        let avail = self.ring.len();
        // Emergency cap only for catastrophic OS stalls (>350 ms backup); normal drift is handled smoothly below.
        let emergency_cap = (target_eff + need_48k + (INTERNAL_RATE as usize / 3))
            .max(target_eff * 4)
            .min(self.ring.cap().saturating_sub(BLOCK * 4));
        if avail > emergency_cap {
            self.ring.skip(avail.saturating_sub(target_eff + need_48k));
            self.err_smooth = 0.0;
            self.err_int = 0.0;
        }
        if !self.primed && self.ring.len() >= target_eff + need_48k {
            self.primed = true;
            self.err_smooth = 0.0;
            self.err_int = 0.0;
        }

        // Gentle PI drift-compensation controller: nudges resample ratio by tiny amounts (±0.4% max)
        // so post-callback buffer cushion hovers smoothly around `target_eff` (pre-pop target = target_eff + need_48k).
        if self.primed {
            let fill_48k = (self.ring.len() + self.to_output.pending()) as f32
                + (self.resampled.len() as f32 * INTERNAL_RATE as f32 / self.out_rate as f32);
            let err_ms = (fill_48k - (target_eff + need_48k) as f32) * 1000.0 / INTERNAL_RATE as f32;
            self.err_smooth = self.err_smooth * 0.96 + err_ms * 0.04;
            self.err_int = (self.err_int + self.err_smooth * 0.000_012).clamp(-0.003, 0.003);
            let adj = 1.0 + (self.err_smooth as f64 * 0.000_18).clamp(-0.004, 0.004) + self.err_int as f64;
            self.to_output.set_ratio_adjust(adj);
            self.shared.drift_ppm.store(((adj - 1.0) * 1_000_000.0) as f32);
        }

        while self.primed && self.resampled.len() < frames {
            // Pull only what is needed to complete this callback (avoids burst-draining the ring)
            let missing_out = frames - self.resampled.len();
            let want_48k = (((missing_out as f64 * INTERNAL_RATE as f64 / self.out_rate as f64).ceil() as usize) + 8)
                .clamp(16, 4096);
            self.raw_scratch.resize(want_48k, 0.0);
            let got = self.ring.pop(&mut self.raw_scratch);
            if got == 0 {
                self.primed = false;
                self.shared.underruns.fetch_add(1, Ordering::Relaxed);
                break;
            }
            self.to_output.process(&self.raw_scratch[..got], &mut self.resampled);
        }

        let fade_len = ((self.out_rate as usize * 3) / 1000).max(16);
        let avail_out = self.resampled.len().min(frames);
        for (i, frame) in data.chunks_mut(ch).enumerate() {
            let v = if i < avail_out {
                let raw = self.resampled[i];
                let mut s = if raw.is_finite() { raw.clamp(-1.0, 1.0) } else { 0.0 };
                if self.fade_in_rem > 0 {
                    s *= 1.0 - (self.fade_in_rem as f32 / fade_len as f32);
                    self.fade_in_rem -= 1;
                }
                self.last_sample = s;
                s
            } else {
                self.last_sample *= 0.90;
                if self.last_sample.abs() < 1e-5 {
                    self.last_sample = 0.0;
                }
                self.last_sample
            };
            frame.fill(T::from_sample(v));
        }
        if avail_out < frames {
            self.fade_in_rem = fade_len;
        }
        self.resampled.drain(..avail_out);
        let buffered_48k = self.ring.len() as f32
            + self.to_output.pending() as f32
            + (self.resampled.len() as f32 * INTERNAL_RATE as f32 / self.out_rate as f32);
        self.shared.buffered_ms.store(buffered_48k * 1000.0 / INTERNAL_RATE as f32);
    }
}

/// Secondary headphone monitor callback: reads 48 kHz mono from `monitor_ring`,
/// applies drift-compensating windowed-sinc resampling, and smooth monitor volume.
struct MonitorPlayer {
    shared: Arc<Shared>,
    ring: Arc<Ring>,
    channels: usize,
    out_rate: u32,
    to_output: Resampler,
    primed: bool,
    raw_scratch: Vec<f32>,
    resampled: Vec<f32>,
    last_gain: f32,
    err_smooth: f32,
    err_int: f32,
    rt_guard: Option<sys_win::AudioThreadGuard>,
    last_sample: f32,
    fade_in_rem: usize,
}

impl MonitorPlayer {
    fn fill<T>(&mut self, data: &mut [T])
    where
        T: SizedSample + FromSample<f32>,
    {
        if self.rt_guard.is_none() {
            self.rt_guard = Some(sys_win::boost_audio_thread_priority());
            sys_win::enable_denormals_ftz_daz();
        }
        let ch = self.channels.max(1);
        let frames = data.len() / ch;
        let target_48k = ((self.shared.buffer_ms.load().clamp(5.0, 500.0) / 1000.0) * INTERNAL_RATE as f32).round() as usize;
        let target_eff = target_48k.max(BLOCK);
        let need_48k = ((frames as f64 * INTERNAL_RATE as f64 / self.out_rate as f64).ceil() as usize) + 16;

        let avail = self.ring.len();
        let emergency_cap = (target_eff + need_48k + (INTERNAL_RATE as usize / 3))
            .max(target_eff * 4)
            .min(self.ring.cap().saturating_sub(BLOCK * 4));
        if avail > emergency_cap {
            self.ring.skip(avail.saturating_sub(target_eff + need_48k));
            self.err_smooth = 0.0;
            self.err_int = 0.0;
        }
        if !self.primed && self.ring.len() >= target_eff + need_48k {
            self.primed = true;
            self.err_smooth = 0.0;
            self.err_int = 0.0;
        }

        if self.primed {
            let fill_48k = (self.ring.len() + self.to_output.pending()) as f32
                + (self.resampled.len() as f32 * INTERNAL_RATE as f32 / self.out_rate as f32);
            let err_ms = (fill_48k - (target_eff + need_48k) as f32) * 1000.0 / INTERNAL_RATE as f32;
            self.err_smooth = self.err_smooth * 0.96 + err_ms * 0.04;
            self.err_int = (self.err_int + self.err_smooth * 0.000_012).clamp(-0.003, 0.003);
            let adj = 1.0 + (self.err_smooth as f64 * 0.000_18).clamp(-0.004, 0.004) + self.err_int as f64;
            self.to_output.set_ratio_adjust(adj);
        }

        while self.primed && self.resampled.len() < frames {
            let missing_out = frames - self.resampled.len();
            let want_48k = (((missing_out as f64 * INTERNAL_RATE as f64 / self.out_rate as f64).ceil() as usize) + 8)
                .clamp(16, 4096);
            self.raw_scratch.resize(want_48k, 0.0);
            let got = self.ring.pop(&mut self.raw_scratch);
            if got == 0 {
                self.primed = false;
                break;
            }
            self.to_output.process(&self.raw_scratch[..got], &mut self.resampled);
        }

        let g0 = self.last_gain;
        let g1 = self.shared.monitor_gain.load();
        self.last_gain = g1;
        let inv = 1.0 / frames.max(1) as f32;

        let fade_len = ((self.out_rate as usize * 3) / 1000).max(16);
        let avail_out = self.resampled.len().min(frames);
        for (i, frame) in data.chunks_mut(ch).enumerate() {
            let g = g0 + (g1 - g0) * (i as f32 * inv);
            let v = if i < avail_out {
                let raw = self.resampled[i] * g;
                let mut s = if raw.is_finite() { raw.clamp(-1.0, 1.0) } else { 0.0 };
                if self.fade_in_rem > 0 {
                    s *= 1.0 - (self.fade_in_rem as f32 / fade_len as f32);
                    self.fade_in_rem -= 1;
                }
                self.last_sample = s;
                s
            } else {
                self.last_sample *= 0.90;
                if self.last_sample.abs() < 1e-5 {
                    self.last_sample = 0.0;
                }
                self.last_sample
            };
            frame.fill(T::from_sample(v));
        }
        if avail_out < frames {
            self.fade_in_rem = fade_len;
        }
        self.resampled.drain(..avail_out);
    }
}

/// Secondary dual-output callback: reads 48 kHz mono from `secondary_ring` with independent
/// PI drift-compensated resampling (does not overwrite main output latency/drift telemetry).
struct SecondaryPlayer {
    shared: Arc<Shared>,
    ring: Arc<Ring>,
    channels: usize,
    out_rate: u32,
    to_output: Resampler,
    primed: bool,
    raw_scratch: Vec<f32>,
    resampled: Vec<f32>,
    err_smooth: f32,
    err_int: f32,
    rt_guard: Option<sys_win::AudioThreadGuard>,
    last_sample: f32,
    fade_in_rem: usize,
}

impl SecondaryPlayer {
    fn fill<T>(&mut self, data: &mut [T])
    where
        T: SizedSample + FromSample<f32>,
    {
        if self.rt_guard.is_none() {
            self.rt_guard = Some(sys_win::boost_audio_thread_priority());
            sys_win::enable_denormals_ftz_daz();
        }
        let ch = self.channels.max(1);
        let frames = data.len() / ch;
        let target_48k = ((self.shared.buffer_ms.load().clamp(5.0, 500.0) / 1000.0) * INTERNAL_RATE as f32).round() as usize;
        let target_eff = target_48k.max(BLOCK);
        let need_48k = ((frames as f64 * INTERNAL_RATE as f64 / self.out_rate as f64).ceil() as usize) + 16;

        let avail = self.ring.len();
        let emergency_cap = (target_eff + need_48k + (INTERNAL_RATE as usize / 3))
            .max(target_eff * 4)
            .min(self.ring.cap().saturating_sub(BLOCK * 4));
        if avail > emergency_cap {
            self.ring.skip(avail.saturating_sub(target_eff + need_48k));
            self.err_smooth = 0.0;
            self.err_int = 0.0;
        }
        if !self.primed && self.ring.len() >= target_eff + need_48k {
            self.primed = true;
            self.err_smooth = 0.0;
            self.err_int = 0.0;
        }

        if self.primed {
            let fill_48k = (self.ring.len() + self.to_output.pending()) as f32
                + (self.resampled.len() as f32 * INTERNAL_RATE as f32 / self.out_rate as f32);
            let err_ms = (fill_48k - (target_eff + need_48k) as f32) * 1000.0 / INTERNAL_RATE as f32;
            self.err_smooth = self.err_smooth * 0.96 + err_ms * 0.04;
            self.err_int = (self.err_int + self.err_smooth * 0.000_012).clamp(-0.003, 0.003);
            let adj = 1.0 + (self.err_smooth as f64 * 0.000_18).clamp(-0.004, 0.004) + self.err_int as f64;
            self.to_output.set_ratio_adjust(adj);
        }

        while self.primed && self.resampled.len() < frames {
            let missing_out = frames - self.resampled.len();
            let want_48k = (((missing_out as f64 * INTERNAL_RATE as f64 / self.out_rate as f64).ceil() as usize) + 8)
                .clamp(16, 4096);
            self.raw_scratch.resize(want_48k, 0.0);
            let got = self.ring.pop(&mut self.raw_scratch);
            if got == 0 {
                self.primed = false;
                break;
            }
            self.to_output.process(&self.raw_scratch[..got], &mut self.resampled);
        }

        let fade_len = ((self.out_rate as usize * 3) / 1000).max(16);
        let avail_out = self.resampled.len().min(frames);
        for (i, frame) in data.chunks_mut(ch).enumerate() {
            let v = if i < avail_out {
                let raw = self.resampled[i];
                let mut s = if raw.is_finite() { raw.clamp(-1.0, 1.0) } else { 0.0 };
                if self.fade_in_rem > 0 {
                    s *= 1.0 - (self.fade_in_rem as f32 / fade_len as f32);
                    self.fade_in_rem -= 1;
                }
                self.last_sample = s;
                s
            } else {
                self.last_sample *= 0.90;
                if self.last_sample.abs() < 1e-5 {
                    self.last_sample = 0.0;
                }
                self.last_sample
            };
            frame.fill(T::from_sample(v));
        }
        if avail_out < frames {
            self.fade_in_rem = fade_len;
        }
        self.resampled.drain(..avail_out);
    }
}

#[derive(Clone, Copy)]
enum StreamRole {
    Main,
    Monitor,
    Secondary,
}

fn handle_stream_err(sh: &Shared, label: &str, e: cpal::Error, role: StreamRole) {
    match e.kind() {
        cpal::ErrorKind::Xrun => {
            // Non-fatal single-packet glitch (e.g. during window drag or CPU spike); stream keeps running.
            sh.underruns.fetch_add(1, Ordering::Relaxed);
        }
        cpal::ErrorKind::DeviceChanged | cpal::ErrorKind::RealtimeDenied => {
            // Stream remains active per cpal docs; no rebuild needed.
        }
        _ => {
            let msg = format!("{label} stream error: {e}");
            match role {
                StreamRole::Main => sh.report_error(msg),
                StreamRole::Monitor => sh.report_monitor_error(msg),
                StreamRole::Secondary => sh.report_secondary_error(msg),
            }
        }
    }
}

fn build_input<T>(device: &cpal::Device, config: cpal::StreamConfig, mut p: CaptureIngest) -> Result<cpal::Stream, cpal::Error>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let sh = p.shared.clone();
    device.build_input_stream(
        config,
        move |data: &[T], _: &cpal::InputCallbackInfo| p.handle(data),
        move |e| handle_stream_err(&sh, "Input", e, StreamRole::Main),
        None,
    )
}

fn build_output<T>(device: &cpal::Device, config: cpal::StreamConfig, mut p: Player) -> Result<cpal::Stream, cpal::Error>
where
    T: SizedSample + FromSample<f32>,
{
    let sh = p.shared.clone();
    device.build_output_stream(
        config,
        move |data: &mut [T], _: &cpal::OutputCallbackInfo| p.fill(data),
        move |e| handle_stream_err(&sh, "Output", e, StreamRole::Main),
        None,
    )
}

fn build_monitor<T>(device: &cpal::Device, config: cpal::StreamConfig, mut p: MonitorPlayer) -> Result<cpal::Stream, cpal::Error>
where
    T: SizedSample + FromSample<f32>,
{
    let sh = p.shared.clone();
    device.build_output_stream(
        config,
        move |data: &mut [T], _: &cpal::OutputCallbackInfo| p.fill(data),
        move |e| handle_stream_err(&sh, "Monitor", e, StreamRole::Monitor),
        None,
    )
}

fn build_secondary<T>(device: &cpal::Device, config: cpal::StreamConfig, mut p: SecondaryPlayer) -> Result<cpal::Stream, cpal::Error>
where
    T: SizedSample + FromSample<f32>,
{
    let sh = p.shared.clone();
    device.build_output_stream(
        config,
        move |data: &mut [T], _: &cpal::OutputCallbackInfo| p.fill(data),
        move |e| handle_stream_err(&sh, "Secondary output", e, StreamRole::Secondary),
        None,
    )
}

pub fn start(shared: Arc<Shared>, cfg: &AppConfig) -> Result<Engine, String> {
    // reset run-time status
    *shared.error.lock().unwrap_or_else(|e| e.into_inner()) = None;
    shared.failed.store(false, Ordering::Release);
    shared.underruns.store(0, Ordering::Relaxed);
    shared.in_frames_total.store(0, Ordering::Relaxed);
    shared.muted_vad.store(0.0);
    shared.muted_talk_alert.store(false, Ordering::Release);
    shared.monitor_active.store(false, Ordering::Release);
    shared.monitor_failed.store(false, Ordering::Release);
    *shared.monitor_error.lock().unwrap_or_else(|e| e.into_inner()) = None;
    shared.monitor_ring.clear();
    shared.secondary_active.store(false, Ordering::Release);
    shared.secondary_failed.store(false, Ordering::Release);
    *shared.secondary_error.lock().unwrap_or_else(|e| e.into_inner()) = None;
    shared.aec_failed.store(false, Ordering::Release);
    *shared.aec_error.lock().unwrap_or_else(|e| e.into_inner()) = None;
    shared
        .secondary_tap_light
        .store(cfg.secondary_output_tap == SecondaryTap::LightDenoised, Ordering::Release);
    shared.secondary_ring.clear();
    shared.secondary_failed.store(false, Ordering::Release);
    *shared.secondary_error.lock().unwrap_or_else(|e| e.into_inner()) = None;
    shared.aec_active.store(false, Ordering::Release);
    shared.aec_ref_ring.clear();
    shared.aec_erle_db.store(0.0);
    shared.aec_failed.store(false, Ordering::Release);
    *shared.aec_error.lock().unwrap_or_else(|e| e.into_inner()) = None;

    let host = cpal::default_host();
    let has_failover = cfg.failover_input_device.is_some()
        || cfg
            .failover_input_device_name
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
    let mut using_failover_input = false;
    let (in_dev, in_cfg) = match find_device_resilient(
        &host,
        cfg.input_device.as_deref(),
        cfg.input_device_name.as_deref(),
        true,
    )
    .and_then(|d| d.default_input_config().map(|c| (d, c)).map_err(|e| format!("Input device: {e}")))
    {
        Ok(pair) => pair,
        Err(primary_err) => {
            if has_failover {
                match find_device_resilient(
                    &host,
                    cfg.failover_input_device.as_deref(),
                    cfg.failover_input_device_name.as_deref(),
                    true,
                )
                .and_then(|d| {
                    d.default_input_config()
                        .map(|c| (d, c))
                        .map_err(|e| format!("Failover input device: {e}"))
                }) {
                    Ok(pair) => {
                        using_failover_input = true;
                        pair
                    }
                    Err(fail_err) => {
                        return Err(format!("{primary_err}; failover also failed: {fail_err}"));
                    }
                }
            } else {
                return Err(primary_err);
            }
        }
    };

    let out_dev = find_device_resilient(
        &host,
        cfg.output_device.as_deref(),
        cfg.output_device_name.as_deref(),
        false,
    )?;
    let active_input_id = in_dev.id().map(|id| id.to_string()).unwrap_or_default();
    let active_output_id = out_dev.id().map(|id| id.to_string()).unwrap_or_default();
    let name = |d: &cpal::Device| d.description().map(|x| x.name().to_string()).unwrap_or_default();
    let in_name = name(&in_dev);
    let out_name = name(&out_dev);
    if using_failover_input && is_feedback_loop_pair(&in_name, &out_name) {
        return Err(format!(
            "Blocked feedback loop: failover input \"{in_name}\" loops back into output \"{out_name}\"."
        ));
    }

    let out_cfg = out_dev.default_output_config().map_err(|e| format!("Output device: {e}"))?;
    let in_rate = in_cfg.sample_rate();
    let out_rate = out_cfg.sample_rate();
    let in_ch = in_cfg.channels() as usize;
    let out_ch = out_cfg.channels() as usize;

    shared.input_clipped.store(false, Ordering::Release);
    shared.input_clip_events.store(0, Ordering::Relaxed);
    shared.input_clip_rms.store(0.0);
    for d in &shared.eq_dyn_db {
        d.store(0.0);
    }
    shared.leveler_db.store(0.0);
    shared.voiceprint_match.store(0.0);
    shared.voiceprint_red_db.store(0.0);
    shared.dsp_load_pct.store(0.0);
    shared.drift_ppm.store(0.0);
    shared.lufs_momentary.store(-70.0);
    shared.lufs_short_term.store(-70.0);

    let raw_ring = Arc::new(Ring::new((in_rate as usize).max(48_000)));
    let ring = Arc::new(Ring::new(INTERNAL_RATE as usize * 2));
    let dsp_wake = Arc::new(sys_win::WinEvent::new().ok_or_else(|| "Could not create DSP wakeup event".to_string())?);
    let dsp_stop = Arc::new(AtomicBool::new(false));
    let init_ver = shared.version.load(Ordering::Acquire);
    let chain_settings = *shared.settings.lock().unwrap_or_else(|e| e.into_inner());
    let mut chain = Chain::new(chain_settings);
    let prof_ver = shared.noise_profile_ver.load(Ordering::Acquire);
    if let Ok(p) = shared.noise_profile.lock() {
        if let Some((ref prof, ref_gain)) = *p {
            chain.set_noise_profile(Some(prof.as_slice()), ref_gain);
        }
    }
    let vp_ver = shared.voiceprint_ver.load(Ordering::Acquire);
    let seeded_vp = if vp_ver > 0 {
        shared.voiceprint_profile.lock().ok().and_then(|g| g.clone())
    } else {
        shared
            .voiceprint_profile
            .lock()
            .ok()
            .and_then(|g| g.clone())
            .or_else(|| cfg.voiceprint_profile.clone())
    };
    chain.set_voiceprint_profile(seeded_vp);

    let pick_ch = cfg.input_channel.map(|c| c as usize);
    let native_in = if (cfg.raw_capture || cfg.low_latency_shared) && !active_input_id.is_empty() {
        let sh_in = shared.clone();
        let sh_err = shared.clone();
        let raw_ring_in = raw_ring.clone();
        let dsp_wake_in = dsp_wake.clone();
        sys_win::WasapiInputStream::start(
            &active_input_id,
            cfg.raw_capture,
            cfg.low_latency_shared,
            move |info| {
                let mut ingest = CaptureIngest {
                    shared: sh_in,
                    in_rate: info.sample_rate as f32,
                    channels: info.channels,
                    pick_channel: pick_ch.filter(|c| *c < info.channels),
                    mono: Vec::with_capacity(16_384),
                    clip_peaks: Vec::with_capacity(16_384),
                    clip_det: ClipDetector::default(),
                    raw_ring: raw_ring_in,
                    dsp_wake: dsp_wake_in,
                    rt_guard: None,
                };
                Box::new(move |samples: &[f32]| ingest.handle(samples))
            },
            move |msg| sh_err.report_error(format!("Input stream error: {msg}")),
        )
        .ok()
    } else {
        None
    };

    let (input, actual_in_rate, actual_in_ch, input_raw_active, input_low_latency_active, input_period_frames) =
        if let Some(s) = native_in {
            let info = s.info;
            (
                InputStream::Native(s),
                info.sample_rate,
                info.channels,
                info.raw_active,
                info.low_latency_active,
                info.period_frames,
            )
        } else {
            let ingest = CaptureIngest {
                shared: shared.clone(),
                in_rate: in_rate as f32,
                channels: in_ch,
                pick_channel: pick_ch.filter(|c| *c < in_ch),
                mono: Vec::with_capacity(16_384),
                clip_peaks: Vec::with_capacity(16_384),
                clip_det: ClipDetector::default(),
                raw_ring: raw_ring.clone(),
                dsp_wake: dsp_wake.clone(),
                rt_guard: None,
            };
            let ic = in_cfg.config();
            let s = match in_cfg.sample_format() {
                SampleFormat::F32 => build_input::<f32>(&in_dev, ic, ingest),
                SampleFormat::I16 => build_input::<i16>(&in_dev, ic, ingest),
                SampleFormat::I32 => build_input::<i32>(&in_dev, ic, ingest),
                SampleFormat::U16 => build_input::<u16>(&in_dev, ic, ingest),
                SampleFormat::U8 => build_input::<u8>(&in_dev, ic, ingest),
                SampleFormat::F64 => build_input::<f64>(&in_dev, ic, ingest),
                f => return Err(format!("Unsupported input sample format {f}")),
            }
            .map_err(|e| format!("Could not open input: {e}"))?;
            (InputStream::Shared(s), in_rate, in_ch, false, false, 0)
        };

    let processor = Processor {
        shared: shared.clone(),
        raw_ring: raw_ring.clone(),
        raw_scratch: vec![0.0; 4096],
        to_internal: Resampler::new(actual_in_rate, INTERNAL_RATE),
        dc_blocker: DcBlocker::default(),
        pending: Vec::with_capacity(32_768),
        chain,
        loudness: LoudnessMeter::default(),
        last_settings: chain_settings,
        seen_version: init_ver,
        seen_prof_ver: prof_ver,
        seen_vp_ver: vp_ver,
        last_raw_override: false,
        was_live_muted_for_audition: false,
        dsp_load_smooth: 0.0,
        calib_clip_det: ClipDetector::default(),
        calib_trig: CalibVoiceTrigger::default(),
        muted_talk: MutedTalkTracker::default(),
        aec_ref_buf: [0.0; BLOCK],
        light_buf: [0.0; BLOCK],
        ring: ring.clone(),
    };
    let make_player = |shared: Arc<Shared>, ring: Arc<Ring>, sr: u32, ch: usize| Player {
        shared,
        ring,
        channels: ch,
        out_rate: sr,
        to_output: Resampler::new_adaptive(INTERNAL_RATE, sr),
        primed: false,
        raw_scratch: Vec::with_capacity(8192),
        resampled: Vec::with_capacity(16_384),
        err_smooth: 0.0,
        err_int: 0.0,
        rt_guard: None,
        last_sample: 0.0,
        fade_in_rem: 0,
    };

    let is_vc = is_virtual_cable_output(&out_name);
    let ducking_disabled = sys_win::get_windows_ducking_disabled();

    let try_wasapi = |mode: sys_win::WasapiRenderMode| -> Result<sys_win::WasapiOutputStream, String> {
        let sh_p = shared.clone();
        let ring_p = ring.clone();
        let sh_e = shared.clone();
        sys_win::WasapiOutputStream::start_with_opts(
            &active_output_id,
            out_rate,
            mode,
            cfg.low_latency_shared,
            move |sr, ch| {
                let mut p = make_player(sh_p, ring_p, sr, ch);
                Box::new(move |buf: &mut [f32]| p.fill(buf))
            },
            move |msg| sh_e.report_error(format!("Output stream error: {msg}")),
        )
    };

    let mut wasapi_out: Option<sys_win::WasapiOutputStream> = None;
    let mut output_isolation_note: Option<String> = None;

    match cfg.screen_share_isolation {
        ScreenShareIsolation::Off => {}
        ScreenShareIsolation::Auto => {
            if ducking_disabled {
                match try_wasapi(sys_win::WasapiRenderMode::SharedCommunications) {
                    Ok(s) => wasapi_out = Some(s),
                    Err(e1) => {
                        if is_vc {
                            match try_wasapi(sys_win::WasapiRenderMode::Exclusive) {
                                Ok(s) => wasapi_out = Some(s),
                                Err(e2) => {
                                    output_isolation_note =
                                        Some(format!("Screen-share isolation fell back to standard mode ({e1}; {e2})"));
                                }
                            }
                        } else {
                            output_isolation_note = Some(format!("Screen-share isolation unavailable ({e1})"));
                        }
                    }
                }
            } else if is_vc {
                match try_wasapi(sys_win::WasapiRenderMode::Exclusive) {
                    Ok(s) => wasapi_out = Some(s),
                    Err(e) => {
                        output_isolation_note = Some(format!(
                            "{e}. Set Windows Sound Panel → Communications → \"Do nothing\" for OBS-safe Shared Isolated mode, or enable Exclusive Mode on VB-Cable."
                        ));
                    }
                }
            }
        }
        ScreenShareIsolation::SharedCommunications => match try_wasapi(sys_win::WasapiRenderMode::SharedCommunications) {
            Ok(s) => wasapi_out = Some(s),
            Err(e) => output_isolation_note = Some(e),
        },
        ScreenShareIsolation::Exclusive => {
            if is_vc {
                match try_wasapi(sys_win::WasapiRenderMode::Exclusive) {
                    Ok(s) => wasapi_out = Some(s),
                    Err(e) => output_isolation_note = Some(e),
                }
            } else {
                output_isolation_note = Some(
                    "Exclusive Mode is limited to Virtual Cable outputs so your desktop speakers and games aren't muted."
                        .into(),
                );
            }
        }
    }

    if wasapi_out.is_none() && cfg.low_latency_shared && !active_output_id.is_empty() {
        let sh_p = shared.clone();
        let ring_p = ring.clone();
        let sh_e = shared.clone();
        if let Ok(s) = sys_win::WasapiOutputStream::start_shared_normal(
            &active_output_id,
            out_rate,
            true,
            move |sr, ch| {
                let mut p = make_player(sh_p, ring_p, sr, ch);
                Box::new(move |buf: &mut [f32]| p.fill(buf))
            },
            move |msg| sh_e.report_error(format!("Output stream error: {msg}")),
        ) {
            wasapi_out = Some(s);
        }
    }

    let (output, output_isolation, actual_out_rate, actual_out_ch, output_low_latency_active, output_period_frames) =
        if let Some(s) = wasapi_out {
            let iso = if s.shared_normal {
                ActiveIsolation::None
            } else {
                match s.mode {
                    sys_win::WasapiRenderMode::SharedCommunications => ActiveIsolation::SharedCommunications,
                    sys_win::WasapiRenderMode::Exclusive => ActiveIsolation::Exclusive,
                }
            };
            let sr = s.format.sample_rate;
            let ch = s.format.channels;
            let ll = s.format.low_latency_active;
            let pf = s.format.period_frames;
            (OutputStream::Wasapi(s), iso, sr, ch, ll, pf)
        } else {
            let player = make_player(shared.clone(), ring, out_rate, out_ch);
            let oc = out_cfg.config();
            let s = match out_cfg.sample_format() {
                SampleFormat::F32 => build_output::<f32>(&out_dev, oc, player),
                SampleFormat::I16 => build_output::<i16>(&out_dev, oc, player),
                SampleFormat::I32 => build_output::<i32>(&out_dev, oc, player),
                SampleFormat::U16 => build_output::<u16>(&out_dev, oc, player),
                SampleFormat::U8 => build_output::<u8>(&out_dev, oc, player),
                SampleFormat::F64 => build_output::<f64>(&out_dev, oc, player),
                f => return Err(format!("Unsupported output sample format {f}")),
            }
            .map_err(|e| format!("Could not open output: {e}"))?;
            (OutputStream::Shared(s), ActiveIsolation::None, out_rate, out_ch, false, 0)
        };

    // Discard any packets buffered by WasapiInputStream while outputs were opening so startup latency stays minimal.
    raw_ring.clear();
    let stop_flag = dsp_stop.clone();
    let wake_flag = dsp_wake.clone();
    let dsp_thread = std::thread::Builder::new()
        .name("mic_filter_dsp".into())
        .spawn(move || processor.run_worker(stop_flag, wake_flag))
        .map_err(|e| format!("Could not start DSP thread: {e}"))?;

    let in_raw_tag = if input_raw_active { " · RAW" } else { "" };
    let in_ll_tag = if input_low_latency_active { " · LL" } else { "" };
    let iso_tag = match output_isolation {
        ActiveIsolation::SharedCommunications => " · Isolated",
        ActiveIsolation::Exclusive => " · Exclusive",
        ActiveIsolation::None => "",
    };
    let out_ll_tag = if output_low_latency_active { " · LL" } else { "" };
    let failover_tag = if using_failover_input { " [Failover]" } else { "" };
    let info = format!(
        "{}{} ({} Hz, {} ch{}{})  →  {} ({} Hz, {} ch{}{})",
        in_name,
        failover_tag,
        actual_in_rate,
        actual_in_ch,
        in_raw_tag,
        in_ll_tag,
        out_name,
        actual_out_rate,
        actual_out_ch,
        iso_tag,
        out_ll_tag,
    );
    let mut engine = Engine {
        input: Some(input),
        dsp_stop,
        dsp_wake,
        dsp_thread: Some(dsp_thread),
        _output: output,
        low_latency_shared: cfg.low_latency_shared,
        monitor: None,
        monitor_dev_id: None,
        monitor_dev_name: None,
        monitor_isolate_wanted: false,
        secondary: None,
        secondary_dev_id: None,
        secondary_dev_name: None,
        secondary_iso_wanted: ScreenShareIsolation::Auto,
        aec_loopback: None,
        aec_dev_id: None,
        aec_dev_name: None,
        shared,
        active_input_id,
        active_output_id,
        active_input_name: in_name,
        active_output_name: out_name,
        using_failover_input,
        active_monitor_id: None,
        active_secondary_id: None,
        output_isolation,
        output_isolation_note,
        windows_ducking_disabled: ducking_disabled,
        monitor_isolated: false,
        secondary_isolated: false,
        input_raw_active,
        input_low_latency_active,
        input_period_frames,
        output_low_latency_active,
        output_period_frames,
        info,
        monitor_info: None,
        secondary_info: None,
        aec_info: None,
    };

    engine
        .input
        .as_ref()
        .unwrap()
        .play()
        .map_err(|e| format!("Could not start input: {e}"))?;
    engine
        ._output
        .play()
        .map_err(|e| format!("Could not start output: {e}"))?;

    if cfg.monitor_enabled {
        let iso_mon = should_isolate_monitor(cfg.screen_share_isolation);
        if let Err(e) = engine.sync_monitor_with_name(
            true,
            cfg.monitor_device.as_deref(),
            cfg.monitor_device_name.as_deref(),
            iso_mon,
        ) {
            engine.shared.report_monitor_error(e);
        }
    }
    if cfg.secondary_output_enabled {
        if let Err(e) = engine.sync_secondary_output(
            true,
            cfg.secondary_output_device.as_deref(),
            cfg.secondary_output_device_name.as_deref(),
            cfg.secondary_output_tap,
            cfg.screen_share_isolation,
        ) {
            engine.shared.report_secondary_error(e);
        }
    }
    if cfg.chain.aec.enabled {
        if let Err(e) = engine.sync_aec(
            true,
            cfg.aec_ref_device.as_deref(),
            cfg.aec_ref_device_name.as_deref(),
        ) {
            engine.shared.report_aec_error(e);
        }
    }
    Ok(engine)
}

// ---------------------------------------------------------------------------
// Feedback-loop safety helpers & optional local audible chimes
// ---------------------------------------------------------------------------
pub fn is_virtual_cable_output(name: &str) -> bool {
    let l = name.to_ascii_lowercase();
    l.contains("vb-audio")
        || l.contains("cable input")
        || l.contains("virtual cable")
        || l.contains("virtual audio cable")
        || l.contains("line 1 (virtual")
        || (l.contains("line ") && l.contains("(virtual"))
        || l.contains("voicemeeter")
        || l.contains("hi-fi cable")
        || l.contains("wave link")
        || l.contains("steelseries sonar")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VoiceMeeterBus {
    Vaio,
    Aux,
    Vaio3,
    Vaio4,
}

fn voicemeeter_bus_tag(lower: &str) -> VoiceMeeterBus {
    if lower.contains("vaio4") || lower.contains("vaio 4") {
        VoiceMeeterBus::Vaio4
    } else if lower.contains("vaio3") || lower.contains("vaio 3") {
        VoiceMeeterBus::Vaio3
    } else if lower.contains("aux") {
        VoiceMeeterBus::Aux
    } else {
        VoiceMeeterBus::Vaio
    }
}

fn is_muzychenko_vac(lower: &str) -> bool {
    lower.contains("virtual audio cable")
        || lower.contains("line 1 (virtual")
        || (lower.contains("line ") && lower.contains("(virtual"))
}

fn vac_line_number(lower: &str) -> Option<u32> {
    let idx = lower.find("line ")?;
    let rest = &lower[idx + 5..];
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        None
    } else {
        digits.parse().ok()
    }
}

fn wave_link_channel_tag(lower: &str) -> &str {
    let head = lower.split('(').next().unwrap_or(lower).trim();
    head.strip_prefix("wave link").unwrap_or(head).trim()
}

fn sonar_channel_tag(lower: &str) -> Option<&'static str> {
    ["microphone", "gaming", "chat", "media", "aux", "stream"]
        .into_iter()
        .find(|&tag| lower.contains(tag))
}

/// Returns `true` if `input_name` and `output_name` form a virtual-audio self-feedback loop
/// across VB-Audio Virtual Cable (CABLE / CABLE-A..D), Hi-Fi Cable, VoiceMeeter
/// (VAIO / AUX / VAIO3 / VAIO4), Muzychenko Virtual Audio Cable (Line 1..N),
/// Elgato Wave Link, or SteelSeries Sonar.
pub fn is_feedback_loop_pair(input_name: &str, output_name: &str) -> bool {
    let inp = input_name.to_ascii_lowercase();
    let out = output_name.to_ascii_lowercase();

    // 1. VoiceMeeter (check before generic "vb-audio" since VoiceMeeter names include "VB-Audio")
    let vm_in = inp.contains("voicemeeter");
    let vm_out = out.contains("voicemeeter");
    if vm_in || vm_out {
        return vm_in && vm_out && voicemeeter_bus_tag(&inp) == voicemeeter_bus_tag(&out);
    }

    // 2. VB-Audio Hi-Fi Cable (check before generic VB-Audio Cable)
    let hifi_in = inp.contains("hi-fi cable");
    let hifi_out = out.contains("hi-fi cable");
    if hifi_in || hifi_out {
        return hifi_in && hifi_out;
    }

    // 3. Muzychenko Virtual Audio Cable ("Line 1 (Virtual Audio Cable)", etc.)
    let vac_in = is_muzychenko_vac(&inp);
    let vac_out = is_muzychenko_vac(&out);
    if vac_in || vac_out {
        return vac_in && vac_out && vac_line_number(&inp) == vac_line_number(&out);
    }

    // 4. Elgato Wave Link
    let wl_in = inp.contains("wave link");
    let wl_out = out.contains("wave link");
    if wl_in || wl_out {
        if !(wl_in && wl_out) {
            return false;
        }
        let in_tag = wave_link_channel_tag(&inp);
        let out_tag = wave_link_channel_tag(&out);
        if in_tag.contains("stream") || in_tag.contains("monitor") {
            return true;
        }
        return in_tag == out_tag;
    }

    // 5. SteelSeries Sonar
    let sonar_in = inp.contains("steelseries sonar");
    let sonar_out = out.contains("steelseries sonar");
    if sonar_in || sonar_out {
        if !(sonar_in && sonar_out) {
            return false;
        }
        let in_tag = sonar_channel_tag(&inp);
        let out_tag = sonar_channel_tag(&out);
        if in_tag == Some("stream") {
            return true;
        }
        return in_tag == out_tag;
    }

    // 6. Classic VB-Audio Virtual Cable (CABLE / CABLE-A..D)
    let is_cable_in = (inp.contains("cable") && inp.contains("output"))
        || (inp.contains("vb-audio") && inp.contains("cable"));
    if !is_cable_in || !is_virtual_cable_output(&out) {
        return false;
    }
    let cable_tag = |s: &str| -> Option<char> {
        for ch in ['a', 'b', 'c', 'd'] {
            if s.contains(&format!("cable-{ch}")) || s.contains(&format!("cable {ch}")) {
                return Some(ch);
            }
        }
        None
    };
    cable_tag(&inp) == cable_tag(&out)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChimeKind {
    Muted,
    Unmuted,
    BypassOn,
    BypassOff,
    #[allow(dead_code)]
    MutedTalk,
}

fn render_chime_samples(kind: ChimeKind, sample_rate: u32) -> Vec<f32> {
    let sr = sample_rate.max(8_000) as f32;
    let tau = std::f32::consts::TAU;
    if kind == ChimeKind::MutedTalk {
        // Gentle, distinct double-blip (F5 -> F5) for Speaking-While-Muted alerts
        let freq = 698.46_f32;
        let blip_len = (sr * 0.044) as usize;
        let gap = (sr * 0.038) as usize;
        let total = blip_len * 2 + gap;
        let mut out = vec![0.0_f32; total];
        let amp = 0.056_f32;
        for &start in &[0usize, blip_len + gap] {
            for i in 0..blip_len {
                let t = i as f32 / sr;
                let u = i as f32 / blip_len as f32;
                let env = 0.5 * (1.0 - (tau * u).cos());
                let tone = (tau * freq * t).sin() + 0.10 * (tau * freq * 2.0 * t).sin();
                out[start + i] = tone * env * amp;
            }
        }
        return out;
    }
    let (f1, f2) = match kind {
        ChimeKind::Unmuted => (523.25_f32, 783.99_f32), // rising C5 -> G5
        ChimeKind::Muted => (659.25_f32, 440.00_f32),   // falling E5 -> A4
        ChimeKind::BypassOn => (587.33_f32, 493.88_f32),
        ChimeKind::BypassOff => (493.88_f32, 587.33_f32),
        ChimeKind::MutedTalk => unreachable!(),
    };
    let note_len = (sr * 0.068) as usize;
    let gap = (sr * 0.008) as usize;
    let total = note_len * 2 + gap;
    let mut out = vec![0.0_f32; total];
    let amp = 0.072_f32;

    for (n, &(start, freq)) in [(0, f1), (note_len + gap, f2)].iter().enumerate() {
        let _ = n;
        for i in 0..note_len {
            let t = i as f32 / sr;
            let u = i as f32 / note_len as f32;
            // Smooth Hann-like attack & release envelope so there are zero clicks
            let env = 0.5 * (1.0 - (tau * u).cos());
            let tone = (tau * freq * t).sin() + 0.14 * (tau * freq * 2.0 * t).sin();
            out[start + i] = tone * env * amp;
        }
    }
    out
}

static CHIME_GEN: AtomicU64 = AtomicU64::new(0);

fn build_chime_stream<T>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    samples: Vec<f32>,
    channels: usize,
    gen_id: u64,
    done: Arc<AtomicBool>,
) -> Result<cpal::Stream, cpal::Error>
where
    T: SizedSample + FromSample<f32>,
{
    let mut pos = 0usize;
    let ch = channels.max(1);
    device.build_output_stream(
        config,
        move |data: &mut [T], _: &cpal::OutputCallbackInfo| {
            let superseded = CHIME_GEN.load(Ordering::Acquire) != gen_id;
            for frame in data.chunks_mut(ch) {
                let v = if !superseded && pos < samples.len() {
                    let s = samples[pos];
                    pos += 1;
                    s
                } else {
                    0.0
                };
                frame.fill(T::from_sample(v));
            }
            if superseded || pos >= samples.len() {
                done.store(true, Ordering::Release);
            }
        },
        |_err| {},
        None,
    )
}

/// Play a gentle two-tone feedback chime on the user's preferred Monitor headphones
/// (or system default output). Never plays into a Virtual Cable so friends never hear it.
/// On Windows when ducking is disabled, renders via WASAPI `SharedCommunications` so chimes
/// stay invisible to Discord Whole-Screen Share (falling back to `cpal` Shared if unavailable).
/// Any newer chime immediately supersedes an in-flight chime so rapid toggles never stack.
pub fn play_chime(kind: ChimeKind, preferred_device_id: Option<&str>) {
    let gen_id = CHIME_GEN.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
    let pref = preferred_device_id.map(|s| s.to_string());
    let _ = std::thread::Builder::new().name("mic-filter-chime".into()).spawn(move || {
        if CHIME_GEN.load(Ordering::Acquire) != gen_id {
            return;
        }
        let host = cpal::default_host();
        let dev = pref
            .as_deref()
            .and_then(|id| id.parse().ok().and_then(|p| host.device_by_id(&p)))
            .or_else(|| host.default_output_device());
        let Some(dev) = dev else {
            return;
        };
        let name = dev.description().map(|x| x.name().to_string()).unwrap_or_default();
        if is_virtual_cable_output(&name) {
            return;
        }
        let Ok(cfg) = dev.default_output_config() else {
            return;
        };
        let rate = cfg.sample_rate();
        let ch = cfg.channels() as usize;
        let done = Arc::new(AtomicBool::new(false));

        // Screen-share-safe path: use WASAPI SharedCommunications when Windows ducking is disabled
        // so chimes never leak into Discord whole-screen share, falling back to cpal if unavailable.
        if sys_win::get_windows_ducking_disabled() {
            if let Ok(dev_id) = dev.id().map(|id| id.to_string()) {
                let done_cb = done.clone();
                if let Ok(_stream) = sys_win::WasapiOutputStream::start(
                    &dev_id,
                    rate,
                    sys_win::WasapiRenderMode::SharedCommunications,
                    move |sr, channels| {
                        let samples = render_chime_samples(kind, sr);
                        let mut pos = 0usize;
                        let ch_n = channels.max(1);
                        Box::new(move |buf: &mut [f32]| {
                            let superseded = CHIME_GEN.load(Ordering::Acquire) != gen_id;
                            for frame in buf.chunks_mut(ch_n) {
                                let v = if !superseded && pos < samples.len() {
                                    let s = samples[pos];
                                    pos += 1;
                                    s
                                } else {
                                    0.0
                                };
                                frame.fill(v);
                            }
                            if superseded || pos >= samples.len() {
                                done_cb.store(true, Ordering::Release);
                            }
                        })
                    },
                    |_err| {},
                ) {
                    for _ in 0..20 {
                        if CHIME_GEN.load(Ordering::Acquire) != gen_id {
                            return;
                        }
                        if done.load(Ordering::Acquire) {
                            // Let the final WASAPI packet drain cleanly before closing the client.
                            std::thread::sleep(std::time::Duration::from_millis(32));
                            return;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(16));
                    }
                    return;
                }
            }
        }

        let samples = render_chime_samples(kind, rate);
        let oc = cfg.config();
        let stream = match cfg.sample_format() {
            SampleFormat::F32 => build_chime_stream::<f32>(&dev, oc, samples, ch, gen_id, done.clone()),
            SampleFormat::I16 => build_chime_stream::<i16>(&dev, oc, samples, ch, gen_id, done.clone()),
            SampleFormat::I32 => build_chime_stream::<i32>(&dev, oc, samples, ch, gen_id, done.clone()),
            SampleFormat::U16 => build_chime_stream::<u16>(&dev, oc, samples, ch, gen_id, done.clone()),
            SampleFormat::U8 => build_chime_stream::<u8>(&dev, oc, samples, ch, gen_id, done.clone()),
            SampleFormat::F64 => build_chime_stream::<f64>(&dev, oc, samples, ch, gen_id, done.clone()),
            _ => return,
        };
        if let Ok(stream) = stream {
            if stream.play().is_ok() {
                for _ in 0..20 {
                    if CHIME_GEN.load(Ordering::Acquire) != gen_id {
                        break;
                    }
                    if done.load(Ordering::Acquire) {
                        // Let the final output packet drain cleanly before closing the stream.
                        std::thread::sleep(std::time::Duration::from_millis(32));
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(16));
                }
            }
        }
    });
}

/// Encode mono `f32` samples (`-1.0..=1.0`) as a standard 16-bit PCM WAV byte vector.
pub fn encode_wav_i16_mono(samples: &[f32], sample_rate: u32) -> Vec<u8> {
    let data_bytes = (samples.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + data_bytes as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36u32 + data_bytes).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes()); // PCM fmt chunk size
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM format
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&(sample_rate * 2).to_le_bytes()); // byte rate
    out.extend_from_slice(&2u16.to_le_bytes()); // block align
    out.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    for &s in samples {
        let q = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
        out.extend_from_slice(&q.to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_encoder_produces_valid_pcm_header() {
        let wav = encode_wav_i16_mono(&[0.0, 0.5, -0.5, 1.0], 48_000);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(&wav[12..16], b"fmt ");
        assert_eq!(&wav[36..40], b"data");
        assert_eq!(u32::from_le_bytes(wav[24..28].try_into().unwrap()), 48_000);
        assert_eq!(u32::from_le_bytes(wav[40..44].try_into().unwrap()), 8);
        assert_eq!(wav.len(), 44 + 8);
    }

    #[test]
    fn feedback_loop_detection() {
        assert!(is_feedback_loop_pair(
            "CABLE Output (VB-Audio Virtual Cable)",
            "Speakers (VB-Audio Virtual Cable)"
        ));
        assert!(is_feedback_loop_pair(
            "CABLE Output (VB-Audio Virtual Cable)",
            "CABLE Input (VB-Audio Virtual Cable)"
        ));
        assert!(!is_feedback_loop_pair(
            "Microphone (Razer Seiren V2 X)",
            "Speakers (VB-Audio Virtual Cable)"
        ));
        assert!(is_feedback_loop_pair(
            "CABLE-A Output (VB-Audio Cable A)",
            "CABLE-A Input (VB-Audio Cable A)"
        ));
        assert!(!is_feedback_loop_pair(
            "CABLE-A Output (VB-Audio Cable A)",
            "CABLE-B Input (VB-Audio Cable B)"
        ));
        assert!(!is_feedback_loop_pair(
            "CABLE Output (VB-Audio Virtual Cable)",
            "Headphones (Razer Seiren V2 X)"
        ));
    }

    #[test]
    fn chime_envelope_is_bounded_and_click_free() {
        let s = render_chime_samples(ChimeKind::Unmuted, 48_000);
        assert!(s.len() > 6000);
        assert!(s[0].abs() < 1e-4);
        assert!(s.last().copied().unwrap().abs() < 1e-3);
        let peak = s.iter().fold(0.0_f32, |a, x| a.max(x.abs()));
        assert!(peak > 0.02 && peak < 0.15, "peak={peak}");
    }

    #[test]
    fn ring_wraparound() {
        let r = Ring::new(16);
        assert_eq!(r.push(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0]), 10);
        let mut out = [0.0; 6];
        assert_eq!(r.pop(&mut out), 6);
        assert_eq!(out, [1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
        assert_eq!(r.push(&[11.0, 12.0, 13.0, 14.0, 15.0, 16.0, 17.0, 18.0, 19.0, 20.0]), 10);
        assert_eq!(r.len(), 14);
        r.skip(4);
        let mut rest = [0.0; 10];
        assert_eq!(r.pop(&mut rest), 10);
        assert_eq!(rest, [11.0, 12.0, 13.0, 14.0, 15.0, 16.0, 17.0, 18.0, 19.0, 20.0]);
        assert_eq!(r.len(), 0);
    }

    #[test]
    fn spectrum_tap_preserves_order() {
        let tap = SpectrumTap::default();
        let data: Vec<f32> = (0..3000).map(|i| i as f32).collect();
        tap.push(&data);
        let mut snap = [0.0; FFT_SIZE];
        tap.snapshot(&mut snap);
        assert_eq!(snap[0], (3000 - FFT_SIZE) as f32);
        assert_eq!(snap[FFT_SIZE - 1], 2999.0);
    }

    #[test]
    fn clip_detector_ignores_single_spikes_and_catches_flat_tops_and_dense_rail_hits() {
        let mut det = ClipDetector::default();
        // Isolated 1-2 sample spikes (desk tap / brief transient) must NOT false-alarm
        let mut sig = vec![0.1f32; 480];
        sig[50] = 0.996;
        sig[200] = -1.0;
        sig[201] = -0.997;
        assert_eq!(det.feed(&sig), 0, "1-2 sample spikes should not trigger hardware clipping");

        // 3 consecutive flat-topped rail samples spanning a callback boundary MUST trigger
        det.reset();
        let mut cb1 = vec![0.0f32; 480];
        cb1[478] = 0.996;
        cb1[479] = 0.998;
        let mut cb2 = vec![0.0f32; 480];
        cb2[0] = 0.996;
        assert_eq!(det.feed(&cb1), 0);
        assert!(det.feed(&cb2) >= 3, "3 consecutive rail samples across callback boundary must trigger");

        // 6 repeated hard rail hits (>= 0.998) within a short window MUST trigger even if non-consecutive
        det.reset();
        let mut dense = vec![0.2f32; 960];
        for k in 0..6 {
            dense[k * 100] = 0.999;
        }
        assert!(det.feed(&dense) >= 6, "dense repeated hard rail hits must trigger");

        // After a consecutive 6-sample clip burst, a subsequent isolated 1-sample spike must NOT false re-trigger!
        det.reset();
        let mut burst = vec![0.1f32; 480];
        burst[100..106].fill(1.0);
        assert_eq!(det.feed(&burst), 6);
        let mut single = vec![0.1f32; 480];
        single[50] = 0.999;
        assert_eq!(det.feed(&single), 0, "isolated spike after a prior clip burst must not false re-trigger");
    }

    #[test]
    fn clip_level_advice_never_raises_low_mic_and_flags_hardware_gain() {
        // User's exact scenario: clipping even at 35% Windows mic!
        let low = recommend_mic_level_for_clip(Some(35.0), -20.0, 1);
        assert!(low.likely_hardware_gain);
        assert_eq!(low.suggested_os_pct, Some(25.0));
        assert!(low.summary.contains("35%") && low.summary.contains("25%") && low.summary.contains("physical gain"));

        // Very low OS mic (12%): should NOT suggest lower OS %, point to physical gain / Mic Boost
        let min = recommend_mic_level_for_clip(Some(12.0), -18.0, 2);
        assert!(min.likely_hardware_gain);
        assert_eq!(min.suggested_os_pct, None);
        assert!(min.summary.contains("before Windows"));

        // High OS mic (100%): suggest meaningful reduction into 75-85% headroom range
        let high = recommend_mic_level_for_clip(Some(100.0), -14.0, 3);
        assert!(!high.likely_hardware_gain);
        assert_eq!(high.suggested_os_pct, Some(75.0));

        // Moderate OS mic (85%): strictly lower target
        let med = recommend_mic_level_for_clip(Some(85.0), -20.0, 1);
        assert!(!med.likely_hardware_gain);
        assert!(med.suggested_os_pct.unwrap() < 85.0);

        // Unknown OS mic
        let none = recommend_mic_level_for_clip(None, -18.0, 1);
        assert_eq!(none.suggested_os_pct, None);
        assert!(none.summary.contains("65–75%"));
    }

    #[test]
    fn expanded_virtual_cable_output_detection() {
        for vc in [
            "CABLE Input (VB-Audio Virtual Cable)",
            "Speakers (VB-Audio Virtual Cable)",
            "Line 1 (Virtual Audio Cable)",
            "Line 2 (Virtual Audio Cab)",
            "VoiceMeeter Input (VB-Audio VoiceMeeter VAIO)",
            "VoiceMeeter Aux Input (VB-Audio VoiceMeeter AUX VAIO)",
            "VoiceMeeter VAIO3 Input (VB-Audio VoiceMeeter VAIO3)",
            "VoiceMeeter VAIO4 Input (VB-Audio VoiceMeeter VAIO4)",
            "Hi-Fi Cable Input (VB-Audio Hi-Fi Cable)",
            "Wave Link Voice Chat (Elgato Wave:3)",
            "SteelSeries Sonar - Chat (SteelSeries Sonar Virtual Audio Device)",
        ] {
            assert!(is_virtual_cable_output(vc), "expected virtual cable: {vc}");
        }
        for phys in [
            "Headphones (Razer Seiren V2 X)",
            "Speakers (Realtek(R) Audio)",
            "Headphones (Arctis Nova Pro Wireless)",
            "Mic In (Elgato Wave:3)",
            "Line Out (Focusrite USB Audio)",
        ] {
            assert!(!is_virtual_cable_output(phys), "expected physical device: {phys}");
        }
    }

    #[test]
    fn expanded_feedback_loop_pairs() {
        // VoiceMeeter VAIO / AUX / VAIO3 / VAIO4 matching vs mismatched buses
        assert!(is_feedback_loop_pair(
            "VoiceMeeter Output (VB-Audio VoiceMeeter VAIO)",
            "VoiceMeeter Input (VB-Audio VoiceMeeter VAIO)"
        ));
        assert!(is_feedback_loop_pair(
            "VoiceMeeter Aux Output (VB-Audio VoiceMeeter AUX VAIO)",
            "VoiceMeeter Aux Input (VB-Audio VoiceMeeter AUX VAIO)"
        ));
        assert!(is_feedback_loop_pair(
            "VoiceMeeter VAIO3 Output (VB-Audio VoiceMeeter VAIO3)",
            "VoiceMeeter VAIO3 Input (VB-Audio VoiceMeeter VAIO3)"
        ));
        assert!(is_feedback_loop_pair(
            "VoiceMeeter VAIO4 Output (VB-Audio VoiceMeeter VAIO4)",
            "VoiceMeeter VAIO4 Input (VB-Audio VoiceMeeter VAIO4)"
        ));
        assert!(!is_feedback_loop_pair(
            "VoiceMeeter Output (VB-Audio VoiceMeeter VAIO)",
            "VoiceMeeter Aux Input (VB-Audio VoiceMeeter AUX VAIO)"
        ));
        assert!(!is_feedback_loop_pair(
            "VoiceMeeter VAIO3 Output (VB-Audio VoiceMeeter VAIO3)",
            "VoiceMeeter VAIO4 Input (VB-Audio VoiceMeeter VAIO4)"
        ));
        assert!(!is_feedback_loop_pair(
            "VoiceMeeter Aux Output (VB-Audio VoiceMeeter AUX VAIO)",
            "CABLE Input (VB-Audio Virtual Cable)"
        ));

        // Muzychenko Virtual Audio Cable (same line vs different lines)
        assert!(is_feedback_loop_pair(
            "Line 1 (Virtual Audio Cable)",
            "Line 1 (Virtual Audio Cable)"
        ));
        assert!(!is_feedback_loop_pair(
            "Line 1 (Virtual Audio Cable)",
            "Line 2 (Virtual Audio Cable)"
        ));

        // Hi-Fi Cable
        assert!(is_feedback_loop_pair(
            "Hi-Fi Cable Output (VB-Audio Hi-Fi Cable)",
            "Hi-Fi Cable Input (VB-Audio Hi-Fi Cable)"
        ));
        assert!(!is_feedback_loop_pair(
            "Hi-Fi Cable Output (VB-Audio Hi-Fi Cable)",
            "CABLE Input (VB-Audio Virtual Cable)"
        ));

        // Elgato Wave Link
        assert!(is_feedback_loop_pair(
            "Wave Link Stream (Elgato Wave:3)",
            "Wave Link Voice Chat (Elgato Wave:3)"
        ));
        assert!(is_feedback_loop_pair(
            "Wave Link Voice Chat (Elgato Wave:3)",
            "Wave Link Voice Chat (Elgato Wave:3)"
        ));
        assert!(!is_feedback_loop_pair(
            "Wave Link MicrophoneFX (Elgato Wave:3)",
            "Wave Link Voice Chat (Elgato Wave:3)"
        ));

        // SteelSeries Sonar
        assert!(is_feedback_loop_pair(
            "SteelSeries Sonar - Chat (SteelSeries Sonar Virtual Audio Device)",
            "SteelSeries Sonar - Chat (SteelSeries Sonar Virtual Audio Device)"
        ));
        assert!(is_feedback_loop_pair(
            "SteelSeries Sonar - Stream (SteelSeries Sonar Virtual Audio Device)",
            "SteelSeries Sonar - Gaming (SteelSeries Sonar Virtual Audio Device)"
        ));
        assert!(!is_feedback_loop_pair(
            "SteelSeries Sonar - Microphone (SteelSeries Sonar Virtual Audio Device)",
            "SteelSeries Sonar - Chat (SteelSeries Sonar Virtual Audio Device)"
        ));
    }

    #[test]
    fn muted_talk_chime_is_bounded_click_free_double_blip() {
        let s = render_chime_samples(ChimeKind::MutedTalk, 48_000);
        assert!(s.len() > 5_000 && s.len() < 10_000, "len={}", s.len());
        assert!(s[0].abs() < 1e-4);
        assert!(s.last().copied().unwrap().abs() < 1e-3);
        let peak = s.iter().fold(0.0_f32, |a, x| a.max(x.abs()));
        assert!(peak > 0.02 && peak < 0.12, "peak={peak}");
        // Middle gap between the two blips should be completely silent
        let mid = s.len() / 2;
        let gap_peak = s[mid - 200..mid + 200].iter().fold(0.0_f32, |a, x| a.max(x.abs()));
        assert!(gap_peak < 1e-6, "expected silent gap between double-blip, got {gap_peak}");
        // Distinct from Muted chime
        let muted = render_chime_samples(ChimeKind::Muted, 48_000);
        assert_ne!(s.len(), muted.len());
    }

    #[test]
    fn muted_talk_tracker_enforces_sustain_reset_and_cooldown() {
        let mut t = MutedTalkTracker::default();
        // 44 blocks of muted speech -> not yet 450 ms
        for _ in 0..44 {
            assert!(!t.update(true, 0.8));
        }
        // Dropping below 0.35 resets streak immediately
        assert!(!t.update(true, 0.2));
        for _ in 0..44 {
            assert!(!t.update(true, 0.8));
        }
        // Unmuting resets streak immediately
        assert!(!t.update(false, 0.9));
        for _ in 0..44 {
            assert!(!t.update(true, 0.7));
        }
        // 45th consecutive block triggers alert
        assert!(t.update(true, 0.7));

        // Cooldown lasts 350 blocks (3.5 s) even under continuous muted speech
        for _ in 0..349 {
            assert!(!t.update(true, 0.9));
        }
        // 350th block after alert can fire again
        assert!(t.update(true, 0.9));
    }

    #[test]
    fn rec_loop_range_seek_and_waveform_peaks() {
        let cfg = AppConfig::default();
        let sh = Shared::new(&cfg);
        // Empty recording defaults
        assert_eq!(sh.rec_loop_range(), (0.0, 1.0));
        assert_eq!(sh.rec_waveform_peaks(8), vec![0.0; 8]);
        assert!(sh.rec_waveform_peaks(0).is_empty());

        // Populate 4000-sample recording with 4 distinct amplitude quarters
        let mut samples = Vec::with_capacity(4000);
        samples.extend(std::iter::repeat_n(0.1_f32, 1000));
        samples.extend(std::iter::repeat_n(-0.5_f32, 1000));
        samples.extend(std::iter::repeat_n(0.9_f32, 1000));
        samples.extend(std::iter::repeat_n(0.25_f32, 1000));
        {
            let mut b = sh.rec_buf.lock().unwrap();
            *b = samples;
        }
        sh.rec_len.store(4000, Ordering::Relaxed);

        let peaks = sh.rec_waveform_peaks(4);
        assert_eq!(peaks.len(), 4);
        assert!((peaks[0] - 0.1).abs() < 1e-4);
        assert!((peaks[1] - 0.5).abs() < 1e-4);
        assert!((peaks[2] - 0.9).abs() < 1e-4);
        assert!((peaks[3] - 0.25).abs() < 1e-4);

        // Trim loop to [0.25, 0.75] and verify bounds + playhead clamping
        sh.set_rec_loop_range(0.25, 0.75);
        let (s_f, e_f) = sh.rec_loop_range();
        assert!((s_f - 0.25).abs() < 1e-3 && (e_f - 0.75).abs() < 1e-3);
        assert_eq!(sh.effective_rec_bounds(4000), (1000, 3000));

        // Seeking outside trimmed range clamps cleanly into [1000, 2999]
        sh.seek_rec_frac(0.0);
        assert_eq!(sh.rec_pos.load(Ordering::Relaxed), 1000);
        sh.seek_rec_frac(1.0);
        assert_eq!(sh.rec_pos.load(Ordering::Relaxed), 2999);
        sh.seek_rec_frac(0.5);
        assert_eq!(sh.rec_pos.load(Ordering::Relaxed), 2000);

        // Reversed or degenerate range is normalized with end > start
        sh.set_rec_loop_range(0.8, 0.2);
        let (s2, e2) = sh.rec_loop_range();
        assert!((s2 - 0.2).abs() < 1e-3 && (e2 - 0.8).abs() < 1e-3);
        sh.set_rec_loop_range(0.5, 0.5);
        let (b_start, b_end) = sh.effective_rec_bounds(4000);
        assert!(b_end > b_start);

        // Starting a new recording resets loop bounds
        sh.start_recording();
        assert_eq!(sh.rec_loop_start.load(Ordering::Relaxed), 0);
        assert_eq!(sh.rec_loop_end.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn shared_alert_secondary_error_and_frame_counter_helpers() {
        let sh = Shared::new(&AppConfig::default());
        assert!(!sh.take_muted_talk_alert());
        sh.muted_talk_alert.store(true, Ordering::Release);
        assert!(sh.take_muted_talk_alert());
        assert!(!sh.take_muted_talk_alert());

        assert_eq!(sh.input_frames_count(), 0);
        sh.in_frames_total.fetch_add(480, Ordering::Relaxed);
        assert_eq!(sh.input_frames_count(), 480);

        assert_eq!(sh.take_secondary_error(), None);
        sh.report_secondary_error("secondary unplugged".into());
        assert!(sh.secondary_failed.load(Ordering::Acquire));
        assert_eq!(sh.take_secondary_error().as_deref(), Some("secondary unplugged"));
        assert!(!sh.secondary_failed.load(Ordering::Acquire));
        assert_eq!(sh.take_secondary_error(), None);
    }

    #[test]
    fn shared_items_16_to_18_telemetry_defaults_and_aec_error_lifecycle() {
        let cfg = AppConfig::default();
        let sh = Shared::new(&cfg);

        // Item 16: Dynamic EQ gain offsets default to 0.0 dB
        for band in &sh.eq_dyn_db {
            assert_eq!(band.load(), 0.0);
        }

        // Item 17: AEC defaults & error take/clear lifecycle
        assert!(!sh.aec_active.load(Ordering::Acquire));
        assert_eq!(sh.aec_erle_db.load(), 0.0);
        assert!(!sh.aec_failed.load(Ordering::Acquire));
        assert_eq!(sh.take_aec_error(), None);
        sh.report_aec_error("loopback endpoint removed".into());
        assert!(sh.aec_failed.load(Ordering::Acquire));
        assert_eq!(sh.take_aec_error().as_deref(), Some("loopback endpoint removed"));
        assert!(!sh.aec_failed.load(Ordering::Acquire));
        assert_eq!(sh.take_aec_error(), None);

        // Item 18: Voiceprint telemetry & profile version lifecycle
        assert_eq!(sh.voiceprint_match.load(), 0.0);
        assert_eq!(sh.voiceprint_red_db.load(), 0.0);
        assert_eq!(sh.voiceprint_ver.load(Ordering::Acquire), 0);
        let prof = VoiceprintProfile { enrolled_frames: 120, ..Default::default() };
        sh.set_voiceprint_profile(Some(prof));
        assert_eq!(sh.voiceprint_ver.load(Ordering::Acquire), 1);
        sh.set_voiceprint_profile(None);
        assert_eq!(sh.voiceprint_ver.load(Ordering::Acquire), 2);
    }

    #[test]
    fn voiceprint_enrollment_buffer_lifecycle_and_aec_ring_trim() {
        assert_eq!(VOICEPRINT_ENROLL_SECS, 10);
        assert_eq!(VOICEPRINT_ENROLL_SAMPLES, 480_000);

        let mut cfg = AppConfig::default();
        cfg.chain.bypass = true; // fast deterministic path through Processor::process_block
        let sh = Shared::new(&cfg);

        // Initial idle state
        assert_eq!(sh.voiceprint_enroll_progress(), None);
        assert!(!sh.is_voiceprint_enroll_ready());
        assert!(sh.take_voiceprint_enroll_samples().is_none());

        // Start then cancel resets state cleanly
        sh.start_voiceprint_enroll();
        assert_eq!(sh.voiceprint_enroll_progress(), Some(0.0));
        sh.cancel_voiceprint_enroll();
        assert_eq!(sh.voiceprint_enroll_progress(), None);
        assert!(!sh.is_voiceprint_enroll_ready());

        // Drive Processor::process_block through a full 10-second enrollment capture
        let mut proc = Processor {
            shared: sh.clone(),
            raw_ring: Arc::new(Ring::new(4096)),
            raw_scratch: vec![0.0; 4096],
            to_internal: Resampler::new(INTERNAL_RATE, INTERNAL_RATE),
            dc_blocker: DcBlocker::default(),
            pending: Vec::new(),
            chain: Chain::new(cfg.chain),
            loudness: LoudnessMeter::default(),
            last_settings: cfg.chain,
            seen_version: sh.version.load(Ordering::Acquire),
            seen_prof_ver: sh.noise_profile_ver.load(Ordering::Acquire),
            seen_vp_ver: sh.voiceprint_ver.load(Ordering::Acquire),
            last_raw_override: false,
            was_live_muted_for_audition: false,
            dsp_load_smooth: 0.0,
            calib_clip_det: ClipDetector::default(),
            calib_trig: CalibVoiceTrigger::default(),
            muted_talk: MutedTalkTracker::default(),
            aec_ref_buf: [0.0; BLOCK],
            light_buf: [0.0; BLOCK],
            ring: Arc::new(Ring::new(INTERNAL_RATE as usize * 2)),
        };

        // Also verify AEC ref ring tight-latency trimming (> BLOCK * 10 skips down to BLOCK * 2 before popping BLOCK)
        sh.aec_active.store(true, Ordering::Release);
        let stale = vec![0.25f32; BLOCK * 12];
        assert_eq!(sh.aec_ref_ring.push(&stale), BLOCK * 12);
        let mut blk = [0.0f32; BLOCK];
        proc.process_block(&mut blk);
        // After skipping 12 -> 2 blocks and popping 1 block, exactly 1 block remains
        assert_eq!(sh.aec_ref_ring.len(), BLOCK);
        sh.aec_active.store(false, Ordering::Release);
        proc.process_block(&mut blk);
        assert_eq!(sh.aec_ref_ring.len(), 0);

        // Full 10-second voiceprint enrollment capture (1000 blocks of 480 samples)
        sh.start_voiceprint_enroll();
        let total_blocks = VOICEPRINT_ENROLL_SAMPLES / BLOCK;
        for b in 0..total_blocks {
            let mut block = [0.0f32; BLOCK];
            for (i, s) in block.iter_mut().enumerate() {
                let n = (b * BLOCK + i) as f32;
                *s = 0.2 * (std::f32::consts::TAU * 220.0 * n / INTERNAL_RATE as f32).sin();
            }
            proc.process_block(&mut block);
            if b + 1 == total_blocks / 2 {
                let p = sh.voiceprint_enroll_progress().expect("enrolling mid-capture");
                assert!((p - 0.5).abs() < 0.01, "mid progress={p}");
                assert!(!sh.is_voiceprint_enroll_ready());
            }
        }
        assert_eq!(sh.voiceprint_enroll_progress(), None);
        assert!(sh.is_voiceprint_enroll_ready());
        let samples = sh.take_voiceprint_enroll_samples().expect("completed samples");
        assert_eq!(samples.len(), VOICEPRINT_ENROLL_SAMPLES);
        // Consumed once -> subsequent reads return idle/None
        assert!(!sh.is_voiceprint_enroll_ready());
        assert!(sh.take_voiceprint_enroll_samples().is_none());
    }

    #[test]
    fn audition_and_loop_route_privately_to_monitor_when_monitor_active() {
        let mut cfg = AppConfig::default();
        cfg.chain.noise.enabled = false;
        cfg.chain.highpass.enabled = false;
        cfg.chain.expander.enabled = false;
        cfg.chain.deesser.enabled = true;
        cfg.chain.deesser.audition = true;
        cfg.chain.eq.enabled = false;
        cfg.chain.compressor.enabled = false;
        cfg.chain.limiter.enabled = false;

        let sh = Shared::new(&cfg);
        sh.monitor_active.store(true, Ordering::Release);
        sh.secondary_active.store(true, Ordering::Release);
        let main_ring = Arc::new(Ring::new(INTERNAL_RATE as usize));
        let mut proc = Processor {
            shared: sh.clone(),
            raw_ring: Arc::new(Ring::new(4096)),
            raw_scratch: vec![0.0; 4096],
            to_internal: Resampler::new(INTERNAL_RATE, INTERNAL_RATE),
            dc_blocker: DcBlocker::default(),
            pending: Vec::new(),
            chain: Chain::new(cfg.chain),
            loudness: LoudnessMeter::default(),
            last_settings: cfg.chain,
            seen_version: sh.version.load(Ordering::Acquire),
            seen_prof_ver: sh.noise_profile_ver.load(Ordering::Acquire),
            seen_vp_ver: sh.voiceprint_ver.load(Ordering::Acquire),
            last_raw_override: false,
            was_live_muted_for_audition: false,
            dsp_load_smooth: 0.0,
            calib_clip_det: ClipDetector::default(),
            calib_trig: CalibVoiceTrigger::default(),
            muted_talk: MutedTalkTracker::default(),
            aec_ref_buf: [0.0; BLOCK],
            light_buf: [0.0; BLOCK],
            ring: main_ring.clone(),
        };

        let tone: [f32; BLOCK] = std::array::from_fn(|i| {
            (std::f32::consts::TAU * 6500.0 * i as f32 / INTERNAL_RATE as f32).sin() * 0.4
        });
        // Block 1 fades live output smoothly to silence; block 2+ must be pure silence on live/secondary
        // while Monitor still receives the audible De-Esser audition signal!
        for _ in 0..3 {
            let mut blk = tone;
            proc.process_block(&mut blk);
        }
        let mut mon_out = vec![0.0f32; BLOCK * 3];
        let mut main_out = vec![0.0f32; BLOCK * 3];
        let mut sec_out = vec![0.0f32; BLOCK * 3];
        assert_eq!(sh.monitor_ring.pop(&mut mon_out), BLOCK * 3);
        assert_eq!(main_ring.pop(&mut main_out), BLOCK * 3);
        assert_eq!(sh.secondary_ring.pop(&mut sec_out), BLOCK * 3);

        let mon_pk = mon_out[BLOCK..].iter().fold(0.0f32, |a, &x| a.max(x.abs()));
        let main_pk = main_out[BLOCK..].iter().fold(0.0f32, |a, &x| a.max(x.abs()));
        let sec_pk = sec_out[BLOCK..].iter().fold(0.0f32, |a, &x| a.max(x.abs()));
        assert!(mon_pk > 0.05, "Monitor should receive audition signal, got peak {mon_pk}");
        assert!(main_pk < 1e-6, "Main live output must be silent during monitor-only audition, got {main_pk}");
        assert!(sec_pk < 1e-6, "Secondary live output must be silent during monitor-only audition, got {sec_pk}");
    }

    #[test]
    fn calib_voice_trigger_preroll_and_click_rejection() {
        let cfg = AppConfig::default();
        let sh = Shared::new(&cfg);
        let mut proc = Processor {
            shared: sh.clone(),
            raw_ring: Arc::new(Ring::new(4096)),
            raw_scratch: vec![0.0; 4096],
            to_internal: Resampler::new(INTERNAL_RATE, INTERNAL_RATE),
            dc_blocker: DcBlocker::default(),
            pending: Vec::new(),
            chain: Chain::new(cfg.chain),
            loudness: LoudnessMeter::default(),
            last_settings: cfg.chain,
            seen_version: sh.version.load(Ordering::Acquire),
            seen_prof_ver: sh.noise_profile_ver.load(Ordering::Acquire),
            seen_vp_ver: sh.voiceprint_ver.load(Ordering::Acquire),
            last_raw_override: false,
            was_live_muted_for_audition: false,
            dsp_load_smooth: 0.0,
            calib_clip_det: ClipDetector::default(),
            calib_trig: CalibVoiceTrigger::default(),
            muted_talk: MutedTalkTracker::default(),
            aec_ref_buf: [0.0; BLOCK],
            light_buf: [0.0; BLOCK],
            ring: Arc::new(Ring::new(INTERNAL_RATE as usize)),
        };

        sh.start_calib_voice(db_to_lin(-35.0));

        // 1. Single 10 ms loud click + 5 blocks of sub-50 Hz desk thump must NOT trigger voice capture
        let mut click = [0.0f32; BLOCK];
        click[100] = 0.8;
        click[101] = -0.8;
        proc.process_block(&mut click);
        assert!(!sh.calib_voice_status().0, "single 10 ms click falsely triggered voice calibration");

        for b in 0..6 {
            let mut thump = [0.0f32; BLOCK];
            for (i, x) in thump.iter_mut().enumerate() {
                let t = (b * BLOCK + i) as f32 / INTERNAL_RATE as f32;
                *x = 0.12 * (std::f32::consts::TAU * 40.0 * t).sin();
            }
            proc.process_block(&mut thump);
        }
        assert!(!sh.calib_voice_status().0, "40 Hz desk thump falsely triggered voice calibration");

        // 2. Push a distinct quiet pre-roll marker block, then 40 ms (4 blocks) of 400 Hz speech ->
        //    must trigger on block 3 AND preserve the pre-roll marker at the start of calib_voice_buf!
        let mut marker = [0.0005f32; BLOCK];
        proc.process_block(&mut marker);
        for b in 0..5 {
            let mut speech = [0.0f32; BLOCK];
            for (i, x) in speech.iter_mut().enumerate() {
                let t = (b * BLOCK + i) as f32 / INTERNAL_RATE as f32;
                *x = 0.15 * (std::f32::consts::TAU * 400.0 * t).sin();
            }
            proc.process_block(&mut speech);
        }
        assert!(sh.calib_voice_status().0, "sustained 400 Hz speech should trigger voice calibration");
        let (captured, _) = sh.take_calib_voice_if_ready(true).expect("voice buffer");
        // Pre-roll + 5 speech blocks should contain far more than just the post-trigger blocks
        assert!(
            captured.len() >= BLOCK * 10,
            "expected pre-roll blocks prepended to voice capture, got {} samples",
            captured.len()
        );
    }

    #[test]
    fn enumerate_audio_devices() {
        let (ins, outs) = list_devices();
        println!("Inputs ({}): {:?}", ins.len(), ins);
        println!("Outputs ({}): {:?}", outs.len(), outs);
    }
}
