# Minimal Debian Bookworm (glibc 2.36) aarch64 builder for Raspberry Pi 5.
# Produces binaries compatible with Raspberry Pi OS 64-bit Bookworm and newer (e.g. Trixie).
FROM --platform=linux/arm64 rust:1-bookworm

RUN apt-get update \
    && apt-get install -y --no-install-recommends pkg-config libasound2-dev \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /work
