//! All user-adjustable parameters. Everything in `ChainSettings` is `Copy` so
//! the audio thread can grab a snapshot without allocating.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub const EQ_BANDS: usize = 5;
pub const MODULE_COUNT: usize = 7;
pub const NOISE_PRINT_BINS: usize = 257; // 512-pt STFT half-spectrum + Nyquist

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ModuleKind {
    NoiseSuppression,
    HighPass,
    Expander,
    DeEsser,
    Eq,
    Compressor,
    Limiter,
}

impl ModuleKind {
    pub const ALL: [ModuleKind; MODULE_COUNT] = [
        ModuleKind::NoiseSuppression,
        ModuleKind::HighPass,
        ModuleKind::Expander,
        ModuleKind::DeEsser,
        ModuleKind::Eq,
        ModuleKind::Compressor,
        ModuleKind::Limiter,
    ];
    pub fn label(self) -> &'static str {
        match self {
            ModuleKind::NoiseSuppression => "NOISE SUPPRESSION",
            ModuleKind::HighPass => "HIGH-PASS",
            ModuleKind::Expander => "DOWNWARD EXPANDER",
            ModuleKind::DeEsser => "DE-ESSER",
            ModuleKind::Eq => "EQ",
            ModuleKind::Compressor => "COMPRESSOR",
            ModuleKind::Limiter => "LIMITER",
        }
    }
    pub fn short_label(self) -> &'static str {
        match self {
            ModuleKind::NoiseSuppression => "NOISE",
            ModuleKind::HighPass => "HPF",
            ModuleKind::Expander => "EXP",
            ModuleKind::DeEsser => "DE-ESS",
            ModuleKind::Eq => "EQ",
            ModuleKind::Compressor => "COMP",
            ModuleKind::Limiter => "LIM",
        }
    }
    pub fn description(self) -> &'static str {
        match self {
            ModuleKind::NoiseSuppression => {
                "Dual AI denoising (RNNoise Fast 10 ms or DeepFilterNet3 High Clarity 30 ms), De-Click mouth/keyboard softener, Spectral Noise-Print, and Room De-Reverb."
            }
            ModuleKind::HighPass => "Removes low rumble, desk bumps, 50/60 Hz power hum, and dynamic P/B plosive air blasts.",
            ModuleKind::Expander => "Look-ahead downward expander with open/close hysteresis and sidechain high-pass to reject rumble while preserving distant speech.",
            ModuleKind::DeEsser => "Voice-aware smart De-Esser for harsh 's'/'sh' sibilance plus a Smart De-Breath attenuator for loud inhales.",
            ModuleKind::Eq => "5-band parametric EQ with per-band Solo, Vocal Clarity (de-mud + presence), and broadcast Vocal Warmth saturation.",
            ModuleKind::Compressor => "VAD-gated Auto-Leveler (vocal rider) and soft-knee compressor with sidechain high-pass.",
            ModuleKind::Limiter => "Brick-wall safety limiter so the output never clips.",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DenoiserEngine {
    RnNoise,
    DeepFilterNet3,
}
impl DenoiserEngine {
    pub const ALL: [DenoiserEngine; 2] = [DenoiserEngine::RnNoise, DenoiserEngine::DeepFilterNet3];
    pub fn label(self) -> &'static str {
        match self {
            DenoiserEngine::RnNoise => "RNNoise (Fast · 10 ms)",
            DenoiserEngine::DeepFilterNet3 => "DeepFilterNet3 (High Clarity · 30 ms)",
        }
    }
    pub fn short_badge(self) -> &'static str {
        match self {
            DenoiserEngine::RnNoise => "RN",
            DenoiserEngine::DeepFilterNet3 => "DFN3",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NoiseSettings {
    pub enabled: bool,
    /// Neural denoiser backend: RNNoise (10 ms ultra-low latency) or DeepFilterNet3 (30 ms studio clarity).
    pub engine: DenoiserEngine,
    /// 0 = dry, 1 = fully denoised
    pub strength: f32,
    /// Maximum noise attenuation in dB (0..=60 dB; 60 dB = full suppression, 20–30 dB = natural floor).
    pub max_reduction_db: f32,
    pub vad_gate: bool,
    pub vad_threshold: f32,
    /// Minimum attenuation floor (dB) when the VAD gate closes (`-80.0` = hard mute, `-36.0` = natural floor).
    pub vad_gate_floor_db: f32,
    /// Short-window transient softener for wet mouth clicks, lip smacks, and sharp mechanical key ticks (0 ms latency).
    pub declick_enabled: bool,
    pub declick_amount: f32,
    /// Extend De-Click into the 400–2400 Hz mid-band (VAD-gated) to soften mechanical keyboard "thock" and desk taps.
    pub declick_midband: bool,
    /// Spectral Noise-Print ("Learn Room Noise") subtraction (ReaFIR-style)
    pub noise_print_enabled: bool,
    pub noise_print_amount: f32,
    /// Slowly adapt the spectral noise-print during confirmed silence pauses (e.g. ramping PC/GPU fans).
    pub noise_print_adaptive: bool,
    /// Room De-Reverb (echo/reflection tail reducer)
    pub dereverb_enabled: bool,
    pub dereverb_amount: f32,
    pub dereverb_decay_ms: f32,
    /// Dynamic Room Resonance / De-Harshness suppressor ("Soothe-lite", 250 Hz–5 kHz)
    pub deharsh_enabled: bool,
    pub deharsh_amount: f32,
}
impl Default for NoiseSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            engine: DenoiserEngine::RnNoise,
            strength: 1.0,
            max_reduction_db: 60.0,
            vad_gate: false,
            vad_threshold: 0.5,
            vad_gate_floor_db: -36.0,
            declick_enabled: false,
            declick_amount: 0.50,
            declick_midband: true,
            noise_print_enabled: false,
            noise_print_amount: 0.75,
            noise_print_adaptive: false,
            dereverb_enabled: false,
            dereverb_amount: 0.45,
            dereverb_decay_ms: 300.0,
            deharsh_enabled: false,
            deharsh_amount: 0.45,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum HumFilter {
    Off,
    Hz60,
    Hz50,
}
impl HumFilter {
    pub const ALL: [HumFilter; 3] = [HumFilter::Off, HumFilter::Hz60, HumFilter::Hz50];
    pub fn label(self) -> &'static str {
        match self {
            HumFilter::Off => "Off",
            HumFilter::Hz60 => "60 Hz (US / Americas)",
            HumFilter::Hz50 => "50 Hz (EU / Asia / UK)",
        }
    }
    pub fn base_hz(self) -> Option<f32> {
        match self {
            HumFilter::Off => None,
            HumFilter::Hz60 => Some(60.0),
            HumFilter::Hz50 => Some(50.0),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HighPassSettings {
    pub enabled: bool,
    pub freq: f32,
    /// 24 dB/oct instead of 12 dB/oct
    pub steep: bool,
    /// Optional narrow notch filter at 50/60 Hz + harmonics to remove electrical ground-loop hum
    pub hum_filter: HumFilter,
    pub hum_harmonics: u8,
    /// Up to 3 zero-latency surgical high-Q notch frequencies (Hz, 0.0 = off, 200..=12000 Hz)
    /// for GPU coil whine or 1 kHz USB power whine.
    pub whine_notches_hz: [f32; 3],
    /// Dynamic P/B plosive air-blast catcher (ducks 20-160 Hz ONLY on sudden low-end thumps)
    pub deplosive_enabled: bool,
    pub deplosive_amount: f32,
}
impl Default for HighPassSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            freq: 80.0,
            steep: true,
            hum_filter: HumFilter::Off,
            hum_harmonics: 3,
            whine_notches_hz: [0.0; 3],
            deplosive_enabled: false,
            deplosive_amount: 0.55,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExpanderSettings {
    pub enabled: bool,
    pub threshold_db: f32,
    /// Close threshold offset below `threshold_db` (hysteresis) to eliminate gate chatter.
    pub hysteresis_db: f32,
    pub ratio: f32,
    pub attack_ms: f32,
    pub release_ms: f32,
    pub range_db: f32,
    /// Keeps the expander fully open this long after the level drops below close threshold.
    pub hold_ms: f32,
    /// Look-ahead delay (0..=10 ms) so the gate opens before consonants hit (prevents word clipping).
    pub lookahead_ms: f32,
    /// Optional sidechain detector high-pass (0 = Off, 20..=250 Hz) so desk rumble/fan thrum
    /// never holds the gate open, letting you use lower thresholds for distant speech.
    pub sc_hpf_hz: f32,
    /// Modulate expander threshold using neural VAD speech probability so non-speech transients
    /// (keyboards/taps) stay closed while soft speech opens easily.
    pub vad_assist: bool,
    /// Strength of VAD-assisted threshold modulation (`0.0..=1.0`).
    pub vad_assist_amount: f32,
}
impl Default for ExpanderSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            threshold_db: -50.0,
            hysteresis_db: 4.0,
            ratio: 2.0,
            attack_ms: 2.0,
            release_ms: 150.0,
            range_db: 20.0,
            hold_ms: 80.0,
            lookahead_ms: 3.0,
            sc_hpf_hz: 100.0,
            vad_assist: false,
            vad_assist_amount: 0.6,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DeEsserSettings {
    pub enabled: bool,
    pub freq: f32,
    pub threshold_db: f32,
    pub max_reduction_db: f32,
    /// Compares sibilance energy against low-mid vocal body so normal voiced speech is never cut.
    pub smart_detect: bool,
    /// When true, uses a wide high-shelf split above `freq` instead of a narrow bell band so
    /// bright 8–12 kHz air harmonics on sharp 's' sounds are tamed together without lisping.
    pub shelf_mode: bool,
    /// Smoothly attenuates loud unvoiced breath inhales between phrases without chopping words.
    pub debreath_enabled: bool,
    pub debreath_amount: f32,
    /// Temporary audition mode: outputs only the detected sibilance band. Never saved to disk.
    #[serde(skip)]
    pub audition: bool,
}
impl Default for DeEsserSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            freq: 6500.0,
            threshold_db: -30.0,
            max_reduction_db: 8.0,
            smart_detect: true,
            shelf_mode: false,
            debreath_enabled: false,
            debreath_amount: 0.55,
            audition: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BandKind {
    LowShelf,
    Peak,
    HighShelf,
    HighPass,
    LowPass,
    Notch,
}
impl BandKind {
    #[allow(dead_code)]
    pub const ALL: [BandKind; 6] = [
        BandKind::LowShelf,
        BandKind::Peak,
        BandKind::HighShelf,
        BandKind::HighPass,
        BandKind::LowPass,
        BandKind::Notch,
    ];
    pub fn label(self) -> &'static str {
        match self {
            BandKind::LowShelf => "Low shelf",
            BandKind::Peak => "Peak",
            BandKind::HighShelf => "High shelf",
            BandKind::HighPass => "High-pass",
            BandKind::LowPass => "Low-pass",
            BandKind::Notch => "Notch",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EqBand {
    pub enabled: bool,
    pub kind: BandKind,
    pub freq: f32,
    pub gain_db: f32,
    pub q: f32,
    /// Dynamic EQ sidechain detection threshold in dBFS (`-60.0..=0.0`).
    pub dyn_threshold_db: f32,
    /// Dynamic EQ maximum gain swing in dB (`-12.0..=12.0`; `0.0` = static EQ, negative = dynamic cut, positive = dynamic boost).
    pub dyn_range_db: f32,
}
impl Default for EqBand {
    fn default() -> Self {
        Self {
            enabled: true,
            kind: BandKind::Peak,
            freq: 1000.0,
            gain_db: 0.0,
            q: 1.0,
            dyn_threshold_db: -24.0,
            dyn_range_db: 0.0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EqSettings {
    pub enabled: bool,
    pub bands: [EqBand; EQ_BANDS],
    /// Subtle broadcast tube/tape harmonic saturation
    pub warmth_enabled: bool,
    pub warmth: f32,
    /// Broadcast Vocal Clarity: removes boxy room mud (~320 Hz) and lifts consonant articulation (~3.2 kHz + gentle air)
    /// so speech stays crisp and intelligible even 10 inches away from the microphone.
    pub clarity_enabled: bool,
    pub clarity: f32,
    /// Voiced-only Sub-Harmonic Proximity Bass Exciter (80–160 Hz chest-voice warmth for thin headsets or distant mics)
    pub sub_bass_enabled: bool,
    pub sub_bass: f32,
    /// Temporary "listen to this band only" mode. Never saved to disk.
    #[serde(skip)]
    pub solo: Option<u8>,
}
impl Default for EqSettings {
    fn default() -> Self {
        let b = |kind, freq, gain_db, q| EqBand { enabled: true, kind, freq, gain_db, q, ..Default::default() };
        Self {
            enabled: true,
            warmth_enabled: false,
            warmth: 0.30,
            clarity_enabled: false,
            clarity: 0.35,
            sub_bass_enabled: false,
            sub_bass: 0.30,
            solo: None,
            bands: [
                b(BandKind::LowShelf, 120.0, 0.0, 0.707),
                b(BandKind::Peak, 300.0, -2.0, 1.0),
                b(BandKind::Peak, 1000.0, 0.0, 1.0),
                b(BandKind::Peak, 4000.0, 2.0, 1.0),
                b(BandKind::HighShelf, 10000.0, 1.0, 0.707),
            ],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CompressorSettings {
    pub enabled: bool,
    pub threshold_db: f32,
    pub ratio: f32,
    pub attack_ms: f32,
    pub release_ms: f32,
    pub knee_db: f32,
    pub makeup_db: f32,
    /// Optional sidechain detector high-pass (0 = Off, 20..=250 Hz) so plosives don't pump compression.
    pub sc_hpf_hz: f32,
    /// Detector blend: `0.0` = Peak, `1.0` = RMS / Opto for smoother vocal density.
    pub rms_mix: f32,
    /// Parallel compression wet/dry mix (`0.0` = dry, `1.0` = 100% compressed).
    pub wet_mix: f32,
    /// Automatically compensate average gain reduction instead of relying only on fixed `makeup_db`.
    pub auto_makeup: bool,
    /// VAD-gated Auto-Leveler (slow vocal rider targeting a consistent LUFS level during speech only).
    pub leveler_enabled: bool,
    pub leveler_target_lufs: f32,
    pub leveler_max_boost_db: f32,
    pub leveler_max_cut_db: f32,
    pub leveler_speed: f32,
    /// 3-Band Linkwitz-Riley Broadcast Multiband Compressor (Low / Mid / High).
    pub multiband_enabled: bool,
    pub mb_low_hz: f32,
    pub mb_high_hz: f32,
    pub mb_amount: f32,
    pub mb_low_trim_db: f32,
    pub mb_mid_trim_db: f32,
    pub mb_high_trim_db: f32,
    /// VAD-gated Upward Compression ("Whisper / Quiet Syllable Lift").
    pub upward_enabled: bool,
    pub upward_amount: f32,
    pub upward_max_boost_db: f32,
}
impl Default for CompressorSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            threshold_db: -24.0,
            ratio: 3.0,
            attack_ms: 5.0,
            release_ms: 120.0,
            knee_db: 6.0,
            makeup_db: 6.0,
            sc_hpf_hz: 100.0,
            rms_mix: 0.0,
            wet_mix: 1.0,
            auto_makeup: false,
            leveler_enabled: false,
            leveler_target_lufs: -16.0,
            leveler_max_boost_db: 12.0,
            leveler_max_cut_db: 12.0,
            leveler_speed: 0.45,
            multiband_enabled: false,
            mb_low_hz: 250.0,
            mb_high_hz: 3200.0,
            mb_amount: 0.55,
            mb_low_trim_db: 0.0,
            mb_mid_trim_db: 0.0,
            mb_high_trim_db: 0.0,
            upward_enabled: false,
            upward_amount: 0.45,
            upward_max_boost_db: 8.0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LimiterSettings {
    pub enabled: bool,
    pub ceiling_db: f32,
    pub release_ms: f32,
    /// 4x oversampled True-Peak (inter-sample peak) detection to prevent Opus/DAC clipping.
    pub true_peak: bool,
    /// Pre-limiter analog soft-clipper stage to transparently shave fast transients before the brick-wall ceiling.
    pub soft_clip_enabled: bool,
    pub soft_clip_drive_db: f32,
}
impl Default for LimiterSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            ceiling_db: -1.0,
            release_ms: 80.0,
            true_peak: true,
            soft_clip_enabled: false,
            soft_clip_drive_db: 3.0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AecSettings {
    pub enabled: bool,
    /// Adaptive echo cancellation strength (`0.0..=1.0`).
    pub strength: f32,
    /// Echo impulse-response tail length in milliseconds (`60.0..=200.0`).
    pub tail_ms: f32,
    /// Post-filter residual echo suppression (`0.0..=1.0`).
    pub residual_suppression: f32,
}
impl Default for AecSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            strength: 0.75,
            tail_ms: 120.0,
            residual_suppression: 0.55,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VoiceprintProfile {
    /// 16 log-energy/cepstral spectral-envelope band means for the target speaker.
    pub band_mean: [f32; 16],
    /// Per-band standard deviations (`>= 0.15`).
    pub band_std: [f32; 16],
    /// Enrolled fundamental frequency (pitch) mean in Hz (`65.0..=400.0`).
    pub f0_mean_hz: f32,
    /// Enrolled fundamental frequency standard deviation in Hz (`8.0..=150.0`).
    pub f0_std_hz: f32,
    /// Whether pitch statistics were reliably estimated during enrollment.
    pub f0_valid: bool,
    /// Enrolled proximity-effect low-to-mid ratio mean in dB (`-30.0..=30.0`).
    pub prox_mean_db: f32,
    /// Enrolled proximity-effect ratio standard deviation in dB (`1.5..=20.0`).
    pub prox_std_db: f32,
    /// Enrolled target speech RMS level in dBFS (`-60.0..=-3.0`).
    pub speech_rms_db: f32,
    /// Number of voiced frames accumulated during enrollment (`>= 30` is valid).
    pub enrolled_frames: u32,
}
impl Default for VoiceprintProfile {
    fn default() -> Self {
        Self {
            band_mean: [0.0; 16],
            band_std: [1.0; 16],
            f0_mean_hz: 140.0,
            f0_std_hz: 35.0,
            f0_valid: false,
            prox_mean_db: 0.0,
            prox_std_db: 6.0,
            speech_rms_db: -24.0,
            enrolled_frames: 0,
        }
    }
}
impl VoiceprintProfile {
    #[allow(dead_code)]
    pub fn is_valid(&self) -> bool {
        self.enrolled_frames >= 30
    }
    pub fn sanitize(&mut self) {
        let d = Self::default();
        for (v, dv) in self.band_mean.iter_mut().zip(d.band_mean.iter()) {
            *v = clean_f32(*v, *dv, -120.0, 120.0);
        }
        for (v, dv) in self.band_std.iter_mut().zip(d.band_std.iter()) {
            *v = clean_f32(*v, *dv, 0.15, 100.0);
        }
        self.f0_mean_hz = clean_f32(self.f0_mean_hz, d.f0_mean_hz, 65.0, 400.0);
        self.f0_std_hz = clean_f32(self.f0_std_hz, d.f0_std_hz, 8.0, 150.0);
        self.prox_mean_db = clean_f32(self.prox_mean_db, d.prox_mean_db, -30.0, 30.0);
        self.prox_std_db = clean_f32(self.prox_std_db, d.prox_std_db, 1.5, 20.0);
        self.speech_rms_db = clean_f32(self.speech_rms_db, d.speech_rms_db, -60.0, -3.0);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VoiceprintSettings {
    pub enabled: bool,
    /// Target-speaker match strictness (`0.0..=1.0`).
    pub strictness: f32,
    /// Attenuation floor applied to non-target background voices (`-48.0..=-6.0` dB).
    pub floor_db: f32,
}
impl Default for VoiceprintSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            strictness: 0.55,
            floor_db: -24.0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum VoiceFxMode {
    #[default]
    Off,
    Radio,
    Pitch,
    RoomAir,
}
impl VoiceFxMode {
    pub const ALL: [VoiceFxMode; 4] = [
        VoiceFxMode::Off,
        VoiceFxMode::Radio,
        VoiceFxMode::Pitch,
        VoiceFxMode::RoomAir,
    ];
    pub fn label(self) -> &'static str {
        match self {
            VoiceFxMode::Off => "Off",
            VoiceFxMode::Radio => "Walkie-Talkie / Radio",
            VoiceFxMode::Pitch => "Pitch Shift",
            VoiceFxMode::RoomAir => "Subtle Room Air",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VoiceFxSettings {
    /// Opt-in gate so clean broadcast users never see clutter or spend CPU when off.
    pub enabled: bool,
    pub mode: VoiceFxMode,
    /// Wet/dry blend (`0.0..=1.0`).
    pub mix: f32,
    /// Pitch shift in semitones (`-12.0..=12.0`).
    pub pitch_semitones: f32,
    /// Radio saturation grit (`0.0..=1.0`).
    pub radio_grit: f32,
    /// Room Air reverb decay (`0.15..=0.85`).
    pub reverb_decay: f32,
}
impl Default for VoiceFxSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            mode: VoiceFxMode::Off,
            mix: 0.75,
            pitch_semitones: 0.0,
            radio_grit: 0.45,
            reverb_decay: 0.40,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChainSettings {
    pub bypass: bool,
    /// Match bypassed output level to active-speech processed loudness so A/B bypass comparisons are honest.
    pub loudness_matched_bypass: bool,
    #[serde(skip)]
    pub muted: bool,
    pub input_gain_db: f32,
    pub output_gain_db: f32,
    pub order: [ModuleKind; MODULE_COUNT],
    pub noise: NoiseSettings,
    pub highpass: HighPassSettings,
    pub expander: ExpanderSettings,
    pub deesser: DeEsserSettings,
    pub eq: EqSettings,
    pub compressor: CompressorSettings,
    pub limiter: LimiterSettings,
    pub aec: AecSettings,
    pub voiceprint: VoiceprintSettings,
    pub voice_fx: VoiceFxSettings,
}
impl Default for ChainSettings {
    fn default() -> Self {
        Self {
            bypass: false,
            loudness_matched_bypass: false,
            muted: false,
            input_gain_db: 0.0,
            output_gain_db: 0.0,
            order: ModuleKind::ALL,
            noise: Default::default(),
            highpass: Default::default(),
            expander: Default::default(),
            deesser: Default::default(),
            eq: Default::default(),
            compressor: Default::default(),
            limiter: Default::default(),
            aec: Default::default(),
            voiceprint: Default::default(),
            voice_fx: Default::default(),
        }
    }
}

fn clean_f32(v: f32, default: f32, min: f32, max: f32) -> f32 {
    if v.is_finite() { v.clamp(min, max) } else { default }
}

impl ChainSettings {
    pub fn is_enabled(&self, k: ModuleKind) -> bool {
        match k {
            ModuleKind::NoiseSuppression => self.noise.enabled,
            ModuleKind::HighPass => self.highpass.enabled,
            ModuleKind::Expander => self.expander.enabled,
            ModuleKind::DeEsser => self.deesser.enabled,
            ModuleKind::Eq => self.eq.enabled,
            ModuleKind::Compressor => self.compressor.enabled,
            ModuleKind::Limiter => self.limiter.enabled,
        }
    }
    pub fn enabled_mut(&mut self, k: ModuleKind) -> &mut bool {
        match k {
            ModuleKind::NoiseSuppression => &mut self.noise.enabled,
            ModuleKind::HighPass => &mut self.highpass.enabled,
            ModuleKind::Expander => &mut self.expander.enabled,
            ModuleKind::DeEsser => &mut self.deesser.enabled,
            ModuleKind::Eq => &mut self.eq.enabled,
            ModuleKind::Compressor => &mut self.compressor.enabled,
            ModuleKind::Limiter => &mut self.limiter.enabled,
        }
    }
    pub fn reset_module(&mut self, k: ModuleKind) {
        let d = ChainSettings::default();
        match k {
            ModuleKind::NoiseSuppression => self.noise = d.noise,
            ModuleKind::HighPass => self.highpass = d.highpass,
            ModuleKind::Expander => self.expander = d.expander,
            ModuleKind::DeEsser => self.deesser = d.deesser,
            ModuleKind::Eq => self.eq = d.eq,
            ModuleKind::Compressor => self.compressor = d.compressor,
            ModuleKind::Limiter => self.limiter = d.limiter,
        }
    }
    /// Return `incoming` sanitized while preserving the user's microphone/room calibration
    /// (input gain, electrical hum notches, tonal whine notches, spectral noise-print,
    /// speaker-bleed AEC, and target-speaker voiceprint settings).
    #[allow(dead_code)]
    pub fn with_preserved_calibration(&self, mut incoming: ChainSettings) -> ChainSettings {
        incoming.input_gain_db = self.input_gain_db;
        incoming.highpass.hum_filter = self.highpass.hum_filter;
        incoming.highpass.hum_harmonics = self.highpass.hum_harmonics;
        incoming.highpass.whine_notches_hz = self.highpass.whine_notches_hz;
        incoming.noise.noise_print_enabled = self.noise.noise_print_enabled;
        incoming.noise.noise_print_amount = self.noise.noise_print_amount;
        incoming.noise.noise_print_adaptive = self.noise.noise_print_adaptive;
        incoming.aec = self.aec;
        incoming.voiceprint = self.voiceprint;
        incoming.sanitize();
        incoming
    }

    /// Make sure every module appears exactly once and all floats are finite & in safe DSP bounds
    /// (protects against hand-edited configs or crafted clipboard preset strings).
    pub fn sanitize(&mut self) {
        let mut seen = [false; MODULE_COUNT];
        let ok = self.order.iter().all(|k| {
            let i = ModuleKind::ALL.iter().position(|a| a == k).unwrap();
            !std::mem::replace(&mut seen[i], true)
        });
        if !ok {
            self.order = ModuleKind::ALL;
        }
        let d = ChainSettings::default();
        self.input_gain_db = clean_f32(self.input_gain_db, d.input_gain_db, -24.0, 24.0);
        self.output_gain_db = clean_f32(self.output_gain_db, d.output_gain_db, -24.0, 24.0);

        self.noise.strength = clean_f32(self.noise.strength, d.noise.strength, 0.0, 1.0);
        self.noise.max_reduction_db = clean_f32(self.noise.max_reduction_db, d.noise.max_reduction_db, 0.0, 60.0);
        self.noise.vad_threshold = clean_f32(self.noise.vad_threshold, d.noise.vad_threshold, 0.0, 1.0);
        self.noise.vad_gate_floor_db = clean_f32(self.noise.vad_gate_floor_db, d.noise.vad_gate_floor_db, -80.0, -6.0);
        self.noise.declick_amount = clean_f32(self.noise.declick_amount, d.noise.declick_amount, 0.0, 1.0);
        self.noise.noise_print_amount = clean_f32(self.noise.noise_print_amount, d.noise.noise_print_amount, 0.0, 1.0);
        self.noise.dereverb_amount = clean_f32(self.noise.dereverb_amount, d.noise.dereverb_amount, 0.0, 1.0);
        self.noise.dereverb_decay_ms = clean_f32(self.noise.dereverb_decay_ms, d.noise.dereverb_decay_ms, 100.0, 800.0);
        self.noise.deharsh_amount = clean_f32(self.noise.deharsh_amount, d.noise.deharsh_amount, 0.0, 1.0);

        self.highpass.freq = clean_f32(self.highpass.freq, d.highpass.freq, 20.0, 400.0);
        self.highpass.hum_harmonics = self.highpass.hum_harmonics.clamp(1, 3);
        for hz in &mut self.highpass.whine_notches_hz {
            if !hz.is_finite() || *hz <= 0.0 {
                *hz = 0.0;
            } else {
                *hz = hz.clamp(200.0, 12000.0);
            }
        }
        self.highpass.deplosive_amount = clean_f32(self.highpass.deplosive_amount, d.highpass.deplosive_amount, 0.0, 1.0);

        self.expander.threshold_db = clean_f32(self.expander.threshold_db, d.expander.threshold_db, -90.0, -10.0);
        self.expander.hysteresis_db = clean_f32(self.expander.hysteresis_db, d.expander.hysteresis_db, 0.0, 18.0);
        self.expander.ratio = clean_f32(self.expander.ratio, d.expander.ratio, 1.0, 10.0);
        self.expander.attack_ms = clean_f32(self.expander.attack_ms, d.expander.attack_ms, 0.1, 50.0);
        self.expander.release_ms = clean_f32(self.expander.release_ms, d.expander.release_ms, 10.0, 2000.0);
        self.expander.range_db = clean_f32(self.expander.range_db, d.expander.range_db, 0.0, 80.0);
        self.expander.hold_ms = clean_f32(self.expander.hold_ms, d.expander.hold_ms, 0.0, 500.0);
        self.expander.lookahead_ms = clean_f32(self.expander.lookahead_ms, d.expander.lookahead_ms, 0.0, 10.0);
        self.expander.sc_hpf_hz = clean_f32(self.expander.sc_hpf_hz, d.expander.sc_hpf_hz, 0.0, 250.0);
        self.expander.vad_assist_amount = clean_f32(self.expander.vad_assist_amount, d.expander.vad_assist_amount, 0.0, 1.0);
        self.eq.warmth = clean_f32(self.eq.warmth, d.eq.warmth, 0.0, 1.0);
        self.eq.clarity = clean_f32(self.eq.clarity, d.eq.clarity, 0.0, 1.0);
        self.eq.sub_bass = clean_f32(self.eq.sub_bass, d.eq.sub_bass, 0.0, 1.0);
        if self.eq.solo.is_some_and(|s| s as usize >= EQ_BANDS) {
            self.eq.solo = None;
        }

        self.deesser.freq = clean_f32(self.deesser.freq, d.deesser.freq, 2000.0, 12000.0);
        self.deesser.threshold_db = clean_f32(self.deesser.threshold_db, d.deesser.threshold_db, -60.0, 0.0);
        self.deesser.max_reduction_db = clean_f32(self.deesser.max_reduction_db, d.deesser.max_reduction_db, 0.0, 24.0);
        self.deesser.debreath_amount = clean_f32(self.deesser.debreath_amount, d.deesser.debreath_amount, 0.0, 1.0);

        for (b, db) in self.eq.bands.iter_mut().zip(d.eq.bands.iter()) {
            b.freq = clean_f32(b.freq, db.freq, 20.0, 20000.0);
            b.gain_db = clean_f32(b.gain_db, db.gain_db, -18.0, 18.0);
            b.q = clean_f32(b.q, db.q, 0.1, 10.0);
            b.dyn_threshold_db = clean_f32(b.dyn_threshold_db, db.dyn_threshold_db, -60.0, 0.0);
            b.dyn_range_db = clean_f32(b.dyn_range_db, db.dyn_range_db, -12.0, 12.0);
        }

        self.compressor.threshold_db = clean_f32(self.compressor.threshold_db, d.compressor.threshold_db, -60.0, 0.0);
        self.compressor.ratio = clean_f32(self.compressor.ratio, d.compressor.ratio, 1.0, 20.0);
        self.compressor.attack_ms = clean_f32(self.compressor.attack_ms, d.compressor.attack_ms, 0.1, 100.0);
        self.compressor.release_ms = clean_f32(self.compressor.release_ms, d.compressor.release_ms, 10.0, 1000.0);
        self.compressor.knee_db = clean_f32(self.compressor.knee_db, d.compressor.knee_db, 0.0, 24.0);
        self.compressor.makeup_db = clean_f32(self.compressor.makeup_db, d.compressor.makeup_db, 0.0, 24.0);
        self.compressor.sc_hpf_hz = clean_f32(self.compressor.sc_hpf_hz, d.compressor.sc_hpf_hz, 0.0, 250.0);
        self.compressor.rms_mix = clean_f32(self.compressor.rms_mix, d.compressor.rms_mix, 0.0, 1.0);
        self.compressor.wet_mix = clean_f32(self.compressor.wet_mix, d.compressor.wet_mix, 0.0, 1.0);
        self.compressor.leveler_target_lufs = clean_f32(self.compressor.leveler_target_lufs, d.compressor.leveler_target_lufs, -24.0, -10.0);
        self.compressor.leveler_max_boost_db = clean_f32(self.compressor.leveler_max_boost_db, d.compressor.leveler_max_boost_db, 0.0, 24.0);
        self.compressor.leveler_max_cut_db = clean_f32(self.compressor.leveler_max_cut_db, d.compressor.leveler_max_cut_db, 0.0, 18.0);
        self.compressor.leveler_speed = clean_f32(self.compressor.leveler_speed, d.compressor.leveler_speed, 0.0, 1.0);
        self.compressor.mb_low_hz = clean_f32(self.compressor.mb_low_hz, d.compressor.mb_low_hz, 100.0, 600.0);
        self.compressor.mb_high_hz = clean_f32(self.compressor.mb_high_hz, d.compressor.mb_high_hz, 1200.0, 8000.0);
        if self.compressor.mb_high_hz < self.compressor.mb_low_hz + 400.0 {
            self.compressor.mb_high_hz = (self.compressor.mb_low_hz + 400.0).min(8000.0);
        }
        self.compressor.mb_amount = clean_f32(self.compressor.mb_amount, d.compressor.mb_amount, 0.0, 1.0);
        self.compressor.mb_low_trim_db = clean_f32(self.compressor.mb_low_trim_db, d.compressor.mb_low_trim_db, -6.0, 6.0);
        self.compressor.mb_mid_trim_db = clean_f32(self.compressor.mb_mid_trim_db, d.compressor.mb_mid_trim_db, -6.0, 6.0);
        self.compressor.mb_high_trim_db = clean_f32(self.compressor.mb_high_trim_db, d.compressor.mb_high_trim_db, -6.0, 6.0);
        self.compressor.upward_amount = clean_f32(self.compressor.upward_amount, d.compressor.upward_amount, 0.0, 1.0);
        self.compressor.upward_max_boost_db = clean_f32(self.compressor.upward_max_boost_db, d.compressor.upward_max_boost_db, 0.0, 16.0);

        self.limiter.ceiling_db = clean_f32(self.limiter.ceiling_db, d.limiter.ceiling_db, -12.0, 0.0);
        self.limiter.release_ms = clean_f32(self.limiter.release_ms, d.limiter.release_ms, 10.0, 500.0);
        self.limiter.soft_clip_drive_db = clean_f32(self.limiter.soft_clip_drive_db, d.limiter.soft_clip_drive_db, 0.0, 12.0);

        self.aec.strength = clean_f32(self.aec.strength, d.aec.strength, 0.0, 1.0);
        self.aec.tail_ms = clean_f32(self.aec.tail_ms, d.aec.tail_ms, 60.0, 200.0);
        self.aec.residual_suppression = clean_f32(self.aec.residual_suppression, d.aec.residual_suppression, 0.0, 1.0);

        self.voiceprint.strictness = clean_f32(self.voiceprint.strictness, d.voiceprint.strictness, 0.0, 1.0);
        self.voiceprint.floor_db = clean_f32(self.voiceprint.floor_db, d.voiceprint.floor_db, -48.0, -6.0);

        self.voice_fx.mix = clean_f32(self.voice_fx.mix, d.voice_fx.mix, 0.0, 1.0);
        self.voice_fx.pitch_semitones = clean_f32(self.voice_fx.pitch_semitones, d.voice_fx.pitch_semitones, -12.0, 12.0);
        self.voice_fx.radio_grit = clean_f32(self.voice_fx.radio_grit, d.voice_fx.radio_grit, 0.0, 1.0);
        self.voice_fx.reverb_decay = clean_f32(self.voice_fx.reverb_decay, d.voice_fx.reverb_decay, 0.15, 0.85);
    }
}

// ---------------------------------------------------------------------------
// Global hotkeys, Mute modes, and Windows 7 Aero Glass tints
// ---------------------------------------------------------------------------
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MuteMode {
    Toggle,
    PushToMute,
    PushToTalk,
}
impl MuteMode {
    pub const ALL: [MuteMode; 3] = [MuteMode::Toggle, MuteMode::PushToMute, MuteMode::PushToTalk];
    pub fn label(self) -> &'static str {
        match self {
            MuteMode::Toggle => "Toggle (press)",
            MuteMode::PushToMute => "Push-to-Mute (hold)",
            MuteMode::PushToTalk => "Push-to-Talk (hold)",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AeroTint {
    Sky,
    Frost,
    Emerald,
    Graphite,
    Violet,
    Amber,
    Ruby,
    Custom,
}
impl AeroTint {
    pub const PRESETS: [AeroTint; 7] = [
        AeroTint::Sky,
        AeroTint::Frost,
        AeroTint::Emerald,
        AeroTint::Graphite,
        AeroTint::Violet,
        AeroTint::Amber,
        AeroTint::Ruby,
    ];
    pub fn label(self) -> &'static str {
        match self {
            AeroTint::Sky => "Sky",
            AeroTint::Frost => "Frost",
            AeroTint::Emerald => "Emerald",
            AeroTint::Graphite => "Graphite",
            AeroTint::Violet => "Violet",
            AeroTint::Amber => "Amber",
            AeroTint::Ruby => "Ruby",
            AeroTint::Custom => "Custom",
        }
    }
    /// Base RGB color used for the Aero glass tint & taskbar orb.
    pub fn rgb(self) -> [u8; 3] {
        match self {
            AeroTint::Sky => [86, 178, 246],
            AeroTint::Frost => [204, 224, 242],
            AeroTint::Emerald => [66, 198, 128],
            AeroTint::Graphite => [110, 124, 140],
            AeroTint::Violet => [156, 114, 232],
            AeroTint::Amber => [242, 178, 62],
            AeroTint::Ruby => [228, 86, 98],
            AeroTint::Custom => [86, 178, 246],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AnalyzerPalette {
    AeroSapphire,
    EmeraldStudio,
    MidnightObsidian,
    AmberBroadcast,
    SunsetNeon,
}
impl AnalyzerPalette {
    pub const ALL: [AnalyzerPalette; 5] = [
        AnalyzerPalette::AeroSapphire,
        AnalyzerPalette::EmeraldStudio,
        AnalyzerPalette::MidnightObsidian,
        AnalyzerPalette::AmberBroadcast,
        AnalyzerPalette::SunsetNeon,
    ];
    pub fn label(self) -> &'static str {
        match self {
            AnalyzerPalette::AeroSapphire => "Aero Sapphire",
            AnalyzerPalette::EmeraldStudio => "Emerald Studio",
            AnalyzerPalette::MidnightObsidian => "Midnight Obsidian",
            AnalyzerPalette::AmberBroadcast => "Amber Broadcast",
            AnalyzerPalette::SunsetNeon => "Sunset Neon",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MeterStyle {
    AeroGloss,
    SegmentedLed,
    MinimalFlat,
}
impl MeterStyle {
    pub const ALL: [MeterStyle; 3] = [
        MeterStyle::AeroGloss,
        MeterStyle::SegmentedLed,
        MeterStyle::MinimalFlat,
    ];
    pub fn label(self) -> &'static str {
        match self {
            MeterStyle::AeroGloss => "Aero Gloss",
            MeterStyle::SegmentedLed => "Studio LED",
            MeterStyle::MinimalFlat => "Minimal Flat",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum UiDensity {
    Comfortable,
    Compact,
}
impl UiDensity {
    pub const ALL: [UiDensity; 2] = [UiDensity::Comfortable, UiDensity::Compact];
    pub fn label(self) -> &'static str {
        match self {
            UiDensity::Comfortable => "Comfortable",
            UiDensity::Compact => "Compact",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MeterDecay {
    Fast,
    Normal,
    Slow,
}
impl MeterDecay {
    pub const ALL: [MeterDecay; 3] = [MeterDecay::Fast, MeterDecay::Normal, MeterDecay::Slow];
    pub fn label(self) -> &'static str {
        match self {
            MeterDecay::Fast => "Fast",
            MeterDecay::Normal => "Normal",
            MeterDecay::Slow => "Slow",
        }
    }
    pub fn peak_db_per_sec(self) -> f32 {
        match self {
            MeterDecay::Fast => 42.0,
            MeterDecay::Normal => 26.0,
            MeterDecay::Slow => 14.0,
        }
    }
}

/// Modifier bit flags for custom recorded hotkeys.
pub const HK_MOD_CTRL: u8 = 1;
pub const HK_MOD_ALT: u8 = 2;
pub const HK_MOD_SHIFT: u8 = 4;
pub const HK_MOD_WIN: u8 = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum HotkeyChoice {
    None,
    CtrlShiftM,
    CtrlShiftB,
    CtrlAltM,
    CtrlAltB,
    F9,
    F10,
    F11,
    F12,
    Pause,
    ScrollLock,
    /// Any user-recorded key combination (Windows virtual-key code + modifier flags).
    Custom { mods: u8, vk: u16 },
}

/// Whether a Windows virtual-key code is a bindable mouse button (`Mouse3` / `Mouse4` / `Mouse5`).
pub fn is_mouse_vk(vk: u16) -> bool {
    matches!(vk, 0x04..=0x06)
}

/// Whether a Windows virtual-key code is a standalone right-side modifier key
/// (`Right Shift` `0xA1`, `Right Ctrl` `0xA3`, `Right Alt` `0xA5`).
pub fn is_standalone_mod_vk(vk: u16) -> bool {
    matches!(vk, 0xA1 | 0xA3 | 0xA5)
}

/// Whether a Windows virtual-key code is a safe, bindable keyboard, mouse side/middle button,
/// or standalone right-side modifier key (excludes Left/Right mouse clicks, Escape, left/generic
/// modifier-only keys, and unassigned VKs).
pub fn is_bindable_vk(vk: u16) -> bool {
    is_mouse_vk(vk)
        || is_standalone_mod_vk(vk)
        || matches!(
            vk,
            0x08          // Backspace
            | 0x09        // Tab
            | 0x0D        // Enter
            | 0x13        // Pause
            | 0x14        // Caps Lock
            | 0x20..=0x28 // Space, PageUp/Down, End, Home, Arrows
            | 0x2D..=0x2E // Insert, Delete
            | 0x30..=0x39 // 0-9
            | 0x41..=0x5A // A-Z
            | 0x60..=0x6B // Numpad 0-9, *, +
            | 0x6D..=0x6F // Numpad -, ., /
            | 0x70..=0x87 // F1-F24
            | 0x90..=0x91 // Num Lock, Scroll Lock
            | 0xBA..=0xC0 // ; = , - . / `
            | 0xDB..=0xDE // [ \ ] '
        )
}

/// Human readable name for a Windows virtual-key code.
pub fn vk_name(vk: u16) -> String {
    match vk {
        0x04 => "Mouse3".into(),
        0x05 => "Mouse4".into(),
        0x06 => "Mouse5".into(),
        0x30..=0x39 | 0x41..=0x5A => ((vk as u8) as char).to_string(),
        0x70..=0x87 => format!("F{}", vk - 0x6F),
        0x08 => "Backspace".into(),
        0x09 => "Tab".into(),
        0x0D => "Enter".into(),
        0x13 => "Pause".into(),
        0x14 => "Caps Lock".into(),
        0x20 => "Space".into(),
        0x21 => "Page Up".into(),
        0x22 => "Page Down".into(),
        0x23 => "End".into(),
        0x24 => "Home".into(),
        0x25 => "Left".into(),
        0x26 => "Up".into(),
        0x27 => "Right".into(),
        0x28 => "Down".into(),
        0x2D => "Insert".into(),
        0x2E => "Delete".into(),
        0x60..=0x69 => format!("Num {}", vk - 0x60),
        0x6A => "Num *".into(),
        0x6B => "Num +".into(),
        0x6D => "Num -".into(),
        0x6E => "Num .".into(),
        0x6F => "Num /".into(),
        0x90 => "Num Lock".into(),
        0x91 => "Scroll Lock".into(),
        0xA1 => "Right Shift".into(),
        0xA3 => "Right Ctrl".into(),
        0xA5 => "Right Alt".into(),
        0xBA => ";".into(),
        0xBB => "=".into(),
        0xBC => ",".into(),
        0xBD => "-".into(),
        0xBE => ".".into(),
        0xBF => "/".into(),
        0xC0 => "`".into(),
        0xDB => "[".into(),
        0xDC => "\\".into(),
        0xDD => "]".into(),
        0xDE => "'".into(),
        _ => format!("Key 0x{vk:02X}"),
    }
}

impl HotkeyChoice {
    pub fn label(self) -> String {
        match self {
            HotkeyChoice::None => "Disabled".into(),
            HotkeyChoice::CtrlShiftM => "Ctrl + Shift + M".into(),
            HotkeyChoice::CtrlShiftB => "Ctrl + Shift + B".into(),
            HotkeyChoice::CtrlAltM => "Ctrl + Alt + M".into(),
            HotkeyChoice::CtrlAltB => "Ctrl + Alt + B".into(),
            HotkeyChoice::F9 => "F9".into(),
            HotkeyChoice::F10 => "F10".into(),
            HotkeyChoice::F11 => "F11".into(),
            HotkeyChoice::F12 => "F12".into(),
            HotkeyChoice::Pause => "Pause / Break".into(),
            HotkeyChoice::ScrollLock => "Scroll Lock".into(),
            HotkeyChoice::Custom { mods, vk } => {
                let mut s = String::new();
                for (bit, name) in [(HK_MOD_CTRL, "Ctrl"), (HK_MOD_ALT, "Alt"), (HK_MOD_SHIFT, "Shift"), (HK_MOD_WIN, "Win")] {
                    if mods & bit != 0 {
                        s.push_str(name);
                        s.push_str(" + ");
                    }
                }
                s.push_str(&vk_name(vk));
                s
            }
        }
    }

    /// (modifier flags, virtual-key code) for any hotkey, including the fixed presets.
    pub fn spec(self) -> Option<(u8, u16)> {
        match self {
            HotkeyChoice::None => None,
            HotkeyChoice::CtrlShiftM => Some((HK_MOD_CTRL | HK_MOD_SHIFT, b'M' as u16)),
            HotkeyChoice::CtrlShiftB => Some((HK_MOD_CTRL | HK_MOD_SHIFT, b'B' as u16)),
            HotkeyChoice::CtrlAltM => Some((HK_MOD_CTRL | HK_MOD_ALT, b'M' as u16)),
            HotkeyChoice::CtrlAltB => Some((HK_MOD_CTRL | HK_MOD_ALT, b'B' as u16)),
            HotkeyChoice::F9 => Some((0, 0x78)),
            HotkeyChoice::F10 => Some((0, 0x79)),
            HotkeyChoice::F11 => Some((0, 0x7A)),
            HotkeyChoice::F12 => Some((0, 0x7B)),
            HotkeyChoice::Pause => Some((0, 0x13)),
            HotkeyChoice::ScrollLock => Some((0, 0x91)),
            HotkeyChoice::Custom { mods, vk } => Some((mods & 0x0F, vk)),
        }
    }

    /// Two choices conflict if they resolve to the same physical key combination.
    pub fn conflicts_with(self, other: HotkeyChoice) -> bool {
        matches!((self.spec(), other.spec()), (Some(a), Some(b)) if a == b)
    }

    /// True when this hotkey uses a mouse button or standalone right-side modifier key
    /// and therefore must be handled via Windows Raw Input (`WM_INPUT`) rather than `RegisterHotKey`.
    #[allow(dead_code)]
    pub fn uses_raw_input(self) -> bool {
        self.spec().is_some_and(|(_, vk)| is_mouse_vk(vk) || is_standalone_mod_vk(vk))
    }
}

// ---------------------------------------------------------------------------
// Built-in starter presets
// ---------------------------------------------------------------------------
pub fn built_in_presets() -> Vec<(&'static str, ChainSettings)> {
    let band = |kind, freq, gain_db, q| EqBand { enabled: true, kind, freq, gain_db, q, ..Default::default() };

    let discord_clean = ChainSettings {
        noise: NoiseSettings { enabled: true, strength: 1.0, max_reduction_db: 36.0, vad_gate: false, vad_threshold: 0.45, ..Default::default() },
        highpass: HighPassSettings { enabled: true, freq: 85.0, steep: true, ..Default::default() },
        expander: ExpanderSettings { enabled: true, threshold_db: -52.0, ratio: 2.0, attack_ms: 2.0, release_ms: 150.0, range_db: 18.0, hold_ms: 80.0, ..Default::default() },
        deesser: DeEsserSettings { enabled: true, freq: 6500.0, threshold_db: -28.0, max_reduction_db: 7.0, smart_detect: true, debreath_enabled: false, debreath_amount: 0.45, audition: false, ..Default::default() },
        eq: EqSettings {
            enabled: true,
            warmth_enabled: false,
            warmth: 0.25,
            clarity_enabled: false,
            clarity: 0.30,
            solo: None,
            bands: [
                band(BandKind::LowShelf, 120.0, 0.5, 0.707),
                band(BandKind::Peak, 300.0, -2.0, 1.1),
                band(BandKind::Peak, 1000.0, 0.0, 1.0),
                band(BandKind::Peak, 3800.0, 2.0, 1.0),
                band(BandKind::HighShelf, 10000.0, 1.0, 0.707),
            ],
            ..Default::default()
        },
        compressor: CompressorSettings { enabled: true, threshold_db: -24.0, ratio: 3.0, attack_ms: 5.0, release_ms: 120.0, knee_db: 6.0, makeup_db: 6.0, ..Default::default() },
        limiter: LimiterSettings { enabled: true, ceiling_db: -1.0, release_ms: 80.0, ..Default::default() },
        ..ChainSettings::default()
    };

    let broadcast_warm = ChainSettings {
        noise: NoiseSettings { enabled: true, engine: DenoiserEngine::RnNoise, strength: 1.0, max_reduction_db: 24.0, vad_gate: false, vad_threshold: 0.4, ..Default::default() },
        highpass: HighPassSettings { enabled: true, freq: 70.0, steep: true, deplosive_enabled: true, deplosive_amount: 0.55, ..Default::default() },
        expander: ExpanderSettings { enabled: true, threshold_db: -54.0, ratio: 2.2, attack_ms: 2.0, release_ms: 180.0, range_db: 16.0, hold_ms: 100.0, ..Default::default() },
        deesser: DeEsserSettings { enabled: true, freq: 6200.0, threshold_db: -26.0, max_reduction_db: 9.0, smart_detect: true, debreath_enabled: true, debreath_amount: 0.50, audition: false, ..Default::default() },
        eq: EqSettings {
            enabled: true,
            warmth_enabled: true,
            warmth: 0.35,
            clarity_enabled: false,
            clarity: 0.25,
            solo: None,
            bands: [
                band(BandKind::LowShelf, 115.0, 3.0, 0.707),
                band(BandKind::Peak, 320.0, -3.0, 1.2),
                band(BandKind::Peak, 1200.0, 0.5, 1.0),
                band(BandKind::Peak, 3500.0, 2.5, 1.1),
                band(BandKind::HighShelf, 10000.0, 2.0, 0.707),
            ],
            ..Default::default()
        },
        compressor: CompressorSettings { enabled: true, threshold_db: -26.0, ratio: 3.8, attack_ms: 4.0, release_ms: 110.0, knee_db: 8.0, makeup_db: 8.5, sc_hpf_hz: 110.0, leveler_enabled: true, ..Default::default() },
        limiter: LimiterSettings { enabled: true, ceiling_db: -1.0, release_ms: 70.0, ..Default::default() },
        ..ChainSettings::default()
    };

    let noisy_room = ChainSettings {
        noise: NoiseSettings {
            enabled: true,
            engine: DenoiserEngine::DeepFilterNet3,
            strength: 1.0,
            max_reduction_db: 60.0,
            vad_gate: false,
            vad_threshold: 0.40,
            declick_enabled: true,
            declick_amount: 0.55,
            dereverb_enabled: true,
            dereverb_amount: 0.40,
            ..Default::default()
        },
        highpass: HighPassSettings { enabled: true, freq: 105.0, steep: true, deplosive_enabled: true, deplosive_amount: 0.55, ..Default::default() },
        expander: ExpanderSettings { enabled: true, threshold_db: -46.0, ratio: 3.0, attack_ms: 1.5, release_ms: 140.0, range_db: 28.0, hold_ms: 80.0, ..Default::default() },
        deesser: DeEsserSettings { enabled: true, freq: 6800.0, threshold_db: -28.0, max_reduction_db: 8.0, smart_detect: true, debreath_enabled: true, debreath_amount: 0.55, audition: false, ..Default::default() },
        eq: EqSettings {
            enabled: true,
            warmth_enabled: false,
            warmth: 0.20,
            clarity_enabled: true,
            clarity: 0.30,
            solo: None,
            bands: [
                band(BandKind::LowShelf, 130.0, -1.0, 0.707),
                band(BandKind::Peak, 350.0, -2.5, 1.0),
                band(BandKind::Peak, 1000.0, 0.0, 1.0),
                band(BandKind::Peak, 3500.0, 2.0, 1.0),
                band(BandKind::HighShelf, 11000.0, -1.0, 0.707),
            ],
            ..Default::default()
        },
        compressor: CompressorSettings { enabled: true, threshold_db: -22.0, ratio: 2.8, attack_ms: 6.0, release_ms: 130.0, knee_db: 6.0, makeup_db: 5.0, ..Default::default() },
        limiter: LimiterSettings { enabled: true, ceiling_db: -1.0, release_ms: 80.0, ..Default::default() },
        ..ChainSettings::default()
    };

    let studio_raw = ChainSettings {
        noise: NoiseSettings { enabled: false, ..Default::default() },
        highpass: HighPassSettings { enabled: true, freq: 60.0, steep: false, ..Default::default() },
        expander: ExpanderSettings { enabled: false, ..Default::default() },
        deesser: DeEsserSettings { enabled: false, ..Default::default() },
        eq: EqSettings {
            enabled: false,
            warmth_enabled: false,
            warmth: 0.0,
            clarity_enabled: false,
            clarity: 0.0,
            solo: None,
            bands: [
                band(BandKind::LowShelf, 120.0, 0.0, 0.707),
                band(BandKind::Peak, 300.0, 0.0, 1.0),
                band(BandKind::Peak, 1000.0, 0.0, 1.0),
                band(BandKind::Peak, 4000.0, 0.0, 1.0),
                band(BandKind::HighShelf, 10000.0, 0.0, 0.707),
            ],
            ..Default::default()
        },
        compressor: CompressorSettings { enabled: false, ..Default::default() },
        limiter: LimiterSettings { enabled: true, ceiling_db: -0.5, release_ms: 60.0, ..Default::default() },
        ..ChainSettings::default()
    };

    let relaxed_distance = ChainSettings {
        noise: NoiseSettings {
            enabled: true,
            engine: DenoiserEngine::DeepFilterNet3,
            strength: 1.0,
            max_reduction_db: 36.0,
            vad_gate: false,
            vad_threshold: 0.30,
            declick_enabled: true,
            declick_amount: 0.45,
            dereverb_enabled: true,
            dereverb_amount: 0.45,
            dereverb_decay_ms: 280.0,
            ..Default::default()
        },
        highpass: HighPassSettings { enabled: true, freq: 85.0, steep: true, deplosive_enabled: true, deplosive_amount: 0.50, ..Default::default() },
        expander: ExpanderSettings {
            enabled: true,
            threshold_db: -56.0,
            hysteresis_db: 5.0,
            ratio: 2.0,
            attack_ms: 1.5,
            release_ms: 180.0,
            range_db: 18.0,
            hold_ms: 160.0,
            lookahead_ms: 4.0,
            sc_hpf_hz: 120.0,
            ..Default::default()
        },
        deesser: DeEsserSettings {
            enabled: true,
            freq: 6800.0,
            threshold_db: -28.0,
            max_reduction_db: 7.0,
            smart_detect: true,
            debreath_enabled: true,
            debreath_amount: 0.55,
            audition: false,
            ..Default::default()
        },
        eq: EqSettings {
            enabled: true,
            warmth_enabled: false,
            warmth: 0.25,
            clarity_enabled: true,
            clarity: 0.45,
            solo: None,
            bands: [
                band(BandKind::LowShelf, 130.0, 2.0, 0.707),
                band(BandKind::Peak, 340.0, -1.5, 1.1),
                band(BandKind::Peak, 1000.0, 0.0, 1.0),
                band(BandKind::Peak, 3200.0, 1.5, 1.0),
                band(BandKind::HighShelf, 10500.0, 0.5, 0.707),
            ],
            ..Default::default()
        },
        compressor: CompressorSettings {
            enabled: true,
            threshold_db: -24.0,
            ratio: 2.6,
            attack_ms: 6.0,
            release_ms: 140.0,
            knee_db: 8.0,
            makeup_db: 6.0,
            sc_hpf_hz: 110.0,
            leveler_enabled: true,
            leveler_target_lufs: -16.0,
            leveler_max_boost_db: 20.0,
            leveler_max_cut_db: 12.0,
            leveler_speed: 0.52,
            ..Default::default()
        },
        limiter: LimiterSettings { enabled: true, ceiling_db: -1.0, release_ms: 80.0, ..Default::default() },
        ..ChainSettings::default()
    };

    let dynamic_xlr_sm7b = ChainSettings {
        input_gain_db: 12.0,
        noise: NoiseSettings {
            enabled: true,
            engine: DenoiserEngine::RnNoise,
            strength: 0.85,
            max_reduction_db: 22.0,
            vad_gate: false,
            vad_threshold: 0.40,
            ..Default::default()
        },
        highpass: HighPassSettings {
            enabled: true,
            freq: 75.0,
            steep: false,
            deplosive_enabled: true,
            deplosive_amount: 0.60,
            ..Default::default()
        },
        expander: ExpanderSettings {
            enabled: true,
            threshold_db: -50.0,
            hysteresis_db: 4.5,
            ratio: 2.2,
            attack_ms: 2.0,
            release_ms: 160.0,
            range_db: 18.0,
            hold_ms: 90.0,
            lookahead_ms: 3.0,
            sc_hpf_hz: 100.0,
            ..Default::default()
        },
        deesser: DeEsserSettings {
            enabled: true,
            freq: 6400.0,
            threshold_db: -28.0,
            max_reduction_db: 7.0,
            smart_detect: true,
            debreath_enabled: true,
            debreath_amount: 0.45,
            audition: false,
            ..Default::default()
        },
        eq: EqSettings {
            enabled: true,
            warmth_enabled: true,
            warmth: 0.25,
            clarity_enabled: false,
            clarity: 0.20,
            solo: None,
            bands: [
                band(BandKind::LowShelf, 110.0, 1.5, 0.707),
                band(BandKind::Peak, 300.0, -2.0, 1.1),
                band(BandKind::Peak, 1200.0, 0.0, 1.0),
                band(BandKind::Peak, 3600.0, 2.5, 1.0),
                band(BandKind::HighShelf, 10000.0, 1.5, 0.707),
            ],
            ..Default::default()
        },
        compressor: CompressorSettings {
            enabled: true,
            threshold_db: -24.0,
            ratio: 3.2,
            attack_ms: 8.0,
            release_ms: 130.0,
            knee_db: 8.0,
            makeup_db: 5.5,
            sc_hpf_hz: 100.0,
            rms_mix: 0.65,
            wet_mix: 0.85,
            auto_makeup: false,
            leveler_enabled: false,
            ..Default::default()
        },
        limiter: LimiterSettings { enabled: true, ceiling_db: -1.0, release_ms: 70.0, true_peak: true, ..Default::default() },
        ..ChainSettings::default()
    };

    let gaming_headset_rescue = ChainSettings {
        noise: NoiseSettings {
            enabled: true,
            engine: DenoiserEngine::DeepFilterNet3,
            strength: 1.0,
            max_reduction_db: 42.0,
            vad_gate: false,
            vad_threshold: 0.42,
            declick_enabled: true,
            declick_amount: 0.60,
            declick_midband: true,
            ..Default::default()
        },
        highpass: HighPassSettings {
            enabled: true,
            freq: 100.0,
            steep: true,
            deplosive_enabled: true,
            deplosive_amount: 0.65,
            ..Default::default()
        },
        expander: ExpanderSettings {
            enabled: true,
            threshold_db: -48.0,
            hysteresis_db: 4.5,
            ratio: 2.5,
            attack_ms: 1.8,
            release_ms: 145.0,
            range_db: 22.0,
            hold_ms: 90.0,
            lookahead_ms: 3.0,
            sc_hpf_hz: 110.0,
            vad_assist: true,
            vad_assist_amount: 0.55,
        },
        deesser: DeEsserSettings {
            enabled: true,
            freq: 6800.0,
            threshold_db: -26.0,
            max_reduction_db: 9.0,
            smart_detect: true,
            debreath_enabled: true,
            debreath_amount: 0.50,
            audition: false,
            ..Default::default()
        },
        eq: EqSettings {
            enabled: true,
            warmth_enabled: true,
            warmth: 0.30,
            clarity_enabled: true,
            clarity: 0.35,
            solo: None,
            bands: [
                band(BandKind::LowShelf, 140.0, 3.0, 0.707),
                band(BandKind::Peak, 380.0, -2.0, 1.1),
                band(BandKind::Peak, 1100.0, -1.0, 1.2),
                band(BandKind::Peak, 3400.0, 1.5, 1.0),
                band(BandKind::HighShelf, 9500.0, -1.5, 0.707),
            ],
            ..Default::default()
        },
        compressor: CompressorSettings {
            enabled: true,
            threshold_db: -24.0,
            ratio: 3.0,
            attack_ms: 5.0,
            release_ms: 120.0,
            knee_db: 7.0,
            makeup_db: 6.0,
            sc_hpf_hz: 110.0,
            rms_mix: 0.40,
            wet_mix: 1.0,
            auto_makeup: false,
            leveler_enabled: true,
            leveler_target_lufs: -16.0,
            leveler_max_boost_db: 14.0,
            leveler_max_cut_db: 12.0,
            leveler_speed: 0.48,
            ..Default::default()
        },
        limiter: LimiterSettings { enabled: true, ceiling_db: -1.0, release_ms: 75.0, true_peak: true, ..Default::default() },
        ..ChainSettings::default()
    };

    let late_night_whisper = ChainSettings {
        input_gain_db: 6.0,
        noise: NoiseSettings {
            enabled: true,
            engine: DenoiserEngine::DeepFilterNet3,
            strength: 1.0,
            max_reduction_db: 38.0,
            vad_gate: false,
            vad_threshold: 0.25,
            vad_gate_floor_db: -24.0,
            declick_enabled: true,
            declick_amount: 0.50,
            declick_midband: true,
            ..Default::default()
        },
        highpass: HighPassSettings {
            enabled: true,
            freq: 80.0,
            steep: true,
            deplosive_enabled: true,
            deplosive_amount: 0.45,
            ..Default::default()
        },
        expander: ExpanderSettings {
            enabled: true,
            threshold_db: -60.0,
            hysteresis_db: 5.0,
            ratio: 1.8,
            attack_ms: 1.5,
            release_ms: 200.0,
            range_db: 16.0,
            hold_ms: 150.0,
            lookahead_ms: 4.0,
            sc_hpf_hz: 110.0,
            vad_assist: true,
            vad_assist_amount: 0.70,
        },
        deesser: DeEsserSettings {
            enabled: true,
            freq: 6600.0,
            threshold_db: -30.0,
            max_reduction_db: 8.0,
            smart_detect: true,
            debreath_enabled: true,
            debreath_amount: 0.40,
            audition: false,
            ..Default::default()
        },
        eq: EqSettings {
            enabled: true,
            warmth_enabled: true,
            warmth: 0.20,
            clarity_enabled: true,
            clarity: 0.40,
            solo: None,
            bands: [
                band(BandKind::LowShelf, 130.0, 2.0, 0.707),
                band(BandKind::Peak, 320.0, -1.5, 1.0),
                band(BandKind::Peak, 1000.0, 0.0, 1.0),
                band(BandKind::Peak, 3200.0, 2.0, 1.0),
                band(BandKind::HighShelf, 10000.0, 0.5, 0.707),
            ],
            ..Default::default()
        },
        compressor: CompressorSettings {
            enabled: true,
            threshold_db: -28.0,
            ratio: 2.8,
            attack_ms: 5.0,
            release_ms: 130.0,
            knee_db: 8.0,
            makeup_db: 6.0,
            sc_hpf_hz: 100.0,
            rms_mix: 0.55,
            wet_mix: 1.0,
            auto_makeup: false,
            leveler_enabled: true,
            leveler_target_lufs: -15.0,
            leveler_max_boost_db: 22.0,
            leveler_max_cut_db: 12.0,
            leveler_speed: 0.55,
            ..Default::default()
        },
        limiter: LimiterSettings { enabled: true, ceiling_db: -1.0, release_ms: 70.0, true_peak: true, ..Default::default() },
        ..ChainSettings::default()
    };

    let ultra_low_latency_comms = ChainSettings {
        noise: NoiseSettings {
            enabled: true,
            engine: DenoiserEngine::RnNoise,
            strength: 1.0,
            max_reduction_db: 32.0,
            vad_gate: false,
            vad_threshold: 0.45,
            declick_enabled: true,
            declick_amount: 0.45,
            declick_midband: true,
            noise_print_enabled: false,
            dereverb_enabled: false,
            ..Default::default()
        },
        highpass: HighPassSettings {
            enabled: true,
            freq: 90.0,
            steep: true,
            deplosive_enabled: true,
            deplosive_amount: 0.50,
            ..Default::default()
        },
        expander: ExpanderSettings {
            enabled: true,
            threshold_db: -50.0,
            hysteresis_db: 4.0,
            ratio: 2.4,
            attack_ms: 1.5,
            release_ms: 120.0,
            range_db: 22.0,
            hold_ms: 70.0,
            lookahead_ms: 0.0,
            sc_hpf_hz: 110.0,
            vad_assist: true,
            vad_assist_amount: 0.50,
        },
        deesser: DeEsserSettings {
            enabled: true,
            freq: 6600.0,
            threshold_db: -28.0,
            max_reduction_db: 6.0,
            smart_detect: true,
            debreath_enabled: false,
            debreath_amount: 0.40,
            audition: false,
            ..Default::default()
        },
        eq: EqSettings {
            enabled: true,
            warmth_enabled: false,
            warmth: 0.0,
            clarity_enabled: true,
            clarity: 0.25,
            solo: None,
            bands: [
                band(BandKind::LowShelf, 120.0, 0.0, 0.707),
                band(BandKind::Peak, 320.0, -2.0, 1.1),
                band(BandKind::Peak, 1000.0, 0.0, 1.0),
                band(BandKind::Peak, 3600.0, 2.0, 1.0),
                band(BandKind::HighShelf, 10000.0, 0.5, 0.707),
            ],
            ..Default::default()
        },
        compressor: CompressorSettings {
            enabled: true,
            threshold_db: -22.0,
            ratio: 3.0,
            attack_ms: 4.0,
            release_ms: 100.0,
            knee_db: 6.0,
            makeup_db: 5.0,
            sc_hpf_hz: 110.0,
            ..Default::default()
        },
        limiter: LimiterSettings { enabled: true, ceiling_db: -1.0, release_ms: 60.0, true_peak: true, ..Default::default() },
        ..ChainSettings::default()
    };

    vec![
        ("Discord Clean", discord_clean),
        ("Desk / Relaxed Distance", relaxed_distance),
        ("Broadcast Warm", broadcast_warm),
        ("Dynamic XLR / SM7B", dynamic_xlr_sm7b),
        ("Gaming Headset Rescue", gaming_headset_rescue),
        ("Late-Night Whisper", late_night_whisper),
        ("Ultra-Low-Latency Comms", ultra_low_latency_comms),
        ("Noisy Room", noisy_room),
        ("Studio Raw (Safety Only)", studio_raw),
    ]
}

/// Concise 1-sentence hover tooltip for every built-in preset.
#[allow(dead_code)]
pub fn built_in_preset_description(name: &str) -> Option<&'static str> {
    match name {
        "Discord Clean" => Some("Balanced everyday voice chat chain with fast RNNoise, gentle gating, and crisp vocal EQ."),
        "Desk / Relaxed Distance" => Some("Tuned for mics 8–12 inches away using DeepFilterNet3, Room De-Reverb, Vocal Clarity, and Auto-Leveler."),
        "Broadcast Warm" => Some("Rich radio-style voice with low-end body, Warmth saturation, De-Plosive, De-Breath, and smooth leveling."),
        "Dynamic XLR / SM7B" => Some("High-gain (+12 dB) broadcast chain for low-output dynamic XLR mics with De-Plosive, RMS compression, and subtle Warmth."),
        "Gaming Headset Rescue" => Some("Transforms thin, clicky headset mics with DeepFilterNet3, mid-band De-Click, Clarity + Warmth body, and Auto-Leveler."),
        "Late-Night Whisper" => Some("Boosts quiet, low-volume speech cleanly using Auto-Leveler (-15 LUFS), DeepFilterNet3, and a gentle VAD-assisted expander."),
        "Ultra-Low-Latency Comms" => Some("Minimum-latency (~10 ms) competitive comms chain using RNNoise and zero-latency dynamics with no STFT stages."),
        "Noisy Room" => Some("Heavy noise rejection with DeepFilterNet3, De-Click, De-Reverb, and tighter gating for fans or keyboards."),
        "Studio Raw (Safety Only)" => Some("Minimal transparent chain with a gentle 60 Hz rumble cut and brick-wall safety limiter only."),
        _ => None,
    }
}

/// Everything that gets written to `mic_filter_config.json`.
/// How Mic Filter isolates its Windows playback stream from Windows 11 Process Loopback
/// (Discord Whole-Screen Share), preventing friends from hearing your mic twice on stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ScreenShareIsolation {
    /// Uses Shared Communications mode when Windows audio ducking is set to "Do nothing"
    /// (coexists with OBS/soundboards and also isolates Monitor); otherwise uses WASAPI
    /// Exclusive Mode on Virtual Cables so Windows never ducks your games or music.
    #[default]
    Auto,
    /// Shared WASAPI stream using `AudioCategory_Communications`. Invisible to Windows
    /// Process Loopback while sharing Virtual Cable cleanly with OBS/soundboards.
    SharedCommunications,
    /// Hardware-direct WASAPI Exclusive Mode on Virtual Cable outputs. Zero Windows ducking
    /// and invisible to both Process Loopback and legacy loopback, but prevents other apps
    /// from sharing the Virtual Cable at the same time.
    Exclusive,
    /// Standard shared WASAPI output (no isolation).
    Off,
}

impl ScreenShareIsolation {
    pub const ALL: &'static [Self] = &[Self::Auto, Self::SharedCommunications, Self::Exclusive, Self::Off];

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto (Recommended)",
            Self::SharedCommunications => "Shared Isolated (OBS-safe)",
            Self::Exclusive => "Exclusive (VB-Cable)",
            Self::Off => "Off (Standard)",
        }
    }
}

/// Per-microphone profile memory: switches preset, input channel, and Anti-AGC volume lock
/// automatically when a matching physical input device becomes active.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct DeviceProfile {
    pub device_name: String,
    pub preset_name: String,
    pub input_channel: Option<u16>,
    pub mic_vol_lock_pct: Option<f32>,
}

/// Per-application automatic preset switching rule (e.g. `obs64.exe` -> `"Broadcast Warm"`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppProfileRule {
    pub exe_name: String,
    pub preset_name: String,
    pub enabled: bool,
}
impl Default for AppProfileRule {
    fn default() -> Self {
        Self { exe_name: String::new(), preset_name: String::new(), enabled: true }
    }
}

/// Where the optional Secondary Output stream taps the DSP chain.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum SecondaryTap {
    /// Mirror of the main output (full DSP chain).
    PostChain,
    /// Lightly processed feed (HPF + Noise Suppression only, before heavy gating/compression).
    #[default]
    LightDenoised,
}
impl SecondaryTap {
    #[allow(dead_code)]
    pub const ALL: [SecondaryTap; 2] = [SecondaryTap::PostChain, SecondaryTap::LightDenoised];

    #[allow(dead_code)]
    pub fn label(self) -> &'static str {
        match self {
            SecondaryTap::PostChain => "Post-Chain (Mirror Main)",
            SecondaryTap::LightDenoised => "Light Tap (HPF + Denoise)",
        }
    }
}

/// Layout style for the floating In-Game Status OSD viewport.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum OsdStyle {
    #[default]
    Pill,
    VuStrip,
}
impl OsdStyle {
    pub const ALL: [OsdStyle; 2] = [OsdStyle::Pill, OsdStyle::VuStrip];
    pub fn label(self) -> &'static str {
        match self {
            OsdStyle::Pill => "Status Pill",
            OsdStyle::VuStrip => "Compact VU Strip",
        }
    }
}

/// Optional screen-corner anchor preset for the floating In-Game Status OSD.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum OsdCorner {
    #[default]
    Custom,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}
impl OsdCorner {
    pub const ALL: [OsdCorner; 5] = [
        OsdCorner::Custom,
        OsdCorner::TopLeft,
        OsdCorner::TopRight,
        OsdCorner::BottomLeft,
        OsdCorner::BottomRight,
    ];
    pub fn label(self) -> &'static str {
        match self {
            OsdCorner::Custom => "Free / Draggable",
            OsdCorner::TopLeft => "Top-Left",
            OsdCorner::TopRight => "Top-Right",
            OsdCorner::BottomLeft => "Bottom-Left",
            OsdCorner::BottomRight => "Bottom-Right",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub chain: ChainSettings,
    /// cpal device IDs (None = system default)
    pub input_device: Option<String>,
    pub output_device: Option<String>,
    /// Friendly device names saved alongside GUIDs for resilient fallback matching after USB/driver changes
    pub input_device_name: Option<String>,
    pub output_device_name: Option<String>,
    /// Optional failover input device if the preferred mic is unplugged or unavailable
    pub failover_input_device: Option<String>,
    pub failover_input_device_name: Option<String>,
    /// Optional headphone monitor output
    pub monitor_device: Option<String>,
    pub monitor_device_name: Option<String>,
    pub monitor_enabled: bool,
    pub monitor_volume_db: f32,
    /// Optional secondary output routing (e.g. simultaneous Discord + OBS split)
    pub secondary_output_enabled: bool,
    pub secondary_output_device: Option<String>,
    pub secondary_output_device_name: Option<String>,
    pub secondary_output_tap: SecondaryTap,
    /// Isolate Mic Filter's playback stream from Windows 11 Process Loopback (Discord Whole-Screen Share)
    pub screen_share_isolation: ScreenShareIsolation,
    /// Request `AUDCLNT_STREAMOPTIONS_RAW` on Windows WASAPI capture to bypass OEM APOs (with automatic fallback)
    pub raw_capture: bool,
    /// Opt-in `IAudioClient3::InitializeSharedAudioStream` minimum hardware period (~2.67–5 ms) on Windows shared streams
    pub low_latency_shared: bool,
    /// Optional playback device ID for AEC speaker-bleed loopback reference (`None` = Windows default playback device)
    pub aec_ref_device: Option<String>,
    pub aec_ref_device_name: Option<String>,
    /// Which channel of the input to use (None = mix all channels)
    pub input_channel: Option<u16>,
    /// Target output buffer in milliseconds
    pub buffer_ms: f32,
    pub auto_start: bool,
    pub auto_reconnect: bool,
    pub minimize_to_tray: bool,
    pub mute_hotkey: HotkeyChoice,
    pub mute_mode: MuteMode,
    pub ptt_release_ms: f32,
    pub bypass_hotkey: HotkeyChoice,
    pub preset_next_hotkey: HotkeyChoice,
    pub preset_prev_hotkey: HotkeyChoice,
    /// Preserve input gain, hum/whine notches, and noise-print settings when loading or importing presets
    pub lock_calibration_on_preset: bool,
    pub sound_cues: bool,
    /// Play a subtle VAD-gated warning chime when speaking while muted
    pub muted_talk_alert: bool,
    /// Floating in-game Aero status pill / VU strip (Muted / Hot / PTT / Clipping + customizable badges)
    pub osd_enabled: bool,
    pub osd_click_through: bool,
    pub osd_pos: Option<[f32; 2]>,
    pub osd_style: OsdStyle,
    pub osd_corner: OsdCorner,
    pub osd_scale: f32,
    pub osd_opacity: f32,
    pub osd_show_lufs: bool,
    pub osd_show_preset: bool,
    pub osd_show_gr: bool,
    pub osd_show_app_profile: bool,
    pub tray_notifications: bool,
    pub start_minimized: bool,
    pub minimize_button_to_tray: bool,
    pub setup_done: bool,
    /// Windows Mic Volume Lock (Anti-AGC Guard) — prevents Discord/Chrome/Steam from changing mic level
    pub mic_vol_lock_enabled: bool,
    pub mic_vol_lock_pct: f32,
    /// Mirror Mic Filter's mute state bidirectionally with the Windows capture endpoint hardware mute
    pub sync_windows_mic_mute: bool,
    /// Per-device and per-application auto-switching profiles
    pub device_profiles: Vec<DeviceProfile>,
    pub app_profile_rules: Vec<AppProfileRule>,
    pub auto_switch_profiles: bool,
    /// Opt-in localhost-only JSON status/control API for Stream Deck, Touch Portal, and OBS scripts
    pub api_enabled: bool,
    pub api_port: u16,
    /// Learned 257-bin room noise fingerprint for Spectral Noise-Print subtraction
    #[serde(skip_serializing_if = "Option::is_none")]
    pub noise_profile: Option<Vec<f32>>,
    /// Input gain (dB) that was baked into `noise_profile` when learned.
    /// Newly learned profiles are captured pre-gain (`Some(0.0)`) so changing Input Gain later
    /// automatically scales the noise profile to match. Legacy configs without this field (`None`)
    /// keep 1:1 scaling for backward compatibility.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub noise_profile_gain_db: Option<f32>,
    /// Enrolled target-speaker voiceprint profile for background-voice / roommate rejection
    #[serde(skip_serializing_if = "Option::is_none")]
    pub voiceprint_profile: Option<VoiceprintProfile>,
    pub aero_tint: AeroTint,
    /// Custom RGB tint used when `aero_tint == AeroTint::Custom`
    pub custom_tint_rgb: [u8; 3],
    pub aero_opacity: f32,
    pub aero_blur: bool,
    /// Intensity of Windows 7 diagonal glass light reflection streaks (0.0..=1.0)
    pub glass_sheen: f32,
    pub dark_mode: bool,
    pub match_windows_theme: bool,
    pub analyzer_palette: AnalyzerPalette,
    pub meter_style: MeterStyle,
    pub meter_decay: MeterDecay,
    pub ui_density: UiDensity,
    pub show_signal_flow: bool,
    pub mini_always_on_top: bool,
    pub mini_slim_bar: bool,
    pub sidebar_width: f32,
    pub sidebar_collapsed: bool,
    pub ui_zoom: f32,
    /// Built-in GitHub Releases auto-updater preferences
    pub auto_check_updates: bool,
    pub auto_download_updates: bool,
    pub install_update_on_exit: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub skipped_update_version: String,
    pub window_pos: Option<[f32; 2]>,
    pub window_size: Option<[f32; 2]>,
    pub mini_pos: Option<[f32; 2]>,
}
impl Default for AppConfig {
    fn default() -> Self {
        Self {
            chain: ChainSettings::default(),
            input_device: None,
            output_device: None,
            input_device_name: None,
            output_device_name: None,
            failover_input_device: None,
            failover_input_device_name: None,
            monitor_device: None,
            monitor_device_name: None,
            monitor_enabled: false,
            monitor_volume_db: 0.0,
            secondary_output_enabled: false,
            secondary_output_device: None,
            secondary_output_device_name: None,
            secondary_output_tap: SecondaryTap::LightDenoised,
            screen_share_isolation: ScreenShareIsolation::Auto,
            raw_capture: true,
            low_latency_shared: false,
            aec_ref_device: None,
            aec_ref_device_name: None,
            input_channel: None,
            buffer_ms: 30.0,
            auto_start: false,
            auto_reconnect: true,
            minimize_to_tray: true,
            mute_hotkey: HotkeyChoice::CtrlShiftM,
            mute_mode: MuteMode::Toggle,
            ptt_release_ms: 150.0,
            bypass_hotkey: HotkeyChoice::CtrlShiftB,
            preset_next_hotkey: HotkeyChoice::None,
            preset_prev_hotkey: HotkeyChoice::None,
            lock_calibration_on_preset: true,
            sound_cues: true,
            muted_talk_alert: true,
            osd_enabled: false,
            osd_click_through: true,
            osd_pos: None,
            osd_style: OsdStyle::Pill,
            osd_corner: OsdCorner::Custom,
            osd_scale: 1.0,
            osd_opacity: 0.85,
            osd_show_lufs: false,
            osd_show_preset: false,
            osd_show_gr: false,
            osd_show_app_profile: false,
            tray_notifications: true,
            start_minimized: false,
            minimize_button_to_tray: false,
            setup_done: false,
            mic_vol_lock_enabled: false,
            mic_vol_lock_pct: 85.0,
            sync_windows_mic_mute: false,
            device_profiles: Vec::new(),
            app_profile_rules: Vec::new(),
            auto_switch_profiles: true,
            api_enabled: false,
            api_port: 48123,
            noise_profile: None,
            noise_profile_gain_db: None,
            voiceprint_profile: None,
            aero_tint: AeroTint::Sky,
            custom_tint_rgb: [72, 168, 245],
            aero_opacity: 0.42,
            aero_blur: false,
            glass_sheen: 0.75,
            dark_mode: false,
            match_windows_theme: false,
            analyzer_palette: AnalyzerPalette::AeroSapphire,
            meter_style: MeterStyle::AeroGloss,
            meter_decay: MeterDecay::Normal,
            ui_density: UiDensity::Comfortable,
            show_signal_flow: true,
            mini_always_on_top: true,
            mini_slim_bar: false,
            sidebar_width: 316.0,
            sidebar_collapsed: false,
            ui_zoom: 1.0,
            auto_check_updates: true,
            auto_download_updates: true,
            install_update_on_exit: true,
            skipped_update_version: String::new(),
            window_pos: None,
            window_size: None,
            mini_pos: None,
        }
    }
}

static EXE_DIR_CACHE: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
static PORTABLE_MODE_CACHE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

/// Directory containing the running executable (cached once at startup).
pub fn exe_dir() -> PathBuf {
    EXE_DIR_CACHE
        .get_or_init(|| {
            std::env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(|p| p.to_path_buf()))
                .unwrap_or_else(|| PathBuf::from("."))
        })
        .clone()
}

/// Portable mode is active whenever `mic_filter_config.json` or `portable.txt`
/// sits next to the executable at startup. Otherwise app data lives cleanly in `%LOCALAPPDATA%\Mic Filter`
/// so users can run `MicFilter.exe` directly from Desktop or Downloads without extra files beside it.
pub fn is_portable_mode() -> bool {
    *PORTABLE_MODE_CACHE.get_or_init(|| {
        let dir = exe_dir();
        dir.join("mic_filter_config.json").exists() || dir.join("portable.txt").exists()
    })
}

/// Active directory for config, presets, backups, and exported mic-check recordings.
pub fn data_dir() -> PathBuf {
    if is_portable_mode() {
        return exe_dir();
    }
    #[cfg(windows)]
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        let p = PathBuf::from(local);
        if !p.as_os_str().is_empty() {
            return p.join("Mic Filter");
        }
    }
    exe_dir()
}

pub fn config_path() -> PathBuf {
    data_dir().join("mic_filter_config.json")
}
pub fn presets_dir() -> PathBuf {
    data_dir().join("presets")
}
pub fn backups_dir() -> PathBuf {
    data_dir().join("backups")
}
pub fn recordings_dir() -> PathBuf {
    data_dir().join("recordings")
}

/// Find the first unused `<prefix>_NNN<suffix>` path inside `dir`.
pub fn next_numbered_path(dir: &std::path::Path, prefix: &str, suffix: &str) -> PathBuf {
    for n in 1..10_000 {
        let p = dir.join(format!("{prefix}_{n:03}{suffix}"));
        if !p.exists() {
            return p;
        }
    }
    dir.join(format!("{prefix}_overflow{suffix}"))
}

/// Maximum JSON file size read from disk (2 MiB) to guard against accidental/corrupted multi-GB files.
const MAX_JSON_FILE_BYTES: u64 = 2 * 1024 * 1024;

/// Read a UTF-8 file up to `max_bytes` so corrupted or hostile huge files never OOM the app.
fn read_bounded_string(path: &std::path::Path, max_bytes: u64) -> Result<String, String> {
    use std::io::Read;
    let f = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let meta_len = f.metadata().map(|m| m.len()).unwrap_or(0);
    if meta_len > max_bytes {
        return Err(format!("File exceeds maximum size ({max_bytes} bytes)"));
    }
    let mut buf = Vec::with_capacity((meta_len as usize).min(64 * 1024));
    let mut reader = f.take(max_bytes.saturating_add(1));
    reader.read_to_end(&mut buf).map_err(|e| e.to_string())?;
    if buf.len() as u64 > max_bytes {
        return Err(format!("File exceeds maximum size ({max_bytes} bytes)"));
    }
    String::from_utf8(buf).map_err(|e| e.to_string())
}

/// Strip a UTF-8 BOM (`\u{feff}`) if a user edited a JSON file in Windows Notepad or PowerShell.
fn strip_bom(s: &str) -> &str {
    s.trim_start_matches('\u{feff}')
}

/// Atomically write `contents` to `path` via a sibling `.tmp` file so a crash or power
/// loss mid-save can never leave a zero-byte or half-written JSON settings file.
fn atomic_write(path: &std::path::Path, contents: &str) -> Result<(), String> {
    let mut tmp = path.as_os_str().to_os_string();
    tmp.push(".tmp");
    let tmp_path = PathBuf::from(tmp);
    let write_res: std::io::Result<()> = (|| {
        use std::io::Write;
        let mut f = std::fs::File::create(&tmp_path)?;
        f.write_all(contents.as_bytes())?;
        f.sync_all()
    })();
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(e.to_string());
    }
    let mut last_err = None;
    for attempt in 0..5 {
        match std::fs::rename(&tmp_path, path) {
            Ok(()) => return Ok(()),
            Err(e) => {
                last_err = Some(e);
                if attempt < 4 {
                    std::thread::sleep(std::time::Duration::from_millis(25));
                }
            }
        }
    }
    let _ = std::fs::remove_file(&tmp_path);
    Err(last_err.map_or_else(|| "Could not replace settings file".into(), |e| e.to_string()))
}

/// Write the full app configuration (devices, hotkeys, chain, appearance) to `backups\`.
pub fn export_settings_backup(cfg: &AppConfig) -> Result<PathBuf, String> {
    let dir = backups_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = next_numbered_path(&dir, "MicFilter_Settings", ".json");
    let s = serde_json::to_string_pretty(cfg).map_err(|e| e.to_string())?;
    atomic_write(&path, &s)?;
    Ok(path)
}

pub fn list_settings_backups() -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(backups_dir())
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .filter_map(|e| {
                    let p = e.path();
                    if !p.is_file() || !p.extension()?.eq_ignore_ascii_case("json") {
                        return None;
                    }
                    Some(p.file_name()?.to_string_lossy().into_owned())
                })
                .collect()
        })
        .unwrap_or_default();
    v.sort_by(|a, b| {
        let num = |s: &str| {
            s.strip_suffix(".json")
                .or_else(|| s.strip_suffix(".JSON"))
                .and_then(|stem| stem.rsplit('_').next())
                .and_then(|n| n.parse::<u64>().ok())
        };
        match (num(a), num(b)) {
            (Some(na), Some(nb)) => nb.cmp(&na).then_with(|| b.cmp(a)),
            _ => b.cmp(a),
        }
    });
    v
}

pub fn load_settings_backup(file_name: &str) -> Result<AppConfig, String> {
    // Only allow a single plain file name inside backups\ (no path traversal or empty/dot names).
    let mut comps = std::path::Path::new(file_name).components();
    let valid = matches!(comps.next(), Some(std::path::Component::Normal(_)))
        && comps.next().is_none()
        && !file_name.contains(['/', '\\', ':']);
    if !valid {
        return Err("Invalid backup name".into());
    }
    let s = read_bounded_string(&backups_dir().join(file_name), MAX_JSON_FILE_BYTES)?;
    let mut c: AppConfig =
        serde_json::from_str(strip_bom(&s)).map_err(|e| format!("Not a valid Mic Filter settings file: {e}"))?;
    c.sanitize();
    Ok(c)
}

impl AppConfig {
    pub fn effective_tint_rgb(&self) -> [u8; 3] {
        if self.aero_tint == AeroTint::Custom {
            self.custom_tint_rgb
        } else {
            self.aero_tint.rgb()
        }
    }

    /// Replace `self.chain` with `incoming`, optionally preserving the user's mic/room calibration
    /// (input gain, hum/whine notches, and noise-print settings) while retaining transient mute state.
    #[allow(dead_code)]
    pub fn apply_preset_chain(&mut self, incoming: ChainSettings, preserve_calibration: bool) {
        let mut next = if preserve_calibration {
            self.chain.with_preserved_calibration(incoming)
        } else {
            let mut c = incoming;
            c.sanitize();
            c
        };
        next.muted = self.chain.muted;
        next.bypass = false;
        next.deesser.audition = false;
        next.eq.solo = None;
        self.chain = next;
    }

    pub fn sanitize(&mut self) {
        let d = AppConfig::default();
        self.chain.sanitize();
        self.monitor_volume_db = clean_f32(self.monitor_volume_db, d.monitor_volume_db, -40.0, 12.0);
        self.buffer_ms = clean_f32(self.buffer_ms, d.buffer_ms, 10.0, 200.0);
        self.ptt_release_ms = clean_f32(self.ptt_release_ms, d.ptt_release_ms, 0.0, 600.0);
        self.aero_opacity = clean_f32(self.aero_opacity, d.aero_opacity, 0.0, 1.0);
        self.glass_sheen = clean_f32(self.glass_sheen, d.glass_sheen, 0.0, 1.0);
        self.mic_vol_lock_pct = clean_f32(self.mic_vol_lock_pct, d.mic_vol_lock_pct, 1.0, 100.0);
        self.sidebar_width = clean_f32(self.sidebar_width, d.sidebar_width, 260.0, 440.0);
        self.ui_zoom = clean_f32(self.ui_zoom, d.ui_zoom, 0.80, 1.50);
        self.osd_scale = clean_f32(self.osd_scale, d.osd_scale, 0.75, 1.60);
        self.osd_opacity = clean_f32(self.osd_opacity, d.osd_opacity, 0.35, 1.0);
        self.api_port = self.api_port.max(1024);

        for opt in [
            &mut self.input_device,
            &mut self.output_device,
            &mut self.monitor_device,
            &mut self.input_device_name,
            &mut self.output_device_name,
            &mut self.failover_input_device,
            &mut self.failover_input_device_name,
            &mut self.monitor_device_name,
            &mut self.secondary_output_device,
            &mut self.secondary_output_device_name,
            &mut self.aec_ref_device,
            &mut self.aec_ref_device_name,
        ] {
            if let Some(s) = opt {
                let trimmed = s.trim();
                if trimmed.is_empty() {
                    *opt = None;
                } else if trimmed.len() != s.len() {
                    *s = trimmed.to_string();
                }
            }
        }
        let norm_skip = self
            .skipped_update_version
            .trim()
            .trim_start_matches(['v', 'V']);
        if norm_skip.len() != self.skipped_update_version.len() {
            self.skipped_update_version = norm_skip.to_string();
        }

        self.device_profiles.retain_mut(|p| {
            p.device_name = p.device_name.trim().to_string();
            p.preset_name = p.preset_name.trim().to_string();
            if let Some(pct) = p.mic_vol_lock_pct {
                p.mic_vol_lock_pct = if pct.is_finite() { Some(pct.clamp(1.0, 100.0)) } else { None };
            }
            !p.device_name.is_empty()
        });
        self.device_profiles.truncate(64);

        self.app_profile_rules.retain_mut(|r| {
            r.exe_name = r.exe_name.trim().to_string();
            r.preset_name = r.preset_name.trim().to_string();
            !r.exe_name.is_empty()
        });
        self.app_profile_rules.truncate(64);

        if let Some(ref mut prof) = self.noise_profile {
            if prof.len() != NOISE_PRINT_BINS {
                self.noise_profile = None;
                self.noise_profile_gain_db = None;
            } else {
                for v in prof.iter_mut() {
                    *v = clean_f32(*v, 0.0, 0.0, 100.0);
                }
            }
        } else {
            self.noise_profile_gain_db = None;
        }
        if let Some(ref mut g) = self.noise_profile_gain_db {
            *g = clean_f32(*g, 0.0, -24.0, 24.0);
        }
        if let Some(ref mut vp) = self.voiceprint_profile {
            vp.sanitize();
        }
        // Sanitize window geometry & custom hotkeys
        if let Some([w, h]) = self.window_size {
            if w.is_finite() && h.is_finite() {
                self.window_size = Some([w.clamp(980.0, 3840.0), h.clamp(640.0, 2160.0)]);
            } else {
                self.window_size = None;
            }
        }
        for pos_slot in [&mut self.window_pos, &mut self.mini_pos, &mut self.osd_pos] {
            if let Some([x, y]) = *pos_slot {
                if !x.is_finite() || !y.is_finite() || x <= -4000.0 || x >= 8000.0 || y <= -4000.0 || y >= 4000.0 {
                    *pos_slot = None;
                }
            }
        }
        // Sanitize custom hotkey bitmasks & resolve duplicated bindings (keep earlier in priority order)
        let mut used: Vec<HotkeyChoice> = Vec::new();
        for hk in [
            &mut self.mute_hotkey,
            &mut self.bypass_hotkey,
            &mut self.preset_next_hotkey,
            &mut self.preset_prev_hotkey,
        ] {
            if let HotkeyChoice::Custom { mods, vk } = *hk {
                if !is_bindable_vk(vk) {
                    *hk = HotkeyChoice::None;
                } else {
                    let mut clean_mods = mods & 0x0F;
                    match vk {
                        0xA1 => clean_mods &= !HK_MOD_SHIFT,
                        0xA3 => clean_mods &= !HK_MOD_CTRL,
                        0xA5 => clean_mods &= !HK_MOD_ALT,
                        _ => {}
                    }
                    *hk = HotkeyChoice::Custom { mods: clean_mods, vk };
                }
            }
            if used.iter().any(|u| u.conflicts_with(*hk)) {
                *hk = HotkeyChoice::None;
            } else if *hk != HotkeyChoice::None {
                used.push(*hk);
            }
        }
    }
    pub fn load() -> Self {
        let path = config_path();
        let mut bak = path.as_os_str().to_os_string();
        bak.push(".bak");
        let bak_path = PathBuf::from(bak);

        let mut c: AppConfig = match read_bounded_string(&path, MAX_JSON_FILE_BYTES) {
            Ok(s) => match serde_json::from_str::<AppConfig>(strip_bom(&s)) {
                Ok(parsed) => parsed,
                Err(_) => {
                    // Preserve the corrupt file before falling back to `.bak` or defaults so user data isn't silently lost.
                    let mut corrupt = path.as_os_str().to_os_string();
                    corrupt.push(".corrupt");
                    let _ = std::fs::copy(&path, PathBuf::from(corrupt));
                    read_bounded_string(&bak_path, MAX_JSON_FILE_BYTES)
                        .ok()
                        .and_then(|bs| serde_json::from_str(strip_bom(&bs)).ok())
                        .unwrap_or_default()
                }
            },
            Err(_) => read_bounded_string(&bak_path, MAX_JSON_FILE_BYTES)
                .ok()
                .and_then(|bs| serde_json::from_str(strip_bom(&bs)).ok())
                .unwrap_or_default(),
        };
        c.sanitize();
        c
    }
    fn save_to_path(&self, path: &std::path::Path) -> Result<(), String> {
        if path.is_file() {
            // Only rotate the existing file into `.bak` if it parses cleanly as AppConfig;
            // otherwise we would clobber a known-good `.bak` with corrupt bytes after recovery.
            if let Ok(existing) = read_bounded_string(path, MAX_JSON_FILE_BYTES) {
                if serde_json::from_str::<AppConfig>(strip_bom(&existing)).is_ok() {
                    let mut bak = path.as_os_str().to_os_string();
                    bak.push(".bak");
                    let _ = atomic_write(&PathBuf::from(bak), &existing);
                }
            }
        }
        let s = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        atomic_write(path, &s)
    }
    pub fn save(&self) -> Result<(), String> {
        let dir = data_dir();
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        self.save_to_path(&dir.join("mic_filter_config.json"))
    }
}

pub fn list_presets() -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(presets_dir())
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .filter_map(|e| {
                    let p = e.path();
                    if !p.is_file() || !p.extension()?.eq_ignore_ascii_case("json") {
                        return None;
                    }
                    Some(p.file_stem()?.to_string_lossy().into_owned())
                })
                .collect()
        })
        .unwrap_or_default();
    v.sort_by_key(|s| s.to_lowercase());
    v
}

fn is_windows_reserved_name(name: &str) -> bool {
    let upper = name.trim_end_matches(['.', ' ']).to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

fn safe_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| if c.is_alphanumeric() || c == ' ' || c == '-' || c == '_' { c } else { '_' })
        .take(64)
        .collect::<String>()
        .trim()
        .to_string();
    if !cleaned.chars().any(|c| c.is_alphanumeric()) || is_windows_reserved_name(&cleaned) {
        return String::new();
    }
    cleaned
}

fn resolve_preset_path_in_dir(dir: &std::path::Path, name: &str) -> Result<PathBuf, String> {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed.contains(['/', '\\', ':'])
        || trimmed.contains("..")
        || is_windows_reserved_name(trimmed)
    {
        return Err("Invalid preset name".into());
    }
    let direct = dir.join(format!("{trimmed}.json"));
    if direct.is_file() {
        return Ok(direct);
    }
    let safe = safe_name(trimmed);
    if safe.is_empty() {
        return Err("Invalid preset name".into());
    }
    Ok(dir.join(format!("{safe}.json")))
}

fn resolve_preset_path(name: &str) -> Result<PathBuf, String> {
    resolve_preset_path_in_dir(&presets_dir(), name)
}

pub fn save_preset(name: &str, chain: &ChainSettings) -> Result<String, String> {
    let name = safe_name(name);
    if name.is_empty() {
        return Err("Preset name is empty or reserved on Windows".into());
    }
    if built_in_presets().iter().any(|(b, _)| b.eq_ignore_ascii_case(&name)) {
        return Err(format!("'{name}' is a built-in preset name — please choose a different name"));
    }
    let mut clean = *chain;
    clean.sanitize();
    clean.bypass = false;
    std::fs::create_dir_all(presets_dir()).map_err(|e| e.to_string())?;
    let s = serde_json::to_string_pretty(&clean).map_err(|e| e.to_string())?;
    atomic_write(&presets_dir().join(format!("{name}.json")), &s)?;
    Ok(name)
}

pub fn load_preset(name: &str) -> Result<ChainSettings, String> {
    let path = resolve_preset_path(name)?;
    let s = read_bounded_string(&path, MAX_JSON_FILE_BYTES)?;
    let mut c: ChainSettings = serde_json::from_str(strip_bom(&s)).map_err(|e| e.to_string())?;
    c.sanitize();
    c.bypass = false;
    Ok(c)
}

pub fn delete_preset(name: &str) -> Result<(), String> {
    let path = resolve_preset_path(name)?;
    std::fs::remove_file(path).map_err(|e| e.to_string())
}

fn rename_preset_in_dir(dir: &std::path::Path, old_name: &str, new_name: &str) -> Result<String, String> {
    let old_path = resolve_preset_path_in_dir(dir, old_name)?;
    if !old_path.is_file() {
        return Err(format!("Preset '{old_name}' does not exist"));
    }
    let new_clean = safe_name(new_name);
    if new_clean.is_empty() {
        return Err("Preset name is empty or reserved on Windows".into());
    }
    if built_in_presets().iter().any(|(b, _)| b.eq_ignore_ascii_case(&new_clean)) {
        return Err(format!("'{new_clean}' is a built-in preset name — please choose a different name"));
    }
    let new_path = dir.join(format!("{new_clean}.json"));
    if old_path == new_path {
        return Ok(new_clean);
    }
    let same_case_insensitive = old_path
        .file_stem()
        .and_then(|s| s.to_str())
        .is_some_and(|s| s.eq_ignore_ascii_case(&new_clean));
    if !same_case_insensitive && new_path.exists() {
        return Err(format!("A preset named '{new_clean}' already exists"));
    }
    std::fs::rename(&old_path, &new_path).map_err(|e| e.to_string())?;
    Ok(new_clean)
}

/// Safely rename a saved user preset file inside `presets_dir()`, returning the sanitized final name.
#[allow(dead_code)]
pub fn rename_preset(old_name: &str, new_name: &str) -> Result<String, String> {
    rename_preset_in_dir(&presets_dir(), old_name, new_name)
}

const CLIPBOARD_PREFIX: &str = "MICFILTER1:";
const MAX_SHARE_CODE_BYTES: usize = 64 * 1024;

/// Encode a filter chain as a compact single-line string suitable for pasting in Discord chat.
pub fn encode_shareable_preset(chain: &ChainSettings) -> Result<String, String> {
    let mut clean = *chain;
    clean.sanitize();
    clean.bypass = false;
    let json = serde_json::to_string(&clean).map_err(|e| e.to_string())?;
    Ok(format!("{CLIPBOARD_PREFIX}{json}"))
}

/// Decode a preset string from clipboard (supports `MICFILTER1:<json>`, Discord backticks, or valid chain JSON).
pub fn decode_shareable_preset(text: &str) -> Result<ChainSettings, String> {
    if text.len() > MAX_SHARE_CODE_BYTES {
        return Err("Clipboard text is too large to be a Mic Filter preset".into());
    }
    let mut trimmed = strip_bom(text).trim();
    // Strip optional Discord inline backticks or triple-backtick code fences
    if let Some(inner) = trimmed.strip_prefix("```").and_then(|s| s.strip_suffix("```")) {
        trimmed = inner.trim();
        if let Some((first_line, rest)) = trimmed.split_once('\n') {
            if !first_line.starts_with(CLIPBOARD_PREFIX) && !first_line.starts_with('{') {
                trimmed = rest.trim();
            }
        }
    } else if let Some(inner) = trimmed.strip_prefix('`').and_then(|s| s.strip_suffix('`')) {
        trimmed = inner.trim();
    }
    let raw = trimmed.strip_prefix(CLIPBOARD_PREFIX).unwrap_or(trimmed).trim();
    let val: serde_json::Value =
        serde_json::from_str(raw).map_err(|_| "Clipboard does not contain a valid Mic Filter preset".to_string())?;
    let Some(obj) = val.as_object() else {
        return Err("Clipboard does not contain a valid Mic Filter preset".into());
    };
    const CHAIN_KEYS: &[&str] = &[
        "order",
        "noise",
        "highpass",
        "expander",
        "deesser",
        "eq",
        "compressor",
        "limiter",
        "aec",
        "voiceprint",
        "voice_fx",
        "loudness_matched_bypass",
        "input_gain_db",
        "output_gain_db",
    ];
    let has_chain_key = CHAIN_KEYS.iter().any(|k| obj.contains_key(*k));
    if !has_chain_key {
        return Err("Clipboard JSON is not a Mic Filter preset share code".into());
    }
    let mut c: ChainSettings = serde_json::from_value(val)
        .map_err(|_| "Clipboard does not contain a valid Mic Filter preset".to_string())?;
    c.sanitize();
    c.muted = false;
    c.bypass = false;
    c.deesser.audition = false;
    c.eq.solo = None;
    Ok(c)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_round_trip_and_sanitize() {
        let mut cfg = AppConfig::default();
        cfg.chain.order.reverse();
        cfg.monitor_enabled = true;
        cfg.monitor_volume_db = -6.0;
        cfg.mute_hotkey = HotkeyChoice::F10;
        let json = serde_json::to_string(&cfg).unwrap();
        let parsed: AppConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(cfg, parsed);

        let mut broken = ChainSettings { order: [ModuleKind::Eq; MODULE_COUNT], ..Default::default() };
        broken.sanitize();
        assert_eq!(broken.order, ModuleKind::ALL);

        let mut bad_cfg = AppConfig {
            window_size: Some([f32::NAN, 800.0]),
            window_pos: Some([-9999.0, 50.0]),
            mini_pos: Some([200.0, f32::INFINITY]),
            mute_hotkey: HotkeyChoice::Custom { mods: 0xFF, vk: 0 },
            bypass_hotkey: HotkeyChoice::Custom { mods: 0xFF, vk: b'K' as u16 },
            ..Default::default()
        };
        bad_cfg.sanitize();
        assert_eq!(bad_cfg.window_size, None);
        assert_eq!(bad_cfg.window_pos, None);
        assert_eq!(bad_cfg.mini_pos, None);
        assert_eq!(bad_cfg.mute_hotkey, HotkeyChoice::None);
        assert_eq!(bad_cfg.bypass_hotkey, HotkeyChoice::Custom { mods: 0x0F, vk: b'K' as u16 });
    }

    #[test]
    fn bom_json_and_atomic_write_work() {
        let bom_json = "\u{feff}{\"buffer_ms\":45.0,\"minimize_to_tray\":false}";
        let parsed: AppConfig = serde_json::from_str(strip_bom(bom_json)).expect("BOM JSON should parse");
        assert!((parsed.buffer_ms - 45.0).abs() < 1e-4);
        assert!(!parsed.minimize_to_tray);

        let tmp_path = std::env::temp_dir().join(format!("mic_filter_atomic_test_{}.json", std::process::id()));
        atomic_write(&tmp_path, "{\"ok\":1}").expect("first atomic write");
        atomic_write(&tmp_path, "{\"ok\":2}").expect("second atomic write overwrite");
        let got = std::fs::read_to_string(&tmp_path).expect("read back");
        assert_eq!(got, "{\"ok\":2}");
        let mut sibling_tmp = tmp_path.as_os_str().to_os_string();
        sibling_tmp.push(".tmp");
        assert!(!PathBuf::from(sibling_tmp).exists(), "temp file must not be left behind");
        let _ = std::fs::remove_file(&tmp_path);
    }

    #[test]
    fn built_in_presets_are_valid() {
        let presets = built_in_presets();
        assert_eq!(presets.len(), 9);
        for (name, mut c) in presets {
            assert!(!name.is_empty());
            assert!(
                built_in_preset_description(name).is_some_and(|d| !d.is_empty()),
                "built-in preset '{name}' is missing a description"
            );
            let orig = c;
            c.sanitize();
            assert_eq!(c, orig, "built-in preset '{name}' had out-of-range parameters");
        }
        assert!(built_in_preset_description("NonExistentPreset").is_none());
    }

    #[test]
    fn shareable_preset_round_trip() {
        let mut c = ChainSettings::default();
        c.eq.bands[0].gain_db = 4.5;
        c.compressor.ratio = 5.0;
        c.bypass = true;
        let encoded = encode_shareable_preset(&c).unwrap();
        assert!(encoded.starts_with(CLIPBOARD_PREFIX));
        let decoded = decode_shareable_preset(&format!("`{encoded}`")).unwrap();
        assert!(!decoded.bypass, "share code must clear bypass");
        c.bypass = false;
        assert!((decoded.eq.bands[0].gain_db - 4.5).abs() < 1e-4);
        assert!((decoded.compressor.ratio - 5.0).abs() < 1e-4);

        // Arbitrary unrelated JSON objects and Windows reserved names must be rejected.
        assert!(decode_shareable_preset("{}").is_err());
        assert!(decode_shareable_preset("{\"foo\":\"bar\"}").is_err());
        assert!(safe_name("NUL").is_empty());
        assert!(safe_name("con").is_empty());
        assert!(safe_name("...").is_empty());
        assert_eq!(vk_name(0x90), "Num Lock");
        assert!(!is_bindable_vk(0x01)); // VK_LBUTTON must not be bindable
        assert!(!is_bindable_vk(0x1B)); // VK_ESCAPE must not be bindable
        assert_eq!(c, decoded);
        assert!(decode_shareable_preset("not a preset").is_err());

        // Extreme / invalid values in a crafted share code must be clamped safely
        let bad_json = r#"MICFILTER1:{"input_gain_db":999.0,"compressor":{"ratio":0.0},"eq":{"bands":[{"freq":5.0,"gain_db":120.0,"q":0.0},{"freq":300.0},{"freq":1000.0},{"freq":4000.0},{"freq":10000.0}]}}"#;
        let safe = decode_shareable_preset(bad_json).unwrap();
        assert_eq!(safe.input_gain_db, 24.0);
        assert_eq!(safe.compressor.ratio, 1.0);
        assert_eq!(safe.eq.bands[0].freq, 20.0);
        assert_eq!(safe.eq.bands[0].gain_db, 18.0);
        assert_eq!(safe.eq.bands[0].q, 0.1);
    }

    #[test]
    fn custom_hotkeys_label_conflict_and_round_trip() {
        let hk = HotkeyChoice::Custom { mods: HK_MOD_CTRL | HK_MOD_SHIFT, vk: b'M' as u16 };
        assert_eq!(hk.label(), "Ctrl + Shift + M");
        assert!(hk.conflicts_with(HotkeyChoice::CtrlShiftM));
        assert!(!hk.conflicts_with(HotkeyChoice::None));
        let mut cfg = AppConfig { mute_hotkey: HotkeyChoice::CtrlShiftM, bypass_hotkey: hk, ..Default::default() };
        let json = serde_json::to_string(&cfg).unwrap();
        let back: AppConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(back.bypass_hotkey, hk);
        cfg.sanitize();
        assert_eq!(cfg.mute_hotkey, HotkeyChoice::CtrlShiftM);
        assert_eq!(cfg.bypass_hotkey, HotkeyChoice::None);
        assert_eq!(HotkeyChoice::Custom { mods: HK_MOD_ALT, vk: 0x70 }.label(), "Alt + F1");
    }

    #[test]
    fn new_dsp_and_customization_settings_round_trip_and_sanitize() {
        let mut cfg = AppConfig {
            aero_tint: AeroTint::Custom,
            custom_tint_rgb: [42, 180, 210],
            glass_sheen: 0.40,
            analyzer_palette: AnalyzerPalette::SunsetNeon,
            meter_style: MeterStyle::SegmentedLed,
            meter_decay: MeterDecay::Slow,
            ui_density: UiDensity::Compact,
            show_signal_flow: false,
            mini_always_on_top: false,
            ..Default::default()
        };
        cfg.chain.noise.engine = DenoiserEngine::DeepFilterNet3;
        cfg.chain.noise.declick_enabled = true;
        cfg.chain.noise.declick_amount = 0.65;
        cfg.chain.highpass.deplosive_enabled = true;
        cfg.chain.highpass.deplosive_amount = 0.70;
        cfg.chain.deesser.debreath_enabled = true;
        cfg.chain.deesser.debreath_amount = 0.60;

        assert_eq!(cfg.effective_tint_rgb(), [42, 180, 210]);
        let json = serde_json::to_string(&cfg).unwrap();
        let parsed: AppConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(cfg, parsed);

        let mut bad = AppConfig {
            glass_sheen: f32::NAN,
            ..Default::default()
        };
        bad.chain.noise.declick_amount = 4.2;
        bad.chain.highpass.deplosive_amount = -1.0;
        bad.chain.deesser.debreath_amount = f32::INFINITY;
        bad.sanitize();
        assert_eq!(bad.glass_sheen, 0.75);
        assert_eq!(bad.chain.noise.declick_amount, 1.0);
        assert_eq!(bad.chain.highpass.deplosive_amount, 0.0);
        assert_eq!(bad.chain.deesser.debreath_amount, 0.55);
    }

    #[test]
    fn screen_share_isolation_defaults_and_round_trips() {
        let legacy: AppConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(legacy.screen_share_isolation, ScreenShareIsolation::Auto);
        for &mode in ScreenShareIsolation::ALL {
            let cfg = AppConfig { screen_share_isolation: mode, ..Default::default() };
            let json = serde_json::to_string(&cfg).unwrap();
            let back: AppConfig = serde_json::from_str(&json).unwrap();
            assert_eq!(back.screen_share_isolation, mode);
        }
    }

    #[test]
    fn legacy_empty_json_deserializes_all_v1_6_defaults() {
        let mut legacy: AppConfig = serde_json::from_str("{}").expect("legacy {} config must parse");
        legacy.sanitize();
        let def = AppConfig::default();
        assert_eq!(legacy, def);

        // Spot-check every new default explicitly
        assert_eq!(legacy.chain.noise.vad_gate_floor_db, -36.0);
        assert!(!legacy.chain.noise.noise_print_adaptive);
        assert!(legacy.chain.noise.declick_midband);
        assert_eq!(legacy.chain.highpass.whine_notches_hz, [0.0; 3]);
        assert!(!legacy.chain.expander.vad_assist);
        assert!((legacy.chain.expander.vad_assist_amount - 0.6).abs() < 1e-6);
        assert_eq!(legacy.chain.compressor.rms_mix, 0.0);
        assert_eq!(legacy.chain.compressor.wet_mix, 1.0);
        assert!(!legacy.chain.compressor.auto_makeup);
        assert!(legacy.chain.limiter.true_peak);

        assert!(legacy.lock_calibration_on_preset);
        assert!(legacy.muted_talk_alert);
        assert!(!legacy.osd_enabled);
        assert!(legacy.osd_click_through);
        assert_eq!(legacy.osd_pos, None);
        assert_eq!(legacy.input_device_name, None);
        assert_eq!(legacy.output_device_name, None);
        assert_eq!(legacy.monitor_device_name, None);
        assert_eq!(legacy.secondary_output_device_name, None);
        assert_eq!(legacy.failover_input_device, None);
        assert_eq!(legacy.failover_input_device_name, None);
        assert!(legacy.device_profiles.is_empty());
        assert!(legacy.app_profile_rules.is_empty());
        assert!(legacy.auto_switch_profiles);
        assert!(!legacy.api_enabled);
        assert_eq!(legacy.api_port, 48123);
        assert!(!legacy.secondary_output_enabled);
        assert_eq!(legacy.secondary_output_device, None);
        assert_eq!(legacy.secondary_output_tap, SecondaryTap::LightDenoised);
        assert!(!legacy.mini_slim_bar);
        assert_eq!(legacy.sidebar_width, 316.0);
        assert!(!legacy.sidebar_collapsed);
        assert!(!legacy.match_windows_theme);
        assert!(!legacy.sync_windows_mic_mute);
    }

    #[test]
    fn raw_input_mouse_and_standalone_mod_hotkeys() {
        for vk in [0x04u16, 0x05, 0x06] {
            assert!(is_mouse_vk(vk));
            assert!(!is_standalone_mod_vk(vk));
            assert!(is_bindable_vk(vk));
            let hk = HotkeyChoice::Custom { mods: 0, vk };
            assert!(hk.uses_raw_input());
        }
        assert_eq!(vk_name(0x04), "Mouse3");
        assert_eq!(vk_name(0x05), "Mouse4");
        assert_eq!(vk_name(0x06), "Mouse5");
        assert!(!is_bindable_vk(0x01)); // Left click excluded
        assert!(!is_bindable_vk(0x02)); // Right click excluded

        for (vk, expected) in [(0xA1u16, "Right Shift"), (0xA3, "Right Ctrl"), (0xA5, "Right Alt")] {
            assert!(!is_mouse_vk(vk));
            assert!(is_standalone_mod_vk(vk));
            assert!(is_bindable_vk(vk));
            assert_eq!(vk_name(vk), expected);
            let hk = HotkeyChoice::Custom { mods: 0, vk };
            assert!(hk.uses_raw_input());
            assert_eq!(hk.label(), expected);
        }
        assert!(!is_bindable_vk(0xA0)); // Left Shift excluded
        assert!(!is_bindable_vk(0xA2)); // Left Ctrl excluded
        assert!(!HotkeyChoice::CtrlShiftM.uses_raw_input());
        assert!(!HotkeyChoice::F9.uses_raw_input());
        assert!(!HotkeyChoice::None.uses_raw_input());

        // Sanitize strips redundant self-modifier from standalone right-side modifier bindings
        let mut cfg = AppConfig {
            mute_hotkey: HotkeyChoice::Custom { mods: HK_MOD_CTRL, vk: 0xA3 },
            bypass_hotkey: HotkeyChoice::Custom { mods: 0, vk: 0x05 },
            ..Default::default()
        };
        cfg.sanitize();
        assert_eq!(cfg.mute_hotkey, HotkeyChoice::Custom { mods: 0, vk: 0xA3 });
        assert_eq!(cfg.bypass_hotkey, HotkeyChoice::Custom { mods: 0, vk: 0x05 });
    }

    #[test]
    fn preserve_calibration_on_preset_load() {
        let mut cfg = AppConfig::default();
        cfg.chain.muted = true;
        cfg.chain.input_gain_db = 9.5;
        cfg.chain.highpass.hum_filter = HumFilter::Hz60;
        cfg.chain.highpass.hum_harmonics = 2;
        cfg.chain.highpass.whine_notches_hz = [1000.0, 2450.0, 0.0];
        cfg.chain.noise.noise_print_enabled = true;
        cfg.chain.noise.noise_print_amount = 0.65;
        cfg.chain.noise.noise_print_adaptive = true;

        let (_, mut incoming) = built_in_presets()
            .into_iter()
            .find(|(n, _)| *n == "Dynamic XLR / SM7B")
            .unwrap();
        incoming.bypass = true;

        let preserved = cfg.chain.with_preserved_calibration(incoming);
        assert_eq!(preserved.input_gain_db, 9.5);
        assert_eq!(preserved.highpass.hum_filter, HumFilter::Hz60);
        assert_eq!(preserved.highpass.hum_harmonics, 2);
        assert_eq!(preserved.highpass.whine_notches_hz, [1000.0, 2450.0, 0.0]);
        assert!(preserved.noise.noise_print_enabled);
        assert_eq!(preserved.noise.noise_print_amount, 0.65);
        assert!(preserved.noise.noise_print_adaptive);
        // Non-calibration preset params still come from incoming preset
        assert_eq!(preserved.highpass.freq, incoming.highpass.freq);
        assert_eq!(preserved.compressor.rms_mix, incoming.compressor.rms_mix);

        cfg.apply_preset_chain(incoming, true);
        assert!(cfg.chain.muted, "mute state must be preserved");
        assert!(!cfg.chain.bypass, "bypass must be cleared");
        assert_eq!(cfg.chain.input_gain_db, 9.5);
        assert_eq!(cfg.chain.highpass.whine_notches_hz, [1000.0, 2450.0, 0.0]);

        cfg.apply_preset_chain(incoming, false);
        assert_eq!(cfg.chain.input_gain_db, 12.0);
        assert_eq!(cfg.chain.highpass.hum_filter, HumFilter::Off);
        assert_eq!(cfg.chain.highpass.whine_notches_hz, [0.0; 3]);
        assert!(!cfg.chain.noise.noise_print_enabled);
    }

    #[test]
    fn sanitize_new_dsp_and_app_fields() {
        let mut cfg = AppConfig {
            api_port: 80,
            sidebar_width: 999.0,
            osd_pos: Some([f32::NAN, 100.0]),
            input_device_name: Some("   ".into()),
            output_device_name: Some("  VB-Cable Input  ".into()),
            device_profiles: vec![
                DeviceProfile {
                    device_name: "  Shure SM7B  ".into(),
                    preset_name: " Dynamic XLR / SM7B ".into(),
                    input_channel: Some(1),
                    mic_vol_lock_pct: Some(150.0),
                },
                DeviceProfile {
                    device_name: "   ".into(),
                    preset_name: "Discord Clean".into(),
                    input_channel: None,
                    mic_vol_lock_pct: Some(f32::NAN),
                },
                DeviceProfile {
                    device_name: "USB Headset".into(),
                    preset_name: "Gaming Headset Rescue".into(),
                    input_channel: None,
                    mic_vol_lock_pct: Some(f32::NAN),
                },
            ],
            app_profile_rules: vec![
                AppProfileRule { exe_name: " obs64.exe ".into(), preset_name: " Broadcast Warm ".into(), enabled: true },
                AppProfileRule { exe_name: "   ".into(), preset_name: "Discord Clean".into(), enabled: true },
            ],
            secondary_output_tap: SecondaryTap::PostChain,
            ..Default::default()
        };
        cfg.chain.noise.vad_gate_floor_db = -120.0;
        cfg.chain.highpass.whine_notches_hz = [-50.0, 100.0, 25000.0];
        cfg.chain.expander.vad_assist_amount = 5.0;
        cfg.chain.compressor.rms_mix = -2.0;
        cfg.chain.compressor.wet_mix = f32::INFINITY;

        cfg.sanitize();

        assert_eq!(cfg.api_port, 1024);
        assert_eq!(cfg.sidebar_width, 440.0);
        assert_eq!(cfg.osd_pos, None);
        assert_eq!(cfg.input_device_name, None);
        assert_eq!(cfg.output_device_name.as_deref(), Some("VB-Cable Input"));
        assert_eq!(cfg.device_profiles.len(), 2);
        assert_eq!(cfg.device_profiles[0].device_name, "Shure SM7B");
        assert_eq!(cfg.device_profiles[0].preset_name, "Dynamic XLR / SM7B");
        assert_eq!(cfg.device_profiles[0].mic_vol_lock_pct, Some(100.0));
        assert_eq!(cfg.device_profiles[1].mic_vol_lock_pct, None);
        assert_eq!(cfg.app_profile_rules.len(), 1);
        assert_eq!(cfg.app_profile_rules[0].exe_name, "obs64.exe");
        assert_eq!(cfg.app_profile_rules[0].preset_name, "Broadcast Warm");

        assert_eq!(cfg.chain.noise.vad_gate_floor_db, -80.0);
        assert_eq!(cfg.chain.highpass.whine_notches_hz, [0.0, 200.0, 12000.0]);
        assert_eq!(cfg.chain.expander.vad_assist_amount, 1.0);
        assert_eq!(cfg.chain.compressor.rms_mix, 0.0);
        assert_eq!(cfg.chain.compressor.wet_mix, 1.0);

        for tap in SecondaryTap::ALL {
            assert!(!tap.label().is_empty());
        }
        let json = serde_json::to_string(&cfg).unwrap();
        let back: AppConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(cfg, back);
    }

    #[test]
    fn rename_preset_handles_valid_and_invalid_cases() {
        let dir = std::env::temp_dir().join(format!("mic_filter_rename_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let p1 = dir.join("My Preset.json");
        std::fs::write(&p1, "{}").unwrap();
        let p2 = dir.join("Existing.json");
        std::fs::write(&p2, "{}").unwrap();

        assert!(rename_preset_in_dir(&dir, "My Preset", "Discord Clean").is_err());
        assert!(rename_preset_in_dir(&dir, "My Preset", "CON").is_err());
        assert!(rename_preset_in_dir(&dir, "My Preset", "Existing").is_err());
        assert!(rename_preset_in_dir(&dir, "Missing", "Other").is_err());

        let r1 = rename_preset_in_dir(&dir, "My Preset", "Renamed: Mic").unwrap();
        assert_eq!(r1, "Renamed_ Mic");
        assert!(!p1.exists());
        assert!(dir.join("Renamed_ Mic.json").is_file());

        // Case-only rename on Windows must succeed
        let r2 = rename_preset_in_dir(&dir, "Renamed_ Mic", "renamed_ mic").unwrap();
        assert_eq!(r2, "renamed_ mic");
        assert!(dir.join("renamed_ mic.json").is_file());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn items_15_to_18_defaults_and_legacy_empty_json() {
        let mut legacy: AppConfig = serde_json::from_str("{}").expect("legacy {} config must parse");
        legacy.sanitize();
        assert_eq!(legacy, AppConfig::default());

        // Item 15: WASAPI RAW capture & low-latency shared mode
        assert!(legacy.raw_capture);
        assert!(!legacy.low_latency_shared);

        // Item 16: Dynamic EQ band fields & legacy EqBand JSON without them
        for b in &legacy.chain.eq.bands {
            assert_eq!(b.dyn_threshold_db, -24.0);
            assert_eq!(b.dyn_range_db, 0.0);
        }
        let legacy_band: EqBand =
            serde_json::from_str(r#"{"enabled":true,"kind":"Peak","freq":500.0,"gain_db":-3.0,"q":1.2}"#).unwrap();
        assert_eq!(legacy_band.dyn_threshold_db, -24.0);
        assert_eq!(legacy_band.dyn_range_db, 0.0);

        // Item 17: AEC settings & reference device fields
        assert!(!legacy.chain.aec.enabled);
        assert_eq!(legacy.chain.aec.strength, 0.75);
        assert_eq!(legacy.chain.aec.tail_ms, 120.0);
        assert_eq!(legacy.chain.aec.residual_suppression, 0.55);
        assert_eq!(legacy.aec_ref_device, None);
        assert_eq!(legacy.aec_ref_device_name, None);

        // Item 18: Voiceprint settings & profile
        assert!(!legacy.chain.voiceprint.enabled);
        assert_eq!(legacy.chain.voiceprint.strictness, 0.55);
        assert_eq!(legacy.chain.voiceprint.floor_db, -24.0);
        assert_eq!(legacy.voiceprint_profile, None);

        // `voiceprint_profile` is omitted from JSON when None
        let json = serde_json::to_string(&legacy).unwrap();
        assert!(!json.contains("voiceprint_profile"));
    }

    #[test]
    fn band_kind_all_labels_and_serde_round_trip() {
        assert_eq!(BandKind::ALL.len(), 6);
        assert!(BandKind::ALL.contains(&BandKind::HighPass));
        assert!(BandKind::ALL.contains(&BandKind::LowPass));
        assert!(BandKind::ALL.contains(&BandKind::Notch));
        for &kind in &BandKind::ALL {
            assert!(!kind.label().is_empty());
            let band = EqBand {
                enabled: true,
                kind,
                freq: 800.0,
                gain_db: -3.5,
                q: 2.0,
                dyn_threshold_db: -30.0,
                dyn_range_db: -6.0,
            };
            let json = serde_json::to_string(&band).unwrap();
            let back: EqBand = serde_json::from_str(&json).unwrap();
            assert_eq!(back, band);
        }
        assert_eq!(BandKind::HighPass.label(), "High-pass");
        assert_eq!(BandKind::LowPass.label(), "Low-pass");
        assert_eq!(BandKind::Notch.label(), "Notch");
    }

    #[test]
    fn items_15_to_18_round_trip_and_sanitize() {
        let mut prof = VoiceprintProfile {
            band_mean: [1.5; 16],
            band_std: [0.8; 16],
            f0_mean_hz: 165.0,
            f0_std_hz: 22.0,
            f0_valid: true,
            prox_mean_db: 4.5,
            prox_std_db: 3.5,
            speech_rms_db: -18.0,
            enrolled_frames: 29,
        };
        assert!(!prof.is_valid(), "29 frames must not be considered valid");
        prof.enrolled_frames = 30;
        assert!(prof.is_valid(), "30 frames must be considered valid");

        let mut cfg = AppConfig {
            raw_capture: false,
            low_latency_shared: true,
            aec_ref_device: Some("  {0.0.0.00000000}.{ref-guid}  ".into()),
            aec_ref_device_name: Some("  Speakers (Realtek)  ".into()),
            voiceprint_profile: Some(prof.clone()),
            ..Default::default()
        };
        cfg.chain.eq.bands[0].kind = BandKind::LowPass;
        cfg.chain.eq.bands[0].dyn_threshold_db = -18.0;
        cfg.chain.eq.bands[0].dyn_range_db = -4.5;
        cfg.chain.eq.bands[1].kind = BandKind::Notch;
        cfg.chain.eq.bands[1].dyn_threshold_db = -32.0;
        cfg.chain.eq.bands[1].dyn_range_db = 3.0;
        cfg.chain.aec = AecSettings {
            enabled: true,
            strength: 0.85,
            tail_ms: 160.0,
            residual_suppression: 0.70,
        };
        cfg.chain.voiceprint = VoiceprintSettings {
            enabled: true,
            strictness: 0.72,
            floor_db: -30.0,
        };

        cfg.sanitize();
        assert_eq!(cfg.aec_ref_device.as_deref(), Some("{0.0.0.00000000}.{ref-guid}"));
        assert_eq!(cfg.aec_ref_device_name.as_deref(), Some("Speakers (Realtek)"));

        let json = serde_json::to_string(&cfg).unwrap();
        assert!(json.contains("voiceprint_profile"));
        let back: AppConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(back, cfg);

        // Extreme / NaN / Inf values must sanitize into exact documented bounds
        let mut bad = AppConfig {
            aec_ref_device: Some("   ".into()),
            aec_ref_device_name: Some("".into()),
            voiceprint_profile: Some(VoiceprintProfile {
                band_mean: [f32::NAN; 16],
                band_std: [0.01; 16],
                f0_mean_hz: 20.0,
                f0_std_hz: 500.0,
                f0_valid: true,
                prox_mean_db: -99.0,
                prox_std_db: f32::INFINITY,
                speech_rms_db: 5.0,
                enrolled_frames: 45,
            }),
            ..Default::default()
        };
        bad.chain.eq.bands[0].dyn_threshold_db = -99.0;
        bad.chain.eq.bands[0].dyn_range_db = -50.0;
        bad.chain.eq.bands[1].dyn_threshold_db = 12.0;
        bad.chain.eq.bands[1].dyn_range_db = 50.0;
        bad.chain.eq.bands[2].dyn_threshold_db = f32::NAN;
        bad.chain.eq.bands[2].dyn_range_db = f32::INFINITY;
        bad.chain.aec = AecSettings {
            enabled: true,
            strength: 2.5,
            tail_ms: 10.0,
            residual_suppression: f32::NAN,
        };
        bad.chain.voiceprint = VoiceprintSettings {
            enabled: true,
            strictness: -1.0,
            floor_db: -100.0,
        };

        bad.sanitize();

        assert_eq!(bad.aec_ref_device, None);
        assert_eq!(bad.aec_ref_device_name, None);
        assert_eq!(bad.chain.eq.bands[0].dyn_threshold_db, -60.0);
        assert_eq!(bad.chain.eq.bands[0].dyn_range_db, -12.0);
        assert_eq!(bad.chain.eq.bands[1].dyn_threshold_db, 0.0);
        assert_eq!(bad.chain.eq.bands[1].dyn_range_db, 12.0);
        assert_eq!(bad.chain.eq.bands[2].dyn_threshold_db, -24.0);
        assert_eq!(bad.chain.eq.bands[2].dyn_range_db, 0.0);

        assert_eq!(bad.chain.aec.strength, 1.0);
        assert_eq!(bad.chain.aec.tail_ms, 60.0);
        assert_eq!(bad.chain.aec.residual_suppression, 0.55);

        assert_eq!(bad.chain.voiceprint.strictness, 0.0);
        assert_eq!(bad.chain.voiceprint.floor_db, -48.0);

        // Also test upper clamps for tail_ms, strictness, floor_db, and VoiceprintProfile
        bad.chain.aec.tail_ms = 999.0;
        bad.chain.aec.strength = -0.5;
        bad.chain.aec.residual_suppression = 5.0;
        bad.chain.voiceprint.strictness = 3.0;
        bad.chain.voiceprint.floor_db = 0.0;
        if let Some(ref mut vp) = bad.voiceprint_profile {
            assert_eq!(vp.band_mean, [0.0; 16]);
            assert_eq!(vp.band_std, [0.15; 16]);
            assert_eq!(vp.f0_mean_hz, 65.0);
            assert_eq!(vp.f0_std_hz, 150.0);
            assert_eq!(vp.prox_mean_db, -30.0);
            assert_eq!(vp.prox_std_db, 6.0);
            assert_eq!(vp.speech_rms_db, -3.0);
            assert!(vp.is_valid());

            vp.band_std[0] = f32::NAN;
            vp.f0_mean_hz = 999.0;
            vp.f0_std_hz = 1.0;
            vp.prox_mean_db = 80.0;
            vp.prox_std_db = 0.2;
            vp.speech_rms_db = -90.0;
        }
        bad.sanitize();

        assert_eq!(bad.chain.aec.tail_ms, 200.0);
        assert_eq!(bad.chain.aec.strength, 0.0);
        assert_eq!(bad.chain.aec.residual_suppression, 1.0);
        assert_eq!(bad.chain.voiceprint.strictness, 1.0);
        assert_eq!(bad.chain.voiceprint.floor_db, -6.0);
        let vp = bad.voiceprint_profile.as_ref().unwrap();
        assert_eq!(vp.band_std[0], 1.0);
        assert_eq!(vp.f0_mean_hz, 400.0);
        assert_eq!(vp.f0_std_hz, 8.0);
        assert_eq!(vp.prox_mean_db, 30.0);
        assert_eq!(vp.prox_std_db, 1.5);
        assert_eq!(vp.speech_rms_db, -60.0);
    }

    #[test]
    fn preserve_calibration_preserves_voiceprint_settings() {
        let mut cfg = AppConfig::default();
        cfg.chain.voiceprint = VoiceprintSettings {
            enabled: true,
            strictness: 0.78,
            floor_db: -32.0,
        };
        let (_, incoming) = built_in_presets()
            .into_iter()
            .find(|(n, _)| *n == "Broadcast Warm")
            .unwrap();
        assert!(!incoming.voiceprint.enabled);

        let preserved = cfg.chain.with_preserved_calibration(incoming);
        assert_eq!(preserved.voiceprint, cfg.chain.voiceprint);

        cfg.apply_preset_chain(incoming, true);
        assert!(cfg.chain.voiceprint.enabled);
        assert_eq!(cfg.chain.voiceprint.strictness, 0.78);
        assert_eq!(cfg.chain.voiceprint.floor_db, -32.0);

        cfg.apply_preset_chain(incoming, false);
        assert_eq!(cfg.chain.voiceprint, VoiceprintSettings::default());
    }

    #[test]
    fn settings_fixes_aec_preservation_bak_protection_and_bounds() {
        // 1. with_preserved_calibration preserves AEC alongside Voiceprint
        let mut cfg = AppConfig::default();
        cfg.chain.aec = AecSettings {
            enabled: true,
            strength: 0.88,
            tail_ms: 150.0,
            residual_suppression: 0.62,
        };
        let (_, incoming) = built_in_presets().into_iter().next().unwrap();
        assert!(!incoming.aec.enabled);
        let preserved = cfg.chain.with_preserved_calibration(incoming);
        assert_eq!(preserved.aec, cfg.chain.aec);

        // 2. sanitize trims input/output/monitor device IDs and normalizes skipped_update_version
        let mut s_cfg = AppConfig {
            input_device: Some("   ".into()),
            output_device: Some("  dev-out  ".into()),
            monitor_device: Some("\t".into()),
            skipped_update_version: "  v1.8.0 ".into(),
            ..Default::default()
        };
        s_cfg.sanitize();
        assert_eq!(s_cfg.input_device, None);
        assert_eq!(s_cfg.output_device.as_deref(), Some("dev-out"));
        assert_eq!(s_cfg.monitor_device, None);
        assert_eq!(s_cfg.skipped_update_version, "1.8.0");

        // 3. resolve_preset_path_in_dir rejects Windows reserved device names upfront
        let dir = std::env::temp_dir().join(format!("mic_filter_settings_fix_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert!(resolve_preset_path_in_dir(&dir, "CON").is_err());
        assert!(resolve_preset_path_in_dir(&dir, "nul").is_err());
        assert!(resolve_preset_path_in_dir(&dir, "LPT1").is_err());

        // 4. save_to_path must NOT overwrite a good `.bak` when the primary config is corrupt
        let primary = dir.join("mic_filter_config.json");
        let bak = dir.join("mic_filter_config.json.bak");
        let good_bak = serde_json::to_string_pretty(&AppConfig { buffer_ms: 55.0, ..Default::default() }).unwrap();
        std::fs::write(&bak, &good_bak).unwrap();
        std::fs::write(&primary, "{corrupt json").unwrap();

        let next_cfg = AppConfig { buffer_ms: 40.0, ..Default::default() };
        next_cfg.save_to_path(&primary).unwrap();
        let bak_after = std::fs::read_to_string(&bak).unwrap();
        assert_eq!(bak_after, good_bak, "corrupt primary must not clobber known-good .bak");

        // Subsequent save with a valid primary SHOULD rotate the valid primary into `.bak`
        let third_cfg = AppConfig { buffer_ms: 60.0, ..Default::default() };
        third_cfg.save_to_path(&primary).unwrap();
        let bak_rotated: AppConfig = serde_json::from_str(&std::fs::read_to_string(&bak).unwrap()).unwrap();
        assert!((bak_rotated.buffer_ms - 40.0).abs() < 1e-4);

        // 5. read_bounded_string enforces size cap
        let big = dir.join("oversized.json");
        std::fs::write(&big, vec![b' '; 256]).unwrap();
        assert!(read_bounded_string(&big, 128).is_err());
        assert!(read_bounded_string(&big, 256).is_ok());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_and_d_settings_defaults_round_trip_and_sanitize() {
        let mut legacy: AppConfig = serde_json::from_str("{}").expect("legacy {} must parse");
        legacy.sanitize();
        assert_eq!(legacy, AppConfig::default());
        assert!(!legacy.chain.loudness_matched_bypass);
        assert!(!legacy.chain.noise.deharsh_enabled);
        assert!(!legacy.chain.eq.sub_bass_enabled);
        assert!(!legacy.chain.compressor.multiband_enabled);
        assert!(!legacy.chain.compressor.upward_enabled);
        assert!(!legacy.chain.limiter.soft_clip_enabled);
        assert!(!legacy.chain.voice_fx.enabled);
        assert_eq!(legacy.chain.voice_fx.mode, VoiceFxMode::Off);
        assert_eq!(legacy.osd_style, OsdStyle::Pill);
        assert_eq!(legacy.osd_corner, OsdCorner::Custom);
        assert_eq!(legacy.osd_scale, 1.0);
        assert_eq!(legacy.osd_opacity, 0.85);

        let mut cfg = AppConfig {
            osd_style: OsdStyle::VuStrip,
            osd_corner: OsdCorner::BottomRight,
            osd_scale: 9.0,
            osd_opacity: -1.0,
            osd_show_lufs: true,
            osd_show_preset: true,
            osd_show_gr: true,
            osd_show_app_profile: true,
            ..Default::default()
        };
        cfg.chain.loudness_matched_bypass = true;
        cfg.chain.noise.deharsh_enabled = true;
        cfg.chain.noise.deharsh_amount = 5.0;
        cfg.chain.eq.sub_bass_enabled = true;
        cfg.chain.eq.sub_bass = -2.0;
        cfg.chain.compressor.multiband_enabled = true;
        cfg.chain.compressor.mb_low_hz = 500.0;
        cfg.chain.compressor.mb_high_hz = 600.0; // too close -> must clamp >= 1200 Hz
        cfg.chain.compressor.mb_low_trim_db = 20.0;
        cfg.chain.compressor.upward_enabled = true;
        cfg.chain.compressor.upward_max_boost_db = 99.0;
        cfg.chain.limiter.soft_clip_enabled = true;
        cfg.chain.limiter.soft_clip_drive_db = 99.0;
        cfg.chain.voice_fx = VoiceFxSettings {
            enabled: true,
            mode: VoiceFxMode::Pitch,
            mix: 2.0,
            pitch_semitones: -40.0,
            radio_grit: f32::NAN,
            reverb_decay: 9.0,
        };
        cfg.sanitize();
        assert_eq!(cfg.osd_scale, 1.60);
        assert_eq!(cfg.osd_opacity, 0.35);
        assert_eq!(cfg.chain.noise.deharsh_amount, 1.0);
        assert_eq!(cfg.chain.eq.sub_bass, 0.0);
        assert_eq!(cfg.chain.compressor.mb_high_hz, 1200.0);
        assert_eq!(cfg.chain.compressor.mb_low_trim_db, 6.0);
        assert_eq!(cfg.chain.compressor.upward_max_boost_db, 16.0);
        assert_eq!(cfg.chain.limiter.soft_clip_drive_db, 12.0);
        assert_eq!(cfg.chain.voice_fx.mix, 1.0);
        assert_eq!(cfg.chain.voice_fx.pitch_semitones, -12.0);
        assert_eq!(cfg.chain.voice_fx.radio_grit, 0.45);
        assert_eq!(cfg.chain.voice_fx.reverb_decay, 0.85);

        let json = serde_json::to_string(&cfg).unwrap();
        let back: AppConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(back, cfg);
    }
}
