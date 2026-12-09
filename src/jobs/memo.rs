//! Per-address sealed memos in the coinjoin anchor (docs/COINJOIN.md).
//!
//! The memo section is the anchor output's OP_RETURN data — at index
//! n, past every leg, so OUTSIDE every SIGHASH_SINGLE signature: the
//! memo bytes can change without invalidating a single leg signature
//! (GnostrCoinjoin `zero_tail_irrelevant`).
//!
//! Payload layout:
//!
//! ```text
//! [tip hash 32][flags 1]
//!   flags & FLAG_NONCE:     [nonce 8 LE] — the block assembler's
//!                           grind field (zero_tail_irrelevant: no
//!                           signature covers it, so incrementing it
//!                           re-roots the merkle tree without
//!                           invalidating a single leg)
//!   flags & FLAG_PLAINTEXT: [len 1][plaintext bytes]
//!   flags & FLAG_SEALED:    [count 1] then per entry:
//!       [key-id 20][ephemeral 33][iv 12][len 2 BE][ciphertext+tag]
//! ```
//!
//! The FLAG_PLAINTEXT slot carries the scenario-1 miner memo exactly
//! as it rides today (designer: plaintext stays, for now).
//!
//! Determinism: entries are sorted by key-id and every envelope is a
//! `jobs::sealed::seal_deterministic` over (pool memo key, tip,
//! window, recipient, plaintext), so every orchestrator rebuilds the
//! identical payload — the mesh replays ONE economy, not N.
//!
//! Confidentiality: an entry opens with the recipient's secret key
//! alone (`jobs::sealed::open_memo`); the pool memo key never
//! decrypts. With the DEMO pool memo key (public — same status as
//! the `pleb` RPC credentials) low-entropy memos are
//! dictionary-attackable; demo networks only.

use bitcoin::hashes::{ripemd160, Hash};
use secp256k1::PublicKey;

use super::sealed::{open_memo, seal_deterministic, SealedEnvelope};

pub const FLAG_PLAINTEXT: u8 = 1;
pub const FLAG_SEALED: u8 = 2;
pub const FLAG_NONCE: u8 = 4;

/// The documented non-secret demo pool memo key — same status as the
/// `pleb`/`pleb` RPC credentials. Deployments inject a secret key;
/// this constant exists so the demo is reproducible everywhere.
/// DEMO SCAFFOLDING (docs/DEMO_VS_REAL.md): with a public key,
/// low-entropy memos are dictionary-attackable — fine on demo
/// networks, never acceptable in the real flow.
pub fn demo_pool_memo_key() -> [u8; 32] {
    super::crypto::sha256(
        b"gnostr-pool demo pool memo key v1 -- NOT A SECRET (demo \
          networks only; same status as the pleb RPC credentials)",
    )
}

/// The 20-byte entry key-id: hash160 of the recipient's compressed
/// pubkey, so an entity spots its entries without trial decryption.
pub fn key_id(pk: &PublicKey) -> [u8; 20] {
    let sha = super::crypto::sha256(&pk.serialize());
    ripemd160::Hash::hash(&sha).to_byte_array()
}

/// One parsed sealed entry: a self-contained deterministic envelope
/// plus its key-id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SealedMemoEntry {
    pub key_id: [u8; 20],
    pub ephemeral_pubkey: [u8; 33],
    pub iv: [u8; 12],
    pub ciphertext: Vec<u8>,
}

/// A parsed memo section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoSection {
    pub tip: [u8; 32],
    /// The block assembler's grind field, when present: incrementing
    /// it re-roots the merkle tree without touching a leg signature
    /// (GnostrCoinjoin.zero_tail_irrelevant).
    pub nonce: Option<u64>,
    pub plaintext_memo: Option<Vec<u8>>,
    pub entries: Vec<SealedMemoEntry>,
}

/// Build the payload. `memos` pairs each recipient pubkey with its
/// plaintext; entries are canonically sorted by key-id so every
/// orchestrator emits identical bytes regardless of party order.
/// `nonce` reserves the assembler's grind field (the pool writes 0;
/// a delegated miner increments it).
pub fn build_section(
    pool_memo_key: &[u8; 32],
    tip: &[u8; 32],
    window: u64,
    nonce: Option<u64>,
    plaintext_memo: Option<&[u8]>,
    memos: &[(PublicKey, Vec<u8>)],
) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    out.extend_from_slice(tip);
    let mut flags = 0u8;
    if nonce.is_some() {
        flags |= FLAG_NONCE;
    }
    if plaintext_memo.is_some() {
        flags |= FLAG_PLAINTEXT;
    }
    if !memos.is_empty() {
        flags |= FLAG_SEALED;
    }
    out.push(flags);
    if let Some(n) = nonce {
        out.extend_from_slice(&n.to_le_bytes());
    }
    if let Some(pt) = plaintext_memo {
        if pt.len() > u8::MAX as usize {
            return Err("plaintext memo over 255 bytes".into());
        }
        out.push(pt.len() as u8);
        out.extend_from_slice(pt);
    }
    if !memos.is_empty() {
        let mut sealed: Vec<([u8; 20], SealedEnvelope)> = Vec::new();
        for (pk, pt) in memos {
            let env = seal_deterministic(pool_memo_key, pk, window, tip, pt)?;
            sealed.push((key_id(pk), env));
        }
        sealed.sort_by_key(|(id, _)| *id);
        if sealed.len() > u8::MAX as usize {
            return Err("over 255 memo entries".into());
        }
        out.push(sealed.len() as u8);
        for (id, env) in sealed {
            if env.ciphertext.len() > u16::MAX as usize {
                return Err("memo ciphertext over 65535 bytes".into());
            }
            out.extend_from_slice(&id);
            out.extend_from_slice(&env.ephemeral_pubkey);
            out.extend_from_slice(&env.iv);
            out.extend_from_slice(&(env.ciphertext.len() as u16).to_be_bytes());
            out.extend_from_slice(&env.ciphertext);
        }
    }
    Ok(out)
}

/// Parse a payload back into its section. Strict: truncation,
/// trailing garbage, and over-long fields are all errors — the
/// anchor is consensus-visible, so a malformed section must fail
/// loudly, never silently decode.
pub fn parse_section(data: &[u8]) -> Result<MemoSection, String> {
    if data.len() < 33 {
        return Err("memo section shorter than tip+flags".into());
    }
    let tip: [u8; 32] = data[..32].try_into().unwrap();
    let flags = data[32];
    let mut off = 33usize;
    let nonce = if flags & FLAG_NONCE != 0 {
        if data.len() < off + 8 {
            return Err("truncated nonce".into());
        }
        let n = u64::from_le_bytes(data[off..off + 8].try_into().unwrap());
        off += 8;
        Some(n)
    } else {
        None
    };
    let plaintext_memo = if flags & FLAG_PLAINTEXT != 0 {
        let len =
            *data.get(off).ok_or("truncated plaintext memo length")? as usize;
        off += 1;
        if data.len() < off + len {
            return Err("truncated plaintext memo".into());
        }
        let pt = data[off..off + len].to_vec();
        off += len;
        Some(pt)
    } else {
        None
    };
    let mut entries = Vec::new();
    if flags & FLAG_SEALED != 0 {
        let count = *data.get(off).ok_or("truncated entry count")? as usize;
        off += 1;
        for _ in 0..count {
            if data.len() < off + 67 {
                return Err("truncated memo entry header".into());
            }
            let key_id: [u8; 20] = data[off..off + 20].try_into().unwrap();
            let eph: [u8; 33] = data[off + 20..off + 53].try_into().unwrap();
            let iv: [u8; 12] = data[off + 53..off + 65].try_into().unwrap();
            let len =
                u16::from_be_bytes([data[off + 65], data[off + 66]]) as usize;
            off += 67;
            if data.len() < off + len {
                return Err("truncated memo ciphertext".into());
            }
            entries.push(SealedMemoEntry {
                key_id,
                ephemeral_pubkey: eph,
                iv,
                ciphertext: data[off..off + len].to_vec(),
            });
            off += len;
        }
    }
    if off != data.len() {
        return Err(format!(
            "{} trailing bytes after the memo section",
            data.len() - off
        ));
    }
    Ok(MemoSection {
        tip,
        nonce,
        plaintext_memo,
        entries,
    })
}

/// Open one entry with the entity's secret key — the entry's fields
/// rebuild the envelope; the window and tip authenticate, so an
/// entry lifted into another join or epoch fails.
pub fn open_entry(
    recipient_secret: &secp256k1::SecretKey,
    recipient: &PublicKey,
    window: u64,
    tip: &[u8; 32],
    entry: &SealedMemoEntry,
) -> Result<Vec<u8>, String> {
    let env = SealedEnvelope {
        window,
        ephemeral_pubkey: entry.ephemeral_pubkey,
        iv: entry.iv,
        ciphertext: entry.ciphertext.clone(),
    };
    open_memo(recipient_secret, recipient, &env, tip)
}

#[cfg(test)]
mod tests {
    use super::*;
    use secp256k1::{Secp256k1, SecretKey};

    const KEY: [u8; 32] = [9u8; 32];
    const TIP: [u8; 32] = [5u8; 32];

    fn keypair() -> (SecretKey, PublicKey) {
        let secp = Secp256k1::new();
        let sk = SecretKey::new(&mut secp256k1::rand::rngs::OsRng);
        let pk = PublicKey::from_secret_key(&secp, &sk);
        (sk, pk)
    }

    fn three_parties() -> Vec<(SecretKey, PublicKey, Vec<u8>)> {
        (0..3)
            .map(|i| {
                let (sk, pk) = keypair();
                (sk, pk, format!("memo for party {i}").into_bytes())
            })
            .collect()
    }

    #[test]
    fn build_parse_roundtrip_plaintext_and_sealed() {
        let parties = three_parties();
        let memos: Vec<(PublicKey, Vec<u8>)> = parties
            .iter()
            .map(|(_, pk, pt)| (*pk, pt.clone()))
            .collect();
        let data = build_section(
            &KEY,
            &TIP,
            7,
            Some(42),
            Some(b"miner memo stays plaintext"),
            &memos,
        )
        .unwrap();
        let section = parse_section(&data).unwrap();
        assert_eq!(section.tip, TIP);
        assert_eq!(section.nonce, Some(42));
        assert_eq!(
            section.plaintext_memo.as_deref(),
            Some(b"miner memo stays plaintext".as_slice())
        );
        assert_eq!(section.entries.len(), 3);
    }

    #[test]
    fn every_orchestrator_rebuilds_identical_bytes() {
        let parties = three_parties();
        let forward: Vec<(PublicKey, Vec<u8>)> = parties
            .iter()
            .map(|(_, pk, pt)| (*pk, pt.clone()))
            .collect();
        let mut backward = forward.clone();
        backward.reverse();
        let a = build_section(&KEY, &TIP, 7, None, None, &forward).unwrap();
        let b = build_section(&KEY, &TIP, 7, None, None, &backward).unwrap();
        assert_eq!(a, b, "entry order must not change the payload");
    }

    #[test]
    fn each_entity_opens_only_its_own_entry() {
        let parties = three_parties();
        let memos: Vec<(PublicKey, Vec<u8>)> = parties
            .iter()
            .map(|(_, pk, pt)| (*pk, pt.clone()))
            .collect();
        let data = build_section(&KEY, &TIP, 7, None, None, &memos).unwrap();
        let section = parse_section(&data).unwrap();
        for (sk, pk, pt) in &parties {
            let id = key_id(pk);
            let entry = section
                .entries
                .iter()
                .find(|e| e.key_id == id)
                .expect("every party finds its entry by key-id");
            let opened = open_entry(sk, pk, 7, &TIP, entry).unwrap();
            assert_eq!(&opened, pt);
            // And no OTHER party's key opens it.
            let (other_sk, other_pk) = keypair();
            assert!(open_entry(&other_sk, &other_pk, 7, &TIP, entry).is_err());
        }
    }

    #[test]
    fn entry_replayed_under_another_tip_fails() {
        let parties = three_parties();
        let memos: Vec<(PublicKey, Vec<u8>)> =
            vec![(parties[0].1, parties[0].2.clone())];
        let data = build_section(&KEY, &TIP, 7, None, None, &memos).unwrap();
        let section = parse_section(&data).unwrap();
        let other_tip = [6u8; 32];
        assert!(open_entry(
            &parties[0].0,
            &parties[0].1,
            7,
            &other_tip,
            &section.entries[0]
        )
        .is_err());
    }

    #[test]
    fn parse_rejects_truncation_and_trailing_garbage() {
        let parties = three_parties();
        let memos: Vec<(PublicKey, Vec<u8>)> = parties
            .iter()
            .map(|(_, pk, pt)| (*pk, pt.clone()))
            .collect();
        let data =
            build_section(&KEY, &TIP, 7, None, Some(b"pt"), &memos).unwrap();
        for cut in [10, 33, 35, data.len() - 5] {
            assert!(
                parse_section(&data[..cut]).is_err(),
                "truncation at {cut} must fail"
            );
        }
        let mut padded = data.clone();
        padded.push(0);
        assert!(parse_section(&padded).is_err());
    }

    #[test]
    fn empty_section_is_just_tip_and_zero_flags() {
        let data = build_section(&KEY, &TIP, 7, None, None, &[]).unwrap();
        assert_eq!(data.len(), 33);
        let section = parse_section(&data).unwrap();
        assert!(section.plaintext_memo.is_none());
        assert!(section.entries.is_empty());
    }

    /// The assembler's grind field: present when written, absent
    /// otherwise, and the bytes sit right after the flags — the
    /// field a delegated miner increments to re-root the merkle
    /// tree (zero_tail_irrelevant).
    #[test]
    fn nonce_roundtrips_and_sits_after_flags() {
        let data =
            build_section(&KEY, &TIP, 7, Some(0x0102030405060708), None, &[])
                .unwrap();
        assert_eq!(data.len(), 32 + 1 + 8);
        assert_eq!(data[32], FLAG_NONCE);
        assert_eq!(
            &data[33..41],
            &0x0102030405060708u64.to_le_bytes(),
            "little-endian for the increment"
        );
        let section = parse_section(&data).unwrap();
        assert_eq!(section.nonce, Some(0x0102030405060708));
        let absent = build_section(&KEY, &TIP, 7, None, None, &[]).unwrap();
        assert_eq!(parse_section(&absent).unwrap().nonce, None);
        assert!(parse_section(&data[..37]).is_err(), "truncated nonce");
    }

    #[test]
    fn key_ids_are_distinct_per_pubkey() {
        let (_, pk1) = keypair();
        let (_, pk2) = keypair();
        assert_ne!(key_id(&pk1), key_id(&pk2));
        assert_eq!(key_id(&pk1), key_id(&pk1));
    }

    #[test]
    fn demo_key_is_deterministic_and_documented() {
        assert_eq!(demo_pool_memo_key(), demo_pool_memo_key());
        assert_ne!(demo_pool_memo_key(), [0u8; 32]);
    }
}
