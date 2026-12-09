# Mic Filter

A Windows desktop app written in Rust that processes your microphone in real time. It runs your mic through a reorderable audio filter chain (noise suppression, high-pass, expander, de-esser, EQ, compressor, limiter) and sends the cleaned audio to any output device, like a virtual cable for Discord or OBS, with optional headphone monitoring.

## Download

Grab `MicFilter.exe` from the [Releases](https://github.com/PicarUn/mic-filter/releases) page and double-click it to run.

There is no installer and no extra runtime required (the Visual C++ runtime is statically linked). You can run `MicFilter.exe` directly from your Desktop or Downloads folder without creating a folder for it first. Settings, presets, backups, and exported clips are stored in `%LOCALAPPDATA%\Mic Filter` by default, and you can jump straight there with the **Open Data Folder** button in the sidebar. If you prefer portable mode (for example on a USB drive), drop an empty `portable.txt` file next to `MicFilter.exe` and it will store everything beside the executable instead.

## Features

- Dual AI noise suppression: pick between **RNNoise** (10 ms ultra-low latency for competitive gaming) and **DeepFilterNet3** (30 ms studio clarity for cleaner distant speech, keyboard clicks, and fan noise), with automatic level adaptation for quiet/distant mics, a max reduction cap, wet/dry blend, optional VAD gate, a 0 ms **De-Click** softener for mouth clicks and sharp key ticks, a gain-invariant 2-second room noise-print capture, and frequency-weighted room de-reverb.
- Reorderable 7-stage filter chain (drag rows to reorder, press 1 through 7 to jump between modules):
  - High-Pass Filter: 12 or 24 dB/oct Butterworth slope, 50 Hz / 60 Hz power-hum notch filters (up to 3 harmonics), and a 0 ms **Dynamic De-Plosive** catcher that tames sudden P/B air blasts without thinning out normal speech.
  - Downward Expander: 0 to 10 ms look-ahead, open/close hysteresis, sidechain high-pass filter (0 to 250 Hz), hold time, live transfer curve, and gain reduction history.
  - De-Esser & De-Breath: split-band sibilance reduction with voice-aware smart detection (protects normal speech at any mic distance), a **Smart De-Breath** attenuator that softens loud inhales between phrases without chopping words, an audition button, and an interactive frequency graph.
  - Parametric EQ: 5 bands with draggable nodes, band solo, live pre/post FFT spectrum, scrolling spectrogram view, optional vocal clarity (room de-mud and consonant presence), and optional tape/tube vocal warmth.
  - Compressor: soft-knee compression, sidechain high-pass filter (0 to 250 Hz), and an optional VAD-gated auto-leveler (up to +24 dB boost for distant mics) that freezes during silence.
  - Safety Limiter: 1.5 ms look-ahead brick-wall limiter with a live peak/ceiling scope.
- 1-Click Audio Diagnostics: checks 48 kHz sample-rate alignment, Windows microphone mute/volume, VB-Cable output mute/volume, running VoIP or competing DSP apps (Discord, OBS, Zoom, Teams, NVIDIA Broadcast, VoiceMeeter, SteelSeries Sonar), and live DSP load/dropouts, with 1-click fixes and direct links to Windows Sound Settings and `mmsys.cpl`.
- Device routing and safeguards: pick any input (plus single-channel selection on multi-channel interfaces), follow Windows default device changes automatically, route to a virtual cable or speakers, listen through a separate headphone monitor stream, block VB-Cable feedback loops, and lock your Windows mic volume so apps like Discord, Chrome, or Steam cannot change it behind your back.
- Tuning tools: smart auto-calibrate (pre-checks Windows mic mute/volume, ignores mouse clicks during a 2s quiet scan that captures your noise-print and detects 50/60 Hz power hum, runs a speech-triggered guided sentence scan for true peaks, vocal pitch HPF, plosives, sibilance frequency, room mud, and mic distance, then previews Before/After changes with selective apply, Slot B A/B compare, and optional Anti-AGC lock), 15-second raw mic-check recorder/looper with raw vs. filtered toggle and 48 kHz WAV export, A/B chain slots, undo/redo (`Ctrl+Z` / `Ctrl+Y`), and live LUFS, latency, clipping, and DSP load readouts.
- System tray and hotkeys: single-instance launch, start minimized to tray, minimize to tray, disconnect notifications, mini mode (with optional always-on-top), global hotkeys (toggle mute, push-to-talk with release tail, push-to-mute, bypass, next/previous preset), and optional local chime cues on headphones.
- Windows 7 Aero UI & Customization Studio: clean 3-tab sidebar (Filter Chain, Devices, Customize), light and dark Aero glass themes, 7 preset glass tints plus a custom RGB tint picker (updates both the glass frame and taskbar orb live), see-through slider, glass reflection sheen slider, frosted blur toggle, 5 analyzer and spectrogram color themes, 3 meter styles (Aero Gloss, Studio LED, Minimal Flat), meter decay speed (Fast, Normal, Slow), layout density (Comfortable or Compact), toggleable bottom signal flow strip, and UI zoom (80% to 150%).
- Presets and sharing: 5 built-in presets (*Discord Clean*, *Desk / Relaxed Distance*, *Broadcast Warm*, *Noisy Room*, *Studio Raw*), local saved presets, full settings backup/import, and clipboard share codes (`MICFILTER1:...`).
- Built-in auto-updater: checks GitHub Releases in the background, verifies downloads against the published SHA-256 checksum, and lets you install with a 1-click **Update & Restart** button (or apply automatically when quitting) without interrupting a live mic session.

## Setup with Discord, OBS, or games

1. Install [VB-Audio Virtual Cable](https://vb-audio.com/Cable/) (free) and reboot if Windows asks.
2. Open Mic Filter and run the **Setup Wizard** (or pick your physical mic as **Input** and `Speakers (VB-Audio Virtual Cable)` as **Output**).
3. In Discord, OBS, or your game, select `CABLE Output (VB-Audio Virtual Cable)` as your microphone.
4. Turn off Discord's built-in Krisp / noise suppression and automatic gain control so your voice is not double-processed.
5. Turn on **Monitor** in Mic Filter and select your headphones if you want to hear yourself while dialing in settings.

## Building from source

Requires the [Rust toolchain](https://rustup.rs/) on Windows (MSVC target).

```powershell
powershell -ExecutionPolicy Bypass -File build.ps1
.\MicFilter.exe
```

`build.ps1` keeps Cargo's cache in `.cargo-home` inside the repo folder and copies the release binary to `MicFilter.exe`. Standard `cargo build --release` works as well.

## Files written by the app

Stored in `%LOCALAPPDATA%\Mic Filter` by default (or next to `MicFilter.exe` when `portable.txt` or `mic_filter_config.json` already exists beside it). Click **Open Data Folder** under **Backup & Reset** in the sidebar to open it in File Explorer:

- `mic_filter_config.json`: current settings and learned room noise fingerprint
- `presets\*.json`: saved user presets
- `backups\*.json`: exported settings backups
- `recordings\*.wav`: exported mic-check clips

## Source layout

- `src/main.rs`: entry point, single-instance check, window creation
- `src/dsp.rs`: biquads, RNNoise + DeepFilterNet3 dual AI denoiser, De-Click, Dynamic De-Plosive, Smart De-Breath, spectral noise-print/de-reverb, dynamics, crossfading chain, FFT analyzer, windowed-sinc resampler
- `src/audio.rs`: `cpal` device enumeration, input/output/monitor streams, mic-check recorder/looper, lock-free ring buffers
- `src/sys_win.rs`: Win32 system tray, global hotkeys, DWM Aero glass, clipboard helpers, process conflict scanner, WASAPI endpoint volume/mute controls & off-thread mic volume lock
- `src/app.rs`: `eframe`/`egui` tabbed Aero Glass interface, audio diagnostics modal, studio customization, customizable meters, interactive EQ/spectrum/spectrogram and dynamics graphs
- `src/settings.rs`: config structs, sanitization, built-in presets, JSON/share-code persistence
- `src/updater.rs`: GitHub Releases auto-updater using Windows WinHTTP, streaming SHA-256 verification, and atomic rename-swap restart
