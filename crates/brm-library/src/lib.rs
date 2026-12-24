use brm_core::{CompatSongDto, FolderRecord, SystemEvent, TrackRecord};
use brm_storage::Storage;
use lofty::config::ParseOptions;
use lofty::file::{AudioFile, TaggedFileExt};
use lofty::probe::Probe;
use lofty::tag::Accessor;
use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};
use tokio::sync::broadcast;
use tracing::{info, warn};
use unicode_normalization::UnicodeNormalization;
use walkdir::WalkDir;

const TRASH_FOLDER: &str = ".brmusic-trash";

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrashedTrack {
    pub id: uuid::Uuid,
    pub track: TrackRecord,
    pub deleted_at_ms: i64,
}

const AUDIO_EXTS: &[&str] = &[
    "mp3", "flac", "m4a", "aac", "wav", "ogg", "opus", "aiff", "aif", "alac", "caf",
];

fn trash_io(error: std::io::Error) -> brm_core::AppError {
    brm_core::AppError::Internal(error.to_string())
}

pub fn is_audio_file(path: &Path) -> bool {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    if path
        .file_name()
        .and_then(|n| n.to_str())
        .map(|n| n.starts_with('.'))
        .unwrap_or(false)
    {
        return false;
    }
    AUDIO_EXTS.contains(&ext.as_str())
}

/// Normaliza texto para búsqueda tolerante a mayúsculas y acentos.
pub fn fold_search(input: &str) -> String {
    input
        .nfd()
        .filter(|c| !matches!(c, '\u{0300}'..='\u{036f}'))
        .flat_map(|c| c.to_lowercase())
        .collect()
}

pub fn split_filename(name: &str) -> (String, String) {
    let stem = Path::new(name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(name);
    if let Some((a, t)) = stem.split_once(" - ") {
        let a = a.trim();
        let t = t.trim();
        if !a.is_empty() && !t.is_empty() {
            return (a.to_string(), t.to_string());
        }
    }
    (String::new(), stem.trim().to_string())
}

pub fn stable_track_id(rel_path: &str, folder_id: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(folder_id.as_bytes());
    hasher.update(b"::");
    hasher.update(rel_path.as_bytes());
    let digest = hasher.finalize();
    hex::encode(&digest[..12])
}

#[derive(Clone)]
pub struct LibraryService {
    storage: Storage,
    covers_dir: PathBuf,
    trash_index: PathBuf,
    mutations: std::sync::Arc<std::sync::Mutex<()>>,
    events: broadcast::Sender<SystemEvent>,
}

impl LibraryService {
    pub fn new(storage: Storage, data_dir: &Path, events: broadcast::Sender<SystemEvent>) -> Self {
        let covers_dir = data_dir.join("covers");
        let _ = fs::create_dir_all(&covers_dir);
        Self {
            storage,
            covers_dir,
            trash_index: data_dir.join("trash"),
            mutations: Default::default(),
            events,
        }
    }

    pub fn storage(&self) -> &Storage {
        &self.storage
    }

    pub fn cover_path(&self, cover_hash: &str) -> Option<PathBuf> {
        if cover_hash.len() > 64
            || !cover_hash
                .chars()
                .all(|c| c.is_ascii_hexdigit())
        {
            return None;
        }
        let jpg = self.covers_dir.join(format!("{cover_hash}.jpg"));
        if jpg.exists() {
            return Some(jpg);
        }
        let png = self.covers_dir.join(format!("{cover_hash}.png"));
        if png.exists() {
            return Some(png);
        }
        let webp = self.covers_dir.join(format!("{cover_hash}.webp"));
        if webp.exists() {
            return Some(webp);
        }
        None
    }

    pub fn ensure_default_folders(&self, dirs: &[PathBuf]) -> Result<(), String> {
        for dir in dirs {
            if dir.exists() || fs::create_dir_all(dir).is_ok() {
                self.storage
                    .upsert_folder(dir, None)
                    .map_err(|e| e.to_string())?;
            }
        }
        Ok(())
    }

    pub fn edit_track(&self, id: &str, title: Option<&str>) -> Result<(), brm_core::AppError> {
        use brm_core::AppError;

        let _guard = self.mutations.lock().expect("library mutex poisoned");
        let storage_error = |error: brm_storage::StorageError| AppError::Internal(error.to_string());
        let track = self.storage.get_track(id).map_err(storage_error)?
            .ok_or_else(|| AppError::not_found("not_found", "Canción no encontrada."))?;

        if let Some(title) = title {
            self.storage.rename_track(id, title).map_err(storage_error)?;
        } else {
            let original = self.checked_track_path(&track)?;
            if !fs::symlink_metadata(&original).is_ok_and(|metadata| metadata.is_file()) {
                return Err(AppError::bad_request("invalid_track_path", "El archivo original no está disponible."));
            }
            let entry = TrashedTrack { id: uuid::Uuid::new_v4(), track, deleted_at_ms: brm_core::now_ms() };
            let trash_dir = Self::trash_directory(&original)?;
            let archived = trash_dir.join(entry.id.to_string());

            fs::create_dir_all(&self.trash_index).map_err(trash_io)?;
            let manifest = self.trash_index.join(format!("{}.json", entry.id));
            let metadata = serde_json::to_vec(&entry).map_err(|error| AppError::Internal(error.to_string()))?;
            fs::write(&manifest, metadata).map_err(trash_io)?;
            if let Err(error) = fs::rename(&original, &archived) {
                let _ = fs::remove_file(&manifest);
                return Err(trash_io(error));
            }
            self.storage.delete_track(id).map_err(storage_error)?;
        }

        if let Ok(total) = self.storage.count_tracks() {
            let _ = self.events.send(SystemEvent::LibraryUpdated { total });
        }
        Ok(())
    }

    fn checked_track_path(&self, track: &TrackRecord) -> Result<PathBuf, brm_core::AppError> {
        let path = Path::new(&track.path);
        let invalid = || brm_core::AppError::bad_request("invalid_track_path", "La carpeta original no está disponible.");
        let parent = path.parent().ok_or_else(invalid)?.canonicalize().map_err(trash_io)?;
        let folders = self.storage.list_folders().map_err(|error| brm_core::AppError::Internal(error.to_string()))?;
        let allowed = folders.iter().any(|folder| folder.id == track.folder_id && folder.enabled &&
            Path::new(&folder.path).canonicalize().is_ok_and(|root| parent.starts_with(root)));
        if !allowed {
            return Err(invalid());
        }
        Ok(parent.join(path.file_name().ok_or_else(invalid)?))
    }

    fn trash_directory(original: &Path) -> Result<PathBuf, brm_core::AppError> {
        let folder = original.with_file_name(TRASH_FOLDER);
        fs::create_dir_all(&folder).map_err(trash_io)?;
        if !fs::symlink_metadata(&folder).map_err(trash_io)?.is_dir() {
            return Err(brm_core::AppError::bad_request("invalid_trash", "La carpeta de papelera no es válida."));
        }
        Ok(folder)
    }

    pub fn list_trash(&self) -> Result<Vec<TrashedTrack>, brm_core::AppError> {
        let _guard = self.mutations.lock().expect("library mutex poisoned");
        let entries = match fs::read_dir(&self.trash_index) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(trash_io(error)),
        };
        let mut trash = Vec::new();
        for entry in entries {
            let manifest = entry.map_err(trash_io)?.path();
            if manifest.extension().is_none_or(|ext| ext != "json") {
                continue;
            }
            let data = fs::read(&manifest).map_err(trash_io)?;
            match serde_json::from_slice::<TrashedTrack>(&data) {
                Ok(entry) => {
                    let archived = Path::new(&entry.track.path).with_file_name(TRASH_FOLDER).join(entry.id.to_string());
                    if archived.is_file() {
                        trash.push(entry);
                    }
                }
                Err(error) => warn!("Entrada de papelera ilegible: {error}"),
            }
        }
        trash.sort_by_key(|entry| std::cmp::Reverse(entry.deleted_at_ms));
        Ok(trash)
    }

    pub fn restore_track(&self, id: uuid::Uuid) -> Result<(), brm_core::AppError> {
        let _guard = self.mutations.lock().expect("library mutex poisoned");
        let manifest = self.trash_index.join(format!("{id}.json"));
        let data = fs::read(&manifest).map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                brm_core::AppError::not_found("trash_not_found", "La canción no está en la papelera.")
            } else {
                trash_io(error)
            }
        })?;
        let entry: TrashedTrack = serde_json::from_slice(&data)
            .map_err(|error| brm_core::AppError::Internal(error.to_string()))?;
        let original = self.checked_track_path(&entry.track)?;
        let archived = Self::trash_directory(&original)?.join(id.to_string());
        if !fs::symlink_metadata(&archived).is_ok_and(|metadata| metadata.is_file()) {
            return Err(brm_core::AppError::not_found("trash_not_found", "El archivo ya no está en la papelera."));
        }
        fs::hard_link(&archived, &original).map_err(|error| {
            if error.kind() == std::io::ErrorKind::AlreadyExists {
                brm_core::AppError::bad_request("restore_conflict", "Ya existe un archivo con ese nombre en la carpeta original.")
            } else {
                trash_io(error)
            }
        })?;
        if let Err(error) = fs::remove_file(&archived) {
            let _ = fs::remove_file(&original);
            return Err(trash_io(error));
        }
        if let Err(error) = fs::remove_file(&manifest) {
            warn!("No se pudo limpiar la entrada restaurada de la papelera: {error}");
        }
        let total = self.scan_all_locked().map_err(brm_core::AppError::Internal)?;
        self.storage.rename_track(&entry.track.id, &entry.track.title)
            .map_err(|error| brm_core::AppError::Internal(error.to_string()))?;
        let _ = self.events.send(SystemEvent::LibraryUpdated { total });
        Ok(())
    }

    pub fn scan_all(&self) -> Result<usize, String> {
        let _guard = self.mutations.lock().expect("library mutex poisoned");
        let total = self.scan_all_locked()?;
        let _ = self.events.send(SystemEvent::LibraryUpdated { total });
        Ok(total)
    }

    fn scan_all_locked(&self) -> Result<usize, String> {
        let folders = self.storage.list_folders().map_err(|e| e.to_string())?;
        let existing_by_path: HashMap<String, TrackRecord> = self
            .storage
            .list_tracks()
            .unwrap_or_default()
            .into_iter()
            .map(|t| (t.path.clone(), t))
            .collect();

        let mut total = 0usize;
        for folder in folders.into_iter().filter(|f| f.enabled) {
            match self.scan_folder(&folder, &existing_by_path) {
                Ok(n) => total += n,
                Err(err) => warn!("Error escaneando {}: {err}", folder.path),
            }
        }
        info!("Biblioteca actualizada: {total} pistas");
        Ok(total)
    }

    fn scan_folder(
        &self,
        folder: &FolderRecord,
        existing: &HashMap<String, TrackRecord>,
    ) -> Result<usize, String> {
        let root = Path::new(&folder.path);
        if !root.is_dir() {
            return Ok(0);
        }
        let mut tracks = Vec::new();
        for entry in WalkDir::new(root)
            .follow_links(false)
            .into_iter()
            .filter_entry(|entry| entry.depth() == 0 || entry.file_name() != TRASH_FOLDER)
            .filter_map(Result::ok)
        {
            if !entry.file_type().is_file() {
                continue;
            }
            let path = entry.path();
            if !is_audio_file(path) {
                continue;
            }
            let meta = match fs::metadata(path) {
                Ok(m) => m,
                Err(_) => continue,
            };
            let size = meta.len();
            let mtime_ms = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);
            let path_str = path.to_string_lossy().to_string();

            // Reutilizar metadatos si no cambió el archivo (escaneo incremental)
            if let Some(prev) = existing.get(&path_str) {
                if prev.size == size && prev.mtime_ms == mtime_ms && prev.folder_id == folder.id {
                    tracks.push(prev.clone());
                    continue;
                }
            }

            let rel = path
                .strip_prefix(root)
                .unwrap_or(path)
                .to_string_lossy()
                .to_string();
            let id = stable_track_id(&rel, &folder.id);
            let filename = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("audio")
                .to_string();
            let (fallback_artist, fallback_title) = split_filename(&filename);
            let format = path
                .extension()
                .and_then(|s| s.to_str())
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_default();

            let mut rec = TrackRecord {
                id,
                folder_id: folder.id.clone(),
                path: path_str,
                filename,
                title: fallback_title,
                artist: fallback_artist,
                album: String::new(),
                track_no: None,
                disc_no: None,
                year: None,
                duration_sec: None,
                bitrate_kbps: None,
                sample_rate: None,
                format,
                size,
                mtime_ms,
                has_cover: false,
                cover_hash: None,
            };

            if let Ok(tagged) = Probe::open(path)
                .and_then(|p| p.options(ParseOptions::new().parsing_mode(lofty::config::ParsingMode::Relaxed)).read())
            {
                let props = tagged.properties();
                let dur = props.duration().as_secs_f64();
                if dur > 0.0 {
                    rec.duration_sec = Some(dur);
                }
                rec.bitrate_kbps = props.audio_bitrate();
                rec.sample_rate = props.sample_rate();

                if let Some(tag) = tagged.primary_tag().or_else(|| tagged.first_tag()) {
                    if let Some(t) = tag.title() {
                        let s = t.trim();
                        if !s.is_empty() {
                            rec.title = s.to_string();
                        }
                    }
                    if let Some(a) = tag.artist() {
                        let s = a.trim();
                        if !s.is_empty() {
                            rec.artist = s.to_string();
                        }
                    }
                    if let Some(al) = tag.album() {
                        rec.album = al.trim().to_string();
                    }
                    rec.track_no = tag.track();
                    rec.disc_no = tag.disk();
                    rec.year = tag.year();

                    if let Some(pic) = tag.pictures().first() {
                        let data = pic.data();
                        if !data.is_empty() && data.len() <= 8 * 1024 * 1024 {
                            let mut h = Sha256::new();
                            h.update(data);
                            let hash = hex::encode(&h.finalize()[..12]);
                            let ext = match pic.mime_type() {
                                Some(lofty::picture::MimeType::Png) => "png",
                                Some(lofty::picture::MimeType::Unknown(s)) if s.eq_ignore_ascii_case("image/webp") => "webp",
                                _ => "jpg",
                            };
                            let target = self.covers_dir.join(format!("{hash}.{ext}"));
                            if !target.exists() {
                                let _ = fs::write(&target, data);
                            }
                            rec.has_cover = true;
                            rec.cover_hash = Some(hash);
                        }
                    }
                }
            }

            tracks.push(rec);
        }

        let n = tracks.len();
        self.storage
            .replace_folder_tracks(&folder.id, &tracks)
            .map_err(|e| e.to_string())?;
        Ok(n)
    }

    pub fn list_tracks(&self, search: Option<&str>) -> Vec<TrackRecord> {
        let all = self.storage.list_tracks().unwrap_or_default();
        match search.map(str::trim).filter(|s| !s.is_empty()) {
            None => all,
            Some(q) => {
                let needle = fold_search(q);
                all.into_iter()
                    .filter(|t| {
                        fold_search(&t.title).contains(&needle)
                            || fold_search(&t.artist).contains(&needle)
                            || fold_search(&t.album).contains(&needle)
                            || fold_search(&t.filename).contains(&needle)
                    })
                    .collect()
            }
        }
    }

    pub fn to_compat_list(&self, api_base: &str) -> Vec<CompatSongDto> {
        self.list_tracks(None)
            .into_iter()
            .map(|t| {
                let fecha = chrono::DateTime::from_timestamp_millis(t.mtime_ms)
                    .map(|dt| dt.format("%Y-%m-%d").to_string())
                    .unwrap_or_default();
                let caratula = t
                    .cover_hash
                    .as_ref()
                    .map(|_| format!("{api_base}/cover/{}", t.id));
                CompatSongDto {
                    id: t.id.clone(),
                    nombre: t.filename,
                    url: format!("{api_base}/stream/{}", t.id),
                    fecha,
                    size: t.size,
                    titulo: t.title,
                    artista: t.artist,
                    album: t.album,
                    pista: t.track_no,
                    caratula,
                }
            })
            .collect()
    }

    /// Arranca un watcher en segundo plano con debounce para reescanear cuando cambian archivos.
    pub fn spawn_watcher(self: Arc<Self>, dirs: Vec<PathBuf>) -> Option<RecommendedWatcher> {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<()>();
        let mut watcher = notify::recommended_watcher(move |res: Result<Event, notify::Error>| {
            if let Ok(ev) = res {
                let interesting = matches!(
                    ev.kind,
                    notify::EventKind::Create(_)
                        | notify::EventKind::Modify(_)
                        | notify::EventKind::Remove(_)
                );
                if interesting {
                    let _ = tx.send(());
                }
            }
        })
        .ok()?;

        for d in dirs {
            if d.is_dir() {
                if let Err(e) = watcher.watch(&d, RecursiveMode::Recursive) {
                    warn!("No se pudo vigilar {}: {e}", d.display());
                }
            }
        }

        tokio::spawn(async move {
            while rx.recv().await.is_some() {
                // debounce 1.5s para agrupar descargas o copias múltiples
                tokio::time::sleep(Duration::from_millis(1500)).await;
                while rx.try_recv().is_ok() {}
                let lib = self.clone();
                let _ = tokio::task::spawn_blocking(move || lib.scan_all()).await;
            }
        });

        Some(watcher)
    }
}

pub fn mime_for_audio(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("mp3") => "audio/mpeg",
        Some("flac") => "audio/flac",
        Some("m4a") | Some("alac") => "audio/mp4",
        Some("aac") => "audio/aac",
        Some("wav") => "audio/wav",
        Some("ogg") => "audio/ogg",
        Some("opus") => "audio/opus",
        Some("aiff") | Some("aif") => "audio/aiff",
        Some("caf") => "audio/x-caf",
        _ => "application/octet-stream",
    }
}

pub fn mime_for_image(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("png") => "image/png",
        Some("webp") => "image/webp",
        _ => "image/jpeg",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folds_accents_for_search() {
        assert_eq!(fold_search("Canción Ñandú"), "cancion nandu");
    }

    #[test]
    fn splits_artist_and_title() {
        assert_eq!(
            split_filename("Daft Punk - Instant Crush.mp3"),
            ("Daft Punk".into(), "Instant Crush".into())
        );
        assert_eq!(split_filename("solo_tema.flac"), ("".into(), "solo_tema".into()));
    }
}
