use axum::body::Body;
use axum::http::{header, HeaderMap, HeaderValue, Response, StatusCode};
use brm_library::mime_for_audio;
use std::io::SeekFrom;
use std::path::Path;
use tokio::fs::File;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio_util::io::ReaderStream;

/// Parsea una cabecera HTTP `Range: bytes=start-end` simple.
pub fn parse_range(hdr: &str, total: u64) -> Option<(u64, u64)> {
    let s = hdr.trim().strip_prefix("bytes=")?;
    if s.contains(',') {
        return None;
    }
    let (a, b) = s.split_once('-')?;
    if a.is_empty() {
        let suffix: u64 = b.parse().ok()?;
        if suffix == 0 || total == 0 {
            return None;
        }
        let start = total.saturating_sub(suffix);
        return Some((start, total - 1));
    }
    let start: u64 = a.parse().ok()?;
    if start >= total {
        return None;
    }
    let end = if b.is_empty() {
        total - 1
    } else {
        b.parse::<u64>().ok()?.min(total - 1)
    };
    if end < start {
        return None;
    }
    Some((start, end))
}

pub async fn stream_audio_file(path: &Path, headers: &HeaderMap, attachment_name: Option<&str>) -> Response<Body> {
    let mut file = match File::open(path).await {
        Ok(f) => f,
        Err(_) => {
            return Response::builder()
                .status(StatusCode::NOT_FOUND)
                .body(Body::from("Archivo no encontrado"))
                .unwrap();
        }
    };
    let meta = match file.metadata().await {
        Ok(m) => m,
        Err(_) => {
            return Response::builder()
                .status(StatusCode::INTERNAL_SERVER_ERROR)
                .body(Body::empty())
                .unwrap();
        }
    };
    let total = meta.len();
    let mime = mime_for_audio(path);

    let range = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .map(|s| (s, parse_range(s, total)));

    if let Some((_, Some((start, end)))) = range {
        let len = end - start + 1;
        if file.seek(SeekFrom::Start(start)).await.is_err() {
            return Response::builder()
                .status(StatusCode::INTERNAL_SERVER_ERROR)
                .body(Body::empty())
                .unwrap();
        }
        let stream = ReaderStream::new(file.take(len));
        let mut resp = Response::builder()
            .status(StatusCode::PARTIAL_CONTENT)
            .header(header::CONTENT_TYPE, mime)
            .header(header::ACCEPT_RANGES, "bytes")
            .header(header::CONTENT_LENGTH, len.to_string())
            .header(header::CONTENT_RANGE, format!("bytes {start}-{end}/{total}"));
        if let Some(name) = attachment_name {
            resp = resp.header(header::CONTENT_DISPOSITION, disposition(name));
        }
        return resp.body(Body::from_stream(stream)).unwrap();
    }

    if let Some((_, None)) = range {
        return Response::builder()
            .status(StatusCode::RANGE_NOT_SATISFIABLE)
            .header(header::CONTENT_RANGE, format!("bytes */{total}"))
            .body(Body::empty())
            .unwrap();
    }

    let stream = ReaderStream::new(file);
    let mut resp = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, mime)
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_LENGTH, total.to_string());
    if let Some(name) = attachment_name {
        resp = resp.header(header::CONTENT_DISPOSITION, disposition(name));
    }
    resp.body(Body::from_stream(stream)).unwrap()
}

fn disposition(name: &str) -> HeaderValue {
    let clean: String = name
        .chars()
        .filter(|c| !c.is_control() && *c != '"' && *c != '\\' && *c != '/' )
        .collect();
    let v = format!("attachment; filename=\"{clean}\"");
    HeaderValue::from_str(&v).unwrap_or_else(|_| HeaderValue::from_static("attachment"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_http_ranges() {
        assert_eq!(parse_range("bytes=0-99", 1000), Some((0, 99)));
        assert_eq!(parse_range("bytes=500-", 1000), Some((500, 999)));
        assert_eq!(parse_range("bytes=-100", 1000), Some((900, 999)));
        assert_eq!(parse_range("bytes=1500-2000", 1000), None);
    }
}
