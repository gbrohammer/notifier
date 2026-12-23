//! A small client for MCP servers on the web (the "Streamable HTTP" transport). It knows
//! nothing about any particular service.

use crate::web;
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::cell::Cell;

/// The server answers in this version or an earlier one that it knows.
const PROTOCOL: &str = "2025-06-18";

pub struct Client {
    url: String,
    token: String,
    session: Option<String>,
    protocol: String,
    next: Cell<u64>,
}

/// The token is no longer accepted.
#[derive(Debug)]
pub struct SignedOut;

impl std::fmt::Display for SignedOut {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("signed out")
    }
}

impl std::error::Error for SignedOut {}

impl Client {
    pub fn connect(url: &str, token: &str) -> Result<Client> {
        let mut c = Client { url: url.into(), token: token.into(), session: None, protocol: PROTOCOL.into(), next: Cell::new(1) };
        let hello = json!({"protocolVersion": PROTOCOL, "capabilities": {}, "clientInfo": {"name": "Notifier", "version": env!("CARGO_PKG_VERSION")}});
        let (result, session) = c.ask("initialize", hello)?;
        c.session = session;
        c.protocol = result["protocolVersion"].as_str().context("not an MCP server")?.into();
        c.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))?;
        Ok(c)
    }

    /// Names and input schemas of the tools.
    pub fn tools(&self) -> Result<Vec<Value>> {
        let (mut all, mut cursor) = (vec![], Value::Null);
        // More pages than this means that the server repeats itself.
        for _ in 0..20 {
            let params = if cursor.is_null() { json!({}) } else { json!({"cursor": cursor}) };
            let mut page = self.ask("tools/list", params)?.0;
            if let Value::Array(tools) = page["tools"].take() {
                all.extend(tools);
            }
            cursor = page["nextCursor"].take();
            if cursor.is_null() {
                break;
            }
        }
        Ok(all)
    }

    pub fn call(&self, tool: &str, arguments: Value) -> Result<Value> {
        let result = self.ask("tools/call", json!({"name": tool, "arguments": arguments}))?.0;
        let text = || result["content"].as_array().into_iter().flatten().filter_map(|c| c["text"].as_str()).collect::<Vec<_>>().join("\n");
        ensure!(result["isError"] != true, "{}", text());
        if !result["structuredContent"].is_null() {
            return Ok(result["structuredContent"].clone());
        }
        let text = text();
        Ok(serde_json::from_str(&text).unwrap_or(Value::String(text)))
    }

    fn ask(&self, method: &str, params: Value) -> Result<(Value, Option<String>)> {
        let id = self.next.replace(self.next.get() + 1);
        let r = self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))?;
        let stream = r.header("content-type").is_some_and(|t| t.starts_with("text/event-stream"));
        let messages = if stream { events(&r.body) } else { vec![serde_json::from_str(&r.body).context("unexpected answer from the MCP server")?] };
        let mut mine = messages.into_iter().find(|m| m["id"] == id).context("the MCP server did not answer")?;
        if let Some(e) = mine["error"]["message"].as_str() {
            bail!("{e}");
        }
        Ok((mine["result"].take(), r.header("mcp-session-id").map(Into::into)))
    }

    fn send(&self, message: &Value) -> Result<web::Reply> {
        let bearer = format!("Bearer {}", self.token);
        let mut headers = vec![("Content-Type", "application/json"), ("Accept", "application/json, text/event-stream"), ("Authorization", &bearer)];
        if let Some(s) = &self.session {
            headers.push(("Mcp-Session-Id", s));
        }
        if message["method"] != "initialize" {
            headers.push(("MCP-Protocol-Version", &self.protocol));
        }
        let r = web::post(&self.url, &headers, &message.to_string())?;
        match r.status {
            200..=299 => Ok(r),
            401 => Err(SignedOut.into()),
            429 => bail!("too many questions; try again in {} s", r.header("retry-after").unwrap_or("60")),
            s => bail!("the MCP server answered with error {s}"),
        }
    }
}

/// Messages in a stream of server-sent events.
fn events(body: &str) -> Vec<Value> {
    body.replace("\r\n", "\n")
        .split("\n\n")
        .filter_map(|e| {
            let data: Vec<&str> = e.lines().filter_map(|l| l.strip_prefix("data:")).map(|l| l.strip_prefix(' ').unwrap_or(l)).collect();
            serde_json::from_str(&data.join("\n")).ok()
        })
        .collect()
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
    fn talks_to_a_server() {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://127.0.0.1:{}/mcp", server.local_addr().unwrap().port());
        let work = std::thread::spawn(move || {
            let json = "Content-Type: application/json\r\n";
            let sse = "Content-Type: text/event-stream\r\n";
            [
                serve_one(&server, 200, &format!("{json}Mcp-Session-Id: S1\r\n"), r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-03-26"}}"#),
                serve_one(&server, 202, "", ""),
                serve_one(&server, 200, sse, "event: message\ndata: {\"method\":\"notifications/progress\"}\n\ndata: {\"id\":2,\"result\":{\"tools\":[{\"name\":\"a\"}]}}\n\n"),
                serve_one(&server, 200, json, r#"{"id":3,"result":{"content":[{"type":"text","text":"{\"n\":1}"}]}}"#),
                serve_one(&server, 200, json, r#"{"id":4,"result":{"isError":true,"content":[{"type":"text","text":"not allowed"}]}}"#),
                serve_one(&server, 401, json, "{}"),
            ]
        });
        let c = Client::connect(&url, "T").unwrap();
        assert_eq!(c.tools().unwrap()[0]["name"], "a");
        assert_eq!(c.call("a", json!({"text": "it's \"é\"\n"})).unwrap()["n"], 1);
        assert_eq!(c.call("a", json!({})).unwrap_err().to_string(), "not allowed");
        assert!(c.call("a", json!({})).unwrap_err().is::<SignedOut>());
        let got = work.join().unwrap();
        assert!(got.iter().all(|r| r.contains("Authorization: Bearer T")));
        assert!(!got[0].contains("MCP-Protocol-Version") && got[2].contains("Mcp-Session-Id: S1") && got[2].contains("MCP-Protocol-Version: 2025-03-26"));
        assert!(got[3].contains(r#"it's \"é\"\n"#));
    }
}
