//! Audit trail driver (P4 slice 3a): one pure function that turns a
//! verified split into the full artifact set — the signed payout legs,
//! the OP_RETURN anchor, the JSONL record, and the cross-machine
//! commitment. The orchestrator wiring (watching the reward files,
//! gossiping the artifacts, appending the trail) is slice 3b; keeping
//! the driver pure means both orchestrators provably agree on every
//! byte for the same window.

use bitcoin::script::ScriptBuf;

use super::audit::{anchor_commitment, anchor_record, Anchor};
use super::crypto::{sha256, JobKey};
use super::entity::{entities_root, group_legs, EntityRecord};
use super::payout::{build_payout_set, PayoutLeg, PayoutSet};

/// Everything the caller knows about one verified window.
pub struct AuditInput {
    /// Bitcoin network (as `ChainNet::as_str`) — part of every digest.
    pub chain: String,
    /// The window this split covers: the caller picks the epoch (e.g.
    /// the consensus-window start or the block height bucket); both
    /// orchestrators must pick the same way.
    pub window: u64,
    /// Block tip hash (64 hex) the split was computed against.
    pub tip: String,
    /// The verified split: (miner, address, sats) per payee.
    pub accounts: Vec<(String, String, u64)>,
    /// Canonical material the attested scores commit to — the caller
    /// serializes its pools' scores files in a fixed order; we only
    /// digest it.
    pub scores_material: String,
}

/// The full artifact set for one window.
pub struct AuditOutput {
    pub set: PayoutSet,
    /// Per-entity self-audit records (E3): one per miner, legs grouped
    /// and canonically ordered. The commitment carries their root.
    pub entities: Vec<EntityRecord>,
    pub anchor: Anchor,
    pub record: String,
    pub commitment: [u8; 32],
}

/// Build every artifact for one verified split. Deterministic: same
/// input -> same bytes, on both machines. Entities group by miner name;
/// a caller wanting SV2 cohort grouping re-groups the returned legs
/// itself (entity::group_legs takes the grouping as a parameter).
pub fn run_audit_once(
    input: &AuditInput,
    key_for: &dyn Fn(&str) -> JobKey,
    prevout_script: ScriptBuf,
) -> Result<AuditOutput, String> {
    if input.accounts.is_empty() {
        return Err("audit input has no accounts".into());
    }
    // Canonicalize the account order: callers may collect payees in
    // map-iteration order, which is not stable across processes.
    let mut accounts = input.accounts.clone();
    accounts.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));

    let set = build_payout_set(&accounts, key_for, prevout_script)?;
    let entities =
        group_legs(&set.legs, input.window, &|leg| leg.miner.clone());
    let anchor = Anchor {
        window: input.window,
        scores_digest: sha256(input.scores_material.as_bytes()),
        split_digest: canonical_split_digest(&accounts),
        entities_digest: entities_root(&entities),
    };
    Ok(AuditOutput {
        record: anchor_record(&anchor, &input.chain, &input.tip),
        commitment: anchor_commitment(&anchor, &input.chain, &input.tip),
        set,
        entities,
        anchor,
    })
}

/// The digest the split commits to: SHA-256 over the canonically
/// ordered accounts, one `miner:address:sats` line each.
fn canonical_split_digest(accounts: &[(String, String, u64)]) -> [u8; 32] {
    let mut material = String::new();
    for (miner, addr, sats) in accounts {
        material.push_str(miner);
        material.push(':');
        material.push_str(addr);
        material.push(':');
        material.push_str(&sats.to_string());
        material.push('\n');
    }
    sha256(material.as_bytes())
}

/// One leg as gossip JSON (fixed key order — the same bytes every time).
/// `sighash_all` is included: each leg carries its own input-indexed
/// copy of the whole-set commitment (legs of one set differ; both
/// orchestrators must agree per leg), and entity records round-trip
/// through this form (entity::open_record parses it back).
pub fn leg_json(leg: &PayoutLeg) -> String {
    format!(
        "{{\"type\":\"payout\",\"miner\":\"{}\",\"address\":\"{}\",\
         \"amount_sats\":{},\"pubkey\":\"{}\",\"sighash_all\":\"{}\",\
         \"sighash_single\":\"{}\",\"signature\":\"{}\"}}",
        leg.miner,
        leg.address,
        leg.amount_sats,
        leg.pubkey,
        leg.sighash_all,
        leg.sighash_single,
        leg.signature_single,
    )
}

#[cfg(test)]
mod tests {
    use bitcoin::script::Builder;

    use super::*;

    fn fixture() -> AuditInput {
        AuditInput {
            chain: "signet".into(),
            window: 7,
            tip: "ab".repeat(32),
            accounts: vec![
                (
                    "miner-2".into(),
                    "bcrt1qz754rp9kk9vdewx4wm7pstvm0u2rwlgy6276fh".into(),
                    60_000,
                ),
                (
                    "miner-1".into(),
                    "tb1qz754rp9kk9vdewx4wm7pstvm0u2rwlgycr8h77".into(),
                    140_000,
                ),
            ],
            scores_material: "pool-1:12\npool-2:9\n".into(),
        }
    }

    fn key_for(miner: &str) -> JobKey {
        JobKey::from_seed(&format!("{miner}:w7"))
    }

    fn script(tag: &str) -> ScriptBuf {
        let bytes: &bitcoin::script::PushBytes =
            tag.as_bytes().try_into().expect("tag fits");
        Builder::new().push_int(1).push_slice(bytes).into_script()
    }

    #[test]
    fn audit_output_is_deterministic_across_runs() {
        let a =
            run_audit_once(&fixture(), &key_for, script("pool-input")).unwrap();
        let b =
            run_audit_once(&fixture(), &key_for, script("pool-input")).unwrap();
        assert_eq!(a.record, b.record);
        assert_eq!(a.commitment, b.commitment);
        assert_eq!(a.set, b.set);
        assert_eq!(
            a.entities, b.entities,
            "per-entity records are deterministic"
        );
    }

    #[test]
    fn account_collection_order_does_not_change_the_split() {
        let mut shuffled = fixture();
        shuffled.accounts.reverse();
        let a =
            run_audit_once(&fixture(), &key_for, script("pool-input")).unwrap();
        let b =
            run_audit_once(&shuffled, &key_for, script("pool-input")).unwrap();
        assert_eq!(a.commitment, b.commitment, "sorted canonicalization");
        assert_eq!(a.record, b.record);
    }

    #[test]
    fn tip_and_chain_are_committed() {
        let base =
            run_audit_once(&fixture(), &key_for, script("pool-input")).unwrap();
        let mut other_tip = fixture();
        other_tip.tip = "cd".repeat(32);
        let o =
            run_audit_once(&other_tip, &key_for, script("pool-input")).unwrap();
        assert_ne!(base.commitment, o.commitment);

        let mut other_chain = fixture();
        other_chain.chain = "testnet5".into();
        let o = run_audit_once(&other_chain, &key_for, script("pool-input"))
            .unwrap();
        assert_ne!(base.commitment, o.commitment);
    }

    #[test]
    fn leg_json_is_fixed_key_order() {
        let out =
            run_audit_once(&fixture(), &key_for, script("pool-input")).unwrap();
        let j = leg_json(&out.set.legs[0]);
        assert!(j.starts_with("{\"type\":\"payout\",\"miner\":\""), "{j}");
        assert!(j.contains("\"amount_sats\":"));
    }

    /// Visual proof: the whole artifact set for a fixture window.
    #[test]
    fn audit_trail_visual_proof() {
        let out =
            run_audit_once(&fixture(), &key_for, script("pool-input")).unwrap();
        println!(
            "\n=== audit trail: window {} ({}) ===",
            out.anchor.window,
            fixture().chain
        );
        println!("legs: {}", out.set.legs.len());
        for leg in &out.set.legs {
            println!(
                "  {} : {} sats -> {}",
                leg.miner, leg.amount_sats, leg.address
            );
            println!("    single sighash: {}", leg.sighash_single);
            println!("    signature     : {}", leg.signature_single);
        }
        println!("record     : {}", out.record);
        println!(
            "commitment : {}",
            out.commitment
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        );
        for leg in &out.set.legs {
            println!("gossip     : {}", leg_json(leg));
        }
        assert!(!out.set.legs.is_empty(), "the fixture audits into legs");
        let again =
            run_audit_once(&fixture(), &key_for, script("pool-input")).unwrap();
        assert_eq!(
            out.commitment, again.commitment,
            "the whole trail is deterministic — any machine reproduces \
             the commitment"
        );
        assert_eq!(out.record, again.record);
    }
}
