#!/usr/bin/env bash
# Backup, restore, and push Obsidian-7 Pi 5 runtime data (/var/lib/obsidian-7):
# presets, setlists, midi_map.json, last_state.json, and custom .wav cabinet IRs.
#
# Usage:
#   ./deploy/pi5/sync_data.sh backup [pi@host] [local_dir]
#   ./deploy/pi5/sync_data.sh restore [pi@host] [local_dir]
#   ./deploy/pi5/sync_data.sh push-irs [pi@host] <file.wav | folder-of-wavs>...
#
# Defaults:
#   pi@host   = ${OBSIDIAN_PI_HOST:-pi@obsidian-rack.local}
#   local_dir = ./backups/pi5-config  (git-ignored)

set -euo pipefail

REPO_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
DEFAULT_HOST="${OBSIDIAN_PI_HOST:-pi@obsidian-rack.local}"
DEFAULT_LOCAL_DIR="${REPO_DIR}/backups/pi5-config"
REMOTE_DATA_DIR="/var/lib/obsidian-7"

ACTION="${1:-help}"
shift || true

check_pi_writable() {
  local target="$1"
  if ssh -o ConnectTimeout=5 "${target}" "mount | grep -q ' on / type overlay'"; then
    echo "ERROR: Root filesystem on ${target} is in Read-Only Gig Mode (OverlayFS)." >&2
    echo "Disable it first, reboot, then retry:" >&2
    echo "  ssh ${target} 'sudo ~/obsidian-7/deploy/pi5/toggle_readonly.sh disable && sudo reboot'" >&2
    exit 1
  fi
}

case "${ACTION}" in
  backup)
    TARGET="${1:-${DEFAULT_HOST}}"
    LOCAL_DIR="${2:-${DEFAULT_LOCAL_DIR}}"
    mkdir -p "${LOCAL_DIR}"
    echo "==> Backing up ${TARGET}:${REMOTE_DATA_DIR}/ -> ${LOCAL_DIR}/ ..."
    rsync -avz --delete "${TARGET}:${REMOTE_DATA_DIR}/" "${LOCAL_DIR}/"
    echo "==> Backup complete:"
    ls -la "${LOCAL_DIR}"
    ;;

  restore)
    TARGET="${1:-${DEFAULT_HOST}}"
    LOCAL_DIR="${2:-${DEFAULT_LOCAL_DIR}}"
    if [[ ! -d "${LOCAL_DIR}" ]]; then
      echo "ERROR: Local backup directory not found: ${LOCAL_DIR}" >&2
      exit 1
    fi
    check_pi_writable "${TARGET}"
    echo "==> Restoring ${LOCAL_DIR}/ -> ${TARGET}:${REMOTE_DATA_DIR}/ ..."
    ssh "${TARGET}" "sudo mkdir -p ${REMOTE_DATA_DIR} && sudo chown -R \${USER}:audio ${REMOTE_DATA_DIR}"
    rsync -avz "${LOCAL_DIR}/" "${TARGET}:${REMOTE_DATA_DIR}/"
    ssh "${TARGET}" "sudo chown -R \${USER}:audio ${REMOTE_DATA_DIR} && sudo chmod 0775 ${REMOTE_DATA_DIR} && sudo systemctl restart obsidian-rack.service"
    echo "==> Restored and restarted obsidian-rack.service."
    ;;

  push-irs)
    if [[ $# -lt 1 ]]; then
      echo "Usage: $0 push-irs [pi@host] <file.wav | folder-of-wavs>..." >&2
      exit 1
    fi
    if [[ "$1" == *@* ]]; then
      TARGET="$1"
      shift
    else
      TARGET="${DEFAULT_HOST}"
    fi
    if [[ $# -lt 1 ]]; then
      echo "ERROR: Provide at least one .wav file or directory of .wav files." >&2
      exit 1
    fi
    check_pi_writable "${TARGET}"
    ssh "${TARGET}" "sudo mkdir -p ${REMOTE_DATA_DIR}/irs && sudo chown -R \${USER}:audio ${REMOTE_DATA_DIR}/irs"
    for src in "$@"; do
      if [[ -d "${src}" ]]; then
        echo "==> Syncing .wav IRs from ${src}/ -> ${TARGET}:${REMOTE_DATA_DIR}/irs/ ..."
        rsync -avz --include='*.wav' --include='*.WAV' --exclude='*' "${src%/}/" "${TARGET}:${REMOTE_DATA_DIR}/irs/"
      elif [[ -f "${src}" ]]; then
        echo "==> Copying ${src} -> ${TARGET}:${REMOTE_DATA_DIR}/irs/ ..."
        rsync -avz "${src}" "${TARGET}:${REMOTE_DATA_DIR}/irs/"
      else
        echo "WARNING: Skipping missing path: ${src}" >&2
      fi
    done
    ssh "${TARGET}" "sudo chown -R \${USER}:audio ${REMOTE_DATA_DIR}/irs"
    echo "==> Done. Custom IRs are stored in ${REMOTE_DATA_DIR}/irs/ on ${TARGET}."
    ;;

  -h|--help|help|*)
    sed -n '2,13p' "$0" | sed 's/^# \{0,1\}//'
    ;;
esac
