//! bft_time_sync — BFT time-agreement sidecar for one gnostr-pool mesh node.
//!
//! Subscribes to the `gnostr-pool/control/v1` heartbeat topic through the
//! node's kubo HTTP API (streaming ndjson envelopes; the `ipfs pubsub sub`
//! CLI buffers stdout when piped and cannot be used here), turns each peer
//! heartbeat's `ts` into a clock estimate (difference + accuracy bound from
//! sample staleness), and runs the BFT consensus from
//! `gnostr_pool_ffi::bft_time` (see docs/BFT_TIME.md).
//!
//! Every sync round writes a JSON clock state to `--clock-file`
//! (`{"offset_ms", "slew_rate", "status", "logical_ts", "samples"}`), which
//! the orchestrator's heartbeat publisher embeds so the whole mesh — and the
//! dashboard — can see every node's clock health. Consensus failures are
//! gossiped back to the control topic as `{"type":"clock-alert", ...}`.

use clap::Parser;
use gnostr_pool_ffi::bft_time::{ClockStatus, Estimation, SyncState};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Parser, Debug)]
#[command(
    name = "bft_time_sync",
    about = "BFT mesh time sync over the gnostr-pool control topic",
    version = concat!(env!("CARGO_PKG_VERSION"), " (", env!("BUILD_GIT_HASH"), ")")
)]
struct Args {
    /// kubo API port of the node to sample through.
    #[arg(long)]
    api: u16,

    /// Node name (used in alerts and log lines).
    #[arg(long)]
    name: String,

    /// Peer ID of this node (excluded from its own estimate set).
    #[arg(long, default_value = "")]
    peer: String,

    /// Write the clock state JSON here after every sync round.
    #[arg(long)]
    clock_file: PathBuf,

    /// Byzantine fault budget; at least 2f+1 fresh samples are required.
    #[arg(long, default_value_t = 1)]
    f: usize,

    /// Seconds between sync rounds (should match the heartbeat interval).
    #[arg(long, default_value_t = 5.0)]
    interval: f64,

    /// Drop peer samples older than this many seconds.
    #[arg(long, default_value_t = 20.0)]
    sample_ttl: f64,
}

// Heartbeat topic, generated from the pool-bridge crate's Cargo metadata
// (build.rs) so it can never drift from the compiled pool identity.
const CONTROL_TOPIC: &str = env!("GNOSTR_POOL_TOPIC_CONTROL");
/// Base accuracy bound (seconds) for a fresh sample; grows with staleness.
const BASE_ACCURACY: f64 = 0.5;

fn system_unix() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

/// base64url-encode without padding + multibase "u" prefix (kubo pubsub
/// topic form).
fn encode_topic(t: &str) -> String {
    const TBL: &[u8] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::from("u");
    for chunk in t.as_bytes().chunks(3) {
        let n = chunk.iter().fold(0u32, |acc, &c| (acc << 8) | c as u32)
            << (8 * (3 - chunk.len()));
        let chars = match chunk.len() {
            3 => 4,
            2 => 3,
            _ => 2,
        };
        for i in 0..chars {
            out.push(TBL[((n >> (18 - 6 * i)) & 63) as usize] as char);
        }
    }
    out
}

/// Decode a multibase base64url ("u"-prefixed, unpadded) string.
fn decode_base64url(s: &str) -> Option<Vec<u8>> {
    let s = s.strip_prefix('u').unwrap_or(s);
    let val = |c: u8| -> Option<u32> {
        match c {
            b'A'..=b'Z' => Some((c - b'A') as u32),
            b'a'..=b'z' => Some((c - b'a' + 26) as u32),
            b'0'..=b'9' => Some((c - b'0' + 52) as u32),
            b'-' => Some(62),
            b'_' => Some(63),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let mut acc = 0u32;
    let mut bits = 0u32;
    for &c in s.as_bytes() {
        acc = (acc << 6) | val(c)?;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

/// Spawn a streaming HTTP pubsub subscription on the control topic and feed
/// decoded payload lines into the returned channel.
fn spawn_subscription(api: u16) -> (Child, mpsc::Receiver<String>) {
    let mut child = Command::new("curl")
        .args([
            "--disable",
            "-sfN",
            "-X",
            "POST",
            &format!(
                "http://127.0.0.1:{api}/api/v0/pubsub/sub?arg={}",
                encode_topic(CONTROL_TOPIC)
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
            let Some(bytes) = decode_base64url(data) else {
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

/// Publish a clock alert on the control topic (curl -F file=@-).
fn publish_alert(api: u16, payload: &str) {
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
                encode_topic(CONTROL_TOPIC)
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

fn main() {
    let args = Args::parse();
    let mut clock =
        SyncState::new(args.f, &args.clock_file.with_extension("ckpt"));
    let (mut sub, mut rx) = spawn_subscription(args.api);
    println!(
        "{}: BFT time sync on {CONTROL_TOPIC} (f={}, quorum {}+)",
        args.name,
        args.f,
        2 * args.f + 1
    );

    // Latest heartbeat per peer: (advertised ts, when we received it).
    let mut samples: HashMap<String, (f64, Instant)> = HashMap::new();
    let mut round = 0u64;
    loop {
        // Drain heartbeats for one interval.
        let deadline = Instant::now() + Duration::from_secs_f64(args.interval);
        loop {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            match rx.recv_timeout(deadline - now) {
                Ok(line) => {
                    let Ok(v) =
                        serde_json::from_str::<serde_json::Value>(&line)
                    else {
                        continue;
                    };
                    if v["type"].as_str() != Some("health") {
                        continue;
                    }
                    let (Some(peer), Some(ts)) =
                        (v["peer"].as_str(), v["ts"].as_f64())
                    else {
                        continue;
                    };
                    if peer == args.peer {
                        continue;
                    }
                    samples.insert(peer.to_string(), (ts, Instant::now()));
                }
                Err(mpsc::RecvTimeoutError::Timeout) => break,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    // Subscription died; restart it.
                    let _ = sub.kill();
                    let (new_sub, new_rx) = spawn_subscription(args.api);
                    sub = new_sub;
                    rx = new_rx;
                    eprintln!("{}: pubsub subscription restarted", args.name);
                    break;
                }
            }
        }

        // Turn fresh samples into estimates. A heartbeat advertised ts at
        // receipt; by now it refers to ts + age. Accuracy: base bound plus
        // the sample's age (its value grows less certain as it stales).
        let now = system_unix();
        samples
            .retain(|_, (_, at)| at.elapsed().as_secs_f64() <= args.sample_ttl);
        let estimates: Vec<Estimation> = samples
            .values()
            .map(|(ts, at)| {
                let age = at.elapsed().as_secs_f64();
                Estimation {
                    d: (ts + age) - now,
                    a: BASE_ACCURACY + age,
                }
            })
            .collect();

        clock.apply_bft_sync(&estimates);
        let logical = clock.logical_unix();
        let status = clock.status.label().to_string();
        let state = format!(
            "{{\"offset_ms\":{},\"slew_rate\":{:.6},\"status\":\"{status}\",\"logical_ts\":{logical:.6},\"samples\":{}}}",
            clock.offset_ms(),
            clock.slew_rate(),
            estimates.len()
        );
        if let Err(e) = std::fs::write(&args.clock_file, &state) {
            eprintln!("{}: could not write clock file: {e}", args.name);
        }

        if let Some(reason) = clock.pending_alert.take() {
            let alert = format!(
                "{{\"type\":\"clock-alert\",\"pool\":\"{}\",\"peer\":\"{}\",\"reason\":\"{reason}\",\"ts\":{}}}",
                args.name, args.peer, now as u64
            );
            publish_alert(args.api, &alert);
            eprintln!("{}: clock alert gossiped: {reason}", args.name);
        }

        round += 1;
        if round == 1
            || round % 12 == 0
            || matches!(clock.status, ClockStatus::Unreliable(_))
        {
            println!(
                "{}: round {round}: {status} offset={}ms slew={:.6} samples={}",
                args.name,
                clock.offset_ms(),
                clock.slew_rate(),
                estimates.len()
            );
        }
    }
}
