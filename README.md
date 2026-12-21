# brMplayer

Núcleo **headless** (sin interfaz gráfica) escrito en **Rust** para el ecosistema brMusic. Gestiona biblioteca, metadatos/carátulas, streaming HTTP `Range`, cola de descargas (`yt-dlp` + `ffmpeg`), salas sincronizadas por WebSocket y detección automática entre modo **local** y modo **servidor**.

## Estructura del workspace

- `crates/brm-core` — configuración, autodetección `local` vs `server`, tipos, errores y redacción de logs.
- `crates/brm-storage` — persistencia en SQLite (pistas, carpetas, playlists, favoritos, estadísticas, cola e historial de descargas) e importación desde `brDownloader` JSON.
- `crates/brm-library` — escaneo incremental, extracción de tags/carátulas (`lofty`), búsqueda sin acentos y watcher (`notify`).
- `crates/brm-downloader` — motor de descargas seguro portado de `brDownloader` (allowlist HTTPS, guard DNS contra IP privadas, publicación atómica sin sobrescritura, detección de duplicados, descargas `device` con clave aleatoria).
- `crates/brm-rooms` — hub de salas sincronizadas por WebSocket nativo.
- `crates/brm-server` — daemon `axum` + `tokio` con API v1, alias compatible `/api/canciones`, streaming `Range` (`206`), descarga ZIP, SSE, Auth/CSRF y socket Unix en modo local.

## Modos automáticos (`--mode auto|local|server`)

Al iniciar sin bandera (`--mode auto`, por defecto), `brMplayer` detecta su entorno y activa el modo correcto automáticamente:

- **Pasa a `server`** si detecta contenedor Docker/Podman (`/.dockerenv`, `container`), variables `BRM_USER`/`BRM_PASSWORD`, `BRM_ALLOWED_ORIGINS`, un bind externo (`BRM_HOST` distinto de loopback) o una sesión SSH sin entorno gráfico.
- **Pasa a `local`** en cualquier otro caso (por ejemplo, escritorio Linux / Arch).

| Característica | `local` | `server` |
| --- | --- | --- |
| **Autenticación** | Sin login (acceso solo local) | Cookie firmada (`HttpOnly`, `SameSite=Strict`, `Secure` en HTTPS) |
| **Credenciales por defecto** | No aplica | Bloqueadas si `BRM_HOST` no es loopback |
| **Red** | Socket Unix `$XDG_RUNTIME_DIR/brmplayer.sock` (`0600`) + `127.0.0.1:3010` | TCP según `BRM_HOST` / `BRM_PORT` |
| **Carpetas locales** | Editables desde la UI (`POST/DELETE /api/v1/folders`) | Bloqueadas por seguridad |
| **Descargas `/device/*`** | Desactivadas (todo va a la biblioteca) | Disponibles sin cuenta si `BRM_DEVICE_DOWNLOADS=true` |
| **CSRF y Rate-limit** | Relajados | Activos (`Origin`/`Host`/`Sec-Fetch-Site` + límites por IP) |
| **Datos (`BRM_DATA_DIR`)** | `~/.local/share/brmplayer` | `~/.brmplayer` (o `/data` en Docker) |

## Instalación (local y servidor)

La guía completa con todas las dependencias (Arch/CachyOS, Debian/Ubuntu, Docker, `systemd`, proxy inverso y variables de entorno) está en **[docs/INSTALACION.md](docs/INSTALACION.md)**.

```bash
# 1. Comprobar qué dependencias ya tienes instaladas
./scripts/check-env.sh

# 2. En Arch / CachyOS: instalar todo lo que falte
./scripts/install-deps-arch.sh

# 3. Compilar en release
cargo build --release --bin brmplayer
```

## Uso rápido

```bash
# Modo local automático
cargo run --release --bin brmplayer

# Modo servidor (ejemplo)
BRM_MODE=server BRM_HOST=0.0.0.0 BRM_USER=admin BRM_PASSWORD=clave-segura-larga \
  BRM_OUTPUT_DIR=/ruta/musica BRM_DATA_DIR=/ruta/datos \
  cargo run --release --bin brmplayer
```

## Endpoints principales (`/api/v1`)

- `GET /health` · `GET /capabilities`
- `GET /tracks` · `GET /tracks/{id}` · `GET /api/canciones` (compatibilidad con brplayer 2.0)
- `GET /stream/{id}` (HTTP `Range`) · `GET /cover/{id}` · `POST /download` (archivo o ZIP)
- `GET/POST/DELETE /folders` · `POST /library/scan`
- `GET/POST/DELETE /playlists` · `GET/POST /favorites` · `GET /stats` · `POST /stats/{id}/play`
- `POST /auth/login` · `POST /auth/logout` · `GET /auth/session`
- `GET /downloader/status` · `POST /downloader/analyze` · `POST /downloader/jobs` · `GET/DELETE /downloader/jobs/{id}` · `POST /downloader/jobs/{id}/decision` · `GET /downloader/queue` · `GET /downloader/history`
- `/downloader/device/*` (público por cabecera `X-Brdl-Client`, solo modo servidor)
- `GET /events` (SSE) · `GET /rooms/ws` (WebSocket)

## Licencia

MPL-2.0 — © 2026 Brian Perez.
