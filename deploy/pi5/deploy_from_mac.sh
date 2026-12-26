#!/usr/bin/env bash
# One-command build & deploy script from macOS to Raspberry Pi 5.
#
# Default mode (--orb): cross-builds the Pi 5 aarch64 binary natively inside
# OrbStack/Docker (Debian Bookworm, Cortex-A76) and ships ONLY the ~8.5 MB
# binary + deploy scripts to the Pi (zero Pi RAM/swap pressure, zero SD wear).
#
# Usage:
#   ./deploy/pi5/deploy_from_mac.sh                         # build in OrbStack & deploy to pi@obsidian-rack.local
#   ./deploy/pi5/deploy_from_mac.sh pi@10.77.0.1            # deploy over hotspot or wired IP
#   ./deploy/pi5/deploy_from_mac.sh --build-only            # build Pi 5 binary in OrbStack without deploying
#   ./deploy/pi5/deploy_from_mac.sh --build-on-pi pi@...    # fallback: rsync source & compile directly on Pi

set -euo pipefail

MODE="orb"
BUILD_ONLY=0
TARGET=""

while [[ $# -gt 0 ]]; do
  case "$1" in
    --orb)
      MODE="orb"
      shift
      ;;
    --build-on-pi)
      MODE="pi"
      shift
      ;;
    --build-only)
      MODE="orb"
      BUILD_ONLY=1
      shift
      ;;
    -h|--help)
      sed -n '2,13p' "$0" | sed 's/^# \{0,1\}//'
      exit 0
      ;;
    *)
      TARGET="$1"
      shift
      ;;
  esac
done

TARGET="${TARGET:-${OBSIDIAN_PI_HOST:-pi@obsidian-rack.local}}"
REPO_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
DEPLOY_DIR="${REPO_DIR}/deploy/pi5"
REMOTE_DIR="~/obsidian-7"
BUILDER_IMAGE="obsidian-7-pi5-builder:bookworm"
PI_TARGET_DIR="${REPO_DIR}/target/pi5-aarch64"
PI_BIN="${PI_TARGET_DIR}/release/obsidian-rack"

check_pi_writable() {
  echo "==> Checking target Pi (${TARGET})..."
  if ssh -o ConnectTimeout=5 "${TARGET}" "mount | grep -q ' on / type overlay'"; then
    echo "ERROR: Root filesystem is currently in Read-Only Gig Mode (OverlayFS)." >&2
    echo "Disable it first on the Pi, reboot, then re-run this script:" >&2
    echo "  ssh ${TARGET} 'sudo ~/obsidian-7/deploy/pi5/toggle_readonly.sh disable && sudo reboot'" >&2
    exit 1
  fi
}

if [[ "${MODE}" == "orb" ]]; then
  if ! command -v docker >/dev/null 2>&1; then
    echo "ERROR: 'docker' CLI not found (install/start OrbStack, or pass --build-on-pi)." >&2
    exit 1
  fi

  if (( BUILD_ONLY == 0 )); then
    check_pi_writable
  fi

  echo "==> Ensuring Pi 5 Debian Bookworm builder image (${BUILDER_IMAGE})..."
  docker build --platform linux/arm64 -t "${BUILDER_IMAGE}" -f "${DEPLOY_DIR}/Dockerfile.builder" "${DEPLOY_DIR}"

  echo "==> Building obsidian-rack for Pi 5 (aarch64 cortex-a76, Debian Bookworm glibc)..."
  mkdir -p "${PI_TARGET_DIR}"
  docker run --rm --platform linux/arm64 \
    -v "${REPO_DIR}:/work" \
    -v "obsidian7-pi5-cargo-cache:/usr/local/cargo/registry" \
    -v "obsidian7-pi5-cargo-git:/usr/local/cargo/git" \
    -e "CARGO_TARGET_DIR=/work/target/pi5-aarch64" \
    -e "RUSTFLAGS=-C target-cpu=cortex-a76" \
    "${BUILDER_IMAGE}" \
    cargo build --release --no-default-features --features rack --bin obsidian-rack

  ls -lh "${PI_BIN}"
  if (( BUILD_ONLY == 1 )); then
    echo "==> Build complete (--build-only): ${PI_BIN}"
    exit 0
  fi

  echo "==> Shipping binary & deploy scripts to ${TARGET}..."
  ssh "${TARGET}" "mkdir -p ${REMOTE_DIR}/deploy/pi5"
  rsync -az "${DEPLOY_DIR}/" "${TARGET}:${REMOTE_DIR}/deploy/pi5/"
  scp -q "${PI_BIN}" "${TARGET}:/tmp/obsidian-rack.new"

  echo "==> Installing binary & restarting obsidian-rack.service..."
  ssh "${TARGET}" 'bash -s' <<'EOF'
set -euo pipefail
chmod +x ~/obsidian-7/deploy/pi5/*.sh
sudo install -m 0755 /tmp/obsidian-rack.new /usr/local/bin/obsidian-rack
rm -f /tmp/obsidian-rack.new
sudo systemctl restart obsidian-rack.service
sleep 1
systemctl is-active --quiet obsidian-rack.service && echo "==> obsidian-rack.service is ACTIVE"
journalctl -u obsidian-rack.service -n 16 --no-pager
EOF
else
  check_pi_writable

  echo "==> Syncing Obsidian-7 source to ${TARGET}:${REMOTE_DIR}..."
  rsync -az --delete \
    --exclude '/target' \
    --exclude '/.git' \
    --exclude '*.wav' \
    "${REPO_DIR}/" "${TARGET}:${REMOTE_DIR}/"

  echo "==> Building release obsidian-rack on Pi 5 (-j 2, swap-safe) & restarting service..."
  ssh "${TARGET}" 'bash -s' <<'EOF'
set -euo pipefail
export PATH="$HOME/.cargo/bin:$PATH"
cd ~/obsidian-7
chmod +x deploy/pi5/*.sh
RUSTFLAGS="-C target-cpu=native" cargo build --release -j 2 --no-default-features --features rack --bin obsidian-rack
sudo install -m 0755 target/release/obsidian-rack /usr/local/bin/obsidian-rack
sudo systemctl restart obsidian-rack.service
sleep 1
systemctl is-active --quiet obsidian-rack.service && echo "==> obsidian-rack.service is ACTIVE"
journalctl -u obsidian-rack.service -n 16 --no-pager
EOF
fi
