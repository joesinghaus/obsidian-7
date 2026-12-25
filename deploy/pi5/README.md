# Obsidian-7 — Raspberry Pi 5 Live Rack Deployment Guide

Turn a **Raspberry Pi 5** + **MOTU M4** + **ART T8** into an instant-boot, zero-screen, 4-output live guitar rig (`FOH Outs 1–2` + `Band IEM Outs 3–4`) with an RF-safe Android PWA soundcheck controller.

---

## 1. Flash the SD Card (2 Minutes)

1. Open **Raspberry Pi Imager** on your Mac.
2. Choose **Raspberry Pi 5** → **Raspberry Pi OS Lite (64-bit)** (headless, fastest boot, zero desktop bloat).
3. Click **Edit Settings** before writing:
   - Hostname: `obsidian-rack`
   - Enable **SSH** (password or your Mac SSH key)
   - User: e.g. `jakobo`
   - Temporarily enter your home Wi-Fi (only needed once to copy/build the repo).
4. Boot the Pi 5 with the **MOTU M4** plugged into a USB 3.0 port (and the official **27W USB-C PSU**).

---

## 2. Copy Repo & Run Turnkey Installer

From your Mac:

```bash
rsync -av --exclude target --exclude .git \
  /Users/jakobo/.gemini/antigravity/scratch/obsidian-7/ \
  jakobo@obsidian-rack.local:~/obsidian-7/
```

Then SSH into the Pi 5 and run the installer:

```bash
ssh jakobo@obsidian-rack.local
cd ~/obsidian-7
chmod +x deploy/pi5/install.sh deploy/pi5/setup_hotspot.sh
./deploy/pi5/install.sh
```

What `install.sh` configures automatically:
- Compiles `obsidian-rack` with Cortex-A76 native SIMD optimizations (`-C target-cpu=native`)
- Installs `/etc/security/limits.d/99-obsidian-rt.conf` (`rtprio 95`, `memlock unlimited`)
- Locks all 4 Pi 5 cores to the `performance` governor (eliminates frequency-scaling audio dropouts)
- Installs and enables `obsidian-rack.service` (`SCHED_FIFO` prio 80, `--audio-device M4 --buffer-size 64 --sample-rate 48000`, serving the PWA on port `80`)
- Installs least-privilege `/etc/sudoers.d/obsidian-rfkill` so the PWA's **Show Mode / Radio Silence** button kills Wi-Fi cleanly
- Persists presets, custom `.wav` IRs, setlists, and last state atomically under `/var/lib/obsidian-7`

---

## 3. Enable the RF-Safe 5 GHz UNII-1 Hotspot (Shure GLX-D+ Safe)

Once installation finishes, lock the Pi's hotspot to **5 GHz Channel 36 (5.18 GHz) at 4 dBm** (strictly outside Shure GLX-D+'s `2.4 GHz` and `5.8 GHz` hopping bands):

```bash
sudo ~/obsidian-7/deploy/pi5/setup_hotspot.sh
```

- **SSID:** `Obsidian7-Rack` (override with `OBSIDIAN_SSID=...`)
- **Password:** `obsidian7live` (override with `OBSIDIAN_PASS=...`)
- **PWA URL:** `http://10.77.0.1` or `http://obsidian-rack.local`
- On Android Chrome: open the URL → tap `⋮` → **Add to Home screen**.

---

## 4. Gig Workflow & Power-Cut Safety

- **Soundcheck:** Connect Android to `Obsidian7-Rack`, set MOTU M4 input gain to hit the `-12 to -6 dBFS` green sweet spot, balance FOH (`Mix Cut`) vs IEM (`Room Thump`) trims, and verify your setlist on the **STAGE** tab.
- **Showtime:** Tap **RADIO SILENCE** on `I/O & RIG`. The Pi disables its Wi-Fi radio (`rfkill block wifi`) for zero RF noise; audio, FCB1010 MIDI, and wired Ethernet (`obsidian-rack.local`) keep running uninterrupted. Power-cycling the rack re-enables Wi-Fi for the next soundcheck.
- **Power-Cut-Safe SD Card (Recommended once dialed in):**
  - Keep `/var/lib/obsidian-7` writable (small atomic `.tmp` + `rename` writes only when you save a preset/setlist).
  - Run `sudo raspi-config` → **Performance Options → Overlay File System → Enable** (read-only root OS) *or* mount `/` with `commit=1` + keep `ext4` journaling enabled. With OverlayFS enabled on root, yanking the rack power cord after a show can **never** corrupt the OS.
  - *(Note: if you enable OverlayFS on `/`, remember `/var/lib/obsidian-7` is also under `/` unless placed on a separate small writable partition—or simply disable OverlayFS when updating firmware/presets and re-enable before a tour!)*

---

## 5. Quick Diagnostics on the Pi

```bash
# Watch live boot, MOTU M4 lock, and MIDI port status
journalctl -u obsidian-rack -f

# Verify MOTU M4 4-channel ALSA device & USB MIDI port
aplay -l && amidi -l

# Confirm Wi-Fi is locked to 5.18 GHz Ch 36 @ 4 dBm
iw dev wlan0 info
```
