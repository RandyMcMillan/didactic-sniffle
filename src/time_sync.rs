//! BFT mesh time-sync sidecar core: subscribe to the pool control topic,
//! turn peer heartbeats into clock estimates, run the consensus from
//! [`crate::bft_time`], publish the clock state and gossip alerts.
//!
//! Extracted from the `gnostr-time-sync` binary (see docs/BFT_TIME.md); the
//! binary keeps only its clap CLI and maps the parsed flags into
//! [`TimeSyncConfig`]. Runs forever.

use crate::bft_time::{ClockStatus, Estimation, SyncState};
use crate::pubsub::{publish, spawn_subscription};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

// Heartbeat topic, generated from the pool-bridge crate's Cargo metadata
// (build.rs) so it can never drift from the compiled pool identity.
/// Build-time default; the orchestrator passes its derived mesh topic via
/// `--control-topic`.
pub const DEFAULT_CONTROL_TOPIC: &str = env!("GNOSTR_POOL_TOPIC_CONTROL");
/// Base accuracy bound (seconds) for a fresh sample; grows with staleness.
const BASE_ACCURACY: f64 = 0.5;

/// Everything [`run`] needs, mapped 1:1 from the sidecar's CLI flags.
pub struct TimeSyncConfig {
    /// kubo API port of the node to sample through.
    pub api: u16,
    /// Node name (used in alerts and log lines).
    pub name: String,
    /// Peer ID of this node (excluded from its own estimate set).
    pub peer: String,
    /// Write the clock state JSON here after every sync round.
    pub clock_file: PathBuf,
    /// Control topic (resolved by main: `--control-topic` or the
    /// build-time default).
    pub control_topic: String,
    /// Byzantine fault budget; at least 2f+1 fresh samples are required.
    pub f: usize,
    /// Seconds between sync rounds (should match the heartbeat interval).
    pub interval: f64,
    /// Drop peer samples older than this many seconds.
    pub sample_ttl: f64,
}

/// System wall clock as seconds since the Unix epoch.
pub fn system_unix() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

/// Run the sync loop forever: drain heartbeats for `interval`, apply BFT
/// consensus, write the clock file, gossip alerts.
pub fn run(cfg: &TimeSyncConfig) -> ! {
    let mut clock =
        SyncState::new(cfg.f, &cfg.clock_file.with_extension("ckpt"));
    let (mut sub, mut rx) =
        spawn_subscription(cfg.api, cfg.control_topic.as_str());
    println!(
        "{}: BFT time sync on {} (f={}, quorum {}+)",
        cfg.control_topic,
        cfg.name,
        cfg.f,
        2 * cfg.f + 1
    );

    // Latest heartbeat per peer: (advertised ts, when we received it).
    let mut samples: HashMap<String, (f64, Instant)> = HashMap::new();
    let mut round = 0u64;
    // Wedge detection: a healthy control stream carries heartbeats every
    // 5s from every node, so an interval with ZERO messages means the
    // stream wedged open-but-silent (recv_timeout returns Timeout either
    // way — see hashrate.rs SUB_STALE_SECS for the full story). Two
    // consecutive empty rounds force a resubscribe.
    let mut empty_rounds = 0u8;
    // Arm wedge detection only after a peer heartbeat has been seen: a
    // solo node legitimately receives nothing (own heartbeats are
    // filtered), and resubscribing every other interval would churn.
    let mut saw_peer_heartbeat = false;
    loop {
        // Drain heartbeats for one interval.
        let deadline = Instant::now() + Duration::from_secs_f64(cfg.interval);
        let mut got_msg = false;
        loop {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            match rx.recv_timeout(deadline - now) {
                Ok(line) => {
                    got_msg = true;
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
                    if peer == cfg.peer {
                        continue;
                    }
                    saw_peer_heartbeat = true;
                    samples.insert(peer.to_string(), (ts, Instant::now()));
                }
                Err(mpsc::RecvTimeoutError::Timeout) => break,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    // Subscription died; restart it.
                    let _ = sub.kill();
                    let (new_sub, new_rx) =
                        spawn_subscription(cfg.api, cfg.control_topic.as_str());
                    sub = new_sub;
                    rx = new_rx;
                    eprintln!("{}: pubsub subscription restarted", cfg.name);
                    break;
                }
            }
        }
        if got_msg {
            empty_rounds = 0;
        } else if saw_peer_heartbeat {
            empty_rounds += 1;
            if empty_rounds >= 2 {
                eprintln!(
                    "{}: heartbeat stream silent for {} intervals; \
                     resubscribing",
                    cfg.name, empty_rounds,
                );
                let _ = sub.kill();
                let (new_sub, new_rx) =
                    spawn_subscription(cfg.api, cfg.control_topic.as_str());
                sub = new_sub;
                rx = new_rx;
                empty_rounds = 0;
            }
        }

        // Turn fresh samples into estimates. A heartbeat advertised ts at
        // receipt; by now it refers to ts + age. Accuracy: base bound plus
        // the sample's age (its value grows less certain as it stales).
        let now = system_unix();
        samples
            .retain(|_, (_, at)| at.elapsed().as_secs_f64() <= cfg.sample_ttl);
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
        if let Err(e) = std::fs::write(&cfg.clock_file, &state) {
            eprintln!("{}: could not write clock file: {e}", cfg.name);
        }

        if let Some(reason) = clock.pending_alert.take() {
            let alert = format!(
                "{{\"type\":\"clock-alert\",\"pool\":\"{}\",\"peer\":\"{}\",\"reason\":\"{reason}\",\"ts\":{}}}",
                cfg.name, cfg.peer, now as u64
            );
            publish(cfg.api, cfg.control_topic.as_str(), &alert);
            eprintln!("{}: clock alert gossiped: {reason}", cfg.name);
        }

        round += 1;
        if round == 1
            || round % 12 == 0
            || matches!(clock.status, ClockStatus::Unreliable(_))
        {
            println!(
                "{}: round {round}: {status} offset={}ms slew={:.6} samples={}",
                cfg.name,
                clock.offset_ms(),
                clock.slew_rate(),
                estimates.len()
            );
        }
    }
}
