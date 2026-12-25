#!/usr/bin/env bash
# Toggle Power-Cut-Safe Read-Only Root (OverlayFS) on Raspberry Pi 5.
#
# When ENABLED before a gig:
#   - The SD card root filesystem is mounted read-only behind a RAM overlay.
#   - Yanking the rack power cord after a show can NEVER corrupt the OS or SD card.
# When DISABLED during rehearsal/updates:
#   - Changes to presets, setlists, and firmware updates persist to SD card normally.
#
# Usage:
#   sudo ./deploy/pi5/toggle_readonly.sh status
#   sudo ./deploy/pi5/toggle_readonly.sh enable   # then reboot
#   sudo ./deploy/pi5/toggle_readonly.sh disable  # then reboot

set -euo pipefail

ACTION="${1:-status}"

show_status() {
  if mount | grep -q ' on / type overlay'; then
    echo "Read-Only Gig Mode (OverlayFS): ENABLED (power-cut safe; writes stay in RAM)"
  else
    echo "Read-Only Gig Mode (OverlayFS): DISABLED (writable — safe for updates & saving setlists)"
  fi
}

case "${ACTION}" in
  status)
    show_status
    ;;
  enable)
    if [[ $EUID -ne 0 ]]; then
      echo "Run with sudo: sudo $0 enable" >&2
      exit 1
    fi
    sync
    raspi-config nonint enable_overlayfs
    raspi-config nonint enable_bootro || true
    echo "==> Read-Only Gig Mode ENABLED. Reboot now to activate:"
    echo "      sudo reboot"
    ;;
  disable)
    if [[ $EUID -ne 0 ]]; then
      echo "Run with sudo: sudo $0 disable" >&2
      exit 1
    fi
    raspi-config nonint disable_bootro || true
    raspi-config nonint disable_overlayfs
    echo "==> Read-Only Gig Mode DISABLED. Reboot now to return to writable mode:"
    echo "      sudo reboot"
    ;;
  *)
    echo "Usage: sudo $0 {status|enable|disable}" >&2
    exit 1
    ;;
esac
