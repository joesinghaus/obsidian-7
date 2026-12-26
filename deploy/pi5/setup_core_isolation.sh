#!/usr/bin/env bash
# Isolate CPU Core 3 exclusively for Obsidian-7 real-time audio threads on Raspberry Pi 5.
#
# Configures kernel boot parameters:
#   isolcpus=3 nohz_full=3 rcu_nocbs=3 irqaffinity=0-2 usbcore.autosuspend=-1
# so Linux scheduling, kernel timers, RCU callbacks, and hardware IRQs stay on Cores 0-2,
# USB audio/MIDI interfaces never autosuspend during quiet breaks, and Core 3 stays
# dedicated to obsidian-rack's SCHED_FIFO audio threads (`--audio-core 3`).
#
# Usage:
#   sudo ./deploy/pi5/setup_core_isolation.sh enable
#   sudo ./deploy/pi5/setup_core_isolation.sh disable
#   ./deploy/pi5/setup_core_isolation.sh status

set -euo pipefail

ACTION="${1:-status}"
ISOL_FLAGS="isolcpus=3 nohz_full=3 rcu_nocbs=3 irqaffinity=0-2 usbcore.autosuspend=-1"

find_cmdline() {
  if [[ -f /boot/firmware/cmdline.txt ]]; then
    echo "/boot/firmware/cmdline.txt"
  elif [[ -f /boot/cmdline.txt ]]; then
    echo "/boot/cmdline.txt"
  else
    echo ""
  fi
}

case "${ACTION}" in
  status)
    ISOL="$(cat /sys/devices/system/cpu/isolated 2>/dev/null || echo 'none')"
    echo "Active isolated CPUs (/sys/devices/system/cpu/isolated): ${ISOL:-none}"
    echo "Running kernel cmdline:"
    grep -oE '(isolcpus|nohz_full|rcu_nocbs|irqaffinity|usbcore\.autosuspend)=[^ ]+' /proc/cmdline 2>/dev/null || echo "  (none)"
    CMDLINE="$(find_cmdline)"
    if [[ -n "${CMDLINE}" ]]; then
      echo "Boot file (${CMDLINE}):"
      grep -oE '(isolcpus|nohz_full|rcu_nocbs|irqaffinity|usbcore\.autosuspend)=[^ ]+' "${CMDLINE}" 2>/dev/null || echo "  (none)"
    fi
    ;;

  enable)
    if [[ $EUID -ne 0 ]]; then
      echo "Run with sudo: sudo $0 enable" >&2
      exit 1
    fi
    CPUS="$(nproc 2>/dev/null || echo 1)"
    if (( CPUS < 4 )); then
      echo "ERROR: Expected at least 4 CPU cores to isolate Core 3 (found ${CPUS})." >&2
      exit 1
    fi
    CMDLINE="$(find_cmdline)"
    if [[ -z "${CMDLINE}" ]]; then
      echo "ERROR: Could not locate /boot/firmware/cmdline.txt or /boot/cmdline.txt." >&2
      exit 1
    fi
    if [[ ! -f "${CMDLINE}.obsidian-bak" ]]; then
      cp "${CMDLINE}" "${CMDLINE}.obsidian-bak"
      echo "==> Backed up original cmdline to ${CMDLINE}.obsidian-bak"
    fi

    # Strip any older copies of these flags first so the operation is strictly idempotent
    CURRENT="$(tr '\n' ' ' < "${CMDLINE}" | sed -E 's/(isolcpus|nohz_full|rcu_nocbs|irqaffinity|usbcore\.autosuspend)=[^ ]+//g' | xargs)"
    echo "${CURRENT} ${ISOL_FLAGS}" > "${CMDLINE}"
    echo "==> Enabled Core 3 audio isolation in ${CMDLINE}:"
    echo "    ${ISOL_FLAGS}"
    echo "==> Reboot required to activate: sudo reboot"
    ;;

  disable)
    if [[ $EUID -ne 0 ]]; then
      echo "Run with sudo: sudo $0 disable" >&2
      exit 1
    fi
    CMDLINE="$(find_cmdline)"
    if [[ -z "${CMDLINE}" ]]; then
      echo "ERROR: Could not locate /boot/firmware/cmdline.txt or /boot/cmdline.txt." >&2
      exit 1
    fi
    CURRENT="$(tr '\n' ' ' < "${CMDLINE}" | sed -E 's/(isolcpus|nohz_full|rcu_nocbs|irqaffinity|usbcore\.autosuspend)=[^ ]+//g' | xargs)"
    echo "${CURRENT}" > "${CMDLINE}"
    echo "==> Removed Core 3 isolation flags from ${CMDLINE}."
    echo "==> Reboot required to return all 4 cores to the general scheduler: sudo reboot"
    ;;

  *)
    echo "Usage: $0 {enable|disable|status}" >&2
    exit 1
    ;;
esac
