#!/usr/bin/env bash
set -euo pipefail

if ! command -v pacman >/dev/null 2>&1; then
  echo "Este script es para Arch Linux / CachyOS (requiere pacman)."
  echo "Consulta docs/INSTALACION.md para Debian/Ubuntu o Docker."
  exit 1
fi

PACKAGES=(
  base-devel
  pkgconf
  sqlite
  openssl
  ca-certificates
  ffmpeg
  yt-dlp
  deno
  nodejs
  npm
  webkit2gtk-4.1
  libayatana-appindicator
)

echo "Instalando dependencias de brMplayer (+ web y linux) con pacman:"
printf '  %s\n' "${PACKAGES[@]}"
exec sudo pacman -S --needed "${PACKAGES[@]}"
