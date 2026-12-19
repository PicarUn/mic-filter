# Mic Filter

A Windows desktop app written in Rust that processes your microphone in real time. It runs your mic through a reorderable audio filter chain (noise suppression, high-pass, expander, de-esser, EQ, compressor, limiter) and sends the cleaned audio to any output device, like a virtual cable for Discord or OBS, with optional headphone monitoring.

## Download

Grab `MicFilter.exe` from the [Releases](https://github.com/PicarUn/mic-filter/releases) page and double-click it to run.

There is no installer and no extra runtime required (the Visual C++ runtime is statically linked). You can run `MicFilter.exe` directly from your Desktop or Downloads folder without creating a folder for it first. Settings, presets, backups, and exported clips are stored in `%LOCALAPPDATA%\Mic Filter` by default, and you can jump straight there with the **Open Data Folder** button in the sidebar. If you prefer portable mode (for example on a USB drive), drop an empty `portable.txt` file next to `MicFilter.exe` and it will store everything beside the executable instead.

## Features

- Dual AI noise suppression: pick between **RNNoise** (10 ms ultra-low latency with adaptive pre-normalization for quiet or distant mics) and **DeepFilterNet3** (30 ms studio clarity for cleaner distant speech, keyboard clicks, and fan noise, running at unity gain with continuous neural masking and pre-warmed weights). Also includes a max reduction cap, wet/dry blend, optional VAD gate with configurable gate floor, a 0 ms **De-Click** softener (broadband plus mid-band click detection for mouth clicks and key ticks), a gain-invariant 2-second Wiener **Spectral Noise-Print** with optional adaptive room-floor tracking, and frequency-weighted **Room De-Reverb**.
- Speaker-bleed AEC & Target-Speaker Voiceprint: opt-in Acoustic Echo Cancellation captures your speaker output via WASAPI Loopback and cancels speaker bleed using a PBFDAF NLMS adaptive filter, double-talk detector, and residual echo suppression. Opt-in 10-second Target-Speaker Voiceprint enrollment learns your voice and runs a real-time rejection gate to suppress roommates and background voices.
- Low-jitter Windows audio engine: native WASAPI `RAW` mic capture bypasses OEM and Windows APOs, with opt-in `IAudioClient3` Low-Latency Shared Mode and Exclusive 32-bit PCM fallback. A zero-latency 6 Hz input DC blocker cleans up USB ADC DC offsets before metering or AI denoising, a dedicated Windows MMCSS `"Pro Audio"` DSP thread keeps capture callbacks non-blocking, x86 FTZ/DAZ flushing prevents denormal CPU spikes, and drift-compensating 32/48-tap Kaiser windowed-sinc resampling with click-free underrun recovery keeps main output, dual output, and headphone monitoring in sync. Handles Windows sleep/wake recovery and `IMMNotificationClient` device hot-plug events automatically.
- Reorderable 7-stage filter chain (drag rows to reorder, press 1 through 7 to jump between modules):
  - High-Pass Filter: 12 or 24 dB/oct Butterworth slope, 50 Hz / 60 Hz power-hum notch filters (up to 3 harmonics), narrowband whine/coil-whine notches, and a 0 ms **Dynamic De-Plosive** catcher that tames sudden P/B air blasts without thinning out normal speech.
  - Downward Expander: 0 to 10 ms look-ahead, open/close hysteresis, optional VAD-assisted gating, sidechain high-pass filter (0 to 250 Hz), hold time, live transfer curve, and gain reduction history.
  - De-Esser & De-Breath: split-band sibilance reduction with voice-aware smart detection (protects normal speech at any mic distance), a **Smart De-Breath** attenuator that softens loud inhales between phrases without chopping words, an audition button, and an interactive frequency graph.
  - Dynamic Parametric EQ: TPT-SVF 5-band Dynamic EQ (including `LowPass` and `Notch` bands) with an animated live dynamic curve over a hero pre/post FFT spectrum and scrolling spectrogram, draggable glass band orbs (scroll wheel adjusts Q, right-click solos, double-click resets), 5 quick-select band cards with a single-band editor (plus an **All Bands** table toggle), and side-by-side **Vocal Clarity** (room de-mud and consonant presence) and 1st-order ADAA anti-aliased **Vocal Warmth** (tape/tube harmonics) macro cards.
  - Compressor: soft-knee compression with Peak or RMS detection, parallel wet/dry blend, automatic makeup gain, sidechain high-pass filter (0 to 250 Hz), and an optional K-weighted LUFS VAD-gated auto-leveler (up to +24 dB boost for distant mics) that freezes during silence.
  - Safety Limiter: 1.5 ms look-ahead brick-wall limiter with optional 4x oversampled True-Peak (ISP) limiting and a live peak/ceiling scope.
- 1-Click Audio Diagnostics & smart clipping advice: checks 48 kHz sample-rate alignment, Windows communications ducking (with a 1-click fix), Windows microphone mute/volume, virtual cable output mute/volume, running VoIP or competing DSP apps (Discord, OBS, Zoom, Teams, NVIDIA Broadcast, VoiceMeeter, SteelSeries Sonar), and live DSP load/dropouts, with 1-click fixes and direct links to Windows Sound Settings and `mmsys.cpl`. Real ADC clipping detection catches flat-topped rail clipping (ignoring isolated single-sample spikes) and suggests a safer Windows mic percentage or flags hardware preamp/Mic Boost clipping when OS gain is already low.
- Device routing, dual output, and safeguards: pick any input (plus single-channel selection on multi-channel interfaces) with resilient device name matching, automatic Failover Mic switching if your primary mic disconnects, Per-Mic and Per-App auto-profiles, and Windows default device tracking. Recognizes VB-Cable (including A/B/C/D), VoiceMeeter, SteelSeries Sonar, Elgato Wave Link, and OBS virtual devices while blocking feedback loops. Supports Dual-Output routing (for example, sending your full chain to Discord and a lighter tap to OBS), separate headphone monitoring, Discord whole-screen-share audio isolation (Windows 11 Process Loopback) using OBS-safe Shared Communications mode or WASAPI Exclusive Mode, and event-driven Anti-AGC mic volume locking with optional Windows hardware-mute sync.
- Tuning tools: smart Auto-Calibrate 2.1 (pre-checks Windows mic mute/volume, ignores mouse clicks during a 2s quiet scan that captures your noise-print and detects 50/60 Hz power hum plus narrowband whine notches, runs a speech-triggered guided sentence scan for true peaks, vocal pitch HPF, plosives, sibilance frequency, room mud, RT60 decay, Auto-EQ curve, and mic distance, then previews Before/After changes with selective apply, Slot B A/B compare, and optional Anti-AGC lock), 15-second raw mic-check recorder/looper with loop trim handles, raw vs. filtered toggle, and 48 kHz WAV export, A/B chain slots with a parameter diff view, undo/redo (`Ctrl+Z` / `Ctrl+Y`), and monospace live LUFS, latency, clipping, and DSP load readouts.
- System tray, OSD, hotkeys, and automation: single-instance launch, automatic tray icon recovery if Windows Explorer restarts, start minimized to tray, minimize to tray, disconnect notifications, mini mode (with optional always-on-top), a click-through In-Game OSD status pill, and a speaking-while-muted alert (visual warning plus optional chime). Global hotkeys support Raw Input Mouse3/4/5 buttons and Right-Modifier keys (Right Alt/Ctrl/Shift) with conflict warnings, covering toggle mute, push-to-talk with release tail, push-to-mute, bypass, and next/previous preset, plus optional isolated chime cues on headphones. Also includes Stream Deck CLI flags (`--toggle-mute`, `--mute`, `--unmute`, `--bypass`, `--restart-engine`, `--preset <name>`) and an opt-in localhost-only HTTP/JSON API (`127.0.0.1`) for Stream Deck, Touch Portal, or OBS scripts.
- Windows 7 Aero UI & Customization Studio: 3-tab sidebar (Filter Chain, Devices, Customize), clickable top status pills (**Anti-AGC** and **Mon**), quick preset picker in the command bar, light and dark Aero glass themes, 7 preset glass tints plus a custom RGB tint picker (updates both the glass frame and taskbar orb live), see-through slider, glass reflection sheen slider, frosted blur toggle, 5 analyzer and spectrogram color themes, 3 meter styles (Aero Gloss, Studio LED, Minimal Flat), meter decay speed (Fast, Normal, Slow), layout density (Comfortable or Compact), toggleable bottom signal flow strip, UI zoom (80% to 150%), and low-CPU idle repaint scheduling when stopped or minimized.
- Presets and sharing: 9 built-in presets (*Discord Clean*, *Desk / Relaxed Distance*, *Broadcast Warm*, *Dynamic XLR / SM7B*, *Gaming Headset Rescue*, *Late-Night Whisper*, *Ultra-Low-Latency Comms*, *Noisy Room*, *Studio Raw (Safety Only)*), local saved presets with Update/Rename support, Lock Calibration protection when switching presets, full settings backup/import, automatic `.bak` config protection, and clipboard share codes (`MICFILTER1:...`).
- Built-in auto-updater: checks GitHub Releases periodically in the background over strict HTTPS with ETag caching, requires and verifies the published `MicFilter.exe.sha256` checksum plus x64 PE signature before staging, handles read-only folders gracefully, cleans up stale downloads, and installs with a 1-click **Update & Restart** button (or automatically on quit) without interrupting a live mic session.

## Setup with Discord, OBS, or games

1. Install [VB-Audio Virtual Cable](https://vb-audio.com/Cable/) (free) and reboot if Windows asks.
2. Keep your microphone, VB-Cable, and headphones set to **48000 Hz** in Windows Sound Settings for zero input resampling and lowest jitter.
3. Open Mic Filter and run the **Setup Wizard** (or pick your physical mic as **Input** and `Speakers (VB-Audio Virtual Cable)` as **Output**).
4. In Discord, OBS, or your game, select `CABLE Output (VB-Audio Virtual Cable)` as your microphone.
5. Turn off Discord's built-in Krisp / noise suppression and automatic gain control so your voice is not double-processed.
6. Turn on **Monitor** in Mic Filter and select your headphones if you want to hear yourself while dialing in settings.

## Building from source

Requires the [Rust toolchain](https://rustup.rs/) on Windows (MSVC target).

```powershell
powershell -ExecutionPolicy Bypass -File build.ps1
.\MicFilter.exe
```

`build.ps1` keeps Cargo's cache in `.cargo-home` inside the repo folder and copies the release binary to `MicFilter.exe`. Standard `cargo build --release` works as well.

## Files written by the app

Stored in `%LOCALAPPDATA%\Mic Filter` by default (or next to `MicFilter.exe` when `portable.txt` or `mic_filter_config.json` already exists beside it). Click **Open Data Folder** under **Backup & Reset** in the sidebar to open it in File Explorer:

- `mic_filter_config.json`: current settings and learned room noise fingerprint (with an automatic `.bak` copy kept on save)
- `presets\*.json`: saved user presets
- `backups\*.json`: exported settings backups
- `recordings\*.wav`: exported mic-check clips

## Source layout

- `src/main.rs`: entry point, CLI flag forwarding, single-instance check, window creation
- `src/api.rs`: opt-in localhost-only (`127.0.0.1`) HTTP/JSON status and control API plus CLI command parser
- `src/dsp.rs`: zero-latency DC blocker, TPT-SVF 5-band Dynamic EQ (`LowPass` & `Notch` bands), 1st-order ADAA Vocal Warmth, RNNoise + DeepFilterNet3 dual AI denoiser, PBFDAF NLMS AEC with double-talk detector and residual echo suppression, Target-Speaker Voiceprint rejection gate, broadband/mid-band De-Click, Dynamic De-Plosive, Smart De-Breath, adaptive Wiener spectral noise-print/de-reverb, VAD-assisted expander, RMS/parallel/auto-makeup compressor, K-weighted LUFS auto-leveler, 4x True-Peak limiter, crossfading chain, FFT analyzer, 32/48-tap Kaiser windowed-sinc resampler, Auto-Calibrate 2.1 analyzer
- `src/audio.rs`: `cpal` device enumeration with resilient matching and failover mic, native WASAPI `RAW` / low-latency capture ingest, WASAPI Loopback AEC feed, 10-second Voiceprint enrollment, Dynamic EQ telemetry, dedicated `"Pro Audio"` DSP worker thread, main/dual/monitor streams with click-free underrun recovery, muted-talk VAD, trimmable mic-check recorder/looper, lock-free ring buffers
- `src/sys_win.rs`: Win32 system tray (with Explorer restart recovery), sleep/wake and `IMMNotificationClient` listeners, global hotkeys plus Raw Input Mouse3/4/5 and Right-Mod detection, `WM_COPYDATA` CLI IPC, click-through In-Game OSD window helper, MMCSS `"Pro Audio"` thread priority & x86 FTZ/DAZ helpers, DWM Aero glass, process conflict scanner, Windows communications ducking fix, native WASAPI `RAW` / `IAudioClient3` Low-Latency Shared / Exclusive 32-bit PCM capture and WASAPI Loopback streams, isolated WASAPI render streams (Shared Communications & Exclusive), and event-driven Anti-AGC mic volume lock with hardware-mute sync
- `src/app.rs`: `eframe`/`egui` tabbed Aero Glass interface, audio diagnostics modal, studio customization, A/B diff view, per-mic/per-app auto-profiles, customizable meters, hero interactive Dynamic EQ/spectrum/spectrogram with animated dynamic curve, band cards & macro bars, AEC and Voiceprint controls, RAW/low-latency capture toggles, dynamics graphs
- `src/settings.rs`: config structs, sanitization, 9 built-in presets, Lock Calibration, atomic JSON/backup/share-code persistence
- `src/updater.rs`: GitHub Releases auto-updater using Windows WinHTTP with ETag caching, periodic checks, manual HTTPS redirect checks, mandatory streaming SHA-256 + x64 PE verification, read-only fallback, and atomic rename-swap restart
