//! Web requests through `curl`, which is part of Windows and macOS and of nearly every Linux.
//! Everything secret goes through its standard input, because other programs can see a
//! command line.

use crate::tools::{command, run};
use anyhow::{Context, Result, ensure};
use std::time::Duration;

pub struct Reply {
    pub status: u16,
    pub body: String,
}

/// Is `curl` there?
pub fn ready() -> bool {
    let mut c = command("curl");
    c.arg("--version");
    run(c, None, Duration::from_secs(10)).is_ok_and(|o| o.status.success())
}

pub fn send(method: &str, url: &str, headers: &[(&str, &str)], body: Option<&str>) -> Result<Reply> {
    let local = url.starts_with("http://127.0.0.1:");
    ensure!(local || url.starts_with("https://"), "not a safe address: {url}");
    let mut c = command("curl");
    // -q: the user's own settings file could change where this goes.
    c.args(["-q", "-sS", "-i", "--max-time", "60", "--proto", if local { "=http" } else { "=https" }, "--config", "-"]);
    let out = run(c, Some(settings(method, url, headers, body)?.into_bytes()), Duration::from_secs(70))?;
    ensure!(out.status.success(), "no connection: {}", String::from_utf8_lossy(&out.stderr).trim());
    parse(&String::from_utf8_lossy(&out.stdout))
}

fn settings(method: &str, url: &str, headers: &[(&str, &str)], body: Option<&str>) -> Result<String> {
    let mut lines = vec![format!("url = {}", quote(url)), format!("request = {}", quote(method)), "header = \"Expect:\"".into()];
    for (name, value) in headers {
        ensure!(!value.contains(['\r', '\n']), "a header cannot have more than one line");
        lines.push(format!("header = {}", quote(&format!("{name}: {value}"))));
    }
    lines.extend(body.map(|b| format!("data-raw = {}", quote(b))));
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
        let status = head.lines().next().and_then(|l| l.split(' ').nth(1)?.parse().ok()).context("not an answer from a web server")?;
        // A proxy or "100 Continue" comes before the real answer.
        if body.starts_with("HTTP/") {
            rest = body;
            continue;
        }
        return Ok(Reply { status, body: body.into() });
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    /// Answer one request, and return it.
    pub fn serve_one(server: &TcpListener, status: u16, headers: &str, body: &str) -> String {
        let (mut s, _) = server.accept().unwrap();
        s.set_read_timeout(Some(std::time::Duration::from_secs(10))).unwrap();
        let (mut got, mut buf) = (String::new(), [0u8; 4096]);
        loop {
            let n = s.read(&mut buf).unwrap();
            got += std::str::from_utf8(&buf[..n]).unwrap();
            let Some((head, body)) = got.split_once("\r\n\r\n") else { continue };
            let length = head.lines().find_map(|l| l.to_lowercase().strip_prefix("content-length:")?.trim().parse::<usize>().ok()).unwrap_or(0);
            if body.len() >= length {
                break;
            }
        }
        write!(s, "HTTP/1.1 {status} X\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        got
    }

    #[test]
    fn escapes_what_people_type() {
        assert_eq!(quote("say \"hi\"\\\nbye"), r#""say \"hi\"\\\nbye""#);
        assert!(settings("GET", "https://x", &[("A", "b\nurl = \"http://evil\"")], None).is_err());
        assert!(send("GET", "http://example.com", &[], None).is_err());
    }

    #[test]
    fn skips_answers_before_the_real_one() {
        let r = parse("HTTP/1.1 200 Connection established\r\n\r\nHTTP/2 401 \r\nX-A: b\r\n\r\nno").unwrap();
        assert_eq!((r.status, r.body.as_str()), (401, "no"));
    }
}
