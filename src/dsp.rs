//! Signal-processing building blocks. Everything here runs on the audio
//! thread at a fixed internal rate of 48 kHz in blocks of 480 samples (10 ms),
//! which is what RNNoise (nnnoiseless) needs.

use crate::settings::*;
use nnnoiseless::DenoiseState;

pub const SAMPLE_RATE: f32 = 48_000.0;
pub const BLOCK: usize = DenoiseState::FRAME_SIZE; // 480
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
        let f = freq.clamp(10.0, SAMPLE_RATE * 0.49);
        let w0 = 2.0 * std::f32::consts::PI * f / SAMPLE_RATE;
        (w0.cos(), w0.sin())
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
            self.z1 = z1;
            self.z2 = z2;
            y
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
// Noise suppression (RNNoise via nnnoiseless)
// ---------------------------------------------------------------------------
pub struct NoiseSuppressor {
    state: Box<DenoiseState<'static>>,
    scratch_in: [f32; BLOCK],
    scratch_out: [f32; BLOCK],
    /// Dry signal delayed by one frame so it lines up with the denoised output.
    dry_delay: [f32; BLOCK],
    /// Smooth internal pre-RNNoise gain normalizer (1.0..=4.0, unity net gain) so quiet
    /// 10-inch distant speech enters RNNoise in its neural sweet spot without warbling.
    norm_gain: f32,
    prev_norm_gain: f32,
    gate_gain: f32,
    vad_hold_blocks: usize,
    pub vad: f32,
}

impl NoiseSuppressor {
    pub fn new() -> Self {
        Self {
            state: DenoiseState::new(),
            scratch_in: [0.0; BLOCK],
            scratch_out: [0.0; BLOCK],
            dry_delay: [0.0; BLOCK],
            norm_gain: 1.0,
            prev_norm_gain: 1.0,
            gate_gain: 1.0,
            vad_hold_blocks: 0,
            vad: 0.0,
        }
    }

    pub fn reset_buffers(&mut self) {
        self.dry_delay.fill(0.0);
        self.norm_gain = 1.0;
        self.prev_norm_gain = 1.0;
        self.gate_gain = 1.0;
        self.vad_hold_blocks = 0;
    }

    pub fn process(&mut self, block: &mut [f32; BLOCK], s: &NoiseSettings) {
        // Pre-RNNoise adaptive gain normalization (unity net gain):
        // Quiet distant voices (-44 to -28 dBFS) get lifted up to +12 dB into RNNoise's
        // training sweet spot and scaled right back down after denoising. Close/loud voices
        // (peak >= 0.24) stay at 1.0x unchanged, and sudden peaks never clip RNNoise.
        let block_peak = block.iter().fold(0.0f32, |a, &x| a.max(x.abs()));
        if block_peak < 1e-4 {
            // Pure digital silence: relax back to 1.0x without amplifying quantization floor
            self.norm_gain = 1.0 + (self.norm_gain - 1.0) * 0.96;
        } else {
            let safe_cap = (0.85 / block_peak).clamp(1.0, 4.0);
            let desired = (0.24 / block_peak).clamp(1.0, 4.0);
            if desired < self.norm_gain {
                self.norm_gain = (self.norm_gain * 0.60 + desired * 0.40).min(safe_cap);
            } else {
                self.norm_gain = (self.norm_gain * 0.90 + desired * 0.10).min(safe_cap);
            }
        }
        let g_prev = self.prev_norm_gain;
        let g_curr = self.norm_gain;
        self.prev_norm_gain = g_curr;

        // nnnoiseless expects 16-bit sample scale.
        let scale_in = g_curr * 32768.0;
        for (d, x) in self.scratch_in.iter_mut().zip(block.iter()) {
            *d = *x * scale_in;
        }
        self.vad = self.state.process_frame(&mut self.scratch_out, &self.scratch_in);
        // Max attenuation cap in dB: mixing `floor * dry + (1 - floor) * wet` guarantees
        // at most `max_reduction_db` attenuation on noise while keeping speech at 0 dB loss.
        let floor = if s.max_reduction_db >= 59.5 { 0.0 } else { db_to_lin(-s.max_reduction_db.clamp(0.0, 60.0)) };
        let wet_amt = s.strength.clamp(0.0, 1.0) * (1.0 - floor);
        let dry_amt = 1.0 - wet_amt;

        // Optional voice-activity gate with 250 ms hold so brief VAD dips on softer/distant
        // syllables never chop words.
        const VAD_HOLD_BLOCKS: usize = 25; // 250 ms @ 10 ms/block
        let target = if !s.vad_gate {
            self.vad_hold_blocks = 0;
            1.0
        } else if self.vad >= s.vad_threshold {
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

        let inv_blk = 1.0 / BLOCK as f32;
        for i in 0..BLOCK {
            let t = i as f32 * inv_blk;
            // Match RNNoise's 50%-overlap synthesis window when scaling back down to unity gain
            let g_unscale = g_prev + (g_curr - g_prev) * t;
            let wet = self.scratch_out[i] / (32768.0 * g_unscale);
            let dry = self.dry_delay[i];
            self.dry_delay[i] = block[i];
            let g = start + (end - start) * t;
            block[i] = (wet * wet_amt + dry * dry_amt) * g;
        }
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
        for i in 0..STFT_N {
            re[i] = samples[pos + i] * win[i];
            im[i] = 0.0;
        }
        fft_in_place(&mut re, &mut im);
        for k in 0..NOISE_PRINT_BINS {
            let mag = (re[k] * re[k] + im[k] * im[k]).sqrt() as f64;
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
        }
    }
}

impl SpectralProcessor {
    pub fn set_profile(&mut self, prof: Option<&[f32]>, profile_gain_db: Option<f32>) {
        if let Some(p) = prof {
            if p.len() == NOISE_PRINT_BINS {
                self.profile.copy_from_slice(p);
                self.profile_gain_db = profile_gain_db;
                self.has_profile = p.iter().any(|&v| v > 1e-7);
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
    }

    pub fn process(&mut self, block: &mut [f32; BLOCK], s: &NoiseSettings, input_gain_db: f32) {
        let active = self.is_active(s);
        if !active {
            if self.was_active {
                self.reset_state();
            }
            return;
        }
        let fade_in = !self.was_active;
        let dry = if fade_in { Some(*block) } else { None };
        self.was_active = true;

        self.in_q.extend_from_slice(block);
        let use_np = s.noise_print_enabled && self.has_profile && s.noise_print_amount > 0.005;
        let np_amt = s.noise_print_amount.clamp(0.0, 1.0);
        let np_alpha = 0.65 + np_amt * 1.9;
        let np_floor = db_to_lin(-(8.0 + np_amt * 28.0));
        // Scale learned noise-print magnitude to track any post-learning changes to Input Gain
        let np_gain_lin = self
            .profile_gain_db
            .map_or(1.0, |ref_db| db_to_lin(input_gain_db - ref_db));
        let np_power_scale = np_gain_lin * np_gain_lin * np_alpha;

        let use_rev = s.dereverb_enabled && s.dereverb_amount > 0.005;
        let rev_amt = s.dereverb_amount.clamp(0.0, 1.0);
        let hop_ms = STFT_HOP as f32 * 1000.0 / SAMPLE_RATE;
        let rev_decay = (-hop_ms / s.dereverb_decay_ms.clamp(100.0, 800.0)).exp();
        let rev_inject = (1.0 - rev_decay) * 1.45;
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
                let p_sig = self.re[k] * self.re[k] + self.im[k] * self.im[k];
                let mut g = 1.0f32;
                if use_np {
                    let p_noise = self.profile[k] * self.profile[k] * np_power_scale;
                    let g_np = ((p_sig - p_noise).max(0.0) / (p_sig + 1e-12)).sqrt().clamp(np_floor, 1.0);
                    g *= g_np;
                }
                if use_rev {
                    let p_del = self.rev_delay[self.rev_pos][k];
                    self.rev_delay[self.rev_pos][k] = p_sig;
                    // Smooth leaky late-reverb estimator avoids trapping single consonant spikes
                    self.rev_late[k] = self.rev_late[k] * rev_decay + p_del * rev_inject;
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
            crossfade(block, &d, &wet);
        }
    }
}

// ---------------------------------------------------------------------------
// High-pass (12 or 24 dB/oct) + optional 50/60 Hz Power-Hum Notch Filter
// ---------------------------------------------------------------------------
#[derive(Default)]
pub struct HighPass {
    stages: [Biquad; 2],
    hum: [Biquad; 3],
}
impl HighPass {
    pub fn configure(&mut self, s: &HighPassSettings) {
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
            for (k, bq) in self.hum.iter_mut().enumerate() {
                if k < n {
                    bq.notch(base * (k + 1) as f32, 14.0);
                } else {
                    *bq = Biquad::default();
                }
            }
        } else {
            self.hum = [Biquad::default(); 3];
        }
    }
    pub fn reset_state(&mut self) {
        self.stages[0].reset_state();
        self.stages[1].reset_state();
        for bq in &mut self.hum {
            bq.reset_state();
        }
    }
    pub fn process(&mut self, block: &mut [f32; BLOCK]) {
        for x in block.iter_mut() {
            let mut y = self.stages[0].process(*x);
            y = self.stages[1].process(y);
            y = self.hum[0].process(y);
            y = self.hum[1].process(y);
            *x = self.hum[2].process(y);
        }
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
// De-esser (split-band + optional voice-aware relative sibilance detection)
// ---------------------------------------------------------------------------
#[derive(Default)]
pub struct DeEsser {
    detector: Biquad,
    voice_ref: Biquad,
    split: Biquad,
    env: f32,
    body_env: f32,
    gain_db: f32,
    pub reduction_db: f32,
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
        self.env = 0.0;
        self.body_env = 0.0;
        self.gain_db = 0.0;
        self.reduction_db = 0.0;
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
        let mut max_red = 0f32;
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
        }
        self.reduction_db = max_red;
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
            self.solo_bq.reset_state();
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
                self.dc_y1 = if y.is_finite() { y } else { 0.0 };
                *x = self.dc_y1;
            }
        }
        // Band solo: hear only the selected band region (click-free 10 ms crossfade in/out)
        if let Some(mut soloed) = pre {
            for x in soloed.iter_mut() {
                *x = self.solo_bq.process(*x);
            }
            let eqd = *block;
            match (self.was_solo, solo_now) {
                (false, true) => crossfade(block, &eqd, &soloed),
                (true, false) => crossfade(block, &soloed, &eqd),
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
                    let speed = s.leveler_speed.clamp(0.1, 1.0);
                    let max_step = 0.08 + speed * 0.24;
                    self.leveler_gain_db += err.max(-max_step);
                } else if err > 1.0 && self.lev_speech_frames >= 2 {
                    // Require >=20 ms confirmed speech before boosting so 10 ms clicks never nudge gain up
                    let speed = s.leveler_speed.clamp(0.1, 1.0);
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
            if self.leveler_gain_db.abs() > 0.01 {
                // Smoothly return to 0 dB when toggled off
                self.leveler_gain_db *= 0.85;
                if self.leveler_gain_db.abs() < 0.02 {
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
        self.reduction_db = max_red;
        self.input_db = lin_to_db(max_env);
    }
}

// ---------------------------------------------------------------------------
// Look-ahead peak limiter (1.5 ms) with a final safety clip
// ---------------------------------------------------------------------------
const LOOKAHEAD: usize = 72; // 1.5 ms @ 48 kHz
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
            let target = if self.active_count == 0 {
                1.0
            } else {
                self.req.iter().copied().fold(1.0f32, f32::min)
            };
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
    ns: NoiseSuppressor,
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
    pub expander_db: f32,
    pub expander_in_db: f32,
    pub deesser_db: f32,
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
            ns: NoiseSuppressor::new(),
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
        if s.highpass.steep != self.settings.highpass.steep {
            self.hp = HighPass::default();
        }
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
                // Run static Spectral Noise-Print & De-Reverb before RNNoise so neural suppression
                // receives a cleaner signal with fewer warbly artifacts.
                self.spectral.process(block, &s.noise, s.input_gain_db);
                self.ns.process(block, &s.noise);
                m.vad = self.ns.vad;
            }
            ModuleKind::HighPass => self.hp.process(block),
            ModuleKind::Expander => {
                self.exp.process(block, &s.expander);
                m.expander_db = self.exp.reduction_db;
                m.expander_in_db = self.exp.input_db;
            }
            ModuleKind::DeEsser => {
                self.de.process(block, &s.deesser);
                m.deesser_db = self.de.reduction_db;
            }
            ModuleKind::Eq => self.eq.process(block, &s.eq),
            ModuleKind::Compressor => {
                let vad_opt = s.noise.enabled.then_some(self.ns.vad);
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

        // Smooth input gain ramp (click-free gain slider drags)
        let in_g0 = self.last_in_gain;
        let in_g1 = db_to_lin(s.input_gain_db);
        self.last_in_gain = in_g1;
        for (i, x) in block.iter_mut().enumerate() {
            *x *= in_g0 + (in_g1 - in_g0) * (i as f32 * inv);
        }

        let mut m = ChainMeters { expander_in_db: -90.0, compressor_in_db: -90.0, ..Default::default() };
        let dry_chain = *block;

        let need_wet = !s.bypass || !self.was_bypass;
        if !s.bypass && self.was_bypass {
            // Returning from bypass: flush stale delay lines / filter state so no old ghost audio leaks out.
            self.ns.reset_buffers();
            self.spectral.reset_state();
            self.hp.reset_state();
            self.exp.reset_state();
            self.de.reset_state();
            self.eq.reset_state();
            self.comp.reset_state();
            self.lim.reset_state();
        }
        if need_wet {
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
        if !self.passthrough {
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
        let s = ExpanderSettings { enabled: true, threshold_db: -30.0, hysteresis_db: 0.0, ratio: 4.0, attack_ms: 1.0, release_ms: 5.0, range_db: 24.0, hold_ms: 200.0, lookahead_ms: 0.0, sc_hpf_hz: 0.0 };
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
        let mut ns = NoiseSuppressor::new();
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
            noise: NoiseSettings { enabled: false, ..Default::default() },
            highpass: HighPassSettings { enabled: false, ..Default::default() },
            expander: ExpanderSettings { enabled: true, threshold_db: -90.0, lookahead_ms: 10.0, ..Default::default() },
            deesser: DeEsserSettings { enabled: false, ..Default::default() },
            eq: EqSettings { enabled: false, ..Default::default() },
            compressor: CompressorSettings { enabled: false, ..Default::default() },
            limiter: LimiterSettings { enabled: true, ceiling_db: 0.0, release_ms: 50.0 },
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
        let s = LimiterSettings { enabled: true, ceiling_db: -6.0, release_ms: 50.0 };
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
        let mut ns = NoiseSuppressor::new();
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
        let s = ExpanderSettings { enabled: true, threshold_db: -30.0, hysteresis_db: 0.0, ratio: 4.0, attack_ms: 1.0, release_ms: 20.0, range_db: 24.0, hold_ms: 0.0, lookahead_ms: 0.0, sc_hpf_hz: 0.0 };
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
        let mut ns = NoiseSuppressor::new();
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
}
