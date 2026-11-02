//! Share DAG collector (Phase 1 of GNOSTR_POOL_PLAN.md).
//!
//! Subscribes to `gnostr-pool/shares/v1` on a Kubo RPC API, fetches each
//! announced share by CID (content addressing verifies the bytes), and
//! appends a dag-cbor chain node `{"prev": <tip>, "share": <cid>}` via
//! dag/put. The pool thus keeps a content-addressed, pinned record of every
//! gossiped share — one that survives miner disconnects and pool switches,
//! unlike the per-connection share accounting.
//!
//! The collector is best-effort: a dropped subscription is re-established
//! after a short delay, and malformed announcements are skipped.

use std::time::Duration;

use base64::Engine;
use tracing::{info, warn};

use crate::state::SharedStateHandle;

/// PubSub topic carrying share announcements.
pub const SHARES_TOPIC: &str = "gnostr-pool/shares/v1";

/// A share announcement received on [`SHARES_TOPIC`].
#[derive(Clone, Debug, PartialEq)]
pub struct ShareAnnouncement {
    pub cid: String,
    pub miner_id: String,
    pub share_difficulty: f64,
    pub ts: u64,
}

/// Parses an announcement payload; ignores anything that is not a share.
pub fn parse_share_announcement(data: &[u8]) -> Option<ShareAnnouncement> {
    let v: serde_json::Value = serde_json::from_slice(data).ok()?;
    if v.get("type")?.as_str()? != "share" {
        return None;
    }
    Some(ShareAnnouncement {
        cid: v.get("cid")?.as_str()?.to_string(),
        miner_id: v.get("miner_id")?.as_str()?.to_string(),
        share_difficulty: v.get("share_difficulty")?.as_f64()?,
        ts: v.get("ts")?.as_u64()?,
    })
}

/// The dag-json chain node linking a share to the previous tip. `prev` and
/// `share` are IPLD links (`{"/": cid}`), so the DAG is traversable with
/// plain dag/get.
pub fn dag_node_json(prev_tip: Option<&str>, share_cid: &str) -> serde_json::Value {
    serde_json::json!({
        "prev": prev_tip.map(|cid| serde_json::json!({"/": cid})),
        "share": {"/": share_cid},
    })
}

/// The pubsub HTTP commands take the topic arg in multibase base64url form.
fn encode_topic(topic: &str) -> String {
    format!(
        "u{}",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(topic)
    )
}

/// A `multipart/form-data` body with a single `file` part, as the Kubo RPC
/// `dag/put` command expects. Returns (body, Content-Type).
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

/// Spawns the collector against the Kubo RPC API at `api_addr` (`host:port`
/// or a full URL). Returns immediately; the task runs for the life of the
/// process.
pub fn spawn_share_dag_task(api_addr: &str, state: SharedStateHandle) -> tokio::task::JoinHandle<()> {
    let api = format!("http://{}", api_addr.trim_start_matches("http://"));
    tokio::spawn(async move {
        loop {
            if let Err(e) = collect(&api, &state).await {
                // println as well as tracing: pool_server's log only shows
                // println output.
                println!("⚠️ share DAG subscription dropped ({e}); resubscribing in 2s");
                warn!("share DAG subscription dropped ({e}); resubscribing in 2s");
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        }
    })
}

/// One subscription lifetime: stream announcements and append each share.
async fn collect(api: &str, state: &SharedStateHandle) -> Result<(), String> {
    let client = reqwest::Client::new();
    let mut resp = client
        .post(format!(
            "{api}/api/v0/pubsub/sub?arg={}",
            encode_topic(SHARES_TOPIC)
        ))
        .send()
        .await
        .map_err(|e| format!("pubsub/sub: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("pubsub/sub: HTTP {}", resp.status()));
    }
    println!("⛓️ share DAG collector subscribed to {SHARES_TOPIC} via {api}");
    info!("share DAG collector subscribed to {SHARES_TOPIC} via {api}");

    // The stream is NDJSON: one pubsub message per line, payload base64 in
    // the "data" field.
    let mut buf = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("pubsub/sub stream: {e}"))?
    {
        buf.extend_from_slice(&chunk);
        while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = buf.drain(..=pos).collect();
            if let Err(e) = handle_message(api, &client, state, &line).await {
                println!("⚠️ share announcement skipped: {e}");
                warn!("share announcement skipped: {e}");
            }
        }
    }
    Err("pubsub/sub stream ended".to_string())
}

/// Extracts and decodes the payload of a pubsub/sub NDJSON message. Kubo
/// encodes payloads as multibase base64url ("u" prefix).
pub fn decode_pubsub_payload(message: &serde_json::Value) -> Result<Vec<u8>, String> {
    let data = message
        .get("data")
        .and_then(|d| d.as_str())
        .ok_or("pubsub message has no data")?;
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(data.strip_prefix('u').unwrap_or(data))
        .map_err(|e| format!("pubsub data: {e}"))
}

/// Handles one NDJSON line from the pubsub subscription.
async fn handle_message(
    api: &str,
    client: &reqwest::Client,
    state: &SharedStateHandle,
    line: &[u8],
) -> Result<(), String> {
    let message: serde_json::Value =
        serde_json::from_slice(line).map_err(|e| format!("pubsub message: {e}"))?;
    let payload = decode_pubsub_payload(&message)?;
    let Some(announcement) = parse_share_announcement(&payload) else {
        return Err("not a share announcement".to_string());
    };
    fetch_and_append(api, client, state, announcement).await
}

/// Fetches the announced share by CID and appends it to the share DAG.
async fn fetch_and_append(
    api: &str,
    client: &reqwest::Client,
    state: &SharedStateHandle,
    announcement: ShareAnnouncement,
) -> Result<(), String> {
    // Content addressing verifies the bytes against the CID.
    let resp = client
        .post(format!(
            "{api}/api/v0/dag/get?arg={}&output-codec=dag-json",
            announcement.cid
        ))
        .send()
        .await
        .map_err(|e| format!("dag/get {}: {e}", announcement.cid))?;
    if !resp.status().is_success() {
        return Err(format!("dag/get {}: HTTP {}", announcement.cid, resp.status()));
    }
    let share_bytes = resp.bytes().await.map_err(|e| e.to_string())?;
    let share: serde_json::Value =
        serde_json::from_slice(&share_bytes).map_err(|e| format!("share JSON: {e}"))?;
    // Light structural check; full sv2 re-validation is only possible for
    // channels this pool served.
    if share.get("nonce").is_none() || share.get("job_id").is_none() {
        return Err(format!("{}: not a share record", announcement.cid));
    }

    let node = {
        let s = state.read().await;
        dag_node_json(s.share_dag_tip.as_deref(), &announcement.cid)
    };
    let (body, content_type) = multipart_body(node.to_string().into_bytes(), "node.json");
    let resp = client
        .post(format!(
            "{api}/api/v0/dag/put?store-codec=dag-cbor&input-codec=json&pin=true"
        ))
        .header(reqwest::header::CONTENT_TYPE, content_type)
        .body(body)
        .send()
        .await
        .map_err(|e| format!("dag/put: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("dag/put: HTTP {}", resp.status()));
    }
    let resp_bytes = resp.bytes().await.map_err(|e| e.to_string())?;
    let resp_json: serde_json::Value =
        serde_json::from_slice(&resp_bytes).map_err(|e| format!("dag/put: {e}"))?;
    let tip = resp_json
        .get("Cid")
        .and_then(|c| c.get("/"))
        .and_then(|v| v.as_str())
        .ok_or_else(|| format!("dag/put: unexpected response {resp_json}"))?
        .to_string();

    let len = {
        let mut s = state.write().await;
        s.share_dag_tip = Some(tip.clone());
        s.share_dag_len += 1;
        s.share_dag_len
    };
    // println as well as tracing: pool_server's log only shows println output.
    // Regtest share difficulties are far below 1, so use scientific notation
    // for small values.
    let difficulty = if announcement.share_difficulty < 0.01 {
        format!("{:.2e}", announcement.share_difficulty)
    } else {
        format!("{:.2}", announcement.share_difficulty)
    };
    println!(
        "⛓️ share DAG: #{len} from {} (difficulty {difficulty}) chained at {tip}",
        announcement.miner_id
    );
    info!(
        "share DAG: #{} from {} (difficulty {}) chained at {}",
        len, announcement.miner_id, difficulty, tip
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_share_announcement() {
        let payload = br#"{"type":"share","cid":"bafy-share","miner_id":"miner-1","share_difficulty":2.5,"ts":1762000000}"#;
        assert_eq!(
            parse_share_announcement(payload),
            Some(ShareAnnouncement {
                cid: "bafy-share".to_string(),
                miner_id: "miner-1".to_string(),
                share_difficulty: 2.5,
                ts: 1_762_000_000,
            })
        );
    }

    #[test]
    fn ignores_other_message_types_and_garbage() {
        assert_eq!(
            parse_share_announcement(br#"{"type":"health","pool":"miner-1"}"#),
            None
        );
        assert_eq!(parse_share_announcement(b"not json"), None);
        assert_eq!(
            parse_share_announcement(br#"{"type":"share","cid":"bafy"}"#),
            None
        );
    }

    #[test]
    fn dag_node_links_share_to_previous_tip() {
        assert_eq!(
            dag_node_json(None, "bafy-share"),
            serde_json::json!({"prev": null, "share": {"/": "bafy-share"}})
        );
        assert_eq!(
            dag_node_json(Some("bafy-prev"), "bafy-share"),
            serde_json::json!({"prev": {"/": "bafy-prev"}, "share": {"/": "bafy-share"}})
        );
    }

    #[test]
    fn topic_is_multibase_base64url() {
        assert_eq!(
            encode_topic("gnostr-pool/shares/v1"),
            "uZ25vc3RyLXBvb2wvc2hhcmVzL3Yx"
        );
    }

    #[test]
    fn decodes_a_kubo_pubsub_payload() {
        // Kubo's pubsub/sub NDJSON wraps the payload in multibase base64url.
        let inner = br#"{"type":"share","cid":"bafy-share","miner_id":"miner-1","share_difficulty":2.5,"ts":1762000000}"#;
        let encoded = format!(
            "u{}",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(inner)
        );
        let line = serde_json::json!({"from": "12D3KooWPeer", "data": encoded});
        let payload = decode_pubsub_payload(&line).unwrap();
        assert_eq!(payload, inner);
        assert!(parse_share_announcement(&payload).is_some());
    }
}
