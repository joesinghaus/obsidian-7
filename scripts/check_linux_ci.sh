#!/usr/bin/env bash
# Validate Linux / Raspberry Pi 5 builds, tests, and strict Clippy locally using
# Docker / OrbStack (`rust:1-bookworm` arm64 — the exact image used in GitHub CI).
#
# Uses persistent Docker volumes for Cargo registry + Linux target/ so repeat runs
# finish in a few seconds and catch Linux-only `#[cfg(target_os = "linux")]` bugs
# before pushing.
#
# Usage:
#   ./scripts/check_linux_ci.sh          # Fast Pi 5 / headless rack tests + Clippy
#   ./scripts/check_linux_ci.sh --full   # Also install X11/OpenGL headers & run full plugin + stress_test

set -euo pipefail

REPO_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
MODE="${1:-rack}"

if ! command -v docker >/dev/null 2>&1; then
  echo "ERROR: docker (e.g. OrbStack) is required to run Linux CI checks locally." >&2
  exit 1
fi

if ! docker info >/dev/null 2>&1; then
  echo "ERROR: Docker daemon is not running. Start OrbStack / Docker Desktop first." >&2
  exit 1
fi

case "${MODE}" in
  rack|--rack)
    IMAGE_TAG="obsidian7-linux-ci-rack:bookworm"
    TARGET_VOL="obsidian7-linux-ci-target-rack"
    if ! docker image inspect "${IMAGE_TAG}" >/dev/null 2>&1; then
      echo "==> Building cached Linux Bookworm CI image (${IMAGE_TAG})..."
      docker build -t "${IMAGE_TAG}" - <<'EOF'
FROM rust:1-bookworm
RUN apt-get update \
    && apt-get install -y --no-install-recommends pkg-config libasound2-dev \
    && rm -rf /var/lib/apt/lists/* \
    && rustup component add clippy
WORKDIR /work
EOF
    fi

    echo "==> Running Linux Pi 5 / rack tests & strict Clippy in ${IMAGE_TAG}..."
    docker run --rm \
      -v "${REPO_DIR}:/work" \
      -v "obsidian7-linux-ci-cargo:/usr/local/cargo/registry" \
      -v "obsidian7-linux-ci-git:/usr/local/cargo/git" \
      -v "${TARGET_VOL}:/target-linux" \
      -e CARGO_TARGET_DIR=/target-linux \
      -e CARGO_TERM_COLOR=always \
      "${IMAGE_TAG}" \
      bash -euo pipefail -c '
        cargo test --no-default-features --features rack
        cargo clippy --no-default-features --features rack --all-targets -- -D warnings
      '
    ;;

  full|--full)
    IMAGE_TAG="obsidian7-linux-ci-full:bookworm"
    TARGET_VOL="obsidian7-linux-ci-target-full"
    if ! docker image inspect "${IMAGE_TAG}" >/dev/null 2>&1; then
      echo "==> Building cached full Linux Bookworm CI image (${IMAGE_TAG})..."
      docker build -t "${IMAGE_TAG}" - <<'EOF'
FROM rust:1-bookworm
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
       pkg-config libasound2-dev \
       libx11-dev libx11-xcb-dev libxcursor-dev \
       libxcb1-dev libxcb-icccm4-dev libxcb-dri2-0-dev \
       libgl1-mesa-dev libwayland-dev libxkbcommon-dev \
    && rm -rf /var/lib/apt/lists/* \
    && rustup component add clippy
WORKDIR /work
EOF
    fi

    echo "==> Running full Linux plugin + rack tests, Clippy & stress_test in ${IMAGE_TAG}..."
    docker run --rm \
      -v "${REPO_DIR}:/work" \
      -v "obsidian7-linux-ci-cargo:/usr/local/cargo/registry" \
      -v "obsidian7-linux-ci-git:/usr/local/cargo/git" \
      -v "${TARGET_VOL}:/target-linux" \
      -e CARGO_TARGET_DIR=/target-linux \
      -e CARGO_TERM_COLOR=always \
      "${IMAGE_TAG}" \
      bash -euo pipefail -c '
        cargo test --features rack
        cargo test --no-default-features
        cargo clippy --all-targets --features rack -- -D warnings
        cargo clippy --no-default-features --features rack --bin obsidian-rack -- -D warnings
        cargo clippy --no-default-features --all-targets -- -D warnings
        cargo clippy -- -D warnings
        cargo run --release --features rack --example stress_test
      '
    ;;

  -h|--help)
    sed -n '2,12p' "$0" | sed 's/^# \{0,1\}//'
    exit 0
    ;;

  *)
    echo "Usage: $0 [--rack|--full]" >&2
    exit 1
    ;;
esac

echo "==> Linux CI check (${MODE}) PASSED!"
