use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const PROVIDER_IDS: &[ProviderId] = &[
    ProviderId::Youtube,
    ProviderId::YoutubeMusic,
    ProviderId::Soundcloud,
    ProviderId::Bandcamp,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProviderId {
    Youtube,
    YoutubeMusic,
    Soundcloud,
    Bandcamp,
}

impl ProviderId {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Youtube => "youtube",
            Self::YoutubeMusic => "youtube-music",
            Self::Soundcloud => "soundcloud",
            Self::Bandcamp => "bandcamp",
        }
    }

    pub fn from_str_loose(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "youtube" => Some(Self::Youtube),
            "youtube-music" | "youtubemusic" => Some(Self::YoutubeMusic),
            "soundcloud" => Some(Self::Soundcloud),
            "bandcamp" => Some(Self::Bandcamp),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkKind {
    Track,
    Album,
    Playlist,
    Radio,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    Pending,
    Queued,
    Downloading,
    Processing,
    Completed,
    Failed,
    Cancelled,
    NeedsDecision,
    Ready,
}

impl JobState {
    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }

    pub fn is_active(&self) -> bool {
        matches!(
            self,
            Self::Pending
                | Self::Queued
                | Self::Downloading
                | Self::Processing
                | Self::NeedsDecision
                | Self::Ready
        )
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Queued => "queued",
            Self::Downloading => "downloading",
            Self::Processing => "processing",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::NeedsDecision => "needs_decision",
            Self::Ready => "ready",
        }
    }

    pub fn from_db(s: &str) -> Self {
        match s {
            "pending" => Self::Pending,
            "queued" => Self::Queued,
            "downloading" => Self::Downloading,
            "processing" => Self::Processing,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            "cancelled" => Self::Cancelled,
            "needs_decision" => Self::NeedsDecision,
            "ready" => Self::Ready,
            _ => Self::Failed,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobTarget {
    Server,
    Device,
}

impl Default for JobTarget {
    fn default() -> Self {
        Self::Server
    }
}

impl JobTarget {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Server => "server",
            Self::Device => "device",
        }
    }

    pub fn from_db(s: &str) -> Self {
        match s {
            "device" => Self::Device,
            _ => Self::Server,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProgressStage {
    Waiting,
    Downloading,
    Converting,
    Publishing,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct JobProgress {
    pub percent: Option<f64>,
    pub stage: Option<ProgressStage>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobError {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobGroup {
    pub id: Uuid,
    pub title: Option<String>,
    pub position: i32,
    pub size: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CollisionType {
    ExactName,
    SimilarName,
    SameContent,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Collision {
    #[serde(rename = "type")]
    pub kind: CollisionType,
    pub name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobResolution {
    Skipped,
    KeptBoth,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobRecord {
    pub id: Uuid,
    pub provider: ProviderId,
    pub source_kind: LinkKind,
    pub url: String,
    pub display_url: String,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub duration_sec: Option<f64>,
    pub state: JobState,
    pub created_at: i64,
    pub started_at: Option<i64>,
    pub finished_at: Option<i64>,
    pub progress: JobProgress,
    pub result_name: Option<String>,
    pub error: Option<JobError>,
    pub group: Option<JobGroup>,
    pub collisions: Vec<Collision>,
    pub resolution: Option<JobResolution>,
    pub temp_file: Option<String>,
    pub membership_verified: Option<bool>,
    pub target: JobTarget,
    pub owner_id: Option<String>,
    pub download_key: Option<String>,
    pub expires_at: Option<i64>,
}

/// DTO público de un trabajo (nunca expone `url`, `owner_id`, `temp_file` ni `download_key` salvo en `downloadUrl`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobDto {
    pub id: Uuid,
    pub provider: ProviderId,
    pub source_kind: LinkKind,
    pub display_url: String,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub duration_sec: Option<f64>,
    pub state: JobState,
    pub created_at: i64,
    pub started_at: Option<i64>,
    pub finished_at: Option<i64>,
    pub progress: JobProgress,
    pub result_name: Option<String>,
    pub error: Option<JobError>,
    pub group: Option<JobGroup>,
    pub collisions: Vec<Collision>,
    pub resolution: Option<JobResolution>,
    pub membership_verified: Option<bool>,
    pub target: JobTarget,
    pub expires_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub download_url: Option<String>,
}

impl JobRecord {
    pub fn to_dto(&self, api_base: &str) -> JobDto {
        let download_url = if self.target == JobTarget::Device && self.state == JobState::Ready {
            self.download_key
                .as_ref()
                .map(|k| format!("{api_base}/downloader/device/jobs/{}/file?k={k}", self.id))
        } else {
            None
        };
        JobDto {
            id: self.id,
            provider: self.provider,
            source_kind: self.source_kind,
            display_url: self.display_url.clone(),
            title: self.title.clone(),
            artist: self.artist.clone(),
            duration_sec: self.duration_sec,
            state: self.state,
            created_at: self.created_at,
            started_at: self.started_at,
            finished_at: self.finished_at,
            progress: self.progress.clone(),
            result_name: self.result_name.clone(),
            error: self.error.clone(),
            group: self.group.clone(),
            collisions: self.collisions.clone(),
            resolution: self.resolution,
            membership_verified: self.membership_verified,
            target: self.target,
            expires_at: self.expires_at,
            download_url,
        }
    }

    pub fn scrub_secrets(&mut self) {
        self.url.clear();
        self.download_key = None;
        self.temp_file = None;
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackRecord {
    pub id: String,
    pub folder_id: String,
    pub path: String,
    pub filename: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub track_no: Option<u32>,
    pub disc_no: Option<u32>,
    pub year: Option<u32>,
    pub duration_sec: Option<f64>,
    pub bitrate_kbps: Option<u32>,
    pub sample_rate: Option<u32>,
    pub format: String,
    pub size: u64,
    pub mtime_ms: i64,
    pub has_cover: bool,
    pub cover_hash: Option<String>,
}

/// DTO de compatibilidad con `brplayer 2.0` (`/api/canciones`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompatSongDto {
    pub id: String,
    pub nombre: String,
    pub url: String,
    pub fecha: String,
    pub size: u64,
    pub titulo: String,
    pub artista: String,
    pub album: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pista: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub caratula: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaylistRecord {
    pub id: String,
    pub name: String,
    pub track_ids: Vec<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FolderRecord {
    pub id: String,
    pub path: String,
    pub label: String,
    pub enabled: bool,
    pub added_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackStat {
    pub track_id: String,
    pub plays: u64,
    pub last_played_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CapabilitiesDto {
    pub version: String,
    pub mode: String,
    pub mode_reason: String,
    pub auth_required: bool,
    pub device_downloads: bool,
    pub local_folders_editable: bool,
    pub rooms_enabled: bool,
    pub downloader_enabled: bool,
    pub providers: Vec<ProviderId>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum SystemEvent {
    LibraryUpdated { total: usize },
    JobUpdated(JobDto),
    JobRemoved { id: Uuid },
}

pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}
