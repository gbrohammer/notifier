//! Sign in to a service in the browser: OAuth with PKCE, for apps that cannot keep a secret of
//! their own (RFC 8252). The browser comes back to a page on this computer.

use crate::{config, secret, web};
use anyhow::{Context, Result, bail, ensure};
use base64::Engine;
use base64::prelude::BASE64_URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::time::{Duration, Instant};

pub struct Service {
    /// Name in the password store.
    pub name: &'static str,
    pub label: &'static str,
    pub authorize: String,
    pub token: String,
    pub client: String,
    pub scope: String,
    /// What the token is for.
    pub resource: String,
}

#[derive(Serialize, Deserialize)]
struct Tokens {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    expires_in: i64,
    /// Added here: when it stops working.
    #[serde(default)]
    until: i64,
}

fn random() -> Result<String> {
    let mut b = [0u8; 32];
    getrandom::fill(&mut b).map_err(|e| anyhow::anyhow!("no random numbers: {e}"))?;
    Ok(BASE64_URL_SAFE_NO_PAD.encode(b))
}

fn challenge(verifier: &str) -> String {
    use sha2::Digest;
    BASE64_URL_SAFE_NO_PAD.encode(sha2::Sha256::digest(verifier.as_bytes()))
}

impl Service {
    /// Opens the browser with `open` and waits until the user is back.
    pub fn connect(&self, open: impl Fn(&str) -> Result<()>, limit: Duration) -> Result<()> {
        secret::ready()?;
        let tokens = self.ask(open, limit)?;
        self.keep(tokens, None).map(drop)
    }

    fn ask(&self, open: impl Fn(&str) -> Result<()>, limit: Duration) -> Result<Tokens> {
        let listener = TcpListener::bind("127.0.0.1:0").context("waiting for the browser")?;
        let back = format!("http://127.0.0.1:{}/callback", listener.local_addr()?.port());
        let (state, verifier) = (random()?, random()?);
        let query = web::form(&[
            ("response_type", "code"),
            ("client_id", &self.client),
            ("redirect_uri", &back),
            ("scope", &self.scope),
            ("state", &state),
            ("code_challenge", &challenge(&verifier)),
            ("code_challenge_method", "S256"),
            ("resource", &self.resource),
        ]);
        open(&format!("{}?{query}", self.authorize))?;
        let code = wait(&listener, &state, self.label, limit)?;
        self.token(&[
            ("grant_type", "authorization_code"),
            ("client_id", &self.client),
            ("code", &code),
            ("redirect_uri", &back),
            ("code_verifier", &verifier),
            ("resource", &self.resource),
        ])
    }

    fn token(&self, fields: &[(&str, &str)]) -> Result<Tokens> {
        let headers = [("Content-Type", "application/x-www-form-urlencoded"), ("Accept", "application/json")];
        let r = web::post(&self.token, &headers, &web::form(fields))?;
        if r.status != 200 {
            let e: serde_json::Value = serde_json::from_str(&r.body).unwrap_or_default();
            let why = e["error_description"].as_str().or(e["error"].as_str()).unwrap_or("no reason given");
            bail!("{} refused the sign-in: {why} ({})", self.label, r.status);
        }
        serde_json::from_str(&r.body).context("unexpected answer to the sign-in")
    }

    fn keep(&self, mut t: Tokens, old: Option<String>) -> Result<String> {
        t.until = crate::now() + t.expires_in;
        t.refresh_token = t.refresh_token.or(old);
        secret::set(self.name, &serde_json::to_string(&t)?)?;
        Ok(t.access_token)
    }

    /// A token that works now. None when the user has to sign in.
    pub fn access(&self) -> Result<Option<String>> {
        // The window and the background program may both want a new one, and each can be
        // asked for only once.
        let lock = std::fs::File::create(config::data_dir()?.join(format!("{}.lock", self.name)))?;
        lock.lock()?;
        let Some(saved) = secret::get(self.name)? else { return Ok(None) };
        let t: Tokens = serde_json::from_str(&saved).context("the saved sign-in is damaged")?;
        if t.until > crate::now() + 120 {
            return Ok(Some(t.access_token));
        }
        let Some(refresh) = t.refresh_token else { return Ok(None) };
        let fields = [("grant_type", "refresh_token"), ("client_id", self.client.as_str()), ("refresh_token", &refresh)];
        match self.token(&fields) {
            Ok(new) => self.keep(new, Some(refresh)).map(Some),
            Err(e) if format!("{e:#}").contains("refused") => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub fn disconnect(&self) -> Result<()> {
        secret::remove(self.name)
    }
}

/// Wait for the browser to bring the code.
fn wait(listener: &TcpListener, state: &str, label: &str, limit: Duration) -> Result<String> {
    listener.set_nonblocking(true)?;
    let start = Instant::now();
    while start.elapsed() < limit {
        let Ok((mut stream, _)) = listener.accept() else {
            std::thread::sleep(Duration::from_millis(100));
            continue;
        };
        // One slow or odd visitor must not end the wait.
        let _ = stream.set_nonblocking(false);
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let mut buf = [0u8; 8192];
        let n = stream.read(&mut buf).unwrap_or(0);
        let text = String::from_utf8_lossy(&buf[..n]).into_owned();
        let answer = answer(&text, state);
        let (status, message) = match &answer {
            None => ("404 Not Found", "Nothing here.".to_string()),
            Some(Ok(_)) => ("200 OK", format!("Notifier is connected to {label}. You can close this page.")),
            Some(Err(_)) => ("200 OK", format!("Notifier was not connected to {label}. You can close this page.")),
        };
        let _ = write!(stream, "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{message}", message.len());
        if let Some(a) = answer {
            return a.map_err(|e| anyhow::anyhow!("{label} did not allow it: {e}"));
        }
    }
    bail!("the sign-in was not finished in the browser")
}

/// The code in a request from the browser. None for anything that is not our answer.
fn answer(request: &str, state: &str) -> Option<Result<String>> {
    let query = request.strip_prefix("GET /callback?")?.split(' ').next()?;
    let get = |name: &str| query.split('&').filter_map(|p| p.split_once('=')).find(|p| p.0 == name).map(|p| web::unescape(p.1));
    if get("state")? != state {
        return None;
    }
    match get("code") {
        Some(code) => Some(Ok(code)),
        None => Some(Err(anyhow::anyhow!("{}", get("error_description").or(get("error")).unwrap_or_default()))),
    }
}

/// What was pasted as a client id, if it can be one.
pub fn client_id(text: &str) -> Result<&str> {
    let id = text.trim();
    ensure!(!id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)), "this is not a client ID");
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_matches_the_standard() {
        // The example of RFC 7636.
        assert_eq!(challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"), "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
    }

    #[test]
    fn takes_only_the_answer_to_its_own_question() {
        let get = |q: &str| answer(&format!("GET /callback?{q} HTTP/1.1\r\n"), "s");
        assert_eq!(get("code=a%2Fb&state=s").unwrap().unwrap(), "a/b");
        assert!(get("code=a&state=other").is_none());
        assert!(get("code=a").is_none());
        assert!(get("error=access_denied&state=s").unwrap().is_err());
        assert!(answer("GET /favicon.ico HTTP/1.1\r\n", "s").is_none());
        assert!(client_id(" 1a-b_c ").is_ok() && client_id("a b").is_err() && client_id("").is_err());
    }

    #[test]
    fn signs_in_through_a_browser() {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = format!("http://127.0.0.1:{}", server.local_addr().unwrap().port());
        let asked = std::thread::spawn(move || crate::mcp::tests::serve_one(&server, 200, "", r#"{"access_token":"A","refresh_token":"R","expires_in":60}"#));
        let service = Service { name: "test", label: "Test", authorize: "https://x/authorize".into(), token: format!("{at}/token"), client: "id".into(), scope: "a b".into(), resource: "https://x/mcp".into() };
        // Stands in for the browser.
        let open = |url: &str| {
            let get = |n: &str| web::unescape(url.split(['?', '&']).find_map(|p| p.strip_prefix(n)).unwrap());
            let (back, state) = (get("redirect_uri="), get("state="));
            std::thread::spawn(move || {
                let mut s = std::net::TcpStream::connect(back.trim_start_matches("http://").trim_end_matches("/callback")).unwrap();
                write!(s, "GET /callback?code=C&state={state} HTTP/1.1\r\n\r\n").unwrap();
            });
            Ok(())
        };
        let t = service.ask(open, Duration::from_secs(20)).unwrap();
        assert_eq!((t.access_token.as_str(), t.refresh_token.as_deref()), ("A", Some("R")));
        let request = asked.join().unwrap();
        assert!(request.contains("code=C") && request.contains("code_verifier=") && !request.contains("client_secret"));
    }
}
