//! Audio I/O: opens the chosen input + output (+ optional headphone monitor)
//! devices with cpal and runs the filter chain in between.
//!
//! input device ──► mono ──► resample to 48k ──► [Recorder / Looper] ──►
//!     [Chain, 10 ms blocks] ──┬──► resample to output rate ──► ring ──► output device
//!                             └──► monitor ring ──► resample ──► monitor headphones

use crate::dsp::{self, db_to_lin, Chain, LoudnessMeter, Resampler, BLOCK, FFT_SIZE, STFT_N};
use crate::settings::{self, AppConfig, ChainSettings};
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

/// Lock-free single-producer / single-consumer ring buffer of f32 samples.
struct Ring {
    buf: Box<[AtomicU32]>,
    write: AtomicUsize,
    read: AtomicUsize,
}
impl Ring {
    fn new(cap: usize) -> Self {
        Self {
            buf: (0..cap).map(|_| AtomicU32::new(0)).collect(),
            write: AtomicUsize::new(0),
            read: AtomicUsize::new(0),
        }
    }
    fn len(&self) -> usize {
        self.write.load(Ordering::Acquire).wrapping_sub(self.read.load(Ordering::Acquire))
    }
    fn clear(&self) {
        let w = self.write.load(Ordering::Acquire);
        self.read.store(w, Ordering::Release);
    }
    fn push(&self, data: &[f32]) -> usize {
        let cap = self.buf.len();
        let w = self.write.load(Ordering::Relaxed);
        let r = self.read.load(Ordering::Acquire);
        let free = cap - w.wrapping_sub(r);
        let n = data.len().min(free);
        for (i, v) in data[..n].iter().enumerate() {
            self.buf[w.wrapping_add(i) % cap].store(v.to_bits(), Ordering::Relaxed);
        }
        self.write.store(w.wrapping_add(n), Ordering::Release);
        n
    }
    fn pop(&self, out: &mut [f32]) -> usize {
        let cap = self.buf.len();
        let r = self.read.load(Ordering::Relaxed);
        let w = self.write.load(Ordering::Acquire);
        let n = out.len().min(w.wrapping_sub(r));
        for (i, o) in out[..n].iter_mut().enumerate() {
            *o = f32::from_bits(self.buf[r.wrapping_add(i) % cap].load(Ordering::Relaxed));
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

    // mic-check recorder / looper
    rec_mode: AtomicU8,
    pub rec_raw: AtomicBool,
    rec_buf: Mutex<Vec<f32>>,
    rec_len: AtomicUsize,
    rec_pos: AtomicUsize,

    // learned 257-bin room noise fingerprint (+ reference gain_db) & live 2-second capture
    noise_profile: Mutex<Option<(Vec<f32>, Option<f32>)>>,
    noise_profile_ver: AtomicU64,
    np_learning: AtomicBool,
    np_ready: AtomicBool,
    np_buf: Mutex<Vec<f32>>,
    np_len: AtomicUsize,

    // spectrum taps (pre-chain and post-chain at 48 kHz)
    pub pre_tap: SpectrumTap,
    pub post_tap: SpectrumTap,

    // meters (peak-hold, the UI resets them with take())
    pub input_peak: AtomicF32,
    pub input_rms: AtomicF32,
    pub input_clipped: AtomicBool,
    pub output_peak: AtomicF32,
    pub output_rms: AtomicF32,
    pub lufs_momentary: AtomicF32,
    pub lufs_short_term: AtomicF32,
    pub vad: AtomicF32,
    pub expander_red: AtomicF32,
    pub expander_in: AtomicF32,
    pub deesser_red: AtomicF32,
    pub compressor_red: AtomicF32,
    pub compressor_in: AtomicF32,
    pub leveler_db: AtomicF32,
    pub limiter_red: AtomicF32,

    // diagnostics (latency, CPU load, drift compensation)
    pub underruns: AtomicU64,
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
            rec_mode: AtomicU8::new(RecMode::Idle as u8),
            rec_raw: AtomicBool::new(false),
            rec_buf: Mutex::new(Vec::with_capacity(MAX_RECORD_SAMPLES)),
            rec_len: AtomicUsize::new(0),
            rec_pos: AtomicUsize::new(0),
            noise_profile: Mutex::new(cfg.noise_profile.clone().map(|p| (p, cfg.noise_profile_gain_db))),
            noise_profile_ver: AtomicU64::new(if cfg.noise_profile.is_some() { 1 } else { 0 }),
            np_learning: AtomicBool::new(false),
            np_ready: AtomicBool::new(false),
            np_buf: Mutex::new(Vec::new()),
            np_len: AtomicUsize::new(0),
            pre_tap: SpectrumTap::default(),
            post_tap: SpectrumTap::default(),
            input_peak: AtomicF32::default(),
            input_rms: AtomicF32::default(),
            input_clipped: AtomicBool::new(false),
            output_peak: AtomicF32::default(),
            output_rms: AtomicF32::default(),
            lufs_momentary: AtomicF32::default(),
            lufs_short_term: AtomicF32::default(),
            vad: AtomicF32::default(),
            expander_red: AtomicF32::default(),
            expander_in: AtomicF32::default(),
            deesser_red: AtomicF32::default(),
            compressor_red: AtomicF32::default(),
            compressor_in: AtomicF32::default(),
            leveler_db: AtomicF32::default(),
            limiter_red: AtomicF32::default(),
            underruns: AtomicU64::new(0),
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
        *self.settings.lock().unwrap() = *chain;
        self.version.fetch_add(1, Ordering::Release);
    }

    pub fn publish_noise_profile(&self, prof: Option<Vec<f32>>, profile_gain_db: Option<f32>) {
        *self.noise_profile.lock().unwrap() = prof.map(|p| (p, profile_gain_db));
        self.noise_profile_ver.fetch_add(1, Ordering::Release);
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
        let raw = self.np_buf.lock().ok()?.clone();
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
        self.rec_mode.store(RecMode::Recording as u8, Ordering::Release);
    }
    pub fn stop_and_loop(&self) {
        if self.rec_len.load(Ordering::Relaxed) >= BLOCK {
            self.rec_pos.store(0, Ordering::Relaxed);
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
            let skip = (if chain_settings.noise.enabled { BLOCK } else { 0 })
                + (if use_spectral { STFT_N } else { 0 })
                + (if chain_settings.expander.enabled {
                    (chain_settings.expander.lookahead_ms.clamp(0.0, 10.0) * 48.0).round() as usize
                } else {
                    0
                })
                + (if chain_settings.limiter.enabled { 72 } else { 0 });
            let mut chain = Chain::new(chain_settings);
            if let Some((ref p, g)) = prof {
                chain.set_noise_profile(Some(p.as_slice()), g);
            }
            let mut full = Vec::with_capacity(orig_len + skip + BLOCK);
            for chunk in samples.chunks(BLOCK) {
                let mut block = [0.0f32; BLOCK];
                block[..chunk.len()].copy_from_slice(chunk);
                chain.process(&mut block);
                full.extend_from_slice(&block[..chunk.len()]);
            }
            // Flush trailing latency samples out of RNNoise / Limiter delay lines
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
}

// ---------------------------------------------------------------------------
// Device enumeration
// ---------------------------------------------------------------------------
#[derive(Clone, Debug)]
pub struct DeviceEntry {
    pub id: String,
    pub name: String,
    pub channels: u16,
    pub is_default: bool,
}

fn entry(d: &cpal::Device, input: bool, default_id: Option<&str>) -> Option<DeviceEntry> {
    let id = d.id().ok()?.to_string();
    let name = d.description().map(|x| x.name().to_string()).unwrap_or_else(|_| id.clone());
    let cfg = if input { d.default_input_config() } else { d.default_output_config() };
    let channels = cfg.map(|c| c.channels()).unwrap_or(0);
    let is_default = default_id == Some(id.as_str());
    Some(DeviceEntry { id, name, channels, is_default })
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

fn find_device(host: &cpal::Host, id: Option<&str>, input: bool) -> Result<cpal::Device, String> {
    if let Some(id) = id {
        if let Ok(parsed) = id.parse() {
            if let Some(d) = host.device_by_id(&parsed) {
                return Ok(d);
            }
        }
        return Err(format!("{} device not found (unplugged?)", if input { "Input" } else { "Output" }));
    }
    let d = if input { host.default_input_device() } else { host.default_output_device() };
    d.ok_or_else(|| format!("No default {} device", if input { "input" } else { "output" }))
}

// ---------------------------------------------------------------------------
// Engine (main input/output + hot-swappable secondary monitor)
// ---------------------------------------------------------------------------
pub struct Engine {
    _input: cpal::Stream,
    _output: cpal::Stream,
    monitor: Option<cpal::Stream>,
    monitor_dev_id: Option<String>,
    shared: Arc<Shared>,
    pub active_input_id: String,
    pub active_output_id: String,
    pub active_monitor_id: Option<String>,
    pub info: String,
    pub monitor_info: Option<String>,
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.shared.monitor_active.store(false, Ordering::Release);
    }
}

impl Engine {
    /// Start, stop, or switch the secondary headphone monitor without touching
    /// the main output stream.
    pub fn sync_monitor(&mut self, enabled: bool, device_id: Option<&str>) -> Result<(), String> {
        if !enabled {
            self.shared.monitor_active.store(false, Ordering::Release);
            self.monitor = None;
            self.monitor_dev_id = None;
            self.active_monitor_id = None;
            self.monitor_info = None;
            return Ok(());
        }
        let wanted = device_id.map(|s| s.to_string());
        if self.monitor.is_some() && self.monitor_dev_id == wanted && !self.shared.monitor_failed.load(Ordering::Acquire) {
            return Ok(());
        }
        // Close existing monitor stream first
        self.shared.monitor_active.store(false, Ordering::Release);
        self.monitor = None;
        self.active_monitor_id = None;
        self.monitor_info = None;
        self.shared.monitor_ring.clear();
        self.shared.monitor_failed.store(false, Ordering::Release);
        *self.shared.monitor_error.lock().unwrap() = None;

        let host = cpal::default_host();
        let dev = find_device(&host, device_id, false)?;
        let actual_mon_id = dev.id().ok().map(|id| id.to_string());
        let cfg = dev.default_output_config().map_err(|e| format!("Monitor device: {e}"))?;
        let out_rate = cfg.sample_rate();
        let out_ch = cfg.channels() as usize;

        let player = MonitorPlayer {
            shared: self.shared.clone(),
            ring: self.shared.monitor_ring.clone(),
            channels: out_ch,
            out_rate,
            to_output: Resampler::new_adaptive(INTERNAL_RATE, out_rate),
            primed: false,
            raw_scratch: Vec::with_capacity(8192),
            resampled: Vec::with_capacity(16_384),
            last_gain: self.shared.monitor_gain.load(),
            err_smooth: 0.0,
            err_int: 0.0,
        };

        let oc = cfg.config();
        let stream = match cfg.sample_format() {
            SampleFormat::F32 => build_monitor::<f32>(&dev, oc, player),
            SampleFormat::I16 => build_monitor::<i16>(&dev, oc, player),
            SampleFormat::I32 => build_monitor::<i32>(&dev, oc, player),
            SampleFormat::U16 => build_monitor::<u16>(&dev, oc, player),
            SampleFormat::U8 => build_monitor::<u8>(&dev, oc, player),
            SampleFormat::F64 => build_monitor::<f64>(&dev, oc, player),
            f => return Err(format!("Unsupported monitor sample format {f}")),
        }
        .map_err(|e| format!("Could not open monitor: {e}"))?;

        stream.play().map_err(|e| format!("Could not start monitor: {e}"))?;
        let name = dev.description().map(|x| x.name().to_string()).unwrap_or_default();
        self.monitor = Some(stream);
        self.monitor_dev_id = wanted;
        self.active_monitor_id = actual_mon_id;
        self.monitor_info = Some(format!("{name} ({out_rate} Hz)"));
        self.shared.monitor_active.store(true, Ordering::Release);
        Ok(())
    }

    pub fn stop_monitor(&mut self) {
        self.shared.monitor_active.store(false, Ordering::Release);
        self.monitor = None;
        self.monitor_dev_id = None;
        self.active_monitor_id = None;
        self.monitor_info = None;
    }

    /// Force-reopen the monitor stream (used when System default playback device changes).
    pub fn restart_monitor(&mut self, device_id: Option<&str>) -> Result<(), String> {
        self.stop_monitor();
        self.sync_monitor(true, device_id)
    }
}

/// Everything the input callback owns.
struct Processor {
    shared: Arc<Shared>,
    in_rate: f32,
    channels: usize,
    pick_channel: Option<usize>,
    mono: Vec<f32>,
    to_internal: Resampler,
    pending: Vec<f32>,
    chain: Chain,
    loudness: LoudnessMeter,
    last_settings: ChainSettings,
    seen_version: u64,
    seen_prof_ver: u64,
    last_raw_override: bool,
    dsp_load_smooth: f32,
    ring: Arc<Ring>,
}

impl Processor {
    fn handle<T>(&mut self, data: &[T])
    where
        T: SizedSample,
        f32: FromSample<T>,
    {
        self.mono.clear();
        let ch = self.channels.max(1);
        let frames = data.len() / ch;
        if frames > 0 {
            self.shared.in_callback_ms.store(frames as f32 * 1000.0 / self.in_rate);
        }
        let mut raw_clip = false;
        for frame in data.chunks(ch) {
            let v = match self.pick_channel {
                Some(c) if c < frame.len() => frame[c].to_sample::<f32>(),
                _ => frame.iter().map(|s| s.to_sample::<f32>()).sum::<f32>() / frame.len() as f32,
            };
            if v.abs() >= 0.99 {
                raw_clip = true;
            }
            self.mono.push(v);
        }
        if raw_clip && self.shared.rec_mode() != RecMode::Looping {
            self.shared.input_clipped.store(true, Ordering::Release);
        }

        self.to_internal.process(&self.mono, &mut self.pending);

        let mut offset = 0;
        while self.pending.len() - offset >= BLOCK {
            let mut block = [0f32; BLOCK];
            block.copy_from_slice(&self.pending[offset..offset + BLOCK]);
            offset += BLOCK;
            self.process_block(&mut block);
        }
        self.pending.drain(..offset);
    }

    fn process_block(&mut self, block: &mut [f32; BLOCK]) {
        let t0 = Instant::now();
        // Recorder / Looper hook (operates on raw 48 kHz mono pre-chain)
        let rec_mode = self.shared.rec_mode();
        match rec_mode {
            RecMode::Recording => {
                if let Ok(mut buf) = self.shared.rec_buf.try_lock() {
                    let rem = MAX_RECORD_SAMPLES.saturating_sub(buf.len());
                    let take = rem.min(BLOCK);
                    buf.extend_from_slice(&block[..take]);
                    self.shared.rec_len.store(buf.len(), Ordering::Relaxed);
                    if buf.len() >= MAX_RECORD_SAMPLES {
                        self.shared.rec_pos.store(0, Ordering::Relaxed);
                        self.shared.rec_mode.store(RecMode::Looping as u8, Ordering::Release);
                    }
                }
            }
            RecMode::Looping => {
                if let Ok(buf) = self.shared.rec_buf.try_lock() {
                    if !buf.is_empty() {
                        let mut pos = self.shared.rec_pos.load(Ordering::Relaxed) % buf.len();
                        for x in block.iter_mut() {
                            *x = buf[pos];
                            pos += 1;
                            if pos >= buf.len() {
                                pos = 0;
                            }
                        }
                        self.shared.rec_pos.store(pos, Ordering::Relaxed);
                    }
                }
            }
            RecMode::Idle => {}
        }

        let sh = &self.shared;
        // Capture raw pre-gain room noise (profile_gain_db = 0.0) so SpectralProcessor
        // automatically tracks any future Input Gain changes or Auto-Calibrate adjustments.
        if sh.np_learning.load(Ordering::Acquire) {
            if let Ok(mut buf) = sh.np_buf.try_lock() {
                let rem = NOISE_LEARN_SAMPLES.saturating_sub(buf.len());
                let take = rem.min(BLOCK);
                buf.extend_from_slice(&block[..take]);
                sh.np_len.store(buf.len(), Ordering::Relaxed);
                if buf.len() >= NOISE_LEARN_SAMPLES {
                    sh.np_learning.store(false, Ordering::Release);
                    sh.np_ready.store(true, Ordering::Release);
                }
            }
        }

        let in_peak = block.iter().fold(0f32, |a, x| a.max(x.abs()));
        let in_rms = (block.iter().map(|x| x * x).sum::<f32>() / BLOCK as f32).sqrt();
        sh.input_peak.fetch_max(in_peak);
        sh.input_rms.fetch_max(in_rms);
        sh.pre_tap.push(block);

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

        let m = self.chain.process(block);
        self.loudness.process(block);
        sh.lufs_momentary.store(self.loudness.momentary);
        sh.lufs_short_term.store(self.loudness.short_term);

        sh.post_tap.push(block);
        let out_peak = block.iter().fold(0f32, |a, x| a.max(x.abs()));
        let out_rms = (block.iter().map(|x| x * x).sum::<f32>() / BLOCK as f32).sqrt();
        sh.output_peak.fetch_max(out_peak);
        sh.output_rms.fetch_max(out_rms);
        sh.vad.fetch_max(m.vad);
        sh.expander_red.fetch_max(-m.expander_db);
        sh.expander_in.fetch_max(db_to_lin(m.expander_in_db));
        sh.deesser_red.fetch_max(-m.deesser_db);
        sh.compressor_red.fetch_max(-m.compressor_db);
        sh.compressor_in.fetch_max(db_to_lin(m.compressor_in_db));
        sh.leveler_db.store(m.leveler_db);
        sh.limiter_red.fetch_max(-m.limiter_db);

        // Push 48 kHz processed audio to both main output ring and optional monitor ring
        if sh.monitor_active.load(Ordering::Relaxed) {
            sh.monitor_ring.push(block);
        }
        self.ring.push(block);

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
}

impl Player {
    fn fill<T>(&mut self, data: &mut [T])
    where
        T: SizedSample + FromSample<f32>,
    {
        let ch = self.channels.max(1);
        let frames = data.len() / ch;
        if frames > 0 {
            self.shared.out_callback_ms.store(frames as f32 * 1000.0 / self.out_rate as f32);
        }
        let target_48k = ((self.shared.buffer_ms.load().clamp(5.0, 500.0) / 1000.0) * INTERNAL_RATE as f32) as usize;
        let need_48k = ((frames as f64 * INTERNAL_RATE as f64 / self.out_rate as f64).ceil() as usize) + 16;

        let avail = self.ring.len();
        // Emergency cap only for catastrophic OS stalls (>350 ms backup); normal drift is handled smoothly below.
        let emergency_cap = (target_48k + need_48k + (INTERNAL_RATE as usize / 3)).max(target_48k * 4);
        if avail > emergency_cap {
            self.ring.skip(avail - target_48k - need_48k);
            self.err_smooth = 0.0;
            self.err_int = 0.0;
        }
        if !self.primed && self.ring.len() >= target_48k + need_48k {
            self.primed = true;
            self.err_smooth = 0.0;
        }

        // Gentle PI drift-compensation controller: nudges resample ratio by tiny amounts (±0.4% max)
        // so buffer fill hovers smoothly around `target_48k` with zero sample drops or clicks.
        if self.primed {
            let fill_48k = (self.ring.len() + self.to_output.pending()) as f32
                + (self.resampled.len() as f32 * INTERNAL_RATE as f32 / self.out_rate as f32);
            let err_ms = (fill_48k - (target_48k as f32 + need_48k as f32 * 0.5)) * 1000.0 / INTERNAL_RATE as f32;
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

        let avail_out = self.resampled.len().min(frames);
        for (i, frame) in data.chunks_mut(ch).enumerate() {
            let v = if i < avail_out { self.resampled[i].clamp(-1.0, 1.0) } else { 0.0 };
            frame.fill(T::from_sample(v));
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
}

impl MonitorPlayer {
    fn fill<T>(&mut self, data: &mut [T])
    where
        T: SizedSample + FromSample<f32>,
    {
        let ch = self.channels.max(1);
        let frames = data.len() / ch;
        let target_48k = ((self.shared.buffer_ms.load().clamp(5.0, 500.0) / 1000.0) * INTERNAL_RATE as f32) as usize;
        let need_48k = ((frames as f64 * INTERNAL_RATE as f64 / self.out_rate as f64).ceil() as usize) + 16;

        let avail = self.ring.len();
        let emergency_cap = (target_48k + need_48k + (INTERNAL_RATE as usize / 3)).max(target_48k * 4);
        if avail > emergency_cap {
            self.ring.skip(avail - target_48k - need_48k);
            self.err_smooth = 0.0;
            self.err_int = 0.0;
        }
        if !self.primed && self.ring.len() >= target_48k + need_48k {
            self.primed = true;
            self.err_smooth = 0.0;
        }

        if self.primed {
            let fill_48k = (self.ring.len() + self.to_output.pending()) as f32
                + (self.resampled.len() as f32 * INTERNAL_RATE as f32 / self.out_rate as f32);
            let err_ms = (fill_48k - (target_48k as f32 + need_48k as f32 * 0.5)) * 1000.0 / INTERNAL_RATE as f32;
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

        let avail_out = self.resampled.len().min(frames);
        for (i, frame) in data.chunks_mut(ch).enumerate() {
            let g = g0 + (g1 - g0) * (i as f32 * inv);
            let v = if i < avail_out { (self.resampled[i] * g).clamp(-1.0, 1.0) } else { 0.0 };
            frame.fill(T::from_sample(v));
        }
        self.resampled.drain(..avail_out);
    }
}

fn handle_stream_err(sh: &Shared, label: &str, e: cpal::Error, is_monitor: bool) {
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
            if is_monitor {
                sh.report_monitor_error(msg);
            } else {
                sh.report_error(msg);
            }
        }
    }
}

fn build_input<T>(device: &cpal::Device, config: cpal::StreamConfig, mut p: Processor) -> Result<cpal::Stream, cpal::Error>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let sh = p.shared.clone();
    device.build_input_stream(
        config,
        move |data: &[T], _: &cpal::InputCallbackInfo| p.handle(data),
        move |e| handle_stream_err(&sh, "Input", e, false),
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
        move |e| handle_stream_err(&sh, "Output", e, false),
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
        move |e| handle_stream_err(&sh, "Monitor", e, true),
        None,
    )
}

pub fn start(shared: Arc<Shared>, cfg: &AppConfig) -> Result<Engine, String> {
    // reset run-time status
    *shared.error.lock().unwrap() = None;
    shared.failed.store(false, Ordering::Release);
    shared.underruns.store(0, Ordering::Relaxed);
    shared.monitor_active.store(false, Ordering::Release);
    shared.monitor_ring.clear();

    let host = cpal::default_host();
    let in_dev = find_device(&host, cfg.input_device.as_deref(), true)?;
    let out_dev = find_device(&host, cfg.output_device.as_deref(), false)?;
    let active_input_id = in_dev.id().map(|id| id.to_string()).unwrap_or_default();
    let active_output_id = out_dev.id().map(|id| id.to_string()).unwrap_or_default();

    let in_cfg = in_dev.default_input_config().map_err(|e| format!("Input device: {e}"))?;
    let out_cfg = out_dev.default_output_config().map_err(|e| format!("Output device: {e}"))?;
    let in_rate = in_cfg.sample_rate();
    let out_rate = out_cfg.sample_rate();
    let in_ch = in_cfg.channels() as usize;
    let out_ch = out_cfg.channels() as usize;

    shared.input_clipped.store(false, Ordering::Release);
    shared.leveler_db.store(0.0);
    shared.dsp_load_pct.store(0.0);
    shared.drift_ppm.store(0.0);
    shared.lufs_momentary.store(-70.0);
    shared.lufs_short_term.store(-70.0);

    let ring = Arc::new(Ring::new(INTERNAL_RATE as usize * 2));
    let chain_settings = *shared.settings.lock().unwrap();
    let mut chain = Chain::new(chain_settings);
    let prof_ver = shared.noise_profile_ver.load(Ordering::Acquire);
    if let Ok(p) = shared.noise_profile.lock() {
        if let Some((ref prof, ref_gain)) = *p {
            chain.set_noise_profile(Some(prof.as_slice()), ref_gain);
        }
    }

    let processor = Processor {
        shared: shared.clone(),
        in_rate: in_rate as f32,
        channels: in_ch,
        pick_channel: cfg.input_channel.map(|c| c as usize).filter(|c| *c < in_ch),
        mono: Vec::with_capacity(16_384),
        to_internal: Resampler::new(in_rate, INTERNAL_RATE),
        pending: Vec::with_capacity(32_768),
        chain,
        loudness: LoudnessMeter::default(),
        last_settings: chain_settings,
        seen_version: shared.version.load(Ordering::Acquire),
        seen_prof_ver: prof_ver,
        last_raw_override: false,
        dsp_load_smooth: 0.0,
        ring: ring.clone(),
    };
    let player = Player {
        shared: shared.clone(),
        ring,
        channels: out_ch,
        out_rate,
        to_output: Resampler::new_adaptive(INTERNAL_RATE, out_rate),
        primed: false,
        raw_scratch: Vec::with_capacity(8192),
        resampled: Vec::with_capacity(16_384),
        err_smooth: 0.0,
        err_int: 0.0,
    };

    let ic = in_cfg.config();
    let input = match in_cfg.sample_format() {
        SampleFormat::F32 => build_input::<f32>(&in_dev, ic, processor),
        SampleFormat::I16 => build_input::<i16>(&in_dev, ic, processor),
        SampleFormat::I32 => build_input::<i32>(&in_dev, ic, processor),
        SampleFormat::U16 => build_input::<u16>(&in_dev, ic, processor),
        SampleFormat::U8 => build_input::<u8>(&in_dev, ic, processor),
        SampleFormat::F64 => build_input::<f64>(&in_dev, ic, processor),
        f => return Err(format!("Unsupported input sample format {f}")),
    }
    .map_err(|e| format!("Could not open input: {e}"))?;

    let oc = out_cfg.config();
    let output = match out_cfg.sample_format() {
        SampleFormat::F32 => build_output::<f32>(&out_dev, oc, player),
        SampleFormat::I16 => build_output::<i16>(&out_dev, oc, player),
        SampleFormat::I32 => build_output::<i32>(&out_dev, oc, player),
        SampleFormat::U16 => build_output::<u16>(&out_dev, oc, player),
        SampleFormat::U8 => build_output::<u8>(&out_dev, oc, player),
        SampleFormat::F64 => build_output::<f64>(&out_dev, oc, player),
        f => return Err(format!("Unsupported output sample format {f}")),
    }
    .map_err(|e| format!("Could not open output: {e}"))?;

    input.play().map_err(|e| format!("Could not start input: {e}"))?;
    output.play().map_err(|e| format!("Could not start output: {e}"))?;

    let name = |d: &cpal::Device| d.description().map(|x| x.name().to_string()).unwrap_or_default();
    let info = format!(
        "{} ({} Hz, {} ch)  →  {} ({} Hz, {} ch)",
        name(&in_dev),
        in_rate,
        in_ch,
        name(&out_dev),
        out_rate,
        out_ch
    );
    let mut engine = Engine {
        _input: input,
        _output: output,
        monitor: None,
        monitor_dev_id: None,
        shared,
        active_input_id,
        active_output_id,
        active_monitor_id: None,
        info,
        monitor_info: None,
    };
    if cfg.monitor_enabled {
        if let Err(e) = engine.sync_monitor(true, cfg.monitor_device.as_deref()) {
            engine.shared.report_monitor_error(e);
        }
    }
    Ok(engine)
}

// ---------------------------------------------------------------------------
// Feedback-loop safety helpers & optional local audible chimes
// ---------------------------------------------------------------------------
pub fn is_virtual_cable_output(name: &str) -> bool {
    let l = name.to_ascii_lowercase();
    l.contains("vb-audio") || l.contains("cable input") || l.contains("virtual cable")
}

/// Returns `true` if `input_name` and `output_name` form a VB-Audio Virtual Cable
/// self-feedback loop (routing CABLE Output back into VB-Audio Virtual Cable input).
pub fn is_feedback_loop_pair(input_name: &str, output_name: &str) -> bool {
    let inp = input_name.to_ascii_lowercase();
    let is_cable_in =
        inp.contains("cable output") || (inp.contains("vb-audio") && inp.contains("virtual cable"));
    is_cable_in && is_virtual_cable_output(output_name)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChimeKind {
    Muted,
    Unmuted,
    BypassOn,
    BypassOff,
}

fn render_chime_samples(kind: ChimeKind, sample_rate: u32) -> Vec<f32> {
    let sr = sample_rate.max(8_000) as f32;
    let (f1, f2) = match kind {
        ChimeKind::Unmuted => (523.25_f32, 783.99_f32), // rising C5 -> G5
        ChimeKind::Muted => (659.25_f32, 440.00_f32),   // falling E5 -> A4
        ChimeKind::BypassOn => (587.33_f32, 493.88_f32),
        ChimeKind::BypassOff => (493.88_f32, 587.33_f32),
    };
    let note_len = (sr * 0.068) as usize;
    let gap = (sr * 0.008) as usize;
    let total = note_len * 2 + gap;
    let mut out = vec![0.0_f32; total];
    let amp = 0.072_f32;
    let tau = std::f32::consts::TAU;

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
        },
        |_err| {},
        None,
    )
}

/// Play a gentle two-tone feedback chime on the user's preferred Monitor headphones
/// (or system default output). Never plays into a Virtual Cable so friends never hear it.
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
        let samples = render_chime_samples(kind, rate);
        let oc = cfg.config();
        let stream = match cfg.sample_format() {
            SampleFormat::F32 => build_chime_stream::<f32>(&dev, oc, samples, ch, gen_id),
            SampleFormat::I16 => build_chime_stream::<i16>(&dev, oc, samples, ch, gen_id),
            SampleFormat::I32 => build_chime_stream::<i32>(&dev, oc, samples, ch, gen_id),
            SampleFormat::U16 => build_chime_stream::<u16>(&dev, oc, samples, ch, gen_id),
            SampleFormat::U8 => build_chime_stream::<u8>(&dev, oc, samples, ch, gen_id),
            SampleFormat::F64 => build_chime_stream::<f64>(&dev, oc, samples, ch, gen_id),
            _ => return,
        };
        if let Ok(stream) = stream {
            if stream.play().is_ok() {
                for _ in 0..11 {
                    if CHIME_GEN.load(Ordering::Acquire) != gen_id {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(20));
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
    fn enumerate_audio_devices() {
        let (ins, outs) = list_devices();
        println!("Inputs ({}): {:?}", ins.len(), ins);
        println!("Outputs ({}): {:?}", outs.len(), outs);
    }
}
