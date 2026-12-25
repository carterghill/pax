#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
source scripts/linux/prerequisites.sh

for tool in cargo rustc; do
  if ! command -v "$tool" >/dev/null; then
    echo "Missing $tool. Install the Rust toolchain with rustup before building Pax." >&2
    exit 1
  fi
done
if [[ ! -x node_modules/.bin/tauri ]]; then
  echo "Run npm ci to install the project's build tools." >&2
  exit 1
fi

# Check tools on PATH so locally installed versions work too.
missing=()
check_tool() {
  if ! command -v "$1" >/dev/null; then
    missing+=("${2:-$1}")
  fi
}

check_dependencies() {
  missing=()
  check_tool patchelf
  check_tool file
  check_tool strip binutils
  check_tool pkg-config
  if ! command -v cc >/dev/null || ! command -v c++ >/dev/null || ! command -v make >/dev/null; then
    missing+=(build-essential)
  fi

  # Only use Debian package names on Debian-based hosts.
  if command -v dpkg-query >/dev/null && command -v apt-get >/dev/null; then
    local media package
    media=$(node -p 'require("./src-tauri/tauri.conf.json").bundle.linux.deb.depends.filter(p => p.startsWith("gstreamer1.0-")).join(" ")')
    for package in libwebkit2gtk-4.1-dev libasound2-dev libgstreamer-plugins-base1.0-dev \
                   libdbus-1-dev libssl-dev libxdo-dev $media; do
      if [[ $(dpkg-query -W -f='${db:Status-Status}' "$package" 2>/dev/null) != installed ]]; then
        missing+=("$package")
      fi
    done
  fi
}

check_dependencies
if (( ${#missing[@]} )); then
  admin=()
  if (( EUID != 0 )); then admin=(sudo); fi
  install_packages "${missing[@]}"
  check_dependencies
  if (( ${#missing[@]} )); then
    echo "Still missing AppImage dependencies: ${missing[*]}" >&2
    exit 1
  fi
fi

export APPIMAGE_EXTRACT_AND_RUN=1
exec node_modules/.bin/tauri build --bundles appimage "$@"
