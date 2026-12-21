# Guía de Instalación de `brMplayer`

`brMplayer` es el núcleo **headless** (sin interfaz gráfica) escrito en **Rust**. Esta guía cubre todas sus dependencias y los pasos de instalación tanto en **modo local** (Arch / CachyOS / escritorio Linux) como en **modo servidor** (Linux nativo con `systemd` o **Docker**).

---

## 1. Matriz de dependencias

### Dependencias de compilación (solo si compilas desde código fuente)

| Dependencia | Arch / CachyOS | Debian / Ubuntu | Propósito |
| --- | --- | --- | --- |
| Toolchain Rust (≥ 1.85) | `rustup` (o `rust`) | `rustup` | Compilar el workspace Rust (`cargo build --release`). |
| Compilador C y utilidades | `base-devel` | `build-essential` | Enlazado nativo. |
| `pkg-config` | `pkgconf` | `pkg-config` | Detectar librerías del sistema. |
| SQLite (cabeceras) | `sqlite` | `libsqlite3-dev` | Persistencia de biblioteca, playlists, favoritos y cola. |
| OpenSSL (cabeceras) | `openssl` | `libssl-dev` | Criptografía / sistema. |

### Dependencias en tiempo de ejecución (`brMplayer` core)

| Dependencia | Arch / CachyOS | Debian / Ubuntu | Obligatoria | Propósito |
| --- | --- | --- | --- | --- |
| `sqlite` | `sqlite` | `libsqlite3-0` | Sí | Base de datos `brmplayer.db`. |
| `yt-dlp` | `yt-dlp` | `yt-dlp` (o binario oficial) | Para descargas | Extracción de audio desde enlaces permitidos. |
| `ffmpeg` | `ffmpeg` | `ffmpeg` | Para descargas | Conversión a MP3, metadatos y carátulas embebidas. |
| `deno` | `deno` | binario oficial / `deno` | Recomendada | Resolver retos JS de YouTube en `yt-dlp`. |
| `ca-certificates` | `ca-certificates` | `ca-certificates` | Sí | Verificación TLS/HTTPS. |

### Dependencias adicionales para los siguientes sprints (UI y App Arch Linux)

| Sprint / Repo | Arch / CachyOS | Propósito |
| --- | --- | --- |
| `brMplayer-web` (Sprint 2) | `nodejs` `npm` | Compilar y servir/desarrollar la interfaz React + Tailwind. |
| `brMplayer-linux` (Sprint 3) | `webkit2gtk-4.1` `gtk3` `libayatana-appindicator` (o `libappindicator-gtk3`) | WebView nativo de Tauri v2 e ícono en la bandeja del sistema (tray). |

---

## 2. Instalar dependencias por sistema

### Arch Linux / CachyOS

```bash
# Dependencias completas para compilar + ejecutar brMplayer core
sudo pacman -S --needed base-devel pkgconf sqlite openssl ffmpeg yt-dlp deno ca-certificates

# Opcional: si además desarrollarás brMplayer-web y brMplayer-linux en este equipo
sudo pacman -S --needed nodejs npm webkit2gtk-4.1 libayatana-appindicator
```

Si no tienes Rust instalado todavía:

```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
source "$HOME/.cargo/env"
```

### Debian / Ubuntu (típico en servidores)

```bash
sudo apt-get update
sudo apt-get install -y \
  build-essential pkg-config libsqlite3-dev libssl-dev \
  ca-certificates ffmpeg python3 curl unzip

# Instalar yt-dlp siempre actualizado (recomendado sobre la versión de apt)
sudo curl -L https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp \
  -o /usr/local/bin/yt-dlp
sudo chmod +x /usr/local/bin/yt-dlp

# Rust (si vas a compilar en el servidor)
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
source "$HOME/.cargo/env"
```

### Verificar el entorno

El repositorio incluye un script de diagnóstico que no modifica nada:

```bash
./scripts/check-env.sh
```

---

## 3. Compilar el binario

```bash
git clone https://github.com/BrianPerez22/brMplayer.git
cd brMplayer

# Compilar en modo release
cargo build --release --bin brmplayer

# Ejecutar la suite de pruebas
cargo test --offline   # o `cargo test` la primera vez para descargar crates
```

El binario queda en `target/release/brmplayer`.

---

## 4. Instalación en modo LOCAL (escritorio / Arch Linux)

En modo local el servicio:
- Detecta automáticamente que está en un entorno de usuario (`--mode auto` → `local`).
- Escucha en el socket Unix `$XDG_RUNTIME_DIR/brmplayer.sock` (`chmod 0600`) y en `http://127.0.0.1:3010`.
- **No pide login** y permite añadir/quitar carpetas de música locales.
- Desactiva `/api/v1/downloader/device/*` (todas las descargas van directo a tu biblioteca local).
- Usa por defecto `$XDG_MUSIC_DIR` (`~/Music`) y guarda datos en `~/.local/share/brmplayer/`.

### 4.1 Instalar binario y servicio de usuario (`systemd --user`)

```bash
sudo install -m 0755 target/release/brmplayer /usr/bin/brmplayer
mkdir -p ~/.config/systemd/user
cp systemd/brmplayer-user.service ~/.config/systemd/user/brmplayer.service

systemctl --user daemon-reload
systemctl --user enable --now brmplayer.service
```

### 4.2 Comprobar que funciona

```bash
systemctl --user status brmplayer.service
curl http://127.0.0.1:3010/api/v1/health
curl http://127.0.0.1:3010/api/v1/capabilities
```

Deberías ver `"mode": "local"`, `"authRequired": false` y `"localFoldersEditable": true`.

### 4.3 Gestión básica en local

```bash
# Ver logs en tiempo real
journalctl --user -u brmplayer.service -f

# Añadir una carpeta de música extra
curl -X POST http://127.0.0.1:3010/api/v1/folders \
  -H 'Content-Type: application/json' \
  -d '{"path":"/ruta/a/tu/musica","label":"Mi SSD"}'

# Forzar reescaneo manual
curl -X POST http://127.0.0.1:3010/api/v1/library/scan
```

> **Tip:** si quieres que `brMplayer` siga corriendo incluso sin sesión gráfica abierta, ejecuta `loginctl enable-linger $USER`.

---

## 5. Instalación en modo SERVIDOR

En modo servidor el servicio activa automáticamente:
- Sesiones firmadas por cookie (`HttpOnly`, `SameSite=Strict`, `Secure` bajo HTTPS).
- Protección **CSRF** (`Origin`/`Host`/`Sec-Fetch-Site`).
- **Rate-limit** por IP (general y pesado para análisis/descargas).
- **Bloqueo de arranque** si `BRM_HOST` no es loopback y se dejan las credenciales por defecto.
- Rutas públicas `/api/v1/downloader/device/*` (opcionales con `BRM_DEVICE_DOWNLOADS=true`).

### Opción A — Docker Compose (recomendada)

La imagen incluye el binario Rust compilado en release, `ffmpeg`, `python3` y `yt-dlp`.

```bash
cp env.example .env
nano .env
```

Edita al menos estas variables en `.env`:

```env
BRM_MODE=server
BRM_USER=tu_usuario
BRM_PASSWORD=una_clave_larga_y_unica
BRM_MUSIC_DIR=/mnt/ssd/MP3
BRM_ALLOWED_ORIGINS=https://musica.tu-dominio.com
BRM_DEVICE_DOWNLOADS=true
```

Arranca el servicio:

```bash
docker compose up -d --build
docker compose logs -f brmplayer
```

Para actualizar más adelante (incluido `yt-dlp`):

```bash
docker compose build --pull --no-cache && docker compose up -d
```

### Opción B — Nativo en Linux con `systemd`

1. **Crear usuario sin privilegios y directorios:**

   ```bash
   sudo useradd -r -s /usr/sbin/nologin -d /var/lib/brmplayer brmplayer
   sudo mkdir -p /var/lib/brmplayer /etc/brmplayer /mnt/ssd/MP3
   sudo chown -R brmplayer:brmplayer /var/lib/brmplayer /mnt/ssd/MP3
   ```

2. **Instalar binario y archivo de entorno:**

   ```bash
   sudo install -m 0755 target/release/brmplayer /usr/local/bin/brmplayer
   sudo install -m 0640 -o root -g brmplayer env.example /etc/brmplayer/env
   sudo nano /etc/brmplayer/env
   ```

   Configuración mínima recomendada en `/etc/brmplayer/env`:

   ```env
   BRM_MODE=server
   BRM_HOST=127.0.0.1
   BRM_PORT=3010
   BRM_USER=tu_usuario
   BRM_PASSWORD=una_clave_larga_y_unica
   BRM_OUTPUT_DIR=/mnt/ssd/MP3
   BRM_DATA_DIR=/var/lib/brmplayer
   BRM_ALLOWED_ORIGINS=https://musica.tu-dominio.com
   BRM_DEVICE_DOWNLOADS=true
   BRM_TRUST_PROXY=true
   ```

   > **Nota:** si pones `brMplayer` detrás de Nginx, Caddy o Cloudflare Tunnel, déjalo en `BRM_HOST=127.0.0.1` (no lo expongas directo a Internet) y declara `BRM_ALLOWED_ORIGINS` con tu dominio HTTPS exacto.

3. **Activar el servicio `systemd`:**

   Revisa `ReadWritePaths=` dentro de [systemd/brmplayer.service](../systemd/brmplayer.service) para que coincida con tu carpeta de música y datos. Luego:

   ```bash
   sudo cp systemd/brmplayer.service /etc/systemd/system/brmplayer.service
   sudo systemctl daemon-reload
   sudo systemctl enable --now brmplayer.service
   sudo systemctl status brmplayer.service
   ```

4. **Verificar API y herramientas de descarga:**

   ```bash
   curl http://127.0.0.1:3010/api/v1/health
   curl http://127.0.0.1:3010/api/v1/capabilities
   ```

### 5.1 Notas de Proxy Inverso / HTTPS (Nginx · Caddy · Cloudflare Tunnel)

- **Excluye el stream SSE de la compresión/buffering** (`/api/v1/events`) para que el progreso en vivo llegue sin retrasos.
- Permite **WebSocket upgrade** en `/api/v1/rooms/ws` para las salas sincronizadas.
- Respeta la cabecera `Range` (es necesaria para poder adelantar/retroceder canciones).
- Ejemplo mínimo para **Nginx**:

  ```nginx
  location /api/v1/events {
      proxy_pass http://127.0.0.1:3010;
      proxy_http_version 1.1;
      proxy_buffering off;
      proxy_cache off;
      gzip off;
      proxy_set_header Connection "";
      proxy_set_header Host $host;
      proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
      proxy_set_header X-Forwarded-Proto $scheme;
  }

  location /api/v1/rooms/ws {
      proxy_pass http://127.0.0.1:3010;
      proxy_http_version 1.1;
      proxy_set_header Upgrade $http_upgrade;
      proxy_set_header Connection "upgrade";
      proxy_set_header Host $host;
  }

  location /api/ {
      proxy_pass http://127.0.0.1:3010;
      proxy_set_header Host $host;
      proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
      proxy_set_header X-Forwarded-Proto $scheme;
  }
  ```

---

## 6. Migración desde `brDownloader` / `brplayer`

- Si ya tenías un historial JSON (`store.json`) de `brDownloader`, cópialo a `BRM_DATA_DIR/store.json` antes del primer arranque: `brMplayer` lo importa automáticamente a SQLite al iniciar.
- Los clientes antiguos de `brplayer 2.0` pueden seguir consultando `/api/canciones` sin cambios.

---

## 7. Referencia de variables de entorno

| Variable | Por defecto | Descripción |
| --- | --- | --- |
| `BRM_MODE` | `auto` | `auto`, `local` o `server`. |
| `BRM_HOST` | `127.0.0.1` | Dirección TCP de escucha. |
| `BRM_PORT` | `3010` | Puerto TCP. |
| `BRM_SOCKET` | `$XDG_RUNTIME_DIR/brmplayer.sock` (en local) | Ruta del socket Unix; `none` para desactivar. |
| `BRM_OUTPUT_DIR` | `~/Music` | Carpeta donde se publican las descargas (ruta absoluta). |
| `BRM_MUSIC_DIRS` | `BRM_OUTPUT_DIR` | Lista de carpetas separadas por `:` para indexar. |
| `BRM_DATA_DIR` | `~/.local/share/brmplayer` (local) / `~/.brmplayer` (server) | Base SQLite y caché de carátulas (fuera de la carpeta de música). |
| `BRM_TEMP_DIR` | `BRM_DATA_DIR/tmp` | Temporales de descarga (fuera de la carpeta de música). |
| `BRM_USER` / `BRM_PASSWORD` | `usuario` / `contraseña` | Credenciales del modo servidor (cambiar obligatoriamente en bind externo). |
| `BRM_ALLOWED_ORIGINS` | vacío | Orígenes permitidos separados por coma para CSRF. |
| `BRM_TRUST_PROXY` | `false` | Usar `X-Forwarded-For` / `X-Forwarded-Proto` tras proxy inverso. |
| `BRM_DEVICE_DOWNLOADS` | `true` (server) / `false` (local) | Habilitar `/api/v1/downloader/device/*` sin cuenta. |
| `BRM_ROOMS_ENABLED` | `true` | Habilitar `/api/v1/rooms/ws`. |
| `BRM_PROVIDERS` | todos | Proveedores permitidos (`youtube,youtube-music,soundcloud,bandcamp`). |
| `BRM_MAX_CONCURRENT` | `2` (local) / `1` (server) | Descargas simultáneas (1–4). |
| `BRM_MAX_QUEUE` | `100` | Máximo de trabajos activos en cola. |
| `BRM_MAX_PLAYLIST_ITEMS` | `50` | Límite de pistas por análisis de lista/álbum. |
| `BRM_MP3_QUALITY` | `0` | Calidad LAME de `yt-dlp` (`0` = mejor VBR). |
| `BRM_MAX_FILESIZE_MB` | `300` | Tamaño máximo por descarga en MB. |
| `BRM_YTDLP_PATH` / `BRM_FFMPEG_PATH` / `BRM_DENO_PATH` | nombres en `PATH` | Rutas explícitas de los binarios externos. |

---

## 8. Solución de problemas

- **No arranca en servidor con error de credenciales por defecto:** define `BRM_USER` y `BRM_PASSWORD` (mínimo 8 caracteres) en `.env` o `/etc/brmplayer/env`.
- **`yt-dlp` falla con 403 o `Signature extraction failed`:** actualiza `yt-dlp` (`sudo yt-dlp -U` o `sudo pacman -Syu yt-dlp`) y asegúrate de tener `deno` instalado.
- **Error `BRM_DATA_DIR no puede estar dentro de BRM_OUTPUT_DIR`:** usa rutas separadas para música y datos/temporales para evitar que la biblioteca indexe archivos en progreso.
- **Comprobar salud de herramientas desde la API:** en modo local (o autenticado en servidor) consulta `GET /api/v1/downloader/status`.
