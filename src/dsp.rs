//! Signal-processing building blocks. Everything here runs on the audio
//! thread at a fixed internal rate of 48 kHz in blocks of 480 samples (10 ms),
//! which is what RNNoise (nnnoiseless) needs.

use crate::settings::*;
use nnnoiseless::DenoiseState;

pub const SAMPLE_RATE: f32 = 48_000.0;
pub const BLOCK: usize = DenoiseState::FRAME_SIZE; // 480
pub const DFN3_DELAY: usize = dfn3_rs::ALGORITHM_DELAY; // 1440 (30 ms @ 48 kHz)
pub const FFT_SIZE: usize = 2048;

#[inline]
pub fn db_to_lin(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}
#[inline]
pub fn lin_to_db(x: f32) -> f32 {
    20.0 * x.max(1e-9).log10()
}
/// One-pole smoothing coefficient for a time constant in milliseconds.
#[inline]
fn coef(ms: f32) -> f32 {
    let samples = (ms.max(0.01) * 0.001 * SAMPLE_RATE).max(1.0);
    (-1.0 / samples).exp()
}

/// Linearly crossfade `dst` from `from` to `to` across one block (10 ms).
#[inline]
fn crossfade(dst: &mut [f32; BLOCK], from: &[f32; BLOCK], to: &[f32; BLOCK]) {
    let inv = 1.0 / BLOCK as f32;
    for i in 0..BLOCK {
        let t = i as f32 * inv;
        dst[i] = from[i] * (1.0 - t) + to[i] * t;
    }
}

// ---------------------------------------------------------------------------
// Biquad (RBJ audio-EQ cookbook), transposed direct form II
// ---------------------------------------------------------------------------
#[derive(Clone, Copy, Debug)]
pub struct Biquad {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    z1: f32,
    z2: f32,
}

impl Default for Biquad {
    fn default() -> Self {
        Self { b0: 1.0, b1: 0.0, b2: 0.0, a1: 0.0, a2: 0.0, z1: 0.0, z2: 0.0 }
    }
}

const DENORM_FLOOR: f32 = 1e-25;

/// Ultra-clean zero-latency 1st-order DC blocker (~6 Hz high-pass, `R = 0.9992`).
/// Strips constant USB ADC DC offsets (such as Razer/condenser interfaces sitting at -18 dBFS DC)
/// before neural denoisers, spectral noise-print learning, and input meters ever see the signal.
#[derive(Clone, Copy, Debug)]
pub struct DcBlocker {
    x1: f32,
    y1: f32,
    primed: bool,
}
impl Default for DcBlocker {
    fn default() -> Self {
        Self { x1: 0.0, y1: 0.0, primed: false }
    }
}
impl DcBlocker {
    pub fn reset(&mut self) {
        self.x1 = 0.0;
        self.y1 = 0.0;
        self.primed = false;
    }
    pub fn process_block(&mut self, block: &mut [f32; BLOCK]) {
        const R: f32 = 0.9992; // ~6.1 Hz @ 48 kHz: -0.01 dB at 40 Hz, -inf dB at DC
        for x in block.iter_mut() {
            let s = if x.is_finite() { *x } else { 0.0 };
            if !self.primed {
                // Seed x1 from the first sample so a large constant DC bias doesn't thump on startup.
                self.x1 = s;
                self.y1 = 0.0;
                self.primed = true;
                *x = 0.0;
                continue;
            }
            let y = s - self.x1 + R * self.y1;
            self.x1 = s;
            self.y1 = if y.is_finite() && y.abs() >= DENORM_FLOOR { y } else { 0.0 };
            *x = self.y1;
        }
    }
}

impl Biquad {
    /// Build directly from normalized coefficients (a0 = 1).
    pub fn from_coeffs(b0: f32, b1: f32, b2: f32, a1: f32, a2: f32) -> Self {
        Self { b0, b1, b2, a1, a2, z1: 0.0, z2: 0.0 }
    }
    fn set(&mut self, b0: f32, b1: f32, b2: f32, a0: f32, a1: f32, a2: f32) {
        self.b0 = b0 / a0;
        self.b1 = b1 / a0;
        self.b2 = b2 / a0;
        self.a1 = a1 / a0;
        self.a2 = a2 / a0;
    }
    fn w0(freq: f32) -> (f32, f32) {
        let f = if freq.is_finite() { freq.clamp(10.0, SAMPLE_RATE * 0.49) } else { 1000.0 };
        let w0 = 2.0 * std::f32::consts::PI * f / SAMPLE_RATE;
        (w0.cos(), w0.sin())
    }
    /// 1st-order bilinear lowpass (`|1 - (1-g)*H(w)| <= 1` at all frequencies — strictly passive split).
    pub fn lowpass_1p(&mut self, freq: f32) {
        let f = if freq.is_finite() { freq.clamp(10.0, SAMPLE_RATE * 0.49) } else { 150.0 };
        let k = (std::f32::consts::PI * f / SAMPLE_RATE).tan();
        self.set(k, k, 0.0, 1.0 + k, k - 1.0, 0.0);
    }
    /// 1st-order bilinear highpass (`|1 - (1-g)*H(w)| <= 1` at all frequencies — strictly passive split).
    pub fn highpass_1p(&mut self, freq: f32) {
        let f = if freq.is_finite() { freq.clamp(10.0, SAMPLE_RATE * 0.49) } else { 2400.0 };
        let k = (std::f32::consts::PI * f / SAMPLE_RATE).tan();
        self.set(1.0, -1.0, 0.0, 1.0 + k, k - 1.0, 0.0);
    }
    pub fn highpass(&mut self, freq: f32, q: f32) {
        let (c, s) = Self::w0(freq);
        let alpha = s / (2.0 * q.max(0.05));
        self.set((1.0 + c) / 2.0, -(1.0 + c), (1.0 + c) / 2.0, 1.0 + alpha, -2.0 * c, 1.0 - alpha);
    }
    pub fn lowpass(&mut self, freq: f32, q: f32) {
        let (c, s) = Self::w0(freq);
        let alpha = s / (2.0 * q.max(0.05));
        let omc = 1.0 - c;
        self.set(omc * 0.5, omc, omc * 0.5, 1.0 + alpha, -2.0 * c, 1.0 - alpha);
    }
    pub fn bandpass(&mut self, freq: f32, q: f32) {
        let (c, s) = Self::w0(freq);
        let alpha = s / (2.0 * q.max(0.05));
        self.set(alpha, 0.0, -alpha, 1.0 + alpha, -2.0 * c, 1.0 - alpha);
    }
    pub fn notch(&mut self, freq: f32, q: f32) {
        let (c, s) = Self::w0(freq);
        let alpha = s / (2.0 * q.max(0.05));
        self.set(1.0, -2.0 * c, 1.0, 1.0 + alpha, -2.0 * c, 1.0 - alpha);
    }
    pub fn peak(&mut self, freq: f32, q: f32, gain_db: f32) {
        let (c, s) = Self::w0(freq);
        let a = 10f32.powf(gain_db / 40.0);
        let alpha = s / (2.0 * q.max(0.05));
        self.set(1.0 + alpha * a, -2.0 * c, 1.0 - alpha * a, 1.0 + alpha / a, -2.0 * c, 1.0 - alpha / a);
    }
    pub fn low_shelf(&mut self, freq: f32, q: f32, gain_db: f32) {
        let (c, s) = Self::w0(freq);
        let a = 10f32.powf(gain_db / 40.0);
        let alpha = s / (2.0 * q.max(0.05));
        let sa = 2.0 * a.sqrt() * alpha;
        self.set(
            a * ((a + 1.0) - (a - 1.0) * c + sa),
            2.0 * a * ((a - 1.0) - (a + 1.0) * c),
            a * ((a + 1.0) - (a - 1.0) * c - sa),
            (a + 1.0) + (a - 1.0) * c + sa,
            -2.0 * ((a - 1.0) + (a + 1.0) * c),
            (a + 1.0) + (a - 1.0) * c - sa,
        );
    }
    pub fn high_shelf(&mut self, freq: f32, q: f32, gain_db: f32) {
        let (c, s) = Self::w0(freq);
        let a = 10f32.powf(gain_db / 40.0);
        let alpha = s / (2.0 * q.max(0.05));
        let sa = 2.0 * a.sqrt() * alpha;
        self.set(
            a * ((a + 1.0) + (a - 1.0) * c + sa),
            -2.0 * a * ((a - 1.0) + (a + 1.0) * c),
            a * ((a + 1.0) + (a - 1.0) * c - sa),
            (a + 1.0) - (a - 1.0) * c + sa,
            2.0 * ((a - 1.0) - (a + 1.0) * c),
            (a + 1.0) - (a - 1.0) * c - sa,
        );
    }
    #[inline]
    pub fn process(&mut self, x: f32) -> f32 {
        let y = self.b0 * x + self.z1;
        let z1 = self.b1 * x - self.a1 * y + self.z2;
        let z2 = self.b2 * x - self.a2 * y;
        if y.is_finite() && z1.is_finite() && z2.is_finite() {
            self.z1 = if z1.abs() < DENORM_FLOOR { 0.0 } else { z1 };
            self.z2 = if z2.abs() < DENORM_FLOOR { 0.0 } else { z2 };
            if y.abs() < DENORM_FLOOR { 0.0 } else { y }
        } else {
            self.z1 = 0.0;
            self.z2 = 0.0;
            0.0
        }
    }
    pub fn reset_state(&mut self) {
        self.z1 = 0.0;
        self.z2 = 0.0;
    }
    /// Magnitude response in dB at `freq` (used by the UI to draw curves).
    pub fn response_db(&self, freq: f32) -> f32 {
        let w = 2.0 * std::f64::consts::PI * freq as f64 / SAMPLE_RATE as f64;
        let (c1, s1) = (w.cos(), -w.sin());
        let (c2, s2) = ((2.0 * w).cos(), -(2.0 * w).sin());
        let (b0, b1, b2) = (self.b0 as f64, self.b1 as f64, self.b2 as f64);
        let (a1, a2) = (self.a1 as f64, self.a2 as f64);
        let nr = b0 + b1 * c1 + b2 * c2;
        let ni = b1 * s1 + b2 * s2;
        let dr = 1.0 + a1 * c1 + a2 * c2;
        let di = a1 * s1 + a2 * s2;
        let mag = ((nr * nr + ni * ni) / (dr * dr + di * di)).sqrt();
        (20.0 * mag.max(1e-12).log10()) as f32
    }
}

pub fn configure_eq_band(bq: &mut Biquad, band: &EqBand) {
    match band.kind {
        BandKind::LowShelf => bq.low_shelf(band.freq, band.q, band.gain_db),
        BandKind::Peak => bq.peak(band.freq, band.q, band.gain_db),
        BandKind::HighShelf => bq.high_shelf(band.freq, band.q, band.gain_db),
    }
}

// ---------------------------------------------------------------------------
// Noise suppression: Dual AI Engine (RNNoise Fast 10 ms + DeepFilterNet3 30 ms)
// ---------------------------------------------------------------------------
pub struct NoiseSuppressor {
    state: Box<DenoiseState<'static>>,
    rn_dirty: bool,
    dfn: Box<dfn3_rs::Denoiser>,
    active_engine: DenoiserEngine,
    last_dfn_atten_db: f32,
    scratch_in: [f32; BLOCK],
    scratch_out: [f32; BLOCK],
    /// Dry signal delayed by one frame so it lines up with RNNoise output.
    dry_delay: [f32; BLOCK],
    /// Smooth internal pre-RNNoise gain normalizer (1.0..=4.0, unity net gain) so quiet
    /// 10-inch distant speech enters RNNoise's 16-bit neural sweet spot. DeepFilterNet3 has
    /// built-in scale-invariant ERB/complex normalization and runs cleanly at unity gain.
    norm_gain: f32,
    prev_norm_gain: f32,
    /// 1-frame delayed `(g_start, g_end)` pair aligned to RNNoise's 10 ms (480-sample) delay.
    rn_delayed_pair: (f32, f32),
    /// 3-frame VAD history aligned to DeepFilterNet3's 30 ms output delay.
    dfn_vad_hist: [f32; 3],
    gate_gain: f32,
    vad_hold_blocks: usize,
    pub vad: f32,
    pub vad_valid: bool,
}

impl NoiseSuppressor {
    pub fn new(initial_engine: DenoiserEngine) -> Self {
        let mut dfn = Box::new(dfn3_rs::Denoiser::new());
        // Keep neural ERB masking continuous down to the mathematical LSNR floor (-15 dB)
        // instead of dfn3_rs's default -10 dB hard-zero cutoff, which chops soft syllables
        // and freezes decoder GRU/FIR states on quiet speech.
        dfn.set_thresholds(-15.0, 35.0, 25.0);
        // Pre-fault the embedded 5.26 MB model weights on the startup thread so the first live
        // audio frame never suffers a cold page-fault stall.
        let warm_in = [1e-4f32; BLOCK];
        let mut warm_out = [0.0f32; BLOCK];
        let _ = dfn.process(&warm_in, &mut warm_out);
        dfn.reset();
        Self {
            state: DenoiseState::new(),
            rn_dirty: false,
            dfn,
            active_engine: initial_engine,
            last_dfn_atten_db: -1.0,
            scratch_in: [0.0; BLOCK],
            scratch_out: [0.0; BLOCK],
            dry_delay: [0.0; BLOCK],
            norm_gain: 1.0,
            prev_norm_gain: 1.0,
            rn_delayed_pair: (1.0, 1.0),
            dfn_vad_hist: [0.0; 3],
            gate_gain: 1.0,
            vad_hold_blocks: 0,
            vad: 0.0,
            vad_valid: true,
        }
    }

    pub fn reset_buffers(&mut self) {
        if self.rn_dirty {
            self.state = DenoiseState::new();
            self.rn_dirty = false;
        }
        self.dry_delay.fill(0.0);
        self.dfn.reset();
        self.last_dfn_atten_db = -1.0;
        self.norm_gain = 1.0;
        self.prev_norm_gain = 1.0;
        self.rn_delayed_pair = (1.0, 1.0);
        self.dfn_vad_hist = [0.0; 3];
        self.gate_gain = 1.0;
        self.vad_hold_blocks = 0;
        self.vad = 0.0;
        self.vad_valid = true;
    }

    pub fn process(&mut self, block: &mut [f32; BLOCK], s: &NoiseSettings) {
        let switched = s.engine != self.active_engine;
        let pre_switch = if switched {
            self.active_engine = s.engine;
            self.reset_buffers();
            Some(*block)
        } else {
            None
        };

        // Max attenuation cap in dB combined with wet/dry blend
        let floor = if s.max_reduction_db >= 59.5 { 0.0 } else { db_to_lin(-s.max_reduction_db.clamp(0.0, 60.0)) };
        let wet_amt = s.strength.clamp(0.0, 1.0) * (1.0 - floor);
        let dry_amt = 1.0 - wet_amt;
        let inv_blk = 1.0 / BLOCK as f32;

        let ((g_out_start, g_out_end), gate_vad) = match s.engine {
            DenoiserEngine::RnNoise => {
                // Pre-RNNoise adaptive gain normalization (exact sample-matched unity net gain):
                // Quiet distant voices (-44 to -28 dBFS) get lifted up to +12 dB into RNNoise's
                // 16-bit neural sweet spot and scaled right back down at the 1-frame delay offset.
                let block_peak = block.iter().fold(0.0f32, |a, &x| a.max(x.abs()));
                let g_prev = self.prev_norm_gain;
                let g_in_start = if block_peak < 1e-4 {
                    self.norm_gain = 1.0 + (self.norm_gain - 1.0) * 0.96;
                    g_prev
                } else {
                    let safe_cap = (0.85 / block_peak).clamp(1.0, 4.0);
                    let desired = (0.24 / block_peak).clamp(1.0, 4.0);
                    if desired < self.norm_gain {
                        self.norm_gain = (self.norm_gain * 0.60 + desired * 0.40).min(safe_cap);
                    } else {
                        self.norm_gain = (self.norm_gain * 0.90 + desired * 0.10).min(safe_cap);
                    }
                    g_prev.min(safe_cap)
                };
                let g_curr = self.norm_gain;
                self.prev_norm_gain = g_curr;

                // nnnoiseless expects 16-bit sample scale; ramp input gain g_in_start -> g_curr
                // and unscale with the exact matching 1-frame-delayed pair.
                for (i, (d, x)) in self.scratch_in.iter_mut().zip(block.iter()).enumerate() {
                    let g_in = g_in_start + (g_curr - g_in_start) * (i as f32 * inv_blk);
                    *d = *x * g_in * 32768.0;
                }
                self.rn_dirty = true;
                self.vad = self.state.process_frame(&mut self.scratch_out, &self.scratch_in);
                self.vad_valid = true;
                let out_pair = self.rn_delayed_pair;
                self.rn_delayed_pair = (g_in_start, g_curr);
                (out_pair, self.vad)
            }
            DenoiserEngine::DeepFilterNet3 => {
                // dfn3_rs already applies scale-invariant 1-second ERB mean normalization and
                // complex unit normalization internally; pass unity-gain PCM so its running
                // noise mean and 5-frame complex FIR filter never see artificial gain pumping.
                for (d, x) in self.scratch_in.iter_mut().zip(block.iter()) {
                    *d = x.clamp(-1.0, 1.0);
                }
                let eff_atten_db = if wet_amt >= 0.999 {
                    100.0
                } else if wet_amt <= 0.001 {
                    0.0
                } else {
                    (-20.0 * (1.0 - wet_amt).log10()).clamp(0.0, 100.0)
                };
                if self.last_dfn_atten_db < 0.0 {
                    self.dfn.set_attenuation_limit(eff_atten_db);
                    self.last_dfn_atten_db = eff_atten_db;
                } else if (eff_atten_db - self.last_dfn_atten_db).abs() > 0.05 {
                    self.dfn
                        .set_attenuation_limit_smooth(eff_atten_db, std::time::Duration::from_millis(20));
                    self.last_dfn_atten_db = eff_atten_db;
                }
                let lsnr = self.dfn.process(&self.scratch_in, &mut self.scratch_out);
                // When eff_atten_db == 0, dfn3_rs sleeps and returns hardcoded -15 dB lsnr;
                // mark vad_valid = false so VAD gate stays open and Auto-Leveler falls back to RMS.
                self.vad_valid = eff_atten_db > 0.001;
                let live_vad = if self.vad_valid {
                    ((lsnr + 6.0) / 16.0).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let aligned_vad = self.dfn_vad_hist[0];
                self.dfn_vad_hist.copy_within(1.., 0);
                self.dfn_vad_hist[2] = live_vad;
                self.vad = if self.vad_valid { aligned_vad } else { 0.0 };
                ((1.0, 1.0), live_vad.max(aligned_vad))
            }
        };

        // Optional voice-activity gate with 250 ms hold so brief VAD dips on softer/distant
        // syllables never chop words.
        const VAD_HOLD_BLOCKS: usize = 25; // 250 ms @ 10 ms/block
        let target = if !s.vad_gate || !self.vad_valid {
            self.vad_hold_blocks = 0;
            1.0
        } else if gate_vad >= s.vad_threshold {
            self.vad_hold_blocks = VAD_HOLD_BLOCKS;
            1.0
        } else if self.vad_hold_blocks > 0 {
            self.vad_hold_blocks -= 1;
            1.0
        } else {
            0.0
        };
        let start = self.gate_gain;
        // Fast open (one 10 ms block), smooth natural close after hold expires
        let end = if target > start { target } else { start + (target - start) * 0.18 };
        self.gate_gain = end;

        match s.engine {
            DenoiserEngine::RnNoise => {
                for i in 0..BLOCK {
                    let t = i as f32 * inv_blk;
                    let g_unscale = g_out_start + (g_out_end - g_out_start) * t;
                    let wet = self.scratch_out[i] / (32768.0 * g_unscale);
                    let dry = self.dry_delay[i];
                    self.dry_delay[i] = block[i];
                    let g = start + (end - start) * t;
                    block[i] = (wet * wet_amt + dry * dry_amt) * g;
                }
            }
            DenoiserEngine::DeepFilterNet3 => {
                for i in 0..BLOCK {
                    let t = i as f32 * inv_blk;
                    let g = start + (end - start) * t;
                    block[i] = self.scratch_out[i] * g;
                }
            }
        }
        if let Some(prev_blk) = pre_switch {
            let now_blk = *block;
            crossfade(block, &prev_blk, &now_blk);
        }
    }
}

// ---------------------------------------------------------------------------
// De-Click: Short-window mouth-noise & sharp mechanical key-click softener (0 ms latency)
// ---------------------------------------------------------------------------
pub struct DeClicker {
    hp: Biquad,
    split_hp: Biquad,
    fast_env: f32,
    slow_env: f32,
    gain_db: f32,
    pub reduction_db: f32,
}
impl Default for DeClicker {
    fn default() -> Self {
        let mut hp = Biquad::default();
        hp.highpass(2400.0, std::f32::consts::FRAC_1_SQRT_2);
        let mut split_hp = Biquad::default();
        split_hp.highpass_1p(2400.0);
        Self { hp, split_hp, fast_env: 0.0, slow_env: 0.0, gain_db: 0.0, reduction_db: 0.0 }
    }
}
impl DeClicker {
    pub fn reset_state(&mut self) {
        self.hp.reset_state();
        self.split_hp.reset_state();
        self.fast_env = 0.0;
        self.slow_env = 0.0;
        self.gain_db = 0.0;
        self.reduction_db = 0.0;
    }
    pub fn process(&mut self, block: &mut [f32; BLOCK], s: &NoiseSettings) {
        if !s.declick_enabled || s.declick_amount <= 0.005 {
            if self.fast_env > 0.0 || self.slow_env > 0.0 || self.gain_db != 0.0 {
                self.reset_state();
            }
            return;
        }
        let amt = s.declick_amount.clamp(0.0, 1.0);
        let fast_att = coef(0.02);
        let fast_rel = coef(2.5);
        let slow_att = coef(18.0);
        let slow_rel = coef(50.0);
        let g_att = coef(0.03);
        let g_rel = coef(7.0);
        let floor_lin = db_to_lin(-58.0);
        let min_trigger_lin = db_to_lin(-48.0);
        // Crest-ratio threshold: spoken consonants rise with slow_env; <4 ms lip smacks & key ticks spike sharply
        let ratio_thresh = 5.5 - amt * 2.5;
        let max_red = -(6.0 + amt * 14.0);
        let slope = 0.9 + amt * 0.7;
        let mut max_cut = 0.0f32;

        for x in block.iter_mut() {
            let det_hi = self.hp.process(*x);
            let split_hi = self.split_hp.process(*x);
            let a = det_hi.abs();
            self.fast_env = a + (self.fast_env - a) * if a > self.fast_env { fast_att } else { fast_rel };
            self.slow_env = a + (self.slow_env - a) * if a > self.slow_env { slow_att } else { slow_rel };

            let base = self.slow_env.max(floor_lin);
            let ratio = self.fast_env / base;
            let target = if self.fast_env > min_trigger_lin && ratio > ratio_thresh {
                let over_db = lin_to_db(ratio / ratio_thresh);
                (-over_db * slope).max(max_red)
            } else {
                0.0
            };
            self.gain_db = target + (self.gain_db - target) * if target < self.gain_db { g_att } else { g_rel };
            if self.gain_db < -0.01 {
                let g = db_to_lin(self.gain_db);
                *x -= split_hi * (1.0 - g);
                max_cut = max_cut.min(self.gain_db);
            }
        }
        if self.fast_env < DENORM_FLOOR {
            self.fast_env = 0.0;
        }
        if self.slow_env < DENORM_FLOOR {
            self.slow_env = 0.0;
        }
        if self.gain_db.abs() < DENORM_FLOOR {
            self.gain_db = 0.0;
        }
        self.reduction_db = max_cut;
    }
}

// ---------------------------------------------------------------------------
// Unified 512-pt 50%-overlap STFT processor:
//   • Spectral Noise-Print Subtraction (ReaFIR-style static noise fingerprint)
//   • Room De-Reverb (frequency-weighted leaky late-reflection suppressor)
// Exact COLA sine analysis/synthesis window → 10.67 ms (STFT_N) latency when active, 0 ms when off.
// ---------------------------------------------------------------------------
pub const STFT_N: usize = 512;
pub const STFT_HOP: usize = STFT_N / 2; // 256 samples (5.33 ms @ 48 kHz)
const DEREV_DELAY_HOPS: usize = 4; // ~21.3 ms early-reflection boundary

/// Analyze a recorded quiet room clip (e.g. 2 seconds @ 48 kHz) into a 257-bin
/// spectral noise fingerprint suitable for `SpectralProcessor`.
pub fn learn_noise_profile(samples: &[f32]) -> Vec<f32> {
    let win: [f32; STFT_N] = std::array::from_fn(|n| (std::f32::consts::PI * n as f32 / STFT_N as f32).sin());
    let mut sum = vec![0.0f64; NOISE_PRINT_BINS];
    let mut sum_sq = vec![0.0f64; NOISE_PRINT_BINS];
    let mut re = [0.0f32; STFT_N];
    let mut im = [0.0f32; STFT_N];
    let mut frames = 0usize;

    let mut pos = 0usize;
    while pos + STFT_N <= samples.len() {
        // Remove per-frame DC before windowing so a USB ADC DC offset never leaks into bins 0..2.
        let frame_mean = samples[pos..pos + STFT_N].iter().copied().sum::<f32>() / STFT_N as f32;
        for i in 0..STFT_N {
            re[i] = (samples[pos + i] - frame_mean) * win[i];
            im[i] = 0.0;
        }
        fft_in_place(&mut re, &mut im);
        for k in 0..NOISE_PRINT_BINS {
            let mag = if k == 0 { 0.0 } else { (re[k] * re[k] + im[k] * im[k]).sqrt() as f64 };
            sum[k] += mag;
            sum_sq[k] += mag * mag;
        }
        frames += 1;
        pos += STFT_HOP;
    }
    if frames == 0 {
        return vec![0.0; NOISE_PRINT_BINS];
    }
    let nf = frames as f64;
    (0..NOISE_PRINT_BINS)
        .map(|k| {
            let mean = sum[k] / nf;
            let var = (sum_sq[k] / nf - mean * mean).max(0.0);
            // Mean + 0.85 * std captures steady hum/fan peaks cleanly without over-subtracting speech
            (mean + 0.85 * var.sqrt()) as f32
        })
        .collect()
}

/// Returns `true` when the 512-pt STFT stage (Noise-Print or De-Reverb) will actually process audio
/// and introduce `STFT_N` samples of latency.
pub fn spectral_is_active(s: &NoiseSettings, profile: Option<&[f32]>) -> bool {
    let has_prof = profile.is_some_and(|p| p.len() == NOISE_PRINT_BINS && p.iter().any(|&v| v > 1e-7));
    (s.noise_print_enabled && has_prof && s.noise_print_amount > 0.005)
        || (s.dereverb_enabled && s.dereverb_amount > 0.005)
}

pub struct SpectralProcessor {
    win: [f32; STFT_N],
    prev_in: [f32; STFT_HOP],
    in_q: Vec<f32>,
    out_q: Vec<f32>,
    ola_tail: [f32; STFT_HOP],
    re: [f32; STFT_N],
    im: [f32; STFT_N],
    profile: [f32; NOISE_PRINT_BINS],
    profile_gain_db: Option<f32>,
    has_profile: bool,
    gain_smooth: [f32; NOISE_PRINT_BINS],
    derev_weights: [f32; NOISE_PRINT_BINS],
    rev_delay: [[f32; NOISE_PRINT_BINS]; DEREV_DELAY_HOPS],
    rev_pos: usize,
    rev_late: [f32; NOISE_PRINT_BINS],
    was_active: bool,
    was_rev: bool,
}

impl Default for SpectralProcessor {
    fn default() -> Self {
        let win = std::array::from_fn(|n| (std::f32::consts::PI * n as f32 / STFT_N as f32).sin());
        let mut out_q = Vec::with_capacity(STFT_N * 3);
        out_q.resize(STFT_HOP, 0.0);
        // Frequency-weighted Room De-Reverb table:
        // Full strength on hollow/boxy room reflections (150 Hz - 3.5 kHz), gently tapered above
        // 3.5 kHz so crisp consonant diction ('t', 'k', 'f', 's') stays clear at 10+ inches.
        let derev_weights = std::array::from_fn(|k| {
            let hz = k as f32 * SAMPLE_RATE / STFT_N as f32;
            if hz < 150.0 {
                0.65 + 0.35 * (hz / 150.0)
            } else if hz <= 3500.0 {
                1.0
            } else {
                1.0 - 0.55 * ((hz - 3500.0) / 4500.0).clamp(0.0, 1.0)
            }
        });
        Self {
            win,
            prev_in: [0.0; STFT_HOP],
            in_q: Vec::with_capacity(STFT_N * 3),
            out_q,
            ola_tail: [0.0; STFT_HOP],
            re: [0.0; STFT_N],
            im: [0.0; STFT_N],
            profile: [0.0; NOISE_PRINT_BINS],
            profile_gain_db: None,
            has_profile: false,
            gain_smooth: [1.0; NOISE_PRINT_BINS],
            derev_weights,
            rev_delay: [[0.0; NOISE_PRINT_BINS]; DEREV_DELAY_HOPS],
            rev_pos: 0,
            rev_late: [0.0; NOISE_PRINT_BINS],
            was_active: false,
            was_rev: false,
        }
    }
}

impl SpectralProcessor {
    pub fn set_profile(&mut self, prof: Option<&[f32]>, profile_gain_db: Option<f32>) {
        if let Some(p) = prof {
            if p.len() == NOISE_PRINT_BINS {
                self.profile.copy_from_slice(p);
                // Never subtract DC (bin 0). If a legacy profile was learned with a large USB ADC
                // DC offset (bin 0 > 3.0), also clamp sine-window DC leakage in bins 1..=2 so
                // chest voice (90-190 Hz) isn't hollowed out.
                if self.profile[0] > 3.0 {
                    let cap = self.profile[3];
                    self.profile[1] = self.profile[1].min(cap);
                    self.profile[2] = self.profile[2].min(cap);
                }
                self.profile[0] = 0.0;
                self.profile_gain_db = profile_gain_db;
                self.has_profile = self.profile.iter().any(|&v| v > 1e-7);
                return;
            }
        }
        self.profile.fill(0.0);
        self.profile_gain_db = None;
        self.has_profile = false;
    }

    pub fn is_active(&self, s: &NoiseSettings) -> bool {
        (s.noise_print_enabled && self.has_profile && s.noise_print_amount > 0.005)
            || (s.dereverb_enabled && s.dereverb_amount > 0.005)
    }

    pub fn reset_state(&mut self) {
        self.prev_in.fill(0.0);
        self.in_q.clear();
        self.out_q.clear();
        self.out_q.resize(STFT_HOP, 0.0);
        self.ola_tail.fill(0.0);
        self.gain_smooth.fill(1.0);
        for d in &mut self.rev_delay {
            d.fill(0.0);
        }
        self.rev_pos = 0;
        self.rev_late.fill(0.0);
        self.was_active = false;
        self.was_rev = false;
    }

    fn reset_dereverb_state(&mut self) {
        for d in &mut self.rev_delay {
            d.fill(0.0);
        }
        self.rev_pos = 0;
        self.rev_late.fill(0.0);
    }

    pub fn process(&mut self, block: &mut [f32; BLOCK], s: &NoiseSettings, input_gain_db: f32) {
        let active = self.is_active(s);
        let fade_out = self.was_active && !active;
        if !active && !fade_out {
            return;
        }
        let fade_in = !self.was_active && active;
        let dry = if fade_in || fade_out { Some(*block) } else { None };
        self.was_active = active;

        self.in_q.extend_from_slice(block);
        let use_np = active && s.noise_print_enabled && self.has_profile && s.noise_print_amount > 0.005;
        let np_amt = s.noise_print_amount.clamp(0.0, 1.0);
        let np_alpha = 0.55 + np_amt * 1.15;
        let np_floor = db_to_lin(-(6.0 + np_amt * 24.0));
        // Scale learned noise-print magnitude to track any post-learning changes to Input Gain
        let np_gain_lin = self
            .profile_gain_db
            .map_or(1.0, |ref_db| db_to_lin(input_gain_db - ref_db));
        let np_power_scale = np_gain_lin * np_gain_lin * np_alpha;

        let use_rev = active && s.dereverb_enabled && s.dereverb_amount > 0.005;
        if !use_rev && self.was_rev {
            self.reset_dereverb_state();
        }
        self.was_rev = use_rev;
        let rev_amt = s.dereverb_amount.clamp(0.0, 1.0);
        let hop_ms = STFT_HOP as f32 * 1000.0 / SAMPLE_RATE;
        let rev_decay = (-hop_ms / s.dereverb_decay_ms.clamp(100.0, 800.0)).exp();
        let rev_inject = 1.0 - rev_decay;
        let rev_scale = 0.25 + rev_amt * 1.25;
        let rev_floor = db_to_lin(-(rev_amt * 15.0));

        while self.in_q.len() >= STFT_HOP {
            for i in 0..STFT_HOP {
                self.re[i] = self.prev_in[i] * self.win[i];
                let cur = self.in_q[i];
                self.re[STFT_HOP + i] = cur * self.win[STFT_HOP + i];
                self.prev_in[i] = cur;
            }
            self.in_q.drain(..STFT_HOP);
            self.im.fill(0.0);

            fft_in_place(&mut self.re, &mut self.im);

            let mut raw_g = [1.0f32; NOISE_PRINT_BINS];
            for (k, rg) in raw_g.iter_mut().enumerate() {
                if k == 0 {
                    *rg = 1.0;
                    continue;
                }
                let p_sig = self.re[k] * self.re[k] + self.im[k] * self.im[k];
                let mut g = 1.0f32;
                if use_np {
                    let p_noise = self.profile[k] * self.profile[k] * np_power_scale;
                    // Smooth soft-knee Wiener gain avoids metallic "musical noise" bubbles when
                    // stacked ahead of DeepFilterNet3 or RNNoise.
                    let snr = p_sig / (p_noise + 1e-12);
                    let g_np = ((snr - 1.0).max(0.0) / (snr + 0.30)).sqrt().clamp(np_floor, 1.0);
                    g *= g_np;
                }
                if use_rev {
                    let p_del = self.rev_delay[self.rev_pos][k];
                    self.rev_delay[self.rev_pos][k] = p_sig;
                    // Smooth unity-normalized leaky late-reverb estimator avoids trapping consonant spikes
                    // and prevents over-subtracting sustained dry vowels.
                    let rl = self.rev_late[k] * rev_decay + p_del * rev_inject;
                    self.rev_late[k] = if rl < DENORM_FLOOR { 0.0 } else { rl };
                    let w_rev = self.derev_weights[k];
                    let p_sub = self.rev_late[k] * rev_scale * w_rev;
                    let bin_floor = 1.0 - (1.0 - rev_floor) * w_rev;
                    let g_rev = ((p_sig - p_sub).max(0.0) / (p_sig + 1e-12)).sqrt().clamp(bin_floor, 1.0);
                    g *= g_rev;
                }
                *rg = g;
            }
            if use_rev {
                self.rev_pos = (self.rev_pos + 1) % DEREV_DELAY_HOPS;
            }

            // 3-bin frequency smoothing + temporal smoothing to prevent metallic musical noise
            for k in 0..NOISE_PRINT_BINS {
                let prev = raw_g[k.saturating_sub(1)];
                let next = raw_g[(k + 1).min(NOISE_PRINT_BINS - 1)];
                let f_smooth = 0.2 * prev + 0.6 * raw_g[k] + 0.2 * next;
                self.gain_smooth[k] = self.gain_smooth[k] * 0.52 + f_smooth * 0.48;
                let g = self.gain_smooth[k];
                self.re[k] *= g;
                self.im[k] *= g;
                if k > 0 && k < STFT_N / 2 {
                    self.re[STFT_N - k] *= g;
                    self.im[STFT_N - k] *= g;
                }
            }

            // Inverse FFT via conjugate trick: IFFT(X) = conj(FFT(conj(X))) / N
            for v in &mut self.im {
                *v = -*v;
            }
            fft_in_place(&mut self.re, &mut self.im);
            let inv_n = 1.0 / STFT_N as f32;
            for i in 0..STFT_HOP {
                let y = self.ola_tail[i] + self.re[i] * inv_n * self.win[i];
                self.out_q.push(y);
                self.ola_tail[i] = self.re[STFT_HOP + i] * inv_n * self.win[STFT_HOP + i];
            }
        }

        block.copy_from_slice(&self.out_q[..BLOCK]);
        self.out_q.drain(..BLOCK);
        if let Some(d) = dry {
            let wet = *block;
            if fade_in {
                crossfade(block, &d, &wet);
            } else {
                crossfade(block, &wet, &d);
                self.reset_state();
            }
        }
    }
}

// ---------------------------------------------------------------------------
// High-pass (12 or 24 dB/oct) + 50/60 Hz Power-Hum Notch + Dynamic De-Plosive
// ---------------------------------------------------------------------------
pub struct HighPass {
    stages: [Biquad; 2],
    hum: [Biquad; 3],
    steep: bool,
    hum_count: usize,
    plosive_lp: Biquad,
    plosive_split: Biquad,
    plosive_mid: Biquad,
    low_env: f32,
    mid_env: f32,
    plosive_gain_db: f32,
    pub deplosive_db: f32,
}
impl Default for HighPass {
    fn default() -> Self {
        let mut plosive_lp = Biquad::default();
        plosive_lp.lowpass(150.0, std::f32::consts::FRAC_1_SQRT_2);
        let mut plosive_split = Biquad::default();
        plosive_split.lowpass_1p(150.0);
        let mut plosive_mid = Biquad::default();
        plosive_mid.bandpass(900.0, 0.7);
        Self {
            stages: [Biquad::default(); 2],
            hum: [Biquad::default(); 3],
            steep: false,
            hum_count: 0,
            plosive_lp,
            plosive_split,
            plosive_mid,
            low_env: 0.0,
            mid_env: 0.0,
            plosive_gain_db: 0.0,
            deplosive_db: 0.0,
        }
    }
}
impl HighPass {
    pub fn configure(&mut self, s: &HighPassSettings) {
        self.steep = s.steep;
        if s.steep {
            // 4th-order Butterworth = two biquads with these Qs
            self.stages[0].highpass(s.freq, 0.541_196_1);
            self.stages[1].highpass(s.freq, 1.306_563);
        } else {
            self.stages[0].highpass(s.freq, std::f32::consts::FRAC_1_SQRT_2);
            self.stages[1] = Biquad::default();
        }
        if let Some(base) = s.hum_filter.base_hz() {
            let n = s.hum_harmonics.clamp(1, 3) as usize;
            self.hum_count = n;
            for (k, bq) in self.hum.iter_mut().enumerate() {
                if k < n {
                    bq.notch(base * (k + 1) as f32, 14.0);
                } else {
                    *bq = Biquad::default();
                }
            }
        } else {
            self.hum_count = 0;
            self.hum = [Biquad::default(); 3];
        }
    }
    pub fn reset_state(&mut self) {
        self.stages[0].reset_state();
        self.stages[1].reset_state();
        for bq in &mut self.hum {
            bq.reset_state();
        }
        self.plosive_lp.reset_state();
        self.plosive_split.reset_state();
        self.plosive_mid.reset_state();
        self.low_env = 0.0;
        self.mid_env = 0.0;
        self.plosive_gain_db = 0.0;
        self.deplosive_db = 0.0;
    }
    pub fn process(&mut self, block: &mut [f32; BLOCK], s: &HighPassSettings) {
        let do_deplosive = s.deplosive_enabled && s.deplosive_amount > 0.005;
        let amt = s.deplosive_amount.clamp(0.0, 1.0);
        let low_att = coef(1.0);
        let low_rel = coef(35.0);
        let mid_att = coef(2.0);
        let mid_rel = coef(40.0);
        let g_att = coef(1.2);
        let g_rel = coef(50.0);
        let low_thresh = db_to_lin(-34.0);
        let ratio_offset_db = 4.0 - amt * 3.0; // +4 dB gentle .. +1 dB sensitive
        let ratio_thresh_lin = db_to_lin(ratio_offset_db);
        let max_cut = -(6.0 + amt * 14.0);
        let mut worst = 0.0f32;

        for x in block.iter_mut() {
            let mut y = self.stages[0].process(*x);
            if self.steep {
                y = self.stages[1].process(y);
            }
            for i in 0..self.hum_count {
                y = self.hum[i].process(y);
            }

            if do_deplosive {
                let low = self.plosive_lp.process(y);
                let split_low = self.plosive_split.process(y);
                let la = low.abs();
                self.low_env = la + (self.low_env - la) * if la > self.low_env { low_att } else { low_rel };
                let ma = self.plosive_mid.process(y).abs();
                self.mid_env = ma + (self.mid_env - ma) * if ma > self.mid_env { mid_att } else { mid_rel };

                let target = if self.low_env > low_thresh && self.low_env > self.mid_env * ratio_thresh_lin {
                    let excess_db = (lin_to_db(self.low_env) - lin_to_db(self.mid_env)) - ratio_offset_db;
                    if excess_db > 0.0 {
                        (-excess_db * (0.85 + amt * 0.65)).max(max_cut)
                    } else {
                        0.0
                    }
                } else {
                    0.0
                };
                self.plosive_gain_db = target
                    + (self.plosive_gain_db - target) * if target < self.plosive_gain_db { g_att } else { g_rel };
                if self.plosive_gain_db < -0.01 {
                    let g = db_to_lin(self.plosive_gain_db);
                    y -= split_low * (1.0 - g);
                    worst = worst.min(self.plosive_gain_db);
                }
            }
            *x = y;
        }
        if do_deplosive {
            if self.low_env < DENORM_FLOOR {
                self.low_env = 0.0;
            }
            if self.mid_env < DENORM_FLOOR {
                self.mid_env = 0.0;
            }
            if self.plosive_gain_db.abs() < DENORM_FLOOR {
                self.plosive_gain_db = 0.0;
            }
        } else if self.low_env > 0.0 || self.mid_env > 0.0 || self.plosive_gain_db != 0.0 {
            self.plosive_lp.reset_state();
            self.plosive_split.reset_state();
            self.plosive_mid.reset_state();
            self.low_env = 0.0;
            self.mid_env = 0.0;
            self.plosive_gain_db = 0.0;
        }
        self.deplosive_db = worst;
    }
    pub fn response_db(&self, f: f32) -> f32 {
        self.stages[0].response_db(f)
            + self.stages[1].response_db(f)
            + self.hum[0].response_db(f)
            + self.hum[1].response_db(f)
            + self.hum[2].response_db(f)
    }
}

// ---------------------------------------------------------------------------
// Downward expander with Look-Ahead (0..=10 ms) & Hysteresis (open/close thresholds)
// ---------------------------------------------------------------------------
const EXP_MAX_LOOKAHEAD: usize = 481; // supports exact 0..=480 samples (0..=10.0 ms @ 48 kHz)

fn expander_transfer_at(in_db: f32, thresh_db: f32, ratio: f32, range_db: f32) -> f32 {
    let ratio = ratio.max(1.0);
    let red = if in_db < thresh_db {
        ((in_db - thresh_db) * (ratio - 1.0)).max(-range_db.abs())
    } else {
        0.0
    };
    in_db + red
}

pub fn expander_transfer_db(in_db: f32, s: &ExpanderSettings) -> f32 {
    expander_transfer_at(in_db, s.threshold_db, s.ratio, s.range_db)
}

pub fn expander_transfer_closed_db(in_db: f32, s: &ExpanderSettings) -> f32 {
    let close_thresh = s.threshold_db - s.hysteresis_db.clamp(0.0, 18.0);
    expander_transfer_at(in_db, close_thresh, s.ratio, s.range_db)
}

pub struct Expander {
    env: f32,
    gain_db: f32,
    hold_left: usize,
    is_open: bool,
    sc_hp: Biquad,
    sc_hpf_active: bool,
    delay: [f32; EXP_MAX_LOOKAHEAD],
    dpos: usize,
    pub reduction_db: f32,
    pub input_db: f32,
}
impl Default for Expander {
    fn default() -> Self {
        Self {
            env: 0.0,
            gain_db: 0.0,
            hold_left: 0,
            is_open: false,
            sc_hp: Biquad::default(),
            sc_hpf_active: false,
            delay: [0.0; EXP_MAX_LOOKAHEAD],
            dpos: 0,
            reduction_db: 0.0,
            input_db: -90.0,
        }
    }
}
impl Expander {
    pub fn configure(&mut self, s: &ExpanderSettings) {
        if s.sc_hpf_hz >= 20.0 {
            self.sc_hp.highpass(s.sc_hpf_hz.clamp(20.0, 250.0), std::f32::consts::FRAC_1_SQRT_2);
            self.sc_hpf_active = true;
        } else {
            self.sc_hpf_active = false;
            self.sc_hp.reset_state();
        }
    }
    pub fn reset_state(&mut self) {
        self.delay.fill(0.0);
        self.dpos = 0;
        self.sc_hp.reset_state();
        self.env = 0.0;
        self.hold_left = 0;
        self.is_open = false;
        self.gain_db = 0.0;
        self.reduction_db = 0.0;
    }
    pub fn process(&mut self, block: &mut [f32; BLOCK], s: &ExpanderSettings) {
        let det_att = coef(1.0);
        let det_rel = coef(20.0);
        let att = coef(s.attack_ms);
        let rel = coef(s.release_ms);
        let hold_samples = (s.hold_ms.max(0.0) * 0.001 * SAMPLE_RATE) as usize;
        let close_thresh = s.threshold_db - s.hysteresis_db.clamp(0.0, 18.0);
        let la = ((s.lookahead_ms.clamp(0.0, 10.0) * 0.001 * SAMPLE_RATE).round() as usize)
            .min(EXP_MAX_LOOKAHEAD - 1);
        let mut max_red = 0f32;
        let mut max_env = 0.0f32;
        for x in block.iter_mut() {
            // Detect on the UNDELAYED (optionally sidechain-HPF'd) sample so the expander opens
            // before consonants arrive and never chatters on low-frequency desk/fan rumble.
            let det = if self.sc_hpf_active { self.sc_hp.process(*x) } else { *x };
            let a = det.abs();
            let c = if a > self.env { det_att } else { det_rel };
            self.env = a + (self.env - a) * c;
            max_env = max_env.max(self.env);
            let lvl = lin_to_db(self.env);

            if lvl >= s.threshold_db {
                self.is_open = true;
                self.hold_left = hold_samples;
            } else if self.is_open {
                if lvl >= close_thresh {
                    self.hold_left = hold_samples;
                } else if self.hold_left > 0 {
                    self.hold_left -= 1;
                } else {
                    self.is_open = false;
                }
            }

            let target = if self.is_open {
                0.0
            } else {
                // While closed, attenuate relative to the Open threshold so noise inside
                // [close_thresh, threshold_db) stays attenuated until voice crosses threshold_db.
                expander_transfer_at(lvl, s.threshold_db, s.ratio, s.range_db) - lvl
            };
            // opening (gain going up) uses attack, closing uses release
            let c = if target > self.gain_db { att } else { rel };
            self.gain_db = target + (self.gain_db - target) * c;

            // Delay audio path by `la` samples
            self.delay[self.dpos] = *x;
            let read_idx = (self.dpos + EXP_MAX_LOOKAHEAD - la) % EXP_MAX_LOOKAHEAD;
            let delayed = self.delay[read_idx];
            self.dpos = (self.dpos + 1) % EXP_MAX_LOOKAHEAD;

            *x = if self.gain_db > -0.001 {
                delayed
            } else {
                delayed * db_to_lin(self.gain_db)
            };
            max_red = max_red.min(self.gain_db);
        }
        self.reduction_db = max_red;
        self.input_db = lin_to_db(max_env);
    }
}

// ---------------------------------------------------------------------------
// De-esser (split-band + voice-aware detection) + Smart De-Breath Attenuator
// ---------------------------------------------------------------------------
pub struct DeEsser {
    detector: Biquad,
    voice_ref: Biquad,
    split: Biquad,
    breath_bp: Biquad,
    voiced_lp: Biquad,
    env: f32,
    body_env: f32,
    gain_db: f32,
    breath_env: f32,
    voiced_env: f32,
    breath_confirm: usize,
    breath_gain_db: f32,
    pub reduction_db: f32,
    pub debreath_db: f32,
}
impl Default for DeEsser {
    fn default() -> Self {
        let mut breath_bp = Biquad::default();
        breath_bp.bandpass(2400.0, 0.65);
        let mut voiced_lp = Biquad::default();
        voiced_lp.lowpass(650.0, std::f32::consts::FRAC_1_SQRT_2);
        Self {
            detector: Biquad::default(),
            voice_ref: Biquad::default(),
            split: Biquad::default(),
            breath_bp,
            voiced_lp,
            env: 0.0,
            body_env: 0.0,
            gain_db: 0.0,
            breath_env: 0.0,
            voiced_env: 0.0,
            breath_confirm: 0,
            breath_gain_db: 0.0,
            reduction_db: 0.0,
            debreath_db: 0.0,
        }
    }
}
impl DeEsser {
    pub fn configure(&mut self, s: &DeEsserSettings) {
        self.detector.bandpass(s.freq, 2.0);
        // Tracks low-mid vocal body (< 2.2 kHz) so smart mode distinguishes true 's'/'sh'
        // sibilance from normal loud voiced vowels at any mic distance.
        self.voice_ref.lowpass((s.freq * 0.42).clamp(600.0, 2200.0), std::f32::consts::FRAC_1_SQRT_2);
        // Surgical constant-0dB-peak RBJ bandpass (Q = 1.6): `1 - (1 - g) * H(w)` stays strictly
        // passive (<= 0 dB) while leaving 1-4 kHz vocal clarity intact.
        self.split.bandpass(s.freq, 1.6);
    }
    pub fn reset_state(&mut self) {
        self.detector.reset_state();
        self.voice_ref.reset_state();
        self.split.reset_state();
        self.breath_bp.reset_state();
        self.voiced_lp.reset_state();
        self.env = 0.0;
        self.body_env = 0.0;
        self.gain_db = 0.0;
        self.breath_env = 0.0;
        self.voiced_env = 0.0;
        self.breath_confirm = 0;
        self.breath_gain_db = 0.0;
        self.reduction_db = 0.0;
        self.debreath_db = 0.0;
    }
    pub fn process(&mut self, block: &mut [f32; BLOCK], s: &DeEsserSettings) {
        let det_att = coef(0.5);
        let det_rel = coef(25.0);
        let body_att = coef(2.0);
        let body_rel = coef(35.0);
        let att = coef(0.8);
        let rel = coef(35.0);
        let det_thresh_lin = db_to_lin(s.threshold_db);
        let max_red_cap = -s.max_reduction_db.abs();

        // Smart De-Breath parameters (requires >= 45 ms of unvoiced airflow so word-initial
        // consonants like 'f', 'th', 'h', 'sh' are never clipped, while 150-600 ms inhales soften cleanly).
        let do_breath = !s.audition && s.debreath_enabled && s.debreath_amount > 0.005;
        let b_amt = s.debreath_amount.clamp(0.0, 1.0);
        let b_env_att = coef(4.0);
        let b_env_rel = coef(45.0);
        let v_env_att = coef(3.0);
        let v_env_rel = coef(65.0);
        let b_g_att = coef(18.0);
        let b_g_rel = coef(24.0);
        let b_min_lin = db_to_lin(-54.0);
        let b_max_lin = db_to_lin(-14.0);
        const BREATH_CONFIRM_SAMPLES: usize = 2160; // 45 ms @ 48 kHz
        let b_max_cut = -(4.0 + b_amt * 10.0); // -4 to -14 dB natural reduction

        let mut max_red = 0f32;
        let mut max_breath_red = 0f32;
        for x in block.iter_mut() {
            let side_sig = self.detector.process(*x);
            let side = side_sig.abs();
            let c = if side > self.env { det_att } else { det_rel };
            self.env = side + (self.env - side) * c;

            let body = self.voice_ref.process(*x).abs();
            let cb = if body > self.body_env { body_att } else { body_rel };
            self.body_env = body + (self.body_env - body) * cb;

            let target = if self.env > det_thresh_lin {
                let sib_db = lin_to_db(self.env);
                let over = sib_db - s.threshold_db;
                // Gentle 4 dB soft knee so mild sibilance isn't abruptly clamped
                let knee = 4.0;
                let eff_over = if over < knee {
                    (over * over) / (2.0 * knee)
                } else {
                    over - knee * 0.5
                };
                let weight = if s.smart_detect {
                    // Normal spoken vowels have body_db >> sib_db (ratio_db <= -12 dB -> weight 0);
                    // true 's'/'sh' sibilance pushes sib_db near or above body_db (ratio_db >= -4 dB -> weight 1).
                    let ratio_db = sib_db - lin_to_db(self.body_env);
                    ((ratio_db + 12.0) / 8.0).clamp(0.0, 1.0)
                } else {
                    1.0
                };
                (-eff_over * 0.85 * weight).max(max_red_cap)
            } else {
                0.0
            };
            let c = if target < self.gain_db { att } else { rel };
            self.gain_db = target + (self.gain_db - target) * c;
            let high = self.split.process(*x);
            if s.audition {
                *x = side_sig;
            } else if self.gain_db < -0.001 {
                let g = db_to_lin(self.gain_db);
                // perfect reconstruction when g == 1
                *x -= high * (1.0 - g);
            }
            max_red = max_red.min(self.gain_db);

            if do_breath {
                let b_sig = self.breath_bp.process(*x).abs();
                let v_sig = self.voiced_lp.process(*x).abs();
                self.breath_env = b_sig + (self.breath_env - b_sig) * if b_sig > self.breath_env { b_env_att } else { b_env_rel };
                self.voiced_env = v_sig + (self.voiced_env - v_sig) * if v_sig > self.voiced_env { v_env_att } else { v_env_rel };

                let in_level = self.breath_env > b_min_lin && self.breath_env < b_max_lin;
                let unvoiced = self.breath_env > self.voiced_env * 1.18;
                let broadband = self.breath_env >= self.env * 0.75;
                if in_level && unvoiced && broadband {
                    self.breath_confirm = self.breath_confirm.saturating_add(1).min(BREATH_CONFIRM_SAMPLES + 480);
                } else {
                    // Leaky decay tolerates micro-fluctuations inside a breath while clearing in ~11 ms on speech
                    self.breath_confirm = self.breath_confirm.saturating_sub(4);
                }
                let b_target = if self.breath_confirm >= BREATH_CONFIRM_SAMPLES {
                    b_max_cut
                } else {
                    0.0
                };
                self.breath_gain_db = b_target
                    + (self.breath_gain_db - b_target) * if b_target < self.breath_gain_db { b_g_att } else { b_g_rel };
                if self.breath_gain_db < -0.01 {
                    *x *= db_to_lin(self.breath_gain_db);
                    max_breath_red = max_breath_red.min(self.breath_gain_db);
                }
            }
        }
        if !do_breath && (self.breath_env > 0.0 || self.voiced_env > 0.0 || self.breath_gain_db != 0.0 || self.breath_confirm > 0) {
            self.breath_bp.reset_state();
            self.voiced_lp.reset_state();
            self.breath_env = 0.0;
            self.voiced_env = 0.0;
            self.breath_gain_db = 0.0;
            self.breath_confirm = 0;
        }
        self.reduction_db = max_red;
        self.debreath_db = max_breath_red;
    }
}

// ---------------------------------------------------------------------------
// Parametric EQ
// ---------------------------------------------------------------------------
#[derive(Default)]
pub struct Equalizer {
    bands: [Biquad; EQ_BANDS],
    clarity_bq: [Biquad; 3],
    clarity_active: bool,
    solo_bq: Biquad,
    last_solo: Option<u8>,
    was_solo: bool,
    dc_x1: f32,
    dc_y1: f32,
}
impl Equalizer {
    pub fn configure(&mut self, s: &EqSettings) {
        for (bq, b) in self.bands.iter_mut().zip(s.bands.iter()) {
            configure_eq_band(bq, b);
        }
        if s.clarity_enabled && s.clarity > 0.005 {
            let c = s.clarity.clamp(0.0, 1.0);
            // Broadcast distant-mic clarity voicing (0 ms latency):
            // 1) Scoop hollow desk/room mud around 320 Hz
            // 2) Lift consonant articulation & speech intelligibility around 3.2 kHz
            // 3) Add gentle open air sheen at 10.5 kHz (above harsh 6-8 kHz sibilance)
            self.clarity_bq[0].peak(320.0, 1.1, -2.5 * c);
            self.clarity_bq[1].peak(3200.0, 0.9, 3.8 * c);
            self.clarity_bq[2].high_shelf(10500.0, std::f32::consts::FRAC_1_SQRT_2, 2.0 * c);
            self.clarity_active = true;
        } else {
            self.clarity_bq = [Biquad::default(); 3];
            self.clarity_active = false;
        }
        if s.solo != self.last_solo {
            // Only reset solo filter state when entering or switching bands; keep state intact
            // when turning Solo OFF so the 10 ms fade-out crossfade stays continuous.
            if s.solo.is_some() {
                self.solo_bq.reset_state();
            }
            self.last_solo = s.solo;
        }
        if let Some(i) = s.solo {
            if let Some(b) = s.bands.get(i as usize) {
                self.solo_bq.bandpass(b.freq, b.q.clamp(0.7, 6.0));
            }
        }
    }
    pub fn reset_state(&mut self) {
        for bq in &mut self.bands {
            bq.reset_state();
        }
        for bq in &mut self.clarity_bq {
            bq.reset_state();
        }
        self.solo_bq.reset_state();
        self.was_solo = false;
        self.dc_x1 = 0.0;
        self.dc_y1 = 0.0;
    }
    pub fn response_db(&self, s: &EqSettings, f: f32) -> f32 {
        let mut db: f32 = self
            .bands
            .iter()
            .zip(s.bands.iter())
            .filter(|(_, b)| b.enabled)
            .map(|(bq, _)| bq.response_db(f))
            .sum();
        if self.clarity_active {
            for bq in &self.clarity_bq {
                db += bq.response_db(f);
            }
        }
        db
    }
    pub fn process(&mut self, block: &mut [f32; BLOCK], s: &EqSettings) {
        let solo_now = s.solo.is_some_and(|i| (i as usize) < EQ_BANDS);
        let pre = if solo_now || self.was_solo { Some(*block) } else { None };
        for (bq, b) in self.bands.iter_mut().zip(s.bands.iter()) {
            if !b.enabled || b.gain_db.abs() < 0.01 {
                bq.reset_state();
                continue;
            }
            for x in block.iter_mut() {
                *x = bq.process(*x);
            }
        }
        // Broadcast Vocal Clarity (de-mud + consonant presence + gentle air)
        if !solo_now && self.clarity_active {
            for x in block.iter_mut() {
                let mut y = self.clarity_bq[0].process(*x);
                y = self.clarity_bq[1].process(y);
                *x = self.clarity_bq[2].process(y);
            }
        }
        // Subtle broadcast Vocal Warmth / tube-tape even+odd harmonic saturation (unity small-signal gain)
        if !solo_now && s.warmth_enabled && s.warmth > 0.005 {
            let w = s.warmth.clamp(0.0, 1.0);
            let drive = 1.0 + w * 2.8;
            let bias = 0.14 * w;
            let bias_t = bias.tanh();
            let norm = 1.0 / (drive * (1.0 - bias_t * bias_t));
            for x in block.iter_mut() {
                let sat = ((*x * drive + bias).tanh() - bias_t) * norm;
                // 1-pole DC blocker (~19 Hz) removes any DC offset from asymmetric 2nd-harmonic saturation
                let y = sat - self.dc_x1 + 0.9975 * self.dc_y1;
                self.dc_x1 = sat;
                self.dc_y1 = if y.is_finite() && y.abs() >= DENORM_FLOOR { y } else { 0.0 };
                *x = self.dc_y1;
            }
        } else {
            self.dc_x1 = 0.0;
            self.dc_y1 = 0.0;
        }
        // Band solo: hear only the selected band region (click-free 10 ms crossfade in/out)
        if let Some(mut soloed) = pre {
            for x in soloed.iter_mut() {
                *x = self.solo_bq.process(*x);
            }
            let eqd = *block;
            match (self.was_solo, solo_now) {
                (false, true) => crossfade(block, &eqd, &soloed),
                (true, false) => {
                    crossfade(block, &soloed, &eqd);
                    self.solo_bq.reset_state();
                }
                _ => *block = soloed,
            }
        }
        self.was_solo = solo_now;
    }
}

// ---------------------------------------------------------------------------
// ITU-R BS.1770 loudness meter (K-weighted, momentary 400 ms + short-term 3 s)
// ---------------------------------------------------------------------------
pub struct LoudnessMeter {
    k1: Biquad,
    k2: Biquad,
    acc: f64,
    acc_n: usize,
    hist: [f64; 30],
    idx: usize,
    filled: usize,
    pub momentary: f32,
    pub short_term: f32,
}
impl Default for LoudnessMeter {
    fn default() -> Self {
        Self {
            // BS.1770 K-weighting coefficients for 48 kHz
            k1: Biquad::from_coeffs(1.535_124_9, -2.691_696_2, 1.198_392_8, -1.690_659_3, 0.732_480_8),
            k2: Biquad::from_coeffs(1.0, -2.0, 1.0, -1.990_047_5, 0.990_072_25),
            acc: 0.0,
            acc_n: 0,
            hist: [0.0; 30],
            idx: 0,
            filled: 0,
            momentary: -70.0,
            short_term: -70.0,
        }
    }
}
impl LoudnessMeter {
    fn to_lufs(ms: f64) -> f32 {
        if ms <= 1e-12 { -70.0 } else { ((-0.691 + 10.0 * ms.log10()) as f32).max(-70.0) }
    }
    pub fn process(&mut self, block: &[f32]) {
        for &x in block {
            let y = self.k2.process(self.k1.process(x)) as f64;
            self.acc += y * y;
            self.acc_n += 1;
            if self.acc_n >= 4800 {
                // one 100 ms slice
                self.hist[self.idx] = self.acc / self.acc_n as f64;
                self.idx = (self.idx + 1) % self.hist.len();
                self.filled = (self.filled + 1).min(self.hist.len());
                self.acc = 0.0;
                self.acc_n = 0;
                let n = self.hist.len();
                let mean_of = |count: usize, h: &[f64; 30], idx: usize| -> f64 {
                    let c = count.max(1);
                    (1..=c).map(|k| h[(idx + n - k) % n]).sum::<f64>() / c as f64
                };
                self.momentary = Self::to_lufs(mean_of(self.filled.min(4), &self.hist, self.idx));
                self.short_term = Self::to_lufs(mean_of(self.filled, &self.hist, self.idx));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Compressor (soft knee, feed-forward) + transfer curve helper
// ---------------------------------------------------------------------------
pub fn compressor_transfer_db(in_db: f32, s: &CompressorSettings) -> f32 {
    let r = s.ratio.max(1.0);
    let t = s.threshold_db;
    let w = s.knee_db.max(0.0);
    let d = in_db - t;
    let yd = if 2.0 * d < -w {
        in_db
    } else if w > 0.0 && 2.0 * d.abs() <= w {
        in_db + (1.0 / r - 1.0) * (d + w / 2.0).powi(2) / (2.0 * w)
    } else {
        t + d / r
    };
    yd + s.makeup_db
}

pub struct Compressor {
    gain_db: f32,
    env: f32,
    sc_hp: Biquad,
    sc_hpf_active: bool,
    leveler_gain_db: f32,
    lev_rms_sq: f32,
    lev_speech_frames: u8,
    lev_hold_frames: u8,
    lev_floor_db: f32,
    pub leveler_db: f32,
    pub reduction_db: f32,
    pub input_db: f32,
}
impl Default for Compressor {
    fn default() -> Self {
        Self {
            gain_db: 0.0,
            env: 0.0,
            sc_hp: Biquad::default(),
            sc_hpf_active: false,
            leveler_gain_db: 0.0,
            lev_rms_sq: 0.0,
            lev_speech_frames: 0,
            lev_hold_frames: 0,
            lev_floor_db: -60.0,
            leveler_db: 0.0,
            reduction_db: 0.0,
            input_db: -90.0,
        }
    }
}
impl Compressor {
    pub fn configure(&mut self, s: &CompressorSettings) {
        if s.sc_hpf_hz >= 20.0 {
            self.sc_hp.highpass(s.sc_hpf_hz.clamp(20.0, 250.0), std::f32::consts::FRAC_1_SQRT_2);
            self.sc_hpf_active = true;
        } else {
            self.sc_hpf_active = false;
            self.sc_hp.reset_state();
        }
    }
    pub fn reset_state(&mut self) {
        self.sc_hp.reset_state();
        self.env = 0.0;
        self.gain_db = 0.0;
        self.leveler_gain_db = 0.0;
        self.lev_rms_sq = 0.0;
        self.lev_speech_frames = 0;
        self.lev_hold_frames = 0;
        self.lev_floor_db = -60.0;
        self.leveler_db = 0.0;
        self.reduction_db = 0.0;
    }
    pub fn process(&mut self, block: &mut [f32; BLOCK], s: &CompressorSettings, vad_opt: Option<f32>, muted: bool) {
        // Stage 1: VAD-Gated Auto-Leveler (Vocal Rider) — smoothly rides gain during speech ONLY,
        // tuned to lift quiet 10-inch distant voices without boosting room noise or clicks.
        let prev_lev = self.leveler_gain_db;
        if s.leveler_enabled {
            let block_ms = block.iter().map(|x| x * x).sum::<f32>() / BLOCK as f32;
            let rms_db = lin_to_db(block_ms.sqrt());

            let (direct_speech, hold_ok) = if muted {
                (false, false)
            } else {
                match vad_opt {
                    Some(v) => (v >= 0.32 && rms_db > -60.0, v >= 0.18 && rms_db > -60.0),
                    None => {
                        // Track slow room-noise floor when RNNoise is disabled so steady room hum
                        // is never boosted even with a lower distant-voice threshold.
                        if rms_db < self.lev_floor_db {
                            self.lev_floor_db = self.lev_floor_db * 0.90 + rms_db * 0.10;
                        } else if rms_db < self.lev_floor_db + 7.5 {
                            self.lev_floor_db = self.lev_floor_db * 0.992 + rms_db * 0.008;
                        }
                        self.lev_floor_db = self.lev_floor_db.clamp(-80.0, -35.0);
                        let active = rms_db > -52.0 && rms_db > self.lev_floor_db + 7.5;
                        (active, rms_db > -54.0 && rms_db > self.lev_floor_db + 4.5)
                    }
                }
            };

            if direct_speech {
                self.lev_speech_frames = self.lev_speech_frames.saturating_add(1);
                self.lev_hold_frames = 15; // 150 ms hold across brief syllable dips
            } else if self.lev_hold_frames > 0 && hold_ok {
                self.lev_hold_frames -= 1;
            } else {
                self.lev_hold_frames = 0;
                self.lev_speech_frames = 0;
                self.lev_rms_sq = 0.0;
            }

            if direct_speech || (self.lev_hold_frames > 0 && hold_ok) {
                if self.lev_rms_sq <= 1e-10 {
                    self.lev_rms_sq = block_ms;
                } else {
                    self.lev_rms_sq = self.lev_rms_sq * 0.84 + block_ms * 0.16;
                }
                let smooth_rms_db = lin_to_db(self.lev_rms_sq.sqrt());
                // Predict post-compressor output level using the exact transfer curve so the
                // vocal rider converges accurately onto `leveler_target_lufs` regardless of ratio/makeup.
                let est_lufs = compressor_transfer_db(smooth_rms_db + self.leveler_gain_db, s);
                let err = s.leveler_target_lufs - est_lufs;
                if err < -1.0 {
                    // Immediate smooth downward cut on loud speech/shouts
                    let speed = s.leveler_speed.clamp(0.0, 1.0);
                    let max_step = 0.08 + speed * 0.24;
                    self.leveler_gain_db += err.max(-max_step);
                } else if err > 1.0 && self.lev_speech_frames >= 2 {
                    // Require >=20 ms confirmed speech before boosting so 10 ms clicks never nudge gain up
                    let speed = s.leveler_speed.clamp(0.0, 1.0);
                    let max_step = 0.04 + speed * 0.18;
                    self.leveler_gain_db += err.min(max_step);
                }
            }
            self.leveler_gain_db = self
                .leveler_gain_db
                .clamp(-s.leveler_max_cut_db.abs(), s.leveler_max_boost_db.abs());
        } else {
            self.lev_speech_frames = 0;
            self.lev_hold_frames = 0;
            self.lev_rms_sq = 0.0;
            if self.leveler_gain_db != 0.0 {
                // Smoothly return to 0 dB when toggled off
                self.leveler_gain_db *= 0.85;
                if self.leveler_gain_db.abs() < 0.01 {
                    self.leveler_gain_db = 0.0;
                }
            }
        }
        self.leveler_db = self.leveler_gain_db;
        if prev_lev.abs() > 0.001 || self.leveler_gain_db.abs() > 0.001 {
            let g0 = db_to_lin(prev_lev);
            let g1 = db_to_lin(self.leveler_gain_db);
            let inv = 1.0 / BLOCK as f32;
            for (i, x) in block.iter_mut().enumerate() {
                *x *= g0 + (g1 - g0) * (i as f32 * inv);
            }
        }

        // Stage 2: Soft-knee feed-forward compressor with optional Sidechain HPF
        let att = coef(s.attack_ms);
        let rel = coef(s.release_ms);
        let env_att = coef(1.0);
        let env_rel = coef(40.0);
        let makeup = s.makeup_db;
        let makeup_lin = db_to_lin(makeup);
        let knee_low_lin = db_to_lin(s.threshold_db - s.knee_db.max(0.0) * 0.5);
        let mut max_red = 0f32;
        let mut max_env = 0.0f32;
        for x in block.iter_mut() {
            let det = if self.sc_hpf_active { self.sc_hp.process(*x) } else { *x };
            let a = det.abs();
            let ec = if a > self.env { env_att } else { env_rel };
            self.env = a + (self.env - a) * ec;
            max_env = max_env.max(self.env);

            // Compute gain reduction from the smoothed envelope `self.env` (not raw zero-crossing
            // samples `a`) so vocals stay clean without waveform ripple distortion.
            let target = if self.env > knee_low_lin {
                let xd = lin_to_db(self.env);
                let yd_no_makeup = compressor_transfer_db(xd, s) - makeup;
                yd_no_makeup - xd
            } else {
                0.0
            };
            let c = if target < self.gain_db { att } else { rel };
            self.gain_db = target + (self.gain_db - target) * c;
            let gain_lin = if self.gain_db > -0.001 {
                makeup_lin
            } else {
                db_to_lin(self.gain_db) * makeup_lin
            };
            *x *= gain_lin;
            max_red = max_red.min(self.gain_db);
        }
        if self.env < DENORM_FLOOR {
            self.env = 0.0;
        }
        if self.gain_db.abs() < DENORM_FLOOR {
            self.gain_db = 0.0;
        }
        self.reduction_db = max_red;
        self.input_db = lin_to_db(max_env);
    }
}

// ---------------------------------------------------------------------------
// Look-ahead peak limiter (1.5 ms) with a final safety clip
// ---------------------------------------------------------------------------
pub const LIMITER_LOOKAHEAD: usize = 72; // 1.5 ms @ 48 kHz
const LOOKAHEAD: usize = LIMITER_LOOKAHEAD;
pub struct Limiter {
    delay: [f32; LOOKAHEAD],
    req: [f32; LOOKAHEAD],
    active_count: usize,
    pos: usize,
    gain: f32,
    pub reduction_db: f32,
}
impl Default for Limiter {
    fn default() -> Self {
        Self { delay: [0.0; LOOKAHEAD], req: [1.0; LOOKAHEAD], active_count: 0, pos: 0, gain: 1.0, reduction_db: 0.0 }
    }
}
impl Limiter {
    pub fn reset_state(&mut self) {
        self.delay.fill(0.0);
        self.req.fill(1.0);
        self.active_count = 0;
        self.pos = 0;
        self.gain = 1.0;
        self.reduction_db = 0.0;
    }
    pub fn process(&mut self, block: &mut [f32; BLOCK], s: &LimiterSettings) {
        let ceiling = db_to_lin(s.ceiling_db.min(0.0));
        let rel = coef(s.release_ms);
        let att = 1.0 - (-6.0 / LOOKAHEAD as f32).exp();
        let mut min_gain = 1f32;
        for x in block.iter_mut() {
            let a = x.abs();
            let old_req = self.req[self.pos];
            let new_req = if a > ceiling { ceiling / a } else { 1.0 };
            if old_req < 1.0 {
                self.active_count = self.active_count.saturating_sub(1);
            }
            if new_req < 1.0 {
                self.active_count += 1;
            }
            self.req[self.pos] = new_req;
            let delayed = self.delay[self.pos];
            self.delay[self.pos] = *x;
            self.pos = (self.pos + 1) % LOOKAHEAD;
            let win_min = if self.active_count == 0 {
                1.0
            } else {
                self.req.iter().copied().fold(1.0f32, f32::min)
            };
            // Keep `old_req` enforced through the exact sample `delayed` exits so release begins after the peak.
            let target = old_req.min(win_min);
            if target < self.gain {
                self.gain += (target - self.gain) * att;
            } else if self.gain < 0.99999 {
                self.gain = target + (self.gain - target) * rel;
            } else {
                self.gain = 1.0;
            }
            *x = (delayed * self.gain).clamp(-ceiling, ceiling);
            min_gain = min_gain.min(self.gain);
        }
        self.reduction_db = if min_gain >= 0.9999 { 0.0 } else { lin_to_db(min_gain) };
    }
}

// ---------------------------------------------------------------------------
// The full chain with click-free 10 ms crossfades on bypass, mute, & toggles
// ---------------------------------------------------------------------------
pub struct Chain {
    pub settings: ChainSettings,
    dc: DcBlocker,
    ns: NoiseSuppressor,
    declick: DeClicker,
    spectral: SpectralProcessor,
    hp: HighPass,
    exp: Expander,
    de: DeEsser,
    eq: Equalizer,
    comp: Compressor,
    lim: Limiter,
    was_bypass: bool,
    was_muted: bool,
    was_enabled: [bool; MODULE_COUNT],
    last_in_gain: f32,
    last_out_gain: f32,
}

#[derive(Default, Clone, Copy)]
pub struct ChainMeters {
    pub vad: f32,
    pub declick_db: f32,
    pub deplosive_db: f32,
    pub expander_db: f32,
    pub expander_in_db: f32,
    pub deesser_db: f32,
    pub debreath_db: f32,
    pub compressor_db: f32,
    pub compressor_in_db: f32,
    pub leveler_db: f32,
    pub limiter_db: f32,
}

fn mod_idx(k: ModuleKind) -> usize {
    match k {
        ModuleKind::NoiseSuppression => 0,
        ModuleKind::HighPass => 1,
        ModuleKind::Expander => 2,
        ModuleKind::DeEsser => 3,
        ModuleKind::Eq => 4,
        ModuleKind::Compressor => 5,
        ModuleKind::Limiter => 6,
    }
}

impl Chain {
    pub fn new(settings: ChainSettings) -> Self {
        let mut was_enabled = [false; MODULE_COUNT];
        for k in ModuleKind::ALL {
            was_enabled[mod_idx(k)] = settings.is_enabled(k);
        }
        let mut c = Self {
            settings,
            dc: DcBlocker::default(),
            ns: NoiseSuppressor::new(settings.noise.engine),
            declick: DeClicker::default(),
            spectral: SpectralProcessor::default(),
            hp: HighPass::default(),
            exp: Expander::default(),
            de: DeEsser::default(),
            eq: Equalizer::default(),
            comp: Compressor::default(),
            lim: Limiter::default(),
            was_bypass: settings.bypass,
            was_muted: settings.muted,
            was_enabled,
            last_in_gain: db_to_lin(settings.input_gain_db),
            last_out_gain: db_to_lin(settings.output_gain_db),
        };
        c.update(settings);
        c
    }

    pub fn set_noise_profile(&mut self, prof: Option<&[f32]>, profile_gain_db: Option<f32>) {
        self.spectral.set_profile(prof, profile_gain_db);
    }

    pub fn update(&mut self, s: ChainSettings) {
        self.settings = s;
        self.hp.configure(&s.highpass);
        self.exp.configure(&s.expander);
        self.de.configure(&s.deesser);
        self.eq.configure(&s.eq);
        self.comp.configure(&s.compressor);
    }

    fn run_module(&mut self, kind: ModuleKind, block: &mut [f32; BLOCK], s: &ChainSettings, m: &mut ChainMeters) {
        match kind {
            ModuleKind::NoiseSuppression => {
                // Soften ultra-short mouth/key clicks first, then run static Spectral Noise-Print
                // & De-Reverb before RNNoise / DeepFilterNet3 so neural suppression gets a cleaner input.
                self.declick.process(block, &s.noise);
                m.declick_db = self.declick.reduction_db;
                self.spectral.process(block, &s.noise, s.input_gain_db);
                self.ns.process(block, &s.noise);
                m.vad = self.ns.vad;
            }
            ModuleKind::HighPass => {
                self.hp.process(block, &s.highpass);
                m.deplosive_db = self.hp.deplosive_db;
            }
            ModuleKind::Expander => {
                self.exp.process(block, &s.expander);
                m.expander_db = self.exp.reduction_db;
                m.expander_in_db = self.exp.input_db;
            }
            ModuleKind::DeEsser => {
                self.de.process(block, &s.deesser);
                m.deesser_db = self.de.reduction_db;
                m.debreath_db = self.de.debreath_db;
            }
            ModuleKind::Eq => self.eq.process(block, &s.eq),
            ModuleKind::Compressor => {
                let vad_opt = (s.noise.enabled && self.ns.vad_valid).then_some(self.ns.vad);
                self.comp.process(block, &s.compressor, vad_opt, s.muted);
                m.compressor_db = self.comp.reduction_db;
                m.compressor_in_db = self.comp.input_db;
                m.leveler_db = self.comp.leveler_db;
            }
            ModuleKind::Limiter => {
                self.lim.process(block, &s.limiter);
                m.limiter_db = self.lim.reduction_db;
            }
        }
    }

    pub fn process(&mut self, block: &mut [f32; BLOCK]) -> ChainMeters {
        let s = self.settings;
        let inv = 1.0 / BLOCK as f32;

        // Smooth input gain ramp (click-free gain slider drags) + scrub any non-finite driver sample
        // at entry so NaN/Inf can never poison stateful downstream filters or neural denoisers.
        let in_g0 = self.last_in_gain;
        let in_g1 = db_to_lin(s.input_gain_db);
        self.last_in_gain = in_g1;
        for (i, x) in block.iter_mut().enumerate() {
            let s_in = if x.is_finite() { *x } else { 0.0 };
            *x = s_in * (in_g0 + (in_g1 - in_g0) * (i as f32 * inv));
        }

        let mut m = ChainMeters { expander_in_db: -90.0, compressor_in_db: -90.0, ..Default::default() };
        let dry_chain = *block;

        let need_wet = !s.bypass || !self.was_bypass;
        if !s.bypass && self.was_bypass {
            // Returning from bypass: flush stale delay lines / filter state so no old ghost audio leaks out.
            self.dc.reset();
            self.ns.reset_buffers();
            self.declick.reset_state();
            self.spectral.reset_state();
            self.hp.reset_state();
            self.exp.reset_state();
            self.de.reset_state();
            self.eq.reset_state();
            self.comp.reset_state();
            self.lim.reset_state();
        }
        if need_wet {
            // Strip any USB ADC DC offset on the wet path before neural denoisers, Noise-Print, or dynamics.
            self.dc.process_block(block);
            for kind in s.order {
                let idx = mod_idx(kind);
                let now_on = s.is_enabled(kind);
                let prev_on = self.was_enabled[idx];
                self.was_enabled[idx] = now_on;

                if now_on && prev_on {
                    self.run_module(kind, block, &s, &mut m);
                } else if now_on && !prev_on {
                    // Clear stale delay/filter memory from before the module was disabled
                    match kind {
                        ModuleKind::NoiseSuppression => {
                            self.ns.reset_buffers();
                            self.declick.reset_state();
                            self.spectral.reset_state();
                        }
                        ModuleKind::HighPass => self.hp.reset_state(),
                        ModuleKind::Expander => self.exp.reset_state(),
                        ModuleKind::DeEsser => self.de.reset_state(),
                        ModuleKind::Eq => self.eq.reset_state(),
                        ModuleKind::Compressor => self.comp.reset_state(),
                        ModuleKind::Limiter => self.lim.reset_state(),
                    }
                    let before = *block;
                    self.run_module(kind, block, &s, &mut m);
                    let after = *block;
                    crossfade(block, &before, &after);
                } else if !now_on && prev_on {
                    let before = *block;
                    self.run_module(kind, block, &s, &mut m);
                    let after = *block;
                    crossfade(block, &after, &before);
                }
            }
        } else {
            for kind in ModuleKind::ALL {
                self.was_enabled[mod_idx(kind)] = s.is_enabled(kind);
            }
        }

        // Bypass crossfade
        if s.bypass && !self.was_bypass {
            let wet = *block;
            crossfade(block, &wet, &dry_chain);
        } else if !s.bypass && self.was_bypass {
            let wet = *block;
            crossfade(block, &dry_chain, &wet);
        } else if s.bypass {
            *block = dry_chain;
        }
        self.was_bypass = s.bypass;

        // Smooth output gain + click-free mute ramp
        let out_g0 = self.last_out_gain * if self.was_muted { 0.0 } else { 1.0 };
        let out_g1 = db_to_lin(s.output_gain_db) * if s.muted { 0.0 } else { 1.0 };
        self.last_out_gain = db_to_lin(s.output_gain_db);
        self.was_muted = s.muted;

        for (i, x) in block.iter_mut().enumerate() {
            let g = out_g0 + (out_g1 - out_g0) * (i as f32 * inv);
            *x = (*x * g).clamp(-1.0, 1.0);
            if !x.is_finite() {
                *x = 0.0;
            }
        }
        m
    }
}

// ---------------------------------------------------------------------------
// 2048-point radix-2 FFT spectrum analyzer (run on the UI thread)
// ---------------------------------------------------------------------------
pub struct SpectrumAnalyzer {
    window: Vec<f32>,
    re: Vec<f32>,
    im: Vec<f32>,
    pub db: Vec<f32>,
    /// Instantaneous (no peak-decay) spectrum used by the spectrogram
    pub raw_db: Vec<f32>,
}

impl Default for SpectrumAnalyzer {
    fn default() -> Self {
        let window = (0..FFT_SIZE)
            .map(|i| 0.5 * (1.0 - (2.0 * std::f32::consts::PI * i as f32 / (FFT_SIZE - 1) as f32).cos()))
            .collect();
        Self {
            window,
            re: vec![0.0; FFT_SIZE],
            im: vec![0.0; FFT_SIZE],
            db: vec![-90.0; FFT_SIZE / 2],
            raw_db: vec![-90.0; FFT_SIZE / 2],
        }
    }
}

impl SpectrumAnalyzer {
    pub fn reset(&mut self) {
        self.db.fill(-90.0);
        self.raw_db.fill(-90.0);
    }

    pub fn update(&mut self, samples: &[f32; FFT_SIZE], decay: f32) {
        for i in 0..FFT_SIZE {
            self.re[i] = samples[i] * self.window[i];
            self.im[i] = 0.0;
        }
        fft_in_place(&mut self.re, &mut self.im);
        // Hann window coherent gain = 0.5; single-sided scale = 2 / (N * 0.5) = 4 / N
        let scale = 4.0 / FFT_SIZE as f32;
        for i in 0..(FFT_SIZE / 2) {
            let mag = (self.re[i] * self.re[i] + self.im[i] * self.im[i]).sqrt() * scale;
            let db = lin_to_db(mag).clamp(-90.0, 6.0);
            self.raw_db[i] = db;
            self.db[i] = if db > self.db[i] { db } else { (self.db[i] - decay).max(db) };
        }
    }
}

fn fft_in_place(re: &mut [f32], im: &mut [f32]) {
    let n = re.len();
    debug_assert!(n.is_power_of_two() && im.len() == n);
    // bit-reversal permutation
    let mut j = 0usize;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    // butterfly stages
    let mut len = 2;
    while len <= n {
        let half = len / 2;
        let ang = -2.0 * std::f32::consts::PI / len as f32;
        let (wlen_r, wlen_i) = (ang.cos(), ang.sin());
        for i in (0..n).step_by(len) {
            let (mut wr, mut wi) = (1.0f32, 0.0f32);
            for k in 0..half {
                let u_r = re[i + k];
                let u_i = im[i + k];
                let v_r = re[i + k + half] * wr - im[i + k + half] * wi;
                let v_i = re[i + k + half] * wi + im[i + k + half] * wr;
                re[i + k] = u_r + v_r;
                im[i + k] = u_i + v_i;
                re[i + k + half] = u_r - v_r;
                im[i + k + half] = u_i - v_i;
                let nwr = wr * wlen_r - wi * wlen_i;
                wi = wr * wlen_i + wi * wlen_r;
                wr = nwr;
            }
        }
        len <<= 1;
    }
}

// ---------------------------------------------------------------------------
// Streaming windowed-sinc resampler (16 taps, 256 interpolated phases, Blackman window).
// Adaptive instances allow tiny ratio nudges for clock-drift compensation.
// ---------------------------------------------------------------------------
const RS_TAPS: usize = 16;
const RS_HALF: usize = RS_TAPS / 2;
const RS_PHASES: usize = 256;

pub struct Resampler {
    nominal: f64,
    step: f64,
    pos: f64,
    hist: Vec<f32>,
    table: Vec<f32>,
    passthrough: bool,
}
impl Resampler {
    /// Fixed-ratio resampler (exact passthrough when rates match).
    pub fn new(from_rate: u32, to_rate: u32) -> Self {
        Self::build(from_rate, to_rate, false)
    }
    /// Resampler whose ratio can be nudged by `set_ratio_adjust` (never passthrough).
    pub fn new_adaptive(from_rate: u32, to_rate: u32) -> Self {
        Self::build(from_rate, to_rate, true)
    }
    fn build(from_rate: u32, to_rate: u32, adaptive: bool) -> Self {
        let nominal = from_rate.max(1) as f64 / to_rate.max(1) as f64;
        let passthrough = !adaptive && from_rate == to_rate;
        // Normalized cutoff (1.0 = input Nyquist); lower it when downsampling to prevent aliasing.
        let cutoff = (1.0 / nominal).min(1.0) * 0.92;
        let mut table = vec![0f32; (RS_PHASES + 1) * RS_TAPS];
        for p in 0..=RS_PHASES {
            let frac = p as f64 / RS_PHASES as f64;
            let row = &mut table[p * RS_TAPS..(p + 1) * RS_TAPS];
            let mut sum = 0.0f64;
            let mut vals = [0f64; RS_TAPS];
            for (k, v) in vals.iter_mut().enumerate() {
                let t = k as f64 + 1.0 - RS_HALF as f64 - frac;
                let x = std::f64::consts::PI * cutoff * t;
                let sinc = if x.abs() < 1e-9 { 1.0 } else { x.sin() / x };
                let u = (t / RS_HALF as f64).clamp(-1.0, 1.0);
                let w = 0.42 + 0.5 * (std::f64::consts::PI * u).cos() + 0.08 * (2.0 * std::f64::consts::PI * u).cos();
                *v = cutoff * sinc * w;
                sum += *v;
            }
            for (r, v) in row.iter_mut().zip(vals.iter()) {
                *r = (*v / sum.max(1e-9)) as f32;
            }
        }
        let mut hist = Vec::with_capacity(32_768);
        hist.resize(RS_HALF - 1, 0.0);
        Self { nominal, step: nominal, pos: (RS_HALF - 1) as f64, hist, table, passthrough }
    }
    /// Nudge the conversion ratio (e.g. 1.0005 = consume input 0.05% faster).
    pub fn set_ratio_adjust(&mut self, adj: f64) {
        if !self.passthrough && adj.is_finite() {
            self.step = self.nominal * adj.clamp(0.98, 1.02);
        }
    }
    /// Number of input samples buffered inside the resampler (adds to latency).
    pub fn pending(&self) -> usize {
        self.hist.len().saturating_sub(self.pos as usize)
    }
    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        if input.is_empty() {
            return;
        }
        if self.passthrough {
            out.extend_from_slice(input);
            return;
        }
        self.hist.extend_from_slice(input);
        while (self.pos as usize) + RS_HALF < self.hist.len() {
            let i = self.pos as usize;
            let frac = self.pos - i as f64;
            let pf = frac * RS_PHASES as f64;
            let p = (pf as usize).min(RS_PHASES - 1);
            let t = (pf - p as f64) as f32;
            let r0 = &self.table[p * RS_TAPS..(p + 1) * RS_TAPS];
            let r1 = &self.table[(p + 1) * RS_TAPS..(p + 2) * RS_TAPS];
            let src = &self.hist[i + 1 - RS_HALF..i + 1 + RS_HALF];
            let mut acc = 0f32;
            for k in 0..RS_TAPS {
                acc += src[k] * (r0[k] + (r1[k] - r0[k]) * t);
            }
            out.push(acc);
            self.pos += self.step;
        }
        let consumed = (self.pos as usize).saturating_sub(RS_HALF - 1).min(self.hist.len());
        self.hist.drain(..consumed);
        self.pos -= consumed as f64;
    }
}

// ---------------------------------------------------------------------------
// Smart Auto-Calibrate 2.0: Offline 48 kHz Spectral & Time-Domain Analyzer
// ---------------------------------------------------------------------------
/// Initial settling window skipped during quiet capture so the mouse click from
/// pressing "Calibrate" never inflates the measured room noise floor or noise-print.
pub const CALIB_SETTLE_SAMPLES: usize = (SAMPLE_RATE as usize * 3) / 10; // 300 ms = 14,400 samples

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MicDistance {
    Close,
    Desk,
    Far,
}

impl MicDistance {
    pub fn label(self) -> &'static str {
        match self {
            MicDistance::Close => "Close (2–4 in)",
            MicDistance::Desk => "Desk (4–8 in)",
            MicDistance::Far => "Far (8–12+ in)",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CalibSelection {
    pub gain_dynamics: bool,
    pub noise_cleanup: bool,
    pub hpf_hum_plosive: bool,
    pub deesser_clarity: bool,
}

impl Default for CalibSelection {
    fn default() -> Self {
        Self {
            gain_dynamics: true,
            noise_cleanup: true,
            hpf_hum_plosive: true,
            deesser_clarity: true,
        }
    }
}

#[derive(Clone, Debug)]
pub struct CalibAnalysis {
    pub noise_db: f32,
    pub voice_db: f32,
    pub peak_db: f32,
    pub snr_db: f32,
    pub distance: MicDistance,
    pub hardware_clipped: bool,
    pub detected_hum: HumFilter,
    pub detected_hum_harmonics: u8,
    pub voice_f0_hz: Option<f32>,
    pub plosives_detected: bool,
    pub sibilance_hz: Option<f32>,
    pub mud_ratio_db: f32,
    pub noise_profile: Option<Vec<f32>>,
    pub recommend_noise_print: bool,
    pub proposed: ChainSettings,
}

impl CalibAnalysis {
    /// Apply only the user-selected categories from `self.proposed` onto `target`.
    pub fn apply_selected(&self, target: &mut ChainSettings, sel: CalibSelection) {
        if sel.gain_dynamics {
            target.input_gain_db = self.proposed.input_gain_db;
            target.expander = self.proposed.expander;
            target.compressor = self.proposed.compressor;
        }
        if sel.noise_cleanup {
            target.noise = self.proposed.noise;
        }
        if sel.hpf_hum_plosive {
            target.highpass = self.proposed.highpass;
        }
        if sel.deesser_clarity {
            target.deesser.enabled = self.proposed.deesser.enabled;
            target.deesser.freq = self.proposed.deesser.freq;
            let gain_delta = if !sel.gain_dynamics && self.sibilance_hz.is_some() {
                target.input_gain_db - self.proposed.input_gain_db
            } else {
                0.0
            };
            target.deesser.threshold_db = (self.proposed.deesser.threshold_db + gain_delta).clamp(-60.0, 0.0);
            target.deesser.smart_detect = self.proposed.deesser.smart_detect;
            target.deesser.debreath_enabled = self.proposed.deesser.debreath_enabled;
            target.deesser.debreath_amount = self.proposed.deesser.debreath_amount;
            target.eq.enabled = self.proposed.eq.enabled;
            target.eq.clarity_enabled = self.proposed.eq.clarity_enabled;
            target.eq.clarity = self.proposed.eq.clarity;
        }
        target.sanitize();
    }
}

fn percentile_sorted(sorted: &[f32], num: usize, den: usize) -> f32 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = (sorted.len() * num / den).min(sorted.len() - 1);
    sorted[idx]
}

fn median_of(vals: &mut [f32]) -> f32 {
    if vals.is_empty() {
        return 0.0;
    }
    vals.sort_by(|a, b| a.total_cmp(b));
    vals[vals.len() / 2]
}

/// Measure how prominently a narrowband tonal peak at `target_hz` stands out above its
/// neighboring spectrum bins (returns `(prominence_db, peak_db)`).
fn tonal_prominence_db(avg_mag: &[f32], bin_hz: f32, target_hz: f32) -> (f32, f32) {
    let center = (target_hz / bin_hz).round() as usize;
    if center < 5 || center + 5 >= avg_mag.len() {
        return (0.0, -90.0);
    }
    let peak = avg_mag[center - 1].max(avg_mag[center]).max(avg_mag[center + 1]);
    let mut flank = [
        avg_mag[center - 5],
        avg_mag[center - 4],
        avg_mag[center - 3],
        avg_mag[center + 3],
        avg_mag[center + 4],
        avg_mag[center + 5],
    ];
    let med = median_of(&mut flank).max(1e-7);
    let peak_db = lin_to_db(peak);
    let prom_db = lin_to_db(peak / med);
    (prom_db, peak_db)
}

/// Run a full spectral and time-domain calibration analysis on raw 48 kHz mono pre-gain captures
/// from the Quiet Room phase and the Active Speech phase.
pub fn analyze_calibration(
    raw_quiet: &[f32],
    raw_voice: &[f32],
    clipped_samples: usize,
    base: &ChainSettings,
) -> Result<CalibAnalysis, String> {
    // Skip the first 300 ms of quiet audio so mouse clicks / hand release don't skew measurements.
    let quiet = if raw_quiet.len() > CALIB_SETTLE_SAMPLES + 2048 {
        &raw_quiet[CALIB_SETTLE_SAMPLES..]
    } else {
        raw_quiet
    };

    // 1. Quiet Room Floor (70th percentile of DC-removed 2048-sample frames — immune to brief bumps & USB ADC DC bias)
    let mut quiet_rms_dbs: Vec<f32> = Vec::new();
    let mut pos = 0;
    while pos + FFT_SIZE <= quiet.len() {
        let fr = &quiet[pos..pos + FFT_SIZE];
        let dc = fr.iter().copied().sum::<f32>() / FFT_SIZE as f32;
        let rms = (fr.iter().map(|&x| { let d = x - dc; d * d }).sum::<f32>() / FFT_SIZE as f32).sqrt();
        let db = lin_to_db(rms);
        if db > -89.5 {
            quiet_rms_dbs.push(db);
        }
        pos += FFT_SIZE / 2;
    }
    quiet_rms_dbs.sort_by(|a, b| a.total_cmp(b));
    let noise_db = if quiet_rms_dbs.is_empty() {
        -68.0
    } else {
        percentile_sorted(&quiet_rms_dbs, 70, 100).clamp(-80.0, -25.0)
    };

    // 2. Spectral Noise-Print capture (reuses the exact 2s quiet audio!)
    let noise_profile = if quiet.len() >= 1024 {
        let p = learn_noise_profile(quiet);
        p.iter().any(|&v| v > 1e-7).then_some(p)
    } else {
        None
    };

    // 3. High-Resolution 16,384-pt FFT (2.93 Hz/bin) on Quiet Audio for 50 Hz / 60 Hz Power Hum
    //    plus steady tonal fan/coil whine detection.
    const HUM_FFT: usize = 16_384;
    let mut detected_hum = HumFilter::Off;
    let mut detected_hum_harmonics: u8 = 3;
    let mut tonal_whine = false;
    if quiet.len() >= HUM_FFT {
        let win: Vec<f32> = (0..HUM_FFT)
            .map(|i| 0.5 * (1.0 - (std::f32::consts::TAU * i as f32 / (HUM_FFT - 1) as f32).cos()))
            .collect();
        let mut re = vec![0.0f32; HUM_FFT];
        let mut im = vec![0.0f32; HUM_FFT];
        let mut avg_mag = vec![0.0f32; HUM_FFT / 2];
        let scale = 4.0 / HUM_FFT as f32;
        let mut frames = 0usize;
        let mut p = 0;
        while p + HUM_FFT <= quiet.len() {
            let slice = &quiet[p..p + HUM_FFT];
            let dc = slice.iter().copied().sum::<f32>() / HUM_FFT as f32;
            for i in 0..HUM_FFT {
                re[i] = (slice[i] - dc) * win[i];
                im[i] = 0.0;
            }
            fft_in_place(&mut re, &mut im);
            for i in 0..(HUM_FFT / 2) {
                avg_mag[i] += (re[i] * re[i] + im[i] * im[i]).sqrt() * scale;
            }
            frames += 1;
            p += HUM_FFT / 2;
        }
        if frames > 0 {
            let inv = 1.0 / frames as f32;
            for v in &mut avg_mag {
                *v *= inv;
            }
            let bin_hz = SAMPLE_RATE / HUM_FFT as f32;
            let score_hum = |base_hz: f32| -> (f32, u8) {
                let (p1, lvl1) = tonal_prominence_db(&avg_mag, bin_hz, base_hz);
                if p1 < 10.0 || lvl1 < -66.0 {
                    return (0.0, 0);
                }
                let (p2, lvl2) = tonal_prominence_db(&avg_mag, bin_hz, base_hz * 2.0);
                let (p3, lvl3) = tonal_prominence_db(&avg_mag, bin_hz, base_hz * 3.0);
                let mut harm = 1u8;
                let mut total = p1;
                if p2 >= 8.0 && lvl2 >= -70.0 {
                    harm = 2;
                    total += p2 * 0.5;
                }
                if p3 >= 8.0 && lvl3 >= -72.0 {
                    harm = 3;
                    total += p3 * 0.35;
                }
                (total, harm)
            };
            let (s50, h50) = score_hum(50.0);
            let (s60, h60) = score_hum(60.0);
            if s60 > s50 && s60 >= 10.0 {
                detected_hum = HumFilter::Hz60;
                detected_hum_harmonics = h60;
            } else if s50 > s60 && s50 >= 10.0 {
                detected_hum = HumFilter::Hz50;
                detected_hum_harmonics = h50;
            }

            // Scan 200..=8000 Hz for sharp steady tonal whine (GPU coil whine, noisy fan bearing)
            let lo_b = (200.0 / bin_hz).ceil() as usize;
            let hi_b = ((8000.0 / bin_hz).floor() as usize).min(avg_mag.len().saturating_sub(6));
            for b in lo_b..hi_b {
                let hz = b as f32 * bin_hz;
                // Ignore harmonics of detected power hum (those are handled cleanly by the notch)
                if let Some(hb) = detected_hum.base_hz() {
                    let rem = hz % hb;
                    if rem < 8.0 || (hb - rem) < 8.0 {
                        continue;
                    }
                }
                if avg_mag[b] > db_to_lin(-58.0) && avg_mag[b] >= avg_mag[b - 1] && avg_mag[b] >= avg_mag[b + 1] {
                    let (prom, _) = tonal_prominence_db(&avg_mag, bin_hz, hz);
                    if prom >= 13.0 {
                        tonal_whine = true;
                        break;
                    }
                }
            }
        }
    }
    let recommend_noise_print = noise_profile.is_some() && (noise_db > -55.0 || tonal_whine);

    // 4. Active Speech Time-Domain + 2048-pt Spectral Voice Analysis
    let win2k: Vec<f32> = (0..FFT_SIZE)
        .map(|i| 0.5 * (1.0 - (std::f32::consts::TAU * i as f32 / (FFT_SIZE - 1) as f32).cos()))
        .collect();
    let mut re = vec![0.0f32; FFT_SIZE];
    let mut im = vec![0.0f32; FFT_SIZE];
    let scale2k = 4.0 / FFT_SIZE as f32;
    let bin2k_hz = SAMPLE_RATE / FFT_SIZE as f32;
    let speech_gate_db = (noise_db + 5.0).max(-62.0);

    let mut voice_rms_dbs: Vec<f32> = Vec::new();
    let mut voice_peak_dbs: Vec<f32> = Vec::new();
    let mut f0_samples: Vec<f32> = Vec::new();
    let mut sib_levels_db: Vec<f32> = Vec::new();
    let mut mud_diffs_db: Vec<f32> = Vec::new();
    let mut sib_weighted_hz = 0.0f64;
    let mut sib_weight_sum = 0.0f64;
    let mut plosive_strong = 0usize;
    let mut plosive_moderate = 0usize;
    let mut raw_clip_count = clipped_samples;
    let mut raw_clip_consec_hit = clipped_samples >= 3;

    if clipped_samples == 0 {
        let mut run = 0usize;
        for &s in raw_voice {
            if s.abs() >= 0.995 {
                run += 1;
                raw_clip_count += 1;
                if run >= 3 {
                    raw_clip_consec_hit = true;
                }
            } else {
                run = 0;
            }
        }
    }

    let mut pos = 0;
    while pos + FFT_SIZE <= raw_voice.len() {
        let fr = &raw_voice[pos..pos + FFT_SIZE];
        let dc = fr.iter().copied().sum::<f32>() / FFT_SIZE as f32;
        let mut sq = 0.0f32;
        let mut pk = 0.0f32;
        for &s in fr {
            let d = s - dc;
            let a = s.abs();
            sq += d * d;
            if a > pk {
                pk = a;
            }
        }
        let f_rms_db = lin_to_db((sq / FFT_SIZE as f32).sqrt());
        if f_rms_db > speech_gate_db {
            voice_rms_dbs.push(f_rms_db);
            voice_peak_dbs.push(lin_to_db(pk));

            for i in 0..FFT_SIZE {
                re[i] = (fr[i] - dc) * win2k[i];
                im[i] = 0.0;
            }
            fft_in_place(&mut re, &mut im);

            let band_rms_db = |lo_hz: f32, hi_hz: f32, re: &[f32], im: &[f32]| -> f32 {
                let b0 = ((lo_hz / bin2k_hz).floor() as usize).max(1);
                let b1 = ((hi_hz / bin2k_hz).ceil() as usize).min(FFT_SIZE / 2 - 1);
                let mut e = 0.0f32;
                for k in b0..=b1 {
                    let m = (re[k] * re[k] + im[k] * im[k]).sqrt() * scale2k;
                    e += m * m;
                }
                // Parseval RMS normalization across single-sided Hann bins (~0.5 factor)
                lin_to_db((e * 0.5).sqrt())
            };

            let sub_low_db = band_rms_db(30.0, 150.0, &re, &im);
            let body_db = band_rms_db(150.0, 1500.0, &re, &im);
            let mud_db = band_rms_db(220.0, 450.0, &re, &im);
            let mid_db = band_rms_db(500.0, 1500.0, &re, &im);
            let pres_db = band_rms_db(2000.0, 4500.0, &re, &im);
            let sib_db = band_rms_db(4500.0, 10_500.0, &re, &im);

            // Plosive air-blast burst check
            let low_excess = sub_low_db - mid_db;
            if sub_low_db > -28.0 && low_excess >= 7.0 {
                plosive_strong += 1;
            } else if sub_low_db > -30.0 && low_excess >= 5.0 {
                plosive_moderate += 1;
            }

            // Voiced frames: track lowest vocal fundamental F0 & room mud ratio
            if body_db > -46.0 && body_db > sib_db + 3.0 {
                mud_diffs_db.push(mud_db - pres_db);

                let b_lo = ((85.0 / bin2k_hz).round() as usize).max(2);
                let b_f0_hi = ((260.0 / bin2k_hz).round() as usize).min(FFT_SIZE / 2 - 2);
                let b_ref_hi = ((600.0 / bin2k_hz).round() as usize).min(FFT_SIZE / 2 - 2);
                let mut ref_pk = 0.0f32;
                for k in b_lo..=b_ref_hi {
                    let m = (re[k] * re[k] + im[k] * im[k]).sqrt() * scale2k;
                    if m > ref_pk {
                        ref_pk = m;
                    }
                }
                if ref_pk > 1e-6 {
                    let min_f0_mag = ref_pk * db_to_lin(-14.0);
                    for k in b_lo..=b_f0_hi {
                        let m = (re[k] * re[k] + im[k] * im[k]).sqrt() * scale2k;
                        let m_l = (re[k - 1] * re[k - 1] + im[k - 1] * im[k - 1]).sqrt() * scale2k;
                        let m_r = (re[k + 1] * re[k + 1] + im[k + 1] * im[k + 1]).sqrt() * scale2k;
                        if m >= min_f0_mag && m >= m_l && m >= m_r {
                            f0_samples.push(k as f32 * bin2k_hz);
                            break;
                        }
                    }
                }
            }

            // Sibilant 's' / 'sh' frames: find user's peak sibilance frequency & level
            if sib_db > -48.0 && (sib_db - body_db) > -15.0 {
                let s0 = (4500.0 / bin2k_hz).floor() as usize;
                let s1 = ((10_500.0 / bin2k_hz).ceil() as usize).min(FFT_SIZE / 2 - 1);
                let mut best_k = s0;
                let mut best_m = 0.0f32;
                for k in s0..=s1 {
                    let m = (re[k] * re[k] + im[k] * im[k]).sqrt() * scale2k;
                    if m > best_m {
                        best_m = m;
                        best_k = k;
                    }
                }
                if best_m > 1e-5 {
                    let w = (best_m * best_m) as f64;
                    sib_weighted_hz += (best_k as f32 * bin2k_hz) as f64 * w;
                    sib_weight_sum += w;
                    sib_levels_db.push(sib_db);
                }
            }
        }
        pos += FFT_SIZE / 2;
    }

    if voice_rms_dbs.len() < 4 {
        return Err("No clear voice detected during calibration (check that your microphone is unmuted and selected).".into());
    }

    voice_rms_dbs.sort_by(|a, b| a.total_cmp(b));
    voice_peak_dbs.sort_by(|a, b| a.total_cmp(b));
    f0_samples.sort_by(|a, b| a.total_cmp(b));
    sib_levels_db.sort_by(|a, b| a.total_cmp(b));

    let voice_db = percentile_sorted(&voice_rms_dbs, 75, 100);
    let peak_db = percentile_sorted(&voice_peak_dbs, 98, 100);
    let snr_db = (voice_db - noise_db).max(0.0);
    let hardware_clipped = raw_clip_consec_hit || raw_clip_count >= 8;
    let distance = if voice_db > -24.0 {
        MicDistance::Close
    } else if voice_db >= -34.0 {
        MicDistance::Desk
    } else {
        MicDistance::Far
    };
    let plosives_detected = plosive_strong >= 1 || plosive_moderate >= 2;
    let voice_f0_hz = (f0_samples.len() >= 4).then(|| percentile_sorted(&f0_samples, 20, 100));
    let sibilance_hz = (sib_weight_sum > 0.0 && sib_levels_db.len() >= 2).then(|| {
        let raw_hz = (sib_weighted_hz / sib_weight_sum) as f32;
        ((raw_hz / 100.0).round() * 100.0).clamp(5000.0, 9500.0)
    });
    let mud_ratio_db = if mud_diffs_db.is_empty() { 0.0 } else { median_of(&mut mud_diffs_db) };

    // 5. Build Recommended ChainSettings cleanly from measured acoustic profile
    let mut proposed = *base;
    proposed.muted = false;
    proposed.bypass = false;
    proposed.deesser.audition = false;
    proposed.eq.solo = None;

    // Input gain: aim for -19 dBFS speech RMS, capped so true peaks never exceed -3.0 dBFS
    let raw_gain = (-19.0 - voice_db).min(-3.0 - peak_db).clamp(-12.0, 22.0);
    let rec_gain = (raw_gain * 2.0).round() / 2.0;
    proposed.input_gain_db = rec_gain;

    let adj_noise = (noise_db + rec_gain).clamp(-80.0, -25.0);
    let adj_voice = (voice_db + rec_gain).clamp(-40.0, -6.0);

    // AI Denoiser & Room Cleanup
    let noisy_or_far = distance == MicDistance::Far || snr_db < 22.0 || noise_db > -52.0;
    proposed.noise.enabled = true;
    proposed.noise.engine = if noisy_or_far {
        DenoiserEngine::DeepFilterNet3
    } else {
        DenoiserEngine::RnNoise
    };
    proposed.noise.strength = 1.0;
    proposed.noise.max_reduction_db = if snr_db < 16.0 {
        48.0
    } else if noisy_or_far {
        36.0
    } else if distance == MicDistance::Close && snr_db >= 28.0 && noise_db <= -56.0 {
        22.0
    } else {
        30.0
    };
    proposed.noise.vad_gate = false;
    proposed.noise.noise_print_enabled = recommend_noise_print;
    if recommend_noise_print {
        proposed.noise.noise_print_amount = 0.72;
    }
    proposed.noise.declick_enabled = noisy_or_far || distance == MicDistance::Desk;
    proposed.noise.declick_amount = if distance == MicDistance::Far { 0.50 } else { 0.45 };
    proposed.noise.dereverb_enabled = distance == MicDistance::Far || snr_db < 20.0;
    if proposed.noise.dereverb_enabled {
        proposed.noise.dereverb_amount = if distance == MicDistance::Far { 0.45 } else { 0.35 };
        proposed.noise.dereverb_decay_ms = 280.0;
    }

    // High-Pass, Hum Notch & Dynamic De-Plosive
    proposed.highpass.enabled = true;
    proposed.highpass.steep = true;
    proposed.highpass.freq = match voice_f0_hz {
        Some(f0) => ((f0 * 0.72 / 5.0).round() * 5.0).clamp(65.0, 115.0),
        None => 85.0,
    };
    proposed.highpass.hum_filter = detected_hum;
    if detected_hum != HumFilter::Off {
        proposed.highpass.hum_harmonics = detected_hum_harmonics.clamp(1, 3);
    }
    proposed.highpass.deplosive_enabled = plosives_detected || distance == MicDistance::Close;
    proposed.highpass.deplosive_amount = if plosives_detected { 0.65 } else { 0.45 };

    // Downward Expander
    let headroom = if proposed.noise.enabled { 22.0 } else { 18.0 };
    let max_exp = if proposed.noise.enabled { -46.0 } else { -40.0 };
    proposed.expander.enabled = true;
    proposed.expander.threshold_db = ((adj_noise + 5.0).min(adj_voice - headroom)).clamp(-70.0, max_exp).round();
    proposed.expander.hysteresis_db = if distance == MicDistance::Far { 5.0 } else { 4.0 };
    proposed.expander.lookahead_ms = if distance == MicDistance::Far { 4.0 } else { 3.0 };
    proposed.expander.hold_ms = if distance == MicDistance::Far { 140.0 } else { 90.0 };
    proposed.expander.sc_hpf_hz = if noisy_or_far { 120.0 } else { 100.0 };

    // Compressor & VAD-Gated Auto-Leveler
    proposed.compressor.enabled = true;
    proposed.compressor.threshold_db = (adj_voice - 4.0).clamp(-36.0, -12.0).round();
    proposed.compressor.sc_hpf_hz = 100.0;
    proposed.compressor.leveler_enabled = distance != MicDistance::Close;
    if proposed.compressor.leveler_enabled {
        proposed.compressor.leveler_target_lufs = -16.0;
        proposed.compressor.leveler_max_boost_db = if distance == MicDistance::Far { 20.0 } else { 14.0 };
        proposed.compressor.leveler_max_cut_db = 12.0;
        proposed.compressor.leveler_speed = 0.45;
    }

    // De-Esser, Smart De-Breath & Vocal Clarity
    proposed.deesser.enabled = true;
    proposed.deesser.smart_detect = true;
    if let Some(shz) = sibilance_hz {
        proposed.deesser.freq = shz;
        let sib_75 = percentile_sorted(&sib_levels_db, 75, 100) + rec_gain;
        proposed.deesser.threshold_db = (sib_75 - 4.0).clamp(-42.0, -18.0).round();
    } else {
        proposed.deesser.freq = 6500.0;
        proposed.deesser.threshold_db = -28.0;
    }
    proposed.deesser.debreath_enabled = distance != MicDistance::Close || plosives_detected;
    proposed.deesser.debreath_amount = 0.50;

    let needs_clarity = distance == MicDistance::Far || mud_ratio_db > 10.0;
    if needs_clarity {
        proposed.eq.enabled = true;
        proposed.eq.clarity_enabled = true;
        proposed.eq.clarity = if distance == MicDistance::Far { 0.45 } else { 0.35 };
    } else {
        proposed.eq.clarity_enabled = false;
    }

    proposed.sanitize();

    Ok(CalibAnalysis {
        noise_db,
        voice_db,
        peak_db,
        snr_db,
        distance,
        hardware_clipped,
        detected_hum,
        detected_hum_harmonics,
        voice_f0_hz,
        plosives_detected,
        sibilance_hz,
        mud_ratio_db,
        noise_profile,
        recommend_noise_print,
        proposed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn denoise_latency_is_one_frame() {
        let mut st = DenoiseState::new();
        let mut out = [0f32; BLOCK];
        let mut energies = Vec::new();
        for f in 0..4 {
            let mut inp = [0f32; BLOCK];
            if f == 1 {
                for (i, v) in inp.iter_mut().enumerate() {
                    *v = ((i as f32) * 0.3).sin() * 20000.0;
                }
            }
            st.process_frame(&mut out, &inp);
            energies.push(out.iter().map(|x| x * x).sum::<f32>());
        }
        assert!(energies[2] > energies[1]);
    }

    #[test]
    fn resampler_counts() {
        let mut r = Resampler::new(44_100, 48_000);
        let mut out = Vec::new();
        for _ in 0..100 {
            r.process(&[0.5; 441], &mut out);
        }
        assert!((out.len() as i64 - 48_000).abs() < 30, "{}", out.len());
    }

    #[test]
    fn sinc_resampler_preserves_tone_amplitude() {
        for (from, to) in [(44_100u32, 48_000u32), (48_000, 44_100)] {
            let mut r = Resampler::new_adaptive(from, to);
            r.set_ratio_adjust(1.001);
            let input: Vec<f32> = (0..from as usize)
                .map(|i| (2.0 * std::f32::consts::PI * 1000.0 * i as f32 / from as f32).sin() * 0.5)
                .collect();
            let mut out = Vec::new();
            for chunk in input.chunks(333) {
                r.process(chunk, &mut out);
            }
            let peak = out[2000..].iter().fold(0f32, |a, x| a.max(x.abs()));
            assert!((peak - 0.5).abs() < 0.01, "{from}->{to} peak {peak}");
        }
    }

    #[test]
    fn loudness_meter_matches_reference_sine() {
        // 997 Hz sine at -20 dBFS peak should read about -23 LUFS (0 dBFS sine = -3.01 LUFS)
        let mut m = LoudnessMeter::default();
        let amp = db_to_lin(-20.0);
        let mut n = 0usize;
        for _ in 0..400 {
            let mut b = [0f32; BLOCK];
            for x in b.iter_mut() {
                *x = (2.0 * std::f32::consts::PI * 997.0 * n as f32 / SAMPLE_RATE).sin() * amp;
                n += 1;
            }
            m.process(&b);
        }
        assert!((m.short_term + 23.0).abs() < 0.5, "short-term {}", m.short_term);
        assert!((m.momentary + 23.0).abs() < 0.5, "momentary {}", m.momentary);
    }

    #[test]
    fn expander_hold_keeps_gate_open() {
        let s = ExpanderSettings { enabled: true, threshold_db: -30.0, hysteresis_db: 0.0, ratio: 4.0, attack_ms: 1.0, release_ms: 5.0, range_db: 24.0, hold_ms: 200.0, lookahead_ms: 0.0, sc_hpf_hz: 0.0, ..Default::default() };
        let mut exp = Expander::default();
        exp.configure(&s);
        let mut b = [0f32; BLOCK];
        for _ in 0..10 {
            b.fill(db_to_lin(-10.0));
            exp.process(&mut b, &s);
        }
        // 50 ms of quiet: still inside the 200 ms hold, so no reduction yet
        for _ in 0..5 {
            b.fill(db_to_lin(-60.0));
            exp.process(&mut b, &s);
        }
        assert!(exp.reduction_db > -1.0, "hold should keep expander open, got {}", exp.reduction_db);
        for _ in 0..30 {
            b.fill(db_to_lin(-60.0));
            exp.process(&mut b, &s);
        }
        assert!(exp.reduction_db < -10.0, "expander should close after hold, got {}", exp.reduction_db);
    }

    #[test]
    fn noise_max_reduction_db_limits_attenuation() {
        let mut ns = NoiseSuppressor::new(DenoiserEngine::RnNoise);
        let s = NoiseSettings { enabled: true, strength: 1.0, max_reduction_db: 12.0, vad_gate: false, vad_threshold: 0.5, ..Default::default() };
        let mut b = [0.0f32; BLOCK];
        // Feed quiet steady signal; with 12 dB cap, output must remain at least ~-12 dB of input even if RNNoise zeroes it
        let mut last_rms = 0.0f32;
        for f in 0..8 {
            for (i, x) in b.iter_mut().enumerate() {
                *x = if (f * BLOCK + i).is_multiple_of(2) { 0.02 } else { -0.02 };
            }
            ns.process(&mut b, &s);
            last_rms = (b.iter().map(|x| x * x).sum::<f32>() / BLOCK as f32).sqrt();
        }
        let min_expected = 0.02 * db_to_lin(-12.5);
        assert!(last_rms >= min_expected, "last_rms={last_rms} < min_expected={min_expected}");
    }

    #[test]
    fn chain_is_stable() {
        let mut c = Chain::new(ChainSettings::default());
        let mut b = [0f32; BLOCK];
        for n in 0..200 {
            for (i, x) in b.iter_mut().enumerate() {
                *x = (((n * BLOCK + i) as f32) * 0.05).sin() * 0.8;
            }
            c.process(&mut b);
            assert!(b.iter().all(|x| x.is_finite() && x.abs() <= 1.0));
        }
    }

    #[test]
    fn mute_ramps_smoothly_without_step() {
        let mut s = ChainSettings { bypass: true, ..Default::default() };
        let mut c = Chain::new(s);
        let mut b = [0.5f32; BLOCK];
        c.process(&mut b);
        assert!((b[BLOCK - 1] - 0.5).abs() < 1e-4);

        s.muted = true;
        c.update(s);
        b = [0.5f32; BLOCK];
        c.process(&mut b);
        // Should ramp smoothly from ~0.5 at sample 0 down to ~0.0 at the end
        assert!(b[0] > 0.45);
        assert!(b[BLOCK - 1].abs() < 0.01);
        for w in b.windows(2) {
            assert!((w[1] - w[0]).abs() < 0.01);
        }
    }

    #[test]
    fn highpass_attenuates_low_freq() {
        let mut hp = HighPass::default();
        hp.configure(&HighPassSettings { enabled: true, freq: 200.0, steep: true, ..Default::default() });
        assert!(hp.response_db(40.0) < -20.0);
        assert!(hp.response_db(2000.0).abs() < 0.5);
    }

    #[test]
    fn hum_notch_attenuates_60hz_and_harmonics() {
        let mut hp = HighPass::default();
        hp.configure(&HighPassSettings {
            enabled: true,
            freq: 20.0,
            steep: false,
            hum_filter: HumFilter::Hz60,
            hum_harmonics: 3,
            ..Default::default()
        });
        assert!(hp.response_db(60.0) < -30.0);
        assert!(hp.response_db(120.0) < -30.0);
        assert!(hp.response_db(180.0) < -30.0);
        assert!(hp.response_db(90.0).abs() < 1.5);
    }

    #[test]
    fn spectral_noise_print_subtracts_learned_tone() {
        // Learn a pure 1500 Hz steady whine over 0.5s
        let noise_clip: Vec<f32> = (0..24_000)
            .map(|i| (std::f32::consts::TAU * 1500.0 * i as f32 / SAMPLE_RATE).sin() * 0.2)
            .collect();
        let prof = learn_noise_profile(&noise_clip);
        let mut sp = SpectralProcessor::default();
        sp.set_profile(Some(&prof), Some(0.0));
        let s = NoiseSettings { noise_print_enabled: true, noise_print_amount: 0.9, ..Default::default() };
        let mut b = [0.0f32; BLOCK];
        let mut out_rms = 0.0f32;
        for f in 0..16 {
            for (i, x) in b.iter_mut().enumerate() {
                *x = (std::f32::consts::TAU * 1500.0 * (f * BLOCK + i) as f32 / SAMPLE_RATE).sin() * 0.2;
            }
            sp.process(&mut b, &s, 0.0);
            out_rms = (b.iter().map(|x| x * x).sum::<f32>() / BLOCK as f32).sqrt();
        }
        let in_rms = 0.2 / std::f32::consts::SQRT_2;
        assert!(out_rms < in_rms * 0.25, "expected >12 dB attenuation, got out_rms={out_rms} vs in_rms={in_rms}");
    }

    #[test]
    fn dereverb_reduces_late_decay_tail() {
        let mut sp = SpectralProcessor::default();
        let s = NoiseSettings { dereverb_enabled: true, dereverb_amount: 0.85, dereverb_decay_ms: 300.0, ..Default::default() };
        let mut b = [0.0f32; BLOCK];
        // Loud dry burst (30 ms), then quiet steady reverberant tail (80 ms)
        for f in 0..3 {
            for (i, x) in b.iter_mut().enumerate() {
                *x = (std::f32::consts::TAU * 800.0 * (f * BLOCK + i) as f32 / SAMPLE_RATE).sin() * 0.6;
            }
            sp.process(&mut b, &s, 0.0);
        }
        let mut tail_rms = 0.0f32;
        for f in 3..11 {
            for (i, x) in b.iter_mut().enumerate() {
                *x = (std::f32::consts::TAU * 800.0 * (f * BLOCK + i) as f32 / SAMPLE_RATE).sin() * 0.12;
            }
            sp.process(&mut b, &s, 0.0);
            tail_rms = (b.iter().map(|x| x * x).sum::<f32>() / BLOCK as f32).sqrt();
        }
        let raw_tail_rms = 0.12 / std::f32::consts::SQRT_2;
        assert!(tail_rms < raw_tail_rms * 0.7, "expected tail reduction, got {tail_rms} vs {raw_tail_rms}");
    }

    #[test]
    fn auto_leveler_freezes_in_silence_and_boosts_quiet_speech() {
        let mut comp = Compressor::default();
        let s = CompressorSettings {
            enabled: true,
            threshold_db: 0.0, // disable compression so we test pure leveler
            makeup_db: 0.0,
            leveler_enabled: true,
            leveler_target_lufs: -16.0,
            leveler_max_boost_db: 12.0,
            leveler_max_cut_db: 12.0,
            leveler_speed: 0.8,
            ..Default::default()
        };
        comp.configure(&s);
        // Silence (vad = 0.0) must NEVER boost gain
        let mut b = [db_to_lin(-55.0); BLOCK];
        for _ in 0..40 {
            b.fill(db_to_lin(-55.0));
            comp.process(&mut b, &s, Some(0.0), false);
        }
        assert!(comp.leveler_db.abs() < 0.01, "leveler boosted silence: {}", comp.leveler_db);

        // Speech while muted must also freeze gain
        for _ in 0..40 {
            b.fill(db_to_lin(-30.0));
            comp.process(&mut b, &s, Some(0.95), true);
        }
        assert!(comp.leveler_db.abs() < 0.01, "leveler moved while muted: {}", comp.leveler_db);

        // Quiet speech (-30 dB, vad = 0.95) must boost smoothly upward
        for _ in 0..80 {
            b.fill(db_to_lin(-30.0));
            comp.process(&mut b, &s, Some(0.95), false);
        }
        assert!(comp.leveler_db > 5.0, "expected boost on quiet speech, got {}", comp.leveler_db);
    }

    #[test]
    fn spectral_processor_latency_is_stft_n() {
        let mut sp = SpectralProcessor::default();
        // Tiny non-zero profile keeps spectral path active with unity gain on impulse
        sp.set_profile(Some(&vec![1e-6f32; NOISE_PRINT_BINS]), Some(0.0));
        let s = NoiseSettings {
            enabled: true,
            noise_print_enabled: true,
            noise_print_amount: 0.5,
            dereverb_enabled: false,
            ..Default::default()
        };
        let mut out = Vec::new();
        for blk_idx in 0..4 {
            let mut b = [0.0f32; BLOCK];
            if blk_idx == 1 {
                b[0] = 0.8; // impulse at sample index BLOCK = 480
            }
            sp.process(&mut b, &s, 0.0);
            out.extend_from_slice(&b);
        }
        let peak_idx = out
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.abs().total_cmp(&b.1.abs()))
            .unwrap()
            .0;
        assert_eq!(peak_idx, BLOCK + STFT_N, "expected exact STFT_N latency");
    }

    #[test]
    fn expander_lookahead_and_hysteresis() {
        let s = ExpanderSettings {
            enabled: true,
            threshold_db: -30.0,
            hysteresis_db: 6.0, // close threshold = -36 dB
            ratio: 4.0,
            attack_ms: 1.0,
            release_ms: 5.0,
            range_db: 24.0,
            hold_ms: 0.0,
            lookahead_ms: 3.0,
            sc_hpf_hz: 0.0,
            ..Default::default()
        };
        let mut exp = Expander::default();
        exp.configure(&s);
        let mut b = [0f32; BLOCK];
        // While closed, noise at -33 dB (between -36 close and -30 open) MUST remain attenuated!
        for _ in 0..20 {
            b.fill(db_to_lin(-33.0));
            exp.process(&mut b, &s);
        }
        assert!(exp.reduction_db < -4.0, "closed gate should attenuate -33 dB noise, got {}", exp.reduction_db);

        // Trigger open above -30 dB
        for _ in 0..10 {
            b.fill(db_to_lin(-20.0));
            exp.process(&mut b, &s);
        }
        // Drop to -33 dB (between -30 open and -36 close) -> hysteresis keeps it completely open!
        for _ in 0..20 {
            b.fill(db_to_lin(-33.0));
            exp.process(&mut b, &s);
        }
        assert!(exp.reduction_db > -0.5, "hysteresis should keep gate open at -33 dB, got {}", exp.reduction_db);
    }

    #[test]
    fn unbypass_flushes_stale_delay_lines() {
        let mut s = ChainSettings {
            noise: NoiseSettings { enabled: true, engine: DenoiserEngine::RnNoise, ..Default::default() },
            highpass: HighPassSettings { enabled: false, ..Default::default() },
            expander: ExpanderSettings { enabled: true, threshold_db: -90.0, lookahead_ms: 10.0, ..Default::default() },
            deesser: DeEsserSettings { enabled: false, ..Default::default() },
            eq: EqSettings { enabled: false, ..Default::default() },
            compressor: CompressorSettings { enabled: false, ..Default::default() },
            limiter: LimiterSettings { enabled: true, ceiling_db: 0.0, release_ms: 50.0, ..Default::default() },
            ..Default::default()
        };
        let mut chain = Chain::new(s);
        // Feed loud audio into the expander + limiter lookahead buffers
        let mut b = [0.7f32; BLOCK];
        for _ in 0..3 {
            b.fill(0.7);
            chain.process(&mut b);
        }
        // Enter bypass for a few blocks of silence
        s.bypass = true;
        chain.update(s);
        for _ in 0..3 {
            b.fill(0.0);
            chain.process(&mut b);
        }
        // Un-bypass on pure silence: must NOT emit stale 0.7 audio from before bypass!
        s.bypass = false;
        chain.update(s);
        b.fill(0.0);
        chain.process(&mut b);
        let peak = b.iter().fold(0.0f32, |a, x| a.max(x.abs()));
        assert!(peak < 1e-4, "stale audio leaked on un-bypass: peak={peak}");
    }

    #[test]
    fn limiter_enforces_ceiling() {
        let mut lim = Limiter::default();
        let s = LimiterSettings { enabled: true, ceiling_db: -6.0, release_ms: 50.0, ..Default::default() };
        let ceiling = db_to_lin(-6.0) + 1e-4;
        let mut b = [0.95f32; BLOCK];
        for _ in 0..5 {
            b.fill(0.95);
            lim.process(&mut b, &s);
            assert!(b.iter().all(|x| x.abs() <= ceiling));
        }
        assert!(lim.reduction_db < -4.0);
    }

    #[test]
    fn deesser_reduces_sibilance_only() {
        let mut de = DeEsser::default();
        let s = DeEsserSettings {
            enabled: true,
            freq: 6500.0,
            threshold_db: -30.0,
            max_reduction_db: 12.0,
            smart_detect: true,
            audition: false,
            ..Default::default()
        };
        de.configure(&s);
        let mut b = [0f32; BLOCK];
        for n in 0..10 {
            for (i, x) in b.iter_mut().enumerate() {
                let t = (n * BLOCK + i) as f32 / SAMPLE_RATE;
                *x = (2.0 * std::f32::consts::PI * 6500.0 * t).sin() * 0.5;
            }
            de.process(&mut b, &s);
        }
        assert!(de.reduction_db < -3.0, "expected de-esser reduction, got {}", de.reduction_db);
    }

    #[test]
    fn deesser_smart_mode_protects_voiced_speech() {
        let mut de = DeEsser::default();
        let s = DeEsserSettings {
            enabled: true,
            freq: 6500.0,
            threshold_db: -35.0,
            max_reduction_db: 12.0,
            smart_detect: true,
            audition: false,
            ..Default::default()
        };
        de.configure(&s);
        let mut b = [0f32; BLOCK];
        // Loud voiced vowel (300 Hz fundamental = 0.45) with natural mild 6.5 kHz overtone (0.04, ~-21 dB below body)
        for n in 0..12 {
            for (i, x) in b.iter_mut().enumerate() {
                let t = (n * BLOCK + i) as f32 / SAMPLE_RATE;
                *x = (std::f32::consts::TAU * 300.0 * t).sin() * 0.45
                    + (std::f32::consts::TAU * 6500.0 * t).sin() * 0.04;
            }
            de.process(&mut b, &s);
        }
        assert!(
            de.reduction_db > -0.5,
            "smart mode must protect normal voiced speech, got {}",
            de.reduction_db
        );

        // Now feed a pure sibilant burst at the exact same 6.5 kHz level (no vowel body) -> must duck!
        for n in 12..24 {
            for (i, x) in b.iter_mut().enumerate() {
                let t = (n * BLOCK + i) as f32 / SAMPLE_RATE;
                *x = (std::f32::consts::TAU * 6500.0 * t).sin() * 0.12;
            }
            de.process(&mut b, &s);
        }
        assert!(
            de.reduction_db < -3.0,
            "smart mode must still tame true sibilance, got {}",
            de.reduction_db
        );
    }

    #[test]
    fn noise_vad_gate_holds_through_brief_dips() {
        let mut ns = NoiseSuppressor::new(DenoiserEngine::RnNoise);
        // Force gate open by setting threshold 0.0 for one block, then raise threshold to 0.99 on silence.
        let open_s = NoiseSettings { enabled: true, strength: 0.0, max_reduction_db: 60.0, vad_gate: true, vad_threshold: 0.0, ..Default::default() };
        let mut b = [0.05f32; BLOCK];
        ns.process(&mut b, &open_s);
        assert!(ns.gate_gain > 0.95);

        // During the 250 ms (25-block) VAD hold window, gate must remain open even if VAD < threshold
        let high_s = NoiseSettings { enabled: true, strength: 0.0, max_reduction_db: 60.0, vad_gate: true, vad_threshold: 0.99, ..Default::default() };
        for _ in 0..10 {
            b.fill(0.05);
            ns.process(&mut b, &high_s);
        }
        assert!(ns.gate_gain > 0.95, "VAD hold should keep gate open during brief dip, got {}", ns.gate_gain);

        // After hold expires (>25 blocks), gate should smoothly close
        for _ in 0..45 {
            b.fill(0.0);
            ns.process(&mut b, &high_s);
        }
        assert!(ns.gate_gain < 0.05, "VAD gate should close after hold expires, got {}", ns.gate_gain);
    }

    #[test]
    fn expander_attenuates_quiet_signal() {
        let mut exp = Expander::default();
        let s = ExpanderSettings { enabled: true, threshold_db: -30.0, hysteresis_db: 0.0, ratio: 4.0, attack_ms: 1.0, release_ms: 20.0, range_db: 24.0, hold_ms: 0.0, lookahead_ms: 0.0, sc_hpf_hz: 0.0, ..Default::default() };
        exp.configure(&s);
        let mut b = [0f32; BLOCK];
        for _ in 0..30 {
            b.fill(db_to_lin(-50.0));
            exp.process(&mut b, &s);
        }
        assert!(exp.reduction_db < -10.0, "expected expander reduction, got {}", exp.reduction_db);
    }

    #[test]
    fn compressor_uses_smoothed_envelope_without_zero_crossing_ripple() {
        let mut comp = Compressor::default();
        let s = CompressorSettings {
            enabled: true,
            threshold_db: -24.0,
            ratio: 4.0,
            attack_ms: 2.0,
            release_ms: 80.0,
            knee_db: 0.0,
            makeup_db: 0.0,
            sc_hpf_hz: 0.0,
            leveler_enabled: false,
            ..Default::default()
        };
        comp.configure(&s);
        let amp = db_to_lin(-10.0);
        let mut b = [0.0f32; BLOCK];
        for f in 0..25 {
            for (i, x) in b.iter_mut().enumerate() {
                *x = (std::f32::consts::TAU * 250.0 * (f * BLOCK + i) as f32 / SAMPLE_RATE).sin() * amp;
            }
            comp.process(&mut b, &s, None, false);
        }
        // Envelope of a -10 dBFS peak sine settles near -12 dB -> (ratio 4:1 above -24 dB) => ~ -9 dB GR
        let expected_gr = compressor_transfer_db(comp.input_db, &s) - comp.input_db;
        assert!(
            (comp.reduction_db - expected_gr).abs() < 1.5,
            "reduction_db={} diverged from smoothed transfer curve expected_gr={}",
            comp.reduction_db,
            expected_gr
        );
    }

    #[test]
    fn deesser_resets_state_when_reenabled() {
        let mut s = ChainSettings {
            noise: NoiseSettings { enabled: false, ..Default::default() },
            highpass: HighPassSettings { enabled: false, ..Default::default() },
            expander: ExpanderSettings { enabled: false, ..Default::default() },
            deesser: DeEsserSettings {
                enabled: true,
                freq: 6500.0,
                threshold_db: -35.0,
                max_reduction_db: 12.0,
                smart_detect: false,
                audition: false,
                ..Default::default()
            },
            eq: EqSettings { enabled: false, ..Default::default() },
            compressor: CompressorSettings { enabled: false, ..Default::default() },
            limiter: LimiterSettings { enabled: false, ..Default::default() },
            ..Default::default()
        };
        let mut chain = Chain::new(s);
        let mut b = [0.0f32; BLOCK];
        // Drive strong sibilance so DeEsser accumulates deep gain reduction
        let mut m = ChainMeters::default();
        for f in 0..10 {
            for (i, x) in b.iter_mut().enumerate() {
                *x = (std::f32::consts::TAU * 6500.0 * (f * BLOCK + i) as f32 / SAMPLE_RATE).sin() * 0.5;
            }
            m = chain.process(&mut b);
        }
        assert!(m.deesser_db < -6.0, "expected strong deesser GR before disable, got {}", m.deesser_db);

        // Disable DeEsser for 2 blocks, then re-enable on silence: stale GR must be completely cleared
        s.deesser.enabled = false;
        chain.update(s);
        for _ in 0..2 {
            b.fill(0.0);
            chain.process(&mut b);
        }
        s.deesser.enabled = true;
        chain.update(s);
        b.fill(0.0);
        let m_after = chain.process(&mut b);
        assert!(
            m_after.deesser_db > -0.2,
            "stale deesser gain reduction leaked on re-enable: {}",
            m_after.deesser_db
        );
    }

    #[test]
    fn noise_print_tracks_input_gain_changes() {
        // Learn a steady 1500 Hz noise tone at raw amplitude 0.05 (0 dB ref)
        let noise_clip: Vec<f32> = (0..24_000)
            .map(|i| (std::f32::consts::TAU * 1500.0 * i as f32 / SAMPLE_RATE).sin() * 0.05)
            .collect();
        let prof = learn_noise_profile(&noise_clip);
        let mut sp = SpectralProcessor::default();
        sp.set_profile(Some(&prof), Some(0.0));
        let s = NoiseSettings { noise_print_enabled: true, noise_print_amount: 0.9, ..Default::default() };

        // Simulate user raising Input Gain by +12 dB (amplitude 4x higher = 0.20)
        let boosted_amp = 0.05 * db_to_lin(12.0);
        let mut b = [0.0f32; BLOCK];
        let mut out_rms = 0.0f32;
        for f in 0..16 {
            for (i, x) in b.iter_mut().enumerate() {
                *x = (std::f32::consts::TAU * 1500.0 * (f * BLOCK + i) as f32 / SAMPLE_RATE).sin() * boosted_amp;
            }
            sp.process(&mut b, &s, 12.0);
            out_rms = (b.iter().map(|x| x * x).sum::<f32>() / BLOCK as f32).sqrt();
        }
        let in_rms = boosted_amp / std::f32::consts::SQRT_2;
        assert!(
            out_rms < in_rms * 0.25,
            "noise-print should track +12 dB input gain boost: out_rms={out_rms} vs in_rms={in_rms}"
        );
    }

    #[test]
    fn noise_suppressor_pre_norm_lifts_distant_input_at_unity_gain() {
        let mut ns = NoiseSuppressor::new(DenoiserEngine::RnNoise);
        let s = NoiseSettings { enabled: true, strength: 1.0, max_reduction_db: 60.0, vad_gate: false, ..Default::default() };
        let amp = db_to_lin(-34.0); // ~10-inch distant speech amplitude
        let mut b = [0.0f32; BLOCK];
        let mut last_peak = 0.0f32;
        for f in 0..35 {
            for (i, x) in b.iter_mut().enumerate() {
                let t = (f * BLOCK + i) as f32 / SAMPLE_RATE;
                // Harmonic vowel-like voice spectrum
                *x = (0.55 * (std::f32::consts::TAU * 180.0 * t).sin()
                    + 0.30 * (std::f32::consts::TAU * 360.0 * t).sin()
                    + 0.15 * (std::f32::consts::TAU * 720.0 * t).sin())
                    * amp;
            }
            ns.process(&mut b, &s);
            assert!(b.iter().all(|v| v.is_finite()));
            last_peak = b.iter().fold(0.0f32, |a, &v| a.max(v.abs()));
        }
        assert!(ns.norm_gain > 2.0, "expected pre-RNNoise gain lift for distant -34 dBFS voice, got {}", ns.norm_gain);
        // Output must stay near unity gain (never inflated by norm_gain!)
        assert!(last_peak <= amp * 1.4, "pre-norm output exceeded unity gain: last_peak={last_peak} vs amp={amp}");
    }

    #[test]
    fn dereverb_weights_preserve_high_frequency_consonants() {
        let sp = SpectralProcessor::default();
        let bin_for = |hz: f32| ((hz * STFT_N as f32 / SAMPLE_RATE).round() as usize).min(NOISE_PRINT_BINS - 1);
        let mid_w = sp.derev_weights[bin_for(800.0)];
        let high_w = sp.derev_weights[bin_for(8000.0)];
        assert!((mid_w - 1.0).abs() < 1e-4, "boxy mid room weight should be 1.0, got {mid_w}");
        assert!(high_w < 0.55, "8 kHz consonant weight should taper below 0.55, got {high_w}");
    }

    #[test]
    fn expander_sidechain_hpf_rejects_low_rumble() {
        let s = ExpanderSettings {
            enabled: true,
            threshold_db: -30.0,
            hysteresis_db: 4.0,
            ratio: 4.0,
            attack_ms: 1.0,
            release_ms: 10.0,
            range_db: 24.0,
            hold_ms: 0.0,
            lookahead_ms: 0.0,
            sc_hpf_hz: 120.0,
            ..Default::default()
        };
        let mut exp = Expander::default();
        exp.configure(&s);
        let amp = db_to_lin(-20.0);
        let mut b = [0.0f32; BLOCK];
        // 45 Hz desk/fan rumble at -20 dBFS must NOT falsely open the expander
        for f in 0..25 {
            for (i, x) in b.iter_mut().enumerate() {
                *x = (std::f32::consts::TAU * 45.0 * (f * BLOCK + i) as f32 / SAMPLE_RATE).sin() * amp;
            }
            exp.process(&mut b, &s);
        }
        assert!(exp.reduction_db < -6.0, "45 Hz rumble should stay attenuated, got {}", exp.reduction_db);

        // 400 Hz speech tone at the exact same -20 dBFS level MUST open the expander cleanly
        for f in 25..45 {
            for (i, x) in b.iter_mut().enumerate() {
                *x = (std::f32::consts::TAU * 400.0 * (f * BLOCK + i) as f32 / SAMPLE_RATE).sin() * amp;
            }
            exp.process(&mut b, &s);
        }
        assert!(exp.reduction_db > -0.5, "400 Hz voice should open expander cleanly, got {}", exp.reduction_db);
    }

    #[test]
    fn vocal_clarity_cuts_room_mud_and_lifts_presence() {
        let mut eq = Equalizer::default();
        let mut s = EqSettings::default();
        for b in &mut s.bands {
            b.gain_db = 0.0;
        }
        s.clarity_enabled = true;
        s.clarity = 0.8;
        eq.configure(&s);
        assert!(eq.response_db(&s, 320.0) < -1.5, "expected 320 Hz de-mud cut, got {}", eq.response_db(&s, 320.0));
        assert!(eq.response_db(&s, 3200.0) > 2.5, "expected 3.2 kHz presence lift, got {}", eq.response_db(&s, 3200.0));
        assert!(eq.response_db(&s, 10500.0) > 0.8, "expected 10.5 kHz air sheen, got {}", eq.response_db(&s, 10500.0));
    }

    #[test]
    fn auto_leveler_boosts_10_inch_distant_speech_and_ignores_single_click() {
        let mut comp = Compressor::default();
        let s = CompressorSettings {
            enabled: true,
            threshold_db: 0.0,
            makeup_db: 0.0,
            leveler_enabled: true,
            leveler_target_lufs: -16.0,
            leveler_max_boost_db: 20.0,
            leveler_max_cut_db: 12.0,
            leveler_speed: 0.8,
            ..Default::default()
        };
        comp.configure(&s);
        // Single 10 ms click frame with high VAD must NOT trigger upward boost
        let mut b = [db_to_lin(-46.0); BLOCK];
        comp.process(&mut b, &s, Some(0.85), false);
        assert!(comp.leveler_db.abs() < 0.01, "single 10ms click should not boost leveler, got {}", comp.leveler_db);

        // Sustained quiet 10-inch speech (-46 dBFS, moderate VAD = 0.40) must smoothly boost up
        for _ in 0..120 {
            b.fill(db_to_lin(-46.0));
            comp.process(&mut b, &s, Some(0.40), false);
        }
        assert!(
            comp.leveler_db > 12.0,
            "expected >12 dB boost on 10-inch distant speech (-46 dB, VAD 0.40), got {}",
            comp.leveler_db
        );
    }

    #[test]
    fn fft_finds_1khz_tone() {
        let mut spec = SpectrumAnalyzer::default();
        let mut buf = [0f32; FFT_SIZE];
        for (i, x) in buf.iter_mut().enumerate() {
            *x = (2.0 * std::f32::consts::PI * 1000.0 * i as f32 / SAMPLE_RATE).sin();
        }
        spec.update(&buf, 0.0);
        let (peak_bin, peak_db) = spec
            .db
            .iter()
            .copied()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .unwrap();
        let peak_hz = peak_bin as f32 * SAMPLE_RATE / FFT_SIZE as f32;
        assert!((peak_hz - 1000.0).abs() < 30.0, "peak at {peak_hz} Hz");
        assert!(peak_db > -2.0, "peak_db = {peak_db}");
    }

    #[test]
    fn dfn3_suppresses_steady_noise_and_stays_finite() {
        let mut ns = NoiseSuppressor::new(DenoiserEngine::RnNoise);
        let s = NoiseSettings {
            enabled: true,
            engine: DenoiserEngine::DeepFilterNet3,
            strength: 1.0,
            max_reduction_db: 35.0,
            vad_gate: false,
            ..Default::default()
        };
        let mut state: u32 = 0x1234_5678;
        let mut next_noise = || {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            let u = ((state >> 8) as f32 / (1u32 << 24) as f32) * 2.0 - 1.0;
            u * 0.06
        };
        let mut in_sq = 0.0f64;
        let mut out_sq = 0.0f64;
        let mut b = [0.0f32; BLOCK];
        for f in 0..55 {
            for x in &mut b {
                *x = next_noise();
            }
            if f >= 40 {
                in_sq += b.iter().map(|&v| (v as f64) * (v as f64)).sum::<f64>();
            }
            ns.process(&mut b, &s);
            assert!(b.iter().all(|v| v.is_finite()), "DFN3 emitted non-finite sample");
            assert!((0.0..=1.0).contains(&ns.vad), "DFN3 VAD out of range: {}", ns.vad);
            if f >= 40 {
                out_sq += b.iter().map(|&v| (v as f64) * (v as f64)).sum::<f64>();
            }
        }
        let in_rms = (in_sq / (15 * BLOCK) as f64).sqrt();
        let out_rms = (out_sq / (15 * BLOCK) as f64).sqrt();
        assert!(
            out_rms < in_rms * 0.40,
            "expected DeepFilterNet3 to strongly suppress steady white noise: out_rms={out_rms:.5} vs in_rms={in_rms:.5}"
        );
    }

    #[test]
    fn declicker_attenuates_short_impulse_spike_without_muffling_tone() {
        let mut dc = DeClicker::default();
        let s_tone = NoiseSettings { declick_enabled: true, declick_amount: 0.75, ..Default::default() };
        let s_click = NoiseSettings { declick_enabled: true, declick_amount: 0.80, ..Default::default() };
        let mut b = [0.0f32; BLOCK];
        // Steady 1 kHz speech-like tone must pass virtually untouched
        let mut out_rms = 0.0f32;
        for f in 0..10 {
            for (i, x) in b.iter_mut().enumerate() {
                *x = (std::f32::consts::TAU * 1000.0 * (f * BLOCK + i) as f32 / SAMPLE_RATE).sin() * 0.25;
            }
            dc.process(&mut b, &s_tone);
            out_rms = (b.iter().map(|v| v * v).sum::<f32>() / BLOCK as f32).sqrt();
        }
        let in_rms = 0.25 / std::f32::consts::SQRT_2;
        assert!(dc.reduction_db > -0.5, "de-clicker attenuated steady 1 kHz tone: {}", dc.reduction_db);
        assert!((out_rms - in_rms).abs() < in_rms * 0.08, "steady tone RMS shifted: {out_rms} vs {in_rms}");

        // Feed quiet background then inject a razor-sharp alternating-polarity mouth/key click spike
        dc.reset_state();
        for _ in 0..6 {
            b.fill(0.002);
            dc.process(&mut b, &s_click);
        }
        b.fill(0.002);
        b[120] = 0.75;
        b[121] = -0.75;
        b[122] = 0.70;
        b[123] = -0.70;
        dc.process(&mut b, &s_click);
        let peak_after = b[120..=123].iter().fold(0.0f32, |a, &v| a.max(v.abs()));
        assert!(dc.reduction_db < -2.0, "expected click attenuation, got {} dB", dc.reduction_db);
        assert!(peak_after < 0.55, "expected click spike peak to drop, got {peak_after}");
    }

    #[test]
    fn deplosive_catches_sub150hz_pop_without_cutting_balanced_voice() {
        let mut hp = HighPass::default();
        let s = HighPassSettings {
            enabled: true,
            freq: 20.0,
            steep: false,
            hum_filter: HumFilter::Off,
            hum_harmonics: 1,
            deplosive_enabled: true,
            deplosive_amount: 0.80,
            ..Default::default()
        };
        hp.configure(&s);
        let mut b = [0.0f32; BLOCK];

        // Normal balanced voice (100 Hz chest + 850 Hz formant) must NOT trigger plosive ducking
        for f in 0..12 {
            for (i, x) in b.iter_mut().enumerate() {
                let t = (f * BLOCK + i) as f32 / SAMPLE_RATE;
                *x = (std::f32::consts::TAU * 100.0 * t).sin() * 0.15
                    + (std::f32::consts::TAU * 850.0 * t).sin() * 0.18;
            }
            hp.process(&mut b, &s);
        }
        assert!(
            hp.deplosive_db > -0.5,
            "balanced voice should not trigger de-plosive: {} dB",
            hp.deplosive_db
        );

        // Sudden 80 Hz P/B air blast with no mid-range speech -> must duck strongly!
        for f in 12..18 {
            for (i, x) in b.iter_mut().enumerate() {
                let t = (f * BLOCK + i) as f32 / SAMPLE_RATE;
                *x = (std::f32::consts::TAU * 80.0 * t).sin() * 0.65;
            }
            hp.process(&mut b, &s);
        }
        assert!(
            hp.deplosive_db < -3.0,
            "expected dynamic de-plosive to duck 80 Hz pop burst, got {} dB",
            hp.deplosive_db
        );
    }

    #[test]
    fn debreath_attenuates_sustained_inhale_and_preserves_voiced_speech() {
        let mut de = DeEsser::default();
        let s = DeEsserSettings {
            enabled: true,
            freq: 6500.0,
            threshold_db: 0.0, // isolate De-Breath from sibilance de-esser
            max_reduction_db: 8.0,
            smart_detect: true,
            debreath_enabled: true,
            debreath_amount: 0.80,
            audition: false,
        };
        de.configure(&s);
        let mut b = [0.0f32; BLOCK];

        // Voiced speech (220 Hz body + 2.4 kHz presence) must stay untouched
        for f in 0..15 {
            for (i, x) in b.iter_mut().enumerate() {
                let t = (f * BLOCK + i) as f32 / SAMPLE_RATE;
                *x = (std::f32::consts::TAU * 220.0 * t).sin() * 0.30
                    + (std::f32::consts::TAU * 2400.0 * t).sin() * 0.04;
            }
            de.process(&mut b, &s);
        }
        assert!(de.debreath_db > -0.5, "de-breath cut voiced speech: {} dB", de.debreath_db);

        // Short 20 ms unvoiced consonant burst must NOT pass the 45 ms breath onset confirmation
        de.reset_state();
        for f in 0..2 {
            for (i, x) in b.iter_mut().enumerate() {
                let t = (f * BLOCK + i) as f32 / SAMPLE_RATE;
                *x = (std::f32::consts::TAU * 2400.0 * t).sin() * 0.08;
            }
            de.process(&mut b, &s);
        }
        assert!(de.debreath_db > -0.5, "de-breath falsely cut short 20 ms consonant: {} dB", de.debreath_db);

        // Sustained 150 ms unvoiced breath inhale (2.4 kHz air with no chest body) MUST attenuate smoothly
        for f in 2..17 {
            for (i, x) in b.iter_mut().enumerate() {
                let t = (f * BLOCK + i) as f32 / SAMPLE_RATE;
                *x = (std::f32::consts::TAU * 2400.0 * t).sin() * 0.08;
            }
            de.process(&mut b, &s);
        }
        assert!(
            de.debreath_db < -3.0,
            "expected de-breath to attenuate sustained inhale, got {} dB",
            de.debreath_db
        );
    }

    #[test]
    fn noise_suppressor_unity_gain_across_loudness_step() {
        // Part A: With max_reduction_db = 0.0 (delayed passthrough), BOTH RNNoise (1-frame delay)
        // and DeepFilterNet3 (3-frame delay) must preserve exact unity gain across an abrupt
        // -34 dBFS -> -10 dBFS loudness jump with zero overshoot and zero drop.
        let quiet = db_to_lin(-34.0);
        let loud = db_to_lin(-10.0);
        for engine in DenoiserEngine::ALL {
            let mut ns = NoiseSuppressor::new(engine);
            let s = NoiseSettings {
                enabled: true,
                engine,
                strength: 1.0,
                max_reduction_db: 0.0,
                vad_gate: false,
                ..Default::default()
            };
            let mut b = [0.0f32; BLOCK];
            let mut settled_peak = 0.0f32;
            for f in 0..35 {
                let amp = if f < 18 { quiet } else { loud };
                for (i, x) in b.iter_mut().enumerate() {
                    let t = (f * BLOCK + i) as f32 / SAMPLE_RATE;
                    *x = (std::f32::consts::TAU * 300.0 * t).sin() * amp;
                }
                ns.process(&mut b, &s);
                assert!(b.iter().all(|v| v.is_finite()));
                let blk_max = b.iter().fold(0.0f32, |a, &v| a.max(v.abs()));
                assert!(
                    blk_max <= loud * 1.12,
                    "{engine:?} passthrough frame {f} overshot unity gain: blk_max={blk_max:.4} vs loud={loud:.4}"
                );
                if f >= 25 {
                    settled_peak = settled_peak.max(blk_max);
                }
            }
            assert!(
                (settled_peak - loud).abs() < loud * 0.08,
                "{engine:?} passthrough drifted from unity gain: settled_peak={settled_peak:.4} vs loud={loud:.4}"
            );
        }

        // Part B: With active neural denoising (max_reduction_db = 40 dB), neither engine may
        // produce a gain-mismatch overshoot spike on the sudden loudness jump.
        for engine in DenoiserEngine::ALL {
            let mut ns = NoiseSuppressor::new(engine);
            let s = NoiseSettings {
                enabled: true,
                engine,
                strength: 1.0,
                max_reduction_db: 40.0,
                vad_gate: false,
                ..Default::default()
            };
            let mut b = [0.0f32; BLOCK];
            for f in 0..35 {
                let amp = if f < 18 { quiet } else { loud };
                for (i, x) in b.iter_mut().enumerate() {
                    let t = (f * BLOCK + i) as f32 / SAMPLE_RATE;
                    *x = (0.55 * (std::f32::consts::TAU * 200.0 * t).sin()
                        + 0.30 * (std::f32::consts::TAU * 400.0 * t).sin()
                        + 0.15 * (std::f32::consts::TAU * 800.0 * t).sin())
                        * amp;
                }
                ns.process(&mut b, &s);
                assert!(b.iter().all(|v| v.is_finite()));
                let blk_max = b.iter().fold(0.0f32, |a, &v| a.max(v.abs()));
                assert!(
                    blk_max <= loud * 1.45,
                    "{engine:?} denoised frame {f} overshot unity gain: blk_max={blk_max:.4} vs loud={loud:.4}"
                );
            }
        }
    }

    #[test]
    fn calibration_ignores_initial_mouse_click_and_detects_50_and_60hz_hum() {
        let base = ChainSettings::default();
        // Normal speaking voice (~1.5s at -22 dBFS)
        let voice: Vec<f32> = (0..72_000)
            .map(|i| {
                let t = i as f32 / SAMPLE_RATE;
                (0.6 * (std::f32::consts::TAU * 130.0 * t).sin()
                    + 0.4 * (std::f32::consts::TAU * 260.0 * t).sin())
                    * db_to_lin(-20.0)
            })
            .collect();

        for (hum_hz, expect_hum) in [(60.0f32, HumFilter::Hz60), (50.0f32, HumFilter::Hz50)] {
            let mut state: u32 = 0x55AA_1234;
            let mut quiet: Vec<f32> = (0..110_400)
                .map(|i| {
                    let t = i as f32 / SAMPLE_RATE;
                    state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                    let n = (((state >> 8) as f32 / (1u32 << 24) as f32) * 2.0 - 1.0) * db_to_lin(-66.0);
                    let hum = (std::f32::consts::TAU * hum_hz * t).sin() * db_to_lin(-44.0)
                        + (std::f32::consts::TAU * (hum_hz * 2.0) * t).sin() * db_to_lin(-48.0)
                        + (std::f32::consts::TAU * (hum_hz * 3.0) * t).sin() * db_to_lin(-52.0);
                    n + hum
                })
                .collect();
            // Inject a loud mouse-click burst in the first 150 ms — must be ignored by the 300 ms settle trim!
            for s in &mut quiet[1000..3000] {
                *s = 0.85;
            }

            let res = analyze_calibration(&quiet, &voice, 0, &base).expect("calibration should succeed");
            assert!(res.noise_db < -40.0, "mouse click inflated noise_db: {}", res.noise_db);
            assert_eq!(res.detected_hum, expect_hum, "failed to detect {hum_hz} Hz hum");
            assert!(
                res.detected_hum_harmonics >= 2,
                "expected >=2 detected hum harmonics for {hum_hz} Hz, got {}",
                res.detected_hum_harmonics
            );
            assert_eq!(res.proposed.highpass.hum_filter, expect_hum);
        }
    }

    #[test]
    fn calibration_detects_far_mic_plosives_sibilance_and_voice_hpf() {
        let base = ChainSettings::default();
        let mut state: u32 = 0xDEAD_BEEF;
        let quiet: Vec<f32> = (0..110_400)
            .map(|_| {
                state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                (((state >> 8) as f32 / (1u32 << 24) as f32) * 2.0 - 1.0) * db_to_lin(-56.0)
            })
            .collect();

        // Far-mic voice (~-38 dBFS): 140 Hz fundamental + harmonics, plus a 7.2 kHz 's' segment and an 80 Hz plosive pop
        let mut voice = Vec::with_capacity(144_000);
        for i in 0..96_000 {
            let t = i as f32 / SAMPLE_RATE;
            let amp = db_to_lin(-36.0);
            voice.push(
                (0.55 * (std::f32::consts::TAU * 140.0 * t).sin()
                    + 0.30 * (std::f32::consts::TAU * 280.0 * t).sin()
                    + 0.15 * (std::f32::consts::TAU * 420.0 * t).sin())
                    * amp,
            );
        }
        // Sibilance burst at 7.2 kHz (0.4s)
        for i in 0..19_200 {
            let t = i as f32 / SAMPLE_RATE;
            voice.push((std::f32::consts::TAU * 7200.0 * t).sin() * db_to_lin(-32.0));
        }
        // Loud sub-150 Hz 'P' plosive air blast (0.2s)
        for i in 0..9_600 {
            let t = i as f32 / SAMPLE_RATE;
            voice.push((std::f32::consts::TAU * 80.0 * t).sin() * db_to_lin(-18.0));
        }

        let res = analyze_calibration(&quiet, &voice, 0, &base).expect("calibration should succeed");
        assert_eq!(res.distance, MicDistance::Far, "expected Far mic, voice_db={}", res.voice_db);
        assert_eq!(res.proposed.noise.engine, DenoiserEngine::DeepFilterNet3);
        assert!(res.proposed.compressor.leveler_enabled);
        assert!(res.proposed.eq.clarity_enabled);
        assert!(res.plosives_detected, "expected plosive detection");
        assert!(res.proposed.highpass.deplosive_enabled);
        let sib = res.sibilance_hz.expect("expected sibilance peak frequency");
        assert!((sib - 7200.0).abs() <= 400.0, "expected ~7200 Hz sibilance, got {sib} Hz");
        let f0 = res.voice_f0_hz.expect("expected voice F0 estimate");
        assert!((f0 - 140.0).abs() <= 30.0, "expected ~140 Hz F0, got {f0} Hz");
        assert!(
            (80.0..=115.0).contains(&res.proposed.highpass.freq),
            "HPF {} Hz should sit safely below 140 Hz voice",
            res.proposed.highpass.freq
        );
    }

    #[test]
    fn calibration_protects_peak_headroom_and_selective_apply() {
        let base = ChainSettings::default();
        let quiet = vec![db_to_lin(-66.0); 48_000];
        // High-crest voice with near-0 dBFS peaks -> must flag clipping and NOT boost into the limiter
        let mut voice: Vec<f32> = (0..72_000)
            .map(|i| {
                let t = i as f32 / SAMPLE_RATE;
                (std::f32::consts::TAU * 220.0 * t).sin() * db_to_lin(-22.0)
            })
            .collect();
        for k in (500..70_000).step_by(900) {
            voice[k] = 0.995;
        }

        let res = analyze_calibration(&quiet, &voice, 0, &base).expect("calibration should succeed");
        assert!(res.hardware_clipped, "expected hardware clipping flag");
        assert!(
            res.proposed.input_gain_db <= 0.0,
            "peak headroom guard failed: input_gain_db={}",
            res.proposed.input_gain_db
        );

        // Selective apply: enabling ONLY hpf_hum_plosive must leave gain, noise, and deesser unchanged!
        let mut target = base;
        target.input_gain_db = 3.5;
        target.noise.engine = DenoiserEngine::RnNoise;
        target.deesser.freq = 5900.0;
        let sel = CalibSelection {
            gain_dynamics: false,
            noise_cleanup: false,
            hpf_hum_plosive: true,
            deesser_clarity: false,
        };
        res.apply_selected(&mut target, sel);
        assert_eq!(target.input_gain_db, 3.5);
        assert_eq!(target.noise.engine, DenoiserEngine::RnNoise);
        assert_eq!(target.deesser.freq, 5900.0);
        assert_eq!(target.highpass, res.proposed.highpass);
    }

    #[test]
    fn calibration_ignores_usb_adc_dc_offset() {
        let base = ChainSettings::default();
        let dc_bias = 0.07f32; // -23 dBFS constant USB ADC offset
        let mut state: u32 = 0x1357_9BDF;
        let quiet: Vec<f32> = (0..110_400)
            .map(|_| {
                state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                let n = (((state >> 8) as f32 / (1u32 << 24) as f32) * 2.0 - 1.0) * db_to_lin(-62.0);
                dc_bias + n
            })
            .collect();
        let voice: Vec<f32> = (0..72_000)
            .map(|i| {
                let t = i as f32 / SAMPLE_RATE;
                dc_bias
                    + (0.6 * (std::f32::consts::TAU * 150.0 * t).sin()
                        + 0.4 * (std::f32::consts::TAU * 300.0 * t).sin())
                        * db_to_lin(-22.0)
            })
            .collect();

        let res = analyze_calibration(&quiet, &voice, 0, &base).expect("calibration should succeed with DC bias");
        assert!(res.noise_db < -54.0, "DC bias inflated quiet floor: noise_db={}", res.noise_db);
        assert!(res.snr_db > 28.0, "DC bias compressed SNR: snr_db={}", res.snr_db);
        assert_eq!(res.detected_hum, HumFilter::Off, "DC bias leaked into hum detector");
    }

    #[test]
    fn deplosive_and_declick_splits_are_strictly_passive() {
        // 1st-order bilinear split filters must never boost adjacent vocal bands above 0 dB
        let mut lp1 = Biquad::default();
        lp1.lowpass_1p(150.0);
        let mut hp1 = Biquad::default();
        hp1.highpass_1p(2400.0);
        for &g in &[0.0f32, 0.1, 0.3, 0.6] {
            for &freq in &[60.0, 120.0, 150.0, 190.0, 250.0, 500.0, 1887.0, 2400.0, 4000.0, 8000.0] {
                lp1.reset_state();
                hp1.reset_state();
                let (mut in_sq, mut lp_out_sq, mut hp_out_sq) = (0.0f64, 0.0f64, 0.0f64);
                for i in 0..4800 {
                    let x = (std::f32::consts::TAU * freq * i as f32 / SAMPLE_RATE).sin();
                    let y_lp = x - lp1.process(x) * (1.0 - g);
                    let y_hp = x - hp1.process(x) * (1.0 - g);
                    if i >= 2400 {
                        in_sq += (x * x) as f64;
                        lp_out_sq += (y_lp * y_lp) as f64;
                        hp_out_sq += (y_hp * y_hp) as f64;
                    }
                }
                let lp_gain = (lp_out_sq / in_sq).sqrt();
                let hp_gain = (hp_out_sq / in_sq).sqrt();
                assert!(lp_gain <= 1.005, "De-Plosive split boosted {freq} Hz by {lp_gain:.4}x at g={g}");
                assert!(hp_gain <= 1.005, "De-Click split boosted {freq} Hz by {hp_gain:.4}x at g={g}");
            }
        }
    }

    #[test]
    fn chain_recovers_from_nan_and_inf_input() {
        let mut s = ChainSettings::default();
        s.noise.enabled = true;
        s.noise.engine = DenoiserEngine::RnNoise;
        s.noise.dereverb_enabled = true;
        s.compressor.leveler_enabled = true;
        let mut chain = Chain::new(s);
        let mut blk = [0.0f32; BLOCK];
        blk[0] = f32::NAN;
        blk[1] = f32::INFINITY;
        blk[2] = f32::NEG_INFINITY;
        chain.process(&mut blk);
        assert!(blk.iter().all(|x| x.is_finite()));

        // Subsequent clean voice-band sine must still pass cleanly (nothing permanently bricked)
        let mut peak = 0.0f32;
        for step in 0..25 {
            for (i, slot) in blk.iter_mut().enumerate() {
                let t = (step * BLOCK + i) as f32 / SAMPLE_RATE;
                *slot = 0.25 * (std::f32::consts::TAU * 400.0 * t).sin();
            }
            chain.process(&mut blk);
            assert!(blk.iter().all(|x| x.is_finite()));
            if step >= 10 {
                peak = peak.max(blk.iter().fold(0.0f32, |a, &x| a.max(x.abs())));
            }
        }
        assert!(peak > 0.05, "Chain remained stuck after NaN input: peak={peak}");
    }

    #[test]
    fn noise_suppressor_loud_transient_after_quiet_does_not_collapse() {
        let mut ns = NoiseSuppressor::new(DenoiserEngine::RnNoise);
        let s = NoiseSettings {
            enabled: true,
            engine: DenoiserEngine::RnNoise,
            strength: 1.0,
            max_reduction_db: 25.0,
            vad_gate: false,
            ..Default::default()
        };
        let mut blk = [0.0f32; BLOCK];
        // Prime RNNoise pre-normalizer to high gain (~4x) on quiet distant harmonic voice (-36 dBFS)
        for step in 0..25 {
            for (i, slot) in blk.iter_mut().enumerate() {
                let t = (step * BLOCK + i) as f32 / SAMPLE_RATE;
                *slot = 0.015
                    * (0.6 * (std::f32::consts::TAU * 180.0 * t).sin()
                        + 0.4 * (std::f32::consts::TAU * 360.0 * t).sin());
            }
            ns.process(&mut blk, &s);
        }
        assert!(ns.norm_gain > 2.5, "expected high RNNoise pre-norm gain, got {}", ns.norm_gain);

        // Sudden loud transient (-2 dBFS, peak ~0.79) must clamp g_in_start so RNNoise doesn't clip
        let mut loud_peak = 0.0f32;
        for step in 0..5 {
            for (i, slot) in blk.iter_mut().enumerate() {
                let t = (step * BLOCK + i) as f32 / SAMPLE_RATE;
                *slot = 0.79
                    * (0.6 * (std::f32::consts::TAU * 180.0 * t).sin()
                        + 0.4 * (std::f32::consts::TAU * 360.0 * t).sin());
            }
            ns.process(&mut blk, &s);
            assert!(blk.iter().all(|v| v.is_finite()));
            if step == 1 {
                loud_peak = blk.iter().fold(0.0f32, |a, &x| a.max(x.abs()));
            }
        }
        assert!(loud_peak > 0.35, "Sudden loud transient collapsed due to pre-norm clipping: peak={loud_peak}");
    }

    #[test]
    fn dfn3_zero_strength_does_not_mute_vad_gate() {
        let mut ns = NoiseSuppressor::new(DenoiserEngine::DeepFilterNet3);
        let s = NoiseSettings {
            enabled: true,
            engine: DenoiserEngine::DeepFilterNet3,
            strength: 0.0,
            vad_gate: true,
            vad_threshold: 0.5,
            ..Default::default()
        };
        let mut blk = [0.0f32; BLOCK];
        for step in 0..10 {
            for (i, slot) in blk.iter_mut().enumerate() {
                let t = (step * BLOCK + i) as f32 / SAMPLE_RATE;
                *slot = 0.3 * (std::f32::consts::TAU * 300.0 * t).sin();
            }
            ns.process(&mut blk, &s);
        }
        assert!(!ns.vad_valid);
        let peak = blk.iter().fold(0.0f32, |a, &x| a.max(x.abs()));
        assert!(peak > 0.2, "DFN3 strength=0 muted audio via vad_gate: peak={peak}");
    }

    #[test]
    fn dfn3_runs_at_unity_without_prenorm_pumping_or_hard_zero_chopping() {
        let mut ns = NoiseSuppressor::new(DenoiserEngine::DeepFilterNet3);
        let s = NoiseSettings {
            enabled: true,
            engine: DenoiserEngine::DeepFilterNet3,
            strength: 1.0,
            max_reduction_db: 60.0,
            vad_gate: false,
            ..Default::default()
        };
        let mut rng = 0x55AA_1234u32;
        let mut blk = [0.0f32; BLOCK];
        let mut noise_out_sq = 0.0f64;
        let mut noise_n = 0usize;
        let mut onset_rms = 0.0f32;
        for f in 0..120 {
            for (i, x) in blk.iter_mut().enumerate() {
                rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
                let n = ((rng >> 8) as f32 / (1u32 << 24) as f32) * 2.0 - 1.0;
                let t = (f * BLOCK + i) as f32 / SAMPLE_RATE;
                let voice = if f >= 100 {
                    0.14 * (std::f32::consts::TAU * 165.0 * t).sin()
                        + 0.09 * (std::f32::consts::TAU * 330.0 * t).sin()
                        + 0.06 * (std::f32::consts::TAU * 660.0 * t).sin()
                } else {
                    0.0
                };
                *x = 0.004 * n + voice;
            }
            ns.process(&mut blk, &s);
            assert!(blk.iter().all(|v| v.is_finite()));
            // DFN3 must never pump norm_gain above unity
            assert!((ns.norm_gain - 1.0).abs() < 1e-6);
            if (60..95).contains(&f) {
                noise_out_sq += blk.iter().map(|&v| (v as f64) * (v as f64)).sum::<f64>();
                noise_n += BLOCK;
            }
            if f == 104 {
                onset_rms = (blk.iter().map(|&v| v * v).sum::<f32>() / BLOCK as f32).sqrt();
            }
        }
        let noise_rms = (noise_out_sq / noise_n as f64).sqrt() as f32;
        assert!(noise_rms < 0.001, "DFN3 failed to suppress steady noise with continuous thresholds: {noise_rms}");
        assert!(onset_rms > 0.02, "DFN3 swallowed speech onset after room noise: onset_rms={onset_rms}");
    }

    #[test]
    fn dc_blocker_protects_dfn3_and_noise_print_from_usb_dc_offset() {
        // Simulate a USB mic with a large -19 dBFS (0.11) constant DC bias + quiet room noise.
        let dc = 0.11f32;
        let mut s = ChainSettings::default();
        s.noise.enabled = true;
        s.noise.engine = DenoiserEngine::DeepFilterNet3;
        s.highpass.enabled = false; // verify DC is removed even BEFORE/WITHOUT High-Pass
        let mut chain = Chain::new(s);
        let mut rng = 0xCAFE_BABEu32;
        let mut blk = [0.0f32; BLOCK];
        let mut last_m = ChainMeters::default();
        for _ in 0..80 {
            for x in &mut blk {
                rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
                let n = ((rng >> 8) as f32 / (1u32 << 24) as f32) * 2.0 - 1.0;
                *x = dc + 0.002 * n;
            }
            last_m = chain.process(&mut blk);
        }
        // Without DC blocking, 0.11 DC pins DFN3 VAD at 1.00 (100%); with DC blocking it drops near 0.
        assert!(last_m.vad < 0.25, "USB DC offset falsely pinned DFN3 VAD high: vad={}", last_m.vad);
        let mean_out = blk.iter().copied().sum::<f32>() / BLOCK as f32;
        assert!(mean_out.abs() < 1e-3, "DC offset leaked through chain: mean_out={mean_out}");

        // Legacy DC-contaminated noise_profile must have bin 0 cleared and bins 1..=2 clamped
        let mut legacy = vec![0.2f32; NOISE_PRINT_BINS];
        legacy[0] = 35.0;
        legacy[1] = 14.0;
        legacy[2] = 2.5;
        legacy[3] = 0.4;
        let mut sp = SpectralProcessor::default();
        sp.set_profile(Some(&legacy), Some(0.0));
        assert_eq!(sp.profile[0], 0.0);
        assert!(sp.profile[1] <= 0.41 && sp.profile[2] <= 0.41);
    }
}
