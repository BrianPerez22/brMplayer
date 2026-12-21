mod routes;
mod security;
mod streaming;

use crate::routes::{build_router, AppState};
use crate::security::{AuthService, RateLimiter};
use brm_core::config::ModeOverride;
use brm_core::{Config, RunMode};
use brm_downloader::DownloadManager;
use brm_library::LibraryService;
use brm_rooms::RoomHub;
use brm_storage::Storage;
use std::fs;
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio::sync::broadcast;
use tower_http::cors::{Any, CorsLayer};
use tracing::{error, info, warn};

fn parse_cli_mode() -> Option<ModeOverride> {
    let args: Vec<String> = std::env::args().collect();
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--mode" => {
                if let Some(v) = args.get(i + 1) {
                    return match v.as_str() {
                        "auto" => Some(ModeOverride::Auto),
                        "local" => Some(ModeOverride::Local),
                        "server" => Some(ModeOverride::Server),
                        _ => None,
                    };
                }
            }
            s if s.starts_with("--mode=") => {
                let v = s.trim_start_matches("--mode=");
                return match v {
                    "auto" => Some(ModeOverride::Auto),
                    "local" => Some(ModeOverride::Local),
                    "server" => Some(ModeOverride::Server),
                    _ => None,
                };
            }
            _ => {}
        }
        i += 1;
    }
    None
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        if let Ok(mut sig) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            sig.recv().await;
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {}
        _ = term => {}
    }
    info!("Señal de apagado recibida, cerrando brMplayer…");
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "brmplayer=info,brm_library=info,brm_downloader=info".into()),
        )
        .init();

    let cfg = match Config::from_env(parse_cli_mode()) {
        Ok(c) => c,
        Err(e) => {
            error!("{e}");
            std::process::exit(1);
        }
    };

    if cfg.create_dirs {
        let _ = fs::create_dir_all(&cfg.output_dir);
        let _ = fs::create_dir_all(&cfg.data_dir);
        let _ = fs::create_dir_all(&cfg.temp_dir);
    }

    info!(
        "brMplayer v{} iniciando en modo={} ({})",
        env!("CARGO_PKG_VERSION"),
        cfg.mode.as_str(),
        cfg.mode_reason
    );
    if cfg.mode == RunMode::Server && cfg.using_default_credentials {
        warn!("ADVERTENCIA: usando credenciales por defecto en loopback; define BRM_USER y BRM_PASSWORD antes de exponerlo.");
    }

    let db_path = cfg.data_dir.join("brmplayer.db");
    let storage = match Storage::open(&db_path) {
        Ok(s) => s,
        Err(e) => {
            error!("No se pudo abrir la base de datos {}: {e}", db_path.display());
            std::process::exit(1);
        }
    };

    // Importación automática opcional desde brDownloader legado (si existe store.json y está vacío)
    let legacy_json = cfg.data_dir.join("store.json");
    if legacy_json.exists() {
        if let Ok(n) = storage.import_legacy_brdownloader_json(&legacy_json) {
            if n > 0 {
                info!("Importados {n} registros heredados desde {}", legacy_json.display());
            }
        }
    }

    let (events, _) = broadcast::channel(256);
    let library = Arc::new(LibraryService::new(storage.clone(), &cfg.data_dir, events.clone()));
    if let Err(e) = library.ensure_default_folders(&cfg.music_dirs) {
        warn!("Error registrando carpetas por defecto: {e}");
    }
    let lib_scan = library.clone();
    let _ = tokio::task::spawn_blocking(move || lib_scan.scan_all()).await;

    let _watcher = if cfg.watch_library {
        let dirs = library
            .storage()
            .list_folders()
            .unwrap_or_default()
            .into_iter()
            .filter(|f| f.enabled)
            .map(|f| std::path::PathBuf::from(f.path))
            .collect();
        library.clone().spawn_watcher(dirs)
    } else {
        None
    };

    let lib_cb = library.clone();
    let on_change = Arc::new(move || {
        let l = lib_cb.clone();
        tokio::spawn(async move {
            let _ = tokio::task::spawn_blocking(move || l.scan_all()).await;
        });
    });

    let downloader = DownloadManager::new(cfg.clone(), storage, events.clone(), Some(on_change));
    downloader.start().await;

    let state = AppState {
        config: cfg.clone(),
        library,
        downloader,
        rooms: RoomHub::new(),
        auth: Arc::new(AuthService::new(&cfg)),
        events,
        general_limiter: Arc::new(RateLimiter::new(cfg.rate_limit.window_ms, cfg.rate_limit.general)),
        heavy_limiter: Arc::new(RateLimiter::new(cfg.rate_limit.window_ms, cfg.rate_limit.heavy)),
    };

    let mut app = build_router(state);
    if cfg.mode == RunMode::Local {
        app = app.layer(CorsLayer::new().allow_origin(Any).allow_methods(Any).allow_headers(Any));
    }

    // Socket Unix opcional para clientes locales (Arch Linux / Tauri)
    #[cfg(unix)]
    let unix_task = if let Some(sock_path) = cfg.unix_socket.clone() {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::remove_file(&sock_path);
        match tokio::net::UnixListener::bind(&sock_path) {
            Ok(uds) => {
                let _ = fs::set_permissions(&sock_path, fs::Permissions::from_mode(0o600));
                info!("Escuchando socket local: {}", sock_path.display());
                let uds_app = app.clone();
                let sp = sock_path.clone();
                Some(tokio::spawn(async move {
                    let _ = axum::serve(uds, uds_app)
                        .with_graceful_shutdown(shutdown_signal())
                        .await;
                    let _ = fs::remove_file(sp);
                }))
            }
            Err(e) => {
                warn!("No se pudo abrir socket Unix {}: {e}", sock_path.display());
                None
            }
        }
    } else {
        None
    };

    let addr: SocketAddr = match format!("{}:{}", cfg.host, cfg.port).parse() {
        Ok(a) => a,
        Err(e) => {
            error!("Dirección TCP inválida ({}:{}): {e}", cfg.host, cfg.port);
            std::process::exit(1);
        }
    };

    let listener = match TcpListener::bind(addr).await {
        Ok(l) => l,
        Err(e) => {
            error!("No se pudo enlazar {addr}: {e}");
            std::process::exit(1);
        }
    };
    info!("brMplayer escuchando en http://{addr}/api/v1 (compat: /api/canciones)");

    if let Err(e) = axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
    {
        error!("Error del servidor: {e}");
    }

    #[cfg(unix)]
    if let Some(t) = unix_task {
        t.abort();
    }
}
