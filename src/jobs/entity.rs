//! Autonomous per-entity audit records (E3 of the encrypted-audit
//! series): each miner — or SV2 sub-pool cohort — is its own auditor.
//! The entity's legs are canonically serialized, hashed, and the sorted
//! per-entity hashes are rooted into the window commitment, so the
//! aggregation references hashes WITHOUT reading anyone's payloads.
//! The plaintext record is sealed to the entity's own pubkey for
//! owner-only delivery (E1's envelope): the pool transports ciphertext;
//! only the entity reads its complete proof.
//!
//! Determinism is the consensus contract: `group_legs`, `record_json`,
//! `record_digest`, and `entities_root` are pure functions of the legs,
//! so both orchestrators root identical hashes for the same window. The
//! sealed envelope is NOT part of the root (ephemeral keys are random
//! per seal) — it rides alongside as private transport.
//!
//! Grouping: today one entity = one miner (the legs carry no SV2 channel
//! id). `group_legs` takes the grouping as a parameter so a cohort view
//! — all miners sharing a `group_channel_id` — is a caller-side change,
//! not a format change, once channel ids reach the legs.

use secp256k1::PublicKey;

use super::crypto::sha256;
use super::payout::PayoutLeg;
use super::sealed::{open, seal, SealedEnvelope};
use super::trail::leg_json;

/// One entity's self-audit record for one window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntityRecord {
    /// Miner id, or SV2 cohort id once grouping moves to channels.
    pub entity: String,
    pub window: u64,
    /// The entity's own legs, canonically ordered (address, then sats).
    pub legs: Vec<PayoutLeg>,
}

/// Group payout legs into per-entity records. `group_for` picks the
/// entity id per leg (miner name today; SV2 cohort id tomorrow).
/// Records sort by entity; legs within a record sort by (address,
/// amount_sats) — canonical, so the root is stable for any input order.
pub fn group_legs(
    legs: &[PayoutLeg],
    window: u64,
    group_for: &dyn Fn(&PayoutLeg) -> String,
) -> Vec<EntityRecord> {
    let mut records: Vec<EntityRecord> = Vec::new();
    for leg in legs {
        let entity = group_for(leg);
        match records.iter_mut().find(|r| r.entity == entity) {
            Some(r) => r.legs.push(leg.clone()),
            None => records.push(EntityRecord {
                entity,
                window,
                legs: vec![leg.clone()],
            }),
        }
    }
    for r in &mut records {
        r.legs.sort_by(|a, b| {
            a.address
                .cmp(&b.address)
                .then(a.amount_sats.cmp(&b.amount_sats))
        });
    }
    records.sort_by(|a, b| a.entity.cmp(&b.entity));
    records
}

/// The canonical record JSON — fixed key order, legs in canonical
/// order, one line. The plaintext that gets hashed AND sealed.
pub fn record_json(record: &EntityRecord) -> String {
    let legs: Vec<String> = record.legs.iter().map(leg_json).collect();
    format!(
        "{{\"type\":\"entity-record\",\"entity\":\"{}\",\"window\":{},\"legs\":[{}]}}",
        record.entity,
        record.window,
        legs.join(","),
    )
}

/// The per-entity attestation the aggregation references: SHA-256 over
/// the canonical record JSON. Reveals nothing about amounts or
/// addresses (preimage resistance), yet binds the entity to them.
pub fn record_digest(record: &EntityRecord) -> [u8; 32] {
    sha256(record_json(record).as_bytes())
}

/// The window's entity root: SHA-256 over the sorted
/// `entity:hex-digest` lines — canonical, so both orchestrators agree.
pub fn entities_root(records: &[EntityRecord]) -> [u8; 32] {
    let mut lines: Vec<String> = records
        .iter()
        .map(|r| format!("{}:{}", r.entity, hex(&record_digest(r))))
        .collect();
    lines.sort();
    let mut material = String::new();
    for line in lines {
        material.push_str(&line);
        material.push('\n');
    }
    sha256(material.as_bytes())
}

/// Seal a record to the entity's own pubkey: owner-only delivery of
/// the complete plaintext proof.
pub fn seal_record(
    record: &EntityRecord,
    recipient: &PublicKey,
) -> Result<SealedEnvelope, String> {
    seal(recipient, record.window, record_json(record).as_bytes())
}

/// Open a sealed record and parse the plaintext back into legs. Fails
/// on wrong key, wrong window, tampering, or a malformed plaintext.
pub fn open_record(
    secret: &secp256k1::SecretKey,
    recipient: &PublicKey,
    env: &SealedEnvelope,
) -> Result<EntityRecord, String> {
    let plain = open(secret, recipient, env)?;
    let v: serde_json::Value = serde_json::from_slice(&plain)
        .map_err(|e| format!("record json: {e}"))?;
    if v["type"].as_str() != Some("entity-record") {
        return Err("not an entity-record".into());
    }
    let entity = v["entity"].as_str().unwrap_or_default().to_string();
    let window = v["window"].as_u64().unwrap_or(env.window);
    let mut legs = Vec::new();
    for leg in v["legs"].as_array().cloned().unwrap_or_default() {
        legs.push(PayoutLeg {
            miner: leg["miner"].as_str().unwrap_or_default().to_string(),
            address: leg["address"].as_str().unwrap_or_default().to_string(),
            amount_sats: leg["amount_sats"].as_u64().unwrap_or_default(),
            pubkey: leg["pubkey"].as_str().unwrap_or_default().to_string(),
            sighash_all: leg["sighash_all"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
            sighash_single: leg["sighash_single"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
            // leg_json names this field "signature" — the DER sig over
            // sighash_single.
            signature_single: leg["signature"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
        });
    }
    Ok(EntityRecord {
        entity,
        window,
        legs,
    })
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use secp256k1::{Secp256k1, SecretKey};

    fn keypair() -> (SecretKey, PublicKey) {
        let secp = Secp256k1::new();
        let sk = SecretKey::new(&mut secp256k1::rand::rngs::OsRng);
        (sk, PublicKey::from_secret_key(&secp, &sk))
    }

    fn leg(miner: &str, address: &str, sats: u64) -> PayoutLeg {
        PayoutLeg {
            miner: miner.into(),
            address: address.into(),
            amount_sats: sats,
            pubkey: "ab".repeat(33),
            sighash_all: "cd".repeat(32),
            sighash_single: "ef".repeat(32),
            signature_single: "01".repeat(70),
        }
    }

    fn fixture_legs() -> Vec<PayoutLeg> {
        vec![
            leg("miner-2", "bcrt1qzzz", 80_000),
            leg("miner-1", "tb1qaaa", 120_000),
            leg("miner-1", "tb1qbbb", 30_000),
        ]
    }

    #[test]
    fn grouping_is_canonical_regardless_of_input_order() {
        let by_miner = |l: &PayoutLeg| l.miner.clone();
        let a = group_legs(&fixture_legs(), 7, &by_miner);
        let mut shuffled = fixture_legs();
        shuffled.reverse();
        let b = group_legs(&shuffled, 7, &by_miner);
        assert_eq!(a, b, "same legs, same records, any order");
        assert_eq!(a.len(), 2, "one record per miner entity");
        assert_eq!(a[0].entity, "miner-1");
        assert_eq!(a[0].legs.len(), 2);
        assert!(a[0].legs[0].address < a[0].legs[1].address, "legs sorted");
        assert_eq!(entities_root(&a), entities_root(&b));
    }

    #[test]
    fn cohort_grouping_is_a_parameter_not_a_format_change() {
        // A sub-pool cohort = several miners sharing one channel group;
        // the caller supplies that mapping via `group_for`.
        let cohort = |l: &PayoutLeg| {
            if l.miner.starts_with("miner-") {
                "cohort-A".to_string()
            } else {
                l.miner.clone()
            }
        };
        let records = group_legs(&fixture_legs(), 7, &cohort);
        assert_eq!(records.len(), 1, "every fixture miner is cohort-A");
        assert_eq!(records[0].entity, "cohort-A");
        assert_eq!(records[0].legs.len(), 3);
    }

    #[test]
    fn digest_binds_entity_window_and_legs() {
        let by_miner = |l: &PayoutLeg| l.miner.clone();
        let records = group_legs(&fixture_legs(), 7, &by_miner);
        let d1 = record_digest(&records[0]);
        let mut other_window = records[0].clone();
        other_window.window = 8;
        assert_ne!(d1, record_digest(&other_window), "window is bound");
        let mut other_legs = records[0].clone();
        other_legs.legs[0].amount_sats += 1;
        assert_ne!(d1, record_digest(&other_legs), "amounts are bound");
        // Root changes when the SET of entities changes.
        let mut fewer = records.clone();
        fewer.pop();
        assert_ne!(
            entities_root(&records),
            entities_root(&fewer),
            "dropping an entity changes the root"
        );
    }

    #[test]
    fn sealed_record_opens_only_for_the_owner() {
        let (sk1, pk1) = keypair();
        let (sk2, pk2) = keypair();
        let by_miner = |l: &PayoutLeg| l.miner.clone();
        let records = group_legs(&fixture_legs(), 7, &by_miner);
        let env = seal_record(&records[0], &pk1).unwrap();
        let opened = open_record(&sk1, &pk1, &env).unwrap();
        assert_eq!(opened, records[0], "owner recovers the exact record");
        assert!(open_record(&sk2, &pk2, &env).is_err(), "non-owner fails");
    }

    /// Byzantine replay: a sealed record from an old window must not
    /// open in a later one — the window is GCM-authenticated data, so
    /// replay fails loudly instead of silently accepting stale state.
    #[test]
    fn sealed_record_replay_into_next_window_fails() {
        let (sk1, pk1) = keypair();
        let by_miner = |l: &PayoutLeg| l.miner.clone();
        let records = group_legs(&fixture_legs(), 7, &by_miner);
        let env = seal_record(&records[0], &pk1).unwrap();
        let mut replay = env.clone();
        replay.window = 8;
        assert!(
            open_record(&sk1, &pk1, &replay).is_err(),
            "a window-7 record replayed as window-8 must fail GCM auth"
        );
        // Same for a freshly-sealed record opened under a mutated envelope.
        let mut tampered = env.clone();
        tampered.ciphertext[0] ^= 0x01;
        assert!(open_record(&sk1, &pk1, &tampered).is_err());
    }

    /// Visual proof: per-entity records, their digests, and the window
    /// root — run with `cargo test -- --nocapture`.
    #[test]
    fn entities_visual_proof() {
        let by_miner = |l: &PayoutLeg| l.miner.clone();
        let records = group_legs(&fixture_legs(), 1794952461, &by_miner);
        println!(
            "\n=== entity audit records: window {} ===",
            records[0].window
        );
        for r in &records {
            println!("entity  : {}", r.entity);
            println!("  record : {}", record_json(r));
            println!("  digest : {}", hex(&record_digest(r)));
        }
        println!("entities root: {}", hex(&entities_root(&records)));
        println!(
            "the aggregation references these hashes — never the payloads"
        );
        let (sk, pk) = keypair();
        let env = seal_record(&records[0], &pk).unwrap();
        println!(
            "sealed {}-byte record -> envelope {} bytes (owner-only)",
            record_json(&records[0]).len(),
            33 + 12 + env.ciphertext.len()
        );
        let opened = open_record(&sk, &pk, &env).unwrap();
        println!(
            "owner reopen OK: entity {} ({} legs)",
            opened.entity,
            opened.legs.len()
        );
        assert!(!records.is_empty(), "the fixture groups into records");
        assert_eq!(
            opened.entity, records[0].entity,
            "the sealed record round-trips to its owner"
        );
        let mut reversed = fixture_legs();
        reversed.reverse();
        let regrouped = group_legs(&reversed, 1794952461, &by_miner);
        assert_eq!(
            entities_root(&records),
            entities_root(&regrouped),
            "the root is canonical regardless of input order"
        );
    }
}
