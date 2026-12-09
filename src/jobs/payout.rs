//! Payout leg builder (P4): turns the reward-accounts map into signed,
//! per-miner CoinJoin-style legs. Determinism is the contract — same
//! accounts, same amounts, same window seed, and the same provisional
//! input script produce byte-identical legs on every machine, so both
//! orchestrators compute the same payout set independently and the mesh
//! can cross-check them.
//!
//! Signature reality check: the legs sign the LEGACY sighash over a
//! synthetic skeleton whose inputs are null outpoints — a determinism
//! MAC both orchestrators recompute and cross-check, never a spend
//! authorization (the signatures bind no real outpoint and no real
//! value and could never be broadcast). The chain-side coinjoin
//! (src/chain.rs build_join) signs real BIP143 SIGHASH_SINGLE digests
//! against real P2WPKH prevouts; the two must never be conflated.
//!
//! Slice 1 is builder + tests only; the orchestrator wiring (enqueue on
//! the jobs Pool after the verified split, gossip the legs) lands with
//! the audit anchor.

use bitcoin::address::NetworkUnchecked;
use bitcoin::script::ScriptBuf;
use bitcoin::{Address, Network};

use super::crypto::{payout_output, payout_sighash, JobKey, SighashFlag};

/// One miner's signed payout leg.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PayoutLeg {
    pub miner: String,
    pub address: String,
    pub amount_sats: u64,
    /// Compressed pubkey hex of the leg's signing key.
    pub pubkey: String,
    /// This leg's SIGHASH_ALL digest: commits to the WHOLE output set,
    /// but is computed at this leg's input index (the legacy sighash
    /// embeds the scriptCode at the signing position), so legs of one
    /// set carry DIFFERENT copies. The cross-orchestrator invariant is
    /// per-leg agreement: both machines compute the same digest for
    /// THIS leg.
    pub sighash_all: String,
    /// The leg's own SIGHASH_SINGLE digest (binds output at input_index).
    pub sighash_single: String,
    /// DER signature over `sighash_single` — a determinism MAC over
    /// the consensus-stable skeleton, NOT a spend authorization: the
    /// skeleton's null outpoints mean it binds no real value and
    /// could never be broadcast. (The spendable BIP143 SIGHASH_SINGLE
    /// signatures belong to the chain-side coinjoin — src/chain.rs
    /// build_join.)
    pub signature_single: String,
}

/// The payout set: one input per miner (position i binds output i), one
/// output per miner's reward address. `prevout_script` is the
/// provisional locking script of the pool input being spent — shared
/// and consensus-stable, so the sighash is reproducible everywhere.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PayoutSet {
    pub prevout_script: ScriptBuf,
    pub legs: Vec<PayoutLeg>,
}

/// Build and sign every leg. `accounts` is (miner, address, amount);
/// `key_for` derives each leg's deterministic signing key (the caller
/// binds the seed to pool state, e.g. "miner:window"). Test-network
/// addresses (regtest bcrt1…, signet/testnet tb1…) all parse here —
/// mainnet is deliberately not accepted (demo keys, never real funds).
pub fn build_payout_set(
    accounts: &[(String, String, u64)],
    key_for: &dyn Fn(&str) -> JobKey,
    prevout_script: ScriptBuf,
) -> Result<PayoutSet, String> {
    if accounts.is_empty() {
        return Err("payout set needs at least one account".into());
    }
    if accounts.iter().any(|(_, _, sats)| *sats == 0) {
        return Err("zero-amount payout leg".into());
    }

    let outputs: Vec<bitcoin::TxOut> = accounts
        .iter()
        .map(|(_, addr, sats)| {
            let spk = address_script(addr)?;
            Ok(payout_output(*sats, spk))
        })
        .collect::<Result<_, String>>()?;
    let n = outputs.len();

    let mut legs = Vec::with_capacity(n);
    for (i, (miner, addr, sats)) in accounts.iter().enumerate() {
        let key = key_for(miner);
        let all =
            payout_sighash(i, n, &prevout_script, &outputs, SighashFlag::All);
        let single = payout_sighash(
            i,
            n,
            &prevout_script,
            &outputs,
            SighashFlag::Single,
        );
        let sig = key.sign_der(&single);
        legs.push(PayoutLeg {
            miner: miner.clone(),
            address: addr.clone(),
            amount_sats: *sats,
            pubkey: hex(&key.public_key_compressed()),
            sighash_all: hex(&all),
            sighash_single: hex(&single),
            signature_single: hex(&sig),
        });
    }
    Ok(PayoutSet {
        prevout_script,
        legs,
    })
}

/// Parse a demo (test-network) address to its locking script. Tries
/// every test network — the networks share the tb/bcrt hrps and the
/// demo never pays mainnet.
fn address_script(addr: &str) -> Result<ScriptBuf, String> {
    let parsed: Address<NetworkUnchecked> = addr
        .parse()
        .map_err(|_| format!("not a valid address: {addr}"))?;
    for net in [Network::Regtest, Network::Signet, Network::Testnet] {
        if parsed.is_valid_for_network(net) {
            return Ok(parsed.assume_checked().script_pubkey());
        }
    }
    Err(format!("not a test-network address: {addr}"))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::super::crypto::JobKey;
    use super::*;
    use bitcoin::script::Builder;

    fn script(tag: &str) -> ScriptBuf {
        let bytes: &bitcoin::script::PushBytes =
            tag.as_bytes().try_into().expect("tag fits pushdata");
        Builder::new().push_int(1).push_slice(bytes).into_script()
    }

    fn fixture_accounts() -> Vec<(String, String, u64)> {
        vec![
            (
                "miner-1".into(),
                "tb1qz754rp9kk9vdewx4wm7pstvm0u2rwlgycr8h77".into(),
                120_000,
            ),
            (
                "miner-2".into(),
                "bcrt1qz754rp9kk9vdewx4wm7pstvm0u2rwlgy6276fh".into(),
                80_000,
            ),
        ]
    }

    fn key_for(miner: &str) -> JobKey {
        JobKey::from_seed(&format!("{miner}:window-42"))
    }

    #[test]
    fn payout_set_is_deterministic_across_builds() {
        let accounts = fixture_accounts();
        let spk = script("pool-input");
        let a = build_payout_set(&accounts, &key_for, spk.clone()).unwrap();
        let b = build_payout_set(&accounts, &key_for, spk).unwrap();
        assert_eq!(a, b, "same state must give byte-identical legs");
        assert_eq!(a.legs.len(), 2);
        // Legacy sighash commits to WHICH input signs, so each leg's
        // All digest is its own (input i's copy of the whole-set
        // commitment) — they must differ per leg and agree across
        // builds for the same leg (covered by a == b above).
        assert!(a
            .legs
            .windows(2)
            .all(|w| w[0].sighash_all != w[1].sighash_all));
    }

    #[test]
    fn each_single_sighash_differs_per_leg_and_verifies() {
        let accounts = fixture_accounts();
        let set = build_payout_set(&accounts, &key_for, script("pool-input"))
            .unwrap();
        assert_ne!(set.legs[0].sighash_single, set.legs[1].sighash_single);
        for (i, leg) in set.legs.iter().enumerate() {
            let mut digest = [0u8; 32];
            let bytes: Vec<u8> = (0..32)
                .map(|j| {
                    u8::from_str_radix(
                        &leg.sighash_single[2 * j..2 * j + 2],
                        16,
                    )
                    .unwrap()
                })
                .collect();
            digest.copy_from_slice(&bytes);
            let key = key_for(&leg.miner);
            let der: Vec<u8> = (0..leg.signature_single.len() / 2)
                .map(|j| {
                    u8::from_str_radix(
                        &leg.signature_single[2 * j..2 * j + 2],
                        16,
                    )
                    .unwrap()
                })
                .collect();
            assert!(
                key.verify_der(&digest, &der),
                "leg {i} signature must verify"
            );
        }
    }

    #[test]
    fn rejects_zero_amount_and_mainnet_address() {
        let bad = vec![(
            "miner-1".into(),
            "tb1qz754rp9kk9vdewx4wm7pstvm0u2rwlgycr8h77".into(),
            0,
        )];
        assert!(build_payout_set(&bad, &key_for, script("x")).is_err());

        let mainnet = vec![(
            "miner-1".into(),
            "bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4".into(),
            100_000,
        )];
        assert!(build_payout_set(&mainnet, &key_for, script("x")).is_err());
    }

    fn der_bytes(leg: &PayoutLeg) -> Vec<u8> {
        (0..leg.signature_single.len() / 2)
            .map(|j| {
                u8::from_str_radix(&leg.signature_single[2 * j..2 * j + 2], 16)
                    .unwrap()
            })
            .collect()
    }

    fn digest_bytes(hex: &str) -> [u8; 32] {
        let mut digest = [0u8; 32];
        let bytes: Vec<u8> = (0..32)
            .map(|j| u8::from_str_radix(&hex[2 * j..2 * j + 2], 16).unwrap())
            .collect();
        digest.copy_from_slice(&bytes);
        digest
    }

    /// Byzantine output reorder: a orchestrator that pays the same
    /// miners in a different order produces a DIFFERENT whole-set
    /// sighash, and every carried SIGHASH_SINGLE signature fails
    /// against it — input i binds output i, so reordering breaks the
    /// binding at every position.
    #[test]
    fn byzantine_reorder_breaks_every_leg_signature() {
        let accounts = fixture_accounts();
        let spk = script("pool-input");
        let set = build_payout_set(&accounts, &key_for, spk.clone()).unwrap();
        // The tampered view: outputs in reverse order.
        let tampered: Vec<bitcoin::TxOut> = accounts
            .iter()
            .rev()
            .map(|(_, addr, sats)| {
                super::super::crypto::payout_output(*sats, test_spk(addr))
            })
            .collect();
        for (i, leg) in set.legs.iter().enumerate() {
            let tampered_sighash = super::super::crypto::payout_sighash(
                i,
                tampered.len(),
                &spk,
                &tampered,
                super::super::crypto::SighashFlag::Single,
            );
            let stored = digest_bytes(&leg.sighash_single);
            assert_ne!(
                tampered_sighash, stored,
                "reordering outputs changes leg {i}'s sighash"
            );
            assert!(
                !key_for(&leg.miner)
                    .verify_der(&tampered_sighash, &der_bytes(leg)),
                "leg {i}'s signature must NOT verify against the tampered sighash"
            );
        }
    }

    /// Byzantine amount tamper: SIGHASH_SINGLE binds input i to output
    /// i ONLY — so tampering output i breaks exactly leg i's
    /// signature, and the other leg still verifies. A orchestrator
    /// cannot move value under any single miner's nose.
    #[test]
    fn byzantine_amount_tamper_breaks_only_that_leg() {
        let accounts = fixture_accounts();
        let spk = script("pool-input");
        let set = build_payout_set(&accounts, &key_for, spk.clone()).unwrap();
        for (i, leg) in set.legs.iter().enumerate() {
            let outputs: Vec<bitcoin::TxOut> = accounts
                .iter()
                .enumerate()
                .map(|(j, (_, addr, sats))| {
                    let value = if j == i { sats + 1 } else { *sats };
                    super::super::crypto::payout_output(value, test_spk(addr))
                })
                .collect();
            let tampered_sighash = super::super::crypto::payout_sighash(
                i,
                2,
                &spk,
                &outputs,
                super::super::crypto::SighashFlag::Single,
            );
            assert!(
                !key_for(&leg.miner)
                    .verify_der(&tampered_sighash, &der_bytes(leg)),
                "leg {i}'s signature must NOT verify after its bound amount changed"
            );
            let other = &set.legs[1 - i];
            let other_tampered = super::super::crypto::payout_sighash(
                1 - i,
                2,
                &spk,
                &outputs,
                super::super::crypto::SighashFlag::Single,
            );
            assert!(
                key_for(&other.miner)
                    .verify_der(&other_tampered, &der_bytes(other)),
                "the OTHER leg still verifies — the binding is per-output"
            );
        }
    }

    /// Signature forgery: flipping any byte of a DER signature breaks
    /// verification (and usually DER parsing itself).
    #[test]
    fn byzantine_signature_tamper_fails() {
        let accounts = fixture_accounts();
        let set = build_payout_set(&accounts, &key_for, script("pool-input"))
            .unwrap();
        for leg in &set.legs {
            let digest = digest_bytes(&leg.sighash_single);
            let mut der = der_bytes(leg);
            let mid = der.len() / 2;
            der[mid] ^= 0x01;
            assert!(
                !key_for(&leg.miner).verify_der(&digest, &der),
                "a bit-flipped signature must not verify"
            );
        }
    }

    fn test_spk(addr: &str) -> bitcoin::script::ScriptBuf {
        use bitcoin::address::NetworkUnchecked;
        use bitcoin::{Address, Network};
        let parsed: Address<NetworkUnchecked> = addr.parse().unwrap();
        for net in [Network::Regtest, Network::Signet, Network::Testnet] {
            if parsed.is_valid_for_network(net) {
                return parsed.assume_checked().script_pubkey();
            }
        }
        panic!("not a test-network address: {addr}");
    }

    /// Visual proof: build the fixture set and print every artifact —
    /// run with `cargo test -- --nocapture`.
    #[test]
    fn payout_set_visual_proof() {
        let accounts = fixture_accounts();
        let set = build_payout_set(&accounts, &key_for, script("pool-input"))
            .unwrap();
        println!("\n=== payout set: {} legs ===", set.legs.len());
        for (i, leg) in set.legs.iter().enumerate() {
            println!(
                "leg {i} ({}) : {} sats -> {}",
                leg.miner, leg.amount_sats, leg.address
            );
            println!("  pubkey   : {}", leg.pubkey);
            println!("  All (in {i}) : {}", leg.sighash_all);
            println!("  Single[{i}]  : {}", leg.sighash_single);
            println!("  signature: {}", leg.signature_single);
        }
        println!("both machines must reproduce this set byte-for-byte");
        assert!(!set.legs.is_empty(), "the fixture builds legs");
        let again = build_payout_set(
            &fixture_accounts(),
            &key_for,
            script("pool-input"),
        )
        .unwrap();
        assert_eq!(set.legs.len(), again.legs.len());
        for (a, b) in set.legs.iter().zip(&again.legs) {
            assert_eq!(
                a.signature_single, b.signature_single,
                "leg {} ({}) is reproducible byte-for-byte",
                a.miner, a.address
            );
        }
    }
}
