//! What every sign-in through a browser needs, whoever it is with: random
//! states and verifiers, the clock tokens expire by, the text of URLs, and
//! the loopback address the browser comes back to.

use std::collections::HashMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// Unix seconds.
pub(crate) fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Whether a token that expires `at` should be renewed now, `ahead` seconds early.
pub(crate) fn expires_soon(at: u64, ahead: u64) -> bool {
    at <= now() + ahead
}

/// `n` random bytes, URL-safe: a state, a nonce, a PKCE verifier.
pub(crate) fn random(n: usize) -> String {
    let mut buf = vec![0u8; n];
    getrandom::fill(&mut buf).expect("system randomness");
    URL_SAFE_NO_PAD.encode(buf)
}

/// The PKCE `S256` challenge of `verifier`.
pub(crate) fn challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// The claims of a JWT, unverified: only to name the account or its plan.
pub(crate) fn claims(jwt: &str) -> Value {
    jwt.split('.')
        .nth(1)
        .and_then(|p| URL_SAFE_NO_PAD.decode(p.trim_end_matches('=')).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// Why a token request failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenError {
    /// The refresh token is gone for good: sign in again.
    SignInAgain(String),
    /// Network trouble or a server error; the tokens may still be fine.
    Temporary(String),
}

impl std::fmt::Display for TokenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TokenError::SignInAgain(why) => write!(f, "signed out ({why}); sign in again in /providers"),
            TokenError::Temporary(why) => f.write_str(why),
        }
    }
}

// ── text ────────────────────────────────────────────────────────────────

/// Percent-encoded for a query: everything but the unreserved characters.
pub(crate) fn encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// A query's value as it was meant. A `%` that is not followed by two hex
/// digits stays as it is, whatever follows it.
pub(crate) fn decode(s: &str) -> String {
    let hex = |b: Option<&u8>| (*b? as char).to_digit(16).map(|d| d as u8);
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' => match (hex(bytes.get(i + 1)), hex(bytes.get(i + 2))) {
                (Some(high), Some(low)) => {
                    out.push(high << 4 | low);
                    i += 2;
                }
                _ => out.push(b'%'),
            },
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `params` as a query string, each value encoded.
pub(crate) fn query<V: AsRef<str>>(params: &[(&str, V)]) -> String {
    params.iter().map(|(k, v)| format!("{k}={}", encode(v.as_ref()))).collect::<Vec<_>>().join("&")
}

/// The parameters of a query string, decoded.
pub(crate) fn params(query: &str) -> HashMap<String, String> {
    query.split('&').filter_map(|kv| kv.split_once('=')).map(|(k, v)| (decode(k), decode(v))).collect()
}

/// Text safe to put in a page.
pub(crate) fn html(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// Fails when the vendor's answer is a refusal rather than a code.
pub(crate) fn refusal(params: &HashMap<String, String>) -> Result<()> {
    if let Some(err) = params.get("error") {
        if err == "access_denied" {
            bail!("access was declined in the browser");
        }
        bail!("{err}: {}", params.get("error_description").map_or("", |d| d.as_str()));
    }
    Ok(())
}

/// The authorization code of an answer to the sign-in started with `state`.
pub(crate) fn code(params: &HashMap<String, String>, state: &str) -> Result<String> {
    if params.get("state").map(String::as_str) != Some(state) {
        bail!("the answer does not belong to this sign-in (state mismatch)");
    }
    refusal(params)?;
    Ok(params.get("code").context("no authorization code in the answer")?.clone())
}

// ── the loopback address ────────────────────────────────────────────────

/// A listener on the first of `ports` that is free, or on any port when
/// none is.
pub(crate) async fn bind(ports: &[u16]) -> Result<TcpListener> {
    for port in ports {
        if let Ok(l) = TcpListener::bind(("127.0.0.1", *port)).await {
            return Ok(l);
        }
    }
    TcpListener::bind(("127.0.0.1", 0)).await.context("opening the local callback port")
}

/// The next request the browser makes: its socket, path and query.
pub(crate) async fn accept(listener: &TcpListener) -> Result<(TcpStream, String, String)> {
    let (mut sock, _) = listener.accept().await?;
    let mut buf = vec![0u8; 16384];
    let n = sock.read(&mut buf).await.unwrap_or(0);
    let head = String::from_utf8_lossy(&buf[..n]).into_owned();
    let target = head.split_whitespace().nth(1).unwrap_or("/");
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    Ok((sock, path.to_owned(), query.to_owned()))
}

/// What the browser is told about anything but the callback.
pub(crate) async fn not_found(sock: &mut TcpStream) {
    let _ = sock.write_all(b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n").await;
}

/// The page the browser shows when it has come back: signed in, or why not.
pub(crate) async fn finished<T>(sock: &mut TcpStream, result: &Result<T>) {
    let page = match result {
        Ok(_) => "<h3>Signed in. You can close this tab and go back to sqwrt.</h3>".to_owned(),
        Err(e) => format!("<h3>Sign-in did not finish</h3><p>{}</p>", html(&format!("{e:#}"))),
    };
    let resp = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: text/html; charset=utf-8\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{page}",
        page.len()
    );
    let _ = sock.write_all(resp.as_bytes()).await;
}

/// Wait up to `wait` for the browser to come back to `path` on `listener`,
/// and read its query with `parse`. The browser is shown how it went.
pub(crate) async fn callback<T>(
    listener: &TcpListener,
    path: &str,
    wait: Duration,
    parse: impl Fn(&str) -> Result<T>,
) -> Result<T> {
    let answered = async {
        loop {
            let (mut sock, at, query) = accept(listener).await?;
            if at != path {
                not_found(&mut sock).await;
                continue;
            }
            let result = parse(&query);
            finished(&mut sock, &result).await;
            return result;
        }
    };
    tokio::time::timeout(wait, answered).await.context("the sign-in timed out")?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queries_round_trip_and_a_stray_percent_stays() {
        assert_eq!(decode("a%40b.c+d"), "a@b.c d");
        assert_eq!(encode("a b/c"), "a%20b%2Fc");
        assert_eq!(decode(&encode("é & ü")), "é & ü");
        // A `%` before a character of more than one byte, or at the end.
        assert_eq!(decode("100%é"), "100%é");
        assert_eq!(decode("%é1"), "%é1");
        assert_eq!(decode("50%"), "50%");
        assert_eq!(decode("%+4"), "% 4", "a sign is not a digit");
        assert_eq!(query(&[("a", "x y"), ("b", "1")]), "a=x%20y&b=1");
        assert_eq!(params("a=x%20y&b")["a"], "x y");
    }

    #[test]
    fn an_answer_must_be_for_this_sign_in() {
        assert_eq!(code(&params("code=c&state=s"), "s").unwrap(), "c");
        assert!(code(&params("code=c&state=other"), "s").is_err());
        let denied = code(&params("error=access_denied&state=s"), "s").unwrap_err();
        assert!(format!("{denied}").contains("declined"));
        assert!(code(&params("state=s"), "s").is_err());
    }
}
