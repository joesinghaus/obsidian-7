# Obsidian-7 — Raspberry Pi 5 Live Rack Deployment Guide

Turn a **Raspberry Pi 5** + **MOTU M4** + **ART T8** into an instant-boot, zero-screen, 4-output live guitar rig (`FOH Outs 1–2` + `Band IEM Outs 3–4`) with an RF-safe Android PWA soundcheck controller.

---

## 1. Flash the SD Card (2 Minutes)

1. Open **Raspberry Pi Imager** on your Mac.
2. Choose **Raspberry Pi 5** → **Raspberry Pi OS Lite (64-bit)** (headless, fastest boot, zero desktop bloat).
3. Click **Edit Settings** before writing:
   - Hostname: `obsidian-rack`
   - Enable **SSH** (password or your Mac SSH key)
   - User: e.g. `pi` (or your preferred username)
   - Temporarily enter your home Wi-Fi (only needed once to copy/build the repo).
4. Boot the Pi 5 with the **MOTU M4** plugged into a USB 3.0 port (and the official **27W USB-C PSU**).

---

## 2. First-Time Install & One-Command Updates

### First-Time Setup (Day 1)
From your Mac, copy the repo and run the turnkey installer once:

```bash
rsync -av --exclude target --exclude .git --exclude eval --exclude renders --exclude test_samples --exclude certs --exclude backups \
  ./ \
  pi@obsidian-rack.local:~/obsidian-7/

ssh pi@obsidian-rack.local "cd ~/obsidian-7 && chmod +x deploy/pi5/*.sh && ./deploy/pi5/install.sh"
```

### Every Future Update (One Command from Your Mac)
```bash
# Default: compiles natively for Pi 5 (aarch64 cortex-a76, Debian Bookworm glibc)
# inside OrbStack/Docker on your Mac and ships ONLY the ~8.5 MB binary to the Pi
# (zero Pi RAM/swap pressure, zero SD card wear):
./deploy/pi5/deploy_from_mac.sh pi@obsidian-rack.local

# Also overwrite /etc/systemd/system/obsidian-rack.service & reload systemd when
# the unit file changes (otherwise local tweaks like --buffer-size 32 are preserved
# and a diff notice is printed):
./deploy/pi5/deploy_from_mac.sh --update-service pi@obsidian-rack.local

# Optional: test-build the Pi 5 binary locally without a Pi connected
./deploy/pi5/deploy_from_mac.sh --build-only

# Optional fallback: rsync source and compile directly on the Pi (-j 2, swap-safe)
./deploy/pi5/deploy_from_mac.sh --build-on-pi pi@obsidian-rack.local
```
Checks that Read-Only Gig Mode isn't active, builds the Pi 5 binary (`target/pi5-aarch64/release/obsidian-rack`), installs `/usr/local/bin/obsidian-rack`, alerts you if `obsidian-rack.service` has upstream changes (or updates it with `--update-service`), restarts `obsidian-rack.service`, and prints the live MOTU M4 + MIDI status.

What `install.sh` configures automatically:
- Compiles `obsidian-rack` with Cortex-A76 native SIMD optimizations (`-C target-cpu=native`)
- Installs `/etc/security/limits.d/99-obsidian-rt.conf` (`rtprio 95`, `memlock unlimited`)
- Locks all 4 Pi 5 cores to the `performance` governor (eliminates frequency-scaling audio dropouts)
- Isolates **CPU Core 3** (`isolcpus=3 nohz_full=3 rcu_nocbs=3 irqaffinity=0-2`) and disables USB autosuspend (`usbcore.autosuspend=-1`) so Linux, Wi-Fi, MIDI, and the PWA server stay on Cores 0–2 while audio/MIDI USB interfaces never power-save
- Disables Linux RT throttling (`kernel.sched_rt_runtime_us = -1`), swap (`dphys-swapfile` / `vm.swappiness = 0`), and noisy background timers/daemons (`apt-daily*`, `bluetooth`, `ModemManager`, `cups`) to prevent shared L3 cache / RAM bursts mid-gig
- Installs and enables `obsidian-rack.service` (`--audio-device M4 --buffer-size 64 --sample-rate 48000 --audio-core 3`, `OOMScoreAdjust=-900`, serving the PWA on port `80`)
- Installs least-privilege `/etc/sudoers.d/obsidian-rfkill` so the PWA's **Show Mode / Radio Silence** button kills Wi-Fi cleanly
- Persists presets, custom `.wav` IRs, setlists, and last state atomically under `/var/lib/obsidian-7`

---

## 3. Enable RF-Safe 5 GHz Hotspot & Zero-RF Wired Fallback

Once installation finishes, run both network scripts on the Pi 5:

```bash
# 1. Lock Wi-Fi hotspot strictly to 5 GHz UNII-1 Ch 36 (5.18 GHz) @ 4 dBm (Shure GLX-D+ safe)
#    OBSIDIAN_PASS is required (8–63 chars) — there is intentionally no hardcoded default password.
sudo OBSIDIAN_PASS='<your-strong-passphrase>' ~/obsidian-7/deploy/pi5/setup_hotspot.sh

# 2. Configure zero-RF direct Ethernet fallback (10.77.1.1 / obsidian-rack.local)
sudo ~/obsidian-7/deploy/pi5/setup_wired_fallback.sh
```

- **Hotspot SSID:** `Obsidian7-Rack` (override with `OBSIDIAN_SSID=...`, country with `OBSIDIAN_COUNTRY=...`) / **Pass:** your chosen `OBSIDIAN_PASS`
- **Soundcheck Wi-Fi PWA URL:** `http://10.77.0.1` or `http://obsidian-rack.local` (upgrades to `https://` automatically once Step 4 below is enabled)
- **Zero-RF Wired Fallback URL (even during Show Mode):** `http://10.77.1.1` or `http://obsidian-rack.local` (plug your phone/Mac directly into the Pi 5 Ethernet port—no router needed)

---

## 4. Enable Local HTTPS for True Fullscreen PWA Install (`mkcert` + Caddy)

Chrome on Android only allows full standalone PWA installation (**Install app**, no address bar + Service Worker offline caching) over **HTTPS**. Using `mkcert` + Caddy gives you trusted local HTTPS offline on stage with **< 0.05% CPU** (hardware AES-GCM on Pi 5, zero audio impact) and full **Read-Only Gig Mode** compatibility (`auto_https off`, `admin off`).

**Security model:** Your private CA key (`rootCA-key.pem`) stays strictly on your Mac. Only the public `obsidian-7-rootCA.pem` goes to your phone once, and only the leaf cert+key scoped to `obsidian-rack.local` / `10.77.0.1` / `10.77.1.1` goes to the Pi.

```bash
# 1. On your Mac (one-time): install mkcert and generate certs under ./certs/ (git-ignored)
brew install mkcert
./deploy/pi5/generate_https_certs.sh

# 2. Trust ONLY the PUBLIC CA cert on your phone (one-time):
#    Copy ./certs/obsidian-7-rootCA.pem (NEVER rootCA-key.pem!) to your phone:
#    - Android: Settings -> Security -> Encryption & credentials -> Install a certificate -> CA certificate
#    - iOS:     AirDrop -> Install Profile -> Settings -> General -> About -> Certificate Trust Settings

# 3. Deploy ONLY the leaf cert+key to the Pi 5 & enable Caddy TLS on :443 (auto-redirects :80 -> :443):
./deploy/pi5/generate_https_certs.sh --deploy pi@obsidian-rack.local
```

- Open **`https://obsidian-rack.local`** (or `https://10.77.0.1`) on Android Chrome → tap `⋮` → **Install app** (true fullscreen standalone PWA with zero browser chrome).
- **Check status / revert to plain HTTP anytime on the Pi:**
  ```bash
  ~/obsidian-7/deploy/pi5/setup_https.sh status
  sudo ~/obsidian-7/deploy/pi5/setup_https.sh disable
  ```
- **Test HTTPS PWA install from your Mac over home Wi-Fi:** Pass your Mac's LAN IP to `./deploy/pi5/generate_https_certs.sh <mac-lan-ip>`, run `obsidian-rack --port 8080`, then `caddy run --config ./certs/Caddyfile.local` and open `https://<mac-lan-ip>:8443` on your phone.

---

## 5. Gig Workflow & Power-Cut-Safe Read-Only Mode

- **Soundcheck:** Connect Android to `Obsidian7-Rack`, set MOTU M4 input gain to hit the `-12 to -6 dBFS` green sweet spot, balance FOH (`Mix Cut`) vs IEM (`Room Thump`) trims, and verify your setlist on the **STAGE** tab.
- **Showtime:** Tap **RADIO SILENCE** on `I/O & RIG`. The Pi disables its Wi-Fi radio (`rfkill block wifi`) for zero RF noise; audio, FCB1010 MIDI, and wired Ethernet (`http://10.77.1.1`) keep running uninterrupted. Power-cycling the rack re-enables Wi-Fi for the next soundcheck.
- **Power-Cut-Safe SD Card (One-Command Toggle):**
  ```bash
  # Lock SD card read-only before a gig (yanking rack power can never corrupt the Pi):
  sudo ~/obsidian-7/deploy/pi5/toggle_readonly.sh enable && sudo reboot

  # Unlock back to writable when editing setlists or pushing updates from your Mac:
  sudo ~/obsidian-7/deploy/pi5/toggle_readonly.sh disable && sudo reboot

  # Check current state anytime:
  ~/obsidian-7/deploy/pi5/toggle_readonly.sh status
  ```

---

## 6. Backing Up & Syncing Presets, Setlists & Custom IRs

All runtime user data on the Pi lives in `/var/lib/obsidian-7/` (`last_state.json`, `presets.json`, `setlist.json`, `irs/*.wav`) and survives binary updates untouched.

- **Single presets, setlists & IR uploads:** Use the PWA directly (Presets Export/Import `.json`, Stage Setlist `EXPORT`/`IMPORT`, and Cab A/B `.wav` upload).
- **Full Pi backup / restore / bulk IR push from your Mac** (stored locally under git-ignored `./backups/pi5-config/`):
  ```bash
  # Pull a full backup of presets, setlist & custom IRs from the Pi
  ./deploy/pi5/sync_data.sh backup pi@obsidian-rack.local

  # Restore a backup back onto the Pi (or onto a spare backup Pi) and restart audio
  ./deploy/pi5/sync_data.sh restore pi@obsidian-rack.local

  # Bulk-copy custom .wav cab IRs into /var/lib/obsidian-7/irs/
  ./deploy/pi5/sync_data.sh push-irs pi@obsidian-rack.local ~/path/to/my-irs/
  ```

---

## 7. Quick Diagnostics on the Pi

```bash
# Watch live boot, MOTU M4 lock, and MIDI port status
journalctl -u obsidian-rack -f

# Verify MOTU M4 4-channel ALSA device & USB MIDI port
aplay -l && amidi -l

# Confirm Wi-Fi is locked to 5.18 GHz Ch 36 @ 4 dBm
iw dev wlan0 info

# Confirm CPU Core 3 is isolated for audio threads (reboot after first install)
~/obsidian-7/deploy/pi5/setup_core_isolation.sh status

# Optional: test ultra-low 32-sample (~0.67 ms) buffer once Core 3 isolation is active
# Edit /etc/systemd/system/obsidian-rack.service -> change `--buffer-size 64` to `--buffer-size 32`,
# then run `sudo systemctl daemon-reload && sudo systemctl restart obsidian-rack` and watch `xrun_count` in the PWA.
```
