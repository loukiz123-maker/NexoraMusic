#!/usr/bin/env sh
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$ROOT"
cargo install --path . --root "$HOME/.local"
install -Dm644 packaging/org.nexora.Music.desktop "$HOME/.local/share/applications/org.nexora.Music.desktop"
install -Dm644 packaging/org.nexora.Music.svg "$HOME/.local/share/icons/hicolor/scalable/apps/org.nexora.Music.svg"
if command -v update-desktop-database >/dev/null 2>&1; then
  update-desktop-database "$HOME/.local/share/applications" || true
fi
printf '%s\n' 'Установлено в ~/.local. Убедитесь, что ~/.local/bin есть в PATH.'
