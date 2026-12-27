# Obsidian-7

A zero-allocation, real-time **5-channel** 7-string metal guitar amplifier & live rack suite (**VST3** / **CLAP** plugin + headless **`obsidian-rack`** server & mobile PWA for macOS and Raspberry Pi 5) written in Rust with `nice-plug`, `egui`, `fft-convolver`, `cpal`, and `axum`.

Voiced for tight, harmonically articulate 7-string metal, progressive crunch, shimmering cleans, and realistic studio-mic'd acoustic tones — with **5 physically modeled built-in cabinets**, **Dual-Cab A/B Blending + Stereo Pan Spread + Auto Phase-Alignment**, **True-Stereo Live Doubler**, **Mesa Mark V 5-band Graphic EQ**, **Parallel Dual-Amp**, **Diatonic Harmonizer**, full stereo FX, **FCB1010** MIDI control, and an offline **Tone Lab (`tone-eval`)** regression suite.

## Screenshots

### Desktop Plugin (VST3 / CLAP — `egui`)

![Obsidian-7 VST3/CLAP — Rhythm Channel, Mark V 5-Band EQ & Dual-Cab Convolver](docs/screenshots/vst-eq-cab-rhythm.png)

| Lead Channel — Drop-Tune, Wah & Stereo FX Rack | Clean Channel — Diatonic Harmonizer, Phaser & Tremolo |
| :---: | :---: |
| ![Obsidian-7 VST3/CLAP — Lead Channel & Stereo FX](docs/screenshots/vst-pedals-fx-lead.png) | ![Obsidian-7 VST3/CLAP — Clean Channel & Harmonizer](docs/screenshots/vst-harm-phaser-clean.png) |

### Standalone Rack Mobile PWA (Raspberry Pi 5 / Android / macOS)

| Stage / Song Mode & Setlist | Amp & Parallel Dual Power | Mark V EQ & Dual Cab IR |
| :---: | :---: | :---: |
| ![Obsidian-7 PWA — Stage Mode](docs/screenshots/pwa-stage-rhythm.png) | ![Obsidian-7 PWA — Amp Controls](docs/screenshots/pwa-amp-rhythm.png) | ![Obsidian-7 PWA — Mark V EQ & Dual Cab](docs/screenshots/pwa-eq-cab-lead.png) |

## Signal Chain

```text
Input -> DI Sidechain Noise Gate -> Chromatic Tuner (Pre-Gate) ->
Drop-Tune Pitch (-12..+12 st) -> Auto-Engage Inductor Wah ->
Switchable Boost (OD808 / Grind 33 / TC Pre / RAT Fuzz) ->
4x Polyphase ADAA Oversampled 5-Channel Amp
  (Acoustic / Clean / Crunch / Rhythm / Lead)
  [+ Parallel Dual-Amp: 5150 Grind / Recto Modern / Clean Clarity / Valvestate 8100] ->
Mesa Mark V 5-Band Graphic EQ (80 / 240 / 750 / 2200 / 6600 Hz) ->
Zero-Latency Partitioned FFT Dual-Cab Engine (Cab A + Optional Cab B, Auto Phase-Aligned)
  (Obsidian 4x12 V30 / Shadow 4x12 Dark / Greenback 4x12 Vintage /
   Glass 2x12 Open / Acoustic Dreadnought / Custom .WAV IRs)
  [Blend A <-> B + Stereo Pan Spread] ->
170 Hz Dynamic Chug Tamer + Switchable Mix Cut (FOH) / Room Thump (IEM) ->
Pre-FX Volume Swell (CC 7) -> True-Stereo Live Doubler ->
Diatonic Pitch Harmonizer -> Stereo Phaser -> Analog BBD Chorus ->
Optical Stereo Tremolo -> Ducking Stereo Tape Delay (BPM Sync + Trails) ->
Dattorro Shimmer Reverb (Trails) -> Soft-Envelope Safety Limiter -> Output
```

## Channels & Built-In Physical Cabinets

- **Acoustic (`Acoustic Dreadnought`):** LA-2A optical leveling, de-humbuck contour, 4× oversampled phosphor-bronze overtone synthesizer, and physical modal spruce-top + Helmholtz cavity IR calibrated against real Neumann U87 acoustic recordings.
- **Clean (`Glass 2x12 Open`):** High-headroom optical-leveled 6L6/Twin preamp paired with an open-back 2×12 U87/R121 cab.
- **Crunch (`Greenback 4x12 Vintage`):** Touch-responsive British progressive crunch (ECC83 + EL34 transformer flux) paired with a KM184/M160 1960AX G12M-25 4×12.
- **Rhythm (`Obsidian 4x12 V30`):** Tight 7-string high-gain rhythm paired with a phase-aligned SM57/MD421 Baltic birch 4×12 V30.
- **Lead (`Shadow 4x12 Dark`):** Creamy liquid solo channel paired with a Royer R121 ribbon + off-axis SM57 4×12.
- **Dual-Cab Engine:** Enable Cab B to blend any two built-in or custom `.wav` IRs in mono or stereo pan spread (`PAN 0–100%`) with off-thread cross-correlation phase/polarity alignment and true-stereo Live Doubler integration (`0%` extra CPU when off).

## FCB1010 / MIDI Control Map

- **Program Change:**
  - **Preset Mode (`PC 0–4`):** `0` Acoustic • `1` Clean • `2` Crunch • `3` Rhythm • `4` Lead
  - **Song / Setlist Mode (`obsidian-rack`):** Bank×4 (`PC = song*4 + scene`) or 4-scene stepping (`CC 31/32` prev/next song, `CC 64` tap tempo)
- **Expression Pedal A (`CC 4`, `CC 11`, or `CC 27`):** Auto-Engage Pre-Amp Wah
- **Expression Pedal B (`CC 7`):** Smooth Pre-FX Volume Swell (preserves Delay & Reverb trails)
- **Stompbox Toggles (`CC 20–29`, `>=64` ON / `<64` OFF):**
  - `CC 20` Boost • `CC 21` Mark V EQ • `CC 22` Doubler • `CC 23` Chorus • `CC 24` Delay • `CC 25` Reverb • `CC 26` Room Thump • `CC 27` Harmonizer • `CC 28` Phaser • `CC 29` Tremolo

## Build, Test & Install (macOS)

```bash
# Run unit tests (37 DSP, rack, preset, and diagnostics tests)
cargo test --features rack

# Benchmark real-time 128-sample @ 48 kHz DSP load
cargo run --release --example bench_cpu

# Build signed VST3 & CLAP bundles
cargo xtask bundle obsidian_7 --release

# Install into macOS Audio Plug-Ins folders
rm -rf ~/Library/Audio/Plug-Ins/VST3/Obsidian-7.vst3 ~/Library/Audio/Plug-Ins/CLAP/Obsidian-7.clap
cp -R target/bundled/Obsidian-7.vst3 ~/Library/Audio/Plug-Ins/VST3/
cp -R target/bundled/Obsidian-7.clap ~/Library/Audio/Plug-Ins/CLAP/
```

## Standalone Rack + PWA (macOS & Raspberry Pi 5)

```bash
# Build & run standalone 4-out FOH/IEM rack server + embedded mobile PWA
# (binds to 127.0.0.1 by default on macOS; pass --bind 0.0.0.0 for LAN/Pi access)
cargo run --release --features rack --bin obsidian-rack -- --port 8080
```

- **Live 4-Out Split:** Independent FOH (`Outs 1–2`, `Mix Cut`) and IEM (`Outs 3–4`, `Room Thump`) polish/FX buses, safety limiter, auto input-device guard (blocks laptop/Bluetooth mics), and 4-tap live diagnostic capture (`/api/capture`).
- **Raspberry Pi 5 Turnkey Deployment:** See [deploy/pi5/README.md](deploy/pi5/README.md) for headless systemd setup, `SCHED_FIFO` real-time audio priority, RF-safe 5 GHz UNII-1 hotspot, wired Ethernet fallback, and power-cut-safe Read-Only Gig Mode.

## Offline Tone Evaluation (`tone-eval`)

```bash
# Place your own raw 24-bit/48 kHz DI clips in eval/golden_dis/ and run:
cargo run --release --features rack --bin tone-eval -- --name baseline
```

Runs the exact `RackDspProcessor` offline across Rhythm, Crunch, Lead, Clean, and Acoustic cases + a `3713 Hz` aliasing test, enforces spectral/dynamic regression gates, and exports `-14 dBFS` loudness-matched A/B WAVs.

## License

MIT — see [LICENSE](LICENSE).
