/// Prefixes that look like ticket keys but are not.
const NOT_PROJECTS: [&str; 16] = [
    "UTF", "SHA", "ISO", "CVE", "RFC", "HTTP", "TLS", "SSL", "AES", "RSA", "MD", "GPT", "CWE",
    "ES", "PEP", "UTC",
];

/// Find ticket keys such as `ABC-123`, in order, without repeats.
pub fn find_keys(text: &str, projects: &[String]) -> Vec<String> {
    let b = text.as_bytes();
    let mut out: Vec<String> = vec![];
    let mut i = 0;
    while i < b.len() {
        let boundary = i == 0 || !b[i - 1].is_ascii_alphanumeric();
        if !(boundary && b[i].is_ascii_alphabetic()) {
            i += 1;
            continue;
        }
        let start = i;
        while i < b.len() && b[i].is_ascii_alphanumeric() {
            i += 1;
        }
        let prefix = &text[start..i];
        if i >= b.len() || b[i] != b'-' {
            continue;
        }
        let digits = i + 1;
        let mut end = digits;
        while end < b.len() && b[end].is_ascii_digit() {
            end += 1;
        }
        let ends_clean = end == b.len() || !b[end].is_ascii_alphanumeric();
        let upper = prefix.to_ascii_uppercase();
        // Branch names are often lower case, so that is accepted for known projects only.
        let known = projects.iter().any(|p| p.eq_ignore_ascii_case(prefix));
        let plausible = projects.is_empty()
            && prefix == upper
            && (2..=10).contains(&prefix.len())
            && !NOT_PROJECTS.contains(&prefix);
        if end > digits && b[digits] != b'0' && ends_clean && (known || plausible) {
            let key = format!("{upper}-{}", &text[digits..end]);
            if !out.contains(&key) {
                out.push(key);
            }
            i = end;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_keys_in_titles_and_branches() {
        assert_eq!(find_keys("feature/ABC-123-retry ABC-123 XY2-7", &[]), ["ABC-123", "XY2-7"]);
        assert_eq!(find_keys("feature/abc-123-retry", &["ABC".into()]), ["ABC-123"]);
        assert_eq!(find_keys("fix-ABC-9", &[]), ["ABC-9"]);
    }

    #[test]
    fn ignores_lookalikes() {
        assert!(find_keys("UTF-8 SHA-256 CVE-2026-1 abc-123 ABC-12x A-1 ABC-0 é-1", &[]).is_empty());
        assert!(find_keys("XYZ-1", &["ABC".into()]).is_empty());
    }
}
