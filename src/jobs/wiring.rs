//! Audit trail wiring (P4 slice 3b): watches the verified split and
//! turns each new one into the full artifact set — gossiping the legs
//! and anchor on the control topic and appending the canonical record
//! to `<ipfs_home>/payout-audit.jsonl`. The per-window work is
//! `super::trail::run_audit_once` (pure, tested); this module is the
//! thin, environment-coupled watcher around it.
//!
//! Determinism notes (the cross-machine contract):
//! * `window` is the newest attestation window across the pools'
//!   `.scores` files — both coordinators read the same attestations.
//! * amounts are `weight * PAYOUT_SUBSIDY_SATS` rounded — the audit
//!   basis, not the pool server's fee-inclusive coinbase.
//! * `tip` is whatever the chain node answers; if a block lands
//!   between two coordinators' polls, their records differ for that
//!   window — steady-state tips agree, which is when the trail is
//!   meaningful.

use std::path::{Path, PathBuf};
use std::time::Duration;

use super::trail::{leg_json, run_audit_once, AuditInput};
use super::MAX_OP_RETURN_PAYLOAD;

/// The audit-basis subsidy: weights from the split file scale to this.
/// The pool server's real coinbase adds fees; the trail commits to the
/// deterministic part both coordinators can recompute.
pub const PAYOUT_SUBSIDY_SATS: u64 = 5_000_000_000;

/// The provisional pool-input locking script every coordinator shares;
/// part of the sighash, so it must never vary run to run.
fn prevout_script() -> bitcoin::script::ScriptBuf {
    use bitcoin::script::{Builder, PushBytes};
    let tag: &PushBytes = b"gnostr-pool payout".as_slice().try_into().expect("tag");
    Builder::new().push_int(1).push_slice(tag).into_script()
}

pub struct TrailConfig {
    pub home: PathBuf,
    /// kubo API port of a pool node — the gossip publish path.
    pub api: u16,
    pub control_topic: String,
    pub chain: String,
}

/// Spawn the watcher thread. Runs for the process lifetime.
pub fn start(cfg: TrailConfig) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let jsonl = cfg.home.join("payout-audit.jsonl");
        loop {
            std::thread::sleep(Duration::from_secs(10));
            let Some(run) = collect_run(&cfg) else {
                continue;
            };
            // De-dupe: the JSONL's last commitment decides. Same
            // commitment -> same window+state already recorded.
            if last_commitment(&jsonl).as_deref() == Some(run.commitment_hex.as_str())
            {
                continue;
            }
            for leg in &run.output.set.legs {
                crate::pubsub::publish(
                    cfg.api,
                    &cfg.control_topic,
                    &leg_json(leg),
                );
            }
            crate::pubsub::publish(
                cfg.api,
                &cfg.control_topic,
                &run.output.record,
            );
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&jsonl)
            {
                use std::io::Write;
                let _ = f.write_all(run.output.record.as_bytes());
                let _ = f.write_all(b"\n");
                println!(
                    "audit trail: window {} anchored (commitment {})",
                    run.output.anchor.window, run.commitment_hex,
                );
            }
        }
    })
}

struct CollectedRun {
    output: super::trail::AuditOutput,
    commitment_hex: String,
}

/// Gather one auditable run from the current files; None when the
/// state is incomplete (no split yet, no scores, no tip).
fn collect_run(cfg: &TrailConfig) -> Option<CollectedRun> {
    let split_text = std::fs::read_to_string(
        crate::chain::coinbase_outputs_path(&cfg.home),
    )
    .ok()?;
    let split: serde_json::Value = serde_json::from_str(&split_text).ok()?;
    let accounts = split_accounts(&split)?;

    let (scores_material, window) = canonical_scores(&cfg.home)?;
    let tip = crate::chain::btc(&["getbestblockhash"])?;
    let tip = tip.trim().to_string();
    if tip.len() != 64 {
        return None;
    }

    let input = AuditInput {
        chain: cfg.chain.clone(),
        window,
        tip,
        accounts,
        scores_material,
    };
    let key_for = |miner: &str| {
        super::crypto::JobKey::from_seed(&format!("{miner}:w{window}"))
    };
    let output = run_audit_once(&input, &key_for, prevout_script()).ok()?;
    let commitment_hex: String = output
        .commitment
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    Some(CollectedRun {
        output,
        commitment_hex,
    })
}

/// Split file (`coinbase_outputs.json`) -> (miner, address, sats).
/// Weights scale to PAYOUT_SUBSIDY_SATS, rounded — the audit basis.
fn split_accounts(
    split: &serde_json::Value,
) -> Option<Vec<(String, String, u64)>> {
    let mut out = Vec::new();
    for entry in split["outputs"].as_array()? {
        let miner = entry["miner"].as_str()?.to_string();
        let address = entry["address"].as_str()?.to_string();
        let weight = entry["weight"].as_f64()?;
        out.push((
            miner,
            address,
            (weight * PAYOUT_SUBSIDY_SATS as f64).round() as u64,
        ));
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

/// Canonical scores material + the newest window across the pools'
/// `.scores` files. Material = file contents concatenated in sorted
/// filename order (deterministic); window = max attestation window.
fn canonical_scores(home: &Path) -> Option<(String, u64)> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(home)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .map(|n| {
                    n.starts_with("pool-") && n.ends_with(".scores")
                })
                .unwrap_or(false)
        })
        .collect();
    if files.is_empty() {
        return None;
    }
    files.sort();
    let mut material = String::new();
    let mut window = 0u64;
    for f in &files {
        let text = std::fs::read_to_string(f).ok()?;
        let v: serde_json::Value = serde_json::from_str(&text).ok()?;
        if let Some(map) = v.as_object() {
            for entry in map.values() {
                if let Some(w) = entry["window"].as_f64() {
                    window = window.max(w as u64);
                }
            }
        }
        material.push_str(&text);
        material.push('\n');
    }
    if window == 0 {
        None
    } else {
        Some((material, window))
    }
}

/// The commitment recorded in the JSONL's last line, if parseable.
fn last_commitment(jsonl: &Path) -> Option<String> {
    let text = std::fs::read_to_string(jsonl).ok()?;
    let last = text.lines().filter(|l| !l.trim().is_empty()).last()?;
    let v: serde_json::Value = serde_json::from_str(last).ok()?;
    // The record does not carry the commitment itself; recompute it
    // from the record's own fields (cheaper than re-running).
    let anchor = super::audit::Anchor {
        window: v["window"].as_u64()?,
        scores_digest: decode32(v["scores_digest"].as_str()?)?,
        split_digest: decode32(v["split_digest"].as_str()?)?,
    };
    let c = super::audit::anchor_commitment(
        &anchor,
        v["chain"].as_str()?,
        v["tip"].as_str()?,
    );
    Some(c.iter().map(|b| format!("{b:02x}")).collect())
}

fn decode32(hex: &str) -> Option<[u8; 32]> {
    if hex.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, chunk) in hex.as_bytes().chunks(2).enumerate() {
        let s = std::str::from_utf8(chunk).ok()?;
        out[i] = u8::from_str_radix(s, 16).ok()?;
    }
    Some(out)
}

// The 80-byte gate is part of the anchor path; reference it so a
// future envelope change recompiles this module.
const _: usize = MAX_OP_RETURN_PAYLOAD;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_accounts_scales_weights_to_the_subsidy() {
        let split = serde_json::json!({
            "outputs": [
                {"miner": "miner-1", "address": "tb1q…", "weight": 0.6},
                {"miner": "miner-2", "address": "bcrt1q…", "weight": 0.4},
            ]
        });
        let accounts = split_accounts(&split).unwrap();
        assert_eq!(accounts.len(), 2);
        let total: u64 = accounts.iter().map(|(_, _, s)| s).sum();
        assert!(
            (total as i64 - PAYOUT_SUBSIDY_SATS as i64).abs() <= 2,
            "rounding drift stays within a satoshi per leg, got {total}"
        );
    }

    #[test]
    fn split_accounts_rejects_empty_and_shapeless() {
        assert!(split_accounts(&serde_json::json!({"outputs": []})).is_none());
        assert!(
            split_accounts(&serde_json::json!({"outputs": [{"miner": 1}]}))
                .is_none()
        );
    }

    #[test]
    fn decode32_roundtrips() {
        let hex = "ab".repeat(32);
        let d = decode32(&hex).unwrap();
        assert_eq!(d[0], 0xab);
        assert_eq!(d[31], 0xab);
        assert!(decode32("abcd").is_none());
        assert!(decode32(&"zz".repeat(32)).is_none());
    }
}
