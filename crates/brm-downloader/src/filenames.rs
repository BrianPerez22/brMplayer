use regex::Regex;
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;
use unicode_normalization::UnicodeNormalization;

fn re_reserved() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"(?i)^(con|prn|aux|nul|com[1-9]|lpt[1-9])$").unwrap())
}
fn re_parens() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"\([^)]*\)|\[[^\]]*\]").unwrap())
}
fn re_non_alnum() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"[^\p{L}\p{N}]+").unwrap())
}
fn re_topic() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"(?i)\s+-\s+Topic$").unwrap())
}

pub fn sanitize_name(input: &str, fallback: &str, max_bytes: usize) -> String {
    let mut s: String = input
        .nfc()
        .map(|c| {
            if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
                '_'
            } else {
                c
            }
        })
        .collect();
    s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    s = s.trim_matches(|c: char| c == '.' || c.is_whitespace()).to_string();
    if s.is_empty() || s.chars().all(|c| c == '_') {
        s = fallback.to_string();
    }
    if re_reserved().is_match(&s) {
        s.push('_');
    }
    while s.len() > max_bytes && s.chars().count() > 1 {
        s.pop();
    }
    let s = s.trim_end_matches(|c: char| c == '.' || c.is_whitespace()).to_string();
    if s.is_empty() { fallback.to_string() } else { s }
}

pub fn normalize_for_match(input: &str) -> String {
    let folded: String = input
        .nfd()
        .filter(|c| !matches!(c, '\u{0300}'..='\u{036f}'))
        .flat_map(|c| c.to_lowercase())
        .collect();
    let stripped = re_parens().replace_all(&folded, " ");
    re_non_alnum()
        .replace_all(&stripped, " ")
        .trim()
        .to_string()
}

pub fn build_base_name(artist: Option<&str>, title: Option<&str>, fallback: &str) -> String {
    let t = title.unwrap_or("").trim();
    let a_raw = artist.unwrap_or("").trim();
    let a = re_topic().replace(a_raw, "").trim().to_string();
    if t.is_empty() {
        return if a.is_empty() {
            sanitize_name(fallback, fallback, 150)
        } else {
            sanitize_name(&format!("{a} - {fallback}"), fallback, 150)
        };
    }
    if a.is_empty() {
        return sanitize_name(t, fallback, 150);
    }
    let nt = normalize_for_match(t);
    let na = normalize_for_match(&a);
    if !na.is_empty() && nt.starts_with(&format!("{na} ")) {
        sanitize_name(t, fallback, 150)
    } else {
        sanitize_name(&format!("{a} - {t}"), fallback, 150)
    }
}

pub fn alt_name(base: &str, ext: &str, n: u32) -> String {
    format!("{base} ({n}){ext}")
}

pub fn safe_join(root: &Path, name: &str) -> Result<PathBuf, &'static str> {
    if name.is_empty()
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
        || name == "."
        || name == ".."
    {
        return Err("Nombre de archivo no válido");
    }
    let p = Path::new(name);
    if p.components().count() != 1 || !matches!(p.components().next(), Some(Component::Normal(_))) {
        return Err("Ruta fuera del directorio permitido");
    }
    Ok(root.join(p))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_and_builds_names() {
        assert_eq!(sanitize_name("../evil:name?.mp3", "audio", 150), "_evil_name_.mp3");
        assert_eq!(build_base_name(Some("Artist - Topic"), Some("Song"), "x"), "Artist - Song");
        assert_eq!(build_base_name(Some("Daft Punk"), Some("Daft Punk - One More Time"), "x"), "Daft Punk - One More Time");
        assert!(safe_join(Path::new("/tmp/music"), "../x.mp3").is_err());
        assert_eq!(safe_join(Path::new("/tmp/music"), "ok.mp3").unwrap(), PathBuf::from("/tmp/music/ok.mp3"));
    }
}
