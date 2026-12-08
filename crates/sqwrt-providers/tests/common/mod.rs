//! The fake HTTP server every test here talks to: it reads each request
//! whole, shows it to the test, and sends back what the test answers.

// Each test uses part of this; what one leaves unused is another's.
#![allow(dead_code)]

use std::collections::HashMap;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// One request as the server saw it.
#[derive(Debug, Clone)]
pub struct Seen {
    pub method: String,
    /// The path with its query.
    pub target: String,
    /// By name in lower case.
    pub headers: HashMap<String, String>,
    pub body: String,
}

impl Seen {
    /// The target without its query.
    pub fn path(&self) -> &str {
        self.target.split('?').next().unwrap_or_default()
    }

    /// A header's value, empty when it was not sent; `name` in any case.
    pub fn header(&self, name: &str) -> &str {
        self.headers.get(&name.to_lowercase()).map_or("", String::as_str)
    }
}

/// What the server sends back.
pub struct Reply {
    status: u16,
    kind: &'static str,
    headers: Vec<(&'static str, String)>,
    body: Vec<u8>,
}

impl Reply {
    /// The same, with one more header.
    pub fn header(mut self, name: &'static str, value: impl Into<String>) -> Self {
        self.headers.push((name, value.into()));
        self
    }
}

/// A reply of any kind.
pub fn reply(status: u16, kind: &'static str, body: impl Into<Vec<u8>>) -> Reply {
    Reply { status, kind, headers: Vec::new(), body: body.into() }
}

pub fn json(status: u16, v: serde_json::Value) -> Reply {
    reply(status, "application/json", v.to_string())
}

/// A stream of server-sent events, sent whole.
pub fn sse(events: &str) -> Reply {
    reply(200, "text/event-stream", events)
}

/// Answer every request with `answer` until the test binary ends, and say
/// where: `http://127.0.0.1:{port}`. The server runs on a thread and a
/// runtime of its own, so a server kept in a static outlives the test that
/// started it and serves the others too.
pub fn serve(answer: impl Fn(&Seen) -> Reply + Send + Sync + 'static) -> String {
    let answer = std::sync::Arc::new(answer);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async move {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            tx.send(format!("http://{}", listener.local_addr().unwrap())).unwrap();
            loop {
                let (mut sock, _) = listener.accept().await.unwrap();
                let answer = answer.clone();
                tokio::spawn(async move {
                    let Some(seen) = read(&mut sock).await else { return };
                    let r = answer(&seen);
                    let reason = reqwest::StatusCode::from_u16(r.status).ok().and_then(|s| s.canonical_reason()).unwrap_or("");
                    let mut head = format!("HTTP/1.1 {} {reason}\r\ncontent-type: {}\r\n", r.status, r.kind);
                    for (name, value) in &r.headers {
                        head.push_str(&format!("{name}: {value}\r\n"));
                    }
                    head.push_str(&format!("content-length: {}\r\nconnection: close\r\n\r\n", r.body.len()));
                    let mut out = head.into_bytes();
                    out.extend_from_slice(&r.body);
                    let _ = sock.write_all(&out).await;
                    sock.shutdown().await.ok();
                });
            }
        });
    });
    rx.recv().unwrap()
}

/// A request, once its head and as much body as it announced have arrived.
async fn read(sock: &mut TcpStream) -> Option<Seen> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let n = sock.read(&mut chunk).await.ok()?;
        buf.extend_from_slice(&chunk[..n]);
        if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..end]).into_owned();
            let headers: HashMap<String, String> =
                head.lines().skip(1).filter_map(|l| l.split_once(": ")).map(|(k, v)| (k.to_lowercase(), v.to_owned())).collect();
            let len = headers.get("content-length").and_then(|l| l.trim().parse().ok()).unwrap_or(0);
            if buf.len() >= end + 4 + len || n == 0 {
                let mut first = head.split_whitespace();
                let (method, target) = (first.next()?.to_owned(), first.next()?.to_owned());
                let body = String::from_utf8_lossy(&buf[end + 4..]).into_owned();
                return Some(Seen { method, target, headers, body });
            }
        }
        if n == 0 {
            return None;
        }
    }
}
