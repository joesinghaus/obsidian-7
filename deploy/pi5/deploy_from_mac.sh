#!/usr/bin/env bash
# One-command build & deploy script from macOS to Raspberry Pi 5.
#
# Default mode (--orb): cross-builds the Pi 5 aarch64 binary natively inside
# OrbStack/Docker (Debian Bookworm, Cortex-A76) and ships ONLY the ~8.5 MB
# binary + deploy scripts to the Pi (zero Pi RAM/swap pressure, zero SD wear).
#
# Usage:
#   ./deploy/pi5/deploy_from_mac.sh                            # build in OrbStack & deploy to pi@obsidian-rack.local
#   ./deploy/pi5/deploy_from_mac.sh pi@10.77.0.1               # deploy over hotspot or wired IP
#   ./deploy/pi5/deploy_from_mac.sh --update-service pi@...    # also update /etc/systemd/system/obsidian-rack.service
#   ./deploy/pi5/deploy_from_mac.sh --build-only               # build Pi 5 binary in OrbStack without deploying
#   ./deploy/pi5/deploy_from_mac.sh --build-on-pi pi@...       # fallback: rsync source & compile directly on Pi

set -euo pipefail

MODE="orb"
BUILD_ONLY=0
UPDATE_SERVICE=0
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
    --update-service)
      UPDATE_SERVICE=1
      shift
      ;;
    -h|--help)
      sed -n '2,14p' "$0" | sed 's/^# \{0,1\}//'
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

install_and_restart_remote() {
  local remote_bin_path="$1"
  echo "==> Installing binary & restarting obsidian-rack.service..."
  ssh "${TARGET}" "REMOTE_BIN='${remote_bin_path}' UPDATE_SERVICE='${UPDATE_SERVICE}' bash -s" <<'EOF'
set -euo pipefail
REMOTE_BIN="${REMOTE_BIN/#\~/$HOME}"
chmod +x ~/obsidian-7/deploy/pi5/*.sh
sudo install -m 0755 "${REMOTE_BIN}" /usr/local/bin/obsidian-rack
if [[ -f ~/obsidian-7/deploy/pi5/obsidian-rfkill.sudoers ]]; then
  if ! sudo cmp -s ~/obsidian-7/deploy/pi5/obsidian-rfkill.sudoers /etc/sudoers.d/obsidian-rfkill 2>/dev/null; then
    echo "==> Updating /etc/sudoers.d/obsidian-rfkill (Show Mode + Safe Shutdown permissions)..."
    sudo install -m 0440 ~/obsidian-7/deploy/pi5/obsidian-rfkill.sudoers /etc/sudoers.d/obsidian-rfkill
    sudo visudo -cf /etc/sudoers.d/obsidian-rfkill
  fi
fi
if [[ "${REMOTE_BIN}" == /tmp/* ]]; then
  rm -f "${REMOTE_BIN}"
fi

RENDERED_SVC="$(mktemp)"
trap 'rm -f "${RENDERED_SVC}"' EXIT
sed "s/OBSIDIAN_USER/${USER}/g" ~/obsidian-7/deploy/pi5/obsidian-rack.service > "${RENDERED_SVC}"

if [[ "${UPDATE_SERVICE}" == "1" ]]; then
  echo "==> Updating /etc/systemd/system/obsidian-rack.service & reloading systemd..."
  sudo install -m 0644 "${RENDERED_SVC}" /etc/systemd/system/obsidian-rack.service
  sudo systemctl daemon-reload
elif [[ -f /etc/systemd/system/obsidian-rack.service ]] && ! diff -q "${RENDERED_SVC}" /etc/systemd/system/obsidian-rack.service >/dev/null 2>&1; then
  echo ""
  echo "NOTE: /etc/systemd/system/obsidian-rack.service differs from repo's deploy/pi5/obsidian-rack.service:"
  diff -u /etc/systemd/system/obsidian-rack.service "${RENDERED_SVC}" || true
  echo "      (Preserved your installed unit file. Re-run with --update-service to overwrite it.)"
  echo ""
fi

sudo systemctl restart obsidian-rack.service
sleep 1
systemctl is-active --quiet obsidian-rack.service && echo "==> obsidian-rack.service is ACTIVE"
journalctl -u obsidian-rack.service -n 16 --no-pager
EOF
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

  install_and_restart_remote "/tmp/obsidian-rack.new"
else
  check_pi_writable

  echo "==> Syncing Obsidian-7 source to ${TARGET}:${REMOTE_DIR}..."
  rsync -az --delete \
    --exclude '/target' \
    --exclude '/.git' \
    --exclude '/eval' \
    --exclude '/renders' \
    --exclude '/test_samples' \
    --exclude '/certs' \
    --exclude '/backups' \
    --exclude '*.wav' \
    "${REPO_DIR}/" "${TARGET}:${REMOTE_DIR}/"

  echo "==> Building release obsidian-rack on Pi 5 (-j 2, swap-safe)..."
  ssh "${TARGET}" 'bash -s' <<'EOF'
set -euo pipefail
export PATH="$HOME/.cargo/bin:$PATH"
cd ~/obsidian-7
RUSTFLAGS="-C target-cpu=native" cargo build --release -j 2 --no-default-features --features rack --bin obsidian-rack
EOF

  install_and_restart_remote "~/obsidian-7/target/release/obsidian-rack"
fi
