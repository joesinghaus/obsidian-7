#!/usr/bin/env bash
# Configure Zero-RF Wired Fallback networking on Raspberry Pi 5:
#   1. Dedicated wired Ethernet (`eth0`) static/shared fallback at 10.77.1.1/24
#      (plug an Android phone via USB-C->Ethernet adapter or Mac directly into eth0
#      with zero router needed -> open http://10.77.1.1 or http://obsidian-rack.local).
#   2. Ensures Avahi mDNS advertises `obsidian-rack.local` on all active links.
#
# Note: On Raspberry Pi 5, the USB-C port is normally dedicated to the 27W PSU;
# wired fallback during Show Mode (Wi-Fi OFF) is cleanest via the Pi 5's built-in
# Gigabit Ethernet port (`eth0`) + a CHF 15 USB-C-to-Ethernet adapter on your phone/Mac.

set -euo pipefail

if [[ $EUID -ne 0 ]]; then
  echo "Run with sudo: sudo $0" >&2
  exit 1
fi

CON_NAME="obsidian-wired"
echo "==> Configuring direct wired Ethernet fallback (${CON_NAME} -> 10.77.1.1)..."
nmcli connection delete "${CON_NAME}" 2>/dev/null || true

# Low autoconnect priority (5) so normal DHCP home/venue Ethernet still works first,
# while direct Pi-to-phone/Mac cable automatically serves DHCP at 10.77.1.1/24!
nmcli connection add \
  type ethernet \
  ifname eth0 \
  con-name "${CON_NAME}" \
  autoconnect yes \
  connection.autoconnect-priority 5 \
  ipv4.method shared \
  ipv4.addresses 10.77.1.1/24 \
  ipv6.method link-local

systemctl enable --now avahi-daemon

echo ""
echo "============================================================"
echo "  Zero-RF Wired Fallback Configured (eth0)"
echo "  Plug Android (via USB-C Ethernet adapter) or Mac directly:"
echo "  PWA URL: http://10.77.1.1  or  http://obsidian-rack.local"
echo "  Works 100% even while Show Mode (Radio Silence) is active!"
echo "============================================================"
