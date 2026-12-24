use crate::security::{check_csrf, valid_client_id, AuthService, RateLimiter, SESSION_COOKIE};
use crate::streaming::stream_audio_file;
use axum::body::Body;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, Response, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::IntoResponse;
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use brm_core::{
    now_ms, ApiErrorBody, AppError, CapabilitiesDto, Config, JobTarget, PlaylistRecord,
    SystemEvent,
};
use brm_downloader::DownloadManager;
use brm_library::{mime_for_image, LibraryService};
use brm_rooms::{ClientRoomMsg, RoomHub, ServerRoomMsg};
use futures_util::stream::{self, Stream};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::json;
use std::convert::Infallible;
use std::fs::File;
use std::io::{Cursor, Read, Write};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::broadcast;
use uuid::Uuid;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

#[derive(Clone)]
pub struct AppState {
    pub config: Config,
    pub library: Arc<LibraryService>,
    pub downloader: Arc<DownloadManager>,
    pub rooms: RoomHub,
    pub auth: Arc<AuthService>,
    pub events: broadcast::Sender<SystemEvent>,
    pub general_limiter: Arc<RateLimiter>,
    pub heavy_limiter: Arc<RateLimiter>,
}

fn err_resp(err: AppError) -> Response<Body> {
    let status = StatusCode::from_u16(err.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let body = serde_json::to_string(&ApiErrorBody::from(&err)).unwrap_or_default();
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CACHE_CONTROL, "no-store")
        .body(Body::from(body))
        .unwrap()
}

fn require_auth(state: &AppState, headers: &HeaderMap) -> Result<(), Response<Body>> {
    if !state.config.auth_required() {
        return Ok(());
    }
    if state.auth.is_authenticated(headers) {
        return Ok(());
    }
    Err(err_resp(AppError::unauthorized("Inicia sesión para continuar.")))
}

fn require_csrf(state: &AppState, headers: &HeaderMap) -> Result<(), Response<Body>> {
    if !state.config.auth_required() {
        return Ok(());
    }
    if !check_csrf(headers, &state.config.allowed_origins) {
        return Err(err_resp(AppError::forbidden("csrf_rejected", "Origen no permitido.")));
    }
    Ok(())
}

fn client_key(headers: &HeaderMap) -> String {
    headers
        .get("x-forwarded-for")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(',').next())
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|| "direct".into())
}

fn check_rate(limiter: &RateLimiter, headers: &HeaderMap) -> Result<(), Response<Body>> {
    if limiter.allow(&client_key(headers)) {
        Ok(())
    } else {
        Err(err_resp(AppError::too_many_requests("Demasiadas peticiones. Espera un momento.")))
    }
}

pub fn build_router(state: AppState) -> Router {
    let api = Router::new()
        .route("/health", get(health))
        .route("/capabilities", get(capabilities))
        // Auth
        .route("/auth/login", post(auth_login))
        .route("/auth/logout", post(auth_logout))
        .route("/auth/session", get(auth_session))
        // Library & playback
        .route("/tracks", get(list_tracks))
        .route("/tracks/{id}", get(get_track).patch(rename_track).delete(delete_track))
        .route("/trash", get(list_trash))
        .route("/trash/{id}/restore", post(restore_track))
        .route("/stream/{id}", get(stream_track))
        .route("/cover/{id}", get(cover_track))
        .route("/download", post(download_bundle))
        .route("/library/scan", post(rescan_library))
        // Local folders
        .route("/folders", get(list_folders).post(add_folder))
        .route("/folders/{id}", delete(remove_folder))
        // Playlists, favorites, stats
        .route("/playlists", get(list_playlists).post(upsert_playlist))
        .route("/playlists/{id}", delete(delete_playlist))
        .route("/favorites", get(list_favorites).post(set_favorite))
        .route("/stats", get(list_stats))
        .route("/stats/{id}/play", post(record_play))
        // Downloader (server/local)
        .route("/downloader/status", get(dl_status))
        .route("/downloader/analyze", post(dl_analyze))
        .route("/downloader/jobs", post(dl_create_jobs))
        .route("/downloader/jobs/{id}", get(dl_get_job).delete(dl_cancel_job))
        .route("/downloader/jobs/{id}/decision", post(dl_decision))
        .route("/downloader/queue", get(dl_queue))
        .route("/downloader/history", get(dl_history))
        // Downloader (device public, solo servidor)
        .route("/downloader/device/status", get(dev_status))
        .route("/downloader/device/analyze", post(dev_analyze))
        .route("/downloader/device/jobs", post(dev_create_jobs))
        .route("/downloader/device/jobs/{id}", get(dev_get_job).delete(dev_cancel_job))
        .route("/downloader/device/jobs/{id}/file", get(dev_download_file))
        .route("/downloader/device/queue", get(dev_queue))
        .route("/downloader/device/history", get(dev_history))
        // Live events & rooms
        .route("/events", get(sse_events))
        .route("/rooms/ws", get(rooms_ws));

    Router::new()
        .route("/api/canciones", get(compat_canciones))
        .nest("/api/v1", api)
        .with_state(state)
}

/* ---------- Health & capabilities ---------- */

async fn health() -> impl IntoResponse {
    Json(json!({ "ok": true, "service": "brMplayer", "version": env!("CARGO_PKG_VERSION") }))
}

async fn capabilities(State(state): State<AppState>) -> impl IntoResponse {
    let mut providers: Vec<_> = state.config.providers.iter().copied().collect();
    providers.sort_by_key(|p| p.as_str());
    Json(CapabilitiesDto {
        version: env!("CARGO_PKG_VERSION").to_string(),
        mode: state.config.mode.as_str().to_string(),
        mode_reason: state.config.mode_reason.clone(),
        auth_required: state.config.auth_required(),
        device_downloads: state.config.device_downloads,
        local_folders_editable: state.config.local_folders_editable(),
        rooms_enabled: state.config.rooms_enabled,
        downloader_enabled: true,
        providers,
    })
}

/* ---------- Auth ---------- */

#[derive(Deserialize)]
struct LoginReq {
    username: String,
    password: String,
}

async fn auth_login(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<LoginReq>,
) -> Response<Body> {
    if let Err(r) = require_csrf(&state, &headers) {
        return r;
    }
    match state
        .auth
        .verify_credentials(&body.username, &body.password, &client_key(&headers))
    {
        Ok(true) => {
            let tok = state.auth.create_session_token();
            let is_https = headers
                .get("x-forwarded-proto")
                .and_then(|v| v.to_str().ok())
                .map(|s| s.eq_ignore_ascii_case("https"))
                .unwrap_or(false);
            let secure = if is_https { "; Secure" } else { "" };
            let cookie = format!(
                "{SESSION_COOKIE}={tok}; Path=/; HttpOnly; SameSite=Strict; Max-Age=604800{secure}"
            );
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::SET_COOKIE, cookie)
                .header(header::CACHE_CONTROL, "no-store")
                .body(Body::from(r#"{"authenticated":true}"#))
                .unwrap()
        }
        Ok(false) => err_resp(AppError::unauthorized("Usuario o contraseña incorrectos.")),
        Err(msg) => err_resp(AppError::too_many_requests(msg)),
    }
}

async fn auth_logout(State(state): State<AppState>, headers: HeaderMap) -> Response<Body> {
    if let Err(r) = require_csrf(&state, &headers) {
        return r;
    }
    let cookie = format!("{SESSION_COOKIE}=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0");
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::SET_COOKIE, cookie)
        .body(Body::from(r#"{"authenticated":false}"#))
        .unwrap()
}

async fn auth_session(State(state): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    let authenticated = if state.config.auth_required() {
        state.auth.is_authenticated(&headers)
    } else {
        true
    };
    Json(json!({
        "authenticated": authenticated,
        "authRequired": state.config.auth_required(),
        "mode": state.config.mode.as_str(),
    }))
}

/* ---------- Library & streaming ---------- */

#[derive(Deserialize)]
struct TrackQuery {
    q: Option<String>,
}

async fn compat_canciones(State(state): State<AppState>) -> impl IntoResponse {
    Json(state.library.to_compat_list("/api/v1"))
}

async fn list_tracks(State(state): State<AppState>, Query(q): Query<TrackQuery>) -> impl IntoResponse {
    Json(state.library.list_tracks(q.q.as_deref()))
}

async fn get_track(State(state): State<AppState>, Path(id): Path<String>) -> Response<Body> {
    match state.library.storage().get_track(&id) {
        Ok(Some(t)) => Json(t).into_response(),
        Ok(None) => err_resp(AppError::not_found("not_found", "Canción no encontrada.")),
        Err(e) => err_resp(AppError::Internal(e.to_string())),
    }
}

#[derive(Deserialize)]
struct RenameTrackReq {
    title: String,
}

async fn rename_track(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<RenameTrackReq>,
) -> Response<Body> {
    let title = body.title.trim();
    if title.is_empty() || title.chars().count() > 200 || title.chars().any(char::is_control) {
        return err_resp(AppError::bad_request("invalid_title", "Escribe un título de hasta 200 caracteres."));
    }
    edit_track(state, headers, id, Some(title.to_owned())).await
}

async fn delete_track(State(state): State<AppState>, Path(id): Path<String>, headers: HeaderMap) -> Response<Body> {
    edit_track(state, headers, id, None).await
}

async fn edit_track(state: AppState, headers: HeaderMap, id: String, title: Option<String>) -> Response<Body> {
    if let Err(response) = require_library_session(&state, &headers) {
        return response;
    }
    match tokio::task::spawn_blocking(move || state.library.edit_track(&id, title.as_deref())).await {
        Ok(Ok(())) => Json(json!({ "ok": true })).into_response(),
        Ok(Err(error)) => err_resp(error),
        Err(error) => err_resp(AppError::Internal(error.to_string())),
    }
}

fn require_library_session(state: &AppState, headers: &HeaderMap) -> Result<(), Response<Body>> {
    if state.config.using_default_credentials || !state.auth.is_authenticated(headers) {
        return Err(err_resp(AppError::unauthorized("Inicia sesión con las credenciales configuradas en el servidor.")));
    }
    require_csrf(state, headers)
}

async fn list_trash(State(state): State<AppState>, headers: HeaderMap) -> Response<Body> {
    if let Err(response) = require_library_session(&state, &headers) {
        return response;
    }
    match tokio::task::spawn_blocking(move || state.library.list_trash()).await {
        Ok(Ok(entries)) => Json(entries).into_response(),
        Ok(Err(error)) => err_resp(error),
        Err(error) => err_resp(AppError::Internal(error.to_string())),
    }
}

async fn restore_track(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Response<Body> {
    if let Err(response) = require_library_session(&state, &headers) {
        return response;
    }
    match tokio::task::spawn_blocking(move || state.library.restore_track(id)).await {
        Ok(Ok(())) => Json(json!({ "ok": true })).into_response(),
        Ok(Err(error)) => err_resp(error),
        Err(error) => err_resp(AppError::Internal(error.to_string())),
    }
}

async fn stream_track(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response<Body> {
    let Some(track) = state.library.storage().get_track(&id).ok().flatten() else {
        return err_resp(AppError::not_found("not_found", "Canción no encontrada."));
    };
    stream_audio_file(std::path::Path::new(&track.path), &headers, None).await
}

async fn cover_track(State(state): State<AppState>, Path(id): Path<String>) -> Response<Body> {
    let Some(track) = state.library.storage().get_track(&id).ok().flatten() else {
        return err_resp(AppError::not_found("not_found", "Canción no encontrada."));
    };
    let Some(hash) = track.cover_hash.as_deref() else {
        return err_resp(AppError::not_found("no_cover", "Sin carátula."));
    };
    let Some(path) = state.library.cover_path(hash) else {
        return err_resp(AppError::not_found("no_cover", "Sin carátula."));
    };
    match tokio::fs::read(&path).await {
        Ok(bytes) => Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, mime_for_image(&path))
            .header(header::CACHE_CONTROL, "public, max-age=86400")
            .body(Body::from(bytes))
            .unwrap(),
        Err(_) => err_resp(AppError::not_found("no_cover", "Sin carátula.")),
    }
}

#[derive(Deserialize)]
struct BundleReq {
    ids: Vec<String>,
}

async fn download_bundle(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<BundleReq>,
) -> Response<Body> {
    if let Err(r) = check_rate(&state.general_limiter, &headers) {
        return r;
    }
    if body.ids.is_empty() || body.ids.len() > 200 {
        return err_resp(AppError::bad_request("invalid_ids", "Selecciona entre 1 y 200 canciones."));
    }
    if body.ids.len() == 1 {
        let Some(track) = state.library.storage().get_track(&body.ids[0]).ok().flatten() else {
            return err_resp(AppError::not_found("not_found", "Canción no encontrada."));
        };
        return stream_audio_file(std::path::Path::new(&track.path), &headers, Some(&track.filename)).await;
    }

    let mut files = Vec::new();
    for id in &body.ids {
        if let Some(t) = state.library.storage().get_track(id).ok().flatten() {
            files.push((t.filename, PathBuf::from(t.path)));
        }
    }
    if files.is_empty() {
        return err_resp(AppError::not_found("not_found", "Ninguna canción encontrada."));
    }

    let built = tokio::task::spawn_blocking(move || -> Result<Vec<u8>, std::io::Error> {
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut zip = ZipWriter::new(&mut cursor);
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
            let mut buf = Vec::new();
            for (name, path) in files {
                if let Ok(mut f) = File::open(path) {
                    buf.clear();
                    if f.read_to_end(&mut buf).is_ok() && zip.start_file(name, opts).is_ok() {
                        let _ = zip.write_all(&buf);
                    }
                }
            }
            zip.finish()?;
        }
        Ok(cursor.into_inner())
    })
    .await;

    match built {
        Ok(Ok(bytes)) => Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "application/zip")
            .header(header::CONTENT_DISPOSITION, HeaderValue::from_static("attachment; filename=\"brmplayer-seleccion.zip\""))
            .header(header::CONTENT_LENGTH, bytes.len().to_string())
            .body(Body::from(bytes))
            .unwrap(),
        _ => err_resp(AppError::Internal("No se pudo generar el ZIP.".into())),
    }
}

async fn rescan_library(State(state): State<AppState>, headers: HeaderMap) -> Response<Body> {
    if let Err(r) = require_auth(&state, &headers) {
        return r;
    }
    let lib = state.library.clone();
    match tokio::task::spawn_blocking(move || lib.scan_all()).await {
        Ok(Ok(total)) => Json(json!({ "ok": true, "total": total })).into_response(),
        Ok(Err(e)) => err_resp(AppError::Internal(e)),
        Err(e) => err_resp(AppError::Internal(e.to_string())),
    }
}

/* ---------- Folders (solo modo local) ---------- */

#[derive(Deserialize)]
struct FolderReq {
    path: String,
    label: Option<String>,
}

async fn list_folders(State(state): State<AppState>, headers: HeaderMap) -> Response<Body> {
    if let Err(r) = require_auth(&state, &headers) {
        return r;
    }
    match state.library.storage().list_folders() {
        Ok(f) => Json(f).into_response(),
        Err(e) => err_resp(AppError::Internal(e.to_string())),
    }
}

fn expand_local_path(raw: &str) -> PathBuf {
    let trimmed = raw.trim().trim_matches('"').trim_matches('\'');
    let unprefixed = trimmed.strip_prefix("file://").unwrap_or(trimmed);
    if unprefixed == "~" {
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home);
        }
    }
    if let Some(rest) = unprefixed.strip_prefix("~/") {
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home).join(rest);
        }
    }
    PathBuf::from(unprefixed)
}

async fn add_folder(
    State(state): State<AppState>,
    Json(body): Json<FolderReq>,
) -> Response<Body> {
    if !state.config.local_folders_editable() {
        return err_resp(AppError::forbidden("local_only", "Solo disponible en modo local."));
    }
    let p = expand_local_path(&body.path);
    if !p.is_absolute() || !p.is_dir() {
        return err_resp(AppError::bad_request(
            "invalid_folder",
            format!("La carpeta no existe o no es una ruta absoluta: {}", p.display()),
        ));
    }
    match state.library.storage().upsert_folder(&p, body.label.as_deref()) {
        Ok(rec) => {
            let lib = state.library.clone();
            let total = tokio::task::spawn_blocking(move || lib.scan_all())
                .await
                .ok()
                .and_then(Result::ok)
                .unwrap_or(0);
            Json(json!({ "folder": rec, "total": total })).into_response()
        }
        Err(e) => err_resp(AppError::Internal(e.to_string())),
    }
}

async fn remove_folder(State(state): State<AppState>, Path(id): Path<String>) -> Response<Body> {
    if !state.config.local_folders_editable() {
        return err_resp(AppError::forbidden("local_only", "Solo disponible en modo local."));
    }
    match state.library.storage().delete_folder(&id) {
        Ok(true) => Json(json!({ "ok": true })).into_response(),
        Ok(false) => err_resp(AppError::not_found("not_found", "Carpeta no encontrada.")),
        Err(e) => err_resp(AppError::Internal(e.to_string())),
    }
}

/* ---------- Playlists, favorites & stats ---------- */

async fn list_playlists(State(state): State<AppState>) -> impl IntoResponse {
    Json(state.library.storage().list_playlists().unwrap_or_default())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PlaylistReq {
    id: Option<String>,
    name: String,
    track_ids: Vec<String>,
}

async fn upsert_playlist(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<PlaylistReq>,
) -> Response<Body> {
    if let Err(r) = require_auth(&state, &headers) {
        return r;
    }
    let name = body.name.trim();
    if name.is_empty() || name.len() > 120 {
        return err_resp(AppError::bad_request("invalid_name", "Nombre de playlist inválido."));
    }
    let now = now_ms();
    let rec = PlaylistRecord {
        id: body.id.unwrap_or_else(|| Uuid::new_v4().to_string()),
        name: name.to_string(),
        track_ids: body.track_ids,
        created_at: now,
        updated_at: now,
    };
    match state.library.storage().save_playlist(&rec) {
        Ok(()) => Json(rec).into_response(),
        Err(e) => err_resp(AppError::Internal(e.to_string())),
    }
}

async fn delete_playlist(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response<Body> {
    if let Err(r) = require_auth(&state, &headers) {
        return r;
    }
    match state.library.storage().delete_playlist(&id) {
        Ok(true) => Json(json!({ "ok": true })).into_response(),
        Ok(false) => err_resp(AppError::not_found("not_found", "Playlist no encontrada.")),
        Err(e) => err_resp(AppError::Internal(e.to_string())),
    }
}

async fn list_favorites(State(state): State<AppState>) -> impl IntoResponse {
    Json(state.library.storage().list_favorites().unwrap_or_default())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FavReq {
    track_id: String,
    favorite: bool,
}

async fn set_favorite(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<FavReq>,
) -> Response<Body> {
    if let Err(r) = require_auth(&state, &headers) {
        return r;
    }
    match state.library.storage().set_favorite(&body.track_id, body.favorite) {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => err_resp(AppError::Internal(e.to_string())),
    }
}

async fn list_stats(State(state): State<AppState>) -> impl IntoResponse {
    Json(state.library.storage().list_stats().unwrap_or_default())
}

async fn record_play(State(state): State<AppState>, Path(id): Path<String>) -> Response<Body> {
    match state.library.storage().record_play(&id) {
        Ok(st) => Json(st).into_response(),
        Err(e) => err_resp(AppError::Internal(e.to_string())),
    }
}

/* ---------- Downloader (server / local) ---------- */

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AnalyzeReq {
    url: Option<String>,
    related_to: Option<Uuid>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateJobsReq {
    analysis_id: Uuid,
    entry_ids: Vec<String>,
    #[serde(default)]
    acknowledge_radio: bool,
}

#[derive(Deserialize)]
struct DecisionReq {
    action: String,
}

#[derive(Deserialize)]
struct HistoryQuery {
    limit: Option<usize>,
    before: Option<i64>,
}

async fn dl_status(State(state): State<AppState>, headers: HeaderMap) -> Response<Body> {
    if let Err(r) = require_auth(&state, &headers) {
        return r;
    }
    let tools = state.downloader.tools_status().await;
    let queue_len = state.downloader.queue(JobTarget::Server, None).await.len();
    Json(json!({
        "ok": true,
        "mode": state.config.mode.as_str(),
        "tools": tools,
        "queueLength": queue_len,
        "limits": {
            "maxConcurrent": state.config.max_concurrent,
            "maxQueue": state.config.max_queue,
            "maxPlaylistItems": state.config.max_playlist_items,
            "maxFileSizeMb": state.config.max_file_size_mb,
        }
    }))
    .into_response()
}

async fn dl_analyze(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<AnalyzeReq>,
) -> Response<Body> {
    if let Err(r) = require_auth(&state, &headers) {
        return r;
    }
    if let Err(r) = require_csrf(&state, &headers) {
        return r;
    }
    if let Err(r) = check_rate(&state.heavy_limiter, &headers) {
        return r;
    }
    match state
        .downloader
        .analyze(body.url.as_deref(), body.related_to, JobTarget::Server, None)
        .await
    {
        Ok(dto) => Json(dto).into_response(),
        Err(e) => err_resp(e),
    }
}

async fn dl_create_jobs(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<CreateJobsReq>,
) -> Response<Body> {
    if let Err(r) = require_auth(&state, &headers) {
        return r;
    }
    if let Err(r) = require_csrf(&state, &headers) {
        return r;
    }
    if let Err(r) = check_rate(&state.heavy_limiter, &headers) {
        return r;
    }
    match state
        .downloader
        .create_jobs(
            body.analysis_id,
            &body.entry_ids,
            body.acknowledge_radio,
            JobTarget::Server,
            None,
        )
        .await
    {
        Ok(jobs) => (StatusCode::CREATED, Json(json!({ "jobs": jobs }))).into_response(),
        Err(e) => err_resp(e),
    }
}

async fn dl_get_job(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Response<Body> {
    if let Err(r) = require_auth(&state, &headers) {
        return r;
    }
    match state.downloader.get_job(id, JobTarget::Server, None).await {
        Some(j) => Json(j).into_response(),
        None => err_resp(AppError::not_found("not_found", "Trabajo no encontrado.")),
    }
}

async fn dl_cancel_job(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Response<Body> {
    if let Err(r) = require_auth(&state, &headers) {
        return r;
    }
    if let Err(r) = require_csrf(&state, &headers) {
        return r;
    }
    match state.downloader.cancel_job(id, JobTarget::Server, None).await {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => err_resp(e),
    }
}

async fn dl_decision(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(body): Json<DecisionReq>,
) -> Response<Body> {
    if let Err(r) = require_auth(&state, &headers) {
        return r;
    }
    if let Err(r) = require_csrf(&state, &headers) {
        return r;
    }
    match state.downloader.resolve_decision(id, &body.action).await {
        Ok(j) => Json(j).into_response(),
        Err(e) => err_resp(e),
    }
}

async fn dl_queue(State(state): State<AppState>, headers: HeaderMap) -> Response<Body> {
    if let Err(r) = require_auth(&state, &headers) {
        return r;
    }
    Json(json!({ "jobs": state.downloader.queue(JobTarget::Server, None).await })).into_response()
}

async fn dl_history(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<HistoryQuery>,
) -> Response<Body> {
    if let Err(r) = require_auth(&state, &headers) {
        return r;
    }
    let items = state
        .downloader
        .history(JobTarget::Server, None, q.limit.unwrap_or(50), q.before);
    Json(json!({ "jobs": items })).into_response()
}

/* ---------- Downloader (device public, server mode only) ---------- */

fn ensure_device_enabled(state: &AppState) -> Result<(), Response<Body>> {
    if !state.config.device_downloads {
        return Err(err_resp(AppError::not_found("device_disabled", "Descargas al dispositivo desactivadas.")));
    }
    Ok(())
}

async fn dev_status(State(state): State<AppState>) -> Response<Body> {
    if let Err(r) = ensure_device_enabled(&state) {
        return r;
    }
    Json(json!({ "ok": true, "deviceDownloads": true })).into_response()
}

async fn dev_analyze(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<AnalyzeReq>,
) -> Response<Body> {
    if let Err(r) = ensure_device_enabled(&state) {
        return r;
    }
    if let Err(r) = require_csrf(&state, &headers) {
        return r;
    }
    if let Err(r) = check_rate(&state.heavy_limiter, &headers) {
        return r;
    }
    let Some(cid) = valid_client_id(&headers) else {
        return err_resp(AppError::bad_request("missing_client", "Cabecera X-Brdl-Client inválida."));
    };
    match state
        .downloader
        .analyze(body.url.as_deref(), body.related_to, JobTarget::Device, Some(cid))
        .await
    {
        Ok(dto) => Json(dto).into_response(),
        Err(e) => err_resp(e),
    }
}

async fn dev_create_jobs(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<CreateJobsReq>,
) -> Response<Body> {
    if let Err(r) = ensure_device_enabled(&state) {
        return r;
    }
    if let Err(r) = require_csrf(&state, &headers) {
        return r;
    }
    if let Err(r) = check_rate(&state.heavy_limiter, &headers) {
        return r;
    }
    let Some(cid) = valid_client_id(&headers) else {
        return err_resp(AppError::bad_request("missing_client", "Cabecera X-Brdl-Client inválida."));
    };
    match state
        .downloader
        .create_jobs(
            body.analysis_id,
            &body.entry_ids,
            body.acknowledge_radio,
            JobTarget::Device,
            Some(cid),
        )
        .await
    {
        Ok(jobs) => (StatusCode::CREATED, Json(json!({ "jobs": jobs }))).into_response(),
        Err(e) => err_resp(e),
    }
}

async fn dev_get_job(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Response<Body> {
    if let Err(r) = ensure_device_enabled(&state) {
        return r;
    }
    let Some(cid) = valid_client_id(&headers) else {
        return err_resp(AppError::bad_request("missing_client", "Cabecera X-Brdl-Client inválida."));
    };
    match state.downloader.get_job(id, JobTarget::Device, Some(&cid)).await {
        Some(j) => Json(j).into_response(),
        None => err_resp(AppError::not_found("not_found", "Trabajo no encontrado.")),
    }
}

async fn dev_cancel_job(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Response<Body> {
    if let Err(r) = ensure_device_enabled(&state) {
        return r;
    }
    let Some(cid) = valid_client_id(&headers) else {
        return err_resp(AppError::bad_request("missing_client", "Cabecera X-Brdl-Client inválida."));
    };
    match state.downloader.cancel_job(id, JobTarget::Device, Some(&cid)).await {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => err_resp(e),
    }
}

async fn dev_queue(State(state): State<AppState>, headers: HeaderMap) -> Response<Body> {
    if let Err(r) = ensure_device_enabled(&state) {
        return r;
    }
    let Some(cid) = valid_client_id(&headers) else {
        return err_resp(AppError::bad_request("missing_client", "Cabecera X-Brdl-Client inválida."));
    };
    Json(json!({ "jobs": state.downloader.queue(JobTarget::Device, Some(&cid)).await })).into_response()
}

async fn dev_history(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<HistoryQuery>,
) -> Response<Body> {
    if let Err(r) = ensure_device_enabled(&state) {
        return r;
    }
    let Some(cid) = valid_client_id(&headers) else {
        return err_resp(AppError::bad_request("missing_client", "Cabecera X-Brdl-Client inválida."));
    };
    let items = state
        .downloader
        .history(JobTarget::Device, Some(&cid), q.limit.unwrap_or(50), q.before);
    Json(json!({ "jobs": items })).into_response()
}

#[derive(Deserialize)]
struct KeyQuery {
    k: String,
}

async fn dev_download_file(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Query(q): Query<KeyQuery>,
) -> Response<Body> {
    if let Err(r) = ensure_device_enabled(&state) {
        return r;
    }
    let (file, name) = match state.downloader.take_device_file(id, &q.k).await {
        Ok(pair) => pair,
        Err(e) => return err_resp(e),
    };
    let resp = stream_audio_file(&file, &headers, Some(&name)).await;
    if resp.status() == StatusCode::OK {
        let dl = state.downloader.clone();
        tokio::spawn(async move {
            dl.mark_device_delivered(id).await;
        });
    }
    resp
}

/* ---------- SSE Events ---------- */

async fn sse_events(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, Response<Body>> {
    require_auth(&state, &headers)?;
    let rx = state.events.subscribe();
    let stream = stream::unfold(rx, |mut rx| async move {
        loop {
            match rx.recv().await {
                Ok(ev) => {
                    let data = serde_json::to_string(&ev).unwrap_or_default();
                    return Some((Ok(Event::default().event("message").data(data)), rx));
                }
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    });
    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}

/* ---------- Rooms WebSocket ---------- */

async fn rooms_ws(
    State(state): State<AppState>,
    ws: WebSocketUpgrade,
) -> Response<Body> {
    if !state.config.rooms_enabled {
        return err_resp(AppError::not_found("rooms_disabled", "Las salas están desactivadas."));
    }
    ws.on_upgrade(move |socket| handle_room_socket(socket, state.rooms))
}

async fn handle_room_socket(socket: WebSocket, hub: RoomHub) {
    let (mut sender, mut receiver) = socket.split();
    let mut active_room: Option<(String, String)> = None;
    let mut room_rx: Option<broadcast::Receiver<ServerRoomMsg>> = None;

    loop {
        tokio::select! {
            msg_res = receiver.next() => {
                let Some(Ok(Message::Text(text))) = msg_res else {
                    break;
                };
                let Ok(cmd) = serde_json::from_str::<ClientRoomMsg>(&text) else {
                    let err = ServerRoomMsg::Error { message: "Mensaje inválido.".into() };
                    let _ = sender.send(Message::Text(serde_json::to_string(&err).unwrap().into())).await;
                    continue;
                };
                match cmd {
                    ClientRoomMsg::Create { name } => {
                        if let Some((c, m)) = active_room.take() {
                            hub.leave_room(&c, &m).await;
                        }
                        let (code, mid, rx, joined) = hub.create_room(name).await;
                        active_room = Some((code, mid));
                        room_rx = Some(rx);
                        let _ = sender.send(Message::Text(serde_json::to_string(&joined).unwrap().into())).await;
                    }
                    ClientRoomMsg::Join { code, name } => {
                        if let Some((c, m)) = active_room.take() {
                            hub.leave_room(&c, &m).await;
                        }
                        match hub.join_room(&code, name).await {
                            Ok((c, mid, rx, joined)) => {
                                active_room = Some((c, mid));
                                room_rx = Some(rx);
                                let _ = sender.send(Message::Text(serde_json::to_string(&joined).unwrap().into())).await;
                            }
                            Err(msg) => {
                                let err = ServerRoomMsg::Error { message: msg };
                                let _ = sender.send(Message::Text(serde_json::to_string(&err).unwrap().into())).await;
                            }
                        }
                    }
                    ClientRoomMsg::Leave => {
                        if let Some((c, m)) = active_room.take() {
                            hub.leave_room(&c, &m).await;
                        }
                        room_rx = None;
                    }
                    ClientRoomMsg::Ping { t } => {
                        let pong = ServerRoomMsg::Pong { t, server_ms: now_ms() };
                        let _ = sender.send(Message::Text(serde_json::to_string(&pong).unwrap().into())).await;
                    }
                    ClientRoomMsg::State { state } => {
                        if let Some((ref c, ref m)) = active_room {
                            hub.update_state(c, m, state).await;
                        }
                    }
                    ClientRoomMsg::Cmd { action, payload } => {
                        if let Some((ref c, ref m)) = active_room {
                            hub.relay_cmd(c, m, action, payload).await;
                        }
                    }
                }
            }
            ev = async {
                match room_rx.as_mut() {
                    Some(rx) => rx.recv().await.ok(),
                    None => std::future::pending().await,
                }
            } => {
                if let Some(srv_msg) = ev {
                    let closed = matches!(srv_msg, ServerRoomMsg::Closed { .. });
                    if let Ok(json) = serde_json::to_string(&srv_msg) {
                        if sender.send(Message::Text(json.into())).await.is_err() {
                            break;
                        }
                    }
                    if closed {
                        active_room = None;
                        room_rx = None;
                    }
                }
            }
        }
    }

    if let Some((c, m)) = active_room {
        hub.leave_room(&c, &m).await;
    }
}
