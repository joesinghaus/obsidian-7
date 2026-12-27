#!/usr/bin/env bash
# Generate a mkcert leaf TLS certificate on macOS for Obsidian-7 HTTPS PWA install.
#
# Security model:
#   - The mkcert CA private key (`rootCA-key.pem`) stays strictly on your Mac
#     and is NEVER copied to the Raspberry Pi or your phone.
#   - Only the leaf cert+key (`obsidian-rack-cert.pem` / `obsidian-rack-key.pem`)
#     are deployed to the Pi 5, scoped to its local hostname and static IPs.
#   - Only the PUBLIC `obsidian-7-rootCA.pem` is transferred to your phone once.
#
# Usage:
#   ./deploy/pi5/generate_https_certs.sh                                # generate Pi 5 certs under ./certs/
#   ./deploy/pi5/generate_https_certs.sh 192.168.178.26                 # also include your Mac's LAN IP for local testing
#   ./deploy/pi5/generate_https_certs.sh --deploy pi@obsidian-rack.local # generate & push leaf cert+key to Pi 5

set -euo pipefail

REPO_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
CERT_DIR="${REPO_DIR}/certs"
DEPLOY_TARGET=""
EXTRA_SANS=()

while [[ $# -gt 0 ]]; do
  case "$1" in
    --deploy)
      DEPLOY_TARGET="${2:-}"
      if [[ -z "${DEPLOY_TARGET}" ]]; then
        echo "ERROR: --deploy requires a target like pi@obsidian-rack.local" >&2
        exit 1
      fi
      shift 2
      ;;
    -h|--help)
      sed -n '2,15p' "$0" | sed 's/^# \{0,1\}//'
      exit 0
      ;;
    *)
      EXTRA_SANS+=("$1")
      shift
      ;;
  esac
done

if ! command -v mkcert >/dev/null 2>&1; then
  echo "ERROR: mkcert is not installed." >&2
  echo "Install it on macOS with: brew install mkcert" >&2
  exit 1
fi

mkdir -p "${CERT_DIR}"
chmod 0700 "${CERT_DIR}"

CERT_FILE="${CERT_DIR}/obsidian-rack-cert.pem"
KEY_FILE="${CERT_DIR}/obsidian-rack-key.pem"
PUBLIC_CA_COPY="${CERT_DIR}/obsidian-7-rootCA.pem"
LOCAL_CADDYFILE="${CERT_DIR}/Caddyfile.local"

SANS=(
  "obsidian-rack.local"
  "10.77.0.1"
  "10.77.1.1"
  "localhost"
  "127.0.0.1"
)
if (( ${#EXTRA_SANS[@]} > 0 )); then
  SANS+=("${EXTRA_SANS[@]}")
fi

echo "==> Generating mkcert leaf certificate for: ${SANS[*]}"
mkcert -cert-file "${CERT_FILE}" -key-file "${KEY_FILE}" "${SANS[@]}"
chmod 0644 "${CERT_FILE}"
chmod 0600 "${KEY_FILE}"

CAROOT="$(mkcert -CAROOT)"
if [[ ! -f "${CAROOT}/rootCA.pem" ]]; then
  echo "ERROR: Expected mkcert public CA at ${CAROOT}/rootCA.pem" >&2
  exit 1
fi
cp "${CAROOT}/rootCA.pem" "${PUBLIC_CA_COPY}"
chmod 0644 "${PUBLIC_CA_COPY}"

# Ready-to-run local Mac Caddy config for testing HTTPS PWA install on LAN (`https://<mac-ip>:8443`)
cat >"${LOCAL_CADDYFILE}" <<EOF
{
	admin off
	auto_https off
	persist_config off
}

:8443 {
	tls ${CERT_FILE} ${KEY_FILE}
	reverse_proxy 127.0.0.1:8080
}
EOF

echo ""
echo "============================================================"
echo "  Obsidian-7 mkcert Certificates Ready (git-ignored)"
echo "============================================================"
echo "  Leaf cert:  ${CERT_FILE}"
echo "  Leaf key:   ${KEY_FILE}"
echo "  Public CA:  ${PUBLIC_CA_COPY}   (SAFE to copy to your phone)"
echo "  Private CA: ${CAROOT}/rootCA-key.pem   (KEEP ON THIS MAC ONLY)"
echo ""
echo "  Step 1 — Trust Public CA on your phone (one-time):"
echo "    • Android: Copy obsidian-7-rootCA.pem to phone -> Settings -> Security"
echo "               -> Encryption & credentials -> Install a certificate -> CA certificate"
echo "    • iOS:     AirDrop obsidian-7-rootCA.pem -> Install Profile ->"
echo "               Settings -> General -> About -> Certificate Trust Settings -> Enable"
echo ""
echo "  Step 2 — Enable HTTPS:"
echo "    • On Pi 5:   ./deploy/pi5/generate_https_certs.sh --deploy pi@obsidian-rack.local"
echo "    • On Mac:    obsidian-rack --port 8080  (in terminal 1)"
echo "                 caddy run --config ./certs/Caddyfile.local  (in terminal 2)"
echo "                 -> Open https://<your-mac-ip>:8443 on your phone -> Install app"
echo "============================================================"

if [[ -n "${DEPLOY_TARGET}" ]]; then
  echo ""
  echo "==> Deploying leaf cert & enabling Caddy HTTPS on ${DEPLOY_TARGET}..."
  if ssh -o ConnectTimeout=5 "${DEPLOY_TARGET}" "mount | grep -q ' on / type overlay'"; then
    echo "ERROR: Target Pi is in Read-Only Gig Mode. Disable it and reboot first:" >&2
    echo "  ssh ${DEPLOY_TARGET} 'sudo ~/obsidian-7/deploy/pi5/toggle_readonly.sh disable && sudo reboot'" >&2
    exit 1
  fi

  # Sync latest deploy/pi5 scripts so setup_https.sh & Caddyfile.template are present
  rsync -az "${REPO_DIR}/deploy/pi5/" "${DEPLOY_TARGET}:~/obsidian-7/deploy/pi5/"

  # Upload ONLY the leaf cert & key (NEVER rootCA-key.pem)
  scp -q "${CERT_FILE}" "${DEPLOY_TARGET}:/tmp/obsidian-rack-cert.pem"
  scp -q "${KEY_FILE}" "${DEPLOY_TARGET}:/tmp/obsidian-rack-key.pem"

  ssh -t "${DEPLOY_TARGET}" \
    "chmod +x ~/obsidian-7/deploy/pi5/setup_https.sh && sudo ~/obsidian-7/deploy/pi5/setup_https.sh enable /tmp/obsidian-rack-cert.pem /tmp/obsidian-rack-key.pem && rm -f /tmp/obsidian-rack-cert.pem /tmp/obsidian-rack-key.pem"
fi
