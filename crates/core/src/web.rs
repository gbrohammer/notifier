//! Web requests through `curl`, which is part of Windows and macOS and of nearly every Linux.
//! Everything secret goes through its standard input, because other programs can see a
//! command line.

use crate::tools::{command, run};
use anyhow::{Context, Result, ensure};
use std::time::Duration;

pub struct Reply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl Reply {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|h| h.0.eq_ignore_ascii_case(name)).map(|h| h.1.as_str())
    }
}

/// Is `curl` there?
pub fn ready() -> bool {
    let mut c = command("curl");
    c.arg("--version");
    run(c, None, Duration::from_secs(10)).is_ok_and(|o| o.status.success())
}

pub fn post(url: &str, headers: &[(&str, &str)], body: &str) -> Result<Reply> {
    let local = url.starts_with("http://127.0.0.1:");
    ensure!(local || url.starts_with("https://"), "not a safe address: {url}");
    let mut c = command("curl");
    // -q: the user's own settings file could change where this goes.
    c.args(["-q", "-sS", "-i", "--max-time", "60", "--proto", if local { "=http" } else { "=https" }, "--config", "-"]);
    let out = run(c, Some(settings(url, headers, body)?.into_bytes()), Duration::from_secs(70))?;
    ensure!(out.status.success(), "no connection: {}", String::from_utf8_lossy(&out.stderr).trim());
    parse(&String::from_utf8_lossy(&out.stdout))
}

fn settings(url: &str, headers: &[(&str, &str)], body: &str) -> Result<String> {
    let mut lines = vec![format!("url = {}", quote(url)), "request = \"POST\"".into(), "header = \"Expect:\"".into()];
    for (name, value) in headers {
        ensure!(!value.contains(['\r', '\n']), "a header cannot have more than one line");
        lines.push(format!("header = {}", quote(&format!("{name}: {value}"))));
    }
    lines.push(format!("data-raw = {}", quote(body)));
    Ok(lines.join("\n") + "\n")
}

fn quote(s: &str) -> String {
    let s = s.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n").replace('\r', "\\r").replace('\t', "\\t");
    format!("\"{s}\"")
}

fn parse(text: &str) -> Result<Reply> {
    let mut rest = text;
    loop {
        let (head, body) = rest.split_once("\r\n\r\n").context("not an answer from a web server")?;
        let mut lines = head.lines();
        let status = lines.next().and_then(|l| l.split(' ').nth(1)?.parse().ok()).context("not an answer from a web server")?;
        // A proxy or "100 Continue" comes before the real answer.
        if body.starts_with("HTTP/") {
            rest = body;
            continue;
        }
        let headers = lines.filter_map(|l| l.split_once(':')).map(|(n, v)| (n.trim().into(), v.trim().into())).collect();
        return Ok(Reply { status, headers, body: body.into() });
    }
}

/// `application/x-www-form-urlencoded`, also for addresses.
pub fn form(fields: &[(&str, &str)]) -> String {
    fields.iter().map(|(k, v)| format!("{}={}", escape(k), escape(v))).collect::<Vec<_>>().join("&")
}

fn escape(s: &str) -> String {
    s.bytes()
        .map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") })
        .collect()
}

pub fn unescape(s: &str) -> String {
    let (b, mut out, mut i) = (s.as_bytes(), vec![], 0);
    while i < b.len() {
        let hex = s.get(i + 1..i + 3).filter(|_| b[i] == b'%').and_then(|h| u8::from_str_radix(h, 16).ok());
        out.push(hex.unwrap_or(if b[i] == b'+' { b' ' } else { b[i] }));
        i += if hex.is_some() { 3 } else { 1 };
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_what_people_type() {
        assert_eq!(form(&[("a b", "é&=")]), "a%20b=%C3%A9%26%3D");
        assert_eq!(unescape("a%20b+%C3%A9%2"), "a b é%2");
        assert_eq!(quote("say \"hi\"\\\nbye"), r#""say \"hi\"\\\nbye""#);
        assert!(settings("https://x", &[("A", "b\nurl = \"http://evil\"")], "").is_err());
        assert!(post("http://example.com", &[], "").is_err());
    }

    #[test]
    fn skips_answers_before_the_real_one() {
        let r = parse("HTTP/1.1 200 Connection established\r\n\r\nHTTP/2 401 \r\nX-A: b\r\n\r\nno").unwrap();
        assert_eq!((r.status, r.header("x-a"), r.body.as_str()), (401, Some("b"), "no"));
    }
}
