use brm_core::{Config, FailureCode};
use regex::Regex;
use std::path::Path;
use std::process::Stdio;
use std::sync::OnceLock;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::watch;

pub const ENTRY_TAG: &str = "BRDL_ENTRY";
pub const PROGRESS_TAG: &str = "BRDL_DL";

const FIELDS: &[&str] = &[
    "id",
    "url",
    "webpage_url",
    "title",
    "uploader",
    "duration",
    "playlist_id",
    "playlist_title",
    "playlist_count",
    "artist",
    "album",
];

fn entry_template() -> String {
    let mut parts = vec![ENTRY_TAG.to_string()];
    for f in FIELDS {
        parts.push(format!("%({f})s"));
    }
    parts.join("\t")
}

fn common_args(cfg: &Config) -> Vec<String> {
    let mut a = vec![
        "--ignore-config".into(),
        "--no-colors".into(),
        "--no-cache-dir".into(),
        "--socket-timeout".into(),
        "30".into(),
        "--retries".into(),
        "3".into(),
    ];
    if !cfg.deno_path.is_empty() && cfg.deno_path != "deno" {
        a.push("--js-runtimes".into());
        a.push(format!("deno:{}", cfg.deno_path));
    }
    if !cfg.ffmpeg_path.is_empty() && cfg.ffmpeg_path != "ffmpeg" {
        a.push("--ffmpeg-location".into());
        a.push(cfg.ffmpeg_path.clone());
    }
    a
}

pub fn build_download_args(cfg: &Config, url: &str, dir: &Path) -> Vec<String> {
    let mut a = common_args(cfg);
    a.extend([
        "--no-playlist".into(),
        "--newline".into(),
        "--progress-template".into(),
        format!("download:{PROGRESS_TAG} %(progress.downloaded_bytes)s %(progress.total_bytes)s %(progress.total_bytes_estimate)s"),
        "-f".into(),
        "bestaudio/best".into(),
        "-x".into(),
        "--audio-format".into(),
        "mp3".into(),
        "--audio-quality".into(),
        cfg.mp3_quality.to_string(),
        "--embed-metadata".into(),
        "--embed-thumbnail".into(),
        "--convert-thumbnails".into(),
        "jpg".into(),
        "--write-info-json".into(),
        "--no-mtime".into(),
        "--max-filesize".into(),
        format!("{}M", cfg.max_file_size_mb),
        "-P".into(),
        dir.to_string_lossy().into_owned(),
        "-o".into(),
        "source.%(ext)s".into(),
        "--".into(),
        url.into(),
    ]);
    a
}

pub fn build_analyze_args(cfg: &Config, url: &str, is_list: bool) -> Vec<String> {
    let mut a = common_args(cfg);
    a.extend([
        "--no-warnings".into(),
        "--skip-download".into(),
        "--print".into(),
        entry_template(),
    ]);
    if is_list {
        a.extend([
            "--flat-playlist".into(),
            "--yes-playlist".into(),
            "--playlist-end".into(),
            (cfg.max_playlist_items + 1).to_string(),
        ]);
    } else {
        a.push("--no-playlist".into());
    }
    a.push("--".into());
    a.push(url.into());
    a
}

#[derive(Debug, Clone)]
pub struct RawEntry {
    pub id: String,
    pub url: Option<String>,
    pub webpage_url: Option<String>,
    pub title: Option<String>,
    pub uploader: Option<String>,
    pub duration_sec: Option<f64>,
    pub playlist_id: Option<String>,
    pub playlist_title: Option<String>,
    pub playlist_count: Option<u32>,
    pub artist: Option<String>,
    pub album: Option<String>,
}

fn na(s: Option<&&str>) -> Option<String> {
    let v = s?.trim();
    if v.is_empty() || v == "NA" || v == "None" {
        None
    } else {
        Some(v.to_string())
    }
}

fn num(s: Option<&&str>) -> Option<f64> {
    let v = na(s)?;
    v.parse::<f64>().ok().filter(|n| n.is_finite() && *n >= 0.0)
}

pub fn parse_analyze_output(stdout: &str) -> (Vec<RawEntry>, usize) {
    let mut entries = Vec::new();
    let mut malformed = 0usize;
    let prefix = format!("{ENTRY_TAG}\t");
    for line in stdout.lines() {
        if !line.starts_with(&prefix) {
            continue;
        }
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() != FIELDS.len() + 1 {
            malformed += 1;
            continue;
        }
        let Some(id) = na(f.get(1)) else {
            malformed += 1;
            continue;
        };
        entries.push(RawEntry {
            id,
            url: na(f.get(2)),
            webpage_url: na(f.get(3)),
            title: na(f.get(4)),
            uploader: na(f.get(5)),
            duration_sec: num(f.get(6)),
            playlist_id: na(f.get(7)),
            playlist_title: na(f.get(8)),
            playlist_count: num(f.get(9)).map(|n| n as u32),
            artist: na(f.get(10)),
            album: na(f.get(11)),
        });
    }
    (entries, malformed)
}

#[derive(Debug, Clone, PartialEq)]
pub enum ProgressEvent {
    Percent(Option<f64>),
    StageDownloading,
    StageConverting,
}

pub fn parse_progress_line(line: &str) -> Option<ProgressEvent> {
    let prefix = format!("{PROGRESS_TAG} ");
    if line.starts_with(&prefix) {
        let mut parts = line.split_whitespace();
        let _tag = parts.next();
        let d = parts.next()?.parse::<f64>().ok()?;
        let t_raw = parts.next()?;
        let e_raw = parts.next();
        let total = if t_raw != "NA" {
            t_raw.parse::<f64>().ok()
        } else {
            e_raw.and_then(|s| s.parse::<f64>().ok())
        };
        if let Some(tot) = total.filter(|n| n.is_finite() && *n > 0.0) {
            let pct = ((d / tot) * 1000.0).round() / 10.0;
            return Some(ProgressEvent::Percent(Some(pct.clamp(0.0, 100.0))));
        }
        return Some(ProgressEvent::Percent(None));
    }
    static RE_CONV: OnceLock<Regex> = OnceLock::new();
    let re = RE_CONV.get_or_init(|| {
        Regex::new(r"^\[(ExtractAudio|Metadata|EmbedThumbnail|ThumbnailsConvertor|FixupM4a|FixupM3u8|VideoConvertor)\]").unwrap()
    });
    if re.is_match(line) {
        return Some(ProgressEvent::StageConverting);
    }
    if line.starts_with("[download] Destination:") {
        return Some(ProgressEvent::StageDownloading);
    }
    None
}

pub fn classify_failure(stderr: &str, exit_code: Option<i32>) -> (FailureCode, String) {
    let s = stderr.to_ascii_lowercase();
    if ["video unavailable", "not available", "has been removed", "private video", "video is private", "members-only", "is private"]
        .iter()
        .any(|p| s.contains(p))
    {
        return (FailureCode::Unavailable, "El contenido no está disponible o es privado.".into());
    }
    if ["sign in to confirm", "not a bot", "cookies", "age-restricted", "confirm your age"]
        .iter()
        .any(|p| s.contains(p))
    {
        return (FailureCode::AuthRequired, "La plataforma exige iniciar sesión o verificar la edad.".into());
    }
    if s.contains("http error 429") || s.contains("too many requests") {
        return (FailureCode::RateLimited, "La plataforma está limitando las peticiones. Inténtalo más tarde.".into());
    }
    if s.contains("http error 403") || s.contains("forbidden") {
        return (FailureCode::Forbidden, "La plataforma rechazó la descarga (acceso denegado).".into());
    }
    if s.contains("unsupported url") {
        return (FailureCode::Unsupported, "La plataforma no reconoce este enlace.".into());
    }
    if s.contains("larger than max-filesize") || s.contains("file is larger") {
        return (FailureCode::TooLarge, "El archivo supera el tamaño máximo permitido.".into());
    }
    if ["ffmpeg", "ffprobe", "postprocessing", "conversion failed"]
        .iter()
        .any(|p| s.contains(p))
    {
        return (FailureCode::ConversionFailed, "No se pudo convertir el audio a MP3. Comprueba FFmpeg.".into());
    }
    if ["getaddrinfo", "temporary failure", "timed out", "network is unreachable", "connection reset", "connection refused", "unable to download"]
        .iter()
        .any(|p| s.contains(p))
    {
        return (FailureCode::Network, "Error de red al descargar. Comprueba la conexión.".into());
    }
    let code = exit_code
        .map(|c| c.to_string())
        .unwrap_or_else(|| "desconocido".into());
    (
        FailureCode::DownloadFailed,
        format!("La descarga falló (código de salida {code})."),
    )
}

/// Aplica un entorno mínimo para no filtrar secretos (`BRM_PASSWORD`, etc.) a subprocesos externos.
pub fn configure_minimal_env(cmd: &mut Command) {
    cmd.env_clear();
    for key in ["PATH", "HOME", "LANG", "LC_ALL", "TMPDIR", "SSL_CERT_FILE", "SSL_CERT_DIR"] {
        if let Ok(val) = std::env::var(key) {
            cmd.env(key, val);
        }
    }
    // Crear su propio grupo de procesos para poder cancelar yt-dlp + ffmpeg juntos
    #[cfg(unix)]
    unsafe {
        cmd.pre_exec(|| {
            libc::setpgid(0, 0);
            Ok(())
        });
    }
}

pub fn kill_process_group(pid: Option<u32>, force: bool) {
    #[cfg(unix)]
    if let Some(p) = pid {
        let sig = if force { libc::SIGKILL } else { libc::SIGTERM };
        unsafe {
            libc::kill(-(p as i32), sig);
        }
    }
}

pub struct RunOutput {
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
    pub cancelled: bool,
}

const MAX_STDERR: usize = 64 * 1024;
const MAX_STDOUT: usize = 4 * 1024 * 1024;

pub async fn run_command_streaming<F>(
    bin: &str,
    args: &[String],
    timeout_ms: u64,
    mut cancel_rx: Option<watch::Receiver<bool>>,
    mut on_line: F,
) -> Result<RunOutput, String>
where
    F: FnMut(&str) + Send,
{
    let mut cmd = Command::new(bin);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    configure_minimal_env(&mut cmd);

    let mut child = cmd.spawn().map_err(|e| format!("No se pudo ejecutar {bin}: {e}"))?;
    let pid = child.id();

    let stdout = child.stdout.take().expect("stdout piped");
    let stderr = child.stderr.take().expect("stderr piped");

    let stderr_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        let _ = stderr.take(MAX_STDERR as u64).read_to_end(&mut buf).await;
        String::from_utf8_lossy(&buf).into_owned()
    });

    let mut reader = BufReader::new(stdout).lines();
    let mut captured_stdout = String::new();
    let deadline = tokio::time::sleep(std::time::Duration::from_millis(timeout_ms));
    tokio::pin!(deadline);

    let mut timed_out = false;
    let mut cancelled = false;

    loop {
        tokio::select! {
            _ = &mut deadline => {
                timed_out = true;
                kill_process_group(pid, false);
                tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                kill_process_group(pid, true);
                let _ = child.kill().await;
                break;
            }
            changed = async {
                match cancel_rx.as_mut() {
                    Some(rx) => {
                        let _ = rx.changed().await;
                        *rx.borrow()
                    }
                    None => std::future::pending::<bool>().await,
                }
            } => {
                if changed {
                    cancelled = true;
                    kill_process_group(pid, false);
                    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                    kill_process_group(pid, true);
                    let _ = child.kill().await;
                    break;
                }
            }
            line_res = reader.next_line() => {
                match line_res {
                    Ok(Some(line)) => {
                        on_line(&line);
                        if captured_stdout.len() < MAX_STDOUT {
                            captured_stdout.push_str(&line);
                            captured_stdout.push('\n');
                        }
                    }
                    Ok(None) => break,
                    Err(_) => break,
                }
            }
        }
    }

    let status = child.wait().await.ok();
    let err_str = stderr_task.await.unwrap_or_default();

    Ok(RunOutput {
        exit_code: status.and_then(|s| s.code()),
        stdout: captured_stdout,
        stderr: err_str,
        timed_out,
        cancelled,
    })
}

pub async fn tool_version(bin: &str) -> Option<String> {
    let mut cmd = Command::new(bin);
    let arg = if bin.contains("ffmpeg") { "-version" } else { "--version" };
    cmd.arg(arg).stdout(Stdio::piped()).stderr(Stdio::null());
    configure_minimal_env(&mut cmd);
    let out = tokio::time::timeout(std::time::Duration::from_secs(5), cmd.output())
        .await
        .ok()?
        .ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()
        .map(|s| s.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_progress_and_stage() {
        assert_eq!(
            parse_progress_line("BRDL_DL 500 1000 NA"),
            Some(ProgressEvent::Percent(Some(50.0)))
        );
        assert_eq!(
            parse_progress_line("[ExtractAudio] Destination: x.mp3"),
            Some(ProgressEvent::StageConverting)
        );
    }

    #[test]
    fn classifies_common_errors() {
        let (code, _) = classify_failure("ERROR: Private video", Some(1));
        assert_eq!(code, FailureCode::Unavailable);
        let (code2, _) = classify_failure("HTTP Error 429: Too Many Requests", Some(1));
        assert_eq!(code2, FailureCode::RateLimited);
    }
}
