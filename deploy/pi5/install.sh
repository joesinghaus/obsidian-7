#!/usr/bin/env bash
# Turnkey installer for Obsidian-7 Standalone 4-Out Rack on Raspberry Pi 5
# (Raspberry Pi OS Lite 64-bit / Debian Bookworm or Trixie).
#
# Run on the Pi 5 from the repo root:
#   ./deploy/pi5/install.sh

set -euo pipefail

REPO_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
DEPLOY_DIR="${REPO_DIR}/deploy/pi5"
RUN_USER="${SUDO_USER:-$USER}"
CONFIG_DIR="/var/lib/obsidian-7"

echo "==> Installing system dependencies (ALSA, mDNS, RF tools, build chain)..."
sudo apt-get update
sudo apt-get install -y --no-install-recommends \
  build-essential pkg-config libasound2-dev curl ca-certificates \
  avahi-daemon rfkill iw network-manager dnsmasq-base

echo "==> Ensuring Rust toolchain is installed for ${RUN_USER}..."
if ! command -v cargo >/dev/null 2>&1; then
  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
  export PATH="$HOME/.cargo/bin:$PATH"
fi

echo "==> Building obsidian-rack (aarch64 headless release, native Cortex-A76 tuning)..."
cd "${REPO_DIR}"
RUSTFLAGS="-C target-cpu=native" cargo build --release --no-default-features --features rack --bin obsidian-rack

echo "==> Installing binary to /usr/local/bin/obsidian-rack..."
sudo install -m 0755 "${REPO_DIR}/target/release/obsidian-rack" /usr/local/bin/obsidian-rack

echo "==> Configuring persistent config dir (${CONFIG_DIR}) & audio group..."
sudo usermod -aG audio "${RUN_USER}"
sudo mkdir -p "${CONFIG_DIR}"
sudo chown -R "${RUN_USER}:audio" "${CONFIG_DIR}"
sudo chmod 0775 "${CONFIG_DIR}"

echo "==> Installing real-time audio limits & Show Mode sudoers rule..."
sudo install -m 0644 "${DEPLOY_DIR}/99-obsidian-rt.conf" /etc/security/limits.d/99-obsidian-rt.conf
sudo install -m 0440 "${DEPLOY_DIR}/obsidian-rfkill.sudoers" /etc/sudoers.d/obsidian-rfkill
sudo visudo -cf /etc/sudoers.d/obsidian-rfkill

echo "==> Setting hostname to obsidian-rack (http://obsidian-rack.local)..."
sudo hostnamectl set-hostname obsidian-rack || true
sudo systemctl enable --now avahi-daemon

echo "==> Locking CPU governor to 'performance' (prevents audio clock-scaling xruns)..."
cat <<'EOF' | sudo tee /etc/systemd/system/obsidian-cpufreq.service >/dev/null
[Unit]
Description=Lock Raspberry Pi 5 CPU frequency governor to performance
After=multi-user.target

[Service]
Type=oneshot
ExecStart=/bin/sh -c 'for g in /sys/devices/system/cpu/cpu*/cpufreq/scaling_governor; do [ -w "$g" ] && echo performance > "$g"; done'
RemainAfterExit=yes

[Install]
WantedBy=multi-user.target
EOF
sudo systemctl daemon-reload
sudo systemctl enable --now obsidian-cpufreq.service || true

echo "==> Enabling Pi 5 BCM2712 hardware watchdog (auto-reboot on kernel freeze)..."
sudo mkdir -p /etc/systemd/system.conf.d
cat <<'EOF' | sudo tee /etc/systemd/system.conf.d/99-obsidian-watchdog.conf >/dev/null
[Manager]
RuntimeWatchdogSec=10s
RebootWatchdogSec=2min
EOF

echo "==> Isolating CPU Core 3 & disabling USB autosuspend for audio stability..."
sudo "${DEPLOY_DIR}/setup_core_isolation.sh" enable

echo "==> Applying real-time kernel sysctls (no RT throttling, zero swappiness)..."
cat <<'EOF' | sudo tee /etc/sysctl.d/99-obsidian-7-rt.conf >/dev/null
# Allow dedicated Core 3 SCHED_FIFO audio threads without 50 ms RT throttling pauses
kernel.sched_rt_runtime_us = -1
# Keep all memory resident in RAM (never page out audio/IR buffers)
vm.swappiness = 0
EOF
sudo sysctl --system >/dev/null || true

echo "==> Disabling swap & noisy background services/timers (prevents L3 cache / RAM bursts mid-gig)..."
sudo systemctl disable --now dphys-swapfile.service 2>/dev/null || true
sudo swapoff -a 2>/dev/null || true
for unit in \
  apt-daily.timer apt-daily-upgrade.timer man-db.timer \
  bluetooth.service ModemManager.service triggerhappy.service cups.service; do
  sudo systemctl disable --now "${unit}" 2>/dev/null || true
done

echo "==> Installing & enabling obsidian-rack systemd service..."
sed "s/OBSIDIAN_USER/${RUN_USER}/g" "${DEPLOY_DIR}/obsidian-rack.service" \
  | sudo tee /etc/systemd/system/obsidian-rack.service >/dev/null
sudo systemctl daemon-reload
sudo systemctl enable --now obsidian-rack.service

echo ""
echo "============================================================"
echo "  Obsidian-7 Pi 5 Installation Complete!"
echo "============================================================"
echo "  1. Reboot once so Core 3 audio isolation takes effect:"
echo "       sudo reboot"
echo "  2. Check live audio/MIDI status & Core 3 isolation:"
echo "       journalctl -u obsidian-rack -f"
echo "       ${DEPLOY_DIR}/setup_core_isolation.sh status"
echo "  3. Enable the RF-safe 5 GHz Ch 36 soundcheck hotspot (choose a strong 8-63 char passphrase):"
echo "       sudo OBSIDIAN_PASS='<your-strong-passphrase>' ${DEPLOY_DIR}/setup_hotspot.sh"
echo "  4. Open on Android Chrome:"
echo "       http://obsidian-rack.local  (or http://10.77.0.1)"
echo "       -> Menu -> 'Add to Home screen'"
echo "============================================================"
