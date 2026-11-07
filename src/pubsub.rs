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
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;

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
        // kubo streams one JSON envelope per line; the message payload is the
        // base64url "data" field.
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            let Ok(env) = serde_json::from_str::<serde_json::Value>(&line)
            else {
                continue;
            };
            let Some(data) = env["data"].as_str() else {
                continue;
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

/// Publish a payload on `topic` (curl -F file=@-). Fire-and-forget: errors
/// are swallowed, matching the sidecar behavior (a missed alert is retried
/// next round).
pub fn publish(api: u16, topic: &str, payload: &str) {
    if let Ok(mut c) = Command::new("curl")
        .args([
            "--disable",
            "-sf",
            "-X",
            "POST",
            "-F",
            "file=@-",
            &format!(
                "http://127.0.0.1:{api}/api/v0/pubsub/pub?arg={}",
                encode_topic(topic)
            ),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        if let Some(mut stdin) = c.stdin.take() {
            let _ = stdin.write_all(payload.as_bytes());
        }
        let _ = c.wait();
    }
}
