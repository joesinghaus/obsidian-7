#!/usr/bin/env bash
# Configure Raspberry Pi 5 dedicated soundcheck Wi-Fi hotspot strictly on
# 5 GHz UNII-1 Channel 36 (5.18 GHz) at low TX power (4 dBm) to avoid ANY
# RF interference with Shure GLX-D+ dual-band (2.4 GHz & 5.8 GHz) guitar wireless.
#
# Also leaves wired Ethernet (`eth0`) untouched as a zero-RF fallback
# reachable at `http://obsidian-rack.local`.

set -euo pipefail

SSID="${OBSIDIAN_SSID:-Obsidian7-Rack}"
PASS="${OBSIDIAN_PASS:-}"
COUNTRY="${OBSIDIAN_COUNTRY:-CH}"
CON_NAME="obsidian-ap"

if [[ $EUID -ne 0 ]]; then
  echo "Run with sudo: sudo OBSIDIAN_PASS='<8-63 char passphrase>' $0" >&2
  exit 1
fi

if [[ -z "${PASS}" ]]; then
  echo "ERROR: OBSIDIAN_PASS is required (no default passphrase is set for security)." >&2
  echo "Usage: sudo OBSIDIAN_PASS='<8-63 char passphrase>' $0" >&2
  exit 1
fi

if (( ${#PASS} < 8 || ${#PASS} > 63 )); then
  echo "ERROR: OBSIDIAN_PASS must be between 8 and 63 characters (WPA2-PSK requirement)." >&2
  exit 1
fi

echo "==> Setting Wi-Fi regulatory domain to ${COUNTRY}..."
raspi-config nonint do_wifi_country "${COUNTRY}" 2>/dev/null || iw reg set "${COUNTRY}" || true

echo "==> Creating NetworkManager 5 GHz UNII-1 Ch 36 hotspot (${SSID})..."
nmcli connection delete "${CON_NAME}" 2>/dev/null || true

nmcli connection add \
  type wifi \
  ifname wlan0 \
  con-name "${CON_NAME}" \
  autoconnect yes \
  ssid "${SSID}"

# Strict 5 GHz band ('a') + Channel 36 (5180 MHz, UNII-1 — far from 2.4 & 5.8 GHz GLX-D+)
nmcli connection modify "${CON_NAME}" \
  802-11-wireless.mode ap \
  802-11-wireless.band a \
  802-11-wireless.channel 36 \
  ipv4.method shared \
  ipv4.addresses 10.77.0.1/24 \
  ipv6.method ignore \
  wifi-sec.key-mgmt wpa-psk \
  wifi-sec.psk "${PASS}"

nmcli connection up "${CON_NAME}"

# Clamp TX power to 4 dBm (~2.5 mW, ~5 m stage-side range, minimal RF floor)
iw dev wlan0 set txpower fixed 400 2>/dev/null || true

# Persist 4 dBm TX power clamp on every boot via NetworkManager dispatcher
cat >/etc/NetworkManager/dispatcher.d/90-obsidian-txpower <<'EOF'
#!/usr/bin/env bash
IFACE="$1"
ACTION="$2"
if [[ "$IFACE" == "wlan0" && "$ACTION" == "up" ]]; then
  /usr/sbin/iw dev wlan0 set txpower fixed 400 2>/dev/null || /sbin/iw dev wlan0 set txpower fixed 400 2>/dev/null || true
fi
EOF
chmod 0755 /etc/NetworkManager/dispatcher.d/90-obsidian-txpower

echo ""
echo "============================================================"
echo "  Obsidian-7 RF-Safe Hotspot Active"
echo "  SSID:    ${SSID}"
echo "  Pass:    <configured via OBSIDIAN_PASS>"
echo "  Channel: 5 GHz UNII-1 Ch 36 (5.18 GHz) @ 4 dBm"
echo "  PWA URL: http://10.77.0.1  or  http://obsidian-rack.local"
echo "============================================================"
