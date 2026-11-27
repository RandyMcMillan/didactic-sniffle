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
    parse_split(&text, network)
}

/// Pure parse of the split file's JSON text: per-entry problems (bad
/// address, wrong network, non-positive weight) skip that entry; text-level
/// problems (bad JSON) return None so the caller falls back to the single
/// output. Split from `load_split` so the parsing policy is unit-testable
/// without touching the process-global env var or the filesystem.
fn parse_split(
    text: &str,
    network: Option<Network>,
) -> Option<Vec<(String, ScriptBuf, f64)>> {
    let parsed: SplitFile = serde_json::from_str(text).ok()?;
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

/// `pub(crate)` for `coinbase_spec`'s model-parity tests, which drive
/// the production algorithm and the verified integer model with the
/// same inputs.
pub(crate) fn distribute(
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
    // Drop zero-value outputs: a 0-sat TxOut is consensus-invalid dust. With
    // realistic coinbase values the floors always leave every miner ≥1 sat,
    // but a tiny value spread over many miners must not emit an
    // unbroadcastable coinbase. The remainder-to-largest rule above already
    // guarantees `top` is positive whenever value > 0, so filtering can only
    // remove outputs whose entire weight floored to zero — the sum is
    // unaffected.
    outputs
        .into_iter()
        .zip(sats)
        .filter(|(_, v)| *v > 0)
        .map(|((_, script, _), v)| TxOut {
            value: Amount::from_sat(v),
            script_pubkey: script,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    // Addresses are DERIVED from fixed keys, not copied as literals: a bad
    // transcription in a test fixture would silently weaken the very
    // network-validation path under test. Three distinct regtest addresses
    // plus one mainnet address for the cross-network rejection case.
    fn addr(seed: u8, network: Network) -> Address {
        use bitcoin::key::CompressedPublicKey;
        use bitcoin::secp256k1::{PublicKey, Secp256k1, SecretKey};
        let secp = Secp256k1::new();
        let sk = SecretKey::from_slice(&[seed; 32]).expect("valid key");
        let pk = PublicKey::from_secret_key(&secp, &sk);
        Address::p2wpkh(&CompressedPublicKey(pk), network)
    }

    fn regtest(seed: u8) -> Address {
        addr(seed, Network::Regtest)
    }

    fn mainnet(seed: u8) -> Address {
        addr(seed, Network::Bitcoin)
    }

    fn script(a: &Address) -> ScriptBuf {
        a.script_pubkey()
    }

    fn triples(entries: &[(Address, f64)]) -> Vec<(String, ScriptBuf, f64)> {
        entries
            .iter()
            .map(|(a, w)| (a.to_string(), script(a), *w))
            .collect()
    }

    #[test]
    fn distribute_sums_exactly_to_value() {
        // The invariant that matters for real coinbases: outputs must sum
        // to coinbase_tx_value_remaining to the satoshi, for adversarial
        // weights and values (rounding, odd splits, single output).
        let (a, b, c) = (regtest(1), regtest(2), regtest(3));
        let cases: Vec<(u64, Vec<(Address, f64)>)> = vec![
            (50_000_000_000, vec![(a.clone(), 0.5), (b.clone(), 0.5)]),
            (
                50_000_000_000,
                vec![(a.clone(), 1.0), (b.clone(), 2.0), (c.clone(), 3.0)],
            ),
            (1, vec![(a.clone(), 0.5), (b.clone(), 0.5)]),
            (
                3,
                vec![(a.clone(), 1.0), (b.clone(), 1.0), (c.clone(), 1.0)],
            ),
            (
                777,
                vec![(a.clone(), 0.1), (b.clone(), 0.2), (c.clone(), 0.7)],
            ),
            (100_000, vec![(a.clone(), 1.0)]),
            (
                50_000_000_000,
                vec![
                    (a.clone(), 0.333),
                    (b.clone(), 0.333),
                    (c.clone(), 0.334),
                ],
            ),
        ];
        for (value, entries) in cases {
            let outs = distribute(value, triples(&entries), &script(&a));
            let sum: u64 = outs.iter().map(|o| o.value.to_sat()).sum();
            assert_eq!(sum, value, "outputs must sum exactly (value {value})");
            assert!(
                outs.iter().all(|o| o.value.to_sat() > 0),
                "no zero-value dust output (value {value})"
            );
        }
    }

    #[test]
    fn distribute_remainder_goes_to_largest_weight() {
        let (a, b) = (regtest(1), regtest(2));
        let outs = distribute(
            100,
            triples(&[(a.clone(), 1.0), (b.clone(), 3.0)]),
            &script(&a),
        );
        // 25 + 75 exact; force rounding with a value that floors unevenly.
        assert_eq!(outs[0].value.to_sat(), 25);
        assert_eq!(outs[1].value.to_sat(), 75);
        let outs = distribute(
            101,
            triples(&[(a.clone(), 1.0), (b.clone(), 3.0)]),
            &script(&a),
        );
        // floors: 25 + 75 = 100, remainder 1 -> largest weight (b).
        assert_eq!(outs[0].value.to_sat(), 25);
        assert_eq!(outs[1].value.to_sat(), 76);
    }

    #[test]
    fn distribute_zero_total_weight_falls_back() {
        let (a, b) = (regtest(1), regtest(2));
        let outs = distribute(500, triples(&[(a.clone(), 0.0)]), &script(&b));
        assert_eq!(outs.len(), 1);
        assert_eq!(outs[0].value.to_sat(), 500);
        assert_eq!(outs[0].script_pubkey, script(&b));
    }

    #[test]
    fn parse_split_skips_bad_entries_keeps_good() {
        let (a, b) = (regtest(1), regtest(2));
        let text = serde_json::json!({
            "outputs": [
                {"miner": "miner-1", "address": a.to_string(), "weight": 0.5},
                {"miner": "miner-2", "address": "not-an-address", "weight": 0.5},
                {"miner": "miner-3", "address": b.to_string(), "weight": -1.0},
                {"miner": "miner-4", "address": b.to_string(), "weight": 0.0},
                {"miner": "miner-5", "address": b.to_string(), "weight": 0.5},
            ]
        })
        .to_string();
        let out = parse_split(&text, Some(Network::Regtest)).unwrap();
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].0, "miner-1");
        assert_eq!(out[1].0, "miner-5");
    }

    #[test]
    fn parse_split_rejects_wrong_network() {
        // A mainnet address must not be paid from a regtest pool — same
        // policy as the config's payout address parsing.
        let bad = mainnet(1);
        let text = serde_json::json!({
            "outputs": [
                {"miner": "m", "address": bad.to_string(), "weight": 1.0},
            ]
        })
        .to_string();
        assert!(parse_split(&text, Some(Network::Regtest))
            .unwrap()
            .is_empty());
        // With no network declared the address is taken as-is.
        assert_eq!(parse_split(&text, None).unwrap().len(), 1);
    }

    #[test]
    fn parse_split_bad_json_is_none() {
        assert!(parse_split("{ not json", None).is_none());
        assert!(parse_split("{\"outputs\": 42}", None).is_none());
        // Empty outputs is a valid file with no payable entries — the
        // quorum-unverified gate keys off exactly this distinction.
        assert!(parse_split("{\"outputs\": []}", None).unwrap().is_empty());
    }

    #[test]
    fn parse_split_caps_output_count() {
        let a = regtest(1);
        let outputs: Vec<_> = (0..MAX_SPLIT_OUTPUTS + 5)
            .map(|i| {
                serde_json::json!({
                    "miner": format!("miner-{i}"),
                    "address": a.to_string(),
                    "weight": 1.0,
                })
            })
            .collect();
        let text = serde_json::json!({ "outputs": outputs }).to_string();
        assert_eq!(
            parse_split(&text, Some(Network::Regtest)).unwrap().len(),
            MAX_SPLIT_OUTPUTS
        );
    }

    #[test]
    fn parse_split_miner_defaults_to_address() {
        let a = regtest(1);
        let text = serde_json::json!({
            "outputs": [{"address": a.to_string(), "weight": 1.0}]
        })
        .to_string();
        let out = parse_split(&text, Some(Network::Regtest)).unwrap();
        assert_eq!(out[0].0, a.to_string());
    }
}
