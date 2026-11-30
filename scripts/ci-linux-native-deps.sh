#!/usr/bin/env bash
# Build tools for pure-Rust native-desktop (handcash-aeon) on Ubuntu CI (no WebKitGTK).
set -euo pipefail
sudo apt-get update
sudo apt-get install -y \
  build-essential \
  curl \
  file \
  libssl-dev \
  pkg-config \
  wget \
  zip
