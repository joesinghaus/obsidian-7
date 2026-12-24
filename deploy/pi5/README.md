# Raspberry Pi 5 Live IEM Rack Deployment Guide

Built for rock-solid RF coexistence with **Shure GLXD16+ / GLXD4R+** (which frequency-hop across **2.4 GHz** and **5.8 GHz**).

## 1. Build for Raspberry Pi 5 (`aarch64-unknown-linux-gnu`)
Either compile directly on the Pi 5 (takes ~2 min):
```bash
cargo build --release --features rack --bin obsidian-rack
sudo cp target/release/obsidian-rack /usr/local/bin/obsidian-rack
```

## 2. Provision UNII-1 Ch 36 Hotspot, Wired Fallback & Auto-Start
```bash
sudo chmod +x deploy/pi5/setup-pi5-rack.sh
sudo HOTSPOT_SSID="Obsidian-7-Rack" HOTSPOT_PASS="yourpassword" COUNTRY_CODE="CH" ./deploy/pi5/setup-pi5-rack.sh
sudo systemctl start obsidian-rack
```

## 3. Verify RF Safety (Zero Overlap with Shure GLX-D+)
Run:
```bash
iw dev wlan0 info
```
Confirm:
- **Channel:** `36 (5180 MHz)`, width `20 MHz` — safely isolated in UNII-1 between Shure's `2.40–2.48 GHz` and `5.725–5.85 GHz` bands.
- **TX Power:** `4.00 dBm` (`~2.5 mW`) — plenty for soundcheck next to the rack without flooding nearby receivers.

## 4. Soundcheck & Show Mode Workflow
1. **Soundcheck:** Connect Android phone to `Obsidian-7-Rack` Wi-Fi (or plug in a wired Ethernet / USB-C adapter to reach `http://obsidian-rack.local:8080` with zero RF).
2. Dial in **FOH Outs 1–2 (`MIX CUT`)** and **IEM Outs 3–4 (`ROOM THUMP`)**, save presets, and upload any `.wav` IRs.
3. **Showtime:** Open **I/O & RIG → `RADIO SILENCE`**. The Pi runs `rfkill block wifi`, dropping Wi-Fi RF emission to `0 mW` while live audio, **FCB1010** MIDI switching, and wired Ethernet/USB-C stay 100% active.
4. **Next Rehearsal / Gig:** Power-cycling the rack automatically runs `rfkill unblock wifi` at boot so your phone reconnects immediately.
