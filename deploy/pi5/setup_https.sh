#!/usr/bin/env bash
# Configure local HTTPS on Raspberry Pi 5 using Caddy + a mkcert leaf certificate.
#
# Keeps `obsidian-rack` bound to 127.0.0.1:8080 (via a non-destructive systemd
# drop-in that preserves your existing audio flags) and runs Caddy on :443/:80
# with `auto_https off` & `persist_config off` for offline / Read-Only Gig Mode.
#
# Usage:
#   sudo ./deploy/pi5/setup_https.sh enable /path/to/cert.pem /path/to/key.pem
#   sudo ./deploy/pi5/setup_https.sh disable
#   ./deploy/pi5/setup_https.sh status

set -euo pipefail

DEPLOY_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
TLS_DIR="/etc/obsidian-7/tls"
CERT_DEST="${TLS_DIR}/cert.pem"
KEY_DEST="${TLS_DIR}/key.pem"
CADDYFILE="/etc/caddy/Caddyfile"
DROPIN_DIR="/etc/systemd/system/obsidian-rack.service.d"
DROPIN_FILE="${DROPIN_DIR}/10-caddy-https.conf"
BASE_UNIT="/etc/systemd/system/obsidian-rack.service"

CMD="${1:-status}"

require_root() {
  if [[ $EUID -ne 0 ]]; then
    echo "Run with sudo: sudo $0 $*" >&2
    exit 1
  fi
}

check_writable() {
  if mount | grep -q ' on / type overlay'; then
    echo "ERROR: Root filesystem is in Read-Only Gig Mode (OverlayFS)." >&2
    echo "Disable it and reboot first: sudo ~/obsidian-7/deploy/pi5/toggle_readonly.sh disable && sudo reboot" >&2
    exit 1
  fi
}

case "${CMD}" in
  enable)
    require_root "$@"
    check_writable

    SRC_CERT="${2:-}"
    SRC_KEY="${3:-}"
    if [[ -z "${SRC_CERT}" || -z "${SRC_KEY}" || ! -f "${SRC_CERT}" || ! -f "${SRC_KEY}" ]]; then
      echo "Usage: sudo $0 enable /path/to/obsidian-rack-cert.pem /path/to/obsidian-rack-key.pem" >&2
      exit 1
    fi

    if ! command -v caddy >/dev/null 2>&1; then
      echo "==> Installing Caddy reverse proxy..."
      apt-get update
      apt-get install -y --no-install-recommends caddy
    fi

    echo "==> Installing TLS leaf certificate into ${TLS_DIR}..."
    mkdir -p "${TLS_DIR}"
    chown root:caddy "${TLS_DIR}"
    chmod 0750 "${TLS_DIR}"
    install -m 0644 -o root -g caddy "${SRC_CERT}" "${CERT_DEST}"
    install -m 0640 -o root -g caddy "${SRC_KEY}" "${KEY_DEST}"

    if command -v openssl >/dev/null 2>&1; then
      CERT_PUB="$(openssl x509 -in "${CERT_DEST}" -pubkey -noout)"
      KEY_PUB="$(openssl pkey -in "${KEY_DEST}" -pubout)"
      if [[ "${CERT_PUB}" != "${KEY_PUB}" ]]; then
        echo "ERROR: Certificate and private key do not match!" >&2
        exit 1
      fi
    fi

    echo "==> Installing offline-safe Caddyfile (${CADDYFILE})..."
    install -m 0644 "${DEPLOY_DIR}/Caddyfile.template" "${CADDYFILE}"
    caddy validate --config "${CADDYFILE}"

    if [[ ! -f "${BASE_UNIT}" ]]; then
      echo "ERROR: ${BASE_UNIT} not found. Run ./deploy/pi5/install.sh first." >&2
      exit 1
    fi

    # Build a drop-in that preserves existing audio/buffer flags while moving
    # obsidian-rack behind Caddy on 127.0.0.1:8080.
    CURRENT_EXEC="$(grep -E '^ExecStart=' "${BASE_UNIT}" | tail -n 1 | sed 's/^ExecStart=//')"
    BACKEND_EXEC="$(echo "${CURRENT_EXEC}" | sed -E 's/--port[[:space:]]+[0-9]+/--port 8080/g; s/--bind[[:space:]]+[^[:space:]]+//g')"
    if ! echo "${BACKEND_EXEC}" | grep -q -- '--port'; then
      BACKEND_EXEC="${BACKEND_EXEC} --port 8080"
    fi
    BACKEND_EXEC="${BACKEND_EXEC} --bind 127.0.0.1"

    echo "==> Configuring obsidian-rack systemd drop-in (${DROPIN_FILE})..."
    mkdir -p "${DROPIN_DIR}"
    cat >"${DROPIN_FILE}" <<EOF
[Service]
# Managed by deploy/pi5/setup_https.sh — bind backend to localhost behind Caddy TLS.
ExecStart=
ExecStart=${BACKEND_EXEC}
EOF

    systemctl daemon-reload
    systemctl restart obsidian-rack.service
    systemctl enable --now caddy.service
    systemctl restart caddy.service

    sleep 1
    systemctl is-active --quiet obsidian-rack.service
    systemctl is-active --quiet caddy.service

    echo ""
    echo "============================================================"
    echo "  Obsidian-7 Local HTTPS Active (Caddy + mkcert)"
    echo "============================================================"
    echo "  HTTPS URLs: https://obsidian-rack.local"
    echo "              https://10.77.0.1  (5 GHz Hotspot)"
    echo "              https://10.77.1.1  (Wired Fallback)"
    echo "  HTTP :80 -> automatically redirects to HTTPS :443"
    echo "  Backend:    127.0.0.1:8080 (obsidian-rack.service)"
    echo "============================================================"
    ;;

  disable)
    require_root "$@"
    check_writable

    echo "==> Disabling Caddy HTTPS and restoring direct HTTP on port 80..."
    systemctl disable --now caddy.service 2>/dev/null || true
    rm -f "${DROPIN_FILE}"
    rmdir "${DROPIN_DIR}" 2>/dev/null || true
    systemctl daemon-reload
    systemctl restart obsidian-rack.service
    echo "==> Restored direct HTTP mode on port 80."
    ;;

  status)
    echo "=== obsidian-rack.service ==="
    systemctl is-active obsidian-rack.service || true
    if [[ -f "${DROPIN_FILE}" ]]; then
      echo "HTTPS drop-in: ENABLED (${DROPIN_FILE})"
    else
      echo "HTTPS drop-in: disabled (direct port 80 HTTP)"
    fi
    echo ""
    echo "=== caddy.service ==="
    systemctl is-active caddy.service 2>/dev/null || echo "inactive / not installed"
    if [[ -f "${CERT_DEST}" ]] && command -v openssl >/dev/null 2>&1; then
      echo ""
      echo "=== TLS Certificate (${CERT_DEST}) ==="
      openssl x509 -in "${CERT_DEST}" -noout -subject -dates -ext subjectAltName 2>/dev/null || true
    fi
    ;;

  *)
    echo "Usage: $0 {enable <cert.pem> <key.pem>|disable|status}" >&2
    exit 1
    ;;
esac
