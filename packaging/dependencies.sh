#!/usr/bin/env bash
# Installs what Ubuntu 24.04 needs to build gitup.
set -euo pipefail
sudo apt-get update
sudo apt-get install --yes --no-install-recommends \
  build-essential curl dpkg-dev file git git-lfs libgdk-pixbuf2.0-bin libglib2.0-dev-bin libgtk-4-dev \
  libgtk-4-common libwayland-dev librsvg2-common meson pkg-config wayland-protocols
