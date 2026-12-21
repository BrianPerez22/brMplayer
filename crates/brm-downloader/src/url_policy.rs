use brm_core::{AppError, LinkKind, ProviderId};
use regex::Regex;
use std::collections::HashSet;
use std::sync::OnceLock;
use url::Url;

const MAX_URL: usize = 2048;

const YT_HOSTS: &[&str] = &["youtube.com", "www.youtube.com", "m.youtube.com", "youtu.be"];
const YTM_HOSTS: &[&str] = &["music.youtube.com"];
const SC_HOSTS: &[&str] = &["soundcloud.com", "www.soundcloud.com", "m.soundcloud.com"];
const SC_RESERVED: &[&str] = &[
    "discover", "search", "stream", "you", "upload", "charts", "settings", "pages",
    "terms-of-use", "jobs", "imprint", "popular", "mobile", "people", "tags", "messages",
    "notifications", "feed",
];
const SC_ARTIST_SUBPAGES: &[&str] = &[
    "tracks", "albums", "sets", "likes", "reposts", "following", "followers",
    "popular-tracks", "comments", "spotlight", "playlists",
];

#[derive(Debug, Clone)]
pub struct RelatedList {
    pub kind: LinkKind,
    pub list_id: String,
    pub canonical_url: String,
}

#[derive(Debug, Clone)]
pub struct ParsedLink {
    pub provider: ProviderId,
    pub kind: LinkKind,
    pub canonical_url: String,
    pub display_url: String,
    pub host: String,
    pub video_id: Option<String>,
    pub list_id: Option<String>,
    pub related: Option<RelatedList>,
    pub warnings: Vec<String>,
}

fn re_yt_video() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"^[A-Za-z0-9_-]{11}$").unwrap())
}
fn re_yt_list() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"^[A-Za-z0-9_-]{10,80}$").unwrap())
}
fn re_ytm_album() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"^MPREb_[A-Za-z0-9_-]{6,60}$").unwrap())
}
fn re_slug() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"^[A-Za-z0-9._~%-]{1,200}$").unwrap())
}
fn re_bandcamp() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"^[a-z0-9][a-z0-9-]{0,60}\.bandcamp\.com$").unwrap())
}
fn re_secret() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"^s-[A-Za-z0-9]{3,40}$").unwrap())
}
fn re_ipv4_like() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"^\d+(\.\d+){0,3}$").unwrap())
}
fn re_hex_ip() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"(?i)^0x[0-9a-f]+$").unwrap())
}

fn reject(code: &str, msg: &str) -> AppError {
    AppError::unprocessable(code, msg)
}

pub fn classify_list_id(list_id: &str) -> (LinkKind, bool) {
    if list_id.starts_with("RD") {
        (LinkKind::Radio, true)
    } else if list_id.starts_with("OLAK5uy_") {
        (LinkKind::Album, true)
    } else if list_id.starts_with("PL") || list_id.starts_with("UU") {
        (LinkKind::Playlist, true)
    } else {
        (LinkKind::Playlist, false)
    }
}

pub fn parse_link(input: &str, enabled: &HashSet<ProviderId>) -> Result<ParsedLink, AppError> {
    let raw = input.trim();
    if raw.is_empty() {
        return Err(reject("invalid_url", "Pega un enlace para continuar."));
    }
    if raw.len() > MAX_URL {
        return Err(reject("too_long", "El enlace es demasiado largo."));
    }
    if raw
        .chars()
        .any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(reject("invalid_url", "El enlace contiene espacios o caracteres no válidos."));
    }

    let u = Url::parse(raw)
        .map_err(|_| reject("invalid_url", "El enlace no es válido. Debe empezar por https://"))?;
    if u.scheme() != "https" {
        return Err(reject("scheme_not_allowed", "Solo se admiten enlaces https://"));
    }
    if !u.username().is_empty() || u.password().is_some() {
        return Err(reject("credentials_not_allowed", "El enlace no puede incluir usuario ni contraseña."));
    }
    if u.port().is_some() {
        return Err(reject("port_not_allowed", "No se admiten enlaces con puerto."));
    }

    let host = u.host_str().unwrap_or("").to_ascii_lowercase();
    if host.ends_with('.') {
        return Err(reject("host_not_allowed", "Servidor no permitido."));
    }
    if host.contains(':')
        || host.starts_with('[')
        || re_ipv4_like().is_match(&host)
        || re_hex_ip().is_match(&host)
    {
        return Err(reject("ip_not_allowed", "No se admiten direcciones IP."));
    }
    if !host.contains('.')
        || host.ends_with(".local")
        || host.ends_with(".internal")
        || host.ends_with(".localhost")
    {
        return Err(reject("host_not_allowed", "No se admiten nombres de servidor locales."));
    }

    let provider = if YTM_HOSTS.contains(&host.as_str()) {
        ProviderId::YoutubeMusic
    } else if YT_HOSTS.contains(&host.as_str()) {
        ProviderId::Youtube
    } else if SC_HOSTS.contains(&host.as_str()) {
        ProviderId::Soundcloud
    } else if re_bandcamp().is_match(&host) {
        ProviderId::Bandcamp
    } else {
        return Err(reject(
            "host_not_allowed",
            "Este servidor no está permitido. Proveedores: YouTube, YouTube Music, SoundCloud y Bandcamp.",
        ));
    };

    if !enabled.contains(&provider) {
        return Err(reject("provider_disabled", "Este proveedor está desactivado en la configuración."));
    }

    let segs: Vec<&str> = u.path().split('/').filter(|s| !s.is_empty()).collect();
    match provider {
        ProviderId::Youtube | ProviderId::YoutubeMusic => parse_youtube(&u, &host, provider, &segs),
        ProviderId::Soundcloud => parse_soundcloud(&host, &segs),
        ProviderId::Bandcamp => parse_bandcamp(&host, &segs),
    }
}

fn yt_base(provider: ProviderId) -> &'static str {
    match provider {
        ProviderId::YoutubeMusic => "https://music.youtube.com",
        _ => "https://www.youtube.com",
    }
}

fn parse_youtube(u: &Url, host: &str, provider: ProviderId, segs: &[&str]) -> Result<ParsedLink, AppError> {
    let base = yt_base(provider);
    let mut warnings = Vec::new();
    let mut video_id: Option<String> = None;
    let mut is_playlist_page = false;

    if host == "youtu.be" {
        if segs.len() == 1 {
            video_id = Some(segs[0].to_string());
        }
    } else if segs == ["watch"] {
        video_id = u.query_pairs().find(|(k, _)| k == "v").map(|(_, v)| v.into_owned());
    } else if segs.len() == 2 && segs[0] == "shorts" {
        video_id = Some(segs[1].to_string());
    } else if segs == ["playlist"] {
        is_playlist_page = true;
    } else if provider == ProviderId::YoutubeMusic
        && segs.len() == 2
        && segs[0] == "browse"
        && re_ytm_album().is_match(segs[1])
    {
        let url = format!("{base}/browse/{}", segs[1]);
        return Ok(ParsedLink {
            provider,
            kind: LinkKind::Album,
            canonical_url: url.clone(),
            display_url: url,
            host: host.to_string(),
            video_id: None,
            list_id: None,
            related: None,
            warnings: vec!["Álbum de YouTube Music: su contenido se comprobará al analizar el enlace.".into()],
        });
    } else {
        return Err(reject(
            "unsupported_resource",
            "Este enlace no es una canción ni una lista compatible.",
        ));
    }

    let list_param = u.query_pairs().find(|(k, _)| k == "list").map(|(_, v)| v.into_owned());
    let mut list_id: Option<String> = None;
    if let Some(lp) = list_param {
        if lp == "LL" || lp == "WL" {
            if is_playlist_page {
                return Err(reject(
                    "unsupported_resource",
                    "Las listas privadas («Me gusta», «Ver más tarde») no son compatibles.",
                ));
            }
        } else if re_yt_list().is_match(&lp) {
            list_id = Some(lp);
        } else if is_playlist_page {
            return Err(reject("invalid_url", "El identificador de la lista no es válido."));
        } else {
            warnings.push("Se ignoró un parámetro «list» no reconocido; solo se descargará esta canción.".into());
        }
    }

    if is_playlist_page {
        let lid = list_id.ok_or_else(|| reject("invalid_url", "Falta el identificador de la lista."))?;
        let (kind, known) = classify_list_id(&lid);
        if !known {
            warnings.push("Tipo de lista no reconocido: se tratará como lista.".into());
        }
        let url = format!("{base}/playlist?list={lid}");
        return Ok(ParsedLink {
            provider,
            kind,
            canonical_url: url.clone(),
            display_url: url,
            host: host.to_string(),
            video_id: None,
            list_id: Some(lid),
            related: None,
            warnings,
        });
    }

    let vid = video_id
        .filter(|id| re_yt_video().is_match(id))
        .ok_or_else(|| reject("invalid_url", "No se pudo identificar la canción del enlace."))?;
    let url = format!("{base}/watch?v={vid}");
    let related = list_id.as_ref().map(|lid| {
        let (kind, _) = classify_list_id(lid);
        RelatedList {
            kind,
            list_id: lid.clone(),
            canonical_url: format!("{base}/playlist?list={lid}"),
        }
    });
    Ok(ParsedLink {
        provider,
        kind: LinkKind::Track,
        canonical_url: url.clone(),
        display_url: url,
        host: host.to_string(),
        video_id: Some(vid),
        list_id,
        related,
        warnings,
    })
}

fn parse_soundcloud(host: &str, segs: &[&str]) -> Result<ParsedLink, AppError> {
    for s in segs {
        if !re_slug().is_match(s) {
            return Err(reject("invalid_url", "El enlace de SoundCloud contiene caracteres no válidos."));
        }
    }
    let Some(first) = segs.first() else {
        return Err(reject("unsupported_resource", "Este enlace de SoundCloud no es válido."));
    };
    if SC_RESERVED.contains(&first.to_ascii_lowercase().as_str()) {
        return Err(reject("unsupported_resource", "Este enlace de SoundCloud no es una canción ni una lista."));
    }
    let base = "https://soundcloud.com";
    if segs.len() == 2 || (segs.len() == 3 && re_secret().is_match(segs[2])) {
        if SC_ARTIST_SUBPAGES.contains(&segs[1].to_ascii_lowercase().as_str()) {
            return Err(reject("unsupported_resource", "Las páginas de artista no se admiten."));
        }
        let pub_url = format!("{base}/{}/{}", segs[0], segs[1]);
        let full = if segs.len() == 3 {
            format!("{pub_url}/{}", segs[2])
        } else {
            pub_url.clone()
        };
        return Ok(ParsedLink {
            provider: ProviderId::Soundcloud,
            kind: LinkKind::Track,
            canonical_url: full,
            display_url: pub_url,
            host: host.to_string(),
            video_id: None,
            list_id: None,
            related: None,
            warnings: vec![],
        });
    }
    if (segs.len() == 3 || (segs.len() == 4 && re_secret().is_match(segs[3])))
        && segs[1].eq_ignore_ascii_case("sets")
    {
        let pub_url = format!("{base}/{}/sets/{}", segs[0], segs[2]);
        let full = if segs.len() == 4 {
            format!("{pub_url}/{}", segs[3])
        } else {
            pub_url.clone()
        };
        return Ok(ParsedLink {
            provider: ProviderId::Soundcloud,
            kind: LinkKind::Playlist,
            canonical_url: full,
            display_url: pub_url,
            host: host.to_string(),
            video_id: None,
            list_id: None,
            related: None,
            warnings: vec!["SoundCloud no distingue álbumes de listas: se trata como lista.".into()],
        });
    }
    Err(reject("unsupported_resource", "Este enlace de SoundCloud no es compatible."))
}

fn parse_bandcamp(host: &str, segs: &[&str]) -> Result<ParsedLink, AppError> {
    if segs.len() == 2 && (segs[0] == "track" || segs[0] == "album") && re_slug().is_match(segs[1]) {
        let kind = if segs[0] == "album" {
            LinkKind::Album
        } else {
            LinkKind::Track
        };
        let url = format!("https://{host}/{}/{}", segs[0], segs[1]);
        return Ok(ParsedLink {
            provider: ProviderId::Bandcamp,
            kind,
            canonical_url: url.clone(),
            display_url: url,
            host: host.to_string(),
            video_id: None,
            list_id: None,
            related: None,
            warnings: vec![],
        });
    }
    Err(reject(
        "unsupported_resource",
        "En Bandcamp solo se admiten enlaces de canción (/track/…) o de álbum (/album/…).",
    ))
}

pub fn parse_entry_url(url: &str, enabled: &HashSet<ProviderId>) -> Option<ParsedLink> {
    parse_link(url, enabled)
        .ok()
        .filter(|p| p.kind == LinkKind::Track)
}

pub fn youtube_watch_url(provider: ProviderId, id: &str) -> Option<String> {
    if !re_yt_video().is_match(id) {
        return None;
    }
    if !matches!(provider, ProviderId::Youtube | ProviderId::YoutubeMusic) {
        return None;
    }
    Some(format!("{}/watch?v={id}", yt_base(provider)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use brm_core::PROVIDER_IDS;

    fn all() -> HashSet<ProviderId> {
        PROVIDER_IDS.iter().copied().collect()
    }

    #[test]
    fn parses_canonical_youtube_watch_and_strips_junk() {
        let p = parse_link("https://youtu.be/dQw4w9WgXcQ?si=tracking123", &all()).unwrap();
        assert_eq!(p.provider, ProviderId::Youtube);
        assert_eq!(p.kind, LinkKind::Track);
        assert_eq!(p.canonical_url, "https://www.youtube.com/watch?v=dQw4w9WgXcQ");
    }

    #[test]
    fn rejects_spoofed_hosts_ips_and_http() {
        assert!(parse_link("https://youtube.com.evil.com/watch?v=dQw4w9WgXcQ", &all()).is_err());
        assert!(parse_link("http://www.youtube.com/watch?v=dQw4w9WgXcQ", &all()).is_err());
        assert!(parse_link("https://127.0.0.1/watch?v=dQw4w9WgXcQ", &all()).is_err());
        assert!(parse_link("https://user:pass@youtube.com/watch?v=dQw4w9WgXcQ", &all()).is_err());
    }

    #[test]
    fn redacts_private_soundcloud_secret_in_display_url() {
        let p = parse_link("https://soundcloud.com/artist/song/s-abc123XYZ", &all()).unwrap();
        assert_eq!(p.display_url, "https://soundcloud.com/artist/song");
        assert!(p.canonical_url.ends_with("/s-abc123XYZ"));
    }
}
