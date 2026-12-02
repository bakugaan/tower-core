//! Callers for the queue daemon. Minimal HTTP/1.1 over plain TCP (`http://host:port` only, `Connection:
//! close`) so the caller needs no HTTP stack: `blocking` uses std, `nonblocking` uses tokio.
//!
//! Fallback rule (contract): [`ClientError::Unreachable`] means "the daemon is down — behave as before the
//! queue existed".

use crate::types::*;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::time::Duration;

#[derive(Debug)]
pub enum ClientError {
    /// connect / read failed — proceed without the queue
    Unreachable(String),
    /// the daemon answered with an error body
    Api { status: u16, code: String, message: String },
    /// unparseable answer
    Protocol(String),
}

impl std::fmt::Display for ClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ClientError::Unreachable(e) => write!(f, "queue unreachable: {e}"),
            ClientError::Api { status, code, message } => write!(f, "queue error {status} {code}: {message}"),
            ClientError::Protocol(e) => write!(f, "queue protocol error: {e}"),
        }
    }
}

impl std::error::Error for ClientError {}

/// `http://host:port/prefix` → (`host:port`, `/prefix`).
pub fn split_url(url: &str) -> Result<(String, String), String> {
    let rest = url.strip_prefix("http://").ok_or_else(|| format!("only http:// URLs are supported: {url}"))?;
    let (hostport, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let hostport = if hostport.contains(':') { hostport.to_string() } else { format!("{hostport}:80") };
    Ok((hostport, path.to_string()))
}

fn request_bytes(method: &str, host: &str, path: &str, body: Option<&[u8]>) -> Vec<u8> {
    let mut head = format!("{method} {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\nAccept: application/json\r\n");
    if let Some(b) = body {
        head.push_str(&format!("Content-Type: application/json\r\nContent-Length: {}\r\n", b.len()));
    } else if method != "GET" && method != "HEAD" {
        head.push_str("Content-Length: 0\r\n");
    }
    head.push_str("\r\n");
    let mut out = head.into_bytes();
    if let Some(b) = body {
        out.extend_from_slice(b);
    }
    out
}

/// Parse a full HTTP/1.1 response (status, body). Handles Content-Length, chunked and read-to-close.
pub fn parse_response(raw: &[u8]) -> Result<(u16, Vec<u8>), String> {
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").ok_or("no header end")?;
    let head = std::str::from_utf8(&raw[..split]).map_err(|e| e.to_string())?;
    let mut lines = head.split("\r\n");
    let status_line = lines.next().ok_or("empty response")?;
    let status: u16 = status_line.split_whitespace().nth(1).and_then(|s| s.parse().ok()).ok_or_else(|| format!("bad status line '{status_line}'"))?;
    let mut chunked = false;
    let mut len = None;
    for l in lines {
        let (k, v) = l.split_once(':').unwrap_or((l, ""));
        let (k, v) = (k.trim().to_ascii_lowercase(), v.trim());
        if k == "transfer-encoding" && v.eq_ignore_ascii_case("chunked") {
            chunked = true;
        } else if k == "content-length" {
            len = v.parse::<usize>().ok();
        }
    }
    let body = &raw[split + 4..];
    let body = if chunked {
        let mut out = Vec::new();
        let mut rest = body;
        loop {
            let nl = rest.windows(2).position(|w| w == b"\r\n").ok_or("bad chunk")?;
            let size = usize::from_str_radix(std::str::from_utf8(&rest[..nl]).map_err(|e| e.to_string())?.split(';').next().unwrap().trim(), 16).map_err(|e| e.to_string())?;
            rest = &rest[nl + 2..];
            if size == 0 {
                break;
            }
            if rest.len() < size {
                return Err("short chunk".into());
            }
            out.extend_from_slice(&rest[..size]);
            rest = &rest[(size + 2).min(rest.len())..];
        }
        out
    } else if let Some(n) = len {
        body[..n.min(body.len())].to_vec()
    } else {
        body.to_vec()
    };
    Ok((status, body))
}

fn decode<T: DeserializeOwned>(status: u16, body: &[u8]) -> Result<T, ClientError> {
    if !(200..300).contains(&status) {
        return Err(match serde_json::from_slice::<ApiErr>(body) {
            Ok(e) => ClientError::Api { status, code: e.error.code, message: e.error.message },
            Err(_) => ClientError::Api { status, code: "http".into(), message: String::from_utf8_lossy(body).into_owned() },
        });
    }
    serde_json::from_slice(body).map_err(|e| ClientError::Protocol(format!("{e}: {}", String::from_utf8_lossy(body))))
}

fn json<B: Serialize>(b: &B) -> Vec<u8> {
    serde_json::to_vec(b).expect("serialisable")
}

#[cfg(feature = "blocking")]
pub mod blocking {
    use super::*;
    use std::io::{Read, Write};
    use std::net::{TcpStream, ToSocketAddrs};

    /// One raw HTTP call; `timeout` covers connect and the whole read.
    pub fn call(method: &str, url: &str, body: Option<&[u8]>, timeout: Duration) -> Result<(u16, Vec<u8>), ClientError> {
        let (host, path) = split_url(url).map_err(ClientError::Protocol)?;
        let addr = host.to_socket_addrs().map_err(|e| ClientError::Unreachable(e.to_string()))?.next().ok_or_else(|| ClientError::Unreachable(format!("no address for {host}")))?;
        let mut s = TcpStream::connect_timeout(&addr, timeout.min(Duration::from_secs(5))).map_err(|e| ClientError::Unreachable(e.to_string()))?;
        s.set_read_timeout(Some(timeout)).ok();
        s.set_write_timeout(Some(timeout)).ok();
        s.write_all(&request_bytes(method, &host, &path, body)).map_err(|e| ClientError::Unreachable(e.to_string()))?;
        let mut raw = Vec::new();
        s.read_to_end(&mut raw).map_err(|e| ClientError::Unreachable(e.to_string()))?;
        parse_response(&raw).map_err(ClientError::Protocol)
    }

    #[derive(Clone, Debug)]
    pub struct Client {
        pub base: String,
    }

    impl Default for Client {
        fn default() -> Self {
            Client::new(&std::env::var("TOWER_QUEUE_URL").unwrap_or_else(|_| DEFAULT_URL.into()))
        }
    }

    impl Client {
        pub fn new(base: &str) -> Self {
            Client { base: base.trim_end_matches('/').to_string() }
        }

        fn go<T: DeserializeOwned>(&self, method: &str, path: &str, body: Option<Vec<u8>>, timeout_s: u64) -> Result<T, ClientError> {
            let (st, b) = call(method, &format!("{}{path}", self.base), body.as_deref(), Duration::from_secs(timeout_s))?;
            decode(st, &b)
        }

        pub fn enqueue(&self, j: &NewJob) -> Result<Item, ClientError> {
            self.go("POST", "/jobs", Some(json(j)), 10)
        }
        /// Long-poll up to `timeout_s` (max 60) for the next grant.
        pub fn wait(&self, id: u64, timeout_s: u64) -> Result<WaitResp, ClientError> {
            self.go("POST", &format!("/jobs/{id}/wait"), Some(json(&WaitReq { timeout_s: Some(timeout_s) })), timeout_s + 10)
        }
        pub fn renew(&self, id: u64) -> Result<Item, ClientError> {
            self.go("POST", &format!("/jobs/{id}/renew"), None, 10)
        }
        pub fn step_done(&self, id: u64, ok: bool, error: Option<String>) -> Result<Item, ClientError> {
            self.go("POST", &format!("/jobs/{id}/step-done"), Some(json(&StepDone { ok, error })), 10)
        }
        pub fn cancel(&self, id: u64) -> Result<Item, ClientError> {
            self.go("POST", &format!("/jobs/{id}/cancel"), None, 10)
        }
        pub fn move_item(&self, id: u64, dir: &str) -> Result<Item, ClientError> {
            self.go("POST", &format!("/jobs/{id}/move"), Some(json(&MoveReq { dir: dir.into() })), 10)
        }
        pub fn list(&self) -> Result<ItemList, ClientError> {
            self.go("GET", "/jobs", None, 10)
        }
        pub fn acquire(&self, l: &NewLease) -> Result<Item, ClientError> {
            let t = l.wait_s.unwrap_or(0) + 10;
            self.go("POST", "/leases", Some(json(l)), t)
        }
        pub fn lease_wait(&self, id: u64, timeout_s: u64) -> Result<WaitResp, ClientError> {
            self.go("POST", &format!("/leases/{id}/wait"), Some(json(&WaitReq { timeout_s: Some(timeout_s) })), timeout_s + 10)
        }
        pub fn lease_renew(&self, id: u64) -> Result<Item, ClientError> {
            self.go("POST", &format!("/leases/{id}/renew"), None, 10)
        }
        pub fn release(&self, id: u64) -> Result<Item, ClientError> {
            self.go("DELETE", &format!("/leases/{id}"), None, 10)
        }
        pub fn leases(&self) -> Result<ItemList, ClientError> {
            self.go("GET", "/leases", None, 10)
        }
        pub fn status(&self) -> Result<Status, ClientError> {
            self.go("GET", "/status", None, 10)
        }
        pub fn health(&self) -> Result<Health, ClientError> {
            self.go("GET", "/health", None, 5)
        }
        pub fn raw(&self, method: &str, path: &str, body: Option<Value>) -> Result<Value, ClientError> {
            self.go(method, path, body.map(|b| json(&b)), 70)
        }
    }
}

#[cfg(feature = "async")]
pub mod nonblocking {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    pub async fn call(method: &str, url: &str, body: Option<&[u8]>, timeout: Duration) -> Result<(u16, Vec<u8>), ClientError> {
        let (host, path) = split_url(url).map_err(ClientError::Protocol)?;
        let fut = async {
            let mut s = TcpStream::connect(&host).await.map_err(|e| ClientError::Unreachable(e.to_string()))?;
            s.write_all(&request_bytes(method, &host, &path, body)).await.map_err(|e| ClientError::Unreachable(e.to_string()))?;
            let mut raw = Vec::new();
            s.read_to_end(&mut raw).await.map_err(|e| ClientError::Unreachable(e.to_string()))?;
            parse_response(&raw).map_err(ClientError::Protocol)
        };
        tokio::time::timeout(timeout, fut).await.map_err(|_| ClientError::Unreachable(format!("timeout after {timeout:?}")))?
    }

    #[derive(Clone, Debug)]
    pub struct Client {
        pub base: String,
    }

    impl Default for Client {
        fn default() -> Self {
            Client::new(&std::env::var("TOWER_QUEUE_URL").unwrap_or_else(|_| DEFAULT_URL.into()))
        }
    }

    impl Client {
        pub fn new(base: &str) -> Self {
            Client { base: base.trim_end_matches('/').to_string() }
        }

        async fn go<T: DeserializeOwned>(&self, method: &str, path: &str, body: Option<Vec<u8>>, timeout_s: u64) -> Result<T, ClientError> {
            let (st, b) = call(method, &format!("{}{path}", self.base), body.as_deref(), Duration::from_secs(timeout_s)).await?;
            decode(st, &b)
        }

        pub async fn enqueue(&self, j: &NewJob) -> Result<Item, ClientError> {
            self.go("POST", "/jobs", Some(json(j)), 10).await
        }
        pub async fn wait(&self, id: u64, timeout_s: u64) -> Result<WaitResp, ClientError> {
            self.go("POST", &format!("/jobs/{id}/wait"), Some(json(&WaitReq { timeout_s: Some(timeout_s) })), timeout_s + 10).await
        }
        pub async fn renew(&self, id: u64) -> Result<Item, ClientError> {
            self.go("POST", &format!("/jobs/{id}/renew"), None, 10).await
        }
        pub async fn step_done(&self, id: u64, ok: bool, error: Option<String>) -> Result<Item, ClientError> {
            self.go("POST", &format!("/jobs/{id}/step-done"), Some(json(&StepDone { ok, error })), 10).await
        }
        pub async fn cancel(&self, id: u64) -> Result<Item, ClientError> {
            self.go("POST", &format!("/jobs/{id}/cancel"), None, 10).await
        }
        /// Non-terminal jobs and leases: holders first, then the queue in order.
        pub async fn active(&self) -> Result<ItemList, ClientError> {
            self.go("GET", "/jobs?state=active", None, 10).await
        }
        pub async fn acquire(&self, l: &NewLease) -> Result<Item, ClientError> {
            let t = l.wait_s.unwrap_or(0) + 10;
            self.go("POST", "/leases", Some(json(l)), t).await
        }
        pub async fn lease_renew(&self, id: u64) -> Result<Item, ClientError> {
            self.go("POST", &format!("/leases/{id}/renew"), None, 10).await
        }
        pub async fn release(&self, id: u64) -> Result<Item, ClientError> {
            self.go("DELETE", &format!("/leases/{id}"), None, 10).await
        }
        pub async fn status(&self) -> Result<Status, ClientError> {
            self.go("GET", "/status", None, 10).await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_and_response_parsing() {
        assert_eq!(split_url("http://127.0.0.1:8799").unwrap(), ("127.0.0.1:8799".into(), "/".into()));
        assert_eq!(split_url("http://localhost/x/y").unwrap(), ("localhost:80".into(), "/x/y".into()));
        assert!(split_url("https://x").is_err());
        let (s, b) = parse_response(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\n{}").unwrap();
        assert_eq!((s, b.as_slice()), (200, b"{}".as_slice()));
        let (s, b) = parse_response(b"HTTP/1.1 404 Not Found\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n2\r\nde\r\n0\r\n\r\n").unwrap();
        assert_eq!((s, b.as_slice()), (404, b"abcde".as_slice()));
    }
}
