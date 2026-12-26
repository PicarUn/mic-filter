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

/// Transparent C2 soft-clipper with configurable knee start ratio (`knee_ratio` in `0.5..=0.999`):
/// bit-exact linear below `ceiling * knee_ratio`, then smoothly rounds peaks via `tanh` so output
/// stays strictly within `[-ceiling, ceiling]` without harsh digital flat-top clipping.
#[inline]
fn soft_clip_ceiling_with_knee(x: f32, ceiling: f32, knee_ratio: f32) -> f32 {
    if !x.is_finite() {
        return 0.0;
    }
    let c = if ceiling.is_finite() { ceiling.clamp(1e-4, 1.0) } else { 1.0 };
    let kr = if knee_ratio.is_finite() { knee_ratio.clamp(0.5, 0.999) } else { 0.841_395_14 };
    let knee_start = c * kr;
    let ax = x.abs();
    if ax <= knee_start {
        x
    } else {
        let h = (c - knee_start).max(1e-6);
        let shaped = (knee_start + h * ((ax - knee_start) / h).tanh()).min(c);
        x.signum() * shaped
    }
}

/// Transparent C2 soft-clipper: bit-exact linear below `-1.5 dB` of `ceiling`, then
/// smoothly rounds peaks via `tanh` so output stays strictly within `[-ceiling, ceiling]`
/// without harsh digital flat-top clipping.
#[inline]
fn soft_clip_ceiling(x: f32, ceiling: f32) -> f32 {
    soft_clip_ceiling_with_knee(x, ceiling, 0.841_395_14) // c * 10^(-1.5 / 20)
}

/// Exact ITU-R BS.1770 K-weighting biquad pair at 48 kHz (head-shelf + high-pass).
#[inline]
fn bs1770_k_filters() -> (Biquad, Biquad) {
    (
        Biquad::from_coeffs(1.535_124_9, -2.691_696_2, 1.198_392_8, -1.690_659_3, 0.732_480_8),
        Biquad::from_coeffs(1.0, -2.0, 1.0, -1.990_047_5, 0.990_072_25),
    )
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
    /// 2nd-order unity-magnitude all-pass filter (used for exact Linkwitz-Riley 3-band phase alignment).
    pub fn allpass(&mut self, freq: f32, q: f32) {
        let (c, s) = Self::w0(freq);
        let alpha = s / (2.0 * q.max(0.05));
        self.set(1.0 - alpha, -2.0 * c, 1.0 + alpha, 1.0 + alpha, -2.0 * c, 1.0 - alpha);
    }
    pub fn peak(&mut self, freq: f32, q: f32, gain_db: f32) {
        let (c, s) = Self::w0(freq);
        let a = 10f32.powf(gain_db / 40.0);
        let alpha = s / (2.0 * q.max(0.05));
        self.set(1.0 + alpha * a, -2.0 * c, 1.0 - alpha * a, 1.0 + alpha / a, -2.0 * c, 1.0 - alpha / a);
    }
    #[allow(dead_code)]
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

#[allow(dead_code)]
pub fn configure_eq_band(bq: &mut Biquad, band: &EqBand) {
    match band.kind {
        BandKind::LowShelf => bq.low_shelf(band.freq, band.q, band.gain_db),
        BandKind::Peak => bq.peak(band.freq, band.q, band.gain_db),
        BandKind::HighShelf => bq.high_shelf(band.freq, band.q, band.gain_db),
        BandKind::HighPass => bq.highpass(band.freq, band.q),
        BandKind::LowPass => bq.lowpass(band.freq, band.q),
        BandKind::Notch => bq.notch(band.freq, band.q),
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
    dfn_primed: u8,
    /// Undelayed current-frame VAD (used by upstream stages like De-Clicker & Adaptive Noise-Print).
    live_vad: f32,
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
            dfn_primed: 0,
            live_vad: 0.0,
            gate_gain: 1.0,
            vad_hold_blocks: 0,
            vad: 0.0,
            vad_valid: false,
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
        self.dfn_primed = 0;
        self.live_vad = 0.0;
        self.gate_gain = 1.0;
        self.vad_hold_blocks = 0;
        self.vad = 0.0;
        self.vad_valid = false;
    }

    /// Undelayed VAD from the most recent processed block (avoids 30 ms extra delay for upstream stages).
    #[inline]
    pub fn upstream_vad(&self) -> Option<f32> {
        self.vad_valid.then_some(self.live_vad)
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
                self.live_vad = self.vad;
                self.vad_valid = true;
                let out_pair = self.rn_delayed_pair;
                self.rn_delayed_pair = (g_in_start, g_curr);
                (out_pair, self.vad)
            }
            DenoiserEngine::DeepFilterNet3 => {
                // dfn3_rs already applies scale-invariant 1-second ERB mean normalization and
                // complex unit normalization internally; pass unity-gain float32 PCM with +24 dB
                // headroom preserved so downstream Compressor/Limiter handle hot peaks cleanly.
                for (d, x) in self.scratch_in.iter_mut().zip(block.iter()) {
                    *d = if x.is_finite() { x.clamp(-16.0, 16.0) } else { 0.0 };
                }
                let raw_atten = if !wet_amt.is_finite() || wet_amt <= 0.001 {
                    0.0
                } else if wet_amt >= 0.999 {
                    100.0
                } else {
                    (-20.0 * (1.0 - wet_amt).log10()).clamp(0.0, 100.0)
                };
                let eff_atten_db = if raw_atten.is_finite() { raw_atten } else { 0.0 };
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
                let live_vad = if self.vad_valid && lsnr.is_finite() {
                    ((lsnr + 6.0) / 16.0).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                self.live_vad = live_vad;
                let aligned_vad = if self.dfn_primed >= 3 {
                    self.dfn_vad_hist[0]
                } else {
                    self.dfn_primed += 1;
                    live_vad
                };
                self.dfn_vad_hist.copy_within(1.., 0);
                self.dfn_vad_hist[2] = live_vad;
                self.vad = if self.vad_valid { aligned_vad } else { 0.0 };
                ((1.0, 1.0), live_vad.max(aligned_vad))
            }
        };

        // Optional voice-activity gate with 250 ms hold and natural configurable attenuation floor
        // so brief VAD dips never chop words and silence avoids the jarring "vacuum mute" effect.
        const VAD_HOLD_BLOCKS: usize = 25; // 250 ms @ 10 ms/block
        let gate_floor = if s.vad_gate_floor_db <= -79.5 {
            0.0
        } else {
            db_to_lin(s.vad_gate_floor_db.clamp(-80.0, -6.0))
        };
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
            gate_floor
        };
        let start = self.gate_gain;
        // Fast open (one 10 ms block), smooth natural close toward `gate_floor` after hold expires
        let end = if target > start {
            target
        } else {
            let next = start + (target - start) * 0.18;
            if (next - target).abs() < 1e-5 { target } else { next }
        };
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
// De-Click: Short-window mouth-noise, sharp key-tick & VAD-gated mid-band "thock" softener (0 ms)
// ---------------------------------------------------------------------------
pub struct DeClicker {
    hp: Biquad,
    split_hp: Biquad,
    fast_env: f32,
    slow_env: f32,
    gain_db: f32,
    mid_det: Biquad,
    mid_split: Biquad,
    mid_fast_env: f32,
    mid_slow_env: f32,
    mid_gain_db: f32,
    pub reduction_db: f32,
}
impl Default for DeClicker {
    fn default() -> Self {
        let mut hp = Biquad::default();
        hp.highpass(2400.0, std::f32::consts::FRAC_1_SQRT_2);
        let mut split_hp = Biquad::default();
        split_hp.highpass_1p(2400.0);
        // 400..=2400 Hz mechanical keyboard "thock" / desk-tap detector & strictly passive split
        let mut mid_det = Biquad::default();
        mid_det.bandpass(1000.0, 0.65);
        let mut mid_split = Biquad::default();
        mid_split.bandpass(1000.0, 0.55);
        Self {
            hp,
            split_hp,
            fast_env: 0.0,
            slow_env: 0.0,
            gain_db: 0.0,
            mid_det,
            mid_split,
            mid_fast_env: 0.0,
            mid_slow_env: 0.0,
            mid_gain_db: 0.0,
            reduction_db: 0.0,
        }
    }
}
impl DeClicker {
    pub fn reset_state(&mut self) {
        self.hp.reset_state();
        self.split_hp.reset_state();
        self.fast_env = 0.0;
        self.slow_env = 0.0;
        self.gain_db = 0.0;
        self.mid_det.reset_state();
        self.mid_split.reset_state();
        self.mid_fast_env = 0.0;
        self.mid_slow_env = 0.0;
        self.mid_gain_db = 0.0;
        self.reduction_db = 0.0;
    }
    #[allow(dead_code)]
    pub fn process(&mut self, block: &mut [f32; BLOCK], s: &NoiseSettings) {
        self.process_with_vad(block, s, None);
    }
    pub fn process_with_vad(&mut self, block: &mut [f32; BLOCK], s: &NoiseSettings, vad_opt: Option<f32>) {
        if !s.declick_enabled || s.declick_amount <= 0.005 {
            if self.fast_env > 0.0
                || self.slow_env > 0.0
                || self.gain_db != 0.0
                || self.mid_fast_env > 0.0
                || self.mid_slow_env > 0.0
                || self.mid_gain_db != 0.0
                || self.reduction_db != 0.0
            {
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

        let do_mid = s.declick_midband;
        let mid_fast_att = coef(0.15);
        let mid_fast_rel = coef(6.0);
        let mid_slow_att = coef(30.0);
        let mid_slow_rel = coef(70.0);
        let mid_g_att = coef(0.15);
        let mid_g_rel = coef(18.0);
        let mid_floor_lin = db_to_lin(-56.0);
        let mid_min_trigger_lin = db_to_lin(-44.0);
        let mid_ratio_thresh = 4.6 - amt * 1.8;
        let mid_max_red = -(5.0 + amt * 11.0);
        let mid_slope = 0.85 + amt * 0.65;
        // VAD-aware speech protection: leave crisp voiced consonants untouched when vad >= 0.45
        let mid_vad_weight = match vad_opt {
            Some(v) => {
                if v >= 0.45 {
                    0.0
                } else {
                    ((0.45 - v) / 0.25).clamp(0.0, 1.0)
                }
            }
            None => 1.0,
        };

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

            if do_mid {
                let det_mid = self.mid_det.process(*x);
                let split_mid = self.mid_split.process(*x);
                let am = det_mid.abs();
                self.mid_fast_env =
                    am + (self.mid_fast_env - am) * if am > self.mid_fast_env { mid_fast_att } else { mid_fast_rel };
                self.mid_slow_env =
                    am + (self.mid_slow_env - am) * if am > self.mid_slow_env { mid_slow_att } else { mid_slow_rel };
                let mid_base = self.mid_slow_env.max(mid_floor_lin);
                let mid_ratio = self.mid_fast_env / mid_base;
                let mid_target = if mid_vad_weight > 0.001
                    && self.mid_fast_env > mid_min_trigger_lin
                    && mid_ratio > mid_ratio_thresh
                {
                    let over_db = lin_to_db(mid_ratio / mid_ratio_thresh);
                    (-over_db * mid_slope * mid_vad_weight).max(mid_max_red * mid_vad_weight)
                } else {
                    0.0
                };
                self.mid_gain_db = mid_target
                    + (self.mid_gain_db - mid_target)
                        * if mid_target < self.mid_gain_db { mid_g_att } else { mid_g_rel };
                if self.mid_gain_db < -0.01 {
                    let gm = db_to_lin(self.mid_gain_db);
                    *x -= split_mid * (1.0 - gm);
                    max_cut = max_cut.min(self.mid_gain_db);
                }
            }
        }
        if !do_mid && (self.mid_fast_env > 0.0 || self.mid_slow_env > 0.0 || self.mid_gain_db != 0.0) {
            self.mid_det.reset_state();
            self.mid_split.reset_state();
            self.mid_fast_env = 0.0;
            self.mid_slow_env = 0.0;
            self.mid_gain_db = 0.0;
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
        if self.mid_fast_env < DENORM_FLOOR {
            self.mid_fast_env = 0.0;
        }
        if self.mid_slow_env < DENORM_FLOOR {
            self.mid_slow_env = 0.0;
        }
        if self.mid_gain_db.abs() < DENORM_FLOOR {
            self.mid_gain_db = 0.0;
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
        // Remove per-frame DC before windowing (scrubbing any non-finite driver samples).
        let mut frame_sum = 0.0f32;
        for &x in &samples[pos..pos + STFT_N] {
            if x.is_finite() {
                frame_sum += x;
            }
        }
        let frame_mean = frame_sum / STFT_N as f32;
        for i in 0..STFT_N {
            let s = samples[pos + i];
            let clean = if s.is_finite() { s } else { 0.0 };
            re[i] = (clean - frame_mean) * win[i];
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

/// Returns `true` when the 512-pt STFT stage (Noise-Print, De-Reverb, or De-Harshness) will
/// actually process audio and introduce `STFT_N` samples of latency.
pub fn spectral_is_active(s: &NoiseSettings, profile: Option<&[f32]>) -> bool {
    let has_prof = profile.is_some_and(|p| p.len() == NOISE_PRINT_BINS && p.iter().any(|&v| v > 1e-7));
    (s.noise_print_enabled && has_prof && s.noise_print_amount > 0.005)
        || (s.dereverb_enabled && s.dereverb_amount > 0.005)
        || (s.deharsh_enabled && s.deharsh_amount > 0.005)
}

const STFT_Q_CAP: usize = STFT_N * 3; // 1536 samples — strictly stack-allocated (zero heap allocations)

pub struct SpectralProcessor {
    win: [f32; STFT_N],
    prev_in: [f32; STFT_HOP],
    in_q: [f32; STFT_Q_CAP],
    in_len: usize,
    out_q: [f32; STFT_Q_CAP],
    out_len: usize,
    ola_tail: [f32; STFT_HOP],
    re: [f32; STFT_N],
    im: [f32; STFT_N],
    profile: [f32; NOISE_PRINT_BINS],
    baseline_profile: [f32; NOISE_PRINT_BINS],
    profile_gain_db: Option<f32>,
    has_profile: bool,
    adapt_quiet_blocks: u16,
    prev_hop_pow: f32,
    was_adaptive: bool,
    gain_smooth: [f32; NOISE_PRINT_BINS],
    prev_out_pow: [f32; NOISE_PRINT_BINS],
    derev_weights: [f32; NOISE_PRINT_BINS],
    rev_delay: [[f32; NOISE_PRINT_BINS]; DEREV_DELAY_HOPS],
    rev_pos: usize,
    rev_late: [f32; NOISE_PRINT_BINS],
    rev_prev_pow: [f32; NOISE_PRINT_BINS],
    rev_steady: [f32; NOISE_PRINT_BINS],
    deharsh_env: [f32; NOISE_PRINT_BINS],
    was_deharsh: bool,
    pub deharsh_red_db: f32,
    was_active: bool,
    was_rev: bool,
}

impl Default for SpectralProcessor {
    fn default() -> Self {
        let win = std::array::from_fn(|n| (std::f32::consts::PI * n as f32 / STFT_N as f32).sin());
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
            in_q: [0.0; STFT_Q_CAP],
            in_len: 0,
            out_q: [0.0; STFT_Q_CAP],
            out_len: STFT_HOP,
            ola_tail: [0.0; STFT_HOP],
            re: [0.0; STFT_N],
            im: [0.0; STFT_N],
            profile: [0.0; NOISE_PRINT_BINS],
            baseline_profile: [0.0; NOISE_PRINT_BINS],
            profile_gain_db: None,
            has_profile: false,
            adapt_quiet_blocks: 0,
            prev_hop_pow: 0.0,
            was_adaptive: false,
            gain_smooth: [1.0; NOISE_PRINT_BINS],
            prev_out_pow: [0.0; NOISE_PRINT_BINS],
            derev_weights,
            rev_delay: [[0.0; NOISE_PRINT_BINS]; DEREV_DELAY_HOPS],
            rev_pos: 0,
            rev_late: [0.0; NOISE_PRINT_BINS],
            rev_prev_pow: [0.0; NOISE_PRINT_BINS],
            rev_steady: [0.0; NOISE_PRINT_BINS],
            deharsh_env: [0.0; NOISE_PRINT_BINS],
            was_deharsh: false,
            deharsh_red_db: 0.0,
            was_active: false,
            was_rev: false,
        }
    }
}

impl SpectralProcessor {
    pub fn set_profile(&mut self, prof: Option<&[f32]>, profile_gain_db: Option<f32>) {
        self.adapt_quiet_blocks = 0;
        if let Some(p) = prof {
            if p.len() == NOISE_PRINT_BINS {
                for (dst, &src) in self.profile.iter_mut().zip(p.iter()) {
                    *dst = if src.is_finite() && src > 0.0 { src } else { 0.0 };
                }
                // Never subtract DC (bin 0). If a legacy profile was learned with a large USB ADC
                // DC offset (bin 0 > 3.0), also clamp sine-window DC leakage in bins 1..=2 so
                // chest voice (90-190 Hz) isn't hollowed out.
                if self.profile[0] > 3.0 {
                    let cap = self.profile[3];
                    self.profile[1] = self.profile[1].min(cap);
                    self.profile[2] = self.profile[2].min(cap);
                }
                self.profile[0] = 0.0;
                self.baseline_profile = self.profile;
                self.profile_gain_db = profile_gain_db.filter(|g| g.is_finite());
                self.has_profile = self.profile.iter().any(|&v| v > 1e-7);
                return;
            }
        }
        self.profile.fill(0.0);
        self.baseline_profile.fill(0.0);
        self.profile_gain_db = None;
        self.has_profile = false;
    }

    pub fn is_active(&self, s: &NoiseSettings) -> bool {
        (s.noise_print_enabled && self.has_profile && s.noise_print_amount > 0.005)
            || (s.dereverb_enabled && s.dereverb_amount > 0.005)
            || (s.deharsh_enabled && s.deharsh_amount > 0.005)
    }

    pub fn reset_state(&mut self) {
        self.prev_in.fill(0.0);
        self.in_len = 0;
        self.out_q[..STFT_HOP].fill(0.0);
        self.out_len = STFT_HOP;
        self.ola_tail.fill(0.0);
        self.gain_smooth.fill(1.0);
        self.prev_out_pow.fill(0.0);
        self.adapt_quiet_blocks = 0;
        self.prev_hop_pow = 0.0;
        for d in &mut self.rev_delay {
            d.fill(0.0);
        }
        self.rev_pos = 0;
        self.rev_late.fill(0.0);
        self.rev_prev_pow.fill(0.0);
        self.rev_steady.fill(0.0);
        self.deharsh_env.fill(0.0);
        self.was_deharsh = false;
        self.deharsh_red_db = 0.0;
        self.was_active = false;
        self.was_rev = false;
    }

    fn reset_dereverb_state(&mut self) {
        for d in &mut self.rev_delay {
            d.fill(0.0);
        }
        self.rev_pos = 0;
        self.rev_late.fill(0.0);
        self.rev_prev_pow.fill(0.0);
        self.rev_steady.fill(0.0);
    }

    #[allow(dead_code)]
    pub fn process(&mut self, block: &mut [f32; BLOCK], s: &NoiseSettings, input_gain_db: f32) {
        self.process_with_vad(block, s, input_gain_db, None);
    }

    pub fn process_with_vad(
        &mut self,
        block: &mut [f32; BLOCK],
        s: &NoiseSettings,
        input_gain_db: f32,
        vad_opt: Option<f32>,
    ) {
        if !s.noise_print_adaptive && self.was_adaptive {
            self.profile = self.baseline_profile;
            self.adapt_quiet_blocks = 0;
        }
        self.was_adaptive = s.noise_print_adaptive;

        let active = self.is_active(s);
        let fade_out = self.was_active && !active;
        if !active && !fade_out {
            self.adapt_quiet_blocks = 0;
            self.deharsh_red_db = 0.0;
            return;
        }
        let fade_in = !self.was_active && active;
        let dry = if fade_in || fade_out { Some(*block) } else { None };
        self.was_active = active;

        if self.in_len + BLOCK > STFT_Q_CAP {
            self.reset_state();
            self.was_active = active;
        }
        self.in_q[self.in_len..self.in_len + BLOCK].copy_from_slice(block);
        self.in_len += BLOCK;
        let use_np = active && s.noise_print_enabled && self.has_profile && s.noise_print_amount > 0.005;
        let np_amt = s.noise_print_amount.clamp(0.0, 1.0);
        let np_alpha = 0.55 + np_amt * 1.15;
        let np_floor = db_to_lin(-(6.0 + np_amt * 24.0));
        // Scale learned noise-print magnitude to track any post-learning changes to Input Gain
        let np_gain_lin = self
            .profile_gain_db
            .map_or(1.0, |ref_db| db_to_lin(input_gain_db - ref_db));
        let np_gain_sq = np_gain_lin * np_gain_lin;
        let np_power_scale = np_gain_sq * np_alpha;

        // Adaptive VAD-gated noise-print tracking: only adapt bins during confirmed non-speech
        // (vad < 0.10 for >= 50 ms), strictly bounded within 0.5x..=2.5x of the baseline profile.
        let can_adapt = if use_np && s.noise_print_adaptive {
            if let Some(v) = vad_opt {
                if v < 0.10 {
                    self.adapt_quiet_blocks = self.adapt_quiet_blocks.saturating_add(1);
                    self.adapt_quiet_blocks >= 5
                } else {
                    self.adapt_quiet_blocks = 0;
                    false
                }
            } else {
                self.adapt_quiet_blocks = 0;
                false
            }
        } else {
            self.adapt_quiet_blocks = 0;
            false
        };

        let use_rev = active && s.dereverb_enabled && s.dereverb_amount > 0.005;
        if !use_rev && self.was_rev {
            self.reset_dereverb_state();
        }
        self.was_rev = use_rev;
        let use_deharsh = active && s.deharsh_enabled && s.deharsh_amount > 0.005;
        if !use_deharsh && self.was_deharsh {
            self.deharsh_env.fill(0.0);
            self.deharsh_red_db = 0.0;
        }
        self.was_deharsh = use_deharsh;
        let dh_amt = s.deharsh_amount.clamp(0.0, 1.0);
        // Gate De-Harshness with neural VAD when available so non-speech room noise never pumps it
        let dh_vad_scale = match vad_opt {
            Some(v) => ((v - 0.12) / 0.28).clamp(0.0, 1.0),
            None => 1.0,
        };
        let mut block_deharsh_peak = 0.0f32;
        let rev_amt = s.dereverb_amount.clamp(0.0, 1.0);
        let hop_ms = STFT_HOP as f32 * 1000.0 / SAMPLE_RATE;
        let rev_decay = (-hop_ms / s.dereverb_decay_ms.clamp(100.0, 800.0)).exp();
        let rev_inject = 1.0 - rev_decay;
        let rev_scale = 0.25 + rev_amt * 1.25;
        let rev_floor = db_to_lin(-(rev_amt * 15.0));

        while self.in_len >= STFT_HOP {
            for i in 0..STFT_HOP {
                self.re[i] = self.prev_in[i] * self.win[i];
                let cur = self.in_q[i];
                self.re[STFT_HOP + i] = cur * self.win[STFT_HOP + i];
                self.prev_in[i] = cur;
            }
            self.in_q.copy_within(STFT_HOP..self.in_len, 0);
            self.in_len -= STFT_HOP;
            self.im.fill(0.0);

            fft_in_place(&mut self.re, &mut self.im);

            // Stationarity / onset-jump guard: skip adaptive profile updates on any hop that
            // suddenly jumps >3x above the previous hop's power (blocks sudden speech onsets /
            // coughs during 10 ms VAD lag, while steady fan/AC speed ramps adapt cleanly).
            let mut bin_pow = [0.0f32; NOISE_PRINT_BINS];
            let mut p_sig_total = 0.0f32;
            for k in 1..NOISE_PRINT_BINS {
                let p = self.re[k] * self.re[k] + self.im[k] * self.im[k];
                bin_pow[k] = p;
                p_sig_total += p;
            }
            let adapt_this_hop = can_adapt && (self.prev_hop_pow <= 1e-12 || p_sig_total <= 3.0 * self.prev_hop_pow);
            self.prev_hop_pow = p_sig_total;

            let mut raw_g = [1.0f32; NOISE_PRINT_BINS];
            for (k, rg) in raw_g.iter_mut().enumerate() {
                if k == 0 {
                    *rg = 1.0;
                    continue;
                }
                let p_sig = bin_pow[k];
                let mut g = 1.0f32;
                if use_np {
                    let p_noise = self.profile[k] * self.profile[k] * np_power_scale;
                    // Ephraim-Malah Decision-Directed a priori SNR estimator (0 ms added latency):
                    // blends previous clean output SNR (0.92) with current instantaneous excess (0.08)
                    // to eliminate metallic "musical noise" bubbles at high suppression strength.
                    let gamma = p_sig / (p_noise + 1e-12);
                    let xi_prev = self.prev_out_pow[k] / (p_noise + 1e-12);
                    let xi = (0.92 * xi_prev + 0.08 * (gamma - 1.0).max(0.0)).max(0.0);
                    let g_np = (xi / (xi + 0.85)).sqrt().clamp(np_floor, 1.0);
                    g *= g_np;

                    if adapt_this_hop {
                        let base = self.baseline_profile[k];
                        if base > 1e-7 {
                            // Scale single-hop magnitude by 1.38 to match `learn_noise_profile`'s
                            // `mean + 0.85 * std` Rayleigh equilibrium without downward drift.
                            let obs_mag = (p_sig.sqrt() / np_gain_lin.max(1e-6)) * 1.38;
                            let lo = base * 0.5;
                            let hi = base * 2.5;
                            let target = obs_mag.clamp(lo, hi);
                            self.profile[k] = (self.profile[k] * 0.992 + target * 0.008).clamp(lo, hi);
                        }
                    }
                }
                if use_rev {
                    let p_del = self.rev_delay[self.rev_pos][k];
                    self.rev_delay[self.rev_pos][k] = p_sig;
                    // Smooth unity-normalized leaky late-reverb estimator with sustained-vowel
                    // protection: steady non-decaying voiced harmonics relax subtraction by up to
                    // 65%, while decaying post-syllable tails keep full late-reflection suppression.
                    let rl = self.rev_late[k] * rev_decay + p_del * rev_inject;
                    self.rev_late[k] = if rl < DENORM_FLOOR { 0.0 } else { rl };
                    let prev_p = self.rev_prev_pow[k];
                    self.rev_prev_pow[k] = p_sig;
                    let is_steady_tone = prev_p > 1e-8
                        && p_sig >= prev_p * 0.72
                        && p_sig <= prev_p * 1.45
                        && p_sig >= self.rev_late[k] * 0.85;
                    let steady_target = if is_steady_tone { 1.0 } else { 0.0 };
                    let steady_c = if is_steady_tone { 0.14 } else { 0.45 };
                    let ns = self.rev_steady[k] + (steady_target - self.rev_steady[k]) * steady_c;
                    self.rev_steady[k] = if ns < 1e-4 { 0.0 } else { ns };
                    let vowel_relax = 1.0 - 0.65 * self.rev_steady[k];
                    let w_rev = self.derev_weights[k];
                    let p_sub = self.rev_late[k] * rev_scale * w_rev * vowel_relax;
                    let bin_floor = 1.0 - (1.0 - rev_floor) * w_rev;
                    let g_rev = ((p_sig - p_sub).max(0.0) / (p_sig + 1e-12)).sqrt().clamp(bin_floor, 1.0);
                    g *= g_rev;
                }
                // Automatic Room Resonance / De-Harshness Suppressor ("Soothe-lite", 375 Hz..=5 kHz):
                // Detects narrowband ringing peaks sticking >4.5 dB above local spectral neighbors,
                // weighted toward the 1.2–4.8 kHz ear-fatigue zone and gated by neural VAD so
                // chest fundamentals (<375 Hz) and quiet non-speech noise stay untouched.
                if use_deharsh && (4..=54).contains(&k) {
                    let mut nb_sum = 0.0f32;
                    let mut nb_cnt = 0u32;
                    for d in [2usize, 3, 4] {
                        if k > d {
                            nb_sum += bin_pow[k - d];
                            nb_cnt += 1;
                        }
                        if k + d < NOISE_PRINT_BINS {
                            nb_sum += bin_pow[k + d];
                            nb_cnt += 1;
                        }
                    }
                    let local_env = if nb_cnt > 0 { nb_sum / nb_cnt as f32 } else { p_sig };
                    let hz = k as f32 * (SAMPLE_RATE / STFT_N as f32);
                    let band_w = if hz < 1200.0 {
                        0.55 + 0.45 * ((hz - 375.0) / 825.0).clamp(0.0, 1.0)
                    } else {
                        1.0
                    };
                    let over_db = if p_sig > 1e-7 && dh_vad_scale > 0.01 {
                        let ratio_db = 10.0 * ((p_sig + 1e-12) / (local_env + 1e-10)).log10();
                        (ratio_db - 4.5).max(0.0) * band_w * dh_vad_scale
                    } else {
                        0.0
                    };
                    let prev = self.deharsh_env[k];
                    let alpha = if over_db > prev { 0.32 } else { 0.14 };
                    let next = prev + (over_db - prev) * alpha;
                    self.deharsh_env[k] = if next < 1e-4 { 0.0 } else { next };
                    if self.deharsh_env[k] > 0.05 {
                        let cut_db = (self.deharsh_env[k] * (0.25 + 0.55 * dh_amt)).min(10.0 * dh_amt);
                        g *= db_to_lin(-cut_db);
                        block_deharsh_peak = block_deharsh_peak.max(cut_db);
                    }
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
                let out_p = bin_pow[k] * g * g;
                self.prev_out_pow[k] = if out_p < DENORM_FLOOR { 0.0 } else { out_p };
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
                if self.out_len < STFT_Q_CAP {
                    self.out_q[self.out_len] = y;
                    self.out_len += 1;
                }
                self.ola_tail[i] = self.re[STFT_HOP + i] * inv_n * self.win[STFT_HOP + i];
            }
        }

        self.deharsh_red_db = if use_deharsh {
            block_deharsh_peak.max(self.deharsh_red_db * 0.80)
        } else {
            0.0
        };
        if self.out_len >= BLOCK {
            block.copy_from_slice(&self.out_q[..BLOCK]);
            self.out_q.copy_within(BLOCK..self.out_len, 0);
            self.out_len -= BLOCK;
        }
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
// High-pass (12 or 24 dB/oct) + 50/60 Hz Hum Notches + Surgical Whine Notches + Dynamic De-Plosive
// ---------------------------------------------------------------------------
pub struct HighPass {
    stages: [Biquad; 2],
    hum: [Biquad; 3],
    whine: [Biquad; 3],
    steep: bool,
    hum_count: usize,
    whine_active: [bool; 3],
    plosive_lp: Biquad,
    plosive_split: Biquad,
    plosive_mid: Biquad,
    low_env: f32,
    low_slow_env: f32,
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
            whine: [Biquad::default(); 3],
            steep: false,
            hum_count: 0,
            whine_active: [false; 3],
            plosive_lp,
            plosive_split,
            plosive_mid,
            low_env: 0.0,
            low_slow_env: 0.0,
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
        // Up to 3 zero-latency surgical high-Q (Q = 18.0) tonal whine notches (200..=12000 Hz),
        // mapped 1-to-1 to their own fixed biquad slot so disabling one never shifts Q=18 state.
        for (slot, &hz) in s.whine_notches_hz.iter().enumerate() {
            if hz.is_finite() && (200.0..=12000.0).contains(&hz) {
                self.whine[slot].notch(hz, 18.0);
                self.whine_active[slot] = true;
            } else {
                self.whine[slot] = Biquad::default();
                self.whine_active[slot] = false;
            }
        }
    }
    pub fn reset_state(&mut self) {
        self.stages[0].reset_state();
        self.stages[1].reset_state();
        for bq in &mut self.hum {
            bq.reset_state();
        }
        for bq in &mut self.whine {
            bq.reset_state();
        }
        self.plosive_lp.reset_state();
        self.plosive_split.reset_state();
        self.plosive_mid.reset_state();
        self.low_env = 0.0;
        self.low_slow_env = 0.0;
        self.mid_env = 0.0;
        self.plosive_gain_db = 0.0;
        self.deplosive_db = 0.0;
    }
    pub fn process(&mut self, block: &mut [f32; BLOCK], s: &HighPassSettings) {
        let do_deplosive = s.deplosive_enabled && s.deplosive_amount > 0.005;
        let amt = s.deplosive_amount.clamp(0.0, 1.0);
        let low_att = coef(1.0);
        let low_rel = coef(35.0);
        let low_slow_att = coef(45.0);
        let low_slow_rel = coef(110.0);
        let mid_att = coef(2.0);
        let mid_rel = coef(40.0);
        let g_att = coef(1.2);
        let g_rel = coef(50.0);
        let low_thresh = db_to_lin(-34.0);
        let low_slow_floor = db_to_lin(-52.0);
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
            for i in 0..3 {
                if self.whine_active[i] {
                    y = self.whine[i].process(y);
                }
            }

            if do_deplosive {
                let low = self.plosive_lp.process(y);
                let split_low = self.plosive_split.process(y);
                let la = low.abs();
                self.low_env = la + (self.low_env - la) * if la > self.low_env { low_att } else { low_rel };
                self.low_slow_env = la
                    + (self.low_slow_env - la)
                        * if la > self.low_slow_env { low_slow_att } else { low_slow_rel };
                let ma = self.plosive_mid.process(y).abs();
                self.mid_env = ma + (self.mid_env - ma) * if ma > self.mid_env { mid_att } else { mid_rel };

                let target = if self.low_env > low_thresh && self.low_env > self.mid_env * ratio_thresh_lin {
                    let excess_db = (lin_to_db(self.low_env) - lin_to_db(self.mid_env)) - ratio_offset_db;
                    if excess_db > 0.0 {
                        // Transient-slope guard: deep held male vowels (80–120 Hz) bring `low_slow_env`
                        // up to match `low_env` (crest ~1.0) and still carry mid-range formants; true
                        // P/B air blasts surge rapidly (crest > 1.3) or have extreme sub-low excess (>10 dB).
                        let crest = self.low_env / self.low_slow_env.max(low_slow_floor);
                        let burst_w = if excess_db >= 10.0 {
                            1.0
                        } else {
                            ((crest - 1.15) / 0.55).clamp(0.15, 1.0)
                        };
                        (-excess_db * (0.85 + amt * 0.65) * burst_w).max(max_cut)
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
            if self.low_slow_env < DENORM_FLOOR {
                self.low_slow_env = 0.0;
            }
            if self.mid_env < DENORM_FLOOR {
                self.mid_env = 0.0;
            }
            if self.plosive_gain_db.abs() < DENORM_FLOOR {
                self.plosive_gain_db = 0.0;
            }
        } else if self.low_env > 0.0 || self.low_slow_env > 0.0 || self.mid_env > 0.0 || self.plosive_gain_db != 0.0 {
            self.plosive_lp.reset_state();
            self.plosive_split.reset_state();
            self.plosive_mid.reset_state();
            self.low_env = 0.0;
            self.low_slow_env = 0.0;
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
            + self.whine[0].response_db(f)
            + self.whine[1].response_db(f)
            + self.whine[2].response_db(f)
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
    vad_bias_db: f32,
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
            vad_bias_db: 0.0,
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
        self.vad_bias_db = 0.0;
        self.hold_left = 0;
        self.is_open = false;
        self.gain_db = 0.0;
        self.reduction_db = 0.0;
    }
    pub fn process(&mut self, block: &mut [f32; BLOCK], s: &ExpanderSettings, vad_opt: Option<f32>) {
        let det_att = coef(1.0);
        let det_rel = coef(20.0);
        let att = coef(s.attack_ms);
        let rel = coef(s.release_ms);
        let hold_samples = (s.hold_ms.max(0.0) * 0.001 * SAMPLE_RATE) as usize;
        let hyst = s.hysteresis_db.clamp(0.0, 18.0);
        let close_thresh = s.threshold_db - hyst;
        let la = ((s.lookahead_ms.clamp(0.0, 10.0) * 0.001 * SAMPLE_RATE).round() as usize)
            .min(EXP_MAX_LOOKAHEAD - 1);

        // Unified VAD-Assisted Smart Expander: dynamically biases the effective threshold using
        // neural speech probability (raise up to +12*amt dB on non-speech to reject keyboard/desk
        // impacts; lower up to -6*amt dB on speech to preserve quiet distant speech tails).
        let vad_active = s.vad_assist && s.vad_assist_amount > 0.001 && vad_opt.is_some();
        let target_bias = if let Some(vad) = vad_opt.filter(|_| vad_active) {
            let amt = s.vad_assist_amount.clamp(0.0, 1.0);
            let v = vad.clamp(0.0, 1.0);
            if v < 0.25 {
                ((0.25 - v) / 0.25) * 12.0 * amt
            } else if v > 0.65 {
                -((v - 0.65) / 0.35) * 6.0 * amt
            } else {
                0.0
            }
        } else {
            self.vad_bias_db = 0.0;
            0.0
        };
        let bias_down = coef(8.0);
        let bias_up = coef(30.0);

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

            let (eff_thresh, eff_close_thresh) = if vad_active {
                let bc = if target_bias < self.vad_bias_db { bias_down } else { bias_up };
                self.vad_bias_db = target_bias + (self.vad_bias_db - target_bias) * bc;
                let t = (s.threshold_db + self.vad_bias_db).clamp(-90.0, -4.0);
                (t, t - hyst)
            } else {
                (s.threshold_db, close_thresh)
            };

            if lvl >= eff_thresh {
                self.is_open = true;
                self.hold_left = hold_samples;
            } else if self.is_open {
                if lvl >= eff_close_thresh {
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
                // While closed, attenuate relative to the effective Open threshold so noise inside
                // [eff_close_thresh, eff_thresh) stays attenuated until voice crosses eff_thresh.
                expander_transfer_at(lvl, eff_thresh, s.ratio, s.range_db) - lvl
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
        if self.env < DENORM_FLOOR {
            self.env = 0.0;
        }
        if self.vad_bias_db.abs() < DENORM_FLOOR {
            self.vad_bias_db = 0.0;
        }
        if self.gain_db.abs() < DENORM_FLOOR {
            self.gain_db = 0.0;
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
    detector_hp: Biquad,
    voice_ref: Biquad,
    split: Biquad,
    split_hp: Biquad,
    breath_bp: Biquad,
    voiced_lp: Biquad,
    env: f32,
    body_env: f32,
    gain_db: f32,
    breath_env: f32,
    voiced_env: f32,
    breath_confirm: usize,
    breath_gain_db: f32,
    was_audition: bool,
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
            detector_hp: Biquad::default(),
            voice_ref: Biquad::default(),
            split: Biquad::default(),
            split_hp: Biquad::default(),
            breath_bp,
            voiced_lp,
            env: 0.0,
            body_env: 0.0,
            gain_db: 0.0,
            breath_env: 0.0,
            voiced_env: 0.0,
            breath_confirm: 0,
            breath_gain_db: 0.0,
            was_audition: false,
            reduction_db: 0.0,
            debreath_db: 0.0,
        }
    }
}
impl DeEsser {
    pub fn configure(&mut self, s: &DeEsserSettings) {
        self.detector.bandpass(s.freq, 2.0);
        self.detector_hp.highpass((s.freq * 0.78).clamp(1800.0, 10_000.0), std::f32::consts::FRAC_1_SQRT_2);
        // Tracks low-mid vocal body (< 2.2 kHz) so smart mode distinguishes true 's'/'sh'
        // sibilance from normal loud voiced vowels at any mic distance.
        self.voice_ref.lowpass((s.freq * 0.42).clamp(600.0, 2200.0), std::f32::consts::FRAC_1_SQRT_2);
        // Bell mode: surgical constant-0dB-peak RBJ bandpass (Q = 1.6).
        self.split.bandpass(s.freq, 1.6);
        // Shelf mode: strictly passive 1st-order highpass split (`|1 - (1 - g) * H(w)| <= 1`)
        // so bright 8–12 kHz air harmonics on sharp 's' sounds are tamed together smoothly.
        self.split_hp.highpass_1p((s.freq * 0.78).clamp(1800.0, 10_000.0));
    }
    pub fn reset_state(&mut self) {
        self.detector.reset_state();
        self.detector_hp.reset_state();
        self.voice_ref.reset_state();
        self.split.reset_state();
        self.split_hp.reset_state();
        self.breath_bp.reset_state();
        self.voiced_lp.reset_state();
        self.env = 0.0;
        self.body_env = 0.0;
        self.gain_db = 0.0;
        self.breath_env = 0.0;
        self.voiced_env = 0.0;
        self.breath_confirm = 0;
        self.breath_gain_db = 0.0;
        self.was_audition = false;
        self.reduction_db = 0.0;
        self.debreath_db = 0.0;
    }
    #[allow(dead_code)]
    pub fn process(&mut self, block: &mut [f32; BLOCK], s: &DeEsserSettings) {
        self.process_with_vad(block, s, None);
    }
    pub fn process_with_vad(&mut self, block: &mut [f32; BLOCK], s: &DeEsserSettings, vad_opt: Option<f32>) {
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
        let audition_xchg = s.audition != self.was_audition;
        let do_breath = !s.audition && s.debreath_enabled && s.debreath_amount > 0.005;
        // When neural VAD confidently detects active speech (>= 0.62), inhibit breath ducking
        // so soft unvoiced words ("hello", "five", "think") stay crisp and untouched.
        let vad_speech_guard = vad_opt.is_some_and(|v| v >= 0.62);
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

        let mut alt_buf = [0.0f32; BLOCK];
        let mut max_red = 0f32;
        let mut max_breath_red = 0f32;
        for (i, x) in block.iter_mut().enumerate() {
            let det_bell = self.detector.process(*x);
            let det_shelf = self.detector_hp.process(*x);
            let side_sig = if s.shelf_mode { det_shelf } else { det_bell };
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
            let high_bell = self.split.process(*x);
            let high_shelf = self.split_hp.process(*x);
            let high = if s.shelf_mode { high_shelf } else { high_bell };
            let mut processed = *x;
            if self.gain_db < -0.001 {
                let g = db_to_lin(self.gain_db);
                // perfect reconstruction when g == 1
                processed -= high * (1.0 - g);
            }
            max_red = max_red.min(self.gain_db);

            if do_breath {
                let b_sig = self.breath_bp.process(processed).abs();
                let v_sig = self.voiced_lp.process(processed).abs();
                self.breath_env =
                    b_sig + (self.breath_env - b_sig) * if b_sig > self.breath_env { b_env_att } else { b_env_rel };
                self.voiced_env =
                    v_sig + (self.voiced_env - v_sig) * if v_sig > self.voiced_env { v_env_att } else { v_env_rel };

                let in_level = self.breath_env > b_min_lin && self.breath_env < b_max_lin;
                let unvoiced = self.breath_env > self.voiced_env * 1.18;
                let broadband = self.breath_env >= self.env * 0.75;
                if !vad_speech_guard && in_level && unvoiced && broadband {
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
                    processed *= db_to_lin(self.breath_gain_db);
                    max_breath_red = max_breath_red.min(self.breath_gain_db);
                }
            }

            if s.audition {
                alt_buf[i] = processed;
                *x = side_sig;
            } else {
                alt_buf[i] = side_sig;
                *x = processed;
            }
        }
        if audition_xchg {
            let cur = *block;
            crossfade(block, &alt_buf, &cur);
        }
        self.was_audition = s.audition;
        if !do_breath && (self.breath_env > 0.0 || self.voiced_env > 0.0 || self.breath_gain_db != 0.0 || self.breath_confirm > 0) {
            self.breath_bp.reset_state();
            self.voiced_lp.reset_state();
            self.breath_env = 0.0;
            self.voiced_env = 0.0;
            self.breath_gain_db = 0.0;
            self.breath_confirm = 0;
        }
        if self.env < DENORM_FLOOR {
            self.env = 0.0;
        }
        if self.body_env < DENORM_FLOOR {
            self.body_env = 0.0;
        }
        if self.gain_db.abs() < DENORM_FLOOR {
            self.gain_db = 0.0;
        }
        if self.breath_env < DENORM_FLOOR {
            self.breath_env = 0.0;
        }
        if self.voiced_env < DENORM_FLOOR {
            self.voiced_env = 0.0;
        }
        if self.breath_gain_db.abs() < DENORM_FLOOR {
            self.breath_gain_db = 0.0;
        }
        self.reduction_db = max_red;
        self.debreath_db = max_breath_red;
    }
}

// ---------------------------------------------------------------------------
// Cytomic / Andrew Simper TPT State-Variable Filter (SVF) + Dynamic EQ Band
// ---------------------------------------------------------------------------
#[derive(Clone, Copy, Debug)]
struct SvfCoeffs {
    g: f32,
    k: f32,
    m0: f32,
    m1: f32,
    m2: f32,
}

impl Default for SvfCoeffs {
    fn default() -> Self {
        Self { g: 0.065, k: 1.0, m0: 1.0, m1: 0.0, m2: 0.0 }
    }
}

impl SvfCoeffs {
    fn from_band(kind: BandKind, freq: f32, q: f32, gain_db: f32) -> Self {
        let f = if freq.is_finite() { freq.clamp(10.0, SAMPLE_RATE * 0.49) } else { 1000.0 } as f64;
        let q = if q.is_finite() { q.clamp(0.05, 24.0) } else { std::f32::consts::FRAC_1_SQRT_2 } as f64;
        let gd = if gain_db.is_finite() { gain_db.clamp(-24.0, 24.0) } else { 0.0 } as f64;
        let g0 = (std::f64::consts::PI * f / SAMPLE_RATE as f64).tan();
        let a = 10f64.powf(gd / 40.0);
        let (g, k, m0, m1, m2) = match kind {
            BandKind::LowPass => (g0, 1.0 / q, 0.0, 0.0, 1.0),
            BandKind::HighPass => (g0, 1.0 / q, 1.0, -1.0 / q, -1.0),
            BandKind::Notch => (g0, 1.0 / q, 1.0, -1.0 / q, 0.0),
            BandKind::Peak => {
                let k = 1.0 / (q * a);
                (g0, k, 1.0, k * (a * a - 1.0), 0.0)
            }
            BandKind::LowShelf => {
                let sa = a.sqrt();
                let k = 1.0 / q;
                (g0 / sa, k, 1.0, k * (a - 1.0), a * a - 1.0)
            }
            BandKind::HighShelf => {
                let sa = a.sqrt();
                let k = 1.0 / q;
                (g0 * sa, k, a * a, k * (1.0 - a) * a, 1.0 - a * a)
            }
        };
        Self { g: g as f32, k: k as f32, m0: m0 as f32, m1: m1 as f32, m2: m2 as f32 }
    }

    #[inline]
    fn is_near(&self, other: &Self) -> bool {
        (self.g - other.g).abs() < 1e-6
            && (self.k - other.k).abs() < 1e-6
            && (self.m0 - other.m0).abs() < 1e-6
            && (self.m1 - other.m1).abs() < 1e-6
            && (self.m2 - other.m2).abs() < 1e-6
    }

    #[inline]
    fn lerp(&self, other: &Self, t: f32) -> Self {
        Self {
            g: self.g + (other.g - self.g) * t,
            k: self.k + (other.k - self.k) * t,
            m0: self.m0 + (other.m0 - self.m0) * t,
            m1: self.m1 + (other.m1 - self.m1) * t,
            m2: self.m2 + (other.m2 - self.m2) * t,
        }
    }

    /// Exact bilinear-domain magnitude response of the TPT SVF in dB at `freq`.
    fn response_db(&self, freq: f32) -> f32 {
        let f = (if freq.is_finite() { freq } else { 1000.0 }).clamp(1.0, SAMPLE_RATE * 0.499) as f64;
        let u = (std::f64::consts::PI * f / SAMPLE_RATE as f64).tan() / (self.g as f64).max(1e-12);
        let u2 = 1.0 - u * u;
        let k = self.k as f64;
        let ku = k * u;
        let nr = self.m0 as f64 * u2 + self.m2 as f64;
        let ni = u * (self.m0 as f64 * k + self.m1 as f64);
        let mag_sq = (nr * nr + ni * ni) / (u2 * u2 + ku * ku).max(1e-24);
        (10.0 * mag_sq.max(1e-24).log10()) as f32
    }
}

/// Zero-latency Cytomic TPT State-Variable Filter band with zipper-free coefficient
/// interpolation and optional per-band Dynamic EQ sidechain modulation.
#[derive(Clone, Copy, Debug)]
pub struct SvfBand {
    ic1eq: f32,
    ic2eq: f32,
    cur: SvfCoeffs,
    target: SvfCoeffs,
    initialized: bool,
    // Constant-0 dB-peak bandpass SVF sidechain detector for Dynamic EQ
    sc_ic1eq: f32,
    sc_ic2eq: f32,
    sc_k: f32,
    sc_a1: f32,
    sc_a2: f32,
    sc_a3: f32,
    sc_env: f32,
    pub dyn_offset_db: f32,
}

impl Default for SvfBand {
    fn default() -> Self {
        Self {
            ic1eq: 0.0,
            ic2eq: 0.0,
            cur: SvfCoeffs::default(),
            target: SvfCoeffs::default(),
            initialized: false,
            sc_ic1eq: 0.0,
            sc_ic2eq: 0.0,
            sc_k: 1.0,
            sc_a1: 1.0,
            sc_a2: 0.0,
            sc_a3: 0.0,
            sc_env: 0.0,
            dyn_offset_db: 0.0,
        }
    }
}

impl SvfBand {
    pub fn configure(&mut self, band: &EqBand) {
        let c = SvfCoeffs::from_band(band.kind, band.freq, band.q, band.gain_db);
        self.target = c;
        if !self.initialized {
            self.cur = c;
            self.initialized = true;
        }
        // Lightweight bandpass SVF sidechain detector at band's freq & Q
        let f = if band.freq.is_finite() { band.freq.clamp(10.0, SAMPLE_RATE * 0.49) } else { 1000.0 };
        let q = if band.q.is_finite() { band.q.clamp(0.5, 6.0) } else { 1.0 };
        let g = (std::f32::consts::PI * f / SAMPLE_RATE).tan();
        let k = 1.0 / q;
        let a1 = 1.0 / (1.0 + g * (g + k));
        let a2 = g * a1;
        let a3 = g * a2;
        self.sc_k = k;
        self.sc_a1 = a1;
        self.sc_a2 = a2;
        self.sc_a3 = a3;
    }

    pub fn reset_state(&mut self) {
        self.ic1eq = 0.0;
        self.ic2eq = 0.0;
        self.cur = self.target;
        self.sc_ic1eq = 0.0;
        self.sc_ic2eq = 0.0;
        self.sc_env = 0.0;
        self.dyn_offset_db = 0.0;
    }

    pub fn response_db(&self, freq: f32) -> f32 {
        self.target.response_db(freq)
    }

    #[inline]
    fn tick_with(ic1: &mut f32, ic2: &mut f32, x: f32, c: SvfCoeffs) -> f32 {
        let a1 = 1.0 / (1.0 + c.g * (c.g + c.k));
        let a2 = c.g * a1;
        let a3 = c.g * a2;
        let v3 = x - *ic2;
        let v1 = a1 * *ic1 + a2 * v3;
        let v2 = *ic2 + a2 * *ic1 + a3 * v3;
        *ic1 = 2.0 * v1 - *ic1;
        *ic2 = 2.0 * v2 - *ic2;
        c.m0 * x + c.m1 * v1 + c.m2 * v2
    }

    pub fn process_block(&mut self, block: &mut [f32; BLOCK], band: &EqBand) {
        if !band.enabled {
            if self.ic1eq != 0.0 || self.ic2eq != 0.0 || self.sc_env != 0.0 || self.dyn_offset_db != 0.0 {
                self.reset_state();
            }
            return;
        }
        let is_gain_band = matches!(band.kind, BandKind::Peak | BandKind::LowShelf | BandKind::HighShelf);
        let dyn_active = is_gain_band && band.dyn_range_db.abs() > 0.05;

        if !dyn_active {
            if self.sc_env != 0.0 || self.dyn_offset_db != 0.0 || self.sc_ic1eq != 0.0 || self.sc_ic2eq != 0.0 {
                self.sc_ic1eq = 0.0;
                self.sc_ic2eq = 0.0;
                self.sc_env = 0.0;
                self.dyn_offset_db = 0.0;
            }
            let steady = self.cur.is_near(&self.target);
            if is_gain_band && band.gain_db.abs() < 0.01 && steady {
                self.ic1eq = 0.0;
                self.ic2eq = 0.0;
                return;
            }
            let (mut ic1, mut ic2) = (self.ic1eq, self.ic2eq);
            if steady {
                let c = self.target;
                let a1 = 1.0 / (1.0 + c.g * (c.g + c.k));
                let a2 = c.g * a1;
                let a3 = c.g * a2;
                for x in block.iter_mut() {
                    let s = *x;
                    let v3 = s - ic2;
                    let v1 = a1 * ic1 + a2 * v3;
                    let v2 = ic2 + a2 * ic1 + a3 * v3;
                    ic1 = 2.0 * v1 - ic1;
                    ic2 = 2.0 * v2 - ic2;
                    *x = c.m0 * s + c.m1 * v1 + c.m2 * v2;
                }
            } else {
                let inv = 1.0 / BLOCK as f32;
                let from = self.cur;
                let to = self.target;
                for (i, x) in block.iter_mut().enumerate() {
                    let c = from.lerp(&to, (i + 1) as f32 * inv);
                    *x = Self::tick_with(&mut ic1, &mut ic2, *x, c);
                }
                self.cur = to;
            }
            if ic1.is_finite() && ic2.is_finite() {
                self.ic1eq = if ic1.abs() < DENORM_FLOOR { 0.0 } else { ic1 };
                self.ic2eq = if ic2.abs() < DENORM_FLOOR { 0.0 } else { ic2 };
            } else {
                self.ic1eq = 0.0;
                self.ic2eq = 0.0;
                block.fill(0.0);
            }
            return;
        }

        // Dynamic EQ active: feed-forward bandpass SVF detector + smooth 8 ms attack / 85 ms release
        // gain offset, updating TPT-SVF coefficients every 16 samples (0.33 ms) with linear interpolation.
        const SUB: usize = 16; // 480 / 16 = 30 exact sub-blocks per 10 ms frame
        let sc_att = coef(2.0);
        let sc_rel = coef(30.0);
        let dyn_att = coef(8.0);
        let dyn_rel = coef(85.0);
        let range = band.dyn_range_db.clamp(-12.0, 12.0);
        let range_abs = range.abs();
        let range_sign = range.signum();
        let thresh_db = band.dyn_threshold_db;
        let inv_sub = 1.0 / SUB as f32;

        let (mut ic1, mut ic2) = (self.ic1eq, self.ic2eq);
        let (mut sc1, mut sc2) = (self.sc_ic1eq, self.sc_ic2eq);
        let (sc_k, sc_a1, sc_a2, sc_a3) = (self.sc_k, self.sc_a1, self.sc_a2, self.sc_a3);
        let mut sc_env = self.sc_env;
        let mut dyn_db = self.dyn_offset_db;
        let mut cur = self.cur;

        for chunk in block.as_chunks_mut::<SUB>().0 {
            // 1. Advance sidechain detector & dynamic gain offset across this 16-sample sub-block
            for &s in chunk.iter() {
                let v3 = s - sc2;
                let v1 = sc_a1 * sc1 + sc_a2 * v3;
                let v2 = sc2 + sc_a2 * sc1 + sc_a3 * v3;
                sc1 = 2.0 * v1 - sc1;
                sc2 = 2.0 * v2 - sc2;
                // Shape-matched SVF sidechain detector: LP for LowShelf, HP for HighShelf,
                // constant-0 dB-peak BP (`k * v1`) for Peak bands.
                let det = match band.kind {
                    BandKind::LowShelf => v2.abs(),
                    BandKind::HighShelf => (s - sc_k * v1 - v2).abs(),
                    _ => (sc_k * v1).abs(),
                };
                let ec = if det > sc_env { sc_att } else { sc_rel };
                sc_env = det + (sc_env - det) * ec;

                // Smooth 6 dB soft knee around `thresh_db` so dynamic cuts/boosts ease in seamlessly
                let d = lin_to_db(sc_env) - thresh_db;
                let over = if d <= -3.0 {
                    0.0
                } else if d < 3.0 {
                    (d + 3.0) * (d + 3.0) / 12.0
                } else {
                    d
                };
                let target_dyn = if over > 0.0 {
                    (over * 0.75).min(range_abs) * range_sign
                } else {
                    0.0
                };
                let dc = if target_dyn.abs() > dyn_db.abs() { dyn_att } else { dyn_rel };
                dyn_db = target_dyn + (dyn_db - target_dyn) * dc;
            }
            // 2. Smoothly ramp SVF coefficients to the updated effective gain across the sub-block
            let eff_gain_db = (band.gain_db + dyn_db).clamp(-24.0, 24.0);
            let sub_target = SvfCoeffs::from_band(band.kind, band.freq, band.q, eff_gain_db);
            for (i, x) in chunk.iter_mut().enumerate() {
                let c = cur.lerp(&sub_target, (i + 1) as f32 * inv_sub);
                *x = Self::tick_with(&mut ic1, &mut ic2, *x, c);
            }
            cur = sub_target;
        }

        if ic1.is_finite() && ic2.is_finite() && sc1.is_finite() && sc2.is_finite() && dyn_db.is_finite() {
            self.ic1eq = if ic1.abs() < DENORM_FLOOR { 0.0 } else { ic1 };
            self.ic2eq = if ic2.abs() < DENORM_FLOOR { 0.0 } else { ic2 };
            self.sc_ic1eq = if sc1.abs() < DENORM_FLOOR { 0.0 } else { sc1 };
            self.sc_ic2eq = if sc2.abs() < DENORM_FLOOR { 0.0 } else { sc2 };
            self.sc_env = if sc_env < DENORM_FLOOR { 0.0 } else { sc_env };
            self.dyn_offset_db = if dyn_db.abs() < 1e-4 { 0.0 } else { dyn_db };
            self.cur = cur;
        } else {
            self.reset_state();
            block.fill(0.0);
        }
    }
}

/// Magnitude response in dB for a single EQ band (supports all 6 `BandKind`s + optional dynamic offset).
#[allow(dead_code)]
pub fn band_response_db(band: &EqBand, dyn_offset_db: f32, freq: f32) -> f32 {
    if !band.enabled {
        return 0.0;
    }
    let eff_gain = (band.gain_db + dyn_offset_db).clamp(-24.0, 24.0);
    SvfCoeffs::from_band(band.kind, band.freq, band.q, eff_gain).response_db(freq)
}

/// Pre-computed EQ transfer evaluator: designs all SVF band + Vocal Clarity filter coefficients
/// ONCE so plotting 140+ curve samples per frame avoids ~100k redundant `tan`/`powf` calls/sec.
#[derive(Clone, Copy, Debug)]
pub struct EqCurveEval {
    bands: [Option<SvfCoeffs>; EQ_BANDS],
    clarity: Option<[Biquad; 3]>,
}

impl EqCurveEval {
    pub fn new(s: &EqSettings, dyn_offsets: Option<&[f32; EQ_BANDS]>) -> Self {
        let bands = std::array::from_fn(|i| {
            let b = &s.bands[i];
            if !b.enabled {
                return None;
            }
            let off = dyn_offsets.map_or(0.0, |d| d[i]);
            let eff_gain = (b.gain_db + off).clamp(-24.0, 24.0);
            Some(SvfCoeffs::from_band(b.kind, b.freq, b.q, eff_gain))
        });
        let clarity = if s.clarity_enabled && s.clarity > 0.005 {
            let c = s.clarity.clamp(0.0, 1.0);
            let mut b0 = Biquad::default();
            b0.peak(320.0, 1.1, -2.5 * c);
            let mut b1 = Biquad::default();
            b1.peak(3200.0, 0.9, 3.8 * c);
            let mut b2 = Biquad::default();
            b2.high_shelf(10500.0, std::f32::consts::FRAC_1_SQRT_2, 2.0 * c);
            Some([b0, b1, b2])
        } else {
            None
        };
        Self { bands, clarity }
    }

    #[inline]
    pub fn response_db(&self, freq: f32) -> f32 {
        let mut db = 0.0f32;
        for c in self.bands.iter().flatten() {
            db += c.response_db(freq);
        }
        if let Some(ref cl) = self.clarity {
            db += cl[0].response_db(freq) + cl[1].response_db(freq) + cl[2].response_db(freq);
        }
        db
    }
}

/// Combined magnitude response in dB for the full EQ (all enabled bands + optional dynamic offsets + Vocal Clarity).
#[allow(dead_code)]
pub fn eq_response_db(s: &EqSettings, dyn_offsets: Option<&[f32; EQ_BANDS]>, freq: f32) -> f32 {
    EqCurveEval::new(s, dyn_offsets).response_db(freq)
}

/// First antiderivative of `tanh(u)`: `F1(u) = ln(cosh(u)) = |u| + ln(1 + exp(-2*|u|)) - ln(2)`.
#[inline]
fn adaa_tanh_f1(u: f64) -> f64 {
    let au = u.abs();
    au + (-2.0 * au).exp().ln_1p() - std::f64::consts::LN_2
}

// ---------------------------------------------------------------------------
// Parametric / Dynamic EQ (TPT-SVF core + 1st-Order ADAA Anti-Aliased Warmth + Voiced Sub-Bass)
// ---------------------------------------------------------------------------
pub struct Equalizer {
    bands: [SvfBand; EQ_BANDS],
    clarity_bq: [Biquad; 3],
    clarity_active: bool,
    solo_bq: Biquad,
    last_solo: Option<u8>,
    was_solo: bool,
    adaa_u_prev: f64,
    adaa_f1_prev: f64,
    adaa_primed: bool,
    dc_x1: f32,
    dc_y1: f32,
    // Voiced-only Sub-Harmonic Proximity Bass Exciter (58–160 Hz chest-voice warmth)
    sub_fund_bp: Biquad,
    sub_hi_hp: Biquad,
    sub_osc_lp: Biquad,
    sub_osc_lp2: Biquad,
    sub_out_hp: Biquad,
    sub_out_lp: Biquad,
    sub_low_env: f32,
    sub_hi_env: f32,
    sub_voiced_gate: f32,
    sub_arm: bool,
    sub_sign: f32,
}
impl Default for Equalizer {
    fn default() -> Self {
        let mut sub_fund_bp = Biquad::default();
        sub_fund_bp.bandpass(140.0, 1.0);
        let mut sub_hi_hp = Biquad::default();
        sub_hi_hp.highpass(2200.0, std::f32::consts::FRAC_1_SQRT_2);
        let mut sub_osc_lp = Biquad::default();
        sub_osc_lp.lowpass(120.0, std::f32::consts::FRAC_1_SQRT_2);
        let mut sub_osc_lp2 = Biquad::default();
        sub_osc_lp2.lowpass(120.0, std::f32::consts::FRAC_1_SQRT_2);
        let mut sub_out_hp = Biquad::default();
        sub_out_hp.highpass(58.0, std::f32::consts::FRAC_1_SQRT_2);
        let mut sub_out_lp = Biquad::default();
        sub_out_lp.lowpass(165.0, std::f32::consts::FRAC_1_SQRT_2);
        Self {
            bands: Default::default(),
            clarity_bq: Default::default(),
            clarity_active: false,
            solo_bq: Default::default(),
            last_solo: None,
            was_solo: false,
            adaa_u_prev: 0.0,
            adaa_f1_prev: 0.0,
            adaa_primed: false,
            dc_x1: 0.0,
            dc_y1: 0.0,
            sub_fund_bp,
            sub_hi_hp,
            sub_osc_lp,
            sub_osc_lp2,
            sub_out_hp,
            sub_out_lp,
            sub_low_env: 0.0,
            sub_hi_env: 0.0,
            sub_voiced_gate: 0.0,
            sub_arm: false,
            sub_sign: 1.0,
        }
    }
}
impl Equalizer {
    pub fn configure(&mut self, s: &EqSettings) {
        for (svf, b) in self.bands.iter_mut().zip(s.bands.iter()) {
            svf.configure(b);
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
        for svf in &mut self.bands {
            svf.reset_state();
        }
        for bq in &mut self.clarity_bq {
            bq.reset_state();
        }
        self.solo_bq.reset_state();
        self.was_solo = false;
        self.adaa_u_prev = 0.0;
        self.adaa_f1_prev = 0.0;
        self.adaa_primed = false;
        self.dc_x1 = 0.0;
        self.dc_y1 = 0.0;
        self.sub_fund_bp.reset_state();
        self.sub_hi_hp.reset_state();
        self.sub_osc_lp.reset_state();
        self.sub_osc_lp2.reset_state();
        self.sub_out_hp.reset_state();
        self.sub_out_lp.reset_state();
        self.sub_low_env = 0.0;
        self.sub_hi_env = 0.0;
        self.sub_voiced_gate = 0.0;
        self.sub_arm = false;
        self.sub_sign = 1.0;
    }
    pub fn dyn_offsets(&self) -> [f32; EQ_BANDS] {
        std::array::from_fn(|i| self.bands[i].dyn_offset_db)
    }
    pub fn response_db(&self, s: &EqSettings, f: f32) -> f32 {
        let mut db: f32 = self
            .bands
            .iter()
            .zip(s.bands.iter())
            .filter(|(_, b)| b.enabled)
            .map(|(svf, _)| svf.response_db(f))
            .sum();
        if self.clarity_active {
            for bq in &self.clarity_bq {
                db += bq.response_db(f);
            }
        }
        db
    }
    #[allow(dead_code)]
    pub fn response_db_with_dyn(&self, s: &EqSettings, dyn_offsets: &[f32; EQ_BANDS], f: f32) -> f32 {
        let mut db = 0.0f32;
        for (i, b) in s.bands.iter().enumerate() {
            db += band_response_db(b, dyn_offsets[i], f);
        }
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
        for (svf, b) in self.bands.iter_mut().zip(s.bands.iter()) {
            svf.process_block(block, b);
        }
        // Run Clarity & Warmth when not in steady solo (including the `(false, true)` engage
        // transition block so the crossfade out of full EQ preserves Clarity/Warmth seamlessly).
        let run_post_eq = !solo_now || !self.was_solo;
        if run_post_eq && self.clarity_active {
            for x in block.iter_mut() {
                let mut y = self.clarity_bq[0].process(*x);
                y = self.clarity_bq[1].process(y);
                *x = self.clarity_bq[2].process(y);
            }
        } else if solo_now && self.was_solo {
            for bq in &mut self.clarity_bq {
                bq.reset_state();
            }
        }
        // Subtle broadcast Vocal Warmth with 1st-order ADAA anti-aliased `tanh` saturation
        // (0 ms added latency, eliminates metallic aliasing on sibilants while preserving even harmonics)
        if run_post_eq && s.warmth_enabled && s.warmth > 0.005 {
            let w = s.warmth.clamp(0.0, 1.0) as f64;
            let drive = 1.0 + w * 2.8;
            let bias = 0.14 * w;
            let bias_t = bias.tanh();
            let norm = 1.0 / (drive * (1.0 - bias_t * bias_t));
            for x in block.iter_mut() {
                let xin = if x.is_finite() { *x as f64 } else { 0.0 };
                let u = xin * drive + bias;
                let f1 = adaa_tanh_f1(u);
                let y_adaa = if !self.adaa_primed {
                    self.adaa_primed = true;
                    u.tanh()
                } else {
                    let du = u - self.adaa_u_prev;
                    if !du.is_finite() || du.abs() < 1e-5 {
                        (0.5 * (u + self.adaa_u_prev)).tanh()
                    } else {
                        (f1 - self.adaa_f1_prev) / du
                    }
                };
                self.adaa_u_prev = u;
                self.adaa_f1_prev = f1;
                let sat = ((y_adaa - bias_t) * norm) as f32;
                // 1-pole DC blocker (~19 Hz) removes any DC offset from asymmetric 2nd-harmonic saturation
                let y = sat - self.dc_x1 + 0.9975 * self.dc_y1;
                self.dc_x1 = sat;
                self.dc_y1 = if y.is_finite() && y.abs() >= DENORM_FLOOR { y } else { 0.0 };
                *x = self.dc_y1;
            }
        } else {
            self.adaa_u_prev = 0.0;
            self.adaa_f1_prev = 0.0;
            self.adaa_primed = false;
            self.dc_x1 = 0.0;
            self.dc_y1 = 0.0;
        }
        // Voiced-only Sub-Harmonic Proximity Bass Exciter (0 ms latency):
        // Synthesizes warm chest-voice fundamental + octave-down body (58–160 Hz) gated strictly
        // to voiced speech (strong 90–240 Hz fundamental relative to >2.2 kHz unvoiced sibilance).
        if run_post_eq && s.sub_bass_enabled && s.sub_bass > 0.005 {
            let amt = s.sub_bass.clamp(0.0, 1.0);
            let e_att = coef(5.0);
            let e_rel = coef(55.0);
            let g_att = coef(10.0);
            let g_rel = coef(45.0);
            let mix = amt * 0.48;
            for x in block.iter_mut() {
                let s_in = if x.is_finite() { *x } else { 0.0 };
                let f = self.sub_fund_bp.process(s_in);
                let h = self.sub_hi_hp.process(s_in);
                let fa = f.abs();
                let ha = h.abs();
                self.sub_low_env = fa + (self.sub_low_env - fa) * if fa > self.sub_low_env { e_att } else { e_rel };
                self.sub_hi_env = ha + (self.sub_hi_env - ha) * if ha > self.sub_hi_env { e_att } else { e_rel };
                // Voiced-only gate: reject unvoiced sibilants, breath hiss, and quiet room floor
                let voiced_target = if self.sub_low_env > 0.0035 && self.sub_low_env > self.sub_hi_env * 1.15 {
                    ((self.sub_low_env / (self.sub_hi_env + 0.002) - 1.15) * 1.2).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                self.sub_voiced_gate = voiced_target
                    + (self.sub_voiced_gate - voiced_target)
                        * if voiced_target > self.sub_voiced_gate { g_att } else { g_rel };
                // Schmitt-trigger octave divider with envelope-scaled hysteresis prevents chatter
                // on breathy vowels, followed by a 4th-order low-pass for pure warm sub-fundamental.
                let hyst = (self.sub_low_env * 0.18).max(1e-4);
                if f < -hyst {
                    self.sub_arm = true;
                } else if self.sub_arm && f > hyst {
                    self.sub_sign = -self.sub_sign;
                    self.sub_arm = false;
                }
                let sub_lp1 = self.sub_osc_lp.process(self.sub_sign * self.sub_low_env);
                let sub_oct = self.sub_osc_lp2.process(sub_lp1);
                // Blend 55% natural chest body + 45% smooth sub-octave, strictly band-limited 58–160 Hz
                let exc = self.sub_out_lp.process(self.sub_out_hp.process(f * 0.55 + sub_oct * 0.45));
                *x = s_in + exc * mix * self.sub_voiced_gate;
            }
            if self.sub_low_env < DENORM_FLOOR {
                self.sub_low_env = 0.0;
            }
            if self.sub_hi_env < DENORM_FLOOR {
                self.sub_hi_env = 0.0;
            }
            if self.sub_voiced_gate < DENORM_FLOOR {
                self.sub_voiced_gate = 0.0;
            }
        } else if self.sub_voiced_gate > 0.0 || self.sub_low_env > 0.0 {
            self.sub_fund_bp.reset_state();
            self.sub_hi_hp.reset_state();
            self.sub_osc_lp.reset_state();
            self.sub_osc_lp2.reset_state();
            self.sub_out_hp.reset_state();
            self.sub_out_lp.reset_state();
            self.sub_low_env = 0.0;
            self.sub_hi_env = 0.0;
            self.sub_voiced_gate = 0.0;
            self.sub_arm = false;
            self.sub_sign = 1.0;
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
        let (k1, k2) = bs1770_k_filters();
        Self {
            k1,
            k2,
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
    #[allow(dead_code)]
    pub fn reset(&mut self) {
        self.k1.reset_state();
        self.k2.reset_state();
        self.acc = 0.0;
        self.acc_n = 0;
        self.hist.fill(0.0);
        self.idx = 0;
        self.filled = 0;
        self.momentary = -70.0;
        self.short_term = -70.0;
    }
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
// Compressor (soft knee, peak/RMS opto blend, parallel mix, auto-makeup, K-weighted leveler)
// ---------------------------------------------------------------------------
/// Pure gain reduction (<= 0.0 dB) for a given detector input level in dBFS.
#[inline]
fn compressor_gr_only_db(in_db: f32, s: &CompressorSettings) -> f32 {
    let r = s.ratio.max(1.0);
    let t = s.threshold_db;
    let w = s.knee_db.max(0.0);
    let d = in_db - t;
    if 2.0 * d < -w {
        0.0
    } else if w > 0.0 && 2.0 * d.abs() <= w {
        (1.0 / r - 1.0) * (d + w / 2.0).powi(2) / (2.0 * w)
    } else {
        (t + d / r) - in_db
    }
}

/// Effective makeup gain in dB: analytical vocal compensation (capped safely at +12 dB)
/// when `auto_makeup` is enabled, otherwise manual `makeup_db`.
#[inline]
pub fn compressor_effective_makeup_db(s: &CompressorSettings) -> f32 {
    if s.auto_makeup {
        let r = s.ratio.max(1.0);
        let depth = (-s.threshold_db).max(0.0);
        (0.45 * depth * (1.0 - 1.0 / r)).clamp(0.0, 12.0)
    } else {
        s.makeup_db
    }
}

pub fn compressor_transfer_db(in_db: f32, s: &CompressorSettings) -> f32 {
    let gr = compressor_gr_only_db(in_db, s);
    let makeup = compressor_effective_makeup_db(s);
    let wet_mix = s.wet_mix.clamp(0.0, 1.0);
    let net_db = if wet_mix >= 0.999 {
        gr + makeup
    } else if wet_mix <= 0.001 {
        0.0
    } else {
        lin_to_db((1.0 - wet_mix) + wet_mix * db_to_lin(gr + makeup))
    };
    in_db + net_db
}

pub struct Compressor {
    gain_db: f32,
    env: f32,
    env_rms_sq: f32,
    sc_hp: Biquad,
    sc_hpf_active: bool,
    k1: Biquad,
    k2: Biquad,
    leveler_gain_db: f32,
    lev_k_ms: f32,
    lev_speech_frames: u8,
    lev_hold_frames: u8,
    lev_silence_blocks: u32,
    lev_floor_db: f32,
    lev_prev_k_lufs: f32,
    lev_steady_blocks: u16,
    // VAD-gated Upward Compression ("Whisper / Quiet Syllable Lift")
    up_rms_sq: f32,
    up_gain_db: f32,
    // 3-Band Linkwitz-Riley 4th-Order Broadcast Multiband Compressor
    mb_lo_lp: [Biquad; 2],
    mb_lo_hp: [Biquad; 2],
    mb_hi_lp: [Biquad; 2],
    mb_hi_hp: [Biquad; 2],
    mb_lo_ap: Biquad,
    mb_last_lo_hz: f32,
    mb_last_hi_hz: f32,
    mb_env: [f32; 3],
    mb_gain_db: [f32; 3],
    mb_last_trims: [f32; 3],
    mb_was_enabled: bool,
    last_makeup_lin: f32,
    last_wet_mix: f32,
    smooth_primed: bool,
    pub leveler_db: f32,
    pub upward_boost_db: f32,
    pub mb_gr_db: [f32; 3],
    pub reduction_db: f32,
    pub input_db: f32,
}
impl Default for Compressor {
    fn default() -> Self {
        let (k1, k2) = bs1770_k_filters();
        let mut c = Self {
            gain_db: 0.0,
            env: 0.0,
            env_rms_sq: 0.0,
            sc_hp: Biquad::default(),
            sc_hpf_active: false,
            k1,
            k2,
            leveler_gain_db: 0.0,
            lev_k_ms: 0.0,
            lev_speech_frames: 0,
            lev_hold_frames: 0,
            lev_silence_blocks: 0,
            lev_floor_db: -60.0,
            lev_prev_k_lufs: -90.0,
            lev_steady_blocks: 0,
            up_rms_sq: 0.0,
            up_gain_db: 0.0,
            mb_lo_lp: [Biquad::default(); 2],
            mb_lo_hp: [Biquad::default(); 2],
            mb_hi_lp: [Biquad::default(); 2],
            mb_hi_hp: [Biquad::default(); 2],
            mb_lo_ap: Biquad::default(),
            mb_last_lo_hz: -1.0,
            mb_last_hi_hz: -1.0,
            mb_env: [0.0; 3],
            mb_gain_db: [0.0; 3],
            mb_last_trims: [1.0; 3],
            mb_was_enabled: false,
            last_makeup_lin: 1.0,
            last_wet_mix: 1.0,
            smooth_primed: false,
            leveler_db: 0.0,
            upward_boost_db: 0.0,
            mb_gr_db: [0.0; 3],
            reduction_db: 0.0,
            input_db: -90.0,
        };
        c.configure(&CompressorSettings::default());
        c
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
        let lo = s.mb_low_hz.clamp(100.0, 600.0);
        let hi = s.mb_high_hz.clamp((lo + 400.0).min(8000.0), 8000.0);
        if (lo - self.mb_last_lo_hz).abs() > 0.5 || (hi - self.mb_last_hi_hz).abs() > 0.5 {
            const Q: f32 = std::f32::consts::FRAC_1_SQRT_2;
            for b in &mut self.mb_lo_lp {
                b.lowpass(lo, Q);
            }
            for b in &mut self.mb_lo_hp {
                b.highpass(lo, Q);
            }
            for b in &mut self.mb_hi_lp {
                b.lowpass(hi, Q);
            }
            for b in &mut self.mb_hi_hp {
                b.highpass(hi, Q);
            }
            self.mb_lo_ap.allpass(hi, Q);
            self.mb_last_lo_hz = lo;
            self.mb_last_hi_hz = hi;
        }
    }
    pub fn reset_state(&mut self) {
        self.sc_hp.reset_state();
        self.k1.reset_state();
        self.k2.reset_state();
        self.env = 0.0;
        self.env_rms_sq = 0.0;
        self.gain_db = 0.0;
        self.leveler_gain_db = 0.0;
        self.lev_k_ms = 0.0;
        self.lev_speech_frames = 0;
        self.lev_hold_frames = 0;
        self.lev_silence_blocks = 0;
        self.lev_floor_db = -60.0;
        self.lev_prev_k_lufs = -90.0;
        self.lev_steady_blocks = 0;
        self.up_rms_sq = 0.0;
        self.up_gain_db = 0.0;
        for b in &mut self.mb_lo_lp {
            b.reset_state();
        }
        for b in &mut self.mb_lo_hp {
            b.reset_state();
        }
        for b in &mut self.mb_hi_lp {
            b.reset_state();
        }
        for b in &mut self.mb_hi_hp {
            b.reset_state();
        }
        self.mb_lo_ap.reset_state();
        self.mb_env = [0.0; 3];
        self.mb_gain_db = [0.0; 3];
        self.mb_last_trims = [1.0; 3];
        self.mb_was_enabled = false;
        self.smooth_primed = false;
        self.leveler_db = 0.0;
        self.upward_boost_db = 0.0;
        self.mb_gr_db = [0.0; 3];
        self.reduction_db = 0.0;
    }
    pub fn process(&mut self, block: &mut [f32; BLOCK], s: &CompressorSettings, vad_opt: Option<f32>, muted: bool) {
        // Pre-compute K-weighted block loudness whenever Auto-Leveler or Upward Compression needs
        // noise-floor tracking (keeps Upward Compression safe even when AI denoiser/VAD is off).
        let need_k = s.leveler_enabled || (s.upward_enabled && vad_opt.is_none());
        let (raw_rms_db, k_ms, k_lufs_block) = if need_k {
            let mut raw_sq = 0.0f64;
            let mut k_sq = 0.0f64;
            for &x in block.iter() {
                raw_sq += (x * x) as f64;
                let ky = self.k2.process(self.k1.process(x)) as f64;
                k_sq += ky * ky;
            }
            let raw_ms = (raw_sq / BLOCK as f64) as f32;
            let k_ms = (k_sq / BLOCK as f64) as f32;
            let k_lufs = if k_ms <= 1e-12 {
                -70.0
            } else {
                (-0.691 + 10.0 * (k_ms as f64).log10()) as f32
            };
            if vad_opt.is_none() && !muted {
                if (k_lufs - self.lev_prev_k_lufs).abs() < 1.2 && k_lufs < -32.0 {
                    self.lev_steady_blocks = self.lev_steady_blocks.saturating_add(1);
                } else {
                    self.lev_steady_blocks = 0;
                }
                self.lev_prev_k_lufs = k_lufs;
                if k_lufs < self.lev_floor_db {
                    self.lev_floor_db = self.lev_floor_db * 0.90 + k_lufs * 0.10;
                } else if k_lufs < self.lev_floor_db + 7.5 {
                    self.lev_floor_db = self.lev_floor_db * 0.992 + k_lufs * 0.008;
                } else if self.lev_steady_blocks >= 25 {
                    // Sustained stationary room floor above -52 dB (e.g. -40 dB fan/AC when AI
                    // denoiser is off) adapts upward cleanly without tracking dynamic speech.
                    self.lev_floor_db = self.lev_floor_db * 0.92 + k_lufs * 0.08;
                }
                self.lev_floor_db = self.lev_floor_db.clamp(-80.0, -32.0);
            }
            (lin_to_db(raw_ms.sqrt()), k_ms, k_lufs)
        } else {
            (-90.0, 0.0, -70.0)
        };

        // Stage 1: True BS.1770 K-Weighted VAD-Gated Auto-Leveler (Vocal Rider) with
        // crest-matched compressor, upward-lift, & multiband prediction, fast shout cut,
        // and silence-drift recovery.
        let prev_lev = self.leveler_gain_db;
        if s.leveler_enabled {
            let (direct_speech, hold_ok) = if muted {
                (false, false)
            } else {
                match vad_opt {
                    Some(v) => {
                        let gate_db = k_lufs_block.max(raw_rms_db);
                        (v >= 0.32 && gate_db > -60.0, v >= 0.18 && gate_db > -60.0)
                    }
                    None => {
                        let active = k_lufs_block > -52.0 && k_lufs_block > self.lev_floor_db + 7.5;
                        (active, k_lufs_block > -54.0 && k_lufs_block > self.lev_floor_db + 4.5)
                    }
                }
            };

            let in_hold = if direct_speech {
                self.lev_speech_frames = self.lev_speech_frames.saturating_add(1);
                self.lev_hold_frames = 15; // 150 ms hold across brief syllable dips
                true
            } else if self.lev_hold_frames > 0 && hold_ok {
                self.lev_hold_frames -= 1;
                true
            } else {
                self.lev_hold_frames = 0;
                self.lev_speech_frames = 0;
                self.lev_k_ms = 0.0;
                false
            };

            if in_hold {
                self.lev_silence_blocks = 0;
                if self.lev_k_ms <= 1e-10 {
                    self.lev_k_ms = k_ms;
                } else {
                    self.lev_k_ms = self.lev_k_ms * 0.84 + k_ms * 0.16;
                }
                let smooth_lufs = if self.lev_k_ms <= 1e-12 {
                    -70.0
                } else {
                    (-0.691 + 10.0 * (self.lev_k_ms as f64).log10()) as f32
                };
                // Account for speech crest factor (~7.5 dB peak-to-RMS when peak-detecting, tapering
                // smoothly to 0 dB for pure RMS/opto detection) so the leveler doesn't fight the compressor.
                const SPEECH_CREST_DB: f32 = 7.5;
                let rms_mix = s.rms_mix.clamp(0.0, 1.0);
                let det_crest_db = SPEECH_CREST_DB * (1.0 - rms_mix);
                let in_lufs = smooth_lufs + self.leveler_gain_db
                    + if s.upward_enabled { self.up_gain_db } else { 0.0 };
                let det_in_db = in_lufs + det_crest_db;
                let gr_db = compressor_gr_only_db(det_in_db, s);
                let eff_makeup = compressor_effective_makeup_db(s);
                let wet_mix = s.wet_mix.clamp(0.0, 1.0);
                let comp_net_db = if wet_mix >= 0.999 {
                    gr_db + eff_makeup
                } else if wet_mix <= 0.001 {
                    0.0
                } else {
                    lin_to_db((1.0 - wet_mix) + wet_mix * db_to_lin(gr_db + eff_makeup))
                };
                // Account for net 3-band multiband dynamics & trims so Auto-Leveler stays on target
                let mb_net_db = if s.multiband_enabled {
                    0.25 * (self.mb_gain_db[0] + s.mb_low_trim_db)
                        + 0.55 * (self.mb_gain_db[1] + s.mb_mid_trim_db)
                        + 0.20 * (self.mb_gain_db[2] + s.mb_high_trim_db)
                } else {
                    0.0
                };
                let est_lufs = in_lufs + comp_net_db + mb_net_db;
                let err = s.leveler_target_lufs - est_lufs;
                let speed = s.leveler_speed.clamp(0.0, 1.0);
                let up_step = 0.04 + speed * 0.18;
                if err < -1.0 {
                    // Responsive downward cut: ~4x faster than upward boost when close-talking/shouting
                    // exceeds target by >4 dB so leaning back in never blasts listeners.
                    let max_step = if err < -4.0 {
                        (up_step * 4.0).max(0.32 + speed * 0.56)
                    } else {
                        0.08 + speed * 0.24
                    };
                    self.leveler_gain_db += err.max(-max_step);
                } else if err > 1.0 && self.lev_speech_frames >= 2 {
                    // Require >=20 ms confirmed speech before boosting so 10 ms clicks never nudge gain up
                    self.leveler_gain_db += err.min(up_step);
                }
            } else {
                // Prolonged silence (>4 s) gently relaxes leveler gain back toward 0.0 dB (~0.5 dB/s)
                // so returning after a break doesn't start over-boosted.
                const SILENCE_DRIFT_WAIT_BLOCKS: u32 = 400; // 4.0 s @ 10 ms/block
                const SILENCE_DRIFT_STEP_DB: f32 = 0.005;   // 0.5 dB/s @ 100 blocks/s
                self.lev_silence_blocks = self.lev_silence_blocks.saturating_add(1);
                if self.lev_silence_blocks > SILENCE_DRIFT_WAIT_BLOCKS && self.leveler_gain_db.abs() > 0.0 {
                    if self.leveler_gain_db > 0.0 {
                        self.leveler_gain_db = (self.leveler_gain_db - SILENCE_DRIFT_STEP_DB).max(0.0);
                    } else {
                        self.leveler_gain_db = (self.leveler_gain_db + SILENCE_DRIFT_STEP_DB).min(0.0);
                    }
                }
            }
            self.leveler_gain_db = self
                .leveler_gain_db
                .clamp(-s.leveler_max_cut_db.abs(), s.leveler_max_boost_db.abs());
        } else {
            self.lev_speech_frames = 0;
            self.lev_hold_frames = 0;
            self.lev_silence_blocks = 0;
            self.lev_k_ms = 0.0;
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

        // Stage 1b: VAD-Gated Upward Compression ("Whisper / Quiet Syllable Lift"):
        // Gently lifts quiet spoken syllables (-52..-20 dBFS) ONLY during confirmed speech so
        // trailing consonants and soft voices become intelligible without lifting room noise.
        if s.upward_enabled && s.upward_amount > 0.005 && s.upward_max_boost_db > 0.05 {
            let amt = s.upward_amount.clamp(0.0, 1.0);
            let max_boost = s.upward_max_boost_db.clamp(0.0, 16.0) * amt;
            let rms_c = coef(20.0);
            let up_att = coef(18.0);
            let up_rel = coef(110.0);
            let vad_ok = !muted
                && match vad_opt {
                    Some(v) => v >= 0.40,
                    // When AI denoiser/VAD is off, require speech clearly above the adaptive room floor
                    None => k_lufs_block > -52.0 && k_lufs_block > self.lev_floor_db + 7.5,
                };
            let mut peak_boost = 0.0f32;
            for x in block.iter_mut() {
                let s_in = *x;
                let a2 = s_in * s_in;
                self.up_rms_sq = a2 + (self.up_rms_sq - a2) * rms_c;
                let rms_db = lin_to_db(self.up_rms_sq.max(0.0).sqrt());
                let target_db = if vad_ok && rms_db > -54.0 && rms_db < -20.0 {
                    // Taper smoothly down to 0 dB near -54..-46 dB so background floor is never lifted
                    let floor_guard = ((rms_db + 54.0) / 8.0).clamp(0.0, 1.0);
                    let below = (-20.0 - rms_db).max(0.0);
                    let slope = 0.25 + 0.40 * amt;
                    (below * slope * floor_guard).min(max_boost)
                } else {
                    0.0
                };
                let c = if target_db > self.up_gain_db { up_att } else { up_rel };
                self.up_gain_db = target_db + (self.up_gain_db - target_db) * c;
                if self.up_gain_db > 0.005 {
                    *x = s_in * db_to_lin(self.up_gain_db);
                    peak_boost = peak_boost.max(self.up_gain_db);
                }
            }
            if self.up_rms_sq < DENORM_FLOOR {
                self.up_rms_sq = 0.0;
            }
            if self.up_gain_db < DENORM_FLOOR {
                self.up_gain_db = 0.0;
            }
            self.upward_boost_db = peak_boost;
        } else {
            self.up_rms_sq = 0.0;
            if self.up_gain_db > 0.005 {
                let prev = self.up_gain_db;
                self.up_gain_db *= 0.80;
                if self.up_gain_db < 0.01 {
                    self.up_gain_db = 0.0;
                }
                let g0 = db_to_lin(prev);
                let g1 = db_to_lin(self.up_gain_db);
                let inv = 1.0 / BLOCK as f32;
                for (i, x) in block.iter_mut().enumerate() {
                    *x *= g0 + (g1 - g0) * (i as f32 * inv);
                }
            } else {
                self.up_gain_db = 0.0;
            }
            self.upward_boost_db = self.up_gain_db;
        }

        // Stage 2: Soft-knee feed-forward compressor with Sidechain HPF, RMS/Opto blend,
        // analytical Auto-Makeup, and Parallel Wet/Dry Mix.
        let att = coef(s.attack_ms);
        let rel = coef(s.release_ms);
        let env_att = coef(1.0);
        let env_rel = coef(40.0);
        let rms_c = coef(25.0);
        let rms_mix = s.rms_mix.clamp(0.0, 1.0);
        let wet_mix_target = s.wet_mix.clamp(0.0, 1.0);
        let makeup = compressor_effective_makeup_db(s);
        let makeup_lin_target = db_to_lin(makeup);
        if !self.smooth_primed {
            self.last_makeup_lin = makeup_lin_target;
            self.last_wet_mix = wet_mix_target;
            self.smooth_primed = true;
        }
        let mk0 = self.last_makeup_lin;
        let mk1 = makeup_lin_target;
        let wm0 = self.last_wet_mix;
        let wm1 = wet_mix_target;
        self.last_makeup_lin = mk1;
        self.last_wet_mix = wm1;
        let inv_blk = 1.0 / BLOCK as f32;
        let knee_low_lin = db_to_lin(s.threshold_db - s.knee_db.max(0.0) * 0.5);
        let mut max_red = 0f32;
        let mut max_env = 0.0f32;
        for (i, x) in block.iter_mut().enumerate() {
            let dry = *x;
            let det = if self.sc_hpf_active { self.sc_hp.process(dry) } else { dry };
            let a = det.abs();
            let ec = if a > self.env { env_att } else { env_rel };
            self.env = a + (self.env - a) * ec;

            let a2 = det * det;
            self.env_rms_sq = a2 + (self.env_rms_sq - a2) * rms_c;
            let det_env = if rms_mix <= 0.001 {
                self.env
            } else {
                let rms_env = self.env_rms_sq.max(0.0).sqrt();
                if rms_mix >= 0.999 {
                    rms_env
                } else {
                    self.env * (1.0 - rms_mix) + rms_env * rms_mix
                }
            };
            max_env = max_env.max(det_env);

            // Compute gain reduction from the smoothed detector envelope (not raw zero-crossing
            // samples `a`) so vocals stay clean without waveform ripple distortion.
            let target = if det_env > knee_low_lin {
                compressor_gr_only_db(lin_to_db(det_env), s)
            } else {
                0.0
            };
            let c = if target < self.gain_db { att } else { rel };
            self.gain_db = target + (self.gain_db - target) * c;
            let t = i as f32 * inv_blk;
            let makeup_lin = mk0 + (mk1 - mk0) * t;
            let wet_mix = wm0 + (wm1 - wm0) * t;
            let gain_lin = if self.gain_db > -0.001 {
                makeup_lin
            } else {
                db_to_lin(self.gain_db) * makeup_lin
            };
            let wet = dry * gain_lin;
            *x = if wet_mix >= 0.999 {
                wet
            } else if wet_mix <= 0.001 {
                dry
            } else {
                dry * (1.0 - wet_mix) + wet * wet_mix
            };
            max_red = max_red.min(self.gain_db);
        }
        if self.env < DENORM_FLOOR {
            self.env = 0.0;
        }
        if self.env_rms_sq < DENORM_FLOOR {
            self.env_rms_sq = 0.0;
        }
        if self.gain_db.abs() < DENORM_FLOOR {
            self.gain_db = 0.0;
        }
        self.reduction_db = max_red;
        self.input_db = lin_to_db(max_env);

        // Stage 3: 3-Band Linkwitz-Riley 4th-Order Broadcast Multiband Compressor
        // (phase-coherent Low / Mid / High split so boomy lows, vocal mids, and airy highs are
        // controlled independently without broadband pumping).
        if s.multiband_enabled {
            let dry_mb = if !self.mb_was_enabled { Some(*block) } else { None };
            if !self.mb_was_enabled {
                for b in &mut self.mb_lo_lp { b.reset_state(); }
                for b in &mut self.mb_lo_hp { b.reset_state(); }
                for b in &mut self.mb_hi_lp { b.reset_state(); }
                for b in &mut self.mb_hi_hp { b.reset_state(); }
                self.mb_lo_ap.reset_state();
                self.mb_env = [0.0; 3];
                self.mb_gain_db = [0.0; 3];
                self.mb_last_trims = [
                    db_to_lin(s.mb_low_trim_db),
                    db_to_lin(s.mb_mid_trim_db),
                    db_to_lin(s.mb_high_trim_db),
                ];
            }
            self.mb_was_enabled = true;
            let amt = s.mb_amount.clamp(0.0, 1.0);
            // Reference 3-band thresholds to compressor threshold (clamped to vocal range -34..-18 dB)
            // so Multiband tracks quiet/loud chains cleanly while staying active if broadband is bypassed.
            let mb_ref = s.threshold_db.clamp(-34.0, -18.0);
            let thresh = [mb_ref + 2.0, mb_ref + 4.0, mb_ref];
            let ratios = [1.0 + 3.0 * amt, 1.0 + 2.4 * amt, 1.0 + 2.8 * amt];
            let mb_auto_mk = if s.auto_makeup { 0.45 * amt * 3.0 } else { 0.0 };
            let atts = [coef(12.0), coef(8.0), coef(4.0)];
            let rels = [coef(140.0), coef(110.0), coef(80.0)];
            let env_att = coef(2.0);
            let env_rel = coef(35.0);
            let trims_start = self.mb_last_trims;
            let trims_end = [
                db_to_lin((s.mb_low_trim_db.clamp(-6.0, 6.0) + mb_auto_mk).clamp(-6.0, 9.0)),
                db_to_lin((s.mb_mid_trim_db.clamp(-6.0, 6.0) + mb_auto_mk).clamp(-6.0, 9.0)),
                db_to_lin((s.mb_high_trim_db.clamp(-6.0, 6.0) + mb_auto_mk).clamp(-6.0, 9.0)),
            ];
            self.mb_last_trims = trims_end;
            let mut peak_gr = [0.0f32; 3];
            for (i, x) in block.iter_mut().enumerate() {
                let s_in = *x;
                let l0 = self.mb_lo_lp[0].process(s_in);
                let low_raw = self.mb_lo_lp[1].process(l0);
                let low = self.mb_lo_ap.process(low_raw);
                let mh0 = self.mb_lo_hp[0].process(s_in);
                let mid_hi = self.mb_lo_hp[1].process(mh0);
                let m0 = self.mb_hi_lp[0].process(mid_hi);
                let mid = self.mb_hi_lp[1].process(m0);
                let h0 = self.mb_hi_hp[0].process(mid_hi);
                let high = self.mb_hi_hp[1].process(h0);
                let bands = [low, mid, high];
                let t = i as f32 * inv_blk;
                let mut sum = 0.0f32;
                for b in 0..3 {
                    let a = bands[b].abs();
                    self.mb_env[b] = a + (self.mb_env[b] - a) * if a > self.mb_env[b] { env_att } else { env_rel };
                    let db = lin_to_db(self.mb_env[b]);
                    let over = db - thresh[b];
                    let target = if over > 0.0 && ratios[b] > 1.001 {
                        // Gentle 6 dB soft knee on each band
                        let knee = 6.0;
                        let eff_over = if over < knee {
                            (over * over) / (2.0 * knee)
                        } else {
                            over - knee * 0.5
                        };
                        -(eff_over * (1.0 - 1.0 / ratios[b])).min(18.0)
                    } else {
                        0.0
                    };
                    let c = if target < self.mb_gain_db[b] { atts[b] } else { rels[b] };
                    self.mb_gain_db[b] = target + (self.mb_gain_db[b] - target) * c;
                    let trim = trims_start[b] + (trims_end[b] - trims_start[b]) * t;
                    let g = if self.mb_gain_db[b] < -0.001 {
                        db_to_lin(self.mb_gain_db[b]) * trim
                    } else {
                        trim
                    };
                    sum += bands[b] * g;
                    peak_gr[b] = peak_gr[b].max(-self.mb_gain_db[b]);
                }
                *x = sum;
            }
            for b in 0..3 {
                if self.mb_env[b] < DENORM_FLOOR { self.mb_env[b] = 0.0; }
                if self.mb_gain_db[b].abs() < DENORM_FLOOR { self.mb_gain_db[b] = 0.0; }
            }
            if let Some(d) = dry_mb {
                let wet = *block;
                crossfade(block, &d, &wet);
            }
            self.mb_gr_db = peak_gr;
        } else {
            if self.mb_was_enabled {
                self.mb_was_enabled = false;
                self.mb_env = [0.0; 3];
                self.mb_gain_db = [0.0; 3];
            }
            self.mb_gr_db = [0.0; 3];
        }
    }
}

// ---------------------------------------------------------------------------
// Look-ahead 4x True-Peak (ISP) limiter (1.5 ms) with dual-stage auto-release
// ---------------------------------------------------------------------------
pub const LIMITER_LOOKAHEAD: usize = 72; // 1.5 ms @ 48 kHz
const LOOKAHEAD: usize = LIMITER_LOOKAHEAD;
/// Exact continuous antiderivative `F1(x)` of the C2 soft-clipper with knee start `k` and headroom `h`.
#[inline]
fn adaa_soft_clip_f1(x: f64, k: f64, h: f64) -> f64 {
    let ax = x.abs();
    if ax <= k {
        0.5 * ax * ax
    } else {
        let excess = ax - k;
        0.5 * k * k + k * excess + h * h * adaa_tanh_f1(excess / h)
    }
}

pub struct Limiter {
    delay: [f32; LOOKAHEAD],
    req: [f32; LOOKAHEAD],
    deque_val: [f32; LOOKAHEAD],
    deque_idx: [u64; LOOKAHEAD],
    dq_head: usize,
    dq_len: usize,
    sample_tick: u64,
    isp_hist: [f32; 4],
    pos: usize,
    gain: f32,
    sustain_env: f32,
    last_sc_drive: f32,
    sc_x_prev: f64,
    sc_f1_prev: f64,
    sc_adaa_primed: bool,
    pub soft_clip_red_db: f32,
    pub reduction_db: f32,
}
impl Default for Limiter {
    fn default() -> Self {
        Self {
            delay: [0.0; LOOKAHEAD],
            req: [1.0; LOOKAHEAD],
            deque_val: [1.0; LOOKAHEAD],
            deque_idx: [0; LOOKAHEAD],
            dq_head: 0,
            dq_len: 0,
            sample_tick: 0,
            isp_hist: [0.0; 4],
            pos: 0,
            gain: 1.0,
            sustain_env: 0.0,
            last_sc_drive: 1.0,
            sc_x_prev: 0.0,
            sc_f1_prev: 0.0,
            sc_adaa_primed: false,
            soft_clip_red_db: 0.0,
            reduction_db: 0.0,
        }
    }
}
impl Limiter {
    pub fn reset_state(&mut self) {
        self.delay.fill(0.0);
        self.req.fill(1.0);
        self.deque_val.fill(1.0);
        self.deque_idx.fill(0);
        self.dq_head = 0;
        self.dq_len = 0;
        self.sample_tick = 0;
        self.isp_hist = [0.0; 4];
        self.pos = 0;
        self.gain = 1.0;
        self.sustain_env = 0.0;
        self.last_sc_drive = 1.0;
        self.sc_x_prev = 0.0;
        self.sc_f1_prev = 0.0;
        self.sc_adaa_primed = false;
        self.soft_clip_red_db = 0.0;
        self.reduction_db = 0.0;
    }
    pub fn process(&mut self, block: &mut [f32; BLOCK], s: &LimiterSettings) {
        let ceiling = db_to_lin(s.ceiling_db.min(0.0));
        // Optional Pre-Limiter 1st-Order ADAA Anti-Aliased Analog Soft Clipper: transparently
        // shaves fast consonant/laugh transients with a smooth -4 dB soft knee right below ceiling
        // without generating high-frequency aliasing fizz even at 6–12 dB drive.
        let target_drive = if s.soft_clip_enabled && s.soft_clip_drive_db > 0.05 {
            db_to_lin(s.soft_clip_drive_db.clamp(0.0, 12.0))
        } else {
            1.0
        };
        let d0 = self.last_sc_drive;
        let d1 = target_drive;
        self.last_sc_drive = d1;
        let mut sc_peak_red = 0.0f32;
        if s.soft_clip_enabled || (d0 - 1.0).abs() > 0.001 {
            let inv = 1.0 / BLOCK as f32;
            const KNEE: f64 = 0.630_957_34; // -4.0 dB below ceiling
            let c64 = (ceiling as f64).clamp(1e-4, 1.0);
            let k64 = c64 * KNEE;
            let h64 = (c64 - k64).max(1e-6);
            for (i, x) in block.iter_mut().enumerate() {
                let d = d0 + (d1 - d0) * (i as f32 * inv);
                let driven = if x.is_finite() { (*x * d) as f64 } else { 0.0 };
                let f1 = adaa_soft_clip_f1(driven, k64, h64);
                let clipped = if !self.sc_adaa_primed {
                    self.sc_adaa_primed = true;
                    soft_clip_ceiling_with_knee(driven as f32, ceiling, KNEE as f32)
                } else {
                    let dx = driven - self.sc_x_prev;
                    let y64 = if !dx.is_finite() || dx.abs() < 1e-5 {
                        soft_clip_ceiling_with_knee((0.5 * (driven + self.sc_x_prev)) as f32, ceiling, KNEE as f32) as f64
                    } else {
                        ((f1 - self.sc_f1_prev) / dx).clamp(-c64, c64)
                    };
                    y64 as f32
                };
                self.sc_x_prev = driven;
                self.sc_f1_prev = f1;
                let da = (driven as f32).abs();
                let ca = clipped.abs();
                if da > ca + 1e-6 && ca > 1e-6 {
                    sc_peak_red = sc_peak_red.max(lin_to_db(da / ca));
                }
                *x = clipped;
            }
        } else {
            self.sc_x_prev = 0.0;
            self.sc_f1_prev = 0.0;
            self.sc_adaa_primed = false;
        }
        self.soft_clip_red_db = sc_peak_red;

        let slow_rel = coef(s.release_ms.clamp(10.0, 500.0));
        let fast_rel = coef((s.release_ms * 0.22).clamp(5.0, 30.0));
        let sus_att = coef(15.0);
        let att = 1.0 - (-6.0 / LOOKAHEAD as f32).exp();
        let mut min_gain = 1f32;
        for x in block.iter_mut() {
            let p0 = self.isp_hist[1];
            let p1 = self.isp_hist[2];
            let p2 = self.isp_hist[3];
            let p3 = *x;
            self.isp_hist = [p0, p1, p2, p3];

            let a = if s.true_peak {
                // 4x oversampled Catmull-Rom cubic inter-sample peak detection between p1 and p2
                // (fits inside the existing 72-sample lookahead window with 0 ms added latency).
                let y25 = -0.070_312_5 * p0 + 0.867_187_5 * p1 + 0.226_562_5 * p2 - 0.023_437_5 * p3;
                let y50 = -0.062_5 * p0 + 0.562_5 * p1 + 0.562_5 * p2 - 0.062_5 * p3;
                let y75 = -0.023_437_5 * p0 + 0.226_562_5 * p1 + 0.867_187_5 * p2 - 0.070_312_5 * p3;
                p3.abs().max(y25.abs()).max(y50.abs()).max(y75.abs())
            } else {
                p3.abs()
            };

            let old_req = self.req[self.pos];
            let new_req = if a > ceiling { ceiling / a } else { 1.0 };
            self.req[self.pos] = new_req;
            let delayed = self.delay[self.pos];
            self.delay[self.pos] = p3;
            self.pos = (self.pos + 1) % LOOKAHEAD;

            // O(1) amortized monotonic deque sliding-window minimum over the active 72-sample lookahead
            let tick = self.sample_tick;
            self.sample_tick = tick.wrapping_add(1);
            while self.dq_len > 0 && tick.wrapping_sub(self.deque_idx[self.dq_head]) >= LOOKAHEAD as u64 {
                self.dq_head = (self.dq_head + 1) % LOOKAHEAD;
                self.dq_len -= 1;
            }
            while self.dq_len > 0 {
                let tail = (self.dq_head + self.dq_len - 1) % LOOKAHEAD;
                if self.deque_val[tail] >= new_req {
                    self.dq_len -= 1;
                } else {
                    break;
                }
            }
            let push_idx = (self.dq_head + self.dq_len) % LOOKAHEAD;
            self.deque_val[push_idx] = new_req;
            self.deque_idx[push_idx] = tick;
            self.dq_len += 1;
            let win_min = self.deque_val[self.dq_head];
            // Keep `old_req` enforced through the exact sample `delayed` exits so release begins after the peak.
            let target = old_req.min(win_min);
            // Dual-stage auto-release: fast recovery on brief <15 ms consonant transients,
            // smoothly transitioning to slower `s.release_ms` on sustained shouts/peaks.
            if target < 0.999 {
                self.sustain_env = 1.0 + (self.sustain_env - 1.0) * sus_att;
            } else {
                self.sustain_env *= slow_rel;
                if self.sustain_env < DENORM_FLOOR {
                    self.sustain_env = 0.0;
                }
            }
            if target < self.gain {
                self.gain += (target - self.gain) * att;
            } else if self.gain < 0.99999 {
                let eff_rel = fast_rel + (slow_rel - fast_rel) * self.sustain_env;
                self.gain = target + (self.gain - target) * eff_rel;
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
// Item 17: Speaker-Bleed Acoustic Echo Canceller (PBFDAF / MDF NLMS + DTD + RES)
// Pure Rust using `fft_in_place`, zero heap allocations on audio path, 0 CPU when off.
// ---------------------------------------------------------------------------
const AEC_N: usize = 512;
const AEC_B: usize = AEC_N / 2; // 256 samples = 5.333 ms @ 48 kHz
const AEC_K: usize = AEC_N / 2 + 1; // 257 complex frequency bins
const AEC_M_MAX: usize = 38; // 38 * 5.333 ms = 202.7 ms max echo tail
const AEC_Q_CAP: usize = 1024;

struct AecFilterBank {
    x_re: [[f32; AEC_K]; AEC_M_MAX],
    x_im: [[f32; AEC_K]; AEC_M_MAX],
    w_re: [[f32; AEC_K]; AEC_M_MAX],
    w_im: [[f32; AEC_K]; AEC_M_MAX],
    ref_hop_pow: [f32; AEC_M_MAX],
    power: [f32; AEC_K],
    px_inst: [f32; AEC_K],
    res_gain: [f32; AEC_K],
    win: [f32; AEC_N],
    re: [f32; AEC_N],
    im: [f32; AEC_N],
    err_re: [f32; AEC_K],
    err_im: [f32; AEC_K],
    y_mag2: [f32; AEC_K],
}

impl Default for AecFilterBank {
    fn default() -> Self {
        let win = std::array::from_fn(|n| (std::f32::consts::PI * n as f32 / AEC_N as f32).sin());
        Self {
            x_re: [[0.0; AEC_K]; AEC_M_MAX],
            x_im: [[0.0; AEC_K]; AEC_M_MAX],
            w_re: [[0.0; AEC_K]; AEC_M_MAX],
            w_im: [[0.0; AEC_K]; AEC_M_MAX],
            ref_hop_pow: [0.0; AEC_M_MAX],
            power: [0.0; AEC_K],
            px_inst: [0.0; AEC_K],
            res_gain: [1.0; AEC_K],
            win,
            re: [0.0; AEC_N],
            im: [0.0; AEC_N],
            err_re: [0.0; AEC_K],
            err_im: [0.0; AEC_K],
            y_mag2: [0.0; AEC_K],
        }
    }
}

impl AecFilterBank {
    fn reset(&mut self) {
        for p in 0..AEC_M_MAX {
            self.x_re[p].fill(0.0);
            self.x_im[p].fill(0.0);
            self.w_re[p].fill(0.0);
            self.w_im[p].fill(0.0);
        }
        self.ref_hop_pow.fill(0.0);
        self.power.fill(0.0);
        self.px_inst.fill(0.0);
        self.res_gain.fill(1.0);
        self.re.fill(0.0);
        self.im.fill(0.0);
        self.err_re.fill(0.0);
        self.err_im.fill(0.0);
        self.y_mag2.fill(0.0);
    }
}

/// Partitioned-Block Frequency-Domain Adaptive Filter (PBFDAF / MDF) Acoustic Echo Canceller
/// with Geigel + energy-ratio Double-Talk Detection and gentle Wiener Residual Echo Suppression.
pub struct AcousticEchoCanceller {
    bank: Box<AecFilterBank>,
    ref_prev: [f32; AEC_B],
    e_prev: [f32; AEC_B],
    y_prev: [f32; AEC_B],
    ola_tail: [f32; AEC_B],
    mic_q: [f32; AEC_Q_CAP],
    mic_len: usize,
    ref_q: [f32; AEC_Q_CAP],
    ref_len: usize,
    out_q: [f32; AEC_Q_CAP],
    out_len: usize,
    x_head: usize,
    active_m: usize,
    hop_count: u32,
    dtd_hold: u8,
    dtd_consec: u16,
    prev_mic_pow: f32,
    prev_err_pow: f32,
    mic_pow_smooth: f32,
    err_pow_smooth: f32,
    was_active: bool,
    pub erle_db: f32,
}

impl Default for AcousticEchoCanceller {
    fn default() -> Self {
        let mut s = Self {
            bank: Box::default(),
            ref_prev: [0.0; AEC_B],
            e_prev: [0.0; AEC_B],
            y_prev: [0.0; AEC_B],
            ola_tail: [0.0; AEC_B],
            mic_q: [0.0; AEC_Q_CAP],
            mic_len: 0,
            ref_q: [0.0; AEC_Q_CAP],
            ref_len: 0,
            out_q: [0.0; AEC_Q_CAP],
            out_len: AEC_B,
            x_head: 0,
            active_m: 23,
            hop_count: 0,
            dtd_hold: 0,
            dtd_consec: 0,
            prev_mic_pow: 0.0,
            prev_err_pow: 0.0,
            mic_pow_smooth: 0.0,
            err_pow_smooth: 0.0,
            was_active: false,
            erle_db: 0.0,
        };
        s.out_q[..AEC_B].fill(0.0);
        s
    }
}

impl AcousticEchoCanceller {
    pub fn reset_state(&mut self) {
        self.bank.reset();
        self.ref_prev.fill(0.0);
        self.e_prev.fill(0.0);
        self.y_prev.fill(0.0);
        self.ola_tail.fill(0.0);
        self.mic_len = 0;
        self.ref_len = 0;
        self.out_q[..AEC_B].fill(0.0);
        self.out_len = AEC_B;
        self.x_head = 0;
        self.hop_count = 0;
        self.dtd_hold = 0;
        self.dtd_consec = 0;
        self.prev_mic_pow = 0.0;
        self.prev_err_pow = 0.0;
        self.mic_pow_smooth = 0.0;
        self.err_pow_smooth = 0.0;
        self.was_active = false;
        self.erle_db = 0.0;
    }

    #[inline]
    fn is_running(&self) -> bool {
        self.was_active
    }

    fn process_hop(&mut self, mic_hop: &[f32; AEC_B], ref_hop: &[f32; AEC_B], s: &AecSettings) -> [f32; AEC_B] {
        let hop_ms = AEC_B as f32 * 1000.0 / SAMPLE_RATE; // 5.3333 ms
        let m_active = ((s.tail_ms.clamp(60.0, 200.0) / hop_ms).ceil() as usize).clamp(12, AEC_M_MAX);
        if m_active < self.active_m {
            for p in m_active..self.active_m {
                self.bank.w_re[p].fill(0.0);
                self.bank.w_im[p].fill(0.0);
            }
        }
        self.active_m = m_active;

        let b = &mut *self.bank;
        let inv_n = 1.0 / AEC_N as f32;

        // 1. Far-end reference 50% overlap-save block FFT: [ref_prev, ref_hop]
        b.re[..AEC_B].copy_from_slice(&self.ref_prev);
        b.re[AEC_B..AEC_N].copy_from_slice(ref_hop);
        b.im.fill(0.0);
        self.ref_prev = *ref_hop;
        fft_in_place(&mut b.re, &mut b.im);

        self.x_head = (self.x_head + AEC_M_MAX - 1) % AEC_M_MAX;
        let head = self.x_head;
        b.x_re[head].copy_from_slice(&b.re[..AEC_K]);
        b.x_im[head].copy_from_slice(&b.im[..AEC_K]);

        let mut e_ref = 0.0f32;
        let mut e_mic = 0.0f32;
        for i in 0..AEC_B {
            e_ref += ref_hop[i] * ref_hop[i];
            e_mic += mic_hop[i] * mic_hop[i];
        }
        e_ref /= AEC_B as f32;
        e_mic /= AEC_B as f32;
        b.ref_hop_pow[head] = e_ref;

        let mut ref_tail_max = 0.0f32;
        for p in 0..m_active {
            let xi = (head + p) % AEC_M_MAX;
            ref_tail_max = ref_tail_max.max(b.ref_hop_pow[xi]);
        }
        let far_active = ref_tail_max > 1e-8;

        // 2. Partitioned frequency-domain echo estimate Y[k] = sum_p W_p[k] * X_{n-p}[k]
        let mut total_power_sum = 0.0f32;
        for k in 0..AEC_K {
            let mut yr = 0.0f32;
            let mut yi = 0.0f32;
            let mut px_inst = 0.0f32;
            for p in 0..m_active {
                let xi = (head + p) % AEC_M_MAX;
                let xr = b.x_re[xi][k];
                let xi_im = b.x_im[xi][k];
                let wr = b.w_re[p][k];
                let wi = b.w_im[p][k];
                yr += wr * xr - wi * xi_im;
                yi += wr * xi_im + wi * xr;
                px_inst += xr * xr + xi_im * xi_im;
            }
            b.power[k] = b.power[k] * 0.85 + px_inst * 0.15;
            b.px_inst[k] = px_inst;
            total_power_sum += b.power[k].max(px_inst);
            b.re[k] = yr;
            b.im[k] = yi;
        }
        for k in 1..AEC_B {
            b.re[AEC_N - k] = b.re[k];
            b.im[AEC_N - k] = -b.im[k];
        }
        b.im[0] = 0.0;
        b.im[AEC_B] = 0.0;

        // Inverse FFT of Y[k] -> take valid second half [AEC_B..AEC_N]
        for v in &mut b.im {
            *v = -*v;
        }
        fft_in_place(&mut b.re, &mut b.im);

        let mut y_hat = [0.0f32; AEC_B];
        let mut e_lin = [0.0f32; AEC_B];
        let mut e_y = 0.0f32;
        let mut e_err = 0.0f32;
        let mut dot_my = 0.0f32;
        for i in 0..AEC_B {
            let yh = b.re[AEC_B + i] * inv_n;
            let yh = if yh.is_finite() { yh } else { 0.0 };
            y_hat[i] = yh;
            let err = mic_hop[i] - yh;
            e_lin[i] = err;
            e_y += yh * yh;
            e_err += err * err;
            dot_my += mic_hop[i] * yh;
        }
        e_y /= AEC_B as f32;
        e_err /= AEC_B as f32;
        dot_my /= AEC_B as f32;

        // 3. Double-Talk Detector (DTD): Geigel energy bound + converged excess-error / correlation check
        let geigel_dtd = far_active && e_mic > 2.4 * ref_tail_max && e_mic > 1e-6;
        let corr = if e_mic > 1e-10 && e_y > 1e-10 {
            (dot_my / (e_mic * e_y).sqrt()).clamp(-1.0, 1.0)
        } else {
            0.0
        };
        let model_dtd = far_active
            && self.erle_db > 7.0
            && e_y > 1e-7
            && e_err > 1e-6
            && (e_err > 0.55 * e_y || corr < 0.65);
        let raw_dtd = geigel_dtd || model_dtd;
        if raw_dtd {
            self.dtd_hold = 4; // ~21 ms hold
            self.dtd_consec = self.dtd_consec.saturating_add(1);
        } else {
            self.dtd_hold = self.dtd_hold.saturating_sub(1);
            // Leaky decay prevents a single quiet hop from resetting path-change recovery
            self.dtd_consec = self.dtd_consec.saturating_sub(2);
        }
        // Gently unlock stale ERLE if a genuine acoustic path change persists without Geigel overload
        if model_dtd && !geigel_dtd && self.dtd_consec > 60 && e_mic <= 1.6 * ref_tail_max {
            self.erle_db *= 0.985;
        }
        // Allow slow re-convergence if a genuine acoustic path change persists > 1.2 s without Geigel overload
        let dtd = (self.dtd_hold > 0) && !(self.dtd_consec > 225 && !geigel_dtd && e_mic <= 1.6 * ref_tail_max);

        // 4. Frequency-domain NLMS weight update + exact overlap-save gradient constraint
        let strength = s.strength.clamp(0.0, 1.0);
        let mut diverged = false;
        if far_active && !dtd && strength > 0.005 {
            // Zero-pad first half of error block for alias-free overlap-save gradient
            b.re[..AEC_B].fill(0.0);
            b.re[AEC_B..AEC_N].copy_from_slice(&e_lin);
            b.im.fill(0.0);
            fft_in_place(&mut b.re, &mut b.im);
            b.err_re.copy_from_slice(&b.re[..AEC_K]);
            b.err_im.copy_from_slice(&b.im[..AEC_K]);

            let mu = 0.35 + 0.45 * strength; // 0.35..=0.80 (strictly < 1.0 with instantaneous power guard)
            let mean_p = total_power_sum / AEC_K as f32;
            let reg = (mean_p * 0.008).max(1e-4);

            // Compute per-bin normalized step `mu / (max(P[k], P_inst[k]) + reg)` so loud far-end
            // onsets can never push effective step size above the NLMS stability bound (2.0).
            for p in 0..m_active {
                let xi = (head + p) % AEC_M_MAX;
                for k in 0..AEC_K {
                    let xr = b.x_re[xi][k];
                    let xi_im = b.x_im[xi][k];
                    let er = b.err_re[k];
                    let ei = b.err_im[k];
                    let step = mu / (b.power[k].max(b.px_inst[k]) + reg);
                    // conj(X) * E = (xr*er + xi*ei) + j*(xr*ei - xi*er)
                    let dw_r = step * (xr * er + xi_im * ei);
                    let dw_i = step * (xr * ei - xi_im * er);
                    let nr = b.w_re[p][k] + dw_r;
                    let ni = b.w_im[p][k] + dw_i;
                    if !nr.is_finite() || !ni.is_finite() || nr.abs() > 64.0 || ni.abs() > 64.0 {
                        diverged = true;
                        break;
                    }
                    b.w_re[p][k] = nr;
                    b.w_im[p][k] = ni;
                }
                if diverged {
                    break;
                }
                // Gradient constraint: project W_p onto causal [0..AEC_B] time-domain support
                // (zero-padding second half [AEC_B..AEC_N] so linear convolution stays alias-free).
                // Constrain alternating halves each hop (stride 2) + always p==0 for low CPU & exact causality.
                if p == 0 || ((p as u32 + self.hop_count) & 1) == 0 {
                    b.re[..AEC_K].copy_from_slice(&b.w_re[p]);
                    b.im[..AEC_K].copy_from_slice(&b.w_im[p]);
                    b.im[0] = 0.0;
                    b.im[AEC_B] = 0.0;
                    for k in 1..AEC_B {
                        b.re[AEC_N - k] = b.re[k];
                        b.im[AEC_N - k] = -b.im[k];
                    }
                    for v in &mut b.im {
                        *v = -*v;
                    }
                    fft_in_place(&mut b.re, &mut b.im);
                    for v in &mut b.re[..AEC_B] {
                        *v *= inv_n;
                    }
                    b.re[AEC_B..AEC_N].fill(0.0);
                    b.im.fill(0.0);
                    fft_in_place(&mut b.re, &mut b.im);
                    b.w_re[p].copy_from_slice(&b.re[..AEC_K]);
                    b.w_im[p].copy_from_slice(&b.im[..AEC_K]);
                }
            }
            if diverged {
                // Reset adaptive weights cleanly and fall through into OLA synthesis with raw mic
                // so the output stream stays sample-continuous without a 256-sample click.
                b.reset();
                self.erle_db = 0.0;
                self.dtd_hold = 0;
                self.dtd_consec = 0;
                e_lin = *mic_hop;
                y_hat.fill(0.0);
                e_err = e_mic;
            }
        }
        self.hop_count = self.hop_count.wrapping_add(1);

        // 5. Residual Echo Suppressor (RES): gentle sine-windowed 50% OLA Wiener post-filter.
        // Compute time-aligned sine-windowed echo spectrum from [y_prev, y_hat] so RES compares
        // identically windowed, alias-free spectra against [e_prev, e_lin].
        let res_eff = if diverged { 0.0 } else { s.residual_suppression.clamp(0.0, 1.0) * strength };
        if far_active && res_eff > 0.005 {
            for i in 0..AEC_B {
                b.re[i] = self.y_prev[i] * b.win[i];
                b.re[AEC_B + i] = y_hat[i] * b.win[AEC_B + i];
            }
            b.im.fill(0.0);
            fft_in_place(&mut b.re, &mut b.im);
            for k in 0..AEC_K {
                b.y_mag2[k] = b.re[k] * b.re[k] + b.im[k] * b.im[k];
            }
        }
        self.y_prev = y_hat;

        for i in 0..AEC_B {
            b.re[i] = self.e_prev[i] * b.win[i];
            b.re[AEC_B + i] = e_lin[i] * b.win[AEC_B + i];
        }
        self.e_prev = e_lin;
        b.im.fill(0.0);
        fft_in_place(&mut b.re, &mut b.im);

        let mut raw_g = [1.0f32; AEC_K];
        if far_active && res_eff > 0.005 {
            // During double-talk, protect near-end voice heavily (gentle floor & low subtraction)
            let alpha = if dtd { 0.12 * res_eff } else { (0.20 + 0.85 * res_eff) * 0.5 };
            let floor_db = if dtd {
                -(2.5 * res_eff)
            } else {
                -(3.0 + 15.0 * res_eff)
            };
            let res_floor = db_to_lin(floor_db);
            for (k, rg) in raw_g.iter_mut().enumerate() {
                if k == 0 {
                    *rg = 1.0;
                    continue;
                }
                let p_err = b.re[k] * b.re[k] + b.im[k] * b.im[k];
                let p_echo = b.y_mag2[k] * alpha;
                let g = ((p_err - p_echo).max(0.0) / (p_err + 1e-12)).sqrt().clamp(res_floor, 1.0);
                *rg = g;
            }
        }
        for k in 0..AEC_K {
            let prev = raw_g[k.saturating_sub(1)];
            let next = raw_g[(k + 1).min(AEC_K - 1)];
            let fs = 0.2 * prev + 0.6 * raw_g[k] + 0.2 * next;
            let sm = if fs < b.res_gain[k] { 0.55 } else { 0.45 };
            b.res_gain[k] = b.res_gain[k] * (1.0 - sm) + fs * sm;
            let g = b.res_gain[k];
            b.re[k] *= g;
            b.im[k] *= g;
            if k > 0 && k < AEC_B {
                b.re[AEC_N - k] *= g;
                b.im[AEC_N - k] *= g;
            }
        }
        for v in &mut b.im {
            *v = -*v;
        }
        fft_in_place(&mut b.re, &mut b.im);
        let mut out_hop = [0.0f32; AEC_B];
        let mut e_out = 0.0f32;
        for i in 0..AEC_B {
            let y = self.ola_tail[i] + b.re[i] * inv_n * b.win[i];
            let y = if y.is_finite() { y } else { 0.0 };
            out_hop[i] = y;
            e_out += y * y;
            self.ola_tail[i] = b.re[AEC_B + i] * inv_n * b.win[AEC_B + i];
        }
        e_out /= AEC_B as f32;

        // 6. Live smoothed ERLE meter (0.0..=30.0 dB during active far-end, decays smoothly to 0 in silence)
        // Both `aligned_mic` and `aligned_err` correspond to the 1-hop delayed OLA output `out_hop`.
        let aligned_mic = self.prev_mic_pow;
        let aligned_err = self.prev_err_pow;
        self.prev_mic_pow = e_mic;
        self.prev_err_pow = e_err;
        if far_active && !dtd && aligned_mic > 1e-8 {
            self.mic_pow_smooth = self.mic_pow_smooth * 0.85 + aligned_mic * 0.15;
            let eff_err = e_out.min(aligned_err);
            self.err_pow_smooth = self.err_pow_smooth * 0.85 + eff_err * 0.15;
            let erle_inst = (10.0 * ((self.mic_pow_smooth + 1e-12) / (self.err_pow_smooth + 1e-12)).log10())
                .clamp(0.0, 30.0);
            self.erle_db = self.erle_db * 0.82 + erle_inst * 0.18;
        } else if !far_active {
            self.erle_db *= 0.90;
            if self.erle_db < 0.05 {
                self.erle_db = 0.0;
            }
        }

        out_hop
    }

    pub fn process(&mut self, block: &mut [f32; BLOCK], ref_block: &[f32; BLOCK], s: &AecSettings) {
        let active = s.enabled && s.strength > 0.005;
        let fade_out = self.was_active && !active;
        if !active && !fade_out {
            self.erle_db = 0.0;
            return;
        }
        let fade_in = !self.was_active && active;
        let dry = if fade_in || fade_out { Some(*block) } else { None };
        self.was_active = active;

        // Scrub non-finite samples so NaN/Inf can never poison the adaptive filter
        // (no need to discard converged adaptive filter weights when a single bad sample arrives).
        let mut clean_mic = [0.0f32; BLOCK];
        let mut clean_ref = [0.0f32; BLOCK];
        for i in 0..BLOCK {
            if block[i].is_finite() {
                clean_mic[i] = block[i];
            }
            if ref_block[i].is_finite() {
                clean_ref[i] = ref_block[i];
            }
        }

        // Append BLOCK (480) samples to fixed-capacity queues (zero heap allocation!)
        if self.mic_len + BLOCK > AEC_Q_CAP || self.ref_len + BLOCK > AEC_Q_CAP {
            self.reset_state();
            self.was_active = active;
        }
        self.mic_q[self.mic_len..self.mic_len + BLOCK].copy_from_slice(&clean_mic);
        self.mic_len += BLOCK;
        self.ref_q[self.ref_len..self.ref_len + BLOCK].copy_from_slice(&clean_ref);
        self.ref_len += BLOCK;

        while self.mic_len >= AEC_B && self.ref_len >= AEC_B {
            let mut m_hop = [0.0f32; AEC_B];
            let mut r_hop = [0.0f32; AEC_B];
            m_hop.copy_from_slice(&self.mic_q[..AEC_B]);
            r_hop.copy_from_slice(&self.ref_q[..AEC_B]);
            self.mic_q.copy_within(AEC_B..self.mic_len, 0);
            self.mic_len -= AEC_B;
            self.ref_q.copy_within(AEC_B..self.ref_len, 0);
            self.ref_len -= AEC_B;

            let y_hop = self.process_hop(&m_hop, &r_hop, s);
            if self.out_len + AEC_B <= AEC_Q_CAP {
                self.out_q[self.out_len..self.out_len + AEC_B].copy_from_slice(&y_hop);
                self.out_len += AEC_B;
            }
        }

        if self.out_len >= BLOCK {
            block.copy_from_slice(&self.out_q[..BLOCK]);
            self.out_q.copy_within(BLOCK..self.out_len, 0);
            self.out_len -= BLOCK;
        }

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

    /// Click-free fade-out when AEC reference disappears or AEC is toggled off without a reference block.
    fn disable_or_fade_out(&mut self, block: &mut [f32; BLOCK]) {
        if !self.was_active {
            self.erle_db = 0.0;
            return;
        }
        let silent_ref = [0.0f32; BLOCK];
        let off = AecSettings { enabled: false, ..Default::default() };
        self.process(block, &silent_ref, &off);
    }
}

// ---------------------------------------------------------------------------
// Item 18: Background-Voice / Roommate Rejection (Voiceprint Enrollment & Real-Time Gate)
// 0 ms added latency (causal 25 ms rolling analysis buffer), zero external deps.
// ---------------------------------------------------------------------------
const VP_FFT_N: usize = 1024; // 21.3 ms @ 48 kHz (46.875 Hz/bin)
const VP_HIST_N: usize = 1200; // 25.0 ms @ 48 kHz -> 300 samples @ 12 kHz for YIN F0 (70..380 Hz)
const VP_BANDS: usize = 16;

struct VpFeatures {
    bands: [f32; VP_BANDS],
    f0_hz: Option<f32>,
    prox_db: f32,
    prox_valid: bool,
    rms_db: f32,
}

/// Precomputed 16-band log-spaced triangular filterbank across `120..=7500 Hz` for a 1024-pt FFT.
struct VpFilterbank {
    win: [f32; VP_FFT_N],
    band_lo: [usize; VP_BANDS],
    band_hi: [usize; VP_BANDS],
    band_center_bin: [f32; VP_BANDS],
    band_lo_bin: [f32; VP_BANDS],
    band_hi_bin: [f32; VP_BANDS],
}

impl Default for VpFilterbank {
    fn default() -> Self {
        let win = std::array::from_fn(|i| {
            0.5 * (1.0 - (std::f32::consts::TAU * i as f32 / (VP_FFT_N - 1) as f32).cos())
        });
        let bin_hz = SAMPLE_RATE / VP_FFT_N as f32;
        let f_lo = 120.0f32;
        let f_hi = 7500.0f32;
        let ratio = (f_hi / f_lo).powf(1.0 / (VP_BANDS + 1) as f32);
        let mut edges = [0.0f32; VP_BANDS + 2];
        for (i, e) in edges.iter_mut().enumerate() {
            *e = f_lo * ratio.powi(i as i32);
        }
        let mut band_lo = [0usize; VP_BANDS];
        let mut band_hi = [0usize; VP_BANDS];
        let mut band_center_bin = [0.0f32; VP_BANDS];
        let mut band_lo_bin = [0.0f32; VP_BANDS];
        let mut band_hi_bin = [0.0f32; VP_BANDS];
        for b in 0..VP_BANDS {
            let lo_b = edges[b] / bin_hz;
            let ctr_b = edges[b + 1] / bin_hz;
            let hi_b = edges[b + 2] / bin_hz;
            band_lo_bin[b] = lo_b;
            band_center_bin[b] = ctr_b;
            band_hi_bin[b] = hi_b;
            band_lo[b] = (lo_b.floor() as usize).clamp(1, VP_FFT_N / 2 - 1);
            band_hi[b] = (hi_b.ceil() as usize).clamp(band_lo[b], VP_FFT_N / 2 - 1);
        }
        Self { win, band_lo, band_hi, band_center_bin, band_lo_bin, band_hi_bin }
    }
}

/// Fast 4x-decimated (12 kHz) YIN CMND fundamental pitch detector across `70..=380 Hz`.
fn vp_detect_f0(hist_48k: &[f32; VP_HIST_N]) -> Option<f32> {
    const DS_N: usize = VP_HIST_N / 4; // 300 samples @ 12 kHz
    const W: usize = 120; // 10 ms @ 12 kHz
    const TAU_MIN: usize = 31; // 12000 / 31 = 387 Hz
    const TAU_MAX: usize = 171; // 12000 / 171 = 70.2 Hz
    const BASE: usize = DS_N - W; // 180 >= TAU_MAX

    let mut ds = [0.0f32; DS_N];
    let mut mean = 0.0f32;
    for (i, slot) in ds.iter_mut().enumerate() {
        let j = i * 4;
        let v = 0.25 * (hist_48k[j] + hist_48k[j + 1] + hist_48k[j + 2] + hist_48k[j + 3]);
        *slot = v;
        mean += v;
    }
    mean /= DS_N as f32;
    let mut energy = 0.0f32;
    for slot in &mut ds {
        *slot -= mean;
        energy += *slot * *slot;
    }
    if energy < 1e-7 {
        return None;
    }

    let mut cmnd = [1.0f32; TAU_MAX + 1];
    let mut running_sum = 0.0f32;
    for tau in 1..=TAU_MAX {
        let mut diff_sq = 0.0f32;
        for j in 0..W {
            let d = ds[BASE + j] - ds[BASE + j - tau];
            diff_sq += d * d;
        }
        running_sum += diff_sq;
        cmnd[tau] = if running_sum > 1e-12 {
            diff_sq * (tau as f32) / running_sum
        } else {
            1.0
        };
    }

    // YIN absolute-threshold search: pick FIRST local dip below 0.20 (avoids octave halving)
    let mut best_tau = 0usize;
    let mut tau = TAU_MIN;
    while tau <= TAU_MAX {
        if cmnd[tau] < 0.20 {
            while tau < TAU_MAX && cmnd[tau + 1] < cmnd[tau] {
                tau += 1;
            }
            best_tau = tau;
            break;
        }
        tau += 1;
    }
    if best_tau == 0 {
        let mut min_val = 0.24f32;
        for (t, &v) in cmnd.iter().enumerate().take(TAU_MAX + 1).skip(TAU_MIN) {
            if v < min_val {
                min_val = v;
                best_tau = t;
            }
        }
    }
    if best_tau == 0 {
        return None;
    }

    // Parabolic interpolation around best_tau for < 0.5 Hz resolution
    let tau_exact = if best_tau > TAU_MIN && best_tau < TAU_MAX {
        let y0 = cmnd[best_tau - 1];
        let y1 = cmnd[best_tau];
        let y2 = cmnd[best_tau + 1];
        let denom = y0 - 2.0 * y1 + y2;
        let delta = if denom.abs() > 1e-12 {
            (0.5 * (y0 - y2) / denom).clamp(-0.5, 0.5)
        } else {
            0.0
        };
        best_tau as f32 + delta
    } else {
        best_tau as f32
    };
    let f0 = 12_000.0 / tau_exact;
    (70.0..=380.0).contains(&f0).then_some(f0)
}

/// Extract 16-band mean-normalized log spectral envelope, YIN pitch `F0`, proximity ratio, and RMS
/// from the causal 1200-sample rolling buffer (`hist[VP_HIST_N - BLOCK..]` is the latest 10 ms hop).
fn vp_extract_features(
    fb: &VpFilterbank,
    hist: &[f32; VP_HIST_N],
    re: &mut [f32; VP_FFT_N],
    im: &mut [f32; VP_FFT_N],
) -> VpFeatures {
    // 1. RMS of the newest 10 ms hop (480 samples)
    let hop = &hist[VP_HIST_N - BLOCK..];
    let hop_dc = hop.iter().copied().sum::<f32>() / BLOCK as f32;
    let hop_sq = hop.iter().map(|&x| { let d = x - hop_dc; d * d }).sum::<f32>();
    let rms_db = lin_to_db((hop_sq / BLOCK as f32).sqrt());

    // 2. 1024-pt Hann-windowed FFT on the newest 1024 samples
    let slice = &hist[VP_HIST_N - VP_FFT_N..];
    let dc = slice.iter().copied().sum::<f32>() / VP_FFT_N as f32;
    for i in 0..VP_FFT_N {
        re[i] = (slice[i] - dc) * fb.win[i];
        im[i] = 0.0;
    }
    fft_in_place(re, im);

    // 3. 16-band triangular log-energy spectral envelope (mean-normalized per frame for loudness invariance)
    let mut raw_db = [0.0f32; VP_BANDS];
    let mut sum_db = 0.0f32;
    for b in 0..VP_BANDS {
        let lo = fb.band_lo[b];
        let hi = fb.band_hi[b];
        let lo_f = fb.band_lo_bin[b];
        let ctr_f = fb.band_center_bin[b];
        let hi_f = fb.band_hi_bin[b];
        let mut pow = 0.0f32;
        let mut w_sum = 0.0f32;
        for k in lo..=hi {
            let kf = k as f32;
            let w = if kf <= ctr_f {
                ((kf - lo_f) / (ctr_f - lo_f).max(1e-3)).clamp(0.0, 1.0)
            } else {
                ((hi_f - kf) / (hi_f - ctr_f).max(1e-3)).clamp(0.0, 1.0)
            };
            if w > 0.0 {
                pow += w * (re[k] * re[k] + im[k] * im[k]);
                w_sum += w;
            }
        }
        // Fallback to nearest bin if triangle missed integer bins
        if w_sum <= 1e-4 {
            let k = (ctr_f.round() as usize).clamp(1, VP_FFT_N / 2 - 1);
            pow = re[k] * re[k] + im[k] * im[k];
            w_sum = 1.0;
        }
        let db = 10.0 * (pow / w_sum + 1e-12).log10();
        raw_db[b] = db;
        sum_db += db;
    }
    let mean_db = sum_db / VP_BANDS as f32;
    let mut bands = [0.0f32; VP_BANDS];
    for b in 0..VP_BANDS {
        bands[b] = (raw_db[b] - mean_db).clamp(-60.0, 60.0);
    }

    // 4. Near-field proximity ratio: 100..=260 Hz vs 600..=2400 Hz
    let bin_hz = SAMPLE_RATE / VP_FFT_N as f32;
    let p_lo0 = ((100.0 / bin_hz).floor() as usize).max(1);
    let p_lo1 = ((260.0 / bin_hz).ceil() as usize).min(VP_FFT_N / 2 - 1);
    let p_mid0 = ((600.0 / bin_hz).floor() as usize).max(1);
    let p_mid1 = ((2400.0 / bin_hz).ceil() as usize).min(VP_FFT_N / 2 - 1);
    let mut e_low = 0.0f32;
    for k in p_lo0..=p_lo1 {
        e_low += re[k] * re[k] + im[k] * im[k];
    }
    let mut e_mid = 0.0f32;
    for k in p_mid0..=p_mid1 {
        e_mid += re[k] * re[k] + im[k] * im[k];
    }
    let prox_valid = e_mid > 1e-6;
    let prox_db = (10.0 * ((e_low + 1e-12) / (e_mid + 1e-12)).log10()).clamp(-30.0, 30.0);

    // 5. YIN fundamental pitch F0 (70..=380 Hz)
    let f0_hz = vp_detect_f0(hist);

    VpFeatures { bands, f0_hz, prox_db, prox_valid, rms_db }
}

/// Enroll a target-speaker `VoiceprintProfile` from a 6–15 s 48 kHz mono voice recording.
/// Strips DC offset, skips silent/non-speech frames, and extracts 16-band mean-normalized timbre
/// statistics, YIN fundamental pitch (`F0`), near-field proximity ratio, and active speech RMS.
#[allow(dead_code)]
pub fn enroll_voiceprint(samples_48k: &[f32]) -> Result<VoiceprintProfile, String> {
    if samples_48k.len() < VP_HIST_N + BLOCK {
        return Err("Recording too short — speak clearly for at least 6 seconds to enroll your voiceprint.".into());
    }
    // DC-block a clean working copy so USB ADC DC offsets never skew RMS or proximity
    let mut clean = vec![0.0f32; samples_48k.len()];
    let mut dc = DcBlocker::default();
    let mut idx = 0usize;
    while idx + BLOCK <= samples_48k.len() {
        let mut blk = [0.0f32; BLOCK];
        blk.copy_from_slice(&samples_48k[idx..idx + BLOCK]);
        dc.process_block(&mut blk);
        clean[idx..idx + BLOCK].copy_from_slice(&blk);
        idx += BLOCK;
    }
    if idx < samples_48k.len() {
        let rem = samples_48k.len() - idx;
        let mut blk = [0.0f32; BLOCK];
        blk[..rem].copy_from_slice(&samples_48k[idx..]);
        dc.process_block(&mut blk);
        clean[idx..].copy_from_slice(&blk[..rem]);
    }

    // Pass 1: measure hop RMS distribution to set an adaptive speech activity gate
    let mut all_rms: Vec<f32> = Vec::new();
    let mut pos = VP_HIST_N;
    while pos <= clean.len() {
        let hop = &clean[pos - BLOCK..pos];
        let sq = hop.iter().map(|&x| x * x).sum::<f32>();
        let db = lin_to_db((sq / BLOCK as f32).sqrt());
        if db > -65.0 {
            all_rms.push(db);
        }
        pos += BLOCK;
    }
    all_rms.sort_by(|a, b| a.total_cmp(b));
    let p85_rms = if all_rms.is_empty() { -60.0 } else { percentile_sorted(&all_rms, 85, 100) };
    let gate_db = (p85_rms - 18.0).max(-48.0);

    // Pass 2: extract features on every active speech frame using the exact real-time window geometry
    let fb = VpFilterbank::default();
    let mut re = [0.0f32; VP_FFT_N];
    let mut im = [0.0f32; VP_FFT_N];
    let mut hist = [0.0f32; VP_HIST_N];

    let mut band_sum = [0.0f64; VP_BANDS];
    let mut band_sq = [0.0f64; VP_BANDS];
    let mut f0_vals: Vec<f32> = Vec::new();
    let mut prox_vals: Vec<f32> = Vec::new();
    let mut rms_vals: Vec<f32> = Vec::new();
    let mut active_frames = 0u32;

    let mut pos = VP_HIST_N;
    while pos <= clean.len() {
        hist.copy_from_slice(&clean[pos - VP_HIST_N..pos]);
        let feat = vp_extract_features(&fb, &hist, &mut re, &mut im);
        if feat.rms_db >= gate_db {
            active_frames += 1;
            rms_vals.push(feat.rms_db);
            for b in 0..VP_BANDS {
                let v = feat.bands[b] as f64;
                band_sum[b] += v;
                band_sq[b] += v * v;
            }
            if let Some(f0) = feat.f0_hz {
                f0_vals.push(f0);
            }
            if feat.prox_valid {
                prox_vals.push(feat.prox_db);
            }
        }
        pos += BLOCK;
    }

    if active_frames < 30 {
        return Err(format!(
            "Not enough clear speech detected ({active_frames} frames, need at least 30) — speak clearly for 6–15 seconds."
        ));
    }

    let nf = active_frames as f64;
    let mut band_mean = [0.0f32; VP_BANDS];
    let mut band_std = [1.0f32; VP_BANDS];
    for b in 0..VP_BANDS {
        let m = band_sum[b] / nf;
        let var = (band_sq[b] / nf - m * m).max(0.0);
        band_mean[b] = m as f32;
        band_std[b] = (var.sqrt() as f32).clamp(0.5, 50.0);
    }

    // Robust trimmed mean & std for F0 (discards stray top/bottom 10% octave glitches)
    let (f0_mean_hz, f0_std_hz, f0_valid) = if f0_vals.len() >= 10 {
        f0_vals.sort_by(|a, b| a.total_cmp(b));
        let trim = f0_vals.len() / 10;
        let core = &f0_vals[trim..f0_vals.len() - trim];
        let n = core.len() as f64;
        let m = core.iter().map(|&v| v as f64).sum::<f64>() / n;
        let var = core.iter().map(|&v| { let d = v as f64 - m; d * d }).sum::<f64>() / n;
        ((m as f32).clamp(65.0, 400.0), (var.sqrt() as f32).clamp(8.0, 150.0), true)
    } else {
        (140.0, 35.0, false)
    };

    let (prox_mean_db, prox_std_db) = if prox_vals.len() >= 5 {
        let n = prox_vals.len() as f64;
        let m = prox_vals.iter().map(|&v| v as f64).sum::<f64>() / n;
        let var = prox_vals.iter().map(|&v| { let d = v as f64 - m; d * d }).sum::<f64>() / n;
        ((m as f32).clamp(-30.0, 30.0), (var.sqrt() as f32).clamp(1.5, 20.0))
    } else {
        (0.0, 6.0)
    };

    rms_vals.sort_by(|a, b| a.total_cmp(b));
    let speech_rms_db = percentile_sorted(&rms_vals, 70, 100).clamp(-60.0, -3.0);

    let mut profile = VoiceprintProfile {
        band_mean,
        band_std,
        f0_mean_hz,
        f0_std_hz,
        f0_valid,
        prox_mean_db,
        prox_std_db,
        speech_rms_db,
        enrolled_frames: active_frames,
    };
    profile.sanitize();
    Ok(profile)
}

/// Real-time 0 ms-latency target-speaker voiceprint gate that passes the enrolled speaker
/// while smoothly attenuating off-axis / different-voice roommates & background speakers.
pub struct VoiceprintGate {
    profile: Option<VoiceprintProfile>,
    fb: Box<VpFilterbank>,
    hist: [f32; VP_HIST_N],
    re: [f32; VP_FFT_N],
    im: [f32; VP_FFT_N],
    match_smooth: f32,
    hold_blocks: u16,
    gain_lin: f32,
    was_active: bool,
    pub match_prob: f32,
    pub reduction_db: f32,
}

impl Default for VoiceprintGate {
    fn default() -> Self {
        Self {
            profile: None,
            fb: Box::default(),
            hist: [0.0; VP_HIST_N],
            re: [0.0; VP_FFT_N],
            im: [0.0; VP_FFT_N],
            match_smooth: 0.0,
            hold_blocks: 0,
            gain_lin: 1.0,
            was_active: false,
            match_prob: 0.0,
            reduction_db: 0.0,
        }
    }
}

impl VoiceprintGate {
    pub fn set_profile(&mut self, profile: Option<VoiceprintProfile>) {
        self.profile = profile.map(|mut p| {
            p.sanitize();
            p
        });
        self.reset_state();
    }

    pub fn reset_state(&mut self) {
        self.hist.fill(0.0);
        self.match_smooth = 0.0;
        self.hold_blocks = 0;
        self.gain_lin = 1.0;
        self.was_active = false;
        self.match_prob = 0.0;
        self.reduction_db = 0.0;
    }

    pub fn process(
        &mut self,
        block: &mut [f32; BLOCK],
        s: &VoiceprintSettings,
        vad_opt: Option<f32>,
        input_gain_db: f32,
        hpf_hz: f32,
    ) {
        let active = s.enabled && self.profile.as_ref().is_some_and(VoiceprintProfile::is_valid);
        if !active {
            if self.was_active {
                // Smoothly release back to unity across one block on disable
                let g0 = self.gain_lin;
                let inv = 1.0 / BLOCK as f32;
                for (i, x) in block.iter_mut().enumerate() {
                    let g = g0 + (1.0 - g0) * (i as f32 * inv);
                    *x *= g;
                }
                self.reset_state();
            } else {
                self.match_prob = 0.0;
                self.reduction_db = 0.0;
            }
            return;
        }

        let prof = match self.profile.as_ref() {
            Some(p) => p,
            None => return,
        };
        let fresh_enable = !self.was_active;
        if fresh_enable {
            // Start at current unity gain and let the smooth gain ramp settle click-free
            self.was_active = true;
            self.gain_lin = 1.0;
        }

        // Shift causal 25 ms rolling history buffer (0 ms audio latency)
        self.hist.copy_within(BLOCK.., 0);
        self.hist[VP_HIST_N - BLOCK..].copy_from_slice(block);

        let feat = vp_extract_features(&self.fb, &self.hist, &mut self.re, &mut self.im);
        let gain_db = if input_gain_db.is_finite() { input_gain_db } else { 0.0 };
        let speech_present = vad_opt.is_some_and(|v| v >= 0.25) || (feat.rms_db - gain_db) > -52.0;

        if speech_present {
            // 1. 16-band variance-weighted timbre similarity
            let mut sum_z2 = 0.0f32;
            for b in 0..VP_BANDS {
                let diff = feat.bands[b] - prof.band_mean[b];
                let sig = prof.band_std[b].max(2.5);
                let z = diff / sig;
                sum_z2 += z * z;
            }
            let d_timbre = (sum_z2 / VP_BANDS as f32).sqrt();
            let s_timbre = (-0.35 * d_timbre * d_timbre).exp();

            // 2. Near-field proximity & relative level penalty (asymmetric: closer/louder is never penalized).
            // Compensate `speech_rms_db` for runtime `input_gain_db`, and relax proximity penalty when
            // HighPass cuts into the 100-250 Hz band so HPF never falsely rejects the enrolled speaker.
            let prox_weight = if hpf_hz >= 110.0 {
                ((180.0 - hpf_hz) / 70.0).clamp(0.0, 1.0)
            } else {
                1.0
            };
            let s_prox = if feat.prox_valid && prox_weight > 0.01 {
                let prox_drop = (prof.prox_mean_db - feat.prox_db - 1.5).max(0.0);
                let prox_sig = prof.prox_std_db.max(3.5);
                let z_prox = prox_drop / prox_sig;
                let raw_prox = (-0.25 * z_prox * z_prox).exp();
                1.0 - prox_weight * (1.0 - raw_prox)
            } else {
                1.0
            };
            let expected_rms_db = prof.speech_rms_db + gain_db;
            let lvl_drop = (expected_rms_db - feat.rms_db - 8.0).max(0.0);
            let s_lvl = (-0.015 * lvl_drop * lvl_drop).exp();
            let s_space = (s_prox * s_lvl).clamp(1e-4, 1.0);

            // 3. Pitch F0 similarity (when voiced & enrolled profile has valid F0)
            let raw_match = if let Some(f0) = feat.f0_hz.filter(|_| prof.f0_valid) {
                let f0_sig = prof.f0_std_hz.max(18.0);
                let z_f0 = (f0 - prof.f0_mean_hz).abs() / f0_sig;
                let s_f0 = (-0.28 * z_f0 * z_f0).exp().clamp(1e-4, 1.0);
                (s_timbre.max(1e-4).powf(0.45) * s_f0.powf(0.35) * s_space.powf(0.20)).clamp(0.0, 1.0)
            } else {
                (s_timbre.max(1e-4).powf(0.68) * s_space.powf(0.32)).clamp(0.0, 1.0)
            };

            let alpha = if raw_match > self.match_smooth { 0.65 } else { 0.30 };
            self.match_smooth = self.match_smooth * (1.0 - alpha) + raw_match * alpha;
        } else {
            self.match_smooth *= 0.85;
            if self.match_smooth < 1e-4 {
                self.match_smooth = 0.0;
            }
        }

        // Asymmetric hysteresis + 240 ms hold (24 blocks) so unvoiced consonants (s/t/f/k) are never chopped
        const VP_HOLD_BLOCKS: u16 = 24; // 240 ms @ 10 ms/block
        let thresh = 0.22 + s.strictness.clamp(0.0, 1.0) * 0.50; // 0.22..=0.72
        let keep_thresh = (thresh - 0.10).max(0.12);
        let floor_lin = db_to_lin(s.floor_db.clamp(-48.0, -6.0));

        let gate_open = if speech_present && self.match_smooth >= thresh {
            self.hold_blocks = VP_HOLD_BLOCKS;
            true
        } else if self.hold_blocks > 0 {
            if speech_present && self.match_smooth >= keep_thresh {
                self.hold_blocks = VP_HOLD_BLOCKS;
            } else {
                self.hold_blocks -= 1;
            }
            true
        } else {
            false
        };

        let target_gain = if gate_open { 1.0 } else { floor_lin };
        // Brisk 5 ms attack preserves word-initial plosives; 10 ms initial engage fade avoids click
        let att = coef(5.0);
        let rel = if fresh_enable { coef(10.0) } else { coef(180.0) };
        let mut g = self.gain_lin;
        for x in block.iter_mut() {
            let c = if target_gain > g { att } else { rel };
            g = target_gain + (g - target_gain) * c;
            *x *= g;
        }
        self.gain_lin = g.clamp(floor_lin, 1.0);
        self.match_prob = if speech_present {
            self.match_smooth.clamp(0.0, 1.0)
        } else {
            (self.match_smooth * 0.5).clamp(0.0, 1.0)
        };
        self.reduction_db = (-lin_to_db(self.gain_lin)).max(0.0);
    }
}

// ---------------------------------------------------------------------------
// Opt-In Creative Voice FX (Walkie-Talkie / Radio, Dual-Tap Pitch Shift, Subtle Room Air)
// Zero heap allocations on the audio path; 0 CPU when disabled.
// ---------------------------------------------------------------------------
const PITCH_BUF_LEN: usize = 4096; // power of 2 for bitmask indexing
const PITCH_WIN_LEN: f32 = 1920.0; // 40 ms Hann crossfade window @ 48 kHz
const COMB_LENS: [usize; 4] = [1116, 1188, 1277, 1356];
const AP_LENS: [usize; 2] = [225, 341];

struct VoiceFxState {
    // Radio / Walkie-Talkie
    radio_hp: [Biquad; 2],
    radio_lp: [Biquad; 2],
    radio_mid: Biquad,
    // Dual-tap Hann-windowed fractional delay-line Pitch Shifter
    pitch_buf: [f32; PITCH_BUF_LEN],
    pitch_wr: usize,
    pitch_phase: f32,
    // Schroeder Room Air Reverb (4 damped combs + 2 all-passes + high-pass tail cleaner)
    comb_buf0: [f32; COMB_LENS[0]],
    comb_buf1: [f32; COMB_LENS[1]],
    comb_buf2: [f32; COMB_LENS[2]],
    comb_buf3: [f32; COMB_LENS[3]],
    comb_idx: [usize; 4],
    comb_lp: [f32; 4],
    ap_buf0: [f32; AP_LENS[0]],
    ap_buf1: [f32; AP_LENS[1]],
    ap_idx: [usize; 2],
    rev_hp: Biquad,
}

impl Default for VoiceFxState {
    fn default() -> Self {
        let mut radio_hp = [Biquad::default(); 2];
        let mut radio_lp = [Biquad::default(); 2];
        for b in &mut radio_hp {
            b.highpass(340.0, std::f32::consts::FRAC_1_SQRT_2);
        }
        for b in &mut radio_lp {
            b.lowpass(3100.0, std::f32::consts::FRAC_1_SQRT_2);
        }
        let mut radio_mid = Biquad::default();
        radio_mid.peak(1650.0, 1.2, 5.0);
        let mut rev_hp = Biquad::default();
        rev_hp.highpass(220.0, std::f32::consts::FRAC_1_SQRT_2);
        Self {
            radio_hp,
            radio_lp,
            radio_mid,
            pitch_buf: [0.0; PITCH_BUF_LEN],
            pitch_wr: 0,
            pitch_phase: 0.0,
            comb_buf0: [0.0; COMB_LENS[0]],
            comb_buf1: [0.0; COMB_LENS[1]],
            comb_buf2: [0.0; COMB_LENS[2]],
            comb_buf3: [0.0; COMB_LENS[3]],
            comb_idx: [0; 4],
            comb_lp: [0.0; 4],
            ap_buf0: [0.0; AP_LENS[0]],
            ap_buf1: [0.0; AP_LENS[1]],
            ap_idx: [0; 2],
            rev_hp,
        }
    }
}

impl VoiceFxState {
    fn reset(&mut self) {
        for b in &mut self.radio_hp { b.reset_state(); }
        for b in &mut self.radio_lp { b.reset_state(); }
        self.radio_mid.reset_state();
        self.pitch_buf.fill(0.0);
        self.pitch_wr = 0;
        self.pitch_phase = 0.0;
        self.comb_buf0.fill(0.0);
        self.comb_buf1.fill(0.0);
        self.comb_buf2.fill(0.0);
        self.comb_buf3.fill(0.0);
        self.comb_idx = [0; 4];
        self.comb_lp = [0.0; 4];
        self.ap_buf0.fill(0.0);
        self.ap_buf1.fill(0.0);
        self.ap_idx = [0; 2];
        self.rev_hp.reset_state();
    }
}

pub struct VoiceFx {
    state: Box<VoiceFxState>,
    last_mode: VoiceFxMode,
    was_active: bool,
}
impl Default for VoiceFx {
    fn default() -> Self {
        Self {
            state: Box::default(),
            last_mode: VoiceFxMode::Off,
            was_active: false,
        }
    }
}
impl VoiceFx {
    pub fn reset_state(&mut self) {
        self.state.reset();
        self.was_active = false;
        self.last_mode = VoiceFxMode::Off;
    }

    #[inline]
    fn read_frac(buf: &[f32; PITCH_BUF_LEN], wr: usize, delay: f32) -> f32 {
        let mask = PITCH_BUF_LEN - 1;
        let d = delay.clamp(1.0, (PITCH_BUF_LEN - 4) as f32);
        let d_int = d.floor() as usize;
        let frac = d - d_int as f32;
        let i0 = wr.wrapping_sub(d_int) & mask;
        let i1 = wr.wrapping_sub(d_int + 1) & mask;
        buf[i0] + (buf[i1] - buf[i0]) * frac
    }

    pub fn process(&mut self, block: &mut [f32; BLOCK], s: &VoiceFxSettings) {
        let active = s.enabled && s.mode != VoiceFxMode::Off && s.mix > 0.005;
        let fade_out = self.was_active && !active;
        if !active && !fade_out {
            return;
        }
        let mode_changed = active && self.was_active && s.mode != self.last_mode;
        let dry = *block;
        if (!self.was_active && active) || mode_changed {
            self.state.reset();
        }
        let eff_mode = if active { s.mode } else { self.last_mode };
        let mix = if active { s.mix.clamp(0.0, 1.0) } else { 0.0 };
        let st = &mut *self.state;

        match eff_mode {
            VoiceFxMode::Off => {}
            VoiceFxMode::Radio => {
                let grit = s.radio_grit.clamp(0.0, 1.0);
                let drive = 1.6 + grit * 6.5;
                let inv_tanh = 1.0 / drive.tanh();
                for x in block.iter_mut() {
                    let dry_s = *x;
                    let y0 = st.radio_hp[0].process(dry_s);
                    let y1 = st.radio_hp[1].process(y0);
                    let y2 = st.radio_lp[0].process(y1);
                    let y3 = st.radio_lp[1].process(y2);
                    let y = st.radio_mid.process(y3);
                    // Asymmetric soft clipping + bandpass re-shape for crisp comms radio character
                    let sat = ((y * drive + 0.08 * grit).tanh() - (0.08 * grit).tanh()) * inv_tanh;
                    let wet = sat * 0.92;
                    *x = dry_s * (1.0 - mix) + wet * mix;
                }
            }
            VoiceFxMode::Pitch => {
                let semi = s.pitch_semitones.clamp(-12.0, 12.0);
                let ratio = 2.0f32.powf(semi / 12.0);
                // Phase advance per sample: moving read pointer faster (ratio > 1) shifts pitch up
                let ph_step = (1.0 - ratio) / PITCH_WIN_LEN;
                let mask = PITCH_BUF_LEN - 1;
                for x in block.iter_mut() {
                    let dry_s = *x;
                    st.pitch_buf[st.pitch_wr] = dry_s;
                    let p0 = st.pitch_phase;
                    let p1 = (p0 + 0.5).rem_euclid(1.0);
                    let w0 = 0.5 - 0.5 * (std::f32::consts::TAU * p0).cos();
                    let w1 = 0.5 - 0.5 * (std::f32::consts::TAU * p1).cos();
                    let d0 = 16.0 + p0 * PITCH_WIN_LEN;
                    let d1 = 16.0 + p1 * PITCH_WIN_LEN;
                    let s0 = Self::read_frac(&st.pitch_buf, st.pitch_wr, d0);
                    let s1 = Self::read_frac(&st.pitch_buf, st.pitch_wr, d1);
                    let wet = s0 * w0 + s1 * w1;
                    st.pitch_wr = (st.pitch_wr + 1) & mask;
                    st.pitch_phase = (st.pitch_phase + ph_step).rem_euclid(1.0);
                    *x = dry_s * (1.0 - mix) + wet * mix;
                }
            }
            VoiceFxMode::RoomAir => {
                let fb = s.reverb_decay.clamp(0.15, 0.85) * 0.82;
                let damp = 0.38f32;
                let wet_scale = mix * 0.35;
                for x in block.iter_mut() {
                    let dry_s = *x;
                    let inp = dry_s * 0.28;
                    let mut acc = 0.0f32;
                    // 4 parallel damped Schroeder comb filters
                    macro_rules! comb_step {
                        ($buf:expr, $len:expr, $ci:expr) => {{
                            let idx = st.comb_idx[$ci];
                            let out = $buf[idx];
                            let lp = out * (1.0 - damp) + st.comb_lp[$ci] * damp;
                            st.comb_lp[$ci] = if lp.abs() < DENORM_FLOOR { 0.0 } else { lp };
                            let v = inp + st.comb_lp[$ci] * fb;
                            $buf[idx] = if v.abs() < DENORM_FLOOR { 0.0 } else { v };
                            st.comb_idx[$ci] = (idx + 1) % $len;
                            acc += out;
                        }};
                    }
                    comb_step!(st.comb_buf0, COMB_LENS[0], 0);
                    comb_step!(st.comb_buf1, COMB_LENS[1], 1);
                    comb_step!(st.comb_buf2, COMB_LENS[2], 2);
                    comb_step!(st.comb_buf3, COMB_LENS[3], 3);

                    // 2 series Schroeder all-pass diffusers
                    macro_rules! ap_step {
                        ($buf:expr, $len:expr, $ai:expr, $sig:expr) => {{
                            let idx = st.ap_idx[$ai];
                            let delayed = $buf[idx];
                            let out = -0.5 * $sig + delayed;
                            let v = $sig + 0.5 * delayed;
                            $buf[idx] = if v.abs() < DENORM_FLOOR { 0.0 } else { v };
                            st.ap_idx[$ai] = (idx + 1) % $len;
                            out
                        }};
                    }
                    let y = ap_step!(st.ap_buf0, AP_LENS[0], 0, acc);
                    let y = ap_step!(st.ap_buf1, AP_LENS[1], 1, y);
                    let wet = st.rev_hp.process(y);
                    *x = dry_s + wet * wet_scale;
                }
            }
        }

        if (!self.was_active && active) || mode_changed {
            let wet = *block;
            crossfade(block, &dry, &wet);
        } else if fade_out {
            let wet = *block;
            crossfade(block, &wet, &dry);
            self.state.reset();
        }
        self.was_active = active;
        self.last_mode = if active { s.mode } else { VoiceFxMode::Off };
    }
}

// ---------------------------------------------------------------------------
// The full chain with click-free 10 ms crossfades on bypass, mute, & toggles
// ---------------------------------------------------------------------------
pub struct Chain {
    pub settings: ChainSettings,
    aec: AcousticEchoCanceller,
    dc: DcBlocker,
    ns: NoiseSuppressor,
    declick: DeClicker,
    spectral: SpectralProcessor,
    hp: HighPass,
    voiceprint: VoiceprintGate,
    exp: Expander,
    de: DeEsser,
    eq: Equalizer,
    comp: Compressor,
    voice_fx: VoiceFx,
    lim: Limiter,
    mute_dc: DcBlocker,
    mute_hp: Biquad,
    mute_lp: Biquad,
    mute_speech_blocks: u8,
    // Loudness-Matched Bypass active-speech power trackers (dry vs processed)
    bypass_dry_pow: f32,
    bypass_wet_pow: f32,
    bypass_match_db: f32,
    last_bypass_match_lin: f32,
    was_bypass: bool,
    was_muted: bool,
    was_enabled: [bool; MODULE_COUNT],
    last_in_gain: f32,
    last_out_gain: f32,
}

#[derive(Default, Clone, Copy)]
pub struct ChainMeters {
    pub vad: f32,
    /// Speech probability (`0.0..=1.0`) detected while `settings.muted` is true (0.0 when unmuted).
    pub muted_vad: f32,
    pub declick_db: f32,
    pub deharsh_db: f32,
    pub deplosive_db: f32,
    pub expander_db: f32,
    pub expander_in_db: f32,
    pub deesser_db: f32,
    pub debreath_db: f32,
    /// Live per-band Dynamic EQ gain offset in dB (`0.0` for static bands).
    pub eq_dyn_db: [f32; EQ_BANDS],
    pub compressor_db: f32,
    pub compressor_in_db: f32,
    pub leveler_db: f32,
    pub upward_boost_db: f32,
    /// Live 3-band Multiband Compressor gain reduction in dB (`[low, mid, high]`, `>= 0.0`).
    pub mb_gr_db: [f32; 3],
    pub soft_clip_db: f32,
    pub limiter_db: f32,
    /// Active Loudness-Matched Bypass gain compensation in dB (0.0 when disabled).
    pub bypass_match_db: f32,
    /// Live Acoustic Echo Canceller Echo Return Loss Enhancement in dB (`0.0..=30.0`).
    pub aec_erle_db: f32,
    /// Live target-speaker voiceprint match probability (`0.0..=1.0`).
    pub voiceprint_match: f32,
    /// Live voiceprint gate attenuation in dB (`>= 0.0`).
    pub voiceprint_red_db: f32,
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
        let mut mute_hp = Biquad::default();
        mute_hp.highpass(150.0, std::f32::consts::FRAC_1_SQRT_2);
        let mut mute_lp = Biquad::default();
        mute_lp.lowpass(3200.0, std::f32::consts::FRAC_1_SQRT_2);
        let mut c = Self {
            settings,
            aec: AcousticEchoCanceller::default(),
            dc: DcBlocker::default(),
            ns: NoiseSuppressor::new(settings.noise.engine),
            declick: DeClicker::default(),
            spectral: SpectralProcessor::default(),
            hp: HighPass::default(),
            voiceprint: VoiceprintGate::default(),
            exp: Expander::default(),
            de: DeEsser::default(),
            eq: Equalizer::default(),
            comp: Compressor::default(),
            voice_fx: VoiceFx::default(),
            lim: Limiter::default(),
            mute_dc: DcBlocker::default(),
            mute_hp,
            mute_lp,
            mute_speech_blocks: 0,
            bypass_dry_pow: 0.0,
            bypass_wet_pow: 0.0,
            bypass_match_db: 0.0,
            last_bypass_match_lin: 1.0,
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

    #[allow(dead_code)]
    pub fn set_voiceprint_profile(&mut self, profile: Option<VoiceprintProfile>) {
        self.voiceprint.set_profile(profile);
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
                // Soften ultra-short mouth/key clicks (and VAD-gated mid-band thocks) first, then
                // run Spectral Noise-Print (with optional VAD-gated adaptation) & De-Reverb before
                // RNNoise / DeepFilterNet3 so neural suppression gets a cleaner input.
                let prev_vad_opt = self.ns.upstream_vad();
                self.declick.process_with_vad(block, &s.noise, prev_vad_opt);
                m.declick_db = self.declick.reduction_db;
                self.spectral
                    .process_with_vad(block, &s.noise, s.input_gain_db, prev_vad_opt);
                m.deharsh_db = self.spectral.deharsh_red_db;
                self.ns.process(block, &s.noise);
                m.vad = self.ns.vad;
            }
            ModuleKind::HighPass => {
                self.hp.process(block, &s.highpass);
                m.deplosive_db = self.hp.deplosive_db;
            }
            ModuleKind::Expander => {
                let vad_opt = (s.noise.enabled && self.ns.vad_valid).then_some(self.ns.vad);
                self.exp.process(block, &s.expander, vad_opt);
                m.expander_db = self.exp.reduction_db;
                m.expander_in_db = self.exp.input_db;
            }
            ModuleKind::DeEsser => {
                let vad_opt = (s.noise.enabled && self.ns.vad_valid).then_some(self.ns.vad);
                self.de.process_with_vad(block, &s.deesser, vad_opt);
                m.deesser_db = self.de.reduction_db;
                m.debreath_db = self.de.debreath_db;
            }
            ModuleKind::Eq => {
                self.eq.process(block, &s.eq);
                m.eq_dyn_db = self.eq.dyn_offsets();
            }
            ModuleKind::Compressor => {
                let vad_opt = (s.noise.enabled && self.ns.vad_valid).then_some(self.ns.vad);
                self.comp.process(block, &s.compressor, vad_opt, s.muted);
                m.compressor_db = self.comp.reduction_db;
                m.compressor_in_db = self.comp.input_db;
                m.leveler_db = self.comp.leveler_db;
                m.upward_boost_db = self.comp.upward_boost_db;
                m.mb_gr_db = self.comp.mb_gr_db;
            }
            ModuleKind::Limiter => {
                self.lim.process(block, &s.limiter);
                m.soft_clip_db = self.lim.soft_clip_red_db;
                m.limiter_db = self.lim.reduction_db;
            }
        }
    }

    pub fn process(&mut self, block: &mut [f32; BLOCK]) -> ChainMeters {
        self.process_full(block, None, None)
    }

    /// Process one 10 ms block through the full chain and optionally capture a clean,
    /// lightly-processed secondary feed (`light_tap_out`: `input_gain_db` + DC block +
    /// NoiseSuppression + HighPass + smooth mute ramp, before Expander/DeEsser/EQ/Compressor/Limiter).
    pub fn process_with_tap(
        &mut self,
        block: &mut [f32; BLOCK],
        light_tap_out: Option<&mut [f32; BLOCK]>,
    ) -> ChainMeters {
        self.process_full(block, None, light_tap_out)
    }

    /// Full chain processor supporting optional far-end speaker AEC reference (`aec_ref`, applied
    /// BEFORE `input_gain_db` so acoustic echo path stays independent of digital gain drags)
    /// and optional clean secondary tap (`light_tap_out`).
    pub fn process_full(
        &mut self,
        block: &mut [f32; BLOCK],
        aec_ref: Option<&[f32; BLOCK]>,
        mut light_tap_out: Option<&mut [f32; BLOCK]>,
    ) -> ChainMeters {
        let s = self.settings;
        let inv = 1.0 / BLOCK as f32;

        // Scrub any non-finite driver sample at entry so NaN/Inf can never poison stateful filters or AEC.
        for x in block.iter_mut() {
            if !x.is_finite() {
                *x = 0.0;
            }
        }
        let raw_entry = *block;

        let mut m = ChainMeters { expander_in_db: -90.0, compressor_in_db: -90.0, ..Default::default() };
        let need_wet = !s.bypass || !self.was_bypass;
        if !s.bypass && self.was_bypass {
            // Returning from bypass: flush stale delay lines / filter state so no old ghost audio leaks out.
            self.aec.reset_state();
            self.dc.reset();
            self.ns.reset_buffers();
            self.declick.reset_state();
            self.spectral.reset_state();
            self.hp.reset_state();
            self.voiceprint.reset_state();
            self.exp.reset_state();
            self.de.reset_state();
            self.eq.reset_state();
            self.comp.reset_state();
            self.voice_fx.reset_state();
            self.lim.reset_state();
        }

        // Stage -1: Acoustic Echo Canceller BEFORE input_gain_db (keeps acoustic echo path gain
        // invariant to digital Input Gain slider changes; 0 CPU when disabled or no reference).
        if need_wet {
            if s.aec.enabled {
                if let Some(ref_blk) = aec_ref {
                    self.aec.process(block, ref_blk, &s.aec);
                    m.aec_erle_db = self.aec.erle_db;
                } else if self.aec.is_running() {
                    self.aec.disable_or_fade_out(block);
                    m.aec_erle_db = self.aec.erle_db;
                }
            } else if self.aec.is_running() {
                if let Some(ref_blk) = aec_ref {
                    self.aec.process(block, ref_blk, &s.aec);
                } else {
                    self.aec.disable_or_fade_out(block);
                }
                m.aec_erle_db = self.aec.erle_db;
            }
        } else if self.aec.is_running() {
            self.aec.reset_state();
        }

        // Smooth input gain ramp (click-free gain slider drags) applied identically to wet & dry_chain
        let in_g0 = self.last_in_gain;
        let in_g1 = db_to_lin(s.input_gain_db);
        self.last_in_gain = in_g1;
        let mut dry_chain = [0.0f32; BLOCK];
        for i in 0..BLOCK {
            let g = in_g0 + (in_g1 - in_g0) * (i as f32 * inv);
            dry_chain[i] = raw_entry[i] * g;
            block[i] *= g;
        }
        let mut light_buf = dry_chain;

        if need_wet {
            // Strip any USB ADC DC offset on the wet path before neural denoisers, Noise-Print, or dynamics.
            self.dc.process_block(block);
            light_buf = *block;
            let mut hit_heavy = false;
            let mut ran_voiceprint = false;
            for kind in s.order {
                let is_light_stage = matches!(kind, ModuleKind::NoiseSuppression | ModuleKind::HighPass);
                if !is_light_stage && !ran_voiceprint {
                    // Run target-speaker VoiceprintGate right after NoiseSuppression + HighPass
                    // and before Expander / De-Esser / EQ / Compressor / Limiter (0 CPU when off).
                    let vad_opt = (s.noise.enabled && self.ns.vad_valid).then_some(self.ns.vad);
                    let hpf_hz = if s.highpass.enabled { s.highpass.freq } else { 0.0 };
                    self.voiceprint
                        .process(block, &s.voiceprint, vad_opt, s.input_gain_db, hpf_hz);
                    m.voiceprint_match = self.voiceprint.match_prob;
                    m.voiceprint_red_db = self.voiceprint.reduction_db;
                    ran_voiceprint = true;
                }

                if kind == ModuleKind::Limiter {
                    // Run opt-in Creative Voice FX right before the Limiter so the brick-wall
                    // ceiling always protects output level (0 CPU when Voice FX is off).
                    self.voice_fx.process(block, &s.voice_fx);
                }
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

                if is_light_stage {
                    if !hit_heavy {
                        light_buf = *block;
                    }
                } else if now_on || prev_on {
                    hit_heavy = true;
                }
            }
            if !ran_voiceprint {
                let vad_opt = (s.noise.enabled && self.ns.vad_valid).then_some(self.ns.vad);
                let hpf_hz = if s.highpass.enabled { s.highpass.freq } else { 0.0 };
                self.voiceprint
                    .process(block, &s.voiceprint, vad_opt, s.input_gain_db, hpf_hz);
                m.voiceprint_match = self.voiceprint.match_prob;
                m.voiceprint_red_db = self.voiceprint.reduction_db;
            }
        } else {
            for kind in ModuleKind::ALL {
                self.was_enabled[mod_idx(kind)] = s.is_enabled(kind);
            }
        }

        // Track active-speech loudness ratio between dry (post-input-gain) and processed wet output
        // so Loudness-Matched Bypass compensates level honestly without boosting silence.
        if !s.bypass && !s.muted {
            let mut dry_sq = 0.0f32;
            let mut wet_sq = 0.0f32;
            for i in 0..BLOCK {
                dry_sq += dry_chain[i] * dry_chain[i];
                wet_sq += block[i] * block[i];
            }
            let dry_p = dry_sq / BLOCK as f32;
            let wet_p = wet_sq / BLOCK as f32;
            let speech_active = if s.noise.enabled && self.ns.vad_valid {
                self.ns.vad >= 0.45 && dry_p > 1e-6 && wet_p > 1e-6
            } else {
                dry_p > 1e-5 && wet_p > 1e-5
            };
            if speech_active {
                if self.bypass_dry_pow <= 1e-10 {
                    self.bypass_dry_pow = dry_p;
                    self.bypass_wet_pow = wet_p;
                } else {
                    self.bypass_dry_pow = self.bypass_dry_pow * 0.94 + dry_p * 0.06;
                    self.bypass_wet_pow = self.bypass_wet_pow * 0.94 + wet_p * 0.06;
                }
                let raw_db = 10.0 * ((self.bypass_wet_pow + 1e-12) / (self.bypass_dry_pow + 1e-12)).log10();
                let target_db = if raw_db.is_finite() { raw_db.clamp(-18.0, 18.0) } else { 0.0 };
                self.bypass_match_db = self.bypass_match_db * 0.85 + target_db * 0.15;
            }
        }
        m.bypass_match_db = if s.loudness_matched_bypass {
            self.bypass_match_db
        } else {
            0.0
        };

        // Build optionally loudness-matched dry signal for Bypass
        let match_target = if s.loudness_matched_bypass {
            db_to_lin(self.bypass_match_db)
        } else {
            1.0
        };
        let bm0 = self.last_bypass_match_lin;
        let bm1 = match_target;
        self.last_bypass_match_lin = bm1;
        let mut dry_bypass = dry_chain;
        if s.loudness_matched_bypass || (bm0 - 1.0).abs() > 0.001 {
            let ceil = db_to_lin(-0.3);
            for (i, slot) in dry_bypass.iter_mut().enumerate() {
                let mg = bm0 + (bm1 - bm0) * (i as f32 * inv);
                *slot = soft_clip_ceiling(*slot * mg, ceil);
            }
        }

        // Bypass crossfade (kept identically aligned on both main output and light secondary tap)
        if s.bypass && !self.was_bypass {
            let wet = *block;
            crossfade(block, &wet, &dry_bypass);
            let light_wet = light_buf;
            crossfade(&mut light_buf, &light_wet, &dry_chain);
        } else if !s.bypass && self.was_bypass {
            let wet = *block;
            crossfade(block, &dry_bypass, &wet);
            let light_wet = light_buf;
            crossfade(&mut light_buf, &dry_chain, &light_wet);
        } else if s.bypass {
            *block = dry_bypass;
            light_buf = dry_chain;
        }
        self.was_bypass = s.bypass;

        // "Speaking while muted" speech/VAD detector (output stays 100% muted below).
        // Uses live neural VAD when available, or a lightweight 150-3200 Hz post-HPF vocal
        // sustain detector (ignoring brief keyboard clicks) when denoiser/chain is bypassed.
        if s.muted {
            if !s.bypass && s.noise.enabled && self.ns.vad_valid {
                self.mute_speech_blocks = 0;
                m.muted_vad = self.ns.vad.clamp(0.0, 1.0);
            } else {
                let mut probe = dry_chain;
                self.mute_dc.process_block(&mut probe);
                let mut vocal_sq = 0.0f32;
                for &x in &probe {
                    let v = self.mute_lp.process(self.mute_hp.process(x));
                    vocal_sq += v * v;
                }
                let vocal_db = lin_to_db((vocal_sq / BLOCK as f32).sqrt());
                if vocal_db > -42.0 {
                    self.mute_speech_blocks = self.mute_speech_blocks.saturating_add(1).min(20);
                } else {
                    self.mute_speech_blocks = self.mute_speech_blocks.saturating_sub(2);
                }
                m.muted_vad = if self.mute_speech_blocks >= 4 {
                    ((vocal_db + 46.0) / 16.0).clamp(0.0, 1.0)
                } else {
                    0.0
                };
            }
        } else {
            self.mute_speech_blocks = 0;
            m.muted_vad = 0.0;
        }

        // Smooth output gain + click-free mute ramp + transparent soft-clip ceiling guard
        let prev_muted = self.was_muted;
        let out_g0 = self.last_out_gain * if prev_muted { 0.0 } else { 1.0 };
        let out_g1 = db_to_lin(s.output_gain_db) * if s.muted { 0.0 } else { 1.0 };
        self.last_out_gain = db_to_lin(s.output_gain_db);
        self.was_muted = s.muted;

        let lim_protecting = !s.bypass && s.limiter.enabled;
        let out_ceiling = if lim_protecting {
            db_to_lin(s.limiter.ceiling_db.min(0.0)).min(1.0)
        } else {
            db_to_lin(-0.1)
        };
        for (i, x) in block.iter_mut().enumerate() {
            let g = out_g0 + (out_g1 - out_g0) * (i as f32 * inv);
            // When the look-ahead True-Peak Limiter is active and Output Gain <= 0 dB, keep
            // audio bit-exact linear right up to -0.1 dB below ceiling so clean peaks are never
            // unnecessarily waveshaped; engage the full -1.5 dB soft knee only on post-gain boosts
            // or when the limiter is off.
            let knee = if lim_protecting && g <= 1.001 { 0.988_553_1 } else { 0.841_395_14 };
            *x = soft_clip_ceiling_with_knee(*x * g, out_ceiling, knee);
        }

        if let Some(tap) = light_tap_out.as_mut() {
            let tap_g0 = if prev_muted { 0.0 } else { 1.0 };
            let tap_g1 = if s.muted { 0.0 } else { 1.0 };
            let tap_ceiling = db_to_lin(-0.1);
            for (i, slot) in tap.iter_mut().enumerate() {
                let g = tap_g0 + (tap_g1 - tap_g0) * (i as f32 * inv);
                *slot = soft_clip_ceiling(light_buf[i] * g, tap_ceiling);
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
// Streaming windowed-sinc resampler (32/48 taps, 256 interpolated phases, Kaiser beta=7.5).
// Uses 32 taps normally and 48 taps automatically when downsampling > 1.5x (96/192 -> 48 kHz).
// Adaptive instances allow tiny ratio nudges for clock-drift compensation.
// ---------------------------------------------------------------------------
const RS_TAPS_STD: usize = 32;
const RS_TAPS_WIDE: usize = 48;
const RS_TAPS_ULTRA: usize = 96;
const RS_PHASES: usize = 256;
const RS_KAISER_BETA: f64 = 7.5;

/// Zeroth-order modified Bessel function of the first kind `I_0(x)` via exact power series.
fn bessel_i0(x: f64) -> f64 {
    let half_x = 0.5 * x;
    let mut sum = 1.0f64;
    let mut t = 1.0f64;
    for k in 1..=32 {
        t *= half_x / k as f64;
        let term = t * t;
        sum += term;
        if term < 1e-16 * sum {
            break;
        }
    }
    sum
}

pub struct Resampler {
    nominal: f64,
    step: f64,
    pos: f64,
    taps: usize,
    half: usize,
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
        let taps = if nominal > 2.5 {
            RS_TAPS_ULTRA
        } else if nominal > 1.5 {
            RS_TAPS_WIDE
        } else {
            RS_TAPS_STD
        };
        let half = taps / 2;
        if passthrough {
            return Self {
                nominal,
                step: nominal,
                pos: 0.0,
                taps,
                half,
                hist: Vec::new(),
                table: Vec::new(),
                passthrough: true,
            };
        }
        // Normalized cutoff (1.0 = input Nyquist); scale by out/in when downsampling for >80 dB stopband rejection.
        let cutoff = (1.0 / nominal).min(1.0) * 0.94;
        let inv_i0_beta = 1.0 / bessel_i0(RS_KAISER_BETA);
        let mut table = vec![0f32; (RS_PHASES + 1) * taps];
        let mut vals = [0f64; RS_TAPS_ULTRA];
        let half_w = half as f64 - 0.5;
        for p in 0..=RS_PHASES {
            let frac = p as f64 / RS_PHASES as f64;
            let row = &mut table[p * taps..(p + 1) * taps];
            let mut sum = 0.0f64;
            for (k, v) in vals[..taps].iter_mut().enumerate() {
                let t = k as f64 + 1.0 - half as f64 - frac;
                if t.abs() > half_w {
                    *v = 0.0;
                    continue;
                }
                let x = std::f64::consts::PI * cutoff * t;
                let sinc = if x.abs() < 1e-9 { 1.0 } else { x.sin() / x };
                let u = (t / half_w).clamp(-1.0, 1.0);
                let rad = (1.0 - u * u).max(0.0).sqrt();
                let w = bessel_i0(RS_KAISER_BETA * rad) * inv_i0_beta;
                *v = cutoff * sinc * w;
                sum += *v;
            }
            for (r, v) in row.iter_mut().zip(vals[..taps].iter()) {
                *r = (*v / sum.max(1e-9)) as f32;
            }
        }
        let mut hist = Vec::with_capacity(32_768);
        hist.resize(half - 1, 0.0);
        Self { nominal, step: nominal, pos: (half - 1) as f64, taps, half, hist, table, passthrough: false }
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
        let taps = self.taps;
        let half = self.half;
        self.hist.extend_from_slice(input);
        while (self.pos as usize) + half < self.hist.len() {
            let i = self.pos as usize;
            let frac = self.pos - i as f64;
            let pf = frac * RS_PHASES as f64;
            let p = (pf as usize).min(RS_PHASES - 1);
            let t = (pf - p as f64) as f32;
            let r0 = &self.table[p * taps..(p + 1) * taps];
            let r1 = &self.table[(p + 1) * taps..(p + 2) * taps];
            let src = &self.hist[i + 1 - half..i + 1 + half];
            let mut acc = 0f32;
            for k in 0..taps {
                acc += src[k] * (r0[k] + (r1[k] - r0[k]) * t);
            }
            out.push(acc);
            self.pos += self.step;
        }
        let consumed = (self.pos as usize).saturating_sub(half - 1).min(self.hist.len());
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
    #[allow(dead_code)]
    pub detected_whine_hz: [f32; 3],
    #[allow(dead_code)]
    pub rt60_est_ms: Option<f32>,
    #[allow(dead_code)]
    pub prox_ratio_db: Option<f32>,
    pub voice_f0_hz: Option<f32>,
    pub plosives_detected: bool,
    pub sibilance_hz: Option<f32>,
    pub mud_ratio_db: f32,
    pub harsh_peak_db: f32,
    pub voice_spread_db: f32,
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
            target.limiter.true_peak = self.proposed.limiter.true_peak;
            target.limiter.soft_clip_enabled = self.proposed.limiter.soft_clip_enabled;
            target.limiter.soft_clip_drive_db = self.proposed.limiter.soft_clip_drive_db;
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
            target.deesser.shelf_mode = self.proposed.deesser.shelf_mode;
            target.deesser.debreath_enabled = self.proposed.deesser.debreath_enabled;
            target.deesser.debreath_amount = self.proposed.deesser.debreath_amount;
            target.eq.enabled = self.proposed.eq.enabled;
            target.eq.bands = self.proposed.eq.bands;
            target.eq.clarity_enabled = self.proposed.eq.clarity_enabled;
            target.eq.clarity = self.proposed.eq.clarity;
            target.eq.sub_bass_enabled = self.proposed.eq.sub_bass_enabled;
            target.eq.sub_bass = self.proposed.eq.sub_bass;
        }
        target.sanitize();
    }
}

/// Compute a 150–3500 Hz vocal-band speech-trigger threshold from the settled quiet room clip
/// so 50/60 Hz mains hum or sub-100 Hz fan rumble never inflates the Auto-Calibrate voice trigger.
pub fn estimate_voice_trigger_thresh(raw_quiet: &[f32]) -> f32 {
    let settled = if raw_quiet.len() > CALIB_SETTLE_SAMPLES + 1024 {
        &raw_quiet[CALIB_SETTLE_SAMPLES..]
    } else {
        raw_quiet
    };
    let mut hp1 = Biquad::default();
    hp1.highpass(150.0, 0.541_196_1);
    let mut hp2 = Biquad::default();
    hp2.highpass(150.0, 1.306_563);
    let mut lp = Biquad::default();
    lp.lowpass(3500.0, std::f32::consts::FRAC_1_SQRT_2);
    let mut frame_rms: Vec<f32> = Vec::with_capacity(settled.len() / 1024);
    for chunk in settled.as_chunks::<1024>().0 {
        let mut sq = 0.0f64;
        for &x in chunk {
            let s = if x.is_finite() { x } else { 0.0 };
            let y = lp.process(hp2.process(hp1.process(s))) as f64;
            sq += y * y;
        }
        frame_rms.push((sq / 1024.0).sqrt() as f32);
    }
    if frame_rms.is_empty() {
        return db_to_lin(-58.0);
    }
    frame_rms.sort_by(|a, b| a.total_cmp(b));
    let q_rms = percentile_sorted(&frame_rms, 75, 100);
    (q_rms * db_to_lin(6.0)).clamp(db_to_lin(-58.0), db_to_lin(-24.0))
}

/// Lightweight 2x-decimated (24 kHz) YIN pitch estimator for accurate vocal fundamental `F0`
/// (`65..=300 Hz`, <0.5 Hz parabolic precision, immune to coarse FFT bin spacing & octave errors).
fn estimate_frame_f0_yin(frame: &[f32], dc: f32) -> Option<f32> {
    if frame.len() < 2048 {
        return None;
    }
    // 2x box-decimate 48 kHz -> 24 kHz (1024 samples = 42.67 ms, covers >2.7 cycles at 65 Hz)
    const DS_RATE: f32 = 24_000.0;
    const W: usize = 512;
    const TAU_MIN: usize = 80;  // 300 Hz
    const TAU_MAX: usize = 370; // ~64.9 Hz
    let mut x = [0.0f32; 1024];
    for i in 0..1024 {
        x[i] = 0.5 * ((frame[2 * i] - dc) + (frame[2 * i + 1] - dc));
    }
    let mut d = [0.0f32; TAU_MAX + 2];
    let mut cmnd = [1.0f32; TAU_MAX + 2];
    let mut run_sum = 0.0f64;
    for tau in 1..=(TAU_MAX + 1) {
        let mut acc = 0.0f64;
        for j in 0..W {
            let diff = (x[j] - x[j + tau]) as f64;
            acc += diff * diff;
        }
        d[tau] = acc as f32;
        run_sum += acc;
        cmnd[tau] = if run_sum > 1e-12 {
            (acc * tau as f64 / run_sum) as f32
        } else {
            1.0
        };
    }
    // First local minimum below the YIN aperiodicity threshold (0.18) prevents 2*F0 octave errors
    let mut best_tau: Option<usize> = None;
    let mut tau = TAU_MIN;
    while tau <= TAU_MAX {
        if cmnd[tau] < 0.18 {
            while tau < TAU_MAX && cmnd[tau + 1] < cmnd[tau] {
                tau += 1;
            }
            best_tau = Some(tau);
            break;
        }
        tau += 1;
    }
    let t0 = best_tau?;
    // Parabolic sub-lag refinement for <0.5 Hz accuracy
    let y_m = cmnd[t0 - 1];
    let y_0 = cmnd[t0];
    let y_p = cmnd[t0 + 1];
    let denom = y_m - 2.0 * y_0 + y_p;
    let delta = if denom.abs() > 1e-12 {
        (0.5 * (y_m - y_p) / denom).clamp(-0.5, 0.5)
    } else {
        0.0
    };
    let f0 = DS_RATE / (t0 as f32 + delta);
    (65.0..=300.0).contains(&f0).then_some(f0)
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

/// Estimate room reverberation time (RT60 in ms) from voiced-to-silence syllable offsets
/// in `raw_voice` using a 10 ms / 5 ms-hop DC-removed RMS envelope and least-squares decay fit.
fn estimate_post_syllable_rt60_ms(raw_voice: &[f32], voice_db: f32, noise_db: f32) -> Option<f32> {
    const WIN: usize = 480; // 10 ms @ 48 kHz
    const HOP: usize = 240; // 5 ms @ 48 kHz
    const HOP_MS: f32 = 5.0;
    if raw_voice.len() < WIN + HOP * 6 {
        return None;
    }
    let mut env_db = Vec::with_capacity((raw_voice.len() - WIN) / HOP + 1);
    let mut pos = 0;
    while pos + WIN <= raw_voice.len() {
        let fr = &raw_voice[pos..pos + WIN];
        let dc = fr.iter().copied().sum::<f32>() / WIN as f32;
        let sq = fr.iter().map(|&x| { let d = x - dc; d * d }).sum::<f32>();
        env_db.push(lin_to_db((sq / WIN as f32).sqrt()));
        pos += HOP;
    }
    let peak_min = (voice_db - 6.0).max(noise_db + 12.0);
    let floor_stop = noise_db + 4.0;
    let mut rt60s = Vec::new();
    let mut i = 0usize;
    while i + 2 < env_db.len() {
        if env_db[i] >= peak_min && env_db[i + 1] < env_db[i] - 0.5 {
            let max_end = (i + 120).min(env_db.len() - 1); // up to 600 ms tail
            let mut end = i;
            let mut min_seen = env_db[i];
            for (j, &lvl) in env_db.iter().enumerate().take(max_end + 1).skip(i + 1) {
                if lvl > min_seen + 2.0 || lvl >= env_db[i] - 0.5 {
                    break;
                }
                end = j;
                if lvl <= floor_stop {
                    break;
                }
                min_seen = min_seen.min(lvl);
            }
            let start_lvl = env_db[i];
            let end_lvl = env_db[end].max(floor_stop);
            if end >= i + 2 && (start_lvl - end_lvl) >= 8.0 {
                // Least-squares linear fit of level (dB) vs time (ms) across decay segment
                let n = (end - i + 1) as f64;
                let mut sum_t = 0.0f64;
                let mut sum_y = 0.0f64;
                let mut sum_tt = 0.0f64;
                let mut sum_ty = 0.0f64;
                for (step, &raw_y) in env_db[i..=end].iter().enumerate() {
                    let t = step as f64 * HOP_MS as f64;
                    let y = raw_y.max(floor_stop) as f64;
                    sum_t += t;
                    sum_y += y;
                    sum_tt += t * t;
                    sum_ty += t * y;
                }
                let denom = n * sum_tt - sum_t * sum_t;
                if denom > 1e-6 {
                    let slope_db_per_ms = (n * sum_ty - sum_t * sum_y) / denom;
                    if slope_db_per_ms < -0.025 {
                        let rt60 = (-60.0 / slope_db_per_ms) as f32;
                        rt60s.push(rt60.clamp(80.0, 1200.0));
                    }
                }
                i = end + 1;
                continue;
            }
        }
        i += 1;
    }
    if rt60s.is_empty() {
        None
    } else {
        Some(median_of(&mut rt60s))
    }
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
    //    plus surgical 0 ms tonal whine notch extraction (200..=12000 Hz).
    const HUM_FFT: usize = 16_384;
    let mut detected_hum = HumFilter::Off;
    let mut detected_hum_harmonics: u8 = 3;
    let mut detected_whine_hz = [0.0f32; 3];
    let mut total_distinct_whines = 0usize;
    let mut residual_noise_db = noise_db;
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
            if s60 >= s50 && s60 >= 10.0 {
                detected_hum = HumFilter::Hz60;
                detected_hum_harmonics = h60;
            } else if s50 > s60 && s50 >= 10.0 {
                detected_hum = HumFilter::Hz50;
                detected_hum_harmonics = h50;
            }

            // Scan 200..=12000 Hz for sharp steady tonal whine peaks (GPU coil whine, 1 kHz USB power whine,
            // fan bearing tones) to route into 0 ms surgical HighPass notches instead of 10.67 ms STFT.
            let lo_b = (200.0 / bin_hz).ceil() as usize;
            let hi_b = ((12_000.0 / bin_hz).floor() as usize).min(avg_mag.len().saturating_sub(6));
            let mut whine_cands: Vec<(f32, f32)> = Vec::new(); // (score, hz)
            for b in lo_b..hi_b {
                let raw_hz = b as f32 * bin_hz;
                // Exclude lower 50/60 Hz hum harmonics (up to 4th harmonic <= 250 Hz) while keeping
                // higher frequencies like 1000 Hz USB whine catchable even on 50 Hz mains grids.
                if let Some(hb) = detected_hum.base_hz() {
                    if raw_hz <= hb * 4.2 {
                        let rem = raw_hz % hb;
                        if rem < 8.0 || (hb - rem) < 8.0 {
                            continue;
                        }
                    }
                }
                if avg_mag[b] > db_to_lin(-58.0) && avg_mag[b] >= avg_mag[b - 1] && avg_mag[b] >= avg_mag[b + 1] {
                    let (prom, peak_db) = tonal_prominence_db(&avg_mag, bin_hz, raw_hz);
                    if prom >= 13.0 {
                        // Parabolic peak interpolation for sub-bin accuracy
                        let m0 = avg_mag[b - 1];
                        let m1 = avg_mag[b];
                        let m2 = avg_mag[b + 1];
                        let denom = m0 - 2.0 * m1 + m2;
                        let delta = if denom.abs() > 1e-12 {
                            (0.5 * (m0 - m2) / denom).clamp(-0.5, 0.5)
                        } else {
                            0.0
                        };
                        let exact_hz = ((b as f32 + delta) * bin_hz).clamp(200.0, 12_000.0);
                        whine_cands.push((peak_db + 0.5 * prom, exact_hz));
                    }
                }
            }
            whine_cands.sort_by(|a, b| b.0.total_cmp(&a.0));
            let mut picked: Vec<f32> = Vec::new();
            for &(_, hz) in &whine_cands {
                let min_sep = (hz * 0.04).max(35.0);
                if picked.iter().all(|&p_hz| (p_hz - hz).abs() >= min_sep) {
                    total_distinct_whines += 1;
                    if picked.len() < 3 {
                        picked.push(hz.round());
                    }
                }
            }
            picked.sort_by(|a, b| a.total_cmp(b));
            for (slot, &hz) in detected_whine_hz.iter_mut().zip(picked.iter()) {
                *slot = hz;
            }

            // Estimate residual broadband room noise floor after removing detected hum + whine lines
            // so narrowband tonal whine alone doesn't force 10.67 ms STFT Noise-Print unnecessarily.
            let mut total_pow = 0.0f64;
            let mut res_pow = 0.0f64;
            for (b, &m) in avg_mag.iter().enumerate().skip(1) {
                let p2 = (m as f64) * (m as f64);
                total_pow += p2;
                let hz = b as f32 * bin_hz;
                let mut notched = false;
                if let Some(hb) = detected_hum.base_hz() {
                    for h in 1..=detected_hum_harmonics {
                        if (hz - hb * h as f32).abs() <= 12.0 {
                            notched = true;
                            break;
                        }
                    }
                }
                if !notched {
                    for &whz in &detected_whine_hz {
                        if whz > 0.0 && (hz - whz).abs() <= (whz * 0.035).max(15.0) {
                            notched = true;
                            break;
                        }
                    }
                }
                if !notched {
                    res_pow += p2;
                }
            }
            if total_pow > 1e-18 {
                let ratio = (res_pow / total_pow).clamp(1e-6, 1.0);
                residual_noise_db = (noise_db + 10.0 * ratio.log10() as f32).clamp(-80.0, noise_db);
            }
        }
    }
    let recommend_noise_print = noise_profile.is_some() && (residual_noise_db > -55.0 || total_distinct_whines > 3);

    // 4. Quiet-Room 2048-pt LTAS Noise Baseline (for Noise-Subtracted Auto-EQ)
    let win2k: Vec<f32> = (0..FFT_SIZE)
        .map(|i| 0.5 * (1.0 - (std::f32::consts::TAU * i as f32 / (FFT_SIZE - 1) as f32).cos()))
        .collect();
    let mut re = vec![0.0f32; FFT_SIZE];
    let mut im = vec![0.0f32; FFT_SIZE];
    let scale2k = 4.0 / FFT_SIZE as f32;
    let bin2k_hz = SAMPLE_RATE / FFT_SIZE as f32;

    let band_pow_of = |lo_hz: f32, hi_hz: f32, re: &[f32], im: &[f32]| -> f32 {
        let b0 = ((lo_hz / bin2k_hz).floor() as usize).max(1);
        let b1 = ((hi_hz / bin2k_hz).ceil() as usize).min(FFT_SIZE / 2 - 1);
        let mut e = 0.0f32;
        for k in b0..=b1 {
            let m = (re[k] * re[k] + im[k] * im[k]).sqrt() * scale2k;
            e += m * m;
        }
        e * 0.5
    };

    let mut q_low_p = 0.0f64;
    let mut q_mud_p = 0.0f64;
    let mut q_mid_p = 0.0f64;
    let mut q_pres_p = 0.0f64;
    let mut q_air_p = 0.0f64;
    let mut q_frames = 0usize;
    let mut qpos = 0;
    while qpos + FFT_SIZE <= quiet.len() {
        let fr = &quiet[qpos..qpos + FFT_SIZE];
        let dc = fr.iter().copied().sum::<f32>() / FFT_SIZE as f32;
        for i in 0..FFT_SIZE {
            re[i] = (fr[i] - dc) * win2k[i];
            im[i] = 0.0;
        }
        fft_in_place(&mut re, &mut im);
        q_low_p += band_pow_of(100.0, 220.0, &re, &im) as f64;
        q_mud_p += band_pow_of(220.0, 450.0, &re, &im) as f64;
        q_mid_p += band_pow_of(500.0, 2000.0, &re, &im) as f64;
        q_pres_p += band_pow_of(2000.0, 4500.0, &re, &im) as f64;
        q_air_p += band_pow_of(7500.0, 14_000.0, &re, &im) as f64;
        q_frames += 1;
        qpos += FFT_SIZE / 2;
    }
    let (noise_low_pow, noise_mud_pow, noise_mid_pow, noise_pres_pow, noise_air_pow) = if q_frames > 0 {
        let inv = 1.0 / q_frames as f64;
        (
            (q_low_p * inv) as f32,
            (q_mud_p * inv) as f32,
            (q_mid_p * inv) as f32,
            (q_pres_p * inv) as f32,
            (q_air_p * inv) as f32,
        )
    } else {
        (0.0, 0.0, 0.0, 0.0, 0.0)
    };

    // 5. Active Speech Time-Domain + 2048-pt Spectral Voice Analysis
    let speech_gate_db = (noise_db + 5.0).max(-62.0);

    let mut voice_rms_dbs: Vec<f32> = Vec::new();
    let mut voice_peak_dbs: Vec<f32> = Vec::new();
    let mut f0_samples: Vec<f32> = Vec::new();
    let mut sib_levels_db: Vec<f32> = Vec::new();
    let mut mud_diffs_db: Vec<f32> = Vec::new();
    let mut harsh_excess_dbs: Vec<f32> = Vec::new();
    let mut prox_diffs_db: Vec<f32> = Vec::new();
    let mut ltas_low_diffs: Vec<f32> = Vec::new();
    let mut ltas_mud_diffs: Vec<f32> = Vec::new();
    let mut ltas_pres_diffs: Vec<f32> = Vec::new();
    let mut ltas_air_diffs: Vec<f32> = Vec::new();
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
            let a = d.abs();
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
                lin_to_db(band_pow_of(lo_hz, hi_hz, re, im).sqrt())
            };
            let clean_band_db = |lo_hz: f32, hi_hz: f32, noise_p: f32, re: &[f32], im: &[f32]| -> f32 {
                let p = band_pow_of(lo_hz, hi_hz, re, im);
                let clean = (p - noise_p * 0.90).max(p * 0.05);
                lin_to_db(clean.sqrt())
            };

            let sub_low_db = band_rms_db(30.0, 150.0, &re, &im);
            let prox_low_db = clean_band_db(100.0, 250.0, noise_low_pow, &re, &im);
            let low_body_db = clean_band_db(100.0, 220.0, noise_low_pow, &re, &im);
            let body_db = band_rms_db(150.0, 1500.0, &re, &im);
            let mud_db = clean_band_db(220.0, 450.0, noise_mud_pow, &re, &im);
            let mid_db = band_rms_db(500.0, 1500.0, &re, &im);
            let prox_mid_db = clean_band_db(500.0, 2000.0, noise_mid_pow, &re, &im);
            let pres_db = clean_band_db(2000.0, 4500.0, noise_pres_pow, &re, &im);
            let sib_db = band_rms_db(4500.0, 10_500.0, &re, &im);
            let air_db = clean_band_db(7500.0, 14_000.0, noise_air_pow, &re, &im);

            // Plosive air-blast burst check
            let low_excess = sub_low_db - mid_db;
            if sub_low_db > -28.0 && low_excess >= 7.0 {
                plosive_strong += 1;
            } else if sub_low_db > -30.0 && low_excess >= 5.0 {
                plosive_moderate += 1;
            }

            // Voiced frames: track YIN vocal fundamental F0, room mud, harsh resonance, proximity & LTAS
            if body_db > -46.0 && body_db > sib_db + 3.0 {
                mud_diffs_db.push(mud_db - pres_db);
                if prox_mid_db > (residual_noise_db + 6.0).max(-65.0) {
                    prox_diffs_db.push(prox_low_db - prox_mid_db);
                    ltas_low_diffs.push(low_body_db - prox_mid_db);
                    ltas_mud_diffs.push(mud_db - prox_mid_db);
                    ltas_pres_diffs.push(pres_db - prox_mid_db);
                    ltas_air_diffs.push(air_db - prox_mid_db);
                }

                // Scan 1.0–4.8 kHz ear-fatigue zone for narrowband harsh room-ring peaks
                // sticking sharply above local spectral neighbors (requires broadband speech context)
                let h_lo = ((1000.0 / bin2k_hz).round() as usize).max(12);
                let h_hi = ((4800.0 / bin2k_hz).round() as usize).min(FFT_SIZE / 2 - 12);
                let mut frame_harsh = 0.0f32;
                let mut band_mags = [0.0f32; 220];
                let n_h = (h_hi + 10).min(FFT_SIZE / 2 - 1);
                for k in (h_lo - 10)..=n_h {
                    if k < band_mags.len() {
                        band_mags[k] = (re[k] * re[k] + im[k] * im[k]).sqrt() * scale2k;
                    }
                }
                let harsh_min_mag = db_to_lin((f_rms_db - 22.0).max(-56.0));
                for k in h_lo..=h_hi.min(band_mags.len().saturating_sub(11)) {
                    let m = band_mags[k];
                    if m > harsh_min_mag && m >= band_mags[k - 1] && m >= band_mags[k + 1] {
                        let nb_p = (band_mags[k - 6].powi(2)
                            + band_mags[k - 8].powi(2)
                            + band_mags[k - 10].powi(2)
                            + band_mags[k + 6].powi(2)
                            + band_mags[k + 8].powi(2)
                            + band_mags[k + 10].powi(2))
                            / 6.0;
                        // Only flag genuine resonance sitting atop vocal context (not pure synthetic silence floor)
                        if nb_p > 1e-9 {
                            let excess = 10.0 * ((m * m) / nb_p).log10();
                            if excess > frame_harsh {
                                frame_harsh = excess;
                            }
                        }
                    }
                }
                harsh_excess_dbs.push(frame_harsh);

                if let Some(f0) = estimate_frame_f0_yin(fr, dc) {
                    f0_samples.push(f0);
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
    // Broadband SNR after surgical 0 ms hum & whine notches — prevents a single USB whine peak
    // from making a quiet close XLR dynamic mic look like a noisy far-field mic.
    let eff_snr_db = (voice_db - residual_noise_db).max(0.0);
    let hardware_clipped = raw_clip_consec_hit || raw_clip_count >= 8;
    let rt60_est_ms = estimate_post_syllable_rt60_ms(raw_voice, voice_db, residual_noise_db);
    let prox_ratio_db = (!prox_diffs_db.is_empty()).then(|| median_of(&mut prox_diffs_db));

    // Combined acoustic distance score using amplitude, post-notch SNR, low-to-mid proximity ratio
    // (100-250 Hz vs 500-2000 Hz), and post-syllable room decay tail (`rt60_est_ms`) so
    // quiet close dynamic XLR mics (like Shure SM7B) are never misclassified as "Far".
    let mut dist_score = if voice_db > -24.0 {
        1.5f32
    } else if voice_db >= -34.0 {
        0.0
    } else {
        -1.5
    };
    if eff_snr_db >= 30.0 {
        dist_score += 1.8;
    } else if eff_snr_db >= 24.0 {
        dist_score += 0.6;
    } else if eff_snr_db < 18.0 {
        dist_score -= 1.4;
    } else if eff_snr_db < 22.0 {
        dist_score -= 0.6;
    }
    if let Some(pr) = prox_ratio_db {
        if pr >= 4.0 {
            dist_score += 1.0;
        } else if pr >= 1.5 {
            dist_score += 0.4;
        } else if pr <= -2.0 {
            dist_score -= 1.0;
        }
    }
    if let Some(rt60) = rt60_est_ms {
        if rt60 >= 360.0 {
            dist_score -= 1.5;
        } else if rt60 >= 260.0 {
            dist_score -= 0.6;
        } else if rt60 <= 160.0 {
            dist_score += 1.0;
        }
    }
    let distance = if dist_score >= 1.2 {
        MicDistance::Close
    } else if dist_score <= -1.2 {
        MicDistance::Far
    } else {
        MicDistance::Desk
    };

    let plosives_detected = plosive_strong >= 1 || plosive_moderate >= 2;
    let voice_f0_hz = (f0_samples.len() >= 4).then(|| percentile_sorted(&f0_samples, 20, 100));
    let sibilance_hz = (sib_weight_sum > 0.0 && sib_levels_db.len() >= 2).then(|| {
        let raw_hz = (sib_weighted_hz / sib_weight_sum) as f32;
        ((raw_hz / 100.0).round() * 100.0).clamp(5000.0, 9500.0)
    });
    let mud_ratio_db = if mud_diffs_db.is_empty() { 0.0 } else { median_of(&mut mud_diffs_db) };
    harsh_excess_dbs.sort_by(|a, b| a.total_cmp(b));
    let harsh_peak_db = if harsh_excess_dbs.len() >= 4 {
        percentile_sorted(&harsh_excess_dbs, 70, 100)
    } else {
        0.0
    };
    let voice_spread_db = (percentile_sorted(&voice_rms_dbs, 90, 100)
        - percentile_sorted(&voice_rms_dbs, 20, 100))
        .max(0.0);
    let crest_db = (peak_db - voice_db).max(0.0);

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

    let adj_noise = (residual_noise_db + rec_gain).clamp(-80.0, -25.0);
    let adj_voice = (voice_db + rec_gain).clamp(-40.0, -6.0);

    // AI Denoiser & Room Cleanup
    let noisy_or_far = distance == MicDistance::Far || eff_snr_db < 22.0 || residual_noise_db > -52.0;
    proposed.noise.enabled = true;
    proposed.noise.engine = if noisy_or_far {
        DenoiserEngine::DeepFilterNet3
    } else {
        DenoiserEngine::RnNoise
    };
    proposed.noise.strength = 1.0;
    proposed.noise.max_reduction_db = if eff_snr_db < 16.0 {
        48.0
    } else if noisy_or_far {
        36.0
    } else if distance == MicDistance::Close && eff_snr_db >= 28.0 && residual_noise_db <= -56.0 {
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
    // Only enable Room De-Reverb when measured post-syllable decay tail actually warrants it
    // (or fall back to distance/SNR when no syllable pauses were captured).
    if let Some(rt60) = rt60_est_ms {
        proposed.noise.dereverb_enabled = rt60 >= 280.0;
        if proposed.noise.dereverb_enabled {
            proposed.noise.dereverb_amount = ((rt60 - 220.0) / 500.0).clamp(0.25, 0.65);
            proposed.noise.dereverb_decay_ms = (rt60 * 0.72).clamp(160.0, 600.0).round();
        }
    } else {
        proposed.noise.dereverb_enabled = distance == MicDistance::Far || eff_snr_db < 20.0;
        if proposed.noise.dereverb_enabled {
            proposed.noise.dereverb_amount = if distance == MicDistance::Far { 0.45 } else { 0.35 };
            proposed.noise.dereverb_decay_ms = 280.0;
        }
    }

    // Room Resonance / De-Harshness: auto-enable only when narrowband 1.0–4.8 kHz harsh ring is measured
    proposed.noise.deharsh_enabled = harsh_peak_db >= 9.0;
    if proposed.noise.deharsh_enabled {
        proposed.noise.deharsh_amount = ((harsh_peak_db - 6.5) / 10.0).clamp(0.25, 0.70);
    }

    // High-Pass, Hum Notch, Surgical Whine Notches (0 ms) & Dynamic De-Plosive
    proposed.highpass.enabled = true;
    proposed.highpass.steep = true;
    proposed.highpass.freq = match voice_f0_hz {
        Some(f0) => ((f0 * 0.72 / 5.0).round() * 5.0).clamp(55.0, 115.0),
        None => 85.0,
    };
    proposed.highpass.hum_filter = detected_hum;
    if detected_hum != HumFilter::Off {
        proposed.highpass.hum_harmonics = detected_hum_harmonics.clamp(1, 3);
    }
    proposed.highpass.whine_notches_hz = detected_whine_hz;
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
    proposed.expander.vad_assist = noisy_or_far;
    if noisy_or_far {
        proposed.expander.vad_assist_amount = 0.55;
    }

    // Compressor (crest- & spread-aware ratio/knee/attack/release), Upward Lift, Auto-Leveler & Soft-Clip Limiter
    proposed.compressor.enabled = true;
    proposed.compressor.threshold_db = (adj_voice - 4.0).clamp(-36.0, -12.0).round();
    if crest_db >= 15.0 || voice_spread_db >= 11.0 {
        proposed.compressor.ratio = 3.5;
        proposed.compressor.knee_db = 8.0;
        proposed.compressor.attack_ms = 4.0;
        proposed.compressor.release_ms = 120.0;
        proposed.compressor.rms_mix = 0.35;
    } else if crest_db <= 10.5 && voice_spread_db <= 7.0 {
        proposed.compressor.ratio = 2.4;
        proposed.compressor.knee_db = 6.0;
        proposed.compressor.attack_ms = 7.0;
        proposed.compressor.release_ms = 130.0;
        proposed.compressor.rms_mix = 0.50;
    } else {
        proposed.compressor.ratio = 3.0;
        proposed.compressor.knee_db = 6.0;
        proposed.compressor.attack_ms = 5.0;
        proposed.compressor.release_ms = 120.0;
        proposed.compressor.rms_mix = 0.40;
    }
    proposed.compressor.wet_mix = 1.0;
    proposed.compressor.auto_makeup = true;
    proposed.compressor.sc_hpf_hz = 100.0;
    proposed.compressor.leveler_enabled = distance != MicDistance::Close;
    if proposed.compressor.leveler_enabled {
        proposed.compressor.leveler_target_lufs = -16.0;
        proposed.compressor.leveler_max_boost_db = if distance == MicDistance::Far { 20.0 } else { 14.0 };
        proposed.compressor.leveler_max_cut_db = 12.0;
        proposed.compressor.leveler_speed = 0.45;
    }
    // VAD-Gated Upward Compression: lift quiet distant syllables or wide vocal dynamics gently
    proposed.compressor.upward_enabled = distance == MicDistance::Far || voice_spread_db >= 10.0;
    if proposed.compressor.upward_enabled {
        proposed.compressor.upward_amount = if distance == MicDistance::Far { 0.45 } else { 0.35 };
        proposed.compressor.upward_max_boost_db = if distance == MicDistance::Far { 8.0 } else { 6.0 };
    }
    proposed.limiter.true_peak = true;
    // Pre-Limiter Analog Soft Clipper: transparently shave spiky laughs/consonants on high-crest mics
    proposed.limiter.soft_clip_enabled = crest_db >= 14.0;
    if proposed.limiter.soft_clip_enabled {
        let drv = ((crest_db - 12.0) * 0.45).clamp(1.5, 3.5);
        proposed.limiter.soft_clip_drive_db = (drv * 2.0).round() * 0.5;
    }

    // De-Esser, Smart De-Breath, Vocal Clarity & Gentle Capped LTAS Auto-EQ (±3.5 dB max)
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
    // Voiced-only Sub-Harmonic Proximity Bass: add subtle chest warmth on thin or far-field mics
    let needs_prox_bass = prox_ratio_db.is_some_and(|p| p <= -1.5)
        || (distance == MicDistance::Far && prox_ratio_db.is_none_or(|p| p <= 0.5));
    proposed.eq.sub_bass_enabled = needs_prox_bass;
    if needs_prox_bass {
        proposed.eq.enabled = true;
        proposed.eq.sub_bass = if distance == MicDistance::Far { 0.32 } else { 0.25 };
    }

    if ltas_mud_diffs.len() >= 4 {
        let d_low = median_of(&mut ltas_low_diffs);
        let d_mud = median_of(&mut ltas_mud_diffs);
        let d_pres = median_of(&mut ltas_pres_diffs);
        let d_air = median_of(&mut ltas_air_diffs);

        let mut g_low = if d_low < -3.0 {
            ((-3.0 - d_low) * 0.45).clamp(0.0, 3.0)
        } else if d_low > 8.0 {
            -((d_low - 8.0) * 0.40).clamp(0.0, 3.0)
        } else {
            0.0
        };
        let mut g_mud = if d_mud > 4.5 {
            -((d_mud - 4.5) * 0.50).clamp(0.0, 3.5)
        } else {
            0.0
        };
        let mut g_pres = if d_pres < -10.0 {
            ((-10.0 - d_pres) * 0.45).clamp(0.0, 3.5)
        } else if d_pres > -1.0 {
            -((d_pres + 1.0) * 0.40).clamp(0.0, 3.0)
        } else {
            0.0
        };
        let mut g_air = if d_air < -19.0 {
            ((-19.0 - d_air) * 0.35).clamp(0.0, 2.5)
        } else {
            0.0
        };
        if proposed.eq.clarity_enabled {
            g_mud *= 0.5;
            g_pres *= 0.5;
        }
        let quant = |g: f32| (g.clamp(-3.5, 3.5) * 2.0).round() * 0.5;
        g_low = quant(g_low);
        g_mud = quant(g_mud);
        g_pres = quant(g_pres);
        g_air = quant(g_air);

        proposed.eq.bands = [
            EqBand { enabled: true, kind: BandKind::LowShelf, freq: 120.0, gain_db: g_low, q: 0.707, ..Default::default() },
            EqBand { enabled: true, kind: BandKind::Peak, freq: 300.0, gain_db: g_mud, q: 1.1, ..Default::default() },
            EqBand { enabled: true, kind: BandKind::Peak, freq: 1000.0, gain_db: 0.0, q: 1.0, ..Default::default() },
            EqBand { enabled: true, kind: BandKind::Peak, freq: 3500.0, gain_db: g_pres, q: 1.0, ..Default::default() },
            EqBand { enabled: true, kind: BandKind::HighShelf, freq: 10000.0, gain_db: g_air, q: 0.707, ..Default::default() },
        ];
        if g_low.abs() >= 0.5 || g_mud.abs() >= 0.5 || g_pres.abs() >= 0.5 || g_air.abs() >= 0.5 {
            proposed.eq.enabled = true;
        }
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
        detected_whine_hz,
        rt60_est_ms,
        prox_ratio_db,
        voice_f0_hz,
        plosives_detected,
        sibilance_hz,
        mud_ratio_db,
        harsh_peak_db,
        voice_spread_db,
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
            exp.process(&mut b, &s, None);
        }
        // 50 ms of quiet: still inside the 200 ms hold, so no reduction yet
        for _ in 0..5 {
            b.fill(db_to_lin(-60.0));
            exp.process(&mut b, &s, None);
        }
        assert!(exp.reduction_db > -1.0, "hold should keep expander open, got {}", exp.reduction_db);
        for _ in 0..30 {
            b.fill(db_to_lin(-60.0));
            exp.process(&mut b, &s, None);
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
            exp.process(&mut b, &s, None);
        }
        assert!(exp.reduction_db < -4.0, "closed gate should attenuate -33 dB noise, got {}", exp.reduction_db);

        // Trigger open above -30 dB
        for _ in 0..10 {
            b.fill(db_to_lin(-20.0));
            exp.process(&mut b, &s, None);
        }
        // Drop to -33 dB (between -30 open and -36 close) -> hysteresis keeps it completely open!
        for _ in 0..20 {
            b.fill(db_to_lin(-33.0));
            exp.process(&mut b, &s, None);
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
            exp.process(&mut b, &s, None);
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
            exp.process(&mut b, &s, None);
        }
        assert!(exp.reduction_db < -6.0, "45 Hz rumble should stay attenuated, got {}", exp.reduction_db);

        // 400 Hz speech tone at the exact same -20 dBFS level MUST open the expander cleanly
        for f in 25..45 {
            for (i, x) in b.iter_mut().enumerate() {
                *x = (std::f32::consts::TAU * 400.0 * (f * BLOCK + i) as f32 / SAMPLE_RATE).sin() * amp;
            }
            exp.process(&mut b, &s, None);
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
            ..Default::default()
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

    #[test]
    fn k_weighted_leveler_fast_shout_cut_and_silence_drift() {
        // 1. K-weighting sees a 3 kHz tone ~4 dB louder than a 200 Hz tone at identical unweighted RMS,
        //    so the leveler settles ~4 dB lower on the bright tone when targeting the same LUFS.
        let base_s = CompressorSettings {
            enabled: true,
            threshold_db: 0.0,
            makeup_db: 0.0,
            leveler_enabled: true,
            leveler_target_lufs: -16.0,
            leveler_max_boost_db: 18.0,
            leveler_max_cut_db: 12.0,
            leveler_speed: 0.9,
            ..Default::default()
        };
        let run_tone = |freq: f32, amp_db: f32, blocks: usize| -> f32 {
            let mut c = Compressor::default();
            c.configure(&base_s);
            let amp = db_to_lin(amp_db);
            let mut b = [0.0f32; BLOCK];
            for f in 0..blocks {
                for (i, x) in b.iter_mut().enumerate() {
                    let t = (f * BLOCK + i) as f32 / SAMPLE_RATE;
                    *x = (std::f32::consts::TAU * freq * t).sin() * amp;
                }
                c.process(&mut b, &base_s, Some(0.95), false);
            }
            c.leveler_db
        };
        let low_gain = run_tone(200.0, -25.0, 120);
        let bright_gain = run_tone(3000.0, -25.0, 120);
        assert!(
            low_gain - bright_gain > 2.5,
            "K-weighted leveler should apply less boost to 3 kHz than 200 Hz at equal flat RMS: low={low_gain:.2}, bright={bright_gain:.2}"
        );

        // 2. Crest-matched prediction: with active peak compression (threshold -22, ratio 3:1, makeup 6 dB),
        //    leveler accounts for ~7.5 dB peak crest and boosts higher than RMS mode (which has 0 dB crest offset).
        let comp_s = CompressorSettings {
            enabled: true,
            threshold_db: -22.0,
            ratio: 3.0,
            knee_db: 0.0,
            makeup_db: 6.0,
            rms_mix: 0.0,
            leveler_enabled: true,
            leveler_target_lufs: -16.0,
            leveler_max_boost_db: 18.0,
            leveler_max_cut_db: 12.0,
            leveler_speed: 0.85,
            ..Default::default()
        };
        let mut comp_peak = Compressor::default();
        comp_peak.configure(&comp_s);
        let mut comp_rms = Compressor::default();
        let comp_rms_s = CompressorSettings { rms_mix: 1.0, ..comp_s };
        comp_rms.configure(&comp_rms_s);
        let mut b1 = [0.0f32; BLOCK];
        let mut b2 = [0.0f32; BLOCK];
        for f in 0..140 {
            for i in 0..BLOCK {
                let t = (f * BLOCK + i) as f32 / SAMPLE_RATE;
                let s = (std::f32::consts::TAU * 1000.0 * t).sin() * db_to_lin(-24.0);
                b1[i] = s;
                b2[i] = s;
            }
            comp_peak.process(&mut b1, &comp_s, Some(0.95), false);
            comp_rms.process(&mut b2, &comp_rms_s, Some(0.95), false);
        }
        assert!(
            comp_peak.leveler_db > comp_rms.leveler_db + 1.5,
            "crest-matched peak prediction should compensate deeper compression than RMS mode: peak={:.2}, rms={:.2}",
            comp_peak.leveler_db,
            comp_rms.leveler_db
        );

        // 3. Fast downward cut on sudden close shout (>4 dB over target) & >4 s silence-drift recovery
        let mut comp = Compressor::default();
        let shout_s = CompressorSettings {
            enabled: true,
            threshold_db: 0.0,
            makeup_db: 0.0,
            leveler_enabled: true,
            leveler_target_lufs: -16.0,
            leveler_max_boost_db: 18.0,
            leveler_max_cut_db: 12.0,
            leveler_speed: 0.45,
            ..Default::default()
        };
        comp.configure(&shout_s);
        let mut b = [0.0f32; BLOCK];
        // Prime distant speech boost (+14..+18 dB)
        for f in 0..180 {
            for (i, x) in b.iter_mut().enumerate() {
                let t = (f * BLOCK + i) as f32 / SAMPLE_RATE;
                *x = (std::f32::consts::TAU * 1000.0 * t).sin() * db_to_lin(-34.0);
            }
            comp.process(&mut b, &shout_s, Some(0.95), false);
        }
        let boosted = comp.leveler_db;
        assert!(boosted > 12.0, "expected high distant boost before shout, got {boosted}");

        // Sudden close-talk shout (-10 dBFS peak -> ~-13 LUFS + 15 dB boost = +2 LUFS, way over -16 LUFS):
        // Within 25 blocks (250 ms), fast downward cut must pull gain down by >10 dB!
        for f in 180..205 {
            for (i, x) in b.iter_mut().enumerate() {
                let t = (f * BLOCK + i) as f32 / SAMPLE_RATE;
                *x = (std::f32::consts::TAU * 1000.0 * t).sin() * db_to_lin(-10.0);
            }
            comp.process(&mut b, &shout_s, Some(0.95), false);
        }
        assert!(
            boosted - comp.leveler_db > 10.0,
            "expected fast shout cut >10 dB in 250 ms, before={boosted:.2}, after={:.2}",
            comp.leveler_db
        );

        // Re-boost and verify silence drift: hold steady during first 3 s, then drift toward 0 dB after >4 s
        for f in 205..360 {
            for (i, x) in b.iter_mut().enumerate() {
                let t = (f * BLOCK + i) as f32 / SAMPLE_RATE;
                *x = (std::f32::consts::TAU * 1000.0 * t).sin() * db_to_lin(-32.0);
            }
            comp.process(&mut b, &shout_s, Some(0.95), false);
        }
        let held_start = comp.leveler_db;
        assert!(held_start > 8.0);
        // 300 blocks (3.0 s) of silence: must hold without drifting
        for _ in 0..300 {
            b.fill(0.0);
            comp.process(&mut b, &shout_s, Some(0.0), false);
        }
        assert!(
            (comp.leveler_db - held_start).abs() < 0.01,
            "leveler drifted too early during <4 s pause: {} vs {}",
            comp.leveler_db,
            held_start
        );
        // 700 more blocks (total 10.0 s silence, 6.0 s past the 4 s wait): should drift down ~3.0 dB
        for _ in 0..700 {
            b.fill(0.0);
            comp.process(&mut b, &shout_s, Some(0.0), false);
        }
        let drift = held_start - comp.leveler_db;
        assert!(
            (2.5..=3.5).contains(&drift),
            "expected ~3.0 dB silence drift over 6 s past 4 s wait, got {drift:.2} dB"
        );
    }

    #[test]
    fn noise_vad_gate_floor_supports_natural_and_hard_mute() {
        // Natural floor (-24 dB)
        let mut ns = NoiseSuppressor::new(DenoiserEngine::RnNoise);
        let open_s = NoiseSettings {
            enabled: true,
            strength: 0.0,
            vad_gate: true,
            vad_threshold: 0.0,
            vad_gate_floor_db: -24.0,
            ..Default::default()
        };
        let mut b = [0.2f32; BLOCK];
        ns.process(&mut b, &open_s);
        let close_s = NoiseSettings { vad_threshold: 0.99, ..open_s };
        for _ in 0..80 {
            b.fill(0.2);
            ns.process(&mut b, &close_s);
        }
        let expected_floor = db_to_lin(-24.0);
        assert!(
            (ns.gate_gain - expected_floor).abs() < 0.005,
            "expected natural -24 dB gate floor ({expected_floor:.4}), got {:.4}",
            ns.gate_gain
        );

        // Hard mute floor (-80 dB -> exact 0.0)
        let hard_s = NoiseSettings { vad_gate_floor_db: -80.0, ..close_s };
        for _ in 0..80 {
            b.fill(0.2);
            ns.process(&mut b, &hard_s);
        }
        assert!(ns.gate_gain <= 1e-4, "expected hard 0.0 floor at -80 dB, got {}", ns.gate_gain);
    }

    #[test]
    fn expander_vad_assist_rejects_keyboard_and_preserves_quiet_speech() {
        let s = ExpanderSettings {
            enabled: true,
            threshold_db: -40.0,
            hysteresis_db: 2.0,
            ratio: 4.0,
            attack_ms: 1.0,
            release_ms: 10.0,
            range_db: 24.0,
            hold_ms: 0.0,
            lookahead_ms: 0.0,
            sc_hpf_hz: 0.0,
            vad_assist: true,
            vad_assist_amount: 1.0,
        };
        let mut b = [0.0f32; BLOCK];

        // 1. Non-speech keyboard hit at -34 dBFS (above -40 dB base threshold) with VAD = 0.05:
        //    VAD assist raises effective threshold up to ~-30.4 dB -> stays closed & attenuates!
        let mut exp_kbd = Expander::default();
        exp_kbd.configure(&s);
        for _ in 0..20 {
            b.fill(db_to_lin(-34.0));
            exp_kbd.process(&mut b, &s, Some(0.05));
        }
        assert!(
            exp_kbd.reduction_db < -6.0,
            "VAD-assisted expander should reject -34 dB non-speech impact, got {}",
            exp_kbd.reduction_db
        );

        // 2. Distant speech tail at -43 dBFS (below -40 dB base threshold) with VAD = 0.95:
        //    VAD assist lowers effective threshold to ~-45.1 dB -> opens cleanly!
        let mut exp_voice = Expander::default();
        exp_voice.configure(&s);
        for _ in 0..20 {
            b.fill(db_to_lin(-43.0));
            exp_voice.process(&mut b, &s, Some(0.95));
        }
        assert!(
            exp_voice.reduction_db > -0.5,
            "VAD-assisted expander should preserve -43 dB quiet speech tail, got {}",
            exp_voice.reduction_db
        );

        // 3. With vad_assist = false, exact amplitude-only behavior (same with Some(0.0) or None)
        let s_off = ExpanderSettings { vad_assist: false, ..s };
        let mut e1 = Expander::default();
        let mut e2 = Expander::default();
        e1.configure(&s_off);
        e2.configure(&s_off);
        let mut b1 = [db_to_lin(-34.0); BLOCK];
        let mut b2 = [db_to_lin(-34.0); BLOCK];
        e1.process(&mut b1, &s_off, Some(0.0));
        e2.process(&mut b2, &s_off, None);
        assert_eq!(b1, b2);
    }

    #[test]
    fn compressor_rms_blend_parallel_mix_and_auto_makeup() {
        // 1. RMS/Opto mode reacts much more gently to brief spiky transients than Peak mode
        let peak_s = CompressorSettings {
            enabled: true,
            threshold_db: -24.0,
            ratio: 6.0,
            attack_ms: 1.0,
            release_ms: 60.0,
            knee_db: 0.0,
            makeup_db: 0.0,
            sc_hpf_hz: 0.0,
            rms_mix: 0.0,
            wet_mix: 1.0,
            auto_makeup: false,
            leveler_enabled: false,
            ..Default::default()
        };
        let rms_s = CompressorSettings { rms_mix: 1.0, ..peak_s };
        let mut c_peak = Compressor::default();
        let mut c_rms = Compressor::default();
        c_peak.configure(&peak_s);
        c_rms.configure(&rms_s);
        let mut bp = [0.0f32; BLOCK];
        let mut br = [0.0f32; BLOCK];
        // High-crest pulse train: 0.5 peak every 60 samples (~1.25 ms), quiet otherwise
        for i in 0..BLOCK {
            let v = if i % 60 < 2 { 0.5 } else { 0.01 };
            bp[i] = v;
            br[i] = v;
        }
        for _ in 0..5 {
            let mut tp = bp;
            let mut tr = br;
            c_peak.process(&mut tp, &peak_s, None, false);
            c_rms.process(&mut tr, &rms_s, None, false);
        }
        assert!(
            c_rms.reduction_db > c_peak.reduction_db + 3.0,
            "RMS/opto mode should duck high-crest spikes less aggressively than Peak: rms={:.2}, peak={:.2}",
            c_rms.reduction_db,
            c_peak.reduction_db
        );

        // 2. Parallel wet_mix = 0.0 is dry passthrough; 0.5 blends dry and wet
        let dry_s = CompressorSettings { wet_mix: 0.0, makeup_db: 6.0, ..peak_s };
        let par_s = CompressorSettings { wet_mix: 0.5, makeup_db: 0.0, ..peak_s };
        let mut c_dry = Compressor::default();
        let mut c_par = Compressor::default();
        let mut c_wet = Compressor::default();
        let mut bd = [0.4f32; BLOCK];
        let mut bpar = [0.4f32; BLOCK];
        let mut bwet = [0.4f32; BLOCK];
        for _ in 0..10 {
            bd.fill(0.4);
            bpar.fill(0.4);
            bwet.fill(0.4);
            c_dry.process(&mut bd, &dry_s, None, false);
            c_par.process(&mut bpar, &par_s, None, false);
            c_wet.process(&mut bwet, &peak_s, None, false);
        }
        assert!((bd[BLOCK - 1] - 0.4).abs() < 1e-5, "wet_mix=0 should be exact dry");
        let mid_expected = 0.5 * 0.4 + 0.5 * bwet[BLOCK - 1];
        assert!(
            (bpar[BLOCK - 1] - mid_expected).abs() < 1e-4,
            "wet_mix=0.5 mismatch: got {} vs {}",
            bpar[BLOCK - 1],
            mid_expected
        );

        // 3. Auto-makeup applies capped analytical compensation
        let auto_s = CompressorSettings { threshold_db: -24.0, ratio: 4.0, makeup_db: 0.0, auto_makeup: true, ..peak_s };
        let eff = compressor_effective_makeup_db(&auto_s);
        assert!((eff - 8.1).abs() < 0.2, "expected ~8.1 dB analytical auto-makeup, got {eff}");
        let extreme_s = CompressorSettings { threshold_db: -60.0, ratio: 20.0, auto_makeup: true, ..peak_s };
        assert!(compressor_effective_makeup_db(&extreme_s) <= 12.01, "auto-makeup cap exceeded");
    }

    #[test]
    fn limiter_4x_true_peak_dual_release_and_post_gain_soft_clip() {
        // 1. Classic Fs/4 45-degree inter-sample peak wave: [+A, +A, -A, -A, ...]
        //    Sample peaks sit right at ceiling (-1.0 dB), while true inter-sample peak is ~1.25x (+1.9 dB)!
        let ceil_lin = db_to_lin(-1.0);
        let amp = ceil_lin * 0.99; // below 1x sample ceiling, above 4x ISP ceiling!
        let mut lim_sp = Limiter::default();
        let mut lim_tp = Limiter::default();
        let s_sp = LimiterSettings { enabled: true, ceiling_db: -1.0, release_ms: 80.0, true_peak: false, ..Default::default() };
        let s_tp = LimiterSettings { enabled: true, ceiling_db: -1.0, release_ms: 80.0, true_peak: true, ..Default::default() };
        let mut b_sp = [0.0f32; BLOCK];
        let mut b_tp = [0.0f32; BLOCK];
        for f in 0..6 {
            for i in 0..BLOCK {
                let v = match (f * BLOCK + i) % 4 {
                    0 | 1 => amp,
                    _ => -amp,
                };
                b_sp[i] = v;
                b_tp[i] = v;
            }
            lim_sp.process(&mut b_sp, &s_sp);
            lim_tp.process(&mut b_tp, &s_tp);
        }
        assert!(lim_sp.reduction_db > -0.1, "1x sample limiter should not trigger below ceiling");
        assert!(
            lim_tp.reduction_db < -1.5,
            "4x True-Peak limiter must catch Fs/4 ISP overshoot, got {} dB",
            lim_tp.reduction_db
        );

        // 2. Dual-stage auto-release: brief 4 ms spike recovers faster than sustained 80 ms overload
        let s_rel = LimiterSettings { enabled: true, ceiling_db: -6.0, release_ms: 150.0, true_peak: false, ..Default::default() };
        let mut lim_brief = Limiter::default();
        let mut lim_sus = Limiter::default();
        let mut bb = [0.0f32; BLOCK];
        // Brief 4 ms (192 samples) overload then silence
        for x in bb.iter_mut().take(192) {
            *x = 1.0;
        }
        lim_brief.process(&mut bb, &s_rel);
        // Sustained 80 ms (8 blocks) overload
        for _ in 0..8 {
            bb.fill(1.0);
            lim_sus.process(&mut bb, &s_rel);
        }
        // Measure gain recovery 40 ms (4 blocks) after overload ends
        for _ in 0..4 {
            bb.fill(0.0);
            lim_brief.process(&mut bb, &s_rel);
            bb.fill(0.0);
            lim_sus.process(&mut bb, &s_rel);
        }
        assert!(
            lim_brief.gain > lim_sus.gain + 0.08,
            "brief transient should recover faster than sustained peak: brief_g={:.3}, sus_g={:.3}",
            lim_brief.gain,
            lim_sus.gain
        );

        // 3. Post-gain soft-clip ceiling guard in Chain::process respects limiter.ceiling_db
        //    and rounds peaks smoothly instead of hard-clamping at +/-1.0!
        let mut cs = ChainSettings::default();
        cs.noise.enabled = false;
        cs.highpass.enabled = false;
        cs.expander.enabled = false;
        cs.deesser.enabled = false;
        cs.eq.enabled = false;
        cs.compressor.enabled = false;
        cs.limiter.enabled = true;
        cs.limiter.ceiling_db = -3.0;
        cs.output_gain_db = 12.0; // pushes post-limiter signal ~4x over ceiling!
        let mut chain = Chain::new(cs);
        let mut blk = [0.0f32; BLOCK];
        let ceil3 = db_to_lin(-3.0) + 1e-4;
        for f in 0..6 {
            for (i, x) in blk.iter_mut().enumerate() {
                let t = (f * BLOCK + i) as f32 / SAMPLE_RATE;
                *x = (std::f32::consts::TAU * 400.0 * t).sin() * 0.6;
            }
            chain.process(&mut blk);
            assert!(
                blk.iter().all(|&v| v.is_finite() && v.abs() <= ceil3),
                "post-gain soft clip exceeded limiter ceiling -3 dB"
            );
        }
    }

    #[test]
    fn highpass_whine_notches_and_calibration_acoustic_distance_rt60_whine_and_auto_eq() {
        // 1. Surgical high-Q whine notches in HighPass attenuate exact tone while sparing neighbors
        let mut hp = HighPass::default();
        hp.configure(&HighPassSettings {
            enabled: true,
            freq: 20.0,
            steep: false,
            whine_notches_hz: [1000.0, 3250.0, 0.0],
            ..Default::default()
        });
        assert!(hp.response_db(1000.0) < -30.0, "1 kHz notch depth: {}", hp.response_db(1000.0));
        assert!(hp.response_db(3250.0) < -30.0, "3.25 kHz notch depth: {}", hp.response_db(3250.0));
        assert!(hp.response_db(1200.0).abs() < 1.0, "adjacent 1.2 kHz should remain intact");

        let base = ChainSettings::default();

        // 2. Quiet close XLR dynamic mic (like Shure SM7B): low raw level (-37 dBFS), high SNR (>30 dB),
        //    warm proximity (100-250 Hz > 500-2000 Hz), and dry short decay -> MUST classify as Close
        //    with De-Reverb OFF (NOT misclassified as Far!).
        let mut rng: u32 = 0x1122_3344;
        let quiet_sm7b: Vec<f32> = (0..110_400)
            .map(|i| {
                let t = i as f32 / SAMPLE_RATE;
                rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
                let n = (((rng >> 8) as f32 / (1u32 << 24) as f32) * 2.0 - 1.0) * db_to_lin(-70.0);
                // Add a single sharp 1 kHz USB power whine peak at -45 dBFS on top of quiet -70 dB room!
                let whine = (std::f32::consts::TAU * 1000.0 * t).sin() * db_to_lin(-45.0);
                n + whine
            })
            .collect();
        // 3 crisp dry syllables with silent gaps between them (abrupt dry decay, warm 150 Hz chest + 900 Hz mid)
        let mut voice_sm7b = Vec::with_capacity(144_000);
        for i in 0..144_000 {
            let t = i as f32 / SAMPLE_RATE;
            let phase_in_sec = i % 48_000;
            let env = if phase_in_sec < 24_000 { 1.0 } else { 0.0 };
            let sig = (0.78 * (std::f32::consts::TAU * 160.0 * t).sin()
                + 0.25 * (std::f32::consts::TAU * 900.0 * t).sin()
                + 0.08 * (std::f32::consts::TAU * 3000.0 * t).sin())
                * db_to_lin(-34.0)
                * env;
            voice_sm7b.push(sig);
        }
        let res_sm7b = analyze_calibration(&quiet_sm7b, &voice_sm7b, 0, &base).expect("SM7B calib ok");
        assert_eq!(
            res_sm7b.distance,
            MicDistance::Close,
            "quiet close XLR SM7B was misclassified: {:?}, voice_db={:.1}, snr={:.1}, prox={:?}, rt60={:?}",
            res_sm7b.distance,
            res_sm7b.voice_db,
            res_sm7b.snr_db,
            res_sm7b.prox_ratio_db,
            res_sm7b.rt60_est_ms
        );
        assert!(
            !res_sm7b.proposed.noise.dereverb_enabled,
            "dry close SM7B should not enable De-Reverb (rt60={:?})",
            res_sm7b.rt60_est_ms
        );
        // 1 kHz whine must be notched at 0 ms latency WITHOUT forcing 10.67 ms STFT Noise-Print!
        assert!(
            res_sm7b.detected_whine_hz.iter().any(|&hz| (hz - 1000.0).abs() < 15.0),
            "expected 1000 Hz whine notch, got {:?}",
            res_sm7b.detected_whine_hz
        );
        assert!(
            !res_sm7b.recommend_noise_print,
            "narrow 1 kHz whine on -70 dB room floor should use 0 ms notch, not STFT Noise-Print"
        );

        // 3. Reverberant room (~450 ms RT60 tail) + muddy/muffled voice -> detects RT60, enables De-Reverb
        //    with tuned decay_ms, and populates gentle capped (±3.5 dB) LTAS Auto-EQ bands!
        let quiet_rev: Vec<f32> = (0..110_400)
            .map(|_| {
                rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
                (((rng >> 8) as f32 / (1u32 << 24) as f32) * 2.0 - 1.0) * db_to_lin(-60.0)
            })
            .collect();
        let tau_s = 0.45 / 6.907_755f32; // exact RT60 = 450 ms
        let mut voice_rev = Vec::with_capacity(144_000);
        for i in 0..144_000 {
            let t = i as f32 / SAMPLE_RATE;
            let local = i % 48_000;
            let env = if local < 14_400 {
                1.0
            } else {
                (-((local - 14_400) as f32 / SAMPLE_RATE) / tau_s).exp()
            };
            // Muddy (strong 300 Hz), muffled (weak 3.5 kHz) voice
            let sig = (0.75 * (std::f32::consts::TAU * 300.0 * t).sin()
                + 0.20 * (std::f32::consts::TAU * 900.0 * t).sin()
                + 0.01 * (std::f32::consts::TAU * 3500.0 * t).sin())
                * db_to_lin(-22.0)
                * env;
            voice_rev.push(sig);
        }
        let res_rev = analyze_calibration(&quiet_rev, &voice_rev, 0, &base).expect("reverb calib ok");
        let rt60 = res_rev.rt60_est_ms.expect("expected measured RT60 decay tail");
        assert!(
            (320.0..=620.0).contains(&rt60),
            "expected ~450 ms RT60 estimate, got {rt60:.1} ms"
        );
        assert!(res_rev.proposed.noise.dereverb_enabled, "reverberant room should enable De-Reverb");
        assert!(
            res_rev.proposed.noise.dereverb_decay_ms >= 220.0,
            "tuned dereverb_decay_ms should reflect measured RT60: {}",
            res_rev.proposed.noise.dereverb_decay_ms
        );
        // Verify LTAS Auto-EQ bands are gentle (<= 3.5 dB), de-mud 300 Hz, lift muffled 3.5 kHz, and apply cleanly
        for b in &res_rev.proposed.eq.bands {
            assert!(b.gain_db.abs() <= 3.51, "auto-EQ band exceeded ±3.5 dB cap: {:?}", b);
        }
        assert!(res_rev.proposed.eq.bands[1].gain_db < 0.0, "expected 300 Hz de-mud cut");
        assert!(res_rev.proposed.eq.bands[3].gain_db > 0.0, "expected 3.5 kHz presence lift");

        let mut applied = base;
        res_rev.apply_selected(&mut applied, CalibSelection::default());
        assert_eq!(applied.eq.bands, res_rev.proposed.eq.bands);
    }

    #[test]
    fn adaptive_noise_print_and_midband_declicker() {
        // 1. Adaptive Noise-Print tracks ramping fan during vad < 0.10 (bounded 0.5x..=2.5x)
        //    and freezes during speech (vad = 0.85).
        let base_clip: Vec<f32> = (0..24_000)
            .map(|i| (std::f32::consts::TAU * 1500.0 * i as f32 / SAMPLE_RATE).sin() * 0.05)
            .collect();
        let prof = learn_noise_profile(&base_clip);
        let k_1500 = ((1500.0 * STFT_N as f32 / SAMPLE_RATE).round() as usize).min(NOISE_PRINT_BINS - 1);
        let base_bin = prof[k_1500];

        let mut sp = SpectralProcessor::default();
        sp.set_profile(Some(&prof), Some(0.0));
        let s_adapt = NoiseSettings {
            noise_print_enabled: true,
            noise_print_amount: 0.8,
            noise_print_adaptive: true,
            ..Default::default()
        };

        // Speech frames (vad = 0.85) with loud 1500 Hz tone must NOT move profile!
        let mut b = [0.0f32; BLOCK];
        for f in 0..40 {
            for (i, x) in b.iter_mut().enumerate() {
                *x = (std::f32::consts::TAU * 1500.0 * (f * BLOCK + i) as f32 / SAMPLE_RATE).sin() * 0.4;
            }
            sp.process_with_vad(&mut b, &s_adapt, 0.0, Some(0.85));
        }
        assert!(
            (sp.profile[k_1500] - base_bin).abs() < 1e-5,
            "speech corrupted adaptive noise profile: {} vs {}",
            sp.profile[k_1500],
            base_bin
        );

        // Confirmed silence (vad = 0.02) with 4x louder fan must adapt upward, capped at <= 2.5x baseline!
        for f in 0..220 {
            for (i, x) in b.iter_mut().enumerate() {
                *x = (std::f32::consts::TAU * 1500.0 * (f * BLOCK + i) as f32 / SAMPLE_RATE).sin() * 0.25;
            }
            sp.process_with_vad(&mut b, &s_adapt, 0.0, Some(0.02));
        }
        assert!(
            sp.profile[k_1500] > base_bin * 1.5,
            "adaptive noise-print did not track louder fan: {} vs base {}",
            sp.profile[k_1500],
            base_bin
        );
        assert!(
            sp.profile[k_1500] <= base_bin * 2.501,
            "adaptive noise-print exceeded 2.5x ceiling: {} vs base {}",
            sp.profile[k_1500],
            base_bin
        );

        // 2. Mid-band De-Click softens 900 Hz mechanical keyboard "thock" when vad < 0.45
        //    and leaves the exact same transient untouched during speech (vad = 0.85).
        let s_mid = NoiseSettings {
            declick_enabled: true,
            declick_amount: 0.85,
            declick_midband: true,
            ..Default::default()
        };
        let mut dc_kbd = DeClicker::default();
        let mut dc_speech = DeClicker::default();
        // Prime quiet floor
        for _ in 0..8 {
            let mut q1 = [0.001f32; BLOCK];
            let mut q2 = [0.001f32; BLOCK];
            dc_kbd.process_with_vad(&mut q1, &s_mid, Some(0.05));
            dc_speech.process_with_vad(&mut q2, &s_mid, Some(0.85));
        }
        // Inject a smooth-onset 550 Hz mechanical keyboard "thock" burst (purely inside 400..=2400 Hz,
        // below the >2.4 kHz high-band click trigger so this isolates the VAD-gated mid-band detector).
        let mut thock_kbd = [0.0f32; BLOCK];
        for (i, x) in thock_kbd.iter_mut().enumerate().take(260).skip(60) {
            let n = (i - 60) as f32;
            let rise = if n < 40.0 { 0.5 * (1.0 - (std::f32::consts::PI * n / 40.0).cos()) } else { 1.0 };
            let decay = (-n / 60.0).exp();
            *x = (std::f32::consts::TAU * 550.0 * n / SAMPLE_RATE).sin() * 0.06 * rise * decay;
        }
        let mut thock_speech = thock_kbd;
        dc_kbd.process_with_vad(&mut thock_kbd, &s_mid, Some(0.05));
        dc_speech.process_with_vad(&mut thock_speech, &s_mid, Some(0.85));
        assert!(
            dc_kbd.reduction_db < -2.5,
            "mid-band declicker should soften 900 Hz thock during low VAD, got {} dB",
            dc_kbd.reduction_db
        );
        assert!(
            dc_speech.reduction_db > -0.5,
            "mid-band declicker must leave voiced consonants untouched at high VAD, got {} dB",
            dc_speech.reduction_db
        );
    }

    #[test]
    fn chain_muted_vad_and_light_secondary_tap() {
        // 1. Muted VAD detects speech while output remains 100% muted (both neural and fallback paths)
        let mut s = ChainSettings {
            muted: true,
            bypass: true, // tests lightweight post-HPF fallback vocal detector too!
            ..Default::default()
        };
        let mut chain_fb = Chain::new(s);
        let mut b = [0.0f32; BLOCK];
        // Brief 1-block keyboard spike must NOT falsely trigger muted_vad
        b[100] = 0.8;
        let m_click = chain_fb.process(&mut b);
        assert_eq!(m_click.muted_vad, 0.0, "single spike should not trigger muted_vad");
        assert!(b.iter().all(|&x| x == 0.0), "muted output must remain silent");

        // Sustained 400 Hz speech while muted must trigger muted_vad > 0.5 while output stays 0.0
        let mut m_speech = ChainMeters::default();
        for f in 0..10 {
            for (i, x) in b.iter_mut().enumerate() {
                let t = (f * BLOCK + i) as f32 / SAMPLE_RATE;
                *x = (std::f32::consts::TAU * 400.0 * t).sin() * 0.25;
            }
            m_speech = chain_fb.process(&mut b);
            assert!(b.iter().all(|&x| x == 0.0), "muted output leaked audio");
        }
        assert!(m_speech.muted_vad > 0.5, "expected muted_vad > 0.5 on speech, got {}", m_speech.muted_vad);

        // Unmuting must zero out muted_vad
        s.muted = false;
        chain_fb.update(s);
        let m_unmuted = chain_fb.process(&mut b);
        assert_eq!(m_unmuted.muted_vad, 0.0);

        // 2. process_with_tap captures clean LightDenoised feed (input_gain + NS + HPF, NO EQ/Comp/Lim/output_gain)
        let mut ts = ChainSettings {
            input_gain_db: 0.0,
            output_gain_db: 12.0, // must affect main output, NOT light tap!
            ..Default::default()
        };
        ts.noise.enabled = false;
        ts.highpass.enabled = true;
        ts.highpass.freq = 200.0;
        ts.highpass.steep = true;
        ts.expander.enabled = false;
        ts.deesser.enabled = false;
        ts.eq.enabled = true;
        ts.eq.bands[2] = EqBand { enabled: true, kind: BandKind::Peak, freq: 1000.0, gain_db: -18.0, q: 1.0, ..Default::default() };
        ts.compressor.enabled = false;
        ts.limiter.enabled = false;
        let mut chain = Chain::new(ts);
        let mut main_blk = [0.0f32; BLOCK];
        let mut tap_blk = [0.0f32; BLOCK];
        let mut tap_rms_1k = 0.0f32;
        let mut main_rms_1k = 0.0f32;
        for f in 0..8 {
            for (i, x) in main_blk.iter_mut().enumerate() {
                let t = (f * BLOCK + i) as f32 / SAMPLE_RATE;
                *x = (std::f32::consts::TAU * 1000.0 * t).sin() * 0.2;
            }
            chain.process_with_tap(&mut main_blk, Some(&mut tap_blk));
            tap_rms_1k = (tap_blk.iter().map(|v| v * v).sum::<f32>() / BLOCK as f32).sqrt();
            main_rms_1k = (main_blk.iter().map(|v| v * v).sum::<f32>() / BLOCK as f32).sqrt();
        }
        let in_rms = 0.2 / std::f32::consts::SQRT_2;
        // Light tap must stay at unity (~in_rms), untouched by -18 dB EQ or +12 dB output_gain!
        assert!(
            (tap_rms_1k - in_rms).abs() < in_rms * 0.08,
            "light tap should bypass EQ & output gain: tap_rms={tap_rms_1k:.4} vs in_rms={in_rms:.4}"
        );
        // Main output has -18 dB EQ + 12 dB output_gain = -6 dB net (~0.5x in_rms)
        assert!(
            main_rms_1k < tap_rms_1k * 0.65,
            "main output should include EQ & output gain: main={main_rms_1k:.4}, tap={tap_rms_1k:.4}"
        );
        // Light tap must also mute cleanly when settings.muted = true
        ts.muted = true;
        chain.update(ts);
        main_blk.fill(0.2);
        chain.process_with_tap(&mut main_blk, Some(&mut tap_blk));
        main_blk.fill(0.2);
        chain.process_with_tap(&mut main_blk, Some(&mut tap_blk));
        assert!(tap_blk.iter().all(|&x| x == 0.0), "light tap must mute cleanly");
    }

    #[test]
    fn tpt_svf_lowpass_notch_and_dynamic_eq() {
        // 1. TPT-SVF LowPass and Notch attenuate accurately in both frequency response and audio processing
        let mut s = EqSettings::default();
        for b in &mut s.bands {
            b.enabled = false;
            b.gain_db = 0.0;
        }
        s.bands[0] = EqBand {
            enabled: true,
            kind: BandKind::LowPass,
            freq: 2000.0,
            gain_db: 0.0,
            q: std::f32::consts::FRAC_1_SQRT_2,
            ..Default::default()
        };
        s.bands[1] = EqBand {
            enabled: true,
            kind: BandKind::Notch,
            freq: 1000.0,
            gain_db: 0.0,
            q: 4.0,
            ..Default::default()
        };
        let mut eq = Equalizer::default();
        eq.configure(&s);
        assert!(eq.response_db(&s, 300.0).abs() < 0.5, "LP+Notch should pass 300 Hz");
        assert!(eq.response_db(&s, 1000.0) < -30.0, "Notch at 1 kHz failed: {}", eq.response_db(&s, 1000.0));
        assert!(eq.response_db(&s, 10_000.0) < -24.0, "LP at 10 kHz failed: {}", eq.response_db(&s, 10_000.0));
        assert!((eq_response_db(&s, None, 1000.0) - eq.response_db(&s, 1000.0)).abs() < 0.05);

        let measure_tone_rms = |eq: &mut Equalizer, cfg: &EqSettings, freq: f32| -> f32 {
            eq.reset_state();
            let mut blk = [0.0f32; BLOCK];
            let mut rms = 0.0f32;
            for f in 0..8 {
                for (i, x) in blk.iter_mut().enumerate() {
                    let t = (f * BLOCK + i) as f32 / SAMPLE_RATE;
                    *x = (std::f32::consts::TAU * freq * t).sin() * 0.4;
                }
                eq.process(&mut blk, cfg);
                rms = (blk.iter().map(|v| v * v).sum::<f32>() / BLOCK as f32).sqrt();
            }
            rms
        };
        let in_rms = 0.4 / std::f32::consts::SQRT_2;
        let rms_300 = measure_tone_rms(&mut eq, &s, 300.0);
        let rms_1k = measure_tone_rms(&mut eq, &s, 1000.0);
        let rms_10k = measure_tone_rms(&mut eq, &s, 10_000.0);
        assert!((rms_300 - in_rms).abs() < in_rms * 0.08, "300 Hz passband altered: {rms_300} vs {in_rms}");
        assert!(rms_1k < in_rms * 0.05, "1 kHz notch failed in audio path: {rms_1k} vs {in_rms}");
        assert!(rms_10k < in_rms * 0.08, "10 kHz lowpass failed in audio path: {rms_10k} vs {in_rms}");

        // 2. Per-band Dynamic EQ: dips smoothly above threshold, exposes live `eq_dyn_db`, stays idle below threshold
        let mut cs = ChainSettings::default();
        cs.noise.enabled = false;
        cs.highpass.enabled = false;
        cs.expander.enabled = false;
        cs.deesser.enabled = false;
        cs.compressor.enabled = false;
        cs.limiter.enabled = false;
        cs.eq.enabled = true;
        for b in &mut cs.eq.bands {
            b.enabled = false;
            b.gain_db = 0.0;
        }
        cs.eq.bands[2] = EqBand {
            enabled: true,
            kind: BandKind::Peak,
            freq: 2500.0,
            gain_db: 0.0,
            q: 1.5,
            dyn_threshold_db: -24.0,
            dyn_range_db: -9.0,
        };
        let mut chain = Chain::new(cs);
        let mut blk = [0.0f32; BLOCK];

        // Quiet 2.5 kHz tone (-36 dBFS, well below -24 dB threshold) -> ~0 dB dynamic offset
        let mut m_quiet = ChainMeters::default();
        for f in 0..10 {
            for (i, x) in blk.iter_mut().enumerate() {
                let t = (f * BLOCK + i) as f32 / SAMPLE_RATE;
                *x = (std::f32::consts::TAU * 2500.0 * t).sin() * db_to_lin(-36.0);
            }
            m_quiet = chain.process(&mut blk);
        }
        assert!(
            m_quiet.eq_dyn_db[2].abs() < 0.1,
            "Dynamic EQ moved below threshold: {}",
            m_quiet.eq_dyn_db[2]
        );

        // Loud 2.5 kHz tone (-10 dBFS, +14 dB above threshold) -> dips strongly & updates eq_dyn_db[2]
        let mut m_loud = ChainMeters::default();
        let mut loud_out_rms = 0.0f32;
        let loud_amp = db_to_lin(-10.0);
        for f in 10..28 {
            for (i, x) in blk.iter_mut().enumerate() {
                let t = (f * BLOCK + i) as f32 / SAMPLE_RATE;
                *x = (std::f32::consts::TAU * 2500.0 * t).sin() * loud_amp;
            }
            m_loud = chain.process(&mut blk);
            loud_out_rms = (blk.iter().map(|v| v * v).sum::<f32>() / BLOCK as f32).sqrt();
        }
        assert!(
            m_loud.eq_dyn_db[2] < -5.0,
            "Dynamic EQ should dip above threshold, got {} dB",
            m_loud.eq_dyn_db[2]
        );
        let loud_in_rms = loud_amp / std::f32::consts::SQRT_2;
        assert!(
            loud_out_rms < loud_in_rms * 0.65,
            "Dynamic EQ audio not attenuated: out={loud_out_rms:.4} vs in={loud_in_rms:.4}"
        );
        let dyn_curve_db = eq_response_db(&cs.eq, Some(&m_loud.eq_dyn_db), 2500.0);
        assert!(
            (dyn_curve_db - m_loud.eq_dyn_db[2]).abs() < 0.2,
            "eq_response_db dynamic curve mismatch: {dyn_curve_db} vs {}",
            m_loud.eq_dyn_db[2]
        );

        // 3. Live frequency drag interpolation produces finite, zipper-free output
        cs.eq.bands[2].dyn_range_db = 0.0;
        cs.eq.bands[2].gain_db = 6.0;
        for step in 0..8 {
            cs.eq.bands[2].freq = 500.0 + step as f32 * 500.0;
            chain.update(cs);
            for (i, x) in blk.iter_mut().enumerate() {
                let t = (step * BLOCK + i) as f32 / SAMPLE_RATE;
                *x = (std::f32::consts::TAU * 1000.0 * t).sin() * 0.2;
            }
            chain.process(&mut blk);
            assert!(blk.iter().all(|v| v.is_finite() && v.abs() <= 1.0));
        }
    }

    #[test]
    fn adaa_warmth_reduces_aliasing_and_handles_zero_delta() {
        let mut s = EqSettings::default();
        for b in &mut s.bands {
            b.enabled = false;
        }
        s.warmth_enabled = true;
        s.warmth = 1.0;

        // 1. Zero-delta / constant input must never produce NaN or Inf and must DC-block cleanly
        let mut eq = Equalizer::default();
        eq.configure(&s);
        for _ in 0..6 {
            let mut blk = [0.25f32; BLOCK];
            eq.process(&mut blk, &s);
            assert!(blk.iter().all(|v| v.is_finite()), "ADAA emitted non-finite on constant input");
        }
        let mut zblk = [0.0f32; BLOCK];
        eq.process(&mut zblk, &s);
        assert!(zblk.iter().all(|v| v.is_finite()));

        // 2. High-frequency sibilant-like drive (11 kHz): 1st-order ADAA reduces aliased distortion
        //    products (e.g. 5th harmonic 55 kHz -> 7 kHz, 3rd harmonic 33 kHz -> 15 kHz) vs raw 1x tanh!
        let freq = 11_000.0f32;
        let amp = 0.65f32;
        let drive = 1.0 + 1.0 * 2.8;
        let bias: f32 = 0.14;
        let bias_t = bias.tanh();
        let norm = 1.0 / (drive * (1.0 - bias_t * bias_t));

        eq.reset_state();
        let mut adaa_sig = Vec::with_capacity(FFT_SIZE * 2);
        let mut raw_sig = Vec::with_capacity(FFT_SIZE * 2);
        let mut raw_x1 = 0.0f32;
        let mut raw_y1 = 0.0f32;
        for f in 0..10 {
            let mut blk = [0.0f32; BLOCK];
            for (i, x) in blk.iter_mut().enumerate() {
                let t = (f * BLOCK + i) as f32 / SAMPLE_RATE;
                let s_in = (std::f32::consts::TAU * freq * t).sin() * amp;
                *x = s_in;
                let sat = ((s_in * drive + bias).tanh() - bias_t) * norm;
                let y = sat - raw_x1 + 0.9975 * raw_y1;
                raw_x1 = sat;
                raw_y1 = y;
                raw_sig.push(y);
            }
            eq.process(&mut blk, &s);
            assert!(blk.iter().all(|v| v.is_finite()));
            adaa_sig.extend_from_slice(&blk);
        }

        let mut spec_adaa = SpectrumAnalyzer::default();
        let mut spec_raw = SpectrumAnalyzer::default();
        let tail_adaa: [f32; FFT_SIZE] = adaa_sig[adaa_sig.len() - FFT_SIZE..].try_into().unwrap();
        let tail_raw: [f32; FFT_SIZE] = raw_sig[raw_sig.len() - FFT_SIZE..].try_into().unwrap();
        spec_adaa.update(&tail_adaa, 0.0);
        spec_raw.update(&tail_raw, 0.0);

        let bin_of = |hz: f32| ((hz * FFT_SIZE as f32 / SAMPLE_RATE).round() as usize).min(FFT_SIZE / 2 - 2);
        let peak_around = |db: &[f32], hz: f32| -> f32 {
            let b = bin_of(hz);
            db[b - 1].max(db[b]).max(db[b + 1])
        };
        // Aliased 3rd harmonic: 48 - 33 = 15 kHz; aliased 2nd harmonic: 22 kHz
        let alias_15k_adaa = peak_around(&spec_adaa.raw_db, 15_000.0);
        let alias_15k_raw = peak_around(&spec_raw.raw_db, 15_000.0);
        assert!(
            alias_15k_adaa < alias_15k_raw - 4.0,
            "ADAA should cut 15 kHz aliased 3rd harmonic by >4 dB: adaa={alias_15k_adaa:.1} vs raw={alias_15k_raw:.1}"
        );
    }

    #[test]
    fn kaiser_resampler_32_and_48_tap_accuracy_and_stopband_rejection() {
        let r_std = Resampler::new(44_100, 48_000);
        assert_eq!(r_std.taps, 32);
        let r_wide = Resampler::new(96_000, 48_000);
        assert_eq!(r_wide.taps, 48);
        let r_192 = Resampler::new(192_000, 48_000);
        assert_eq!(r_192.taps, 96);

        // 1. Passband accuracy at 96 -> 48 kHz (1 kHz and 18 kHz tones stay flat!)
        for &tone_hz in &[1000.0f32, 18_000.0f32] {
            let mut r = Resampler::new(96_000, 48_000);
            let inp: Vec<f32> = (0..16_000)
                .map(|i| (std::f32::consts::TAU * tone_hz * i as f32 / 96_000.0).sin() * 0.5)
                .collect();
            let mut out = Vec::new();
            for chunk in inp.chunks(512) {
                r.process(chunk, &mut out);
            }
            assert!(r.pending() <= 48, "unexpected resampler pending: {}", r.pending());
            let steady = &out[1000..];
            let rms = (steady.iter().map(|v| v * v).sum::<f32>() / steady.len() as f32).sqrt();
            let expected = 0.5 / std::f32::consts::SQRT_2;
            assert!(
                (rms - expected).abs() < expected * 0.03,
                "96->48 passband {tone_hz} Hz RMS mismatch: {rms:.4} vs {expected:.4}"
            );
        }

        // 2. Stopband rejection at 96 -> 48 kHz: 32 kHz alias tone (above 24 kHz Nyquist) rejected > 80 dB!
        //    (Use f64 phase so the test tone itself doesn't inject -62 dB f32 phase-truncation noise.)
        let mut r = Resampler::new(96_000, 48_000);
        let inp: Vec<f32> = (0..24_000)
            .map(|i| (std::f64::consts::TAU * 32_000.0 * i as f64 / 96_000.0).sin() as f32 * 0.5)
            .collect();
        let mut out = Vec::new();
        for chunk in inp.chunks(512) {
            r.process(chunk, &mut out);
        }
        let steady = &out[2000..];
        let alias_rms = (steady.iter().map(|v| v * v).sum::<f32>() / steady.len() as f32).sqrt();
        let in_rms = 0.5 / std::f32::consts::SQRT_2;
        let rej_db = lin_to_db(in_rms / alias_rms.max(1e-12));
        assert!(
            rej_db > 80.0,
            "48-tap Kaiser stopband rejection too low at 32 kHz: {rej_db:.1} dB (alias_rms={alias_rms:.6})"
        );
    }

    #[test]
    fn aec_pbfdaf_converges_on_delayed_echo_and_preserves_double_talk() {
        let mut s = ChainSettings::default();
        s.noise.enabled = false;
        s.highpass.enabled = false;
        s.expander.enabled = false;
        s.deesser.enabled = false;
        s.eq.enabled = false;
        s.compressor.enabled = false;
        s.limiter.enabled = false;
        s.aec = AecSettings {
            enabled: true,
            strength: 0.85,
            tail_ms: 120.0,
            residual_suppression: 0.55,
        };
        let mut chain = Chain::new(s);

        // Generate 2.2 seconds of broadband speaker reference + realistic multi-tap delayed room echo
        let total_blocks = 220;
        let total_samples = total_blocks * BLOCK;
        let mut rng = 0x9E37_79B9u32;
        let mut ref_sig = vec![0.0f32; total_samples];
        let mut lp = 0.0f32;
        for sample in &mut ref_sig {
            rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
            let u = ((rng >> 8) as f32 / (1u32 << 24) as f32) * 2.0 - 1.0;
            // Speech-colored broadband speaker audio
            lp = lp * 0.45 + u * 0.55;
            *sample = lp * 0.35;
        }

        // Acoustic room impulse response: 7.3 ms direct bleed (350) + 19.2 ms reflection (920)
        let echo_at = |idx: usize| -> f32 {
            let e1 = if idx >= 350 { ref_sig[idx - 350] * 0.45 } else { 0.0 };
            let e2 = if idx >= 920 { ref_sig[idx - 920] * 0.18 } else { 0.0 };
            e1 + e2
        };

        // Phase 1 (0..150 blocks = 1.5 s): Pure far-end speaker echo -> filter must converge with ERLE > 10 dB!
        let mut mic_sq = 0.0f64;
        let mut out_sq = 0.0f64;
        let mut last_m = ChainMeters::default();
        for blk_idx in 0..150 {
            let base = blk_idx * BLOCK;
            let mut mic_blk = [0.0f32; BLOCK];
            let mut ref_blk = [0.0f32; BLOCK];
            for i in 0..BLOCK {
                ref_blk[i] = ref_sig[base + i];
                mic_blk[i] = echo_at(base + i);
            }
            if blk_idx >= 120 {
                mic_sq += mic_blk.iter().map(|&v| (v as f64) * (v as f64)).sum::<f64>();
            }
            last_m = chain.process_full(&mut mic_blk, Some(&ref_blk), None);
            assert!(mic_blk.iter().all(|v| v.is_finite()));
            if blk_idx >= 120 {
                out_sq += mic_blk.iter().map(|&v| (v as f64) * (v as f64)).sum::<f64>();
            }
        }
        let measured_erle = (10.0 * ((mic_sq + 1e-12) / (out_sq + 1e-12)).log10()) as f32;
        assert!(
            measured_erle > 12.0,
            "AEC failed to cancel delayed speaker echo: measured_erle={measured_erle:.1} dB, meter={:.1} dB",
            last_m.aec_erle_db
        );
        assert!(
            last_m.aec_erle_db > 10.0,
            "AEC live ERLE meter too low: {:.1} dB",
            last_m.aec_erle_db
        );

        // Phase 2 (150..210 blocks = 0.6 s): Double-talk! Inject near-end user speech ON TOP OF echo!
        let mut near_sq = 0.0f64;
        let mut dt_out_sq = 0.0f64;
        for blk_idx in 150..210 {
            let base = blk_idx * BLOCK;
            let mut mic_blk = [0.0f32; BLOCK];
            let mut ref_blk = [0.0f32; BLOCK];
            for i in 0..BLOCK {
                let t = (base + i) as f32 / SAMPLE_RATE;
                let near = (0.55 * (std::f32::consts::TAU * 220.0 * t).sin()
                    + 0.30 * (std::f32::consts::TAU * 440.0 * t).sin()
                    + 0.15 * (std::f32::consts::TAU * 880.0 * t).sin())
                    * 0.25;
                ref_blk[i] = ref_sig[base + i];
                mic_blk[i] = echo_at(base + i) + near;
                if blk_idx >= 165 {
                    near_sq += (near as f64) * (near as f64);
                }
            }
            chain.process_full(&mut mic_blk, Some(&ref_blk), None);
            assert!(mic_blk.iter().all(|v| v.is_finite()));
            if blk_idx >= 165 {
                dt_out_sq += mic_blk.iter().map(|&v| (v as f64) * (v as f64)).sum::<f64>();
            }
        }
        let near_rms = (near_sq / (45 * BLOCK) as f64).sqrt() as f32;
        let dt_rms = (dt_out_sq / (45 * BLOCK) as f64).sqrt() as f32;
        assert!(
            dt_rms > near_rms * 0.65 && dt_rms < near_rms * 1.45,
            "AEC double-talk distorted/canceled near-end voice: dt_rms={dt_rms:.4} vs near_rms={near_rms:.4}"
        );
    }

    #[test]
    fn voiceprint_enrollment_and_gate_passes_target_rejects_roommate() {
        // 1. Short/quiet recording must cleanly return Err
        let silence = vec![0.0f32; 48_000 * 2];
        assert!(enroll_voiceprint(&silence).is_err());

        // Helper: synthesize a distinct speaker voice (harmonic glottal pulse + formant coloring + proximity)
        let synth_target = |n: usize| -> f32 {
            let t = n as f32 / SAMPLE_RATE;
            // Subtle natural pitch vibrato around 125 Hz + rich low chest warmth (proximity)
            let f0 = 125.0 + 4.0 * (std::f32::consts::TAU * 1.3 * t).sin();
            let ph = std::f32::consts::TAU * f0 * t;
            let raw = 0.62 * ph.sin()
                + 0.45 * (2.0 * ph).sin()
                + 0.30 * (3.0 * ph).sin()
                + 0.22 * (4.0 * ph).sin()
                + 0.14 * (6.0 * ph).sin()
                + 0.08 * (10.0 * ph).sin();
            raw * db_to_lin(-18.0)
        };
        let synth_roommate = |n: usize| -> f32 {
            let t = n as f32 / SAMPLE_RATE;
            // Distinct far-field off-axis voice: higher 265 Hz pitch, thin bass (no proximity), bright mids, quieter
            let f0 = 265.0 + 6.0 * (std::f32::consts::TAU * 1.7 * t).sin();
            let ph = std::f32::consts::TAU * f0 * t;
            let raw = 0.10 * ph.sin()
                + 0.25 * (3.0 * ph).sin()
                + 0.55 * (5.0 * ph).sin()
                + 0.60 * (7.0 * ph).sin()
                + 0.45 * (9.0 * ph).sin()
                + 0.35 * (12.0 * ph).sin();
            raw * db_to_lin(-30.0)
        };

        // 2. Enroll 3 seconds of target close-mic speech (with a brief pause in the middle)
        let mut enroll_clip = Vec::with_capacity(48_000 * 3);
        for n in 0..(48_000 * 3) {
            if (60_000..72_000).contains(&n) {
                enroll_clip.push(0.0);
            } else {
                enroll_clip.push(synth_target(n));
            }
        }
        let prof = enroll_voiceprint(&enroll_clip).expect("target enrollment should succeed");
        assert!(prof.is_valid(), "enrolled profile should be valid: frames={}", prof.enrolled_frames);
        assert!(prof.f0_valid, "expected valid F0 estimate on voiced target speaker");
        assert!(
            (prof.f0_mean_hz - 125.0).abs() < 12.0,
            "expected F0 ~125 Hz, got {:.1} Hz",
            prof.f0_mean_hz
        );

        // 3. Wire VoiceprintGate into Chain and verify target passes (~0 dB) while roommate is rejected!
        let mut cs = ChainSettings::default();
        cs.noise.enabled = false;
        cs.highpass.enabled = false;
        cs.expander.enabled = false;
        cs.deesser.enabled = false;
        cs.eq.enabled = false;
        cs.compressor.enabled = false;
        cs.limiter.enabled = false;
        cs.voiceprint = VoiceprintSettings {
            enabled: true,
            strictness: 0.55,
            floor_db: -24.0,
        };
        let mut chain = Chain::new(cs);
        chain.set_voiceprint_profile(Some(prof));

        let mut blk = [0.0f32; BLOCK];
        let mut m_target = ChainMeters::default();
        for f in 0..45 {
            for (i, x) in blk.iter_mut().enumerate() {
                *x = synth_target(f * BLOCK + i);
            }
            m_target = chain.process(&mut blk);
        }
        assert!(
            m_target.voiceprint_match > 0.65,
            "target speaker match too low: {:.3}",
            m_target.voiceprint_match
        );
        assert!(
            m_target.voiceprint_red_db < 1.0,
            "target speaker should pass near 0 dB reduction, got {:.2} dB",
            m_target.voiceprint_red_db
        );

        // Brief 100 ms unvoiced consonant ('s' hiss at 6 kHz) right after target speech must stay open via 240 ms hold!
        let mut m_cons = ChainMeters::default();
        for f in 0..10 {
            for (i, x) in blk.iter_mut().enumerate() {
                let t = (f * BLOCK + i) as f32 / SAMPLE_RATE;
                *x = (std::f32::consts::TAU * 6000.0 * t).sin() * db_to_lin(-32.0);
            }
            m_cons = chain.process(&mut blk);
        }
        assert!(
            m_cons.voiceprint_red_db < 1.0,
            "240 ms hold should protect target unvoiced consonant, got {:.2} dB reduction",
            m_cons.voiceprint_red_db
        );

        // Now feed distinct off-axis roommate voice for 1.2 s -> hold expires and gate strongly attenuates!
        let mut m_roommate = ChainMeters::default();
        for f in 0..120 {
            for (i, x) in blk.iter_mut().enumerate() {
                *x = synth_roommate(f * BLOCK + i);
            }
            m_roommate = chain.process(&mut blk);
        }
        assert!(
            m_roommate.voiceprint_match < 0.35,
            "roommate match should be low, got {:.3}",
            m_roommate.voiceprint_match
        );
        assert!(
            m_roommate.voiceprint_red_db > 16.0,
            "roommate voice should be strongly attenuated toward -24 dB floor, got {:.2} dB",
            m_roommate.voiceprint_red_db
        );
    }

    #[test]
    fn dsp_fixes_headroom_softclip_voiceprint_gain_and_eq_curve_eval() {
        // 1. Clean peak -2 dBFS with Limiter at -1 dBFS and Output Gain 0 dB must stay bit-exact linear
        let mut cs = ChainSettings::default();
        cs.noise.enabled = false;
        cs.highpass.enabled = false;
        cs.expander.enabled = false;
        cs.deesser.enabled = false;
        cs.eq.enabled = false;
        cs.compressor.enabled = false;
        cs.limiter.enabled = true;
        cs.limiter.ceiling_db = -1.0;
        cs.output_gain_db = 0.0;
        let mut chain = Chain::new(cs);
        let amp = db_to_lin(-2.0); // ~0.794, below -1 dBFS (0.891)
        let mut blk = [0.0f32; BLOCK];
        for f in 0..10 {
            for (i, x) in blk.iter_mut().enumerate() {
                let t = (f * BLOCK + i) as f32 / SAMPLE_RATE;
                *x = (std::f32::consts::TAU * 1000.0 * t).sin() * amp;
            }
            chain.process(&mut blk);
        }
        let pk = blk.iter().fold(0.0f32, |a, &x| a.max(x.abs()));
        assert!((pk - amp).abs() < 0.005, "limiter-protected -2 dBFS tone was distorted: {pk} vs {amp}");

        // 2. SpectralProcessor::set_profile and learn_noise_profile must scrub NaN safely
        let mut bad_samples = vec![0.01f32; STFT_N * 4];
        bad_samples[10] = f32::NAN;
        let prof = learn_noise_profile(&bad_samples);
        assert!(prof.iter().all(|v| v.is_finite()), "noise profile must contain only finite values");
        let mut sp = SpectralProcessor::default();
        let mut bad_prof = vec![0.02f32; NOISE_PRINT_BINS];
        bad_prof[5] = f32::NAN;
        sp.set_profile(Some(&bad_prof), Some(0.0));
        let s = NoiseSettings { noise_print_enabled: true, noise_print_amount: 0.8, ..Default::default() };
        let mut b = [0.05f32; BLOCK];
        sp.process(&mut b, &s, 0.0);
        assert!(b.iter().all(|v| v.is_finite()));

        // 3. EqCurveEval matches eq_response_db exactly
        let eq = EqSettings::default();
        let dyn_off = [0.0, -2.5, 1.5, 0.0, 0.0];
        let eval = EqCurveEval::new(&eq, Some(&dyn_off));
        for hz in [60.0f32, 250.0, 1000.0, 3200.0, 10000.0] {
            assert!((eval.response_db(hz) - eq_response_db(&eq, Some(&dyn_off), hz)).abs() < 1e-5);
        }

        // 4. 192 kHz -> 48 kHz resampler uses 96-tap ultra tier and rejects 36 kHz alias > 80 dB
        let mut rs192 = Resampler::new(192_000, 48_000);
        let in_192: Vec<f32> = (0..24_000)
            .map(|i| (std::f64::consts::TAU * 36_000.0 * i as f64 / 192_000.0).sin() as f32)
            .collect();
        let mut out_48 = Vec::new();
        rs192.process(&in_192, &mut out_48);
        let tail_peak = out_48[400..].iter().fold(0.0f32, |a, &x| a.max(x.abs()));
        assert!(lin_to_db(tail_peak) < -80.0, "192->48 kHz 36 kHz stopband too weak: {:.1} dB", lin_to_db(tail_peak));

        // 5. VoiceprintGate compensates for runtime input_gain_db (doesn't false-reject boosted/cut target)
        let synth = |n: usize| -> f32 {
            let t = n as f32 / SAMPLE_RATE;
            (0.6 * (std::f32::consts::TAU * 130.0 * t).sin()
                + 0.35 * (std::f32::consts::TAU * 260.0 * t).sin()
                + 0.25 * (std::f32::consts::TAU * 390.0 * t).sin()
                + 0.15 * (std::f32::consts::TAU * 780.0 * t).sin())
                * 0.12
        };
        let clip: Vec<f32> = (0..(48_000 * 3)).map(synth).collect();
        let vp = enroll_voiceprint(&clip).expect("enroll");
        let mut vpg = VoiceprintGate::default();
        vpg.set_profile(Some(vp));
        let vps = VoiceprintSettings { enabled: true, strictness: 0.55, floor_db: -24.0 };
        // Runtime at -12 dB input gain should still pass target cleanly because input_gain_db is compensated
        let g_lin = db_to_lin(-12.0);
        for f in 0..45 {
            for (i, x) in blk.iter_mut().enumerate() {
                *x = synth(f * BLOCK + i) * g_lin;
            }
            vpg.process(&mut blk, &vps, Some(0.9), -12.0, 90.0);
        }
        assert!(vpg.reduction_db < 1.5, "input_gain_db-compensated target was rejected: {:.2} dB", vpg.reduction_db);
    }

    #[test]
    fn a_and_d_dsp_engines_work_cleanly() {
        // 1. Spectral De-Harshness suppresses narrowband 2.4 kHz resonant ring
        let mut sp = SpectralProcessor::default();
        let ns_s = NoiseSettings { deharsh_enabled: true, deharsh_amount: 0.85, ..Default::default() };
        assert!(spectral_is_active(&ns_s, None));
        let mut blk = [0.0f32; BLOCK];
        let mut out_rms = 0.0f32;
        for f in 0..35 {
            for (i, x) in blk.iter_mut().enumerate() {
                let t = (f * BLOCK + i) as f32 / SAMPLE_RATE;
                *x = 0.15 * (std::f32::consts::TAU * 2400.0 * t).sin();
            }
            sp.process(&mut blk, &ns_s, 0.0);
            if f == 34 {
                out_rms = (blk.iter().map(|v| v * v).sum::<f32>() / BLOCK as f32).sqrt();
            }
        }
        let in_rms = 0.15 / std::f32::consts::SQRT_2;
        assert!(sp.deharsh_red_db > 2.5, "deharsh_red_db too low: {:.2}", sp.deharsh_red_db);
        assert!(out_rms < in_rms * 0.72, "narrowband resonance was not attenuated: {out_rms} vs {in_rms}");

        // 2. Voiced-only Sub-Harmonic Proximity Bass excites voiced 150 Hz chest tone, ignores 6 kHz hiss
        let mut eq = Equalizer::default();
        let eq_s = EqSettings {
            enabled: true,
            sub_bass_enabled: true,
            sub_bass: 0.85,
            bands: [EqBand { gain_db: 0.0, ..Default::default() }; EQ_BANDS],
            ..Default::default()
        };
        eq.configure(&eq_s);
        let mut voiced_out = [0.0f32; BLOCK];
        for f in 0..25 {
            for (i, x) in voiced_out.iter_mut().enumerate() {
                let t = (f * BLOCK + i) as f32 / SAMPLE_RATE;
                *x = 0.18 * (std::f32::consts::TAU * 150.0 * t).sin();
            }
            eq.process(&mut voiced_out, &eq_s);
        }
        let v_rms = (voiced_out.iter().map(|v| v * v).sum::<f32>() / BLOCK as f32).sqrt();
        assert!(v_rms > 0.18 / std::f32::consts::SQRT_2 * 1.05, "voiced sub-bass did not lift chest energy: {v_rms}");

        eq.reset_state();
        let mut hiss_in = [0.0f32; BLOCK];
        let mut hiss_out = [0.0f32; BLOCK];
        for f in 0..20 {
            for (i, slot) in hiss_in.iter_mut().enumerate() {
                let t = (f * BLOCK + i) as f32 / SAMPLE_RATE;
                *slot = 0.12 * (std::f32::consts::TAU * 6000.0 * t).sin();
            }
            hiss_out = hiss_in;
            eq.process(&mut hiss_out, &eq_s);
        }
        let max_diff = hiss_in.iter().zip(hiss_out.iter()).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
        assert!(max_diff < 1e-3, "sub-bass leaked into unvoiced 6 kHz hiss: {max_diff}");

        // 3. 3-Band LR4 Multiband Compressor: flat sum when amount == 0, independent GR on loud low band
        let mut comp = Compressor::default();
        let mut cs = CompressorSettings {
            enabled: true,
            threshold_db: 0.0,
            makeup_db: 0.0,
            multiband_enabled: true,
            mb_amount: 0.0,
            ..Default::default()
        };
        comp.configure(&cs);
        for f in 0..20 {
            for (i, x) in blk.iter_mut().enumerate() {
                let t = (f * BLOCK + i) as f32 / SAMPLE_RATE;
                *x = 0.2 * (std::f32::consts::TAU * 1000.0 * t).sin();
            }
            comp.process(&mut blk, &cs, Some(0.9), false);
        }
        let flat_rms = (blk.iter().map(|v| v * v).sum::<f32>() / BLOCK as f32).sqrt();
        assert!((flat_rms - 0.2 / std::f32::consts::SQRT_2).abs() < 0.01, "LR4 3-band sum not unity: {flat_rms}");

        cs.mb_amount = 0.9;
        for f in 0..30 {
            for (i, x) in blk.iter_mut().enumerate() {
                let t = (f * BLOCK + i) as f32 / SAMPLE_RATE;
                *x = 0.4 * (std::f32::consts::TAU * 120.0 * t).sin();
            }
            comp.process(&mut blk, &cs, Some(0.9), false);
        }
        assert!(comp.mb_gr_db[0] > 2.0, "low band should compress loud 120 Hz: {:?}", comp.mb_gr_db);
        assert!(comp.mb_gr_db[2] < 0.2, "high band should stay untouched by 120 Hz: {:?}", comp.mb_gr_db);

        // 4. VAD-Gated Upward Compression lifts quiet speech (-38 dBFS) when VAD=0.9, stays 0 when VAD=0.05
        comp.reset_state();
        let up_s = CompressorSettings {
            enabled: true,
            threshold_db: 0.0,
            makeup_db: 0.0,
            upward_enabled: true,
            upward_amount: 0.9,
            upward_max_boost_db: 10.0,
            ..Default::default()
        };
        let quiet_amp = db_to_lin(-36.0);
        for f in 0..25 {
            for (i, x) in blk.iter_mut().enumerate() {
                let t = (f * BLOCK + i) as f32 / SAMPLE_RATE;
                *x = quiet_amp * (std::f32::consts::TAU * 500.0 * t).sin();
            }
            comp.process(&mut blk, &up_s, Some(0.9), false);
        }
        assert!(comp.upward_boost_db > 2.0, "upward lift did not boost quiet speech: {:.2} dB", comp.upward_boost_db);
        for f in 0..55 {
            for (i, x) in blk.iter_mut().enumerate() {
                let t = (f * BLOCK + i) as f32 / SAMPLE_RATE;
                *x = quiet_amp * (std::f32::consts::TAU * 500.0 * t).sin();
            }
            comp.process(&mut blk, &up_s, Some(0.05), false);
        }
        assert!(comp.upward_boost_db < 0.25, "upward lift boosted non-speech noise: {:.2} dB", comp.upward_boost_db);

        // 5. Pre-Limiter Soft Clipper shaves driven peaks cleanly and reports soft_clip_red_db
        let mut lim = Limiter::default();
        let lim_s = LimiterSettings {
            enabled: true,
            ceiling_db: -1.0,
            release_ms: 80.0,
            true_peak: true,
            soft_clip_enabled: true,
            soft_clip_drive_db: 6.0,
        };
        for f in 0..5 {
            for (i, x) in blk.iter_mut().enumerate() {
                let t = (f * BLOCK + i) as f32 / SAMPLE_RATE;
                *x = 0.7 * (std::f32::consts::TAU * 440.0 * t).sin();
            }
            lim.process(&mut blk, &lim_s);
        }
        assert!(lim.soft_clip_red_db > 1.5, "soft clipper did not shave driven peaks: {:.2} dB", lim.soft_clip_red_db);
        assert!(blk.iter().all(|v| v.is_finite() && v.abs() <= db_to_lin(-1.0) + 1e-4));

        // 6. Loudness-Matched Bypass tracks +6 dB makeup gain and applies it on bypass
        let mut ch_s = ChainSettings {
            loudness_matched_bypass: true,
            noise: NoiseSettings { enabled: false, ..Default::default() },
            highpass: HighPassSettings { enabled: false, ..Default::default() },
            expander: ExpanderSettings { enabled: false, ..Default::default() },
            deesser: DeEsserSettings { enabled: false, ..Default::default() },
            eq: EqSettings { enabled: false, ..Default::default() },
            compressor: CompressorSettings {
                enabled: true,
                threshold_db: 0.0,
                makeup_db: 6.0,
                ..Default::default()
            },
            limiter: LimiterSettings { enabled: false, ..Default::default() },
            ..Default::default()
        };
        let mut ch = Chain::new(ch_s);
        for f in 0..40 {
            for (i, x) in blk.iter_mut().enumerate() {
                let t = (f * BLOCK + i) as f32 / SAMPLE_RATE;
                *x = 0.1 * (std::f32::consts::TAU * 400.0 * t).sin();
            }
            let _ = ch.process(&mut blk);
        }
        ch_s.bypass = true;
        ch.update(ch_s);
        let mut m = ChainMeters::default();
        for f in 0..5 {
            for (i, x) in blk.iter_mut().enumerate() {
                let t = (f * BLOCK + i) as f32 / SAMPLE_RATE;
                *x = 0.1 * (std::f32::consts::TAU * 400.0 * t).sin();
            }
            m = ch.process(&mut blk);
        }
        assert!(m.bypass_match_db > 4.5, "loudness-matched bypass did not learn +6 dB: {:.2}", m.bypass_match_db);
        let bp_rms = (blk.iter().map(|v| v * v).sum::<f32>() / BLOCK as f32).sqrt();
        assert!(bp_rms > 0.1 / std::f32::consts::SQRT_2 * 1.5, "bypass signal was not loudness-matched: {bp_rms}");

        // 7. Creative VoiceFx (Radio, Pitch, RoomAir) stays finite and alters signal cleanly
        let mut vfx = VoiceFx::default();
        for mode in [VoiceFxMode::Radio, VoiceFxMode::Pitch, VoiceFxMode::RoomAir] {
            let vfs = VoiceFxSettings {
                enabled: true,
                mode,
                mix: 0.85,
                pitch_semitones: 4.0,
                radio_grit: 0.6,
                reverb_decay: 0.5,
            };
            for f in 0..15 {
                for (i, x) in blk.iter_mut().enumerate() {
                    let t = (f * BLOCK + i) as f32 / SAMPLE_RATE;
                    *x = 0.2 * (std::f32::consts::TAU * 440.0 * t).sin();
                }
                vfx.process(&mut blk, &vfs);
                assert!(blk.iter().all(|v| v.is_finite()), "VoiceFx {mode:?} emitted non-finite samples");
            }
        }
    }

    #[test]
    fn calib_and_filter_upgrades_work_cleanly() {
        // 1. YIN F0 detects deep 75 Hz male voice accurately (<2 Hz) and places HPF at 55 Hz
        let quiet_clean = vec![db_to_lin(-68.0); 110_400];
        let mut deep_voice = Vec::with_capacity(96_000);
        for i in 0..96_000 {
            let t = i as f32 / SAMPLE_RATE;
            let s = (0.55 * (std::f32::consts::TAU * 75.0 * t).sin()
                + 0.30 * (std::f32::consts::TAU * 150.0 * t).sin()
                + 0.15 * (std::f32::consts::TAU * 225.0 * t).sin())
                * db_to_lin(-22.0);
            deep_voice.push(s);
        }
        let mut weird_base = ChainSettings::default();
        weird_base.compressor.ratio = 10.0;
        weird_base.compressor.auto_makeup = false;
        let res_deep = analyze_calibration(&quiet_clean, &deep_voice, 0, &weird_base).expect("deep voice calib ok");
        let f0 = res_deep.voice_f0_hz.expect("YIN should detect 75 Hz F0");
        assert!((f0 - 75.0).abs() < 2.5, "YIN F0 inaccurate for 75 Hz voice: {f0:.2} Hz");
        assert_eq!(res_deep.proposed.highpass.freq, 55.0, "expected 55 Hz HPF for 75 Hz voice");
        assert!(
            res_deep.proposed.compressor.ratio <= 4.0 && res_deep.proposed.compressor.auto_makeup,
            "calibration should reset compressor ratio & enable auto_makeup, got ratio={}, auto={}",
            res_deep.proposed.compressor.ratio,
            res_deep.proposed.compressor.auto_makeup
        );

        // 2. Vocal-band voice trigger threshold ignores massive 60 Hz mains hum
        let hum_quiet: Vec<f32> = (0..110_400)
            .map(|i| {
                let t = i as f32 / SAMPLE_RATE;
                (std::f32::consts::TAU * 60.0 * t).sin() * db_to_lin(-22.0)
            })
            .collect();
        let trig_db = lin_to_db(estimate_voice_trigger_thresh(&hum_quiet));
        assert!(
            trig_db < -40.0,
            "60 Hz hum should not inflate 150-3500 Hz vocal trigger threshold: {trig_db:.1} dB"
        );

        // 3. Auto-Calibrate v1.8 tuning: thin proximity + wide spread + high crest + harsh 2.4 kHz ring
        let mut rng: u32 = 0xCAFE_BABE;
        let mut next_n = || {
            rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
            ((rng >> 8) as f32 / (1u32 << 24) as f32) * 2.0 - 1.0
        };
        let quiet_fan: Vec<f32> = (0..110_400).map(|_| next_n() * db_to_lin(-60.0)).collect();
        let mut complex_voice = Vec::with_capacity(144_000);
        for i in 0..144_000 {
            let t = i as f32 / SAMPLE_RATE;
            // Alternate soft (-36 dB) and loud (-20 dB) phrases for wide dynamic spread + sharp peaks
            let env = if (i / 24_000) % 2 == 0 {
                db_to_lin(-34.0)
            } else {
                db_to_lin(-20.0)
            };
            // Thin bass (weak 150 Hz), normal mid (900 Hz), broadband texture + harsh 2.4 kHz room ring
            let mut s = (0.08 * (std::f32::consts::TAU * 150.0 * t).sin()
                + 0.45 * (std::f32::consts::TAU * 900.0 * t).sin()
                + 0.55 * (std::f32::consts::TAU * 2400.0 * t).sin()
                + 0.08 * next_n())
                * env;
            // Inject occasional sharp transient peaks (>15 dB crest above median voice)
            if i % 4800 == 120 {
                s += 0.55;
            }
            complex_voice.push(s);
        }
        let res_cx = analyze_calibration(&quiet_fan, &complex_voice, 0, &weird_base).expect("complex calib ok");
        assert!(res_cx.proposed.compressor.upward_enabled, "wide spread should enable Upward Compression");
        assert!(res_cx.proposed.eq.sub_bass_enabled, "thin proximity should enable Proximity Bass");
        assert!(res_cx.proposed.limiter.soft_clip_enabled, "high crest should enable Soft Clip");
        assert!(
            res_cx.proposed.noise.deharsh_enabled,
            "narrowband 2.4 kHz ring should enable De-Harshness (harsh_peak_db={:.1})",
            res_cx.harsh_peak_db
        );

        // 4. De-Esser High Shelf mode catches 10.5 kHz air sibilance better than Bell; VAD protects De-Breath
        let mut de_bell = DeEsser::default();
        let mut de_shelf = DeEsser::default();
        let s_bell = DeEsserSettings {
            enabled: true,
            freq: 6500.0,
            threshold_db: -32.0,
            max_reduction_db: 12.0,
            smart_detect: false,
            shelf_mode: false,
            ..Default::default()
        };
        let s_shelf = DeEsserSettings { shelf_mode: true, ..s_bell };
        de_bell.configure(&s_bell);
        de_shelf.configure(&s_shelf);
        let mut bb = [0.0f32; BLOCK];
        let mut bs = [0.0f32; BLOCK];
        for f in 0..12 {
            for i in 0..BLOCK {
                let t = (f * BLOCK + i) as f32 / SAMPLE_RATE;
                let v = (std::f32::consts::TAU * 10_500.0 * t).sin() * 0.35;
                bb[i] = v;
                bs[i] = v;
            }
            de_bell.process_with_vad(&mut bb, &s_bell, None);
            de_shelf.process_with_vad(&mut bs, &s_shelf, None);
        }
        let rms_bell = (bb.iter().map(|v| v * v).sum::<f32>() / BLOCK as f32).sqrt();
        let rms_shelf = (bs.iter().map(|v| v * v).sum::<f32>() / BLOCK as f32).sqrt();
        assert!(
            rms_shelf < rms_bell * 0.75,
            "High Shelf De-Esser should attenuate 10.5 kHz more strongly than Bell: shelf={rms_shelf:.4} vs bell={rms_bell:.4}"
        );

        // VAD-aware De-Breath: high VAD (0.85 active speech) inhibits ducking; low VAD (0.10 inhale) ducks!
        let mut de_br = DeEsser::default();
        let s_br = DeEsserSettings {
            enabled: true,
            freq: 6500.0,
            threshold_db: 0.0,
            debreath_enabled: true,
            debreath_amount: 0.85,
            ..Default::default()
        };
        de_br.configure(&s_br);
        for f in 0..16 {
            for (i, x) in bb.iter_mut().enumerate() {
                let t = (f * BLOCK + i) as f32 / SAMPLE_RATE;
                *x = (std::f32::consts::TAU * 2400.0 * t).sin() * 0.08;
            }
            de_br.process_with_vad(&mut bb, &s_br, Some(0.85));
        }
        assert!(
            de_br.debreath_db > -0.5,
            "active speech VAD=0.85 should protect from De-Breath, got {} dB",
            de_br.debreath_db
        );
        for f in 16..32 {
            for (i, x) in bb.iter_mut().enumerate() {
                let t = (f * BLOCK + i) as f32 / SAMPLE_RATE;
                *x = (std::f32::consts::TAU * 2400.0 * t).sin() * 0.08;
            }
            de_br.process_with_vad(&mut bb, &s_br, Some(0.10));
        }
        assert!(
            de_br.debreath_db < -3.0,
            "unvoiced inhale VAD=0.10 should trigger De-Breath, got {} dB",
            de_br.debreath_db
        );

        // 5. Upward Compression no-VAD noise guard: steady -40 dB floor is NOT boosted when vad=None
        let mut comp = Compressor::default();
        let up_s = CompressorSettings {
            enabled: true,
            threshold_db: 0.0,
            makeup_db: 0.0,
            upward_enabled: true,
            upward_amount: 0.9,
            upward_max_boost_db: 10.0,
            ..Default::default()
        };
        let floor_amp = db_to_lin(-40.0);
        for f in 0..120 {
            for (i, x) in bb.iter_mut().enumerate() {
                let t = (f * BLOCK + i) as f32 / SAMPLE_RATE;
                *x = floor_amp * (std::f32::consts::TAU * 500.0 * t).sin();
            }
            comp.process(&mut bb, &up_s, None, false);
        }
        assert!(
            comp.upward_boost_db < 0.3,
            "steady floor with vad=None should not be boosted by upward compression: {:.2} dB",
            comp.upward_boost_db
        );

        // 6. Limiter O(1) monotonic deque + ADAA soft clipper stays strictly within ceiling at 12 dB drive
        let mut lim = Limiter::default();
        let lim_s = LimiterSettings {
            enabled: true,
            ceiling_db: -1.0,
            release_ms: 80.0,
            true_peak: true,
            soft_clip_enabled: true,
            soft_clip_drive_db: 12.0,
        };
        let ceil_lin = db_to_lin(-1.0);
        for f in 0..8 {
            for (i, x) in bb.iter_mut().enumerate() {
                let t = (f * BLOCK + i) as f32 / SAMPLE_RATE;
                *x = 0.85 * (std::f32::consts::TAU * 3200.0 * t).sin();
            }
            lim.process(&mut bb, &lim_s);
            assert!(
                bb.iter().all(|v| v.is_finite() && v.abs() <= ceil_lin + 1e-4),
                "ADAA soft clip + O(1) limiter exceeded ceiling"
            );
        }
        assert!(lim.soft_clip_red_db > 4.0, "ADAA soft clip red too low: {:.2}", lim.soft_clip_red_db);
    }
}
