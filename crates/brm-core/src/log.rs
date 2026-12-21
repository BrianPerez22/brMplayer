use regex::Regex;
use std::sync::OnceLock;

/// Redacta parámetros de consulta (`?foo=bar`) de cualquier URL antes de escribir logs.
pub fn redact_urls(input: &str) -> String {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"(https?://[^\s?#]+)\?[^\s#]*").expect("valid regex"));
    re.replace_all(input, "$1?[redacted]").into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_query_strings() {
        let s = "GET https://example.com/file?k=secret123&a=b failed";
        assert_eq!(redact_urls(s), "GET https://example.com/file?[redacted] failed");
    }
}
