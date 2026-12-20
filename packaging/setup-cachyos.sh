#!/usr/bin/env bash
set -euo pipefail

if ! command -v pacman >/dev/null 2>&1; then
  echo "Этот установщик предназначен для Arch Linux/CachyOS (нужен pacman)." >&2
  exit 1
fi

packages=(base-devel rust pkgconf gtk4 noto-fonts gstreamer gst-plugins-base gst-plugins-good gst-plugins-bad gst-libav)
# Do not replace an existing PulseAudio server. Otherwise add PipeWire's PulseAudio bridge.
if ! pacman -Qq pulseaudio >/dev/null 2>&1; then
  packages+=(pipewire pipewire-pulse)
fi
if [[ ${EUID:-$(id -u)} -eq 0 ]]; then
  pacman -S --needed "${packages[@]}"
else
  if ! command -v sudo >/dev/null 2>&1; then
    echo "Для установки системных пакетов нужен sudo либо запуск от root." >&2
    exit 1
  fi
  sudo pacman -S --needed "${packages[@]}"
fi

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$ROOT"
cargo fetch
cargo test
cargo build --release
printf '\nЗависимости Rust загружены, тесты завершены, release-сборка готова: %s/target/release/nexoramusic\n' "$ROOT"
printf 'Для установки в меню KDE запустите: ./packaging/install-user.sh\n'
