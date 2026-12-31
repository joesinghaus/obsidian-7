# Obsidian-7

A zero-allocation, real-time **5-channel** 7-string metal guitar amplifier & live rack suite (**VST3** / **CLAP** plugin + headless **`obsidian-rack`** server & mobile PWA for macOS, Windows, Linux, and Raspberry Pi 5) written in Rust with `nice-plug`, `egui`, `fft-convolver`, `cpal`, and `axum`.

Voiced for tight, harmonically articulate 7-string metal, progressive crunch, shimmering cleans, and true-stereo studio-mic'd acoustics — with **7 physically modeled built-in cabinets** (including dual-mic stereo Acoustic Dreadnought & Concert IRs and Celestion Alnico 2×12 Blue), **reactive speaker impedance & dynamic rail sag**, **Dual-Cab A/B Blending + Stereo Pan Spread + Auto Phase-Alignment**, **Mesa Mark V 5-band Graphic EQ**, **Parallel Dual-Amp**, **Twin-Rig Diatonic Harmonizer**, **Roland JC-120 Split-Speaker Chorus**, **Fender Twin Spring Reverb**, **60s Stereo Wet Looper**, **IEM-Only Click Metronome**, **Always-On 24-Bit VOX Recorder**, **Per-Song Backing Track Triggers**, **FCB1010** MIDI control, offline **Tone Lab (`tone-eval`)**, and multi-core **Tone Match (`tone-match`)**.

## Screenshots

### Desktop Plugin (VST3 / CLAP — `egui`)

![Obsidian-7 VST3/CLAP — Rhythm Channel, Mark V 5-Band EQ & 7-Cab Dual-IR Convolver](docs/screenshots/vst-eq-cab-rhythm.png)

| Lead Channel — Wah, Doubler, Stereo/JC-120 Chorus, Delay & Hall/Spring Reverb | Clean Channel — Twin-Rig Diatonic Harmonizer, Phaser & 3-Mode Tremolo |
| :---: | :---: |
| ![Obsidian-7 VST3/CLAP — Lead Channel & Stereo FX](docs/screenshots/vst-pedals-fx-lead.png) | ![Obsidian-7 VST3/CLAP — Clean Channel & Harmonizer](docs/screenshots/vst-harm-phaser-clean.png) |

### Standalone Rack Mobile PWA (Raspberry Pi 5 / Android / macOS)

| Portrait Stage HUD | Stage & Setlist | Amp & Dual Power | 5-Band EQ & 7-Cab IR | I/O & Rig (5 Sub-Views) |
| :---: | :---: | :---: | :---: | :---: |
| ![Obsidian-7 PWA — Portrait HUD](docs/screenshots/pwa-portrait-hud.png) | ![Obsidian-7 PWA — Stage Mode](docs/screenshots/pwa-stage-rhythm.png) | ![Obsidian-7 PWA — Amp Controls](docs/screenshots/pwa-amp-rhythm.png) | ![Obsidian-7 PWA — 5-Band EQ & Dual Cab](docs/screenshots/pwa-eq-cab-lead.png) | ![Obsidian-7 PWA — I/O & Rig](docs/screenshots/pwa-io-rig.png) |

### Zero-Scroll Stage HUD (`/?hud=1`) & Landscape Rack Editor

Bookmark `http://<rack-ip>/?hud=1` (or tap **HUD** in portrait or landscape) on a phone mounted on a mic stand or in a 3U rack for an isolated, zero-scroll stage faceplate with live meters, IEM Click toggle, Looper & Pedals strips, and inline stage tuner via MIDI, or tap **CONTROLS** for the full rack editor:

![Obsidian-7 PWA — Zero-Scroll Rack Faceplate HUD](docs/screenshots/pwa-landscape-rack-hud.png)

| Stage, Setlist & IEM Click (Landscape) | Amp, Pre-Amp Comp & Parallel Dual-Amp |
| :---: | :---: |
| ![Obsidian-7 PWA — Landscape Stage](docs/screenshots/pwa-landscape-stage.png) | ![Obsidian-7 PWA — Landscape Amp](docs/screenshots/pwa-landscape-amp.png) |
| **5-Band Graphic EQ & 7-Cab Dual IR** | **Stereo FX (JC-120 Chorus & Hall/Spring Reverb)** |
| ![Obsidian-7 PWA — Landscape EQ & Cab](docs/screenshots/pwa-landscape-eq-cab.png) | ![Obsidian-7 PWA — Landscape FX](docs/screenshots/pwa-landscape-fx.png) |
| **I/O & Rig (5 Thematic Sub-Views)** | **Inline Stage Tuner (HUD)** |
| ![Obsidian-7 PWA — Landscape I/O & Rig](docs/screenshots/pwa-landscape-io.png) | ![Obsidian-7 PWA — Stage Tuner](docs/screenshots/pwa-landscape-tuner.png) |

## Signal Chain

```mermaid
flowchart TD
    subgraph PRE["1. Input & Pre-Amp"]
        direction LR
        in["Guitar DI"] --> gate["DI Noise Gate"]
        in -. pre-gate .-> tuner["Chromatic Tuner"]
        gate --> wah["Inductor Auto-Wah"]
        wah --> comp["Pre-Amp Comp"]
        comp --> boost["Boost (808 / 33 / TC / RAT)"]
    end

    subgraph CORE["2. Amp, Mark V EQ & Dual Cab"]
        direction LR
        amp["4x ADAA 5-Channel Amp + Speaker Impedance"] --> sum_amp["Preamp Blend"]
        dual["Parallel Preamp Layer (5150 / Recto / Clean / 8100 — Crunch/Rhythm/Lead)"] -. optional .-> sum_amp
        sum_amp --> geq["Mark V 5-Band EQ"]
        geq --> cab_a["Cab A FFT IR (7 Built-In / Stereo Acoustic)"]
        geq -. optional .-> cab_b["Cab B FFT IR (Phase-Aligned)"]
        cab_a --> cab_mix["Cab Blend & Pan"]
        cab_b -.-> cab_mix
        cab_mix --> chug["170 Hz Chug Tamer"]
    end

    subgraph FX["3. Stereo Post-FX Rack"]
        direction LR
        swell["Volume Swell"] --> harm["Diatonic Harmonizer (+ Twin Rig)"]
        harm --> mod1["Phaser • 3-Mode Tremolo"]
        mod1 --> dbl["Stereo Doubler"]
        dbl --> chor["Stereo / JC-120 Chorus"]
        chor --> time["Ducking Delay • Hall/Spring Reverb"]
    end

    subgraph OUT["4. Live Stage Bus & 4-Out Split"]
        direction LR
        looper["60s Stereo Wet Looper"] --> foh["FOH Outs 1-2 (Mix Cut)"]
        looper --> iem["IEM Outs 3-4 (Room Thump)"]
        backing["Song Backing/Intro WAV"] -.-> foh
        backing -.-> iem
        click["IEM Click Metronome"] -. IEM only .-> iem
        foh --> lim["Safety Limiter"]
        iem --> lim
        lim -.-> rec["24-Bit VOX Recorder"]
    end

    boost --> amp
    boost -.-> dual
    chug --> swell
    time --> looper
```

## Channels & 7 Built-In Physical Cabinets

- **Acoustic (`Acoustic Dreadnought` & `Acoustic Concert`):** LA-2A optical leveling, de-humbuck contour, 4× oversampled phosphor-bronze overtone synthesizer, velocity-dependent spruce top-plate dynamics, and natural decay-dependent HF string damping. Both acoustic bodies run **true-stereo dual-mic physical modal convolution** (`8192` samples / `170.7 ms` wood decay, Neumann KM184 @ 12th fret L + Neumann U87 @ lower bout R, comb-free mono collapse): deep spruce/rosewood **`Acoustic Dreadnought`** (`98 / 196 Hz`) and intimate fingerstyle cedar/mahogany **`Acoustic Concert`** (`114 / 224 Hz`).
- **Clean (`Glass 2x12 Open` & `Alnico 2x12 Blue`):** High-headroom optical-leveled 6L6/Twin preamp with open-back 2×12 speaker impedance modeling, volume-dependent Fender Blackface bright cap, magnetic-pluck paper-cone cushion, and touch-sensitive pushed tube warmth above `gain > 0.55`. Pair with **`Glass 2×12 Open`** (U87/R121 studio clean) or **`Alnico 2×12 Blue`** (Vox AC30 Celestion Alnico Blue 15W, U47 FET + R121 chime).
- **Crunch (`Greenback 4x12 Vintage`):** Touch-responsive British progressive crunch (ECC83 + EL34 transformer flux, reactive 4×12 speaker impedance, low-end current sag) paired with a KM184/M160 1960AX G12M-25 4×12.
- **Rhythm (`Obsidian 4x12 V30`):** Tight 7-string high-gain rhythm with reactive 4×12 speaker impedance & dynamic low-end sag paired with a phase-aligned SM57/MD421 Baltic birch 4×12 V30.
- **Lead (`Shadow 4x12 Dark`):** Creamy liquid solo channel paired with a Royer R121 ribbon + off-axis SM57 4×12.
- **Centered 5.0 Defaults & Per-Channel Memory:** All 5 channels center `Bass / Mid / Treble / Depth / Presence` at `5.0`, remember their own **AMP** and **EQ & CAB** settings across channel switches and restarts (DAW project state in VST3/CLAP, `last_state.json` in `obsidian-rack`), and ship with **7 stereo-doubled factory presets** plus an empty user bank and 1 starter song. Rig-level switches (`INPUT`, `MASTER`, `4x OS`, `CAB ON/OFF`), all `FX` pedals, and `I/O & RIG` routing stay shared. Use **RESET DEFAULT** under `I/O & RIG → PRESETS` in the PWA to restore the live tone and all 5 channels to factory defaults without touching FOH/IEM trims, setlists, or saved presets.
- **Dual-Cab Engine:** Enable Cab B to blend any two built-in or custom `.wav` IRs in mono or stereo pan spread (`PAN 0–100%`) with off-thread cross-correlation phase/polarity alignment and true-stereo Live Doubler integration (`0%` extra CPU when off).

## Stereo FX Rack

- **Diatonic Harmonizer:** Pitch-locked TD-PSOLA/WSOLA shifter with Hermite interpolation, formant taming, **Stereo Spread**, and **Twin Rig** (routes the pitch-shifted DI through a full parallel 2nd amp + cab stack).
- **Modulation:** Bass-anchored **Phaser** (`Script` / `Jet` / `Clean`), 3-mode **Tremolo** (`Optical` / `Harmonic` / `Chop` + stereo pan), **True-Stereo Live Doubler**, and **BBD Chorus** (`Stereo` 4-voice quadrature + `JC-120` Roland Jazz Chorus split-speaker dry/vibrato).
- **Time & Space:** Tempo-synced **Ducking Tape Delay** and dual-mode **Reverb** (`Hall` FDN with octave Shimmer + `Spring` Fender Twin 3-spring dispersive drip/boing tank).

## MIDI Control (`midi_map.json`)

Both the VST3/CLAP plugin and standalone `obsidian-rack` load a **preset-independent** MIDI map from `~/.config/obsidian-7/midi_map.json` (macOS/Linux) or `%APPDATA%\obsidian-7\midi_map.json` (Windows), overridable via `OBSIDIAN_MIDI_MAP` or `obsidian-rack --midi-map <path>`. Because the map is decoupled from presets and setlists, switching songs or importing tones never alters your foot controller layout.

- Ships with a ready-to-use **Behringer FCB1010** default (seeded to `midi_map.json` on first run), supporting channel/song Program Changes, Auto-Wah & Pre-FX Volume Swell expression pedals, all stompbox toggles, Looper commands, IEM Click toggle, Backing Track trigger, Tap Tempo, and Chromatic Tuner.
- Supports optional 1-based MIDI channel filtering (`midi_channel: null` = Omni), configurable `toggle_threshold`, and expression pedal polarity inversion (`invert_wah`, `invert_swell`).
- Edit `midi_map.json` directly, use **Live MIDI Monitor**, **One-Tap MIDI Learn**, or the built-in **Stock FCB1010 `.syx` Generator & Direct Flasher** from the PWA (**I/O & RIG → MIDI**), or hot-reload live over HTTP without restarting `obsidian-rack` (`GET/POST /api/midi_map`, `/api/midi_learn`, `/api/fcb1010/flash`).

```json
{
  "version": 1,
  "midi_channel": null,
  "toggle_threshold": 64,
  "invert_wah": false,
  "invert_swell": false,
  "program_channels": { "0": "acoustic", "1": "clean", "2": "crunch", "3": "rhythm", "4": "lead" },
  "cc": {
    "4": "wah", "7": "volume_swell", "20": "boost", "24": "delay", "64": "tap_tempo", "65": "tuner"
  }
}
```

## Build, Test & Install (macOS, Windows & Linux)

Prebuilt **macOS Universal (`arm64` + `x86_64`)**, **Windows x64**, and **Linux x86_64 (Bookworm / glibc 2.36+)** VST3/CLAP bundles — plus standalone **`obsidian-rack`** binaries for **macOS Universal**, **Windows x64**, **Linux x86_64**, and **Raspberry Pi 5 (`aarch64` Bookworm)** — are built automatically by GitHub Actions ([build-plugins.yml](.github/workflows/build-plugins.yml)) on every push to `main` (available under the **Actions** tab, and attached to **Releases** on `v*` tags).

### macOS
```bash
# Run unit & integration tests (DSP, rack, recorder, looper, MIDI/FCB1010, preset, PWA, and diagnostics)
cargo test --features rack

# Benchmark real-time 128-sample @ 48 kHz DSP load
cargo run --release --example bench_cpu

# Validate Linux / Pi 5 builds, tests, strict Clippy, and stress_test locally via Docker / OrbStack
./scripts/check_linux_ci.sh          # Fast Pi 5 / rack check
./scripts/check_linux_ci.sh --full   # Full Linux plugin + rack + stress_test

# Build signed VST3 & CLAP bundles (or `bundle-universal` for arm64 + x86_64)
cargo xtask bundle obsidian_7 --release

# Install into macOS Audio Plug-Ins folders
rm -rf ~/Library/Audio/Plug-Ins/VST3/Obsidian-7.vst3 ~/Library/Audio/Plug-Ins/CLAP/Obsidian-7.clap
cp -R target/bundled/Obsidian-7.vst3 ~/Library/Audio/Plug-Ins/VST3/
cp -R target/bundled/Obsidian-7.clap ~/Library/Audio/Plug-Ins/CLAP/
```

### Windows (x64 MSVC)
```powershell
# Requires Rust (x86_64-pc-windows-msvc) + Visual Studio Build Tools (C++)
cargo xtask bundle obsidian_7 --release

# Install into standard Windows plugin folders
Copy-Item -Recurse -Force target\bundled\Obsidian-7.vst3 "$env:CommonProgramFiles\VST3\"
Copy-Item -Force target\bundled\Obsidian-7.clap "$env:CommonProgramFiles\CLAP\"
```

### Linux (x86_64)
```bash
# Requires X11/Wayland/OpenGL dev headers (e.g. Debian/Ubuntu: libx11-dev libx11-xcb-dev libxcursor-dev libxcb1-dev libxcb-icccm4-dev libxcb-dri2-0-dev libgl1-mesa-dev libwayland-dev libxkbcommon-dev)
cargo xtask bundle obsidian_7 --release

# Install into standard user plugin folders (or extract Obsidian-7-Linux-x86_64.tar.gz)
mkdir -p ~/.vst3 ~/.clap
cp -R target/bundled/Obsidian-7.vst3 ~/.vst3/
cp target/bundled/Obsidian-7.clap ~/.clap/
```

## Standalone Rack + PWA (macOS, Windows & Raspberry Pi 5)

```bash
# Build & run standalone 4-out FOH/IEM rack server + embedded mobile PWA
# (binds to 127.0.0.1 by default on macOS/Windows; pass --bind 0.0.0.0 for LAN/Pi access,
#  or --headless to run without audio hardware for UI/setlist prep)
cargo run --release --features rack --bin obsidian-rack -- --port 8080
```

> **Windows latency note:** The standalone Windows binary (`obsidian-rack.exe`) uses **WASAPI** (Steinberg ASIO is not included), so audio round-trip latency is higher than on macOS CoreAudio, Linux ALSA, or Raspberry Pi 5. For low-latency live playing on Windows, load the **VST3 / CLAP plugin** inside an ASIO-capable DAW or host instead.

- **Live 4-Out Split:** Independent FOH (`Outs 1–2`, `Mix Cut`) and IEM (`Outs 3–4`, `Room Thump`) polish/FX buses, safety limiter, auto input-device guard (blocks laptop/Bluetooth mics), and guided **DI Input Calibration** (`Auto-Calibrate` + `Apply All`) with an embedded 8-second real guitar **Soundcheck Test Riff**.
- **60s Stereo Wet Looper, IEM-Only Click & Per-Song Backing Tracks:** Built-in Ditto-style post-FX stereo looper (`Rec/Play/Overdub`, `Undo/Redo`, `Clear`), odd-meter IEM-only click metronome (never bleeds to FOH, synced to tap tempo with a live HUD beat dot), and per-song `.wav` intro/backing track triggers.
- **5-Sub-View `I/O & RIG` Console:** Organized into **I/O** (DI calibration, FOH/IEM routing, soundcheck riff), **PRESETS** (factory/user banks + Full Rig `.ZIP` backup/restore), **MIDI** (controller picker, live monitor, one-tap learn, FCB1010 `.syx` flasher), **REC / LAB** (always-on 24-bit VOX recorder with streaming playback & quota pruning + 4-tap Tone Lab diagnostics), and **SYSTEM** (service telemetry + confirmed Pi Power reboot/shutdown).
- **Zero-Scroll Stage HUD (`/?hud=1`):** Tap **HUD** in the top bar (portrait, landscape, or desktop) or bookmark `http://<rack-ip>/?hud=1` for a zero-scroll stage faceplate with live meters, Click & VOX/REC badges, Looper & Pedals strips, 12 signal-chain LEDs, mini Mark V EQ curve, 1–10 per-song scene blades (`PC 0..N-1`), and an inline stage tuner via MIDI.
- **Raspberry Pi 5 Turnkey Deployment:** See [deploy/pi5/README.md](deploy/pi5/README.md) for headless systemd setup, `SCHED_FIFO` real-time audio priority, RF-safe 5 GHz UNII-1 hotspot, wired Ethernet fallback, and power-cut-safe Read-Only Gig Mode.

## Offline Tone Evaluation (`tone-eval`)

```bash
# Place your own raw 24-bit/48 kHz DI clips in eval/golden_dis/ and run:
cargo run --release --features rack --bin tone-eval -- --name baseline
```

Runs the exact `RackDspProcessor` offline across Rhythm, Crunch, Lead, Clean, and Acoustic cases + a `3713 Hz` aliasing test, enforces spectral/dynamic/linearity regression gates, and exports `-14 dBFS` loudness-matched A/B WAVs.

## Offline Tone Match (`tone-match`)

```bash
# Match any isolated reference guitar WAV into a portable Obsidian-7 .json preset (+ optional residual cab IR):
cargo run --release --features rack --bin tone-match -- \
  --ref path/to/reference_guitar.wav \
  --di path/to/your_di.wav \
  --match-ir --budget normal
```

Optimizes real Obsidian-7 amp/boost/dual-amp/tone-stack/Mark-V-EQ/cab controls across all CPU cores using riff-independent 30-band 1/3-octave spectral + 4-band crest-factor matching, optionally synthesizes a clamped minimum-phase residual cab IR (`--match-ir`), exports a `.json` preset compatible with both VST3/CLAP and the Pi 5 PWA, and writes `-14 dBFS` loudness-matched A/B WAVs (`01_reference.wav`, `02_matched_knobs.wav`, `03_matched_with_ir.wav`) + `report.json`. Pass `--di` to use your own DI or omit it to use the built-in 8-second metal DI.

## License

MIT — see [LICENSE](LICENSE).

### Third-Party Audio Attribution

The standalone rack's embedded soundcheck demo riff (`src/rack/demo_riff.ima`) is adapted from `Sample6.wav` in [DryGuitarSamples](https://github.com/mikeoliphant/DryGuitarSamples) by **Mike Oliphant**, licensed under [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/) (excerpted to an 8.0-second loop with loop fades, 35 Hz high-pass filtering, and 24 kHz 4-bit IMA-ADPCM encoding).
