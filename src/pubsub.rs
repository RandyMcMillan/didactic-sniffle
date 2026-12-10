//! Kubo HTTP pubsub transport: streaming subscription + fire-and-forget
//! publish against a node's `/api/v0/pubsub` CoreAPI.
//!
//! Extracted from the `gnostr-time-sync` and `gnostr-hashrate` binaries.
//! Both need the same two operations; keeping one copy here means the wire
//! behavior (curl flags, envelope parsing, base64url payloads) cannot drift.
//!
//! Why curl and not the FFI: kubo streams pubsub as ndjson over HTTP, and
//! the `ipfs pubsub sub` CLI buffers stdout when piped, so a streaming
//! subscription has to go through the API.

use crate::topics::encode_topic;
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

/// Spawn a streaming HTTP pubsub subscription on `topic` and feed decoded
/// payload lines into the returned channel. The returned [`Child`] is the
/// curl process; kill it to end the subscription.
pub fn spawn_subscription(
    api: u16,
    topic: &str,
) -> (Child, mpsc::Receiver<String>) {
    let mut child = Command::new("curl")
        .args([
            "--disable",
            "-sfN",
            "-X",
            "POST",
            &format!(
                "http://127.0.0.1:{api}/api/v0/pubsub/sub?arg={}",
                encode_topic(topic)
            ),
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("failed to start pubsub subscription");
    let stdout = child.stdout.take().expect("subscription stdout");
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        // kubo streams one JSON envelope per line; the message payload is
        // the base64url "data" field. The c-ipfs stack serves the field as
        // MULTIBASE base64url — a 'u' prefix before the unpadded payload —
        // so on the cipfs backend the prefix is stripped before decoding
        // (undecodable-with-prefix messages were silently dropped here,
        // starving the verified-hashrate quorum on the first full-cluster
        // cipfs soak, 2026-12-10). Backend-keyed, not heuristic: a kubo
        // payload may legitimately start with 'u'.
        let multibase = crate::ipfs_node::backend()
            != crate::ipfs_node::Backend::Kubo;
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            let Ok(env) = serde_json::from_str::<serde_json::Value>(&line)
            else {
                continue;
            };
            let Some(data) = env["data"].as_str() else {
                continue;
            };
            let data = if multibase {
                data.strip_prefix('u').unwrap_or(data)
            } else {
                data
            };
            let Some(bytes) = crate::topics::decode_base64url(data) else {
                continue;
            };
            if let Ok(text) = String::from_utf8(bytes) {
                if tx.send(text).is_err() {
                    return;
                }
            }
        }
    });
    (child, rx)
}

/// Publish a payload on `topic`. Fire-and-forget: errors are swallowed,
/// matching the sidecar behavior (a missed alert is retried next
/// round).
///
/// Transport: a process-global blocking reqwest client, connection-
/// reused. One curl process per share (thousands per round across the
/// sidecars) made macOS re-assess the binary signature for every exec —
/// syspolicyd starved the whole box; an in-process client removes the
/// exec entirely.
pub fn publish(api: u16, topic: &str, payload: &str) {
    fn client() -> &'static reqwest::blocking::Client {
        static CLIENT: std::sync::OnceLock<reqwest::blocking::Client> =
            std::sync::OnceLock::new();
        CLIENT.get_or_init(|| {
            reqwest::blocking::Client::builder()
                .pool_max_idle_per_host(8)
                .timeout(Duration::from_secs(5))
                .build()
                .unwrap_or_default()
        })
    }
    let url = format!(
        "http://127.0.0.1:{api}/api/v0/pubsub/pub?arg={}",
        encode_topic(topic)
    );
    // Raw-body publish (kubo's canonical form) — NOT multipart: the
    // c-ipfs multipart parser fails on reqwest-shaped bodies and
    // publishes the RAW MULTIPART ENVELOPE as the message, which is how
    // hashrate attestations arrived as boundary-delimited garbage and
    // the verified-hashrate quorum starved on the cipfs soak
    // (2026-12-10). Both stacks accept the raw body.
    let _ = client().post(&url).body(payload.to_string()).send();
}
