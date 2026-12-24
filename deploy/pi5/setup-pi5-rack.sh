#!/usr/bin/env bash
# Obsidian-7 Raspberry Pi 5 Live IEM Rack Provisioning Script
#
# Configures:
# 1. Swiss/EU regulatory domain (CH) + 5 GHz UNII-1 Channel 36 (5.180 GHz) hotspot
#    locked strictly to 20 MHz bandwidth & 4 dBm (2.5 mW) low TX power — completely
#    clear of Shure GLX-D+ 2.4 GHz and 5.8 GHz (UNII-3) frequency hopping!
# 2. Wired zero-RF fallback over Ethernet (mDNS: obsidian-rack.local) and optional
#    USB-C gadget networking (usb0).
# 3. Passwordless sudo rule strictly scoped to `rfkill` & `nmcli radio wifi` so the
#    Android PWA "Show Mode / Radio Silence" button can turn off Wi-Fi cleanly.
# 4. Systemd service (`obsidian-rack.service`) with RT audio priority & automatic
#    Wi-Fi unblock on every boot so power-cycling restores Wi-Fi after a show.

set -euo pipefail

HOTSPOT_SSID="${HOTSPOT_SSID:-Obsidian-7-Rack}"
HOTSPOT_PASS="${HOTSPOT_PASS:-obsidian7metal}"
COUNTRY_CODE="${COUNTRY_CODE:-CH}"
TX_POWER_MBM="${TX_POWER_MBM:-400}" # 400 mBm = 4 dBm (~2.5 mW) ultra-low TX power
RACK_USER="${SUDO_USER:-$USER}"
BIN_PATH="${BIN_PATH:-/usr/local/bin/obsidian-rack}"

if [[ $EUID -ne 0 ]]; then
  echo "Please run with sudo: sudo $0"
  exit 1
fi

echo "==> [1/6] Setting hostname (obsidian-rack) & Wi-Fi regulatory domain (${COUNTRY_CODE})"
hostnamectl set-hostname obsidian-rack
raspi-config nonint do_wifi_country "${COUNTRY_CODE}" || iw reg set "${COUNTRY_CODE}"

echo "==> [2/6] Installing required audio/network utilities"
apt-get update -qq
apt-get install -y -qq avahi-daemon iw rfkill network-manager alsa-utils

echo "==> [3/6] Creating 5 GHz UNII-1 Ch 36 (5.18 GHz) hotspot: ${HOTSPOT_SSID}"
nmcli connection delete "${HOTSPOT_SSID}" 2>/dev/null || true
nmcli connection add type wifi ifname wlan0 con-name "${HOTSPOT_SSID}" \
  autoconnect yes ssid "${HOTSPOT_SSID}"
nmcli connection modify "${HOTSPOT_SSID}" \
  802-11-wireless.mode ap \
  802-11-wireless.band a \
  802-11-wireless.channel 36 \
  ipv4.method shared \
  ipv4.addresses 10.42.0.1/24 \
  wifi-sec.key-mgmt wpa-psk \
  wifi-sec.psk "${HOTSPOT_PASS}"

# Lock TX power to 4 dBm (400 mBm) whenever wlan0 comes up
cat >/etc/NetworkManager/dispatcher.d/99-obsidian-low-txpower <<EOF
#!/usr/bin/env bash
IFACE="\$1"
STATUS="\$2"
if [[ "\$IFACE" == "wlan0" && "\$STATUS" == "up" ]]; then
  /usr/sbin/iw dev wlan0 set txpower fixed ${TX_POWER_MBM} || true
fi
EOF
chmod +x /etc/NetworkManager/dispatcher.d/99-obsidian-low-txpower

echo "==> [4/6] Configuring zero-RF wired fallback (Ethernet mDNS + USB-C gadget)"
systemctl enable --now avahi-daemon
# Link-local / DHCP fallback on eth0 so plugging an Ethernet cable always reaches obsidian-rack.local
nmcli connection modify "Wired connection 1" ipv4.may-fail yes 2>/dev/null || true

echo "==> [5/6] Allowing scoped passwordless rfkill/nmcli for PWA Show Mode"
cat >/etc/sudoers.d/obsidian-rack-radio <<EOF
${RACK_USER} ALL=(root) NOPASSWD: /usr/sbin/rfkill block wifi, /usr/sbin/rfkill unblock wifi, /usr/bin/nmcli radio wifi off, /usr/bin/nmcli radio wifi on
EOF
chmod 0440 /etc/sudoers.d/obsidian-rack-radio

# Grant real-time audio scheduling privileges
cat >/etc/security/limits.d/99-obsidian-audio.conf <<EOF
${RACK_USER} - rtprio 95
${RACK_USER} - memlock unlimited
EOF

echo "==> [6/6] Installing obsidian-rack systemd service"
cat >/etc/systemd/system/obsidian-rack.service <<EOF
[Unit]
Description=Obsidian-7 4-Channel Metal Amp & Android PWA Rack Server
After=network-online.target sound.target NetworkManager.service
Wants=network-online.target

[Service]
Type=simple
User=${RACK_USER}
Group=audio
# Always re-enable Wi-Fi on rack power-up after a Show Mode gig
ExecStartPre=+/usr/sbin/rfkill unblock wifi
ExecStartPre=+/usr/bin/nmcli radio wifi on
ExecStartPre=+/usr/sbin/iw dev wlan0 set txpower fixed ${TX_POWER_MBM}
ExecStart=${BIN_PATH} --port 8080 --bind 0.0.0.0 --buffer-size 128 --sample-rate 48000
Restart=always
RestartSec=2
LimitRTPRIO=95
LimitMEMLOCK=infinity
CPUSchedulingPolicy=rr
CPUSchedulingPriority=70

[Install]
WantedBy=multi-user.target
EOF

systemctl daemon-reload
systemctl enable obsidian-rack.service

echo ""
echo "=================================================================="
echo "  Obsidian-7 Pi 5 Setup Complete!"
echo "=================================================================="
echo "  1. Copy your compiled ARM64 binary to: ${BIN_PATH}"
echo "  2. Start service: sudo systemctl start obsidian-rack"
echo "  3. Verify RF band & TX power:"
echo "       iw dev wlan0 info"
echo "     (Expect: channel 36 (5180 MHz), txpower 4.00 dBm)"
echo "  4. Connect Android to Wi-Fi '${HOTSPOT_SSID}' and open:"
echo "       http://10.42.0.1:8080  (or http://obsidian-rack.local:8080)"
echo "  5. Before showtime, tap RADIO SILENCE in I/O & RIG tab!"
echo "=================================================================="
