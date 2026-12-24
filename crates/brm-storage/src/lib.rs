use brm_core::{
    now_ms, FolderRecord, JobRecord, JobState, JobTarget, PlaylistRecord, TrackRecord, TrackStat,
};
use rusqlite::{params, Connection, OptionalExtension};
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};
use thiserror::Error;
use uuid::Uuid;

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("Error de base de datos: {0}")]
    Db(#[from] rusqlite::Error),
    #[error("Error de serialización: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("Error de E/S: {0}")]
    Io(#[from] std::io::Error),
}

pub type StorageResult<T> = Result<T, StorageError>;

#[derive(Clone)]
pub struct Storage {
    conn: Arc<Mutex<Connection>>,
}

impl Storage {
    pub fn open(path: &Path) -> StorageResult<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.pragma_update(None, "busy_timeout", 5000)?;
        let storage = Self {
            conn: Arc::new(Mutex::new(conn)),
        };
        storage.migrate()?;
        Ok(storage)
    }

    pub fn open_in_memory() -> StorageResult<Self> {
        let conn = Connection::open_in_memory()?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        let storage = Self {
            conn: Arc::new(Mutex::new(conn)),
        };
        storage.migrate()?;
        Ok(storage)
    }

    fn migrate(&self) -> StorageResult<()> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS folders (
                id TEXT PRIMARY KEY,
                path TEXT NOT NULL UNIQUE,
                label TEXT NOT NULL,
                enabled INTEGER NOT NULL DEFAULT 1,
                added_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS tracks (
                id TEXT PRIMARY KEY,
                folder_id TEXT NOT NULL,
                path TEXT NOT NULL UNIQUE,
                filename TEXT NOT NULL,
                title TEXT NOT NULL,
                artist TEXT NOT NULL,
                album TEXT NOT NULL,
                track_no INTEGER,
                disc_no INTEGER,
                year INTEGER,
                duration_sec REAL,
                bitrate_kbps INTEGER,
                sample_rate INTEGER,
                format TEXT NOT NULL,
                size INTEGER NOT NULL,
                mtime_ms INTEGER NOT NULL,
                has_cover INTEGER NOT NULL DEFAULT 0,
                cover_hash TEXT
            );
            CREATE INDEX IF NOT EXISTS idx_tracks_folder ON tracks(folder_id);
            CREATE INDEX IF NOT EXISTS idx_tracks_artist ON tracks(artist);
            CREATE INDEX IF NOT EXISTS idx_tracks_album ON tracks(album);

            CREATE TABLE IF NOT EXISTS favorites (
                track_id TEXT PRIMARY KEY,
                added_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS playlists (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                track_ids_json TEXT NOT NULL,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS stats (
                track_id TEXT PRIMARY KEY,
                plays INTEGER NOT NULL DEFAULT 0,
                last_played_at INTEGER
            );

            CREATE TABLE IF NOT EXISTS jobs (
                id TEXT PRIMARY KEY,
                state TEXT NOT NULL,
                target TEXT NOT NULL,
                owner_id TEXT,
                created_at INTEGER NOT NULL,
                finished_at INTEGER,
                is_terminal INTEGER NOT NULL DEFAULT 0,
                payload_json TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_jobs_state ON jobs(is_terminal, target, created_at);
            CREATE INDEX IF NOT EXISTS idx_jobs_owner ON jobs(owner_id, is_terminal);

            CREATE TABLE IF NOT EXISTS kv (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );
            "#,
        )?;
        Ok(())
    }

    /* ---------- Folders ---------- */

    pub fn upsert_folder(&self, path: &Path, label: Option<&str>) -> StorageResult<FolderRecord> {
        let p = path.to_string_lossy().to_string();
        let conn = self.conn.lock().expect("db mutex poisoned");
        if let Some(existing) = conn
            .query_row(
                "SELECT id, path, label, enabled, added_at FROM folders WHERE path = ?1",
                params![p],
                |r| {
                    Ok(FolderRecord {
                        id: r.get(0)?,
                        path: r.get(1)?,
                        label: r.get(2)?,
                        enabled: r.get::<_, i64>(3)? != 0,
                        added_at: r.get(4)?,
                    })
                },
            )
            .optional()?
        {
            return Ok(existing);
        }

        let lbl = label
            .map(ToString::to_string)
            .or_else(|| {
                path.file_name()
                    .map(|n| n.to_string_lossy().to_string())
            })
            .unwrap_or_else(|| p.clone());
        let rec = FolderRecord {
            id: Uuid::new_v4().to_string(),
            path: p,
            label: lbl,
            enabled: true,
            added_at: now_ms(),
        };
        conn.execute(
            "INSERT INTO folders (id, path, label, enabled, added_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![rec.id, rec.path, rec.label, if rec.enabled { 1 } else { 0 }, rec.added_at],
        )?;
        Ok(rec)
    }

    pub fn list_folders(&self) -> StorageResult<Vec<FolderRecord>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT id, path, label, enabled, added_at FROM folders ORDER BY added_at ASC",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(FolderRecord {
                    id: r.get(0)?,
                    path: r.get(1)?,
                    label: r.get(2)?,
                    enabled: r.get::<_, i64>(3)? != 0,
                    added_at: r.get(4)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn delete_folder(&self, id: &str) -> StorageResult<bool> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.execute("DELETE FROM tracks WHERE folder_id = ?1", params![id])?;
        let changed = conn.execute("DELETE FROM folders WHERE id = ?1", params![id])?;
        Ok(changed > 0)
    }

    /* ---------- Tracks ---------- */

    pub fn replace_folder_tracks(&self, folder_id: &str, tracks: &[TrackRecord]) -> StorageResult<()> {
        let mut conn = self.conn.lock().expect("db mutex poisoned");
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM tracks WHERE folder_id = ?1", params![folder_id])?;
        {
            let mut stmt = tx.prepare(
                r#"INSERT INTO tracks (
                    id, folder_id, path, filename, title, artist, album,
                    track_no, disc_no, year, duration_sec, bitrate_kbps,
                    sample_rate, format, size, mtime_ms, has_cover, cover_hash
                ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18)
                ON CONFLICT(path) DO UPDATE SET
                    id=excluded.id,
                    folder_id=excluded.folder_id,
                    filename=excluded.filename,
                    title=excluded.title,
                    artist=excluded.artist,
                    album=excluded.album,
                    track_no=excluded.track_no,
                    disc_no=excluded.disc_no,
                    year=excluded.year,
                    duration_sec=excluded.duration_sec,
                    bitrate_kbps=excluded.bitrate_kbps,
                    sample_rate=excluded.sample_rate,
                    format=excluded.format,
                    size=excluded.size,
                    mtime_ms=excluded.mtime_ms,
                    has_cover=excluded.has_cover,
                    cover_hash=excluded.cover_hash"#,
            )?;
            for t in tracks {
                stmt.execute(params![
                    t.id,
                    t.folder_id,
                    t.path,
                    t.filename,
                    t.title,
                    t.artist,
                    t.album,
                    t.track_no,
                    t.disc_no,
                    t.year,
                    t.duration_sec,
                    t.bitrate_kbps,
                    t.sample_rate,
                    t.format,
                    t.size as i64,
                    t.mtime_ms,
                    if t.has_cover { 1 } else { 0 },
                    t.cover_hash,
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn list_tracks(&self) -> StorageResult<Vec<TrackRecord>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let mut stmt = conn.prepare(
            r#"SELECT id, folder_id, path, filename, title, artist, album,
                      track_no, disc_no, year, duration_sec, bitrate_kbps,
                      sample_rate, format, size, mtime_ms, has_cover, cover_hash
               FROM tracks ORDER BY artist COLLATE NOCASE, album COLLATE NOCASE, COALESCE(track_no, 9999), title COLLATE NOCASE"#,
        )?;
        let rows = stmt
            .query_map([], map_track)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn get_track(&self, id: &str) -> StorageResult<Option<TrackRecord>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let row = conn
            .query_row(
                r#"SELECT id, folder_id, path, filename, title, artist, album,
                          track_no, disc_no, year, duration_sec, bitrate_kbps,
                          sample_rate, format, size, mtime_ms, has_cover, cover_hash
                   FROM tracks WHERE id = ?1"#,
                params![id],
                map_track,
            )
            .optional()?;
        Ok(row)
    }

    pub fn rename_track(&self, id: &str, title: &str) -> StorageResult<()> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.execute("UPDATE tracks SET title = ?2 WHERE id = ?1", params![id, title])?;
        Ok(())
    }

    pub fn delete_track(&self, id: &str) -> StorageResult<()> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.execute("DELETE FROM tracks WHERE id = ?1", params![id])?;
        Ok(())
    }

    pub fn count_tracks(&self) -> StorageResult<usize> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM tracks", [], |r| r.get(0))?;
        Ok(n.max(0) as usize)
    }

    /* ---------- Favorites ---------- */

    pub fn list_favorites(&self) -> StorageResult<Vec<String>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let mut stmt = conn.prepare("SELECT track_id FROM favorites ORDER BY added_at DESC")?;
        let rows = stmt
            .query_map([], |r| r.get(0))?
            .collect::<Result<Vec<String>, _>>()?;
        Ok(rows)
    }

    pub fn set_favorite(&self, track_id: &str, fav: bool) -> StorageResult<()> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        if fav {
            conn.execute(
                "INSERT OR IGNORE INTO favorites (track_id, added_at) VALUES (?1, ?2)",
                params![track_id, now_ms()],
            )?;
        } else {
            conn.execute("DELETE FROM favorites WHERE track_id = ?1", params![track_id])?;
        }
        Ok(())
    }

    /* ---------- Playlists ---------- */

    pub fn list_playlists(&self) -> StorageResult<Vec<PlaylistRecord>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT id, name, track_ids_json, created_at, updated_at FROM playlists ORDER BY updated_at DESC",
        )?;
        let mut out = Vec::new();
        for row in stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, i64>(4)?,
            ))
        })? {
            let (id, name, json, created_at, updated_at) = row?;
            let track_ids: Vec<String> = serde_json::from_str(&json).unwrap_or_default();
            out.push(PlaylistRecord {
                id,
                name,
                track_ids,
                created_at,
                updated_at,
            });
        }
        Ok(out)
    }

    pub fn save_playlist(&self, p: &PlaylistRecord) -> StorageResult<()> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let json = serde_json::to_string(&p.track_ids)?;
        conn.execute(
            r#"INSERT INTO playlists (id, name, track_ids_json, created_at, updated_at)
               VALUES (?1, ?2, ?3, ?4, ?5)
               ON CONFLICT(id) DO UPDATE SET
                 name=excluded.name,
                 track_ids_json=excluded.track_ids_json,
                 updated_at=excluded.updated_at"#,
            params![p.id, p.name, json, p.created_at, p.updated_at],
        )?;
        Ok(())
    }

    pub fn delete_playlist(&self, id: &str) -> StorageResult<bool> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let changed = conn.execute("DELETE FROM playlists WHERE id = ?1", params![id])?;
        Ok(changed > 0)
    }

    /* ---------- Stats ---------- */

    pub fn record_play(&self, track_id: &str) -> StorageResult<TrackStat> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let ts = now_ms();
        conn.execute(
            r#"INSERT INTO stats (track_id, plays, last_played_at) VALUES (?1, 1, ?2)
               ON CONFLICT(track_id) DO UPDATE SET plays = plays + 1, last_played_at = excluded.last_played_at"#,
            params![track_id, ts],
        )?;
        let plays: i64 = conn.query_row(
            "SELECT plays FROM stats WHERE track_id = ?1",
            params![track_id],
            |r| r.get(0),
        )?;
        Ok(TrackStat {
            track_id: track_id.to_string(),
            plays: plays.max(0) as u64,
            last_played_at: Some(ts),
        })
    }

    pub fn list_stats(&self) -> StorageResult<Vec<TrackStat>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT track_id, plays, last_played_at FROM stats ORDER BY last_played_at DESC",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(TrackStat {
                    track_id: r.get(0)?,
                    plays: r.get::<_, i64>(1)?.max(0) as u64,
                    last_played_at: r.get(2)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /* ---------- Downloader jobs & history ---------- */

    pub fn save_job(&self, job: &JobRecord) -> StorageResult<()> {
        let mut to_store = job.clone();
        if to_store.state.is_terminal() {
            to_store.scrub_secrets();
        }
        let json = serde_json::to_string(&to_store)?;
        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.execute(
            r#"INSERT INTO jobs (id, state, target, owner_id, created_at, finished_at, is_terminal, payload_json)
               VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
               ON CONFLICT(id) DO UPDATE SET
                 state=excluded.state,
                 target=excluded.target,
                 owner_id=excluded.owner_id,
                 finished_at=excluded.finished_at,
                 is_terminal=excluded.is_terminal,
                 payload_json=excluded.payload_json"#,
            params![
                to_store.id.to_string(),
                to_store.state.as_str(),
                to_store.target.as_str(),
                to_store.owner_id,
                to_store.created_at,
                to_store.finished_at,
                if to_store.state.is_terminal() { 1 } else { 0 },
                json,
            ],
        )?;
        Ok(())
    }

    pub fn load_active_jobs(&self) -> StorageResult<Vec<JobRecord>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT payload_json FROM jobs WHERE is_terminal = 0 ORDER BY created_at ASC",
        )?;
        let mut out = Vec::new();
        for row in stmt.query_map([], |r| r.get::<_, String>(0))? {
            if let Ok(job) = serde_json::from_str::<JobRecord>(&row?) {
                out.push(job);
            }
        }
        Ok(out)
    }

    pub fn list_history(
        &self,
        target: JobTarget,
        owner_id: Option<&str>,
        limit: usize,
        before_ts: Option<i64>,
    ) -> StorageResult<Vec<JobRecord>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let lim = limit.clamp(1, 200) as i64;
        let before = before_ts.unwrap_or(i64::MAX);
        let mut out = Vec::new();
        if let Some(owner) = owner_id {
            let mut stmt = conn.prepare(
                r#"SELECT payload_json FROM jobs
                   WHERE is_terminal = 1 AND target = ?1 AND owner_id = ?2 AND COALESCE(finished_at, created_at) < ?3
                   ORDER BY COALESCE(finished_at, created_at) DESC LIMIT ?4"#,
            )?;
            for row in stmt.query_map(params![target.as_str(), owner, before, lim], |r| {
                r.get::<_, String>(0)
            })? {
                if let Ok(j) = serde_json::from_str::<JobRecord>(&row?) {
                    out.push(j);
                }
            }
        } else {
            let mut stmt = conn.prepare(
                r#"SELECT payload_json FROM jobs
                   WHERE is_terminal = 1 AND target = ?1 AND COALESCE(finished_at, created_at) < ?2
                   ORDER BY COALESCE(finished_at, created_at) DESC LIMIT ?3"#,
            )?;
            for row in stmt.query_map(params![target.as_str(), before, lim], |r| {
                r.get::<_, String>(0)
            })? {
                if let Ok(j) = serde_json::from_str::<JobRecord>(&row?) {
                    out.push(j);
                }
            }
        }
        Ok(out)
    }

    pub fn prune_history(&self, max_items: usize) -> StorageResult<()> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.execute(
            r#"DELETE FROM jobs WHERE id IN (
                SELECT id FROM jobs WHERE is_terminal = 1
                ORDER BY COALESCE(finished_at, created_at) DESC
                LIMIT -1 OFFSET ?1
            )"#,
            params![max_items as i64],
        )?;
        Ok(())
    }

    /// Importa historial/cola de un `brDownloader` JSON store si existe.
    pub fn import_legacy_brdownloader_json(&self, path: &Path) -> StorageResult<usize> {
        if !path.exists() {
            return Ok(0);
        }
        let raw = fs::read_to_string(path)?;
        let val: serde_json::Value = serde_json::from_str(&raw)?;
        let mut count = 0usize;
        for key in ["queue", "history"] {
            if let Some(arr) = val.get(key).and_then(|v| v.as_array()) {
                for item in arr {
                    if let Ok(mut job) = serde_json::from_value::<JobRecord>(item.clone()) {
                        if matches!(job.state, JobState::Downloading | JobState::Processing) {
                            job.state = JobState::Failed;
                        }
                        self.save_job(&job)?;
                        count += 1;
                    }
                }
            }
        }
        Ok(count)
    }
}

fn map_track(r: &rusqlite::Row<'_>) -> rusqlite::Result<TrackRecord> {
    Ok(TrackRecord {
        id: r.get(0)?,
        folder_id: r.get(1)?,
        path: r.get(2)?,
        filename: r.get(3)?,
        title: r.get(4)?,
        artist: r.get(5)?,
        album: r.get(6)?,
        track_no: r.get(7)?,
        disc_no: r.get(8)?,
        year: r.get(9)?,
        duration_sec: r.get(10)?,
        bitrate_kbps: r.get(11)?,
        sample_rate: r.get(12)?,
        format: r.get(13)?,
        size: r.get::<_, i64>(14)?.max(0) as u64,
        mtime_ms: r.get(15)?,
        has_cover: r.get::<_, i64>(16)? != 0,
        cover_hash: r.get(17)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use brm_core::{JobProgress, LinkKind, ProviderId};

    #[test]
    fn stores_and_queries_library_and_jobs() {
        let s = Storage::open_in_memory().unwrap();
        let f = s.upsert_folder(Path::new("/tmp/music"), Some("Music")).unwrap();
        assert_eq!(s.list_folders().unwrap().len(), 1);

        let track = TrackRecord {
            id: "t1".into(),
            folder_id: f.id.clone(),
            path: "/tmp/music/a.mp3".into(),
            filename: "Artist - Song.mp3".into(),
            title: "Song".into(),
            artist: "Artist".into(),
            album: "Album".into(),
            track_no: Some(1),
            disc_no: None,
            year: Some(2026),
            duration_sec: Some(180.0),
            bitrate_kbps: Some(320),
            sample_rate: Some(44100),
            format: "mp3".into(),
            size: 1024,
            mtime_ms: 1000,
            has_cover: false,
            cover_hash: None,
        };
        s.replace_folder_tracks(&f.id, &[track]).unwrap();
        assert_eq!(s.count_tracks().unwrap(), 1);
        assert_eq!(s.get_track("t1").unwrap().unwrap().title, "Song");

        s.set_favorite("t1", true).unwrap();
        assert_eq!(s.list_favorites().unwrap(), vec!["t1"]);
        let st = s.record_play("t1").unwrap();
        assert_eq!(st.plays, 1);

        let job = JobRecord {
            id: Uuid::new_v4(),
            provider: ProviderId::Youtube,
            source_kind: LinkKind::Track,
            url: "https://www.youtube.com/watch?v=dQw4w9WgXcQ".into(),
            display_url: "https://www.youtube.com/watch?v=dQw4w9WgXcQ".into(),
            title: Some("Test".into()),
            artist: Some("Art".into()),
            duration_sec: Some(100.0),
            state: JobState::Completed,
            created_at: now_ms(),
            started_at: Some(now_ms()),
            finished_at: Some(now_ms()),
            progress: JobProgress::default(),
            result_name: Some("Art - Test.mp3".into()),
            error: None,
            group: None,
            collisions: vec![],
            resolution: None,
            temp_file: Some("source.mp3".into()),
            membership_verified: None,
            target: JobTarget::Server,
            owner_id: None,
            download_key: Some("secret".into()),
            expires_at: None,
        };
        s.save_job(&job).unwrap();
        let hist = s.list_history(JobTarget::Server, None, 10, None).unwrap();
        assert_eq!(hist.len(), 1);
        assert!(hist[0].url.is_empty(), "terminal job URL must be scrubbed");
        assert!(hist[0].download_key.is_none());
    }
}
