//! The pool's public/private CoinJoin API: a tiny std-only HTTP server
//! next to the orchestrator, plus the shared feed cache it reads.
//!
//! Streaming is NOT re-invented here: the chain-scoped pubsub topics
//! (`gnostr-pool/mempool/v1/<chain>` and friends) already give every
//! client a live WebSocket-class channel through any kubo API port
//! (`POST /api/v0/pubsub/sub?arg=<topic>`); see docs/COINJOIN_API.md.
//! This server owns the request/response surface:
//!
//! Public:
//!   GET  /v1/mempool          the newest classified mempool snapshot
//!   GET  /v1/tx/<txid>        one transaction from that snapshot
//!   GET  /v1/economy          the simulated economy's participants
//!   POST /v1/submit           validate + broadcast a raw tx hex
//!
//! Private (header `X-Pool-Token`, demo default):
//!   GET  /v1/audit            the local payout-audit trail (JSONL tail)
//!
//! Everything is JSON. Unknown paths are 404, wrong methods 405, bad
//! JSON 400 with a plain-text reason — the same contract discipline as
//! rbitcoin.space's allow-list.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};

use serde_json::json;

pub const COINJOIN_API_PORT: u16 = 8200;

/// The newest mempool feed payload, stashed by start_mempool_feed so
/// the API can serve it without touching the chain RPC.
pub type FeedCache = Arc<Mutex<Option<serde_json::Value>>>;

pub fn new_cache() -> FeedCache {
    Arc::new(Mutex::new(None))
}

/// The demo token: an env override in any real deployment; the demo
/// ships the well-known value so the private namespace is usable
/// out of the box (this is a testnet pool, never real funds).
fn private_token() -> String {
    std::env::var("GNOSTR_POOL_TOKEN").unwrap_or_else(|_| "pleb".into())
}

/// Bind the loopback port and serve forever (spawned by the
/// orchestrator). `submit` routes a raw hex tx through the pool's own
/// submission path; `audit` reads the JSONL trail.
pub fn start(
    cache: FeedCache,
    submit: Arc<dyn Fn(&str) -> Result<String, String> + Send + Sync>,
    audit: Arc<dyn Fn() -> String + Send + Sync>,
) {
    std::thread::spawn(move || {
        let listener = match TcpListener::bind(("127.0.0.1", COINJOIN_API_PORT))
        {
            Ok(l) => l,
            Err(e) => {
                eprintln!(
                    "coinjoin api: could not bind :{COINJOIN_API_PORT}: {e}"
                );
                return;
            }
        };
        println!(
            "coinjoin api: http://127.0.0.1:{COINJOIN_API_PORT}/v1/mempool"
        );
        for conn in listener.incoming() {
            let Ok(stream) = conn else { continue };
            let cache = Arc::clone(&cache);
            let submit = Arc::clone(&submit);
            let audit = Arc::clone(&audit);
            std::thread::spawn(move || {
                let _ = handle(stream, cache, submit, audit);
            });
        }
    });
}

struct Request {
    method: String,
    path: String,
    token: Option<String>,
    body: String,
}

fn parse_request(stream: &mut TcpStream) -> Option<Request> {
    let mut buf = [0u8; 8192];
    let mut head = Vec::new();
    // Read until the header terminator (requests here are small).
    loop {
        let n = stream.read(&mut buf).ok()?;
        if n == 0 {
            return None;
        }
        head.extend_from_slice(&buf[..n]);
        if head.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
        if head.len() > 16384 {
            return None;
        }
    }
    let head_str = String::from_utf8_lossy(&head);
    let mut lines = head_str.split("\r\n");
    let request_line = lines.next()?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next()?.to_string();
    let path = parts.next()?.to_string();
    let mut content_length = 0usize;
    let mut token = None;
    for line in lines {
        if let Some(v) = line.to_ascii_lowercase().strip_prefix("x-pool-token:")
        {
            token = Some(v.trim().to_string());
        }
        if let Some(v) =
            line.to_ascii_lowercase().strip_prefix("content-length:")
        {
            content_length = v.trim().parse().unwrap_or(0);
        }
        if line.is_empty() {
            break;
        }
    }
    // Body may already be partially read; fetch the rest.
    let header_end = head.windows(4).position(|w| w == b"\r\n\r\n")? + 4;
    let mut body_bytes = head[header_end..].to_vec();
    while body_bytes.len() < content_length {
        let n = stream.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        body_bytes.extend_from_slice(&buf[..n]);
    }
    Some(Request {
        method,
        path: path.split('?').next().unwrap_or(&path).to_string(),
        token,
        body: String::from_utf8_lossy(&body_bytes).to_string(),
    })
}

fn reply(
    stream: &mut TcpStream,
    status: &str,
    ctype: &str,
    body: &str,
) -> std::io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 {}\r\ncontent-type: {}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
        status,
        ctype,
        body.len(),
        body
    )
}

fn handle(
    mut stream: TcpStream,
    cache: FeedCache,
    submit: Arc<dyn Fn(&str) -> Result<String, String> + Send + Sync>,
    audit: Arc<dyn Fn() -> String + Send + Sync>,
) -> std::io::Result<()> {
    let Some(req) = parse_request(&mut stream) else {
        return reply(
            &mut stream,
            "400 Bad Request",
            "text/plain",
            "unreadable request",
        );
    };
    let body = match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/v1/mempool") => {
            let snap = cache.lock().map(|g| g.clone()).unwrap_or(None);
            match snap {
                Some(v) => json!(v).to_string(),
                None => json!({"error": "no mempool snapshot yet"}).to_string(),
            }
        }
        ("GET", p) if p.starts_with("/v1/tx/") => {
            let txid = p.trim_start_matches("/v1/tx/");
            let snap = cache.lock().map(|g| g.clone()).unwrap_or(None);
            let hit = snap.and_then(|v| {
                v["txs"]
                    .as_array()
                    .and_then(|a| a.iter().find(|t| t["txid"] == txid).cloned())
            });
            match hit {
                Some(t) => t.to_string(),
                None => {
                    return reply(
                        &mut stream,
                        "404 Not Found",
                        "application/json",
                        &json!({"error": "tx not in the mempool snapshot"})
                            .to_string(),
                    )
                }
            }
        }
        ("GET", "/v1/economy") => economy_json(),
        ("POST", "/v1/submit") => {
            let Ok(v) = serde_json::from_str::<serde_json::Value>(&req.body)
            else {
                return reply(
                    &mut stream,
                    "400 Bad Request",
                    "application/json",
                    &json!({"error": "body must be JSON: {\"hex\": \"<raw tx>\"}"}).to_string(),
                );
            };
            let hex = v["hex"].as_str().unwrap_or_default();
            if hex.is_empty()
                || hex.len() % 2 != 0
                || !hex.bytes().all(|b| b.is_ascii_hexdigit())
            {
                return reply(
                    &mut stream,
                    "400 Bad Request",
                    "application/json",
                    &json!({"error": "hex must be even-length hex"})
                        .to_string(),
                );
            }
            match submit(hex) {
                Ok(txid) => json!({"accepted": true, "txid": txid}).to_string(),
                Err(e) => {
                    return reply(
                        &mut stream,
                        "422 Unprocessable Entity",
                        "application/json",
                        &json!({"accepted": false, "error": e}).to_string(),
                    )
                }
            }
        }
        ("GET", "/v1/audit") => {
            if req.token.as_deref() != Some(private_token().as_str()) {
                return reply(
                    &mut stream,
                    "401 Unauthorized",
                    "application/json",
                    &json!({"error": "X-Pool-Token required"}).to_string(),
                );
            }
            audit()
        }
        ("GET", _) => {
            return reply(
                &mut stream,
                "404 Not Found",
                "application/json",
                &json!({"error": "unknown path", "paths": [
                    "/v1/mempool", "/v1/tx/<txid>", "/v1/economy",
                    "/v1/submit", "/v1/audit"]})
                .to_string(),
            )
        }
        _ => {
            return reply(
                &mut stream,
                "405 Method Not Allowed",
                "application/json",
                &json!({"error": "method not allowed"}).to_string(),
            )
        }
    };
    reply(&mut stream, "200 OK", "application/json", &body)
}

/// The economy overview: who participates, with what weight, and the
/// scenario mix — the same DEMO_PARTY_WALLETS the economy runs on.
fn economy_json() -> String {
    let parties: Vec<serde_json::Value> = crate::chain::DEMO_PARTY_WALLETS
        .iter()
        .map(|(name, branch, weight)| {
            json!({
                "name": name,
                "branch": branch,
                "weight": weight,
                "deterministic": true,
            })
        })
        .collect();
    json!({
        "parties": parties,
        "note": "joins are built per block from weighted draws; see docs/COINJOIN_API.md",
    })
    .to_string()
}
