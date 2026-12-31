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
DHCP_CON="obsidian-wired-dhcp"
echo "==> Configuring router-first DHCP + direct zero-RF wired fallback (10.77.1.1)..."
nmcli connection delete "${CON_NAME}" 2>/dev/null || true
nmcli connection delete "${DHCP_CON}" 2>/dev/null || true

# Higher autoconnect-priority (10) tries normal router/venue DHCP first (5s timeout),
# so plugging into your home router gives internet & LAN access automatically.
nmcli connection add \
  type ethernet \
  ifname eth0 \
  con-name "${DHCP_CON}" \
  autoconnect yes \
  connection.autoconnect-priority 10 \
  connection.autoconnect-retries 1 \
  ipv4.method auto \
  ipv4.dhcp-timeout 5 \
  ipv4.may-fail no \
  ipv6.method ignore

# Lower autoconnect-priority (-10) automatically kicks in when plugged directly into
# a phone/Mac with no router, serving DHCP on 10.77.1.1/24 for zero-RF stage control.
nmcli connection add \
  type ethernet \
  ifname eth0 \
  con-name "${CON_NAME}" \
  autoconnect yes \
  connection.autoconnect-priority -10 \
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
