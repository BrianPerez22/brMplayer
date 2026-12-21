use crate::filenames::{alt_name, build_base_name, normalize_for_match, safe_join};
use crate::net_guard::assert_public_host;
use crate::url_policy::{parse_entry_url, parse_link, youtube_watch_url};
use crate::ytdlp::{
    build_analyze_args, build_download_args, classify_failure, parse_analyze_output,
    parse_progress_line, run_command_streaming, tool_version, ProgressEvent,
};
use brm_core::{
    now_ms, AppError, Collision, CollisionType, Config, FailureCode, JobDto, JobError, JobGroup,
    JobProgress, JobRecord, JobResolution, JobState, JobTarget, LinkKind, ProgressStage,
    ProviderId, SystemEvent,
};
use brm_storage::Storage;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use subtle::ConstantTimeEq;
use tokio::sync::{broadcast, watch, Mutex, Semaphore};
use tracing::{info, warn};
use uuid::Uuid;

const ANALYSIS_TTL_MS: i64 = 15 * 60 * 1000;
const MAX_ANALYSES: usize = 64;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AnalysisEntryDto {
    pub id: String,
    pub title: String,
    pub artist: Option<String>,
    pub duration_sec: Option<f64>,
    pub selected_by_default: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelatedListDto {
    pub kind: LinkKind,
    pub label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AnalysisDto {
    pub analysis_id: Uuid,
    pub provider: ProviderId,
    pub kind: LinkKind,
    pub display_url: String,
    pub title: Option<String>,
    pub entries: Vec<AnalysisEntryDto>,
    pub truncated: bool,
    pub requires_radio_ack: bool,
    pub warnings: Vec<String>,
    pub related: Option<RelatedListDto>,
}

struct StoredEntry {
    id: String,
    canonical_url: String,
    display_url: String,
    title: String,
    artist: Option<String>,
    duration_sec: Option<f64>,
    membership_verified: Option<bool>,
}

struct StoredAnalysis {
    id: Uuid,
    provider: ProviderId,
    kind: LinkKind,
    title: Option<String>,
    target: JobTarget,
    owner_id: Option<String>,
    entries: Vec<StoredEntry>,
    related_url: Option<String>,
    expires_at: i64,
    used: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolsStatus {
    pub ytdlp: Option<String>,
    pub ffmpeg: Option<String>,
    pub deno: Option<String>,
    pub ready: bool,
}

fn random_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    rand::thread_rng().fill_bytes(&mut buf);
    hex::encode(buf)
}

fn sha256_file(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

fn is_valid_mp3(path: &Path) -> bool {
    let Ok(mut f) = File::open(path) else { return false };
    let Ok(meta) = f.metadata() else { return false };
    if meta.len() < 128 {
        return false;
    }
    let mut hdr = [0u8; 3];
    if f.read_exact(&mut hdr).is_err() {
        return false;
    }
    &hdr == b"ID3" || (hdr[0] == 0xFF && (hdr[1] & 0xE0) == 0xE0)
}

/// Publica `src` en `dst` sin sobrescribir jamás un archivo existente.
fn publish_exclusive(src: &Path, dst: &Path) -> io::Result<()> {
    match fs::hard_link(src, dst) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Err(e),
        Err(_) => {
            let mut reader = File::open(src)?;
            let mut writer = OpenOptions::new().write(true).create_new(true).open(dst)?;
            io::copy(&mut reader, &mut writer)?;
            writer.sync_all()?;
            Ok(())
        }
    }
}

fn detect_collisions(output_dir: &Path, base: &str, src_path: &Path) -> Vec<Collision> {
    let mut out = Vec::new();
    let exact_name = format!("{base}.mp3");
    if output_dir.join(&exact_name).exists() {
        out.push(Collision {
            kind: CollisionType::ExactName,
            name: exact_name,
        });
    }
    let target_norm = normalize_for_match(base);
    let src_hash = sha256_file(src_path).ok();
    let src_size = fs::metadata(src_path).ok().map(|m| m.len());

    if let Ok(entries) = fs::read_dir(output_dir) {
        for e in entries.flatten() {
            if out.len() >= 10 {
                break;
            }
            let p = e.path();
            if !p.is_file() {
                continue;
            }
            let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name.starts_with('.') {
                continue;
            }
            let ext = p.extension().and_then(|s| s.to_str()).unwrap_or("").to_ascii_lowercase();
            if ext != "mp3" {
                continue;
            }
            if out.iter().any(|c| c.name == name) {
                continue;
            }
            let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("");
            if !target_norm.is_empty() && normalize_for_match(stem) == target_norm {
                out.push(Collision {
                    kind: CollisionType::SimilarName,
                    name: name.to_string(),
                });
                continue;
            }
            if let (Some(sh), Some(ss)) = (&src_hash, src_size) {
                if p.metadata().ok().map(|m| m.len()) == Some(ss) {
                    if let Ok(eh) = sha256_file(&p) {
                        if &eh == sh {
                            out.push(Collision {
                                kind: CollisionType::SameContent,
                                name: name.to_string(),
                            });
                        }
                    }
                }
            }
        }
    }
    out
}

pub struct DownloadManager {
    config: Config,
    storage: Storage,
    events: broadcast::Sender<SystemEvent>,
    jobs: Mutex<HashMap<Uuid, JobRecord>>,
    analyses: Mutex<HashMap<Uuid, StoredAnalysis>>,
    cancels: Mutex<HashMap<Uuid, watch::Sender<bool>>>,
    semaphore: Arc<Semaphore>,
    on_library_change: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl DownloadManager {
    pub fn new(
        config: Config,
        storage: Storage,
        events: broadcast::Sender<SystemEvent>,
        on_library_change: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Arc<Self> {
        let _ = fs::create_dir_all(&config.temp_dir);
        let mgr = Arc::new(Self {
            semaphore: Arc::new(Semaphore::new(config.max_concurrent)),
            config,
            storage,
            events,
            jobs: Mutex::new(HashMap::new()),
            analyses: Mutex::new(HashMap::new()),
            cancels: Mutex::new(HashMap::new()),
            on_library_change,
        });
        mgr
    }

    pub async fn start(self: &Arc<Self>) {
        let active = self.storage.load_active_jobs().unwrap_or_default();
        let mut to_resume = Vec::new();
        {
            let mut map = self.jobs.lock().await;
            for mut job in active {
                match job.state {
                    JobState::Downloading | JobState::Processing => {
                        job.state = JobState::Failed;
                        job.finished_at = Some(now_ms());
                        job.error = Some(JobError {
                            code: FailureCode::Interrupted.as_str().into(),
                            message: "La descarga se interrumpió al reiniciar el servicio.".into(),
                        });
                        job.scrub_secrets();
                        let _ = self.storage.save_job(&job);
                    }
                    JobState::Queued | JobState::Pending => {
                        if self.config.resume_queued && !job.url.is_empty() {
                            job.state = JobState::Queued;
                            to_resume.push(job.id);
                            map.insert(job.id, job);
                        } else {
                            job.state = JobState::Cancelled;
                            job.finished_at = Some(now_ms());
                            job.scrub_secrets();
                            let _ = self.storage.save_job(&job);
                        }
                    }
                    JobState::NeedsDecision | JobState::Ready => {
                        let tmp = self.job_dir(job.id);
                        let valid = job
                            .temp_file
                            .as_ref()
                            .map(|f| tmp.join(f).exists())
                            .unwrap_or(false);
                        if valid {
                            map.insert(job.id, job);
                        } else {
                            job.state = JobState::Failed;
                            job.finished_at = Some(now_ms());
                            job.error = Some(JobError {
                                code: FailureCode::CollisionExpired.as_str().into(),
                                message: "El archivo temporal ya no está disponible.".into(),
                            });
                            job.scrub_secrets();
                            let _ = self.storage.save_job(&job);
                        }
                    }
                    _ => {}
                }
            }
        }
        for id in to_resume {
            self.spawn_worker(id);
        }
        let this = self.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(60));
            loop {
                interval.tick().await;
                this.cleanup_expired().await;
            }
        });
    }

    fn job_dir(&self, id: Uuid) -> PathBuf {
        self.config.temp_dir.join(id.to_string())
    }

    fn emit_job(&self, job: &JobRecord) {
        let _ = self
            .events
            .send(SystemEvent::JobUpdated(job.to_dto("/api/v1")));
    }

    pub async fn tools_status(&self) -> ToolsStatus {
        let ytdlp = tool_version(&self.config.ytdlp_path).await;
        let ffmpeg = tool_version(&self.config.ffmpeg_path).await;
        let deno = tool_version(&self.config.deno_path).await;
        let ready = ytdlp.is_some() && ffmpeg.is_some();
        ToolsStatus {
            ytdlp,
            ffmpeg,
            deno,
            ready,
        }
    }

    pub async fn analyze(
        &self,
        url_input: Option<&str>,
        related_to: Option<Uuid>,
        target: JobTarget,
        owner_id: Option<String>,
    ) -> Result<AnalysisDto, AppError> {
        let raw_url = if let Some(rel_id) = related_to {
            let map = self.analyses.lock().await;
            let prev = map
                .get(&rel_id)
                .ok_or_else(|| AppError::gone("analysis_expired", "El análisis anterior ya caducó."))?;
            if prev.target != target || prev.owner_id != owner_id {
                return Err(AppError::not_found("not_found", "Análisis no encontrado."));
            }
            prev.related_url
                .clone()
                .ok_or_else(|| AppError::bad_request("no_related", "Este enlace no tiene lista relacionada."))?
        } else {
            url_input
                .ok_or_else(|| AppError::bad_request("missing_url", "Debes enviar un enlace."))?
                .to_string()
        };

        let parsed = parse_link(&raw_url, &self.config.providers)?;
        assert_public_host(&parsed.host).await?;

        let is_list = parsed.kind != LinkKind::Track;
        let args = build_analyze_args(&self.config, &parsed.canonical_url, is_list);
        let out = run_command_streaming(
            &self.config.ytdlp_path,
            &args,
            self.config.analyze_timeout_ms,
            None,
            |_| {},
        )
        .await
        .map_err(|e| AppError::http(502, "ytdlp_missing", e))?;

        if out.timed_out {
            return Err(AppError::http(504, "timeout", "El análisis tardó demasiado."));
        }
        if out.exit_code != Some(0) && out.stdout.is_empty() {
            let (code, msg) = classify_failure(&out.stderr, out.exit_code);
            return Err(AppError::http(422, code.as_str(), msg));
        }

        let (raw_entries, _malformed) = parse_analyze_output(&out.stdout);
        if raw_entries.is_empty() {
            return Err(AppError::unprocessable("empty_analysis", "No se encontraron canciones en este enlace."));
        }

        let truncated = raw_entries.len() > self.config.max_playlist_items;
        let mut stored_entries = Vec::new();
        let mut dto_entries = Vec::new();
        let mut warnings = parsed.warnings.clone();
        let mut list_title: Option<String> = None;

        for (i, e) in raw_entries
            .into_iter()
            .take(self.config.max_playlist_items)
            .enumerate()
        {
            if list_title.is_none() {
                list_title = e.playlist_title.clone();
            }
            let candidate_url = e
                .webpage_url
                .clone()
                .or_else(|| e.url.clone())
                .or_else(|| youtube_watch_url(parsed.provider, &e.id));
            let Some(cand) = candidate_url else { continue };
            let Some(ep) = parse_entry_url(&cand, &self.config.providers) else { continue };
            if ep.provider != parsed.provider {
                continue;
            }
            let verified = if is_list {
                match (&parsed.list_id, &e.playlist_id) {
                    (Some(a), Some(b)) => Some(a == b),
                    _ => None,
                }
            } else {
                Some(true)
            };
            let title = e.title.unwrap_or_else(|| e.id.clone());
            let artist = e.artist.or(e.uploader);
            let entry_id = format!("e{i}");
            dto_entries.push(AnalysisEntryDto {
                id: entry_id.clone(),
                title: title.clone(),
                artist: artist.clone(),
                duration_sec: e.duration_sec,
                selected_by_default: true,
            });
            stored_entries.push(StoredEntry {
                id: entry_id,
                canonical_url: ep.canonical_url,
                display_url: ep.display_url,
                title,
                artist,
                duration_sec: e.duration_sec,
                membership_verified: verified,
            });
        }

        if stored_entries.is_empty() {
            return Err(AppError::unprocessable("no_valid_entries", "No se encontraron canciones válidas del proveedor permitido."));
        }
        if truncated {
            warnings.push(format!(
                "La lista supera el máximo configurado ({}). Se muestran solo las primeras.",
                self.config.max_playlist_items
            ));
        }

        let analysis_id = Uuid::new_v4();
        let related_dto = parsed.related.as_ref().map(|r| RelatedListDto {
            kind: r.kind,
            label: match r.kind {
                LinkKind::Album => "Álbum relacionado".into(),
                LinkKind::Radio => "Mix / radio relacionada".into(),
                _ => "Lista relacionada".into(),
            },
        });
        let related_url = parsed.related.as_ref().map(|r| r.canonical_url.clone());

        let dto = AnalysisDto {
            analysis_id,
            provider: parsed.provider,
            kind: parsed.kind,
            display_url: parsed.display_url,
            title: list_title.clone(),
            entries: dto_entries,
            truncated,
            requires_radio_ack: parsed.kind == LinkKind::Radio,
            warnings,
            related: related_dto,
        };

        let mut map = self.analyses.lock().await;
        let now = now_ms();
        map.retain(|_, a| a.expires_at > now && !a.used);
        if map.len() >= MAX_ANALYSES {
            if let Some(oldest) = map.values().min_by_key(|a| a.expires_at).map(|a| a.id) {
                map.remove(&oldest);
            }
        }
        map.insert(
            analysis_id,
            StoredAnalysis {
                id: analysis_id,
                provider: parsed.provider,
                kind: parsed.kind,
                title: list_title,
                target,
                owner_id,
                entries: stored_entries,
                related_url,
                expires_at: now + ANALYSIS_TTL_MS,
                used: false,
            },
        );
        Ok(dto)
    }

    pub async fn create_jobs(
        self: &Arc<Self>,
        analysis_id: Uuid,
        entry_ids: &[String],
        acknowledge_radio: bool,
        target: JobTarget,
        owner_id: Option<String>,
    ) -> Result<Vec<JobDto>, AppError> {
        if entry_ids.is_empty() {
            return Err(AppError::bad_request("empty_selection", "Selecciona al menos una canción."));
        }
        let (provider, kind, group_title, selected) = {
            let mut map = self.analyses.lock().await;
            let a = map
                .get_mut(&analysis_id)
                .ok_or_else(|| AppError::gone("analysis_expired", "El análisis ya no existe o caducó."))?;
            if a.target != target || a.owner_id != owner_id {
                return Err(AppError::not_found("not_found", "Análisis no encontrado."));
            }
            if a.used {
                return Err(AppError::conflict("analysis_used", "Este análisis ya fue utilizado."));
            }
            if a.expires_at < now_ms() {
                return Err(AppError::gone("analysis_expired", "El análisis caducó."));
            }
            if a.kind == LinkKind::Radio && !acknowledge_radio {
                return Err(AppError::unprocessable(
                    "radio_ack_required",
                    "Confirma explícitamente antes de encolar un Mix / radio.",
                ));
            }
            let want: HashSet<&str> = entry_ids.iter().map(String::as_str).collect();
            let chosen: Vec<_> = a
                .entries
                .iter()
                .filter(|e| want.contains(e.id.as_str()))
                .map(|e| {
                    (
                        e.canonical_url.clone(),
                        e.display_url.clone(),
                        e.title.clone(),
                        e.artist.clone(),
                        e.duration_sec,
                        e.membership_verified,
                    )
                })
                .collect();
            if chosen.is_empty() {
                return Err(AppError::bad_request("invalid_entries", "Ninguna entrada coincide con el análisis."));
            }
            a.used = true;
            (a.provider, a.kind, a.title.clone(), chosen)
        };

        let group_id = if selected.len() > 1 {
            Some(Uuid::new_v4())
        } else {
            None
        };
        let total = selected.len() as i32;
        let mut created = Vec::new();
        let mut spawned = Vec::new();

        {
            let mut jobs = self.jobs.lock().await;
            if jobs.len() + selected.len() > self.config.max_queue {
                return Err(AppError::too_many_requests("La cola de descargas está llena."));
            }
            if target == JobTarget::Device {
                if let Some(ref own) = owner_id {
                    let active_owned = jobs
                        .values()
                        .filter(|j| j.target == JobTarget::Device && j.owner_id.as_deref() == Some(own.as_str()))
                        .count();
                    if active_owned + selected.len() > self.config.device_max_per_client {
                        return Err(AppError::too_many_requests(
                            "Alcanzaste el límite de descargas activas para este dispositivo.",
                        ));
                    }
                }
            }
            for (idx, (url, display_url, title, artist, duration_sec, verified)) in
                selected.into_iter().enumerate()
            {
                let id = Uuid::new_v4();
                let job = JobRecord {
                    id,
                    provider,
                    source_kind: kind,
                    url,
                    display_url,
                    title: Some(title),
                    artist,
                    duration_sec,
                    state: JobState::Queued,
                    created_at: now_ms(),
                    started_at: None,
                    finished_at: None,
                    progress: JobProgress {
                        percent: Some(0.0),
                        stage: Some(ProgressStage::Waiting),
                    },
                    result_name: None,
                    error: None,
                    group: group_id.map(|gid| JobGroup {
                        id: gid,
                        title: group_title.clone(),
                        position: (idx + 1) as i32,
                        size: total,
                    }),
                    collisions: vec![],
                    resolution: None,
                    temp_file: None,
                    membership_verified: verified,
                    target,
                    owner_id: owner_id.clone(),
                    download_key: if target == JobTarget::Device {
                        Some(random_hex(24))
                    } else {
                        None
                    },
                    expires_at: None,
                };
                let _ = self.storage.save_job(&job);
                self.emit_job(&job);
                created.push(job.to_dto("/api/v1"));
                jobs.insert(id, job);
                spawned.push(id);
            }
        }

        for id in spawned {
            self.spawn_worker(id);
        }
        Ok(created)
    }

    fn spawn_worker(self: &Arc<Self>, id: Uuid) {
        let mgr = self.clone();
        tokio::spawn(async move {
            let Ok(_permit) = mgr.semaphore.clone().acquire_owned().await else {
                return;
            };
            let (cancel_tx, cancel_rx) = watch::channel(false);
            let (url, target, title_hint, artist_hint) = {
                let mut map = mgr.jobs.lock().await;
                let Some(job) = map.get_mut(&id) else { return };
                if job.state != JobState::Queued {
                    return;
                }
                job.state = JobState::Downloading;
                job.started_at = Some(now_ms());
                job.progress = JobProgress {
                    percent: Some(0.0),
                    stage: Some(ProgressStage::Downloading),
                };
                let _ = mgr.storage.save_job(job);
                mgr.emit_job(job);
                (
                    job.url.clone(),
                    job.target,
                    job.title.clone(),
                    job.artist.clone(),
                )
            };
            mgr.cancels.lock().await.insert(id, cancel_tx);

            let dir = mgr.job_dir(id);
            if let Err(e) = fs::create_dir_all(&dir) {
                mgr.finish_failed(id, FailureCode::DownloadFailed, format!("No se pudo crear temporal: {e}")).await;
                mgr.cancels.lock().await.remove(&id);
                return;
            }

            let args = build_download_args(&mgr.config, &url, &dir);
            let mgr_line = mgr.clone();
            let last_emit = Arc::new(std::sync::Mutex::new(0i64));
            let res = run_command_streaming(
                &mgr.config.ytdlp_path,
                &args,
                mgr.config.job_timeout_ms,
                Some(cancel_rx),
                move |line| {
                    if let Some(ev) = parse_progress_line(line) {
                        let now = now_ms();
                        let should_send = {
                            let mut guard = last_emit.lock().unwrap();
                            if matches!(ev, ProgressEvent::Percent(_)) && now - *guard < 250 {
                                false
                            } else {
                                *guard = now;
                                true
                            }
                        };
                        if should_send {
                            let m = mgr_line.clone();
                            tokio::spawn(async move {
                                m.apply_progress(id, ev).await;
                            });
                        }
                    }
                },
            )
            .await;

            mgr.cancels.lock().await.remove(&id);

            let out = match res {
                Ok(o) => o,
                Err(e) => {
                    let _ = fs::remove_dir_all(&dir);
                    mgr.finish_failed(id, FailureCode::DownloadFailed, e).await;
                    return;
                }
            };
            if out.cancelled {
                let _ = fs::remove_dir_all(&dir);
                mgr.finish_cancelled(id).await;
                return;
            }
            if out.timed_out {
                let _ = fs::remove_dir_all(&dir);
                mgr.finish_failed(id, FailureCode::Timeout, "La descarga superó el tiempo máximo.".into()).await;
                return;
            }
            if out.exit_code != Some(0) {
                let _ = fs::remove_dir_all(&dir);
                let (code, msg) = classify_failure(&out.stderr, out.exit_code);
                mgr.finish_failed(id, code, msg).await;
                return;
            }

            let mp3 = dir.join("source.mp3");
            if !is_valid_mp3(&mp3) {
                let _ = fs::remove_dir_all(&dir);
                mgr.finish_failed(id, FailureCode::ConversionFailed, "El archivo descargado no es un MP3 válido.".into()).await;
                return;
            }

            let (meta_artist, meta_title) = read_info_json(&dir.join("source.info.json"));
            let final_artist = meta_artist.or(artist_hint);
            let final_title = meta_title.or(title_hint);
            let base = build_base_name(final_artist.as_deref(), final_title.as_deref(), &id.to_string());

            if target == JobTarget::Device {
                let mut map = mgr.jobs.lock().await;
                if let Some(job) = map.get_mut(&id) {
                    job.state = JobState::Ready;
                    job.progress = JobProgress {
                        percent: Some(100.0),
                        stage: Some(ProgressStage::Publishing),
                    };
                    job.result_name = Some(format!("{base}.mp3"));
                    job.temp_file = Some("source.mp3".into());
                    job.expires_at = Some(now_ms() + mgr.config.device_ttl_ms as i64);
                    let _ = mgr.storage.save_job(job);
                    mgr.emit_job(job);
                }
                return;
            }

            let collisions = detect_collisions(&mgr.config.output_dir, &base, &mp3);
            if !collisions.is_empty() {
                let mut map = mgr.jobs.lock().await;
                if let Some(job) = map.get_mut(&id) {
                    job.state = JobState::NeedsDecision;
                    job.collisions = collisions;
                    job.result_name = Some(format!("{base}.mp3"));
                    job.temp_file = Some("source.mp3".into());
                    job.expires_at = Some(now_ms() + mgr.config.decision_ttl_ms as i64);
                    let _ = mgr.storage.save_job(job);
                    mgr.emit_job(job);
                }
                return;
            }

            let target_name = format!("{base}.mp3");
            let dst = match safe_join(&mgr.config.output_dir, &target_name) {
                Ok(p) => p,
                Err(msg) => {
                    let _ = fs::remove_dir_all(&dir);
                    mgr.finish_failed(id, FailureCode::DownloadFailed, msg.into()).await;
                    return;
                }
            };
            match publish_exclusive(&mp3, &dst) {
                Ok(()) => {
                    let _ = fs::remove_dir_all(&dir);
                    mgr.finish_completed(id, target_name, None).await;
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    let mut map = mgr.jobs.lock().await;
                    if let Some(job) = map.get_mut(&id) {
                        job.state = JobState::NeedsDecision;
                        job.collisions = vec![Collision {
                            kind: CollisionType::ExactName,
                            name: target_name.clone(),
                        }];
                        job.result_name = Some(target_name);
                        job.temp_file = Some("source.mp3".into());
                        job.expires_at = Some(now_ms() + mgr.config.decision_ttl_ms as i64);
                        let _ = mgr.storage.save_job(job);
                        mgr.emit_job(job);
                    }
                }
                Err(e) => {
                    let _ = fs::remove_dir_all(&dir);
                    mgr.finish_failed(id, FailureCode::DownloadFailed, format!("Error publicando archivo: {e}")).await;
                }
            }
        });
    }

    async fn apply_progress(&self, id: Uuid, ev: ProgressEvent) {
        let mut map = self.jobs.lock().await;
        if let Some(job) = map.get_mut(&id) {
            if !matches!(job.state, JobState::Downloading | JobState::Processing) {
                return;
            }
            match ev {
                ProgressEvent::Percent(p) => {
                    job.progress.percent = p;
                    job.progress.stage = Some(ProgressStage::Downloading);
                }
                ProgressEvent::StageDownloading => {
                    job.state = JobState::Downloading;
                    job.progress.stage = Some(ProgressStage::Downloading);
                }
                ProgressEvent::StageConverting => {
                    job.state = JobState::Processing;
                    job.progress.percent = Some(100.0);
                    job.progress.stage = Some(ProgressStage::Converting);
                }
            }
            self.emit_job(job);
        }
    }

    async fn finish_completed(&self, id: Uuid, result_name: String, resolution: Option<JobResolution>) {
        let mut map = self.jobs.lock().await;
        if let Some(mut job) = map.remove(&id) {
            job.state = JobState::Completed;
            job.finished_at = Some(now_ms());
            job.result_name = Some(result_name.clone());
            job.resolution = resolution;
            job.progress = JobProgress {
                percent: Some(100.0),
                stage: Some(ProgressStage::Publishing),
            };
            job.scrub_secrets();
            let _ = self.storage.save_job(&job);
            let _ = self.storage.prune_history(self.config.history_max);
            self.emit_job(&job);
            info!("Descarga completada: {result_name}");
        }
        drop(map);
        if let Some(cb) = &self.on_library_change {
            cb();
        }
    }

    async fn finish_failed(&self, id: Uuid, code: FailureCode, message: String) {
        let mut map = self.jobs.lock().await;
        if let Some(mut job) = map.remove(&id) {
            job.state = JobState::Failed;
            job.finished_at = Some(now_ms());
            job.error = Some(JobError {
                code: code.as_str().into(),
                message,
            });
            job.scrub_secrets();
            let _ = self.storage.save_job(&job);
            let _ = self.storage.prune_history(self.config.history_max);
            self.emit_job(&job);
            warn!("Descarga fallida ({id}): {}", code.as_str());
        }
    }

    async fn finish_cancelled(&self, id: Uuid) {
        let mut map = self.jobs.lock().await;
        if let Some(mut job) = map.remove(&id) {
            job.state = JobState::Cancelled;
            job.finished_at = Some(now_ms());
            job.scrub_secrets();
            let _ = self.storage.save_job(&job);
            let _ = self.storage.prune_history(self.config.history_max);
            self.emit_job(&job);
        }
    }

    pub async fn resolve_decision(&self, id: Uuid, action: &str) -> Result<JobDto, AppError> {
        let (dir, temp_file, result_name) = {
            let map = self.jobs.lock().await;
            let job = map
                .get(&id)
                .ok_or_else(|| AppError::not_found("not_found", "Trabajo no encontrado."))?;
            if job.target != JobTarget::Server {
                return Err(AppError::not_found("not_found", "Trabajo no encontrado."));
            }
            if job.state != JobState::NeedsDecision {
                return Err(AppError::conflict("invalid_state", "Este trabajo no espera decisión."));
            }
            (
                self.job_dir(id),
                job.temp_file.clone().unwrap_or_else(|| "source.mp3".into()),
                job.result_name.clone().unwrap_or_else(|| format!("{id}.mp3")),
            )
        };

        if action == "skip" {
            let _ = fs::remove_dir_all(&dir);
            let mut map = self.jobs.lock().await;
            let mut job = map.remove(&id).unwrap();
            job.state = JobState::Cancelled;
            job.resolution = Some(JobResolution::Skipped);
            job.finished_at = Some(now_ms());
            job.scrub_secrets();
            let _ = self.storage.save_job(&job);
            self.emit_job(&job);
            return Ok(job.to_dto("/api/v1"));
        }

        if action != "keep_both" {
            return Err(AppError::bad_request("invalid_action", "Acción debe ser 'skip' o 'keep_both'."));
        }

        let src = dir.join(temp_file);
        if !src.exists() {
            return Err(AppError::gone("temp_missing", "El archivo temporal caducó."));
        }
        let stem = Path::new(&result_name)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("audio");
        let mut chosen = result_name.clone();
        for n in 1..=999 {
            let cand = alt_name(stem, ".mp3", n);
            let dst = safe_join(&self.config.output_dir, &cand)
                .map_err(|m| AppError::bad_request("invalid_name", m))?;
            if !dst.exists() {
                publish_exclusive(&src, &dst)
                    .map_err(|e| AppError::Internal(e.to_string()))?;
                chosen = cand;
                break;
            }
        }
        let _ = fs::remove_dir_all(&dir);
        self.finish_completed(id, chosen.clone(), Some(JobResolution::KeptBoth))
            .await;
        let dto = self
            .storage
            .list_history(JobTarget::Server, None, 10, None)
            .unwrap_or_default()
            .into_iter()
            .find(|j| j.id == id)
            .map(|j| j.to_dto("/api/v1"))
            .ok_or_else(|| AppError::Internal("No se pudo recuperar el trabajo.".into()))?;
        Ok(dto)
    }

    pub async fn cancel_job(&self, id: Uuid, target: JobTarget, owner_id: Option<&str>) -> Result<(), AppError> {
        let should_finish = {
            let map = self.jobs.lock().await;
            let job = map
                .get(&id)
                .ok_or_else(|| AppError::not_found("not_found", "Trabajo no encontrado."))?;
            if job.target != target || (target == JobTarget::Device && job.owner_id.as_deref() != owner_id) {
                return Err(AppError::not_found("not_found", "Trabajo no encontrado."));
            }
            matches!(job.state, JobState::Queued | JobState::Pending | JobState::NeedsDecision | JobState::Ready)
        };
        if let Some(tx) = self.cancels.lock().await.get(&id) {
            let _ = tx.send(true);
            return Ok(());
        }
        if should_finish {
            let _ = fs::remove_dir_all(self.job_dir(id));
            self.finish_cancelled(id).await;
        }
        Ok(())
    }

    pub async fn queue(&self, target: JobTarget, owner_id: Option<&str>) -> Vec<JobDto> {
        let map = self.jobs.lock().await;
        let mut items: Vec<&JobRecord> = map
            .values()
            .filter(|j| j.target == target && (target == JobTarget::Server || j.owner_id.as_deref() == owner_id))
            .collect();
        items.sort_by_key(|j| j.created_at);
        items.into_iter().map(|j| j.to_dto("/api/v1")).collect()
    }

    pub async fn get_job(&self, id: Uuid, target: JobTarget, owner_id: Option<&str>) -> Option<JobDto> {
        let map = self.jobs.lock().await;
        map.get(&id)
            .filter(|j| j.target == target && (target == JobTarget::Server || j.owner_id.as_deref() == owner_id))
            .map(|j| j.to_dto("/api/v1"))
    }

    pub fn history(&self, target: JobTarget, owner_id: Option<&str>, limit: usize, before: Option<i64>) -> Vec<JobDto> {
        self.storage
            .list_history(target, owner_id, limit, before)
            .unwrap_or_default()
            .into_iter()
            .map(|j| j.to_dto("/api/v1"))
            .collect()
    }

    pub async fn take_device_file(&self, id: Uuid, key: &str) -> Result<(PathBuf, String), AppError> {
        let map = self.jobs.lock().await;
        let job = map
            .get(&id)
            .ok_or_else(|| AppError::not_found("not_found", "Descarga no encontrada o caducada."))?;
        if job.target != JobTarget::Device || job.state != JobState::Ready {
            return Err(AppError::not_found("not_found", "El archivo no está listo."));
        }
        let expected = job.download_key.as_deref().unwrap_or("");
        if expected.is_empty() || expected.as_bytes().ct_eq(key.as_bytes()).unwrap_u8() != 1 {
            return Err(AppError::forbidden("invalid_key", "Clave de descarga inválida."));
        }
        let file = self
            .job_dir(id)
            .join(job.temp_file.as_deref().unwrap_or("source.mp3"));
        if !file.exists() {
            return Err(AppError::gone("file_missing", "El archivo ya no está disponible."));
        }
        let name = job.result_name.clone().unwrap_or_else(|| "audio.mp3".into());
        Ok((file, name))
    }

    pub async fn mark_device_delivered(&self, id: Uuid) {
        let name = {
            let map = self.jobs.lock().await;
            map.get(&id).and_then(|j| j.result_name.clone()).unwrap_or_else(|| "audio.mp3".into())
        };
        let _ = fs::remove_dir_all(self.job_dir(id));
        self.finish_completed(id, name, None).await;
    }

    async fn cleanup_expired(&self) {
        let now = now_ms();
        let expired: Vec<(Uuid, JobState)> = {
            let map = self.jobs.lock().await;
            map.values()
                .filter(|j| j.expires_at.map(|e| e <= now).unwrap_or(false))
                .map(|j| (j.id, j.state))
                .collect()
        };
        for (id, st) in expired {
            let _ = fs::remove_dir_all(self.job_dir(id));
            let code = if st == JobState::Ready {
                FailureCode::DeviceExpired
            } else {
                FailureCode::CollisionExpired
            };
            self.finish_failed(id, code, "El archivo temporal caducó.".into()).await;
        }
    }
}

fn read_info_json(path: &Path) -> (Option<String>, Option<String>) {
    let Ok(raw) = fs::read_to_string(path) else {
        return (None, None);
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return (None, None);
    };
    let get = |k: &str| {
        v.get(k)
            .and_then(|x| x.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
    };
    let artist = get("artist").or_else(|| get("creator")).or_else(|| get("uploader"));
    let title = get("track").or_else(|| get("title"));
    (artist, title)
}
