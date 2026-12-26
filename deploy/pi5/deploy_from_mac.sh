#!/usr/bin/env bash
# One-command build & update script: run from your Mac to sync the latest
# Obsidian-7 code onto the Raspberry Pi 5, rebuild natively, and restart audio.
#
# Usage:
#   ./deploy/pi5/deploy_from_mac.sh                     # defaults to pi@obsidian-rack.local (or $OBSIDIAN_PI_HOST)
#   ./deploy/pi5/deploy_from_mac.sh pi@10.77.0.1        # over hotspot or wired IP

set -euo pipefail

TARGET="${1:-${OBSIDIAN_PI_HOST:-pi@obsidian-rack.local}}"
REPO_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
REMOTE_DIR="~/obsidian-7"

echo "==> Checking target Pi (${TARGET})..."
if ssh -o ConnectTimeout=5 "${TARGET}" "mount | grep -q ' on / type overlay'"; then
  echo "ERROR: Root filesystem is currently in Read-Only Gig Mode (OverlayFS)." >&2
  echo "Disable it first on the Pi, reboot, then re-run this script:" >&2
  echo "  ssh ${TARGET} 'sudo ~/obsidian-7/deploy/pi5/toggle_readonly.sh disable && sudo reboot'" >&2
  exit 1
fi

echo "==> Syncing Obsidian-7 source to ${TARGET}:${REMOTE_DIR}..."
rsync -az --delete \
  --exclude '/target' \
  --exclude '/.git' \
  --exclude '*.wav' \
  "${REPO_DIR}/" "${TARGET}:${REMOTE_DIR}/"

echo "==> Building release obsidian-rack on Pi 5 & restarting service..."
ssh "${TARGET}" 'bash -s' <<'EOF'
set -euo pipefail
export PATH="$HOME/.cargo/bin:$PATH"
cd ~/obsidian-7
chmod +x deploy/pi5/*.sh
RUSTFLAGS="-C target-cpu=native" cargo build --release --no-default-features --features rack --bin obsidian-rack
sudo install -m 0755 target/release/obsidian-rack /usr/local/bin/obsidian-rack
sudo systemctl restart obsidian-rack.service
sleep 1
systemctl is-active --quiet obsidian-rack.service && echo "==> obsidian-rack.service is ACTIVE"
journalctl -u obsidian-rack.service -n 16 --no-pager
EOF
