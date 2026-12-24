use crate::types::{ProviderId, PROVIDER_IDS};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::env;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use thiserror::Error;
use url::Url;

pub const DEFAULT_AUTH_USER: &str = "usuario";
pub const DEFAULT_AUTH_PASSWORD: &str = "contraseña";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RunMode {
    Local,
    Server,
}

impl RunMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Server => "server",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModeOverride {
    Auto,
    Local,
    Server,
}

#[derive(Debug, Clone)]
pub struct RateLimitConfig {
    pub window_ms: u64,
    pub general: u32,
    pub heavy: u32,
}

#[derive(Debug, Clone)]
pub struct Config {
    pub mode: RunMode,
    pub mode_reason: String,
    pub host: String,
    pub port: u16,
    pub unix_socket: Option<PathBuf>,
    pub music_dirs: Vec<PathBuf>,
    pub output_dir: PathBuf,
    pub data_dir: PathBuf,
    pub temp_dir: PathBuf,
    pub max_concurrent: usize,
    pub max_queue: usize,
    pub max_playlist_items: usize,
    pub providers: HashSet<ProviderId>,
    pub job_timeout_ms: u64,
    pub analyze_timeout_ms: u64,
    pub mp3_quality: u8,
    pub max_file_size_mb: u64,
    pub ytdlp_path: String,
    pub ffmpeg_path: String,
    pub deno_path: String,
    pub auth_user: String,
    pub auth_password: String,
    pub using_default_credentials: bool,
    pub allowed_origins: Vec<String>,
    pub trust_proxy: bool,
    pub rate_limit: RateLimitConfig,
    pub history_max: usize,
    pub decision_ttl_ms: u64,
    pub resume_queued: bool,
    pub max_sse_clients: usize,
    pub device_downloads: bool,
    pub device_ttl_ms: u64,
    pub device_max_per_client: usize,
    pub rooms_enabled: bool,
    pub create_dirs: bool,
    pub watch_library: bool,
}

#[derive(Debug, Error)]
#[error("Configuración inválida:\n- {}", issues.join("\n- "))]
pub struct ConfigError {
    pub issues: Vec<String>,
}

pub fn is_loopback_host(host: &str) -> bool {
    let h = host.trim().to_ascii_lowercase();
    let stripped = h.trim_start_matches('[').trim_end_matches(']');
    if stripped == "localhost" {
        return true;
    }
    stripped
        .parse::<IpAddr>()
        .map(|ip| ip.is_loopback())
        .unwrap_or(false)
}

pub fn is_inside(child: &Path, parent: &Path) -> bool {
    child.starts_with(parent)
}

/// Detecta automáticamente si el proceso está corriendo en modo `server` o `local`.
pub fn detect_mode(
    requested: ModeOverride,
    host: &str,
    has_container_env: bool,
    has_server_credentials: bool,
    has_allowed_origins: bool,
    has_display: bool,
    is_tty_ssh: bool,
) -> (RunMode, String) {
    match requested {
        ModeOverride::Local => return (RunMode::Local, "forzado por BRM_MODE/--mode=local".into()),
        ModeOverride::Server => return (RunMode::Server, "forzado por BRM_MODE/--mode=server".into()),
        ModeOverride::Auto => {}
    }

    if has_container_env {
        return (RunMode::Server, "contenedor detectado (/.dockerenv o container)".into());
    }
    if has_server_credentials {
        return (RunMode::Server, "credenciales BRM_USER/BRM_PASSWORD definidas".into());
    }
    if has_allowed_origins {
        return (RunMode::Server, "BRM_ALLOWED_ORIGINS definido".into());
    }
    if !is_loopback_host(host) {
        return (RunMode::Server, format!("bind externo configurado ({host})"));
    }
    if is_tty_ssh && !has_display {
        return (RunMode::Server, "sesión remota sin entorno gráfico".into());
    }
    (RunMode::Local, "entorno local detectado (loopback / usuario)".into())
}

fn default_music_dir() -> PathBuf {
    dirs::audio_dir()
        .or_else(|| dirs::home_dir().map(|h| h.join("Music")))
        .unwrap_or_else(|| PathBuf::from("/tmp/brmplayer-music"))
}

fn default_data_dir(mode: RunMode) -> PathBuf {
    match mode {
        RunMode::Local => dirs::data_local_dir()
            .map(|d| d.join("brmplayer"))
            .or_else(|| dirs::home_dir().map(|h| h.join(".local/share/brmplayer")))
            .unwrap_or_else(|| PathBuf::from("/tmp/brmplayer-data")),
        RunMode::Server => dirs::home_dir()
            .map(|h| h.join(".brmplayer"))
            .unwrap_or_else(|| PathBuf::from("/var/lib/brmplayer")),
    }
}

fn default_unix_socket() -> Option<PathBuf> {
    if let Ok(rt) = env::var("XDG_RUNTIME_DIR") {
        let p = PathBuf::from(rt);
        if p.is_absolute() {
            return Some(p.join("brmplayer.sock"));
        }
    }
    None
}

fn expand_tilde(raw: &str) -> PathBuf {
    if raw == "~" {
        return dirs::home_dir().unwrap_or_else(|| PathBuf::from(raw));
    }
    if let Some(rest) = raw.strip_prefix("~/") {
        if let Some(h) = dirs::home_dir() {
            return h.join(rest);
        }
    }
    PathBuf::from(raw)
}

impl Config {
    pub fn from_env(mode_cli: Option<ModeOverride>) -> Result<Self, ConfigError> {
        let vars: Vec<(String, String)> = env::vars().collect();
        let has_dockerenv = Path::new("/.dockerenv").exists() || Path::new("/run/.containerenv").exists();
        Self::from_pairs(&vars, mode_cli, has_dockerenv)
    }

    pub fn from_pairs(
        vars: &[(String, String)],
        mode_cli: Option<ModeOverride>,
        has_dockerenv: bool,
    ) -> Result<Self, ConfigError> {
        let mut issues = Vec::new();
        let get = |k: &str| -> Option<String> {
            vars.iter()
                .find(|(key, _)| key == k)
                .map(|(_, v)| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };
        let get_raw = |k: &str| -> Option<String> {
            vars.iter().find(|(key, _)| key == k).map(|(_, v)| v.clone())
        };
        let get_u64 = |key: &str, def: u64, min: u64, max: u64, issues: &mut Vec<String>| -> u64 {
            match get(key) {
                None => def,
                Some(raw) => match raw.parse::<u64>() {
                    Ok(n) if (min..=max).contains(&n) => n,
                    _ => {
                        issues.push(format!("{key} debe ser un entero entre {min} y {max} (recibido: {raw})"));
                        def
                    }
                },
            }
        };
        let get_bool = |key: &str, def: bool, issues: &mut Vec<String>| -> bool {
            match get(key).map(|s| s.to_ascii_lowercase()) {
                None => def,
                Some(s) if matches!(s.as_str(), "1" | "true" | "si" | "sí" | "yes") => true,
                Some(s) if matches!(s.as_str(), "0" | "false" | "no") => false,
                Some(s) => {
                    issues.push(format!("{key} debe ser true o false (recibido: {s})"));
                    def
                }
            }
        };

        let mode_override = match mode_cli {
            Some(m) => m,
            None => match get("BRM_MODE").map(|s| s.to_ascii_lowercase()) {
                None => ModeOverride::Auto,
                Some(s) if s == "auto" => ModeOverride::Auto,
                Some(s) if s == "local" => ModeOverride::Local,
                Some(s) if s == "server" => ModeOverride::Server,
                Some(s) => {
                    issues.push(format!("BRM_MODE debe ser auto, local o server (recibido: {s})"));
                    ModeOverride::Auto
                }
            },
        };

        let host = get("BRM_HOST").unwrap_or_else(|| "127.0.0.1".into());
        let port = get_u64("BRM_PORT", 3010, 1, 65535, &mut issues) as u16;

        let has_container_env = has_dockerenv || get("container").is_some() || get("BRM_CONTAINER").is_some();
        let has_server_credentials = get("BRM_USER").is_some() || get_raw("BRM_PASSWORD").map(|p| !p.is_empty()).unwrap_or(false);
        let has_allowed_origins = get("BRM_ALLOWED_ORIGINS").is_some();
        let has_display = get("DISPLAY").is_some() || get("WAYLAND_DISPLAY").is_some();
        let is_tty_ssh = get("SSH_CONNECTION").is_some() || get("SSH_TTY").is_some();

        let (mode, mode_reason) = detect_mode(
            mode_override,
            &host,
            has_container_env,
            has_server_credentials,
            has_allowed_origins,
            has_display,
            is_tty_ssh,
        );

        let unix_socket = match get("BRM_SOCKET") {
            Some(s) if s.eq_ignore_ascii_case("none") || s.eq_ignore_ascii_case("false") => None,
            Some(s) => Some(expand_tilde(&s)),
            None if mode == RunMode::Local => default_unix_socket(),
            None => None,
        };

        let output_dir = get("BRM_OUTPUT_DIR")
            .or_else(|| get("BRDL_OUTPUT_DIR"))
            .map(|s| expand_tilde(&s))
            .unwrap_or_else(default_music_dir);

        let mut music_dirs: Vec<PathBuf> = get("BRM_MUSIC_DIRS")
            .map(|s| {
                s.split(':')
                    .map(str::trim)
                    .filter(|p| !p.is_empty())
                    .map(expand_tilde)
                    .collect()
            })
            .unwrap_or_default();
        if !music_dirs.contains(&output_dir) {
            music_dirs.insert(0, output_dir.clone());
        }

        let data_dir = get("BRM_DATA_DIR")
            .or_else(|| get("BRDL_DATA_DIR"))
            .map(|s| expand_tilde(&s))
            .unwrap_or_else(|| default_data_dir(mode));

        let temp_dir = get("BRM_TEMP_DIR")
            .or_else(|| get("BRDL_TEMP_DIR"))
            .map(|s| expand_tilde(&s))
            .unwrap_or_else(|| data_dir.join("tmp"));

        for (name, p) in [
            ("BRM_OUTPUT_DIR", &output_dir),
            ("BRM_DATA_DIR", &data_dir),
            ("BRM_TEMP_DIR", &temp_dir),
        ] {
            if !p.is_absolute() {
                issues.push(format!("{name} debe ser una ruta absoluta: {}", p.display()));
            }
        }
        if output_dir.parent().is_none() {
            issues.push("BRM_OUTPUT_DIR no puede ser la raíz del sistema".into());
        }
        if is_inside(&data_dir, &output_dir) {
            issues.push("BRM_DATA_DIR no puede estar dentro de BRM_OUTPUT_DIR".into());
        }
        if is_inside(&temp_dir, &output_dir) {
            issues.push("BRM_TEMP_DIR no puede estar dentro de BRM_OUTPUT_DIR".into());
        }
        if is_inside(&output_dir, &temp_dir) {
            issues.push("BRM_OUTPUT_DIR no puede estar dentro de BRM_TEMP_DIR".into());
        }

        let mut providers: HashSet<ProviderId> = PROVIDER_IDS.iter().copied().collect();
        if let Some(raw) = get("BRM_PROVIDERS") {
            let mut parsed = HashSet::new();
            for item in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                match ProviderId::from_str_loose(item) {
                    Some(p) => {
                        parsed.insert(p);
                    }
                    None => issues.push(format!("BRM_PROVIDERS contiene proveedor desconocido: {item}")),
                }
            }
            if parsed.is_empty() {
                issues.push("BRM_PROVIDERS debe incluir al menos un proveedor".into());
            } else {
                providers = parsed;
            }
        }

        let auth_user = get("BRM_USER").unwrap_or_else(|| DEFAULT_AUTH_USER.into());
        let auth_password = get_raw("BRM_PASSWORD")
            .filter(|p| !p.is_empty())
            .unwrap_or_else(|| DEFAULT_AUTH_PASSWORD.into());

        if auth_user.len() > 64 || auth_user.chars().any(char::is_whitespace) {
            issues.push("BRM_USER inválido (máx. 64 caracteres, sin espacios)".into());
        }
        if auth_password.chars().count() < 8 || auth_password.len() > 512 {
            issues.push("BRM_PASSWORD debe tener entre 8 y 512 caracteres".into());
        }
        let using_default_credentials = auth_password == DEFAULT_AUTH_PASSWORD;

        if mode == RunMode::Server && !is_loopback_host(&host) && using_default_credentials {
            issues.push("En modo servidor con bind externo no se permiten las credenciales iniciales; define BRM_USER y BRM_PASSWORD.".into());
        }

        let mut allowed_origins = Vec::new();
        if let Some(raw) = get("BRM_ALLOWED_ORIGINS") {
            for item in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                match Url::parse(item) {
                    Ok(u) if u.scheme() == "http" || u.scheme() == "https" => {
                        allowed_origins.push(u.origin().ascii_serialization());
                    }
                    _ => issues.push(format!("BRM_ALLOWED_ORIGINS contiene origen inválido: {item}")),
                }
            }
        }

        let max_concurrent = get_u64("BRM_MAX_CONCURRENT", if mode == RunMode::Local { 2 } else { 1 }, 1, 4, &mut issues) as usize;
        let max_queue = get_u64("BRM_MAX_QUEUE", 100, 1, 1000, &mut issues) as usize;
        let max_playlist_items = get_u64("BRM_MAX_PLAYLIST_ITEMS", 50, 1, 200, &mut issues) as usize;
        if max_queue < max_playlist_items {
            issues.push("BRM_MAX_QUEUE no puede ser menor que BRM_MAX_PLAYLIST_ITEMS".into());
        }

        let device_downloads = match mode {
            RunMode::Local => false,
            RunMode::Server => get_bool("BRM_DEVICE_DOWNLOADS", true, &mut issues),
        };

        let cfg = Self {
            mode,
            mode_reason,
            host,
            port,
            unix_socket,
            music_dirs,
            output_dir,
            data_dir,
            temp_dir,
            max_concurrent,
            max_queue,
            max_playlist_items,
            providers,
            job_timeout_ms: get_u64("BRM_JOB_TIMEOUT_MIN", 20, 1, 240, &mut issues) * 60_000,
            analyze_timeout_ms: get_u64("BRM_ANALYZE_TIMEOUT_SEC", 90, 5, 600, &mut issues) * 1000,
            mp3_quality: get_u64("BRM_MP3_QUALITY", 0, 0, 9, &mut issues) as u8,
            max_file_size_mb: get_u64("BRM_MAX_FILESIZE_MB", 300, 10, 2000, &mut issues),
            ytdlp_path: get("BRM_YTDLP_PATH").unwrap_or_else(|| "yt-dlp".into()),
            ffmpeg_path: get("BRM_FFMPEG_PATH").unwrap_or_else(|| "ffmpeg".into()),
            deno_path: get("BRM_DENO_PATH").unwrap_or_else(|| "deno".into()),
            auth_user,
            auth_password,
            using_default_credentials,
            allowed_origins,
            trust_proxy: get_bool("BRM_TRUST_PROXY", false, &mut issues),
            rate_limit: RateLimitConfig {
                window_ms: 60_000,
                general: get_u64("BRM_RATE_LIMIT_PER_MIN", if mode == RunMode::Local { 1000 } else { 120 }, 10, 10000, &mut issues) as u32,
                heavy: get_u64("BRM_RATE_LIMIT_HEAVY_PER_MIN", if mode == RunMode::Local { 200 } else { 20 }, 1, 1000, &mut issues) as u32,
            },
            history_max: get_u64("BRM_HISTORY_MAX", 500, 10, 10000, &mut issues) as usize,
            decision_ttl_ms: get_u64("BRM_DECISION_TTL_HOURS", 24, 1, 720, &mut issues) * 3_600_000,
            resume_queued: get_bool("BRM_RESUME_QUEUED", true, &mut issues),
            max_sse_clients: get_u64("BRM_MAX_SSE", 30, 1, 200, &mut issues) as usize,
            device_downloads,
            device_ttl_ms: get_u64("BRM_DEVICE_TTL_MIN", 30, 1, 240, &mut issues) * 60_000,
            device_max_per_client: get_u64("BRM_DEVICE_MAX_PER_CLIENT", 50, 1, 200, &mut issues) as usize,
            rooms_enabled: get_bool("BRM_ROOMS_ENABLED", true, &mut issues),
            create_dirs: get_bool("BRM_CREATE_DIRS", true, &mut issues),
            watch_library: get_bool("BRM_WATCH_LIBRARY", true, &mut issues),
        };

        if !issues.is_empty() {
            return Err(ConfigError { issues });
        }
        Ok(cfg)
    }

    pub fn auth_required(&self) -> bool {
        self.mode == RunMode::Server || !self.using_default_credentials
    }

    pub fn local_folders_editable(&self) -> bool {
        self.mode == RunMode::Local
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_detects_local_by_default() {
        let (mode, _) = detect_mode(ModeOverride::Auto, "127.0.0.1", false, false, false, true, false);
        assert_eq!(mode, RunMode::Local);
    }

    #[test]
    fn auto_detects_server_in_container_or_external_bind() {
        let (m1, _) = detect_mode(ModeOverride::Auto, "127.0.0.1", true, false, false, false, false);
        assert_eq!(m1, RunMode::Server);
        let (m2, _) = detect_mode(ModeOverride::Auto, "0.0.0.0", false, false, false, true, false);
        assert_eq!(m2, RunMode::Server);
        let (m3, _) = detect_mode(ModeOverride::Auto, "127.0.0.1", false, true, false, true, false);
        assert_eq!(m3, RunMode::Server);
        let (m4, _) = detect_mode(ModeOverride::Auto, "127.0.0.1", false, false, false, false, true);
        assert_eq!(m4, RunMode::Server);
    }

    #[test]
    fn rejects_default_creds_on_external_server_bind() {
        let vars = vec![
            ("BRM_HOST".into(), "0.0.0.0".into()),
            ("BRM_OUTPUT_DIR".into(), "/tmp/brm-test-out".into()),
            ("BRM_DATA_DIR".into(), "/tmp/brm-test-data".into()),
        ];
        assert!(Config::from_pairs(&vars, None, false).is_err());
    }

    #[test]
    fn accepts_custom_creds_on_external_server_bind() {
        let vars = vec![
            ("BRM_HOST".into(), "0.0.0.0".into()),
            ("BRM_USER".into(), "admin".into()),
            ("BRM_PASSWORD".into(), "supersecret123".into()),
            ("BRM_OUTPUT_DIR".into(), "/tmp/brm-test-out".into()),
            ("BRM_DATA_DIR".into(), "/tmp/brm-test-data".into()),
        ];
        let cfg = Config::from_pairs(&vars, None, false).unwrap();
        assert_eq!(cfg.mode, RunMode::Server);
        assert!(cfg.auth_required());
        assert!(cfg.device_downloads);
    }

    #[test]
    fn rejects_data_dir_inside_output_dir() {
        let vars = vec![
            ("BRM_OUTPUT_DIR".into(), "/tmp/brm-music".into()),
            ("BRM_DATA_DIR".into(), "/tmp/brm-music/data".into()),
        ];
        assert!(Config::from_pairs(&vars, Some(ModeOverride::Local), false).is_err());
    }
}
