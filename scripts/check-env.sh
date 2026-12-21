#!/usr/bin/env bash
set -euo pipefail

export PATH="$HOME/.cargo/bin:$PATH"

ok()   { printf '  [OK]    %s\n' "$1"; }
miss() { printf '  [FALTA] %s\n' "$1"; }

echo "=== Diagnóstico de entorno para brMplayer ==="

echo
echo "1. Compilación Rust (core):"
for cmd in rustc cargo gcc pkg-config; do
  if command -v "$cmd" >/dev/null 2>&1; then
    ok "$cmd ($(command -v "$cmd"))"
  else
    miss "$cmd"
  fi
done
if pkg-config --exists sqlite3 2>/dev/null; then
  ok "sqlite3 ($(pkg-config --modversion sqlite3))"
else
  miss "sqlite3 (desarrollo: sqlite / libsqlite3-dev)"
fi
if pkg-config --exists openssl 2>/dev/null; then
  ok "openssl ($(pkg-config --modversion openssl))"
else
  miss "openssl (desarrollo: openssl / libssl-dev)"
fi

echo
echo "2. Motor de descargas (runtime):"
for cmd in ffmpeg yt-dlp deno; do
  if command -v "$cmd" >/dev/null 2>&1; then
    ok "$cmd ($(command -v "$cmd"))"
  else
    miss "$cmd"
  fi
done

echo
echo "3. Próximos sprints (brMplayer-web / brMplayer-linux):"
for cmd in node npm; do
  if command -v "$cmd" >/dev/null 2>&1; then
    ok "$cmd ($("$cmd" --version 2>/dev/null || command -v "$cmd"))"
  else
    miss "$cmd (necesario para Sprint 2: brMplayer-web)"
  fi
done
if pkg-config --exists webkit2gtk-4.1 2>/dev/null; then
  ok "webkit2gtk-4.1 ($(pkg-config --modversion webkit2gtk-4.1))"
else
  miss "webkit2gtk-4.1 (necesario para Sprint 3: brMplayer-linux)"
fi
if pkg-config --exists ayatana-appindicator3-0.1 2>/dev/null || pkg-config --exists appindicator3-0.1 2>/dev/null; then
  ok "appindicator3 (tray en Sprint 3)"
else
  miss "libayatana-appindicator / libappindicator-gtk3 (tray en Sprint 3)"
fi
