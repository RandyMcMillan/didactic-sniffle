//! Consensus-split coinbase outputs (docs/DECENTRALIZED_MINING_STRATEGY.md).
//!
//! When `PLEBLOTTERY_COINBASE_OUTPUTS` points at a JSON file of weighted
//! miner addresses — `{"outputs": [{"miner", "address", "weight"}, ...]}`,
//! which the gnostr-pool coordinator writes from the pools' verified
//! `hashrate-score` attestations — every coinbase pays each miner its ratio
//! of `coinbase_tx_value_remaining`. The file is re-read on EVERY call, so
//! a running pool follows new attestations without a restart.
//!
//! Quorum rule: while split mode is configured but no verified weights
//! exist yet (no file, bad file, nobody attested), the pool must NOT mine:
//! `quorum_unverified` is the gate the mining-server handler uses to hold
//! back all jobs, and `split_outputs` returns no outputs in that state as
//! defense in depth — nobody is paid from an unverified quorum. Only when
//! the env var is unset does the pool pay its single configured output
//! address.

use bitcoin::{Address, Amount, Network, ScriptBuf, TxOut};
use std::str::FromStr;

/// Hard cap on split outputs. The template-distribution constraints reserve
/// room for this many worst-case (legacy P2PKH, largest) outputs whenever a
/// split file is configured.
pub const MAX_SPLIT_OUTPUTS: usize = 32;

#[derive(serde::Deserialize)]
struct WeightedOutput {
    #[serde(default)]
    miner: Option<String>,
    address: String,
    weight: f64,
}

#[derive(serde::Deserialize)]
struct SplitFile {
    outputs: Vec<WeightedOutput>,
}

/// True when split mode is configured but no verified weights exist: the
/// mining quorum is unverified, and the pool must not hand out work or pay
/// anyone until pool-attested hash rates exist.
pub fn quorum_unverified(network: Option<Network>) -> bool {
    if std::env::var("PLEBLOTTERY_COINBASE_OUTPUTS").is_err() {
        return false;
    }
    match load_split(network) {
        Some(outputs) => outputs.is_empty(),
        None => true,
    }
}

/// Build the coinbase outputs for a template's
/// `coinbase_tx_value_remaining`: the consensus split when the split file
/// is configured and valid, else one output paying the fallback script the
/// full value. Weights are normalized; the rounding remainder goes to the
/// largest-weight output so the total always equals `value_sats` exactly.
/// While the quorum is unverified this returns NO outputs — the job gates
/// in the mining-server handler make that state unreachable, and no
/// payable coinbase is ever built for an unverified quorum.
pub fn split_outputs(
    value_sats: u64,
    fallback_script: &ScriptBuf,
    network: Option<Network>,
) -> Vec<TxOut> {
    if quorum_unverified(network) {
        return Vec::new();
    }
    let split = load_split(network);
    match split {
        Some(outputs) if !outputs.is_empty() => {
            distribute(value_sats, outputs, fallback_script)
        }
        _ => vec![TxOut {
            value: Amount::from_sat(value_sats),
            script_pubkey: fallback_script.clone(),
        }],
    }
}

/// Parse the split file into (miner, script, weight) triples. Per-entry
/// problems (bad address, wrong network, non-positive weight) skip that
/// entry; file-level problems (no env, unreadable, bad JSON) return None so
/// the caller falls back to the single output.
fn load_split(
    network: Option<Network>,
) -> Option<Vec<(String, ScriptBuf, f64)>> {
    let path = std::env::var("PLEBLOTTERY_COINBASE_OUTPUTS").ok()?;
    let text = std::fs::read_to_string(path).ok()?;
    let parsed: SplitFile = serde_json::from_str(&text).ok()?;
    let mut out = Vec::new();
    for o in parsed.outputs.into_iter().take(MAX_SPLIT_OUTPUTS) {
        if !(o.weight > 0.0) {
            continue;
        }
        let Ok(addr) = Address::from_str(&o.address) else {
            continue;
        };
        // Validate against the pool's network when declared; otherwise take
        // the address as-is (same policy as the config's address parsing).
        let addr = match network {
            Some(n) => match addr.require_network(n) {
                Ok(a) => a,
                Err(_) => continue,
            },
            None => addr.assume_checked(),
        };
        out.push((
            o.miner.unwrap_or_else(|| o.address.clone()),
            addr.script_pubkey(),
            o.weight,
        ));
    }
    Some(out)
}

fn distribute(
    value_sats: u64,
    outputs: Vec<(String, ScriptBuf, f64)>,
    fallback_script: &ScriptBuf,
) -> Vec<TxOut> {
    let total_w: f64 = outputs.iter().map(|(_, _, w)| w).sum();
    if total_w <= 0.0 {
        return vec![TxOut {
            value: Amount::from_sat(value_sats),
            script_pubkey: fallback_script.clone(),
        }];
    }
    let mut sats: Vec<u64> = outputs
        .iter()
        .map(|(_, _, w)| ((value_sats as f64) * w / total_w) as u64)
        .collect();
    // Floor rounding under-assigns; give the remainder to the largest
    // weight so outputs always sum to the template's coinbase value.
    let assigned: u64 = sats.iter().sum();
    let remainder = value_sats.saturating_sub(assigned);
    let mut top = 0;
    for i in 1..outputs.len() {
        if outputs[i].2 > outputs[top].2 {
            top = i;
        }
    }
    sats[top] += remainder;
    outputs
        .into_iter()
        .zip(sats)
        .map(|((_, script, _), v)| TxOut {
            value: Amount::from_sat(v),
            script_pubkey: script,
        })
        .collect()
}
