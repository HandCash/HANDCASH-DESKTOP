#!/usr/bin/env bash
# Build tools for native-desktop (handcash-aeon + handcash-webview) on Ubuntu CI.
set -euo pipefail
sudo apt-get update
sudo apt-get install -y \
  build-essential \
  curl \
  file \
  libglib2.0-dev \
  libgtk-3-dev \
  libjavascriptcoregtk-4.1-dev \
  libsoup-3.0-dev \
  libssl-dev \
  libwebkit2gtk-4.1-dev \
  pkg-config \
  wget \
  zip
