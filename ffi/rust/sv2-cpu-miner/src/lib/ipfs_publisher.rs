//! Share gossip to the pool mesh (Phase 1 of GNOSTR_POOL_PLAN.md).
//!
//! When the config sets `ipfs_api` (the Kubo RPC address of this miner's IPFS
//! node), every share the channel accepts is stored as a dag-cbor block via
//! `dag/put` and announced on [`SHARES_TOPIC`] with its CID. Pool nodes
//! subscribe, fetch the share by CID and chain it into the share DAG, so a
//! miner's contribution survives disconnects and pool switches.
//!
//! Publishing is fire-and-forget: it runs in a spawned task and failures are
//! logged, never fatal to mining.

use base64::Engine;
use serde::{Deserialize, Serialize};
use tracing::{debug, warn};

/// PubSub topic carrying share announcements.
pub const SHARES_TOPIC: &str = "gnostr-pool/shares/v1";

/// One share submitted to the mining server, stored as a dag-cbor block and
/// announced by CID on [`SHARES_TOPIC`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ShareRecord {
    pub channel_id: u32,
    pub sequence_number: u32,
    pub job_id: u32,
    pub nonce: u32,
    pub ntime: u32,
    pub version: u32,
    /// The share message's extranonce (the rollable bytes on an extended
    /// channel), hex-encoded. Empty on standard channels.
    pub extranonce: String,
    /// Bitcoin difficulty of the share's hash (max_target / hash).
    pub share_difficulty: f64,
    pub miner_id: String,
    /// Unix timestamp of the submission.
    pub ts: u64,
}

/// Approximate Bitcoin difficulty of a block hash, given as the 32 raw hash
/// bytes in little-endian order (as `Target::from_le_bytes` takes them):
/// `max_target / hash`, computed from the hash's high 128 bits.
pub fn hash_difficulty(raw_hash_le: &[u8; 32]) -> f64 {
    let high = u128::from_le_bytes(raw_hash_le[16..].try_into().expect("slice of 32"));
    if high == 0 {
        // hash < 2^128: beyond what the approximation can express
        return f64::MAX;
    }
    // max_target = 0xffff * 2^208 and hash ~= high * 2^128, so
    // difficulty ~= 0xffff * 2^80 / high.
    (0xffff_u64 as f64 * 2f64.powi(80)) / high as f64
}

/// The pubsub HTTP commands take the topic arg in multibase base64url form.
fn encode_topic(topic: &str) -> String {
    format!(
        "u{}",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(topic)
    )
}

/// A `multipart/form-data` body with a single `file` part, as the Kubo RPC
/// `dag/put` and `pubsub/pub` commands expect. Returns (body, Content-Type).
fn multipart_body(data: Vec<u8>, file_name: &str) -> (Vec<u8>, String) {
    let boundary = "gnostr-pool-boundary";
    let mut body = Vec::with_capacity(data.len() + 256);
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{file_name}\"\r\nContent-Type: application/json\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(&data);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    (body, format!("multipart/form-data; boundary={boundary}"))
}

/// Publishes shares to the mesh through a Kubo RPC API. Cheap to clone; every
/// clone shares the connection pool.
#[derive(Clone)]
pub struct SharePublisher {
    client: reqwest::Client,
    /// Base URL of the Kubo RPC API, e.g. `http://127.0.0.1:5201`.
    api: String,
    miner_id: String,
    topic_arg: String,
}

impl SharePublisher {
    /// `api_addr` is the Kubo RPC address in `host:port` form (an
    /// `http://` prefix is accepted and stripped).
    pub fn new(api_addr: &str, miner_id: String) -> Self {
        Self {
            client: reqwest::Client::new(),
            api: format!("http://{}", api_addr.trim_start_matches("http://")),
            miner_id,
            topic_arg: encode_topic(SHARES_TOPIC),
        }
    }

    /// Identity stamped on every share this publisher gossips.
    pub fn miner_id(&self) -> &str {
        &self.miner_id
    }

    /// Stores the share and announces its CID, in a spawned task. Mining is
    /// never blocked on or failed by gossip.
    pub fn publish_share(&self, record: ShareRecord) {
        let publisher = self.clone();
        tokio::spawn(async move {
            match publisher.put_and_announce(record).await {
                Ok(cid) => debug!("Share gossiped: {cid}"),
                Err(e) => warn!("Share gossip failed (mining unaffected): {e}"),
            }
        });
    }

    /// dag/put the share as dag-cbor, then announce the resulting CID on
    /// [`SHARES_TOPIC`]. Returns the share's CID.
    async fn put_and_announce(&self, mut record: ShareRecord) -> Result<String, String> {
        record.miner_id = self.miner_id.clone();
        let share_json = serde_json::to_vec(&record).map_err(|e| e.to_string())?;

        let (body, content_type) = multipart_body(share_json, "share.json");
        let resp = self
            .client
            .post(format!(
                "{}/api/v0/dag/put?store-codec=dag-cbor&input-codec=json&pin=true",
                self.api
            ))
            .header(reqwest::header::CONTENT_TYPE, content_type)
            .body(body)
            .send()
            .await
            .map_err(|e| format!("dag/put: {e}"))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(format!("dag/put: HTTP {status}: {body}"));
        }
        let resp_bytes = resp.bytes().await.map_err(|e| format!("dag/put: {e}"))?;
        let resp_json: serde_json::Value =
            serde_json::from_slice(&resp_bytes).map_err(|e| format!("dag/put: {e}"))?;
        // {"Cid":{"/":"<cid>"}} — the "/" key cannot be addressed with a JSON
        // pointer, so index it directly.
        let cid = resp_json
            .get("Cid")
            .and_then(|c| c.get("/"))
            .and_then(|v| v.as_str())
            .ok_or_else(|| format!("dag/put: unexpected response {resp_json}"))?
            .to_string();

        let announcement = serde_json::json!({
            "type": "share",
            "cid": cid,
            "miner_id": record.miner_id,
            "share_difficulty": record.share_difficulty,
            "ts": record.ts,
        });
        let (body, content_type) =
            multipart_body(announcement.to_string().into_bytes(), "announcement.json");
        let resp = self
            .client
            .post(format!(
                "{}/api/v0/pubsub/pub?arg={}",
                self.api, self.topic_arg
            ))
            .header(reqwest::header::CONTENT_TYPE, content_type)
            .body(body)
            .send()
            .await
            .map_err(|e| format!("pubsub/pub: {e}"))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(format!("pubsub/pub: HTTP {status}: {body}"));
        }
        Ok(cid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn difficulty_one_hash_has_difficulty_one() {
        // The difficulty-1 target 0xffff * 2^208 as little-endian bytes.
        let mut hash = [0u8; 32];
        hash[26] = 0xff;
        hash[27] = 0xff;
        let difficulty = hash_difficulty(&hash);
        assert!((difficulty - 1.0).abs() < 1e-6, "{difficulty}");
    }

    #[test]
    fn easier_hashes_have_lower_difficulty() {
        // Easiest possible hash: every byte set.
        let mut hash = [0xff; 32];
        let easy = hash_difficulty(&hash);
        // Hardest the approximation expresses: only the lowest bit of the
        // high half set, so high == 1 and difficulty ~= 0xffff * 2^80.
        hash[16..].fill(0);
        hash[16] = 1;
        let harder = hash_difficulty(&hash);
        assert!(easy < 1.0, "{easy}");
        assert!(harder > 1e28, "{harder}");
        // hash == 0 saturates instead of dividing by zero
        assert_eq!(hash_difficulty(&[0u8; 32]), f64::MAX);
    }

    #[test]
    fn topic_is_multibase_base64url() {
        assert_eq!(
            encode_topic("gnostr-pool/shares/v1"),
            "uZ25vc3RyLXBvb2wvc2hhcmVzL3Yx"
        );
    }

    #[test]
    fn share_record_round_trips_as_json() {
        let record = ShareRecord {
            channel_id: 1,
            sequence_number: 2,
            job_id: 3,
            nonce: 4,
            ntime: 5,
            version: 6,
            extranonce: "deadbeef".to_string(),
            share_difficulty: 1.5,
            miner_id: "miner-1".to_string(),
            ts: 1_762_000_000,
        };
        let json = serde_json::to_string(&record).unwrap();
        let back: ShareRecord = serde_json::from_str(&json).unwrap();
        assert_eq!(record, back);
    }

    /// A mock Kubo RPC: answers dag/put with a fixed CID and records the
    /// announcement body of the following pubsub/pub.
    #[tokio::test]
    async fn share_is_stored_then_announced_by_cid() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = tokio::sync::oneshot::channel::<String>();

        tokio::spawn(async move {
            let mut tx = Some(tx);
            for request_number in 0..2 {
                let (mut socket, _) = listener.accept().await.unwrap();
                // Read headers, then exactly Content-Length bytes of body.
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                let (headers, body) = loop {
                    let n = socket.read(&mut chunk).await.unwrap();
                    assert!(n > 0, "connection closed mid-request");
                    buf.extend_from_slice(&chunk[..n]);
                    let Some(headers_end) =
                        buf.windows(4).position(|w| w == b"\r\n\r\n").map(|p| p + 4)
                    else {
                        continue;
                    };
                    let headers = String::from_utf8_lossy(&buf[..headers_end]).to_string();
                    let length: usize = headers
                        .lines()
                        .filter(|l| l.to_ascii_lowercase().starts_with("content-length:"))
                        .filter_map(|l| l.rsplit_once(':').and_then(|(_, v)| v.trim().parse().ok()))
                        .next()
                        .unwrap_or(0);
                    if buf.len() - headers_end >= length {
                        break (headers, buf[headers_end..headers_end + length].to_vec());
                    }
                };

                if request_number == 0 {
                    assert!(headers.starts_with("POST /api/v0/dag/put?"), "{headers}");
                    let share_json = String::from_utf8(body).unwrap();
                    assert!(share_json.contains("\"nonce\":42"), "{share_json}");
                    let reply = serde_json::json!({"Cid": {"/": "bafy-share-cid"}}).to_string();
                    socket
                        .write_all(
                            format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                                reply.len(),
                                reply
                            )
                            .as_bytes(),
                        )
                        .await
                        .unwrap();
                } else {
                    assert!(headers.starts_with("POST /api/v0/pubsub/pub?"), "{headers}");
                    assert!(
                        headers.contains("arg=uZ25vc3RyLXBvb2wvc2hhcmVzL3Yx"),
                        "{headers}"
                    );
                    tx.take()
                        .unwrap()
                        .send(String::from_utf8(body).unwrap())
                        .unwrap();
                    let reply = "{}";
                    socket
                        .write_all(
                            format!(
                                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{}",
                                reply.len(),
                                reply
                            )
                            .as_bytes(),
                        )
                        .await
                        .unwrap();
                }
            }
        });

        let publisher = SharePublisher::new(&format!("127.0.0.1:{port}"), "miner-1".to_string());
        let record = ShareRecord {
            channel_id: 1,
            sequence_number: 1,
            job_id: 1,
            nonce: 42,
            ntime: 100,
            version: 0x2000_0000,
            extranonce: String::new(),
            share_difficulty: 2.0,
            miner_id: String::new(),
            ts: 1_762_000_000,
        };
        let cid = publisher.put_and_announce(record).await.unwrap();
        assert_eq!(cid, "bafy-share-cid");

        let announcement_body = rx.await.unwrap();
        // multipart body: headers, blank line, JSON, then the closing boundary
        let json_start = announcement_body.find("\r\n\r\n").unwrap() + 4;
        let json_end = announcement_body[json_start..].find("\r\n--").unwrap() + json_start;
        let announcement: serde_json::Value =
            serde_json::from_str(&announcement_body[json_start..json_end]).unwrap();
        assert_eq!(announcement["type"], "share");
        assert_eq!(announcement["cid"], "bafy-share-cid");
        assert_eq!(announcement["miner_id"], "miner-1");
        assert_eq!(announcement["share_difficulty"], 2.0);
    }
}
