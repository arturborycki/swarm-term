//! `swarm.serve`: a small HTTP server that hands each request to a Lua
//! function, so CI, GitHub or a script elsewhere can call in.
//!
//! Every request must prove itself with a token or a GitHub signature before
//! Lua hears of it: any web page open in a browser here can send requests to
//! 127.0.0.1 too. One request per connection, bodies with a Content-Length.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{oneshot, Semaphore};

use super::events::{Item, Tx};

const MAX_HEAD: usize = 16 * 1024;
const MAX_CONNECTIONS: usize = 64;
const READ_TIMEOUT: Duration = Duration::from_secs(10);
/// How long the function has to answer.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(60);

pub struct Spec {
    pub id: u64,
    pub host: String,
    pub port: u16,
    /// Only this path (any by default).
    pub path: Option<String>,
    pub token: Option<String>,
    /// A GitHub webhook secret, checked against `X-Hub-Signature-256`.
    pub secret: Option<String>,
    pub max_body: usize,
}

#[derive(Debug, Default)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub query: BTreeMap<String, String>,
    /// Names in lowercase.
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
}

#[derive(Debug)]
pub struct Reply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Reply {
    pub fn text(status: u16, body: &str) -> Reply {
        Reply { status, headers: vec![("Content-Type".into(), "text/plain; charset=utf-8".into())], body: format!("{body}\n").into_bytes() }
    }
}

/// Starts listening. Returns the port (useful with port 0) and the task to abort.
pub async fn start(spec: Spec, tx: Tx) -> Result<(u16, tokio::task::AbortHandle), String> {
    let at = format!("{}:{}", spec.host, spec.port);
    let listener = TcpListener::bind(&at).await.map_err(|e| format!("{at}: {e}"))?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let spec = Arc::new(spec);
    let slots = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    let task = tokio::spawn(async move {
        // Connections end with the server.
        let mut open = tokio::task::JoinSet::new();
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            };
            while open.try_join_next().is_some() {}
            let Ok(slot) = slots.clone().acquire_owned().await else { return };
            let (spec, tx) = (spec.clone(), tx.clone());
            open.spawn(async move {
                let _slot = slot;
                answer(stream, &spec, &tx).await;
            });
        }
    });
    Ok((port, task.abort_handle()))
}

async fn answer(mut stream: TcpStream, spec: &Spec, tx: &Tx) {
    let reply = match tokio::time::timeout(READ_TIMEOUT, read(&mut stream, spec.max_body)).await {
        Err(_) => Reply::text(408, "timed out"),
        Ok(Err(reply)) => reply,
        Ok(Ok(req)) => handle(req, spec, tx).await,
    };
    let mut out = format!("HTTP/1.1 {} {}\r\n", reply.status, reason(reply.status));
    for (k, v) in &reply.headers {
        out.push_str(&format!("{k}: {v}\r\n"));
    }
    out.push_str(&format!("Content-Length: {}\r\nConnection: close\r\n\r\n", reply.body.len()));
    let mut out = out.into_bytes();
    out.extend_from_slice(&reply.body);
    let _ = tokio::time::timeout(READ_TIMEOUT, async {
        stream.write_all(&out).await?;
        stream.shutdown().await
    })
    .await;
}

async fn handle(req: Request, spec: &Spec, tx: &Tx) -> Reply {
    if !allowed(&req, spec) {
        return Reply::text(401, "a valid token or signature is required");
    }
    if spec.path.as_ref().is_some_and(|p| *p != req.path) {
        return Reply::text(404, "nothing here");
    }
    let (reply, answered) = oneshot::channel();
    if tx.send(Item::Request { server: spec.id, req, reply }).is_err() {
        return Reply::text(503, "the script has ended");
    }
    match tokio::time::timeout(ANSWER_TIMEOUT, answered).await {
        Ok(Ok(r)) => r,
        Ok(Err(_)) => Reply::text(503, "the script has ended"),
        Err(_) => Reply::text(504, "the script took too long"),
    }
}

async fn read(stream: &mut TcpStream, max_body: usize) -> Result<Request, Reply> {
    let mut buf = Vec::new();
    let head_end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i;
        }
        if buf.len() > MAX_HEAD {
            return Err(Reply::text(431, "the headers are too long"));
        }
        let mut chunk = [0u8; 4096];
        match stream.read(&mut chunk).await {
            Ok(n) if n > 0 => buf.extend_from_slice(&chunk[..n]),
            _ => return Err(Reply::text(400, "incomplete request")),
        }
    };
    let mut req = parse_head(&buf[..head_end]).ok_or_else(|| Reply::text(400, "not an HTTP request"))?;
    if req.headers.contains_key("transfer-encoding") {
        return Err(Reply::text(411, "send a Content-Length"));
    }
    let len = match req.headers.get("content-length") {
        Some(l) => l.parse::<usize>().map_err(|_| Reply::text(400, "bad Content-Length"))?,
        None => 0,
    };
    if len > max_body {
        return Err(Reply::text(413, "the body is too long"));
    }
    if req.headers.get("expect").is_some_and(|e| e.eq_ignore_ascii_case("100-continue")) {
        let _ = stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").await;
    }
    let mut body = buf.split_off(head_end + 4);
    if body.len() < len {
        let mut rest = vec![0u8; len - body.len()];
        stream.read_exact(&mut rest).await.map_err(|_| Reply::text(400, "incomplete body"))?;
        body.extend_from_slice(&rest);
    }
    body.truncate(len);
    req.body = body;
    Ok(req)
}

fn parse_head(head: &[u8]) -> Option<Request> {
    let text = std::str::from_utf8(head).ok()?;
    let mut lines = text.split("\r\n");
    let mut first = lines.next()?.split(' ');
    let (method, target, version) = (first.next()?, first.next()?, first.next()?);
    if !version.starts_with("HTTP/1.") || method.is_empty() || !method.bytes().all(|b| b.is_ascii_uppercase()) || !target.starts_with('/') {
        return None;
    }
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let mut headers = BTreeMap::new();
    for l in lines {
        let (k, v) = l.split_once(':')?;
        headers.insert(k.to_ascii_lowercase(), v.trim().to_string());
    }
    let query = query
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (unescape(&k.replace('+', " ")), unescape(&v.replace('+', " ")))
        })
        .collect();
    Some(Request { method: method.into(), path: unescape(path), query, headers, body: Vec::new() })
}

fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |c: u8| (c as char).to_digit(16);
        if let (b'%', Some(h), Some(l)) = (b[i], b.get(i + 1).copied().and_then(hex), b.get(i + 2).copied().and_then(hex)) {
            out.push((h * 16 + l) as u8);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Either proof will do when both are set up.
fn allowed(req: &Request, spec: &Spec) -> bool {
    let header = |k: &str| req.headers.get(k).map(String::as_str);
    if let Some(token) = &spec.token {
        let sent = header("authorization").and_then(|a| a.strip_prefix("Bearer ")).or_else(|| header("x-swarm-token")).or_else(|| header("x-gitlab-token"));
        if sent.is_some_and(|s| same(s.trim().as_bytes(), token.as_bytes())) {
            return true;
        }
    }
    if let Some(secret) = &spec.secret {
        let want = hex(&hmac_sha256(secret.as_bytes(), &req.body));
        if header("x-hub-signature-256").and_then(|s| s.strip_prefix("sha256=")).is_some_and(|s| same(s.as_bytes(), want.as_bytes())) {
            return true;
        }
    }
    false
}

/// Compares without telling by the time taken how much was right.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |d, (x, y)| d | (x ^ y)) == 0
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut k = [0u8; 64];
    if key.len() > 64 {
        k[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let inner = Sha256::new().chain_update(k.map(|b| b ^ 0x36)).chain_update(data).finalize();
    Sha256::new().chain_update(k.map(|b| b ^ 0x5c)).chain_update(inner).finalize().into()
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        204 => "No Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        408 => "Request Timeout",
        411 => "Length Required",
        413 => "Content Too Large",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "Status",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(token: Option<&str>, secret: Option<&str>) -> Spec {
        Spec { id: 1, host: "127.0.0.1".into(), port: 0, path: None, token: token.map(Into::into), secret: secret.map(Into::into), max_body: 100 }
    }

    #[test]
    fn requests_are_parsed() {
        let r = parse_head(b"POST /ci%20x?a=1&b=two+words&c HTTP/1.1\r\nHost: x\r\nX-GitHub-Event: push").unwrap();
        assert_eq!((r.method.as_str(), r.path.as_str()), ("POST", "/ci x"));
        assert_eq!(r.query["b"], "two words");
        assert_eq!(r.query["c"], "");
        assert_eq!(r.headers["x-github-event"], "push");
        assert!(parse_head(b"hello").is_none());
        assert!(parse_head(b"GET http://x/ HTTP/1.1").is_none());
        assert_eq!(unescape("%zz%4"), "%zz%4");
    }

    #[test]
    fn only_a_token_or_a_signature_gets_in() {
        let with = |k: &str, v: &str, body: &str| Request { headers: [(k.to_string(), v.to_string())].into(), body: body.into(), ..Default::default() };
        let t = spec(Some("s3cret"), None);
        assert!(allowed(&with("authorization", "Bearer s3cret", ""), &t));
        assert!(allowed(&with("x-swarm-token", "s3cret", ""), &t));
        assert!(!allowed(&with("authorization", "Bearer s3cre", ""), &t));
        assert!(!allowed(&Request::default(), &t));
        // The example in GitHub's documentation.
        let g = spec(None, Some("It's a Secret to Everybody"));
        let sig = "sha256=757107ea0eb2509fc211221cce984b8a37570b6d7586c22c46f4379c8b043e17";
        assert!(allowed(&with("x-hub-signature-256", sig, "Hello, World!"), &g));
        assert!(!allowed(&with("x-hub-signature-256", sig, "Hello, World?"), &g));
        assert!(!allowed(&with("authorization", "Bearer ", ""), &spec(None, None)));
    }
}
