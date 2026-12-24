# Obsidian-7

A zero-allocation, real-time 4-channel 7-string metal guitar amplifier & rack plugin (**VST3** & **CLAP**) written in Rust with `nice-plug`, `egui`, and `fft-convolver`.

Voiced for tight, crushing, harmonically articulate 7-string metal tones (inspired by Nevermore / Jeff Loomis & Andy Sneap studio production), with built-in **Acoustic Simulator**, **Mesa Mark V 5-band Graphic EQ**, **Auto-Engage Wah**, **Drop-Tune**, **Parallel Dual-Amp**, **Cabinet IR loader**, and **FCB1010** MIDI control.

## Signal Chain

```text
Input -> DI Sidechain Noise Gate -> Drop-Tune Pitch (-12..+12 st) ->
Auto-Engage Inductor Wah -> Switchable Boost (OD808 / Grind 33 / TC Pre) ->
4x Polyphase Oversampled 4-Channel Amp (Acoustic / Clean / Rhythm / Lead)
[+ Parallel Dual-Amp: 5150 Grind / Recto Wall / Clean Clarity] ->
Mesa Mark V 5-Band Graphic EQ (80 / 240 / 750 / 2200 / 6600 Hz) ->
Zero-Latency Partitioned FFT Cab IR (4x12 V30 / 4x12 Dark / 2x12 Clean / Acoustic Dreadnought / Custom .WAV) ->
170 Hz Dynamic Chug Tamer + Room Thump / Mix Cut ->
Pre-FX Volume Swell (CC 7) -> Live Stereo Doubler -> Analog BBD Chorus ->
Ducking Stereo Tape Delay (Trails) -> Dattorro Studio Reverb (Trails) -> Master Output
```

## FCB1010 / MIDI Control Map

- **Program Change `0–3` (Bank 00 Switches 1–4):**
  - `PC 0` → **Acoustic** (Dreadnought Body IR + Chorus + Hall Reverb)
  - `PC 1` → **Clean** (Glass 2x12 + BBD Chorus + Delay + Reverb)
  - `PC 2` → **Rhythm** (Obsidian 4x12 V30 + Tight 7-string Chug, Reverb/Delay trails spill over)
  - `PC 3` → **Lead** (Shadow 4x12 Dark + Mid Push + Ducking Delay + Reverb)
- **Expression Pedal A (`CC 4`, `CC 11`, or FCB1010 factory `CC 27`):** Auto-Engage Pre-Amp Wah
- **Expression Pedal B (`CC 7`):** Smooth Pre-FX Volume Swell (preserves Delay & Reverb tails)
- **Stompbox Toggles (`CC 20–26`, `≥64` ON / `<64` OFF):**
  - `CC 20` Pre-Boost • `CC 21` Mark V EQ • `CC 22` Live Doubler • `CC 23` Analog Chorus • `CC 24` Delay • `CC 25` Reverb • `CC 26` Room Thump

## Build, Test & Install (macOS)

```bash
# Run unit tests (14 DSP tests)
cargo test

# Benchmark real-time 128-sample @ 48 kHz DSP load
cargo run --release --example bench_cpu

# Build signed VST3 & CLAP bundles
cargo xtask bundle obsidian_7 --release

# Install into macOS Audio Plug-Ins folders
rm -rf ~/Library/Audio/Plug-Ins/VST3/Obsidian-7.vst3 ~/Library/Audio/Plug-Ins/CLAP/Obsidian-7.clap
cp -R target/bundled/Obsidian-7.vst3 ~/Library/Audio/Plug-Ins/VST3/
cp -R target/bundled/Obsidian-7.clap ~/Library/Audio/Plug-Ins/CLAP/
```

## Standalone Rack + Android PWA (macOS & Raspberry Pi 5)

```bash
# Build & run standalone 4-out FOH/IEM rack server + embedded Android PWA
cargo run --release --features rack --bin obsidian-rack -- --port 8080
```

Open the printed LAN URL (`http://<ip>:8080`) in **Android Chrome → Menu → Add to Home screen** for a full-screen offline rack controller with live meters, Mark V 5-band vertical touch faders, `.wav` cab IR upload, user presets, and independent FOH (`MIX CUT`) / IEM (`ROOM THUMP`) outputs.
