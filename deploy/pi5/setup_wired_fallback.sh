#!/usr/bin/env bash
# Configure Zero-RF Wired Fallback networking on Raspberry Pi 5 (`eth0`):
#   1. Tries normal router/venue DHCP first (`obsidian-wired-dhcp`, priority 10,
#      5-second timeout) so plugging into your home router works automatically for
#      updates, SSH, and LAN access.
#   2. If no router answers within 5 seconds (e.g. an Android phone/tablet or Mac
#      plugged directly into the Pi's Ethernet port via a USB-C Ethernet hub with
#      zero router in between), automatically activates `obsidian-wired`
#      (`ipv4.method shared`, priority 5) and serves DHCP on `10.77.1.1/24`.
#   3. Ensures `dnsmasq-base` (required by NetworkManager `ipv4.method shared`)
#      and `avahi-daemon` (`obsidian-rack.local`) are installed and active.
#
# Usage:
#   sudo ./deploy/pi5/setup_wired_fallback.sh         # configure & activate
#   ./deploy/pi5/setup_wired_fallback.sh status       # inspect eth0 profiles & lease state

set -euo pipefail

CON_NAME="obsidian-wired"
DHCP_CON="obsidian-wired-dhcp"
CMD="${1:-enable}"

if [[ "${CMD}" == "status" ]]; then
  echo "=== NetworkManager eth0 profiles ==="
  nmcli -f NAME,TYPE,DEVICE,AUTOCONNECT,AUTOCONNECT-PRIORITY connection show | grep -E 'NAME|ethernet' || true
  echo ""
  echo "=== eth0 IPv4 address ==="
  ip -4 addr show dev eth0 || true
  echo ""
  echo "=== dnsmasq-base ==="
  if command -v dnsmasq >/dev/null 2>&1 || dpkg -s dnsmasq-base >/dev/null 2>&1; then
    echo "installed"
  else
    echo "MISSING (run: sudo apt-get install -y dnsmasq-base)"
  fi
  exit 0
fi

if [[ "${CMD}" != "enable" ]]; then
  echo "Usage: $0 [enable|status]" >&2
  exit 1
fi

if [[ $EUID -ne 0 ]]; then
  echo "Run with sudo: sudo $0" >&2
  exit 1
fi

if ! command -v dnsmasq >/dev/null 2>&1 && ! dpkg -s dnsmasq-base >/dev/null 2>&1; then
  echo "==> Installing dnsmasq-base (required for direct phone/tablet DHCP on eth0)..."
  apt-get update
  apt-get install -y --no-install-recommends dnsmasq-base
fi

echo "==> Configuring router-first DHCP + direct zero-RF wired fallback (10.77.1.1)..."
nmcli connection delete "${CON_NAME}" 2>/dev/null || true
nmcli connection delete "${DHCP_CON}" 2>/dev/null || true

# Demote any pre-existing default Raspberry Pi OS Ethernet profile (typically
# "Wired connection 1" at priority 0) so it never intercepts our 5s DHCP -> shared fallback.
while IFS=: read -r existing_name existing_type; do
  if [[ "${existing_type}" == "802-3-ethernet" && "${existing_name}" != "${DHCP_CON}" && "${existing_name}" != "${CON_NAME}" ]]; then
    echo "==> Disabling autoconnect on legacy Ethernet profile: ${existing_name}"
    nmcli connection modify "${existing_name}" connection.autoconnect no 2>/dev/null || true
  fi
done < <(nmcli -t -f NAME,TYPE connection show)

# Priority 10: try normal router/venue DHCP first (5s timeout, single attempt).
# Plugging into a home router gives internet & LAN access immediately.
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

# Priority 5: automatically kicks in after the 5s DHCP timeout when plugged directly
# into an Android phone/tablet or Mac (no router), serving DHCP on 10.77.1.1/24.
nmcli connection add \
  type ethernet \
  ifname eth0 \
  con-name "${CON_NAME}" \
  autoconnect yes \
  connection.autoconnect-priority 5 \
  connection.autoconnect-retries 0 \
  ipv4.method shared \
  ipv4.addresses 10.77.1.1/24 \
  ipv6.method link-local

systemctl enable --now avahi-daemon

echo ""
echo "============================================================"
echo "  Zero-RF Wired Fallback Configured (eth0)"
echo "============================================================"
echo "  • Plugged into home router -> gets normal router IP (DHCP)"
echo "  • Plugged directly into Android phone/tablet (USB-C Ethernet"
echo "    hub) or Mac (no router)  -> Pi serves DHCP in ~5s at 10.77.1.1"
echo ""
echo "  PWA URL: https://obsidian-rack.local  or  https://10.77.1.1"
echo "           (or http:// if HTTPS is not enabled)"
echo "  Works 100% even while Show Mode (Radio Silence) is active!"
echo "============================================================"
