//! The anchor-nonce delegation (docs/ANCHOR_NONCE.md, E3): detect the
//! coinjoin anchor in a template's transaction set and record everything
//! the pool and the delegated gaps miner need to grind it.
//!
//! A template arrives from the TP as a bare `NewTemplate` (coinbase +
//! merkle path, no transactions); the full witness-encoded tx set comes
//! from `RequestTransactionData`/`RequestTransactionDataSuccess`. The
//! delegated anchor is the transaction whose last output is a memo
//! section (jobs::memo layout) carrying FLAG_NONCE — the one transaction
//! in the block whose bytes may vary without invalidating a signature
//! (GnostrCoinjoin.zero_tail_irrelevant). `detect_delegation` finds it
//! and computes:
//!
//!   - its index in the template's tx list,
//!   - its full witness-encoded bytes,
//!   - the byte offset of the 8-byte nonce field within those bytes,
//!   - the merkle path (sibling hashes, deepest first) so the root can
//!     be recomputed after a nonce bump.
//!
//! The memo layout knowledge here mirrors jobs::memo (the pool crate);
//! pleblottery does not depend on it, so the minimal check is local.

use bitcoin::hashes::{sha256d, Hash};
use bitcoin::Transaction;

/// FLAG_NONCE in the memo section's flags byte (jobs::memo).
const FLAG_NONCE: u8 = 4;
/// The nonce's offset inside the memo payload: tip(32) + flags(1).
const NONCE_PAYLOAD_OFFSET: usize = 33;

/// What the pool records about a delegated anchor (E3.3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnchorDelegation {
    /// Index of the anchor tx in the template's transaction list.
    pub tx_index: usize,
    /// The anchor tx's full witness-encoded bytes (as the TP sent them).
    pub tx_bytes: Vec<u8>,
    /// Sibling hashes from the anchor's leaf to the merkle root,
    /// deepest first — recompute the root after a nonce bump by hashing
    /// the (mutated) txid up this path.
    pub merkle_path: Vec<[u8; 32]>,
    /// Byte offset of the 8-byte little-endian nonce field within
    /// `tx_bytes`.
    pub nonce_offset: usize,
}

/// Find the delegated anchor in a template's witness-encoded tx set.
/// None when no transaction carries a FLAG_NONCE memo section (no join
/// in this template, or the join predates the field).
pub fn detect_delegation(txs: &[Vec<u8>]) -> Option<AnchorDelegation> {
    for (tx_index, tx_bytes) in txs.iter().enumerate() {
        if let Some(nonce_offset) = memo_nonce_offset(tx_bytes) {
            let txids: Vec<[u8; 32]> = txs
                .iter()
                .map(|b| txid_of(b))
                .collect::<Option<Vec<_>>>()?;
            let merkle_path = merkle_path(&txids, tx_index);
            return Some(AnchorDelegation {
                tx_index,
                tx_bytes: tx_bytes.clone(),
                merkle_path,
                nonce_offset,
            });
        }
    }
    None
}

/// The txid (internal byte order, as the merkle tree uses it) of a
/// witness-encoded transaction. None when the bytes don't parse.
fn txid_of(tx_bytes: &[u8]) -> Option<[u8; 32]> {
    let tx: Transaction = bitcoin::consensus::deserialize(tx_bytes).ok()?;
    Some(tx.compute_txid().to_byte_array())
}

/// The memo-section nonce's byte offset within the serialized tx, when
/// the tx's last output is a FLAG_NONCE memo section. Walks the raw
/// structure (the bitcoin crate gives no byte offsets): version,
/// marker/flag, vin, vout (tracking each output's script), witness,
/// locktime.
fn memo_nonce_offset(tx: &[u8]) -> Option<usize> {
    let mut o = 0usize;
    if tx.len() < 6 {
        return None;
    }
    o += 4; // version
    let segwit = tx[o] == 0 && tx[o + 1] != 0;
    if segwit {
        o += 2; // marker + flag
    }
    let (vin, n) = varint(tx, o)?;
    o = n;
    for _ in 0..vin {
        o += 36; // prev txid + vout
        let (sl, n2) = varint(tx, o)?;
        o = n2 + sl + 4; // script + sequence
    }
    let (vout, n3) = varint(tx, o)?;
    o = n3;
    let mut last_script: Option<(usize, usize)> = None; // (offset, len)
    for _ in 0..vout {
        o += 8; // value
        let (sl, n4) = varint(tx, o)?;
        o = n4;
        last_script = Some((o, sl));
        o += sl;
    }
    let (script_off, script_len) = last_script?;
    let script = tx.get(script_off..script_off + script_len)?;
    let payload = opreturn_payload(script)?;
    if payload.len() > NONCE_PAYLOAD_OFFSET && payload[32] & FLAG_NONCE != 0
    {
        // nonce sits at payload[33..41]; map back into the raw script.
        let push_header = script.len() - payload.len();
        Some(script_off + push_header + NONCE_PAYLOAD_OFFSET)
    } else {
        None
    }
}

/// A varint at `o`: (value, next offset). None on truncation.
fn varint(b: &[u8], o: usize) -> Option<(usize, usize)> {
    let n = *b.get(o)? as usize;
    match n {
        0..=0xfc => Some((n, o + 1)),
        0xfd => Some((
            u16::from_le_bytes([*b.get(o + 1)?, *b.get(o + 2)?]) as usize,
            o + 3,
        )),
        0xfe => Some((
            u32::from_le_bytes([
                *b.get(o + 1)?,
                *b.get(o + 2)?,
                *b.get(o + 3)?,
                *b.get(o + 4)?,
            ]) as usize,
            o + 5,
        )),
        _ => Some((
            u64::from_le_bytes([
                *b.get(o + 1)?,
                *b.get(o + 2)?,
                *b.get(o + 3)?,
                *b.get(o + 4)?,
                *b.get(o + 5)?,
                *b.get(o + 6)?,
                *b.get(o + 7)?,
                *b.get(o + 8)?,
            ]) as usize,
            o + 9,
        )),
    }
}

/// The pushed payload of a canonical OP_RETURN script (6a <push>),
/// covering direct push (<=75), PUSHDATA1 (4c), and PUSHDATA2 (4d) —
/// the memo section rides PUSHDATA2 past 255 bytes. Mirrors
/// sidecars::opreturn_payload.
fn opreturn_payload(script: &[u8]) -> Option<&[u8]> {
    if script.first() != Some(&0x6a) {
        return None;
    }
    match *script.get(1)? {
        n @ 0x01..=0x4b => {
            let n = n as usize;
            (script.len() == 2 + n).then(|| &script[2..])
        }
        0x4c => {
            let n = *script.get(2)? as usize;
            (script.len() == 3 + n).then(|| &script[3..])
        }
        0x4d => {
            let n = u16::from_le_bytes([*script.get(2)?, *script.get(3)?])
                as usize;
            (script.len() == 4 + n).then(|| &script[4..])
        }
        _ => None,
    }
}

/// The merkle path (sibling hashes, deepest first) for the leaf at
/// `index` in a txid list. Consensus shape: pair adjacent, duplicate
/// the last on odd levels, sha256d each pair.
fn merkle_path(txids: &[[u8; 32]], index: usize) -> Vec<[u8; 32]> {
    let mut path = Vec::new();
    let mut layer: Vec<[u8; 32]> = txids.to_vec();
    let mut i = index;
    while layer.len() > 1 {
        if layer.len() % 2 == 1 {
            layer.push(*layer.last().unwrap());
        }
        let sibling = if i % 2 == 0 { i + 1 } else { i - 1 };
        path.push(layer[sibling]);
        let mut next = Vec::with_capacity(layer.len() / 2);
        for pair in layer.chunks(2) {
            let mut buf = [0u8; 64];
            buf[..32].copy_from_slice(&pair[0]);
            buf[32..].copy_from_slice(&pair[1]);
            next.push(sha256d::Hash::hash(&buf).to_byte_array());
        }
        layer = next;
        i /= 2;
    }
    path
}

/// Recompute the merkle root from a (possibly mutated) leaf txid, its
/// index, and a path from `merkle_path` — the pool's share-verification
/// half (E3.4): the miner bumped the anchor nonce, the txid changed,
/// and the root must follow. Sidedness comes from the index parity per
/// level (even leaf hashes left, odd hashes right).
pub fn root_from_path(
    leaf: [u8; 32],
    index: usize,
    path: &[[u8; 32]],
) -> [u8; 32] {
    let mut h = leaf;
    let mut idx = index;
    for sibling in path {
        let mut buf = [0u8; 64];
        if idx % 2 == 0 {
            buf[..32].copy_from_slice(&h);
            buf[32..].copy_from_slice(sibling);
        } else {
            buf[..32].copy_from_slice(sibling);
            buf[32..].copy_from_slice(&h);
        }
        h = sha256d::Hash::hash(&buf).to_byte_array();
        idx /= 2;
    }
    h
}

#[cfg(test)]
mod tests {
    use super::*;
    use bitcoin::absolute::LockTime;
    use bitcoin::transaction::Version;
    use bitcoin::{
        Amount, OutPoint, ScriptBuf, Sequence, TxIn, TxOut, Txid, Witness,
    };

    /// A join-shaped tx: 2 inputs, 2 equal P2WPKH outputs, and a memo
    /// section (tip + FLAG_NONCE + nonce) as the last OP_RETURN output.
    fn join_tx(nonce: u64) -> Vec<u8> {
        let mut payload = vec![0x11u8; 32]; // tip
        payload.push(FLAG_NONCE);
        payload.extend_from_slice(&nonce.to_le_bytes());
        let mut spk = vec![0x6a, payload.len() as u8];
        spk.extend_from_slice(&payload);
        let tx = Transaction {
            version: Version::TWO,
            lock_time: LockTime::ZERO,
            input: vec![
                TxIn {
                    previous_output: OutPoint {
                        txid: Txid::from_byte_array([1; 32]),
                        vout: 0,
                    },
                    script_sig: ScriptBuf::new(),
                    sequence: Sequence::ENABLE_RBF_NO_LOCKTIME,
                    witness: Witness::new(),
                },
                TxIn {
                    previous_output: OutPoint {
                        txid: Txid::from_byte_array([2; 32]),
                        vout: 1,
                    },
                    script_sig: ScriptBuf::new(),
                    sequence: Sequence::ENABLE_RBF_NO_LOCKTIME,
                    witness: Witness::new(),
                },
            ],
            output: vec![
                TxOut {
                    value: Amount::from_sat(50_000),
                    script_pubkey: ScriptBuf::new_p2wpkh(
                        &bitcoin::WPubkeyHash::from_byte_array([3; 20]),
                    ),
                },
                TxOut {
                    value: Amount::from_sat(50_000),
                    script_pubkey: ScriptBuf::new_p2wpkh(
                        &bitcoin::WPubkeyHash::from_byte_array([4; 20]),
                    ),
                },
                TxOut {
                    value: Amount::from_sat(0),
                    script_pubkey: ScriptBuf::from(spk),
                },
            ],
        };
        bitcoin::consensus::serialize(&tx)
    }

    fn filler_tx(seed: u8) -> Vec<u8> {
        let tx = Transaction {
            version: Version::TWO,
            lock_time: LockTime::ZERO,
            input: vec![TxIn {
                previous_output: OutPoint {
                    txid: Txid::from_byte_array([seed; 32]),
                    vout: 0,
                },
                script_sig: ScriptBuf::new(),
                sequence: Sequence::ENABLE_RBF_NO_LOCKTIME,
                witness: Witness::new(),
            }],
            output: vec![TxOut {
                value: Amount::from_sat(1_000),
                script_pubkey: ScriptBuf::new_p2wpkh(
                    &bitcoin::WPubkeyHash::from_byte_array([seed; 20]),
                ),
            }],
        };
        bitcoin::consensus::serialize(&tx)
    }

    #[test]
    fn detects_the_anchor_and_its_nonce_offset() {
        let txs = vec![filler_tx(9), join_tx(0), filler_tx(8)];
        let d = detect_delegation(&txs).expect("anchor found");
        assert_eq!(d.tx_index, 1);
        // The nonce sits at payload[33..41]; writing 42 there must land
        // in the OP_RETURN payload.
        let mut mutated = d.tx_bytes.clone();
        mutated[d.nonce_offset..d.nonce_offset + 8]
            .copy_from_slice(&42u64.to_le_bytes());
        let section_start = d.nonce_offset - NONCE_PAYLOAD_OFFSET;
        assert_eq!(mutated[section_start - 2], 0x6a, "OP_RETURN before it");
        assert_eq!(&mutated[d.nonce_offset..d.nonce_offset + 8], &42u64.to_le_bytes());
    }

    #[test]
    fn no_anchor_when_no_flag_nonce() {
        let txs = vec![filler_tx(9), filler_tx(8)];
        assert!(detect_delegation(&txs).is_none());
    }

    #[test]
    fn merkle_path_recomputes_the_root() {
        let txs = vec![filler_tx(9), join_tx(0), filler_tx(8)];
        let d = detect_delegation(&txs).unwrap();
        let txids: Vec<[u8; 32]> = txs
            .iter()
            .map(|b| txid_of(b).unwrap())
            .collect();
        // Full tree root, computed independently.
        let root = {
            let mut layer = txids.clone();
            while layer.len() > 1 {
                if layer.len() % 2 == 1 {
                    layer.push(*layer.last().unwrap());
                }
                let mut next = Vec::new();
                for pair in layer.chunks(2) {
                    let mut buf = [0u8; 64];
                    buf[..32].copy_from_slice(&pair[0]);
                    buf[32..].copy_from_slice(&pair[1]);
                    next.push(sha256d::Hash::hash(&buf).to_byte_array());
                }
                layer = next;
            }
            layer[0]
        };
        // The anchor is index 1 (odd): sibling on the left at level 0.
        let leaf = txids[1];
        let h = root_from_path(leaf, 1, &d.merkle_path);
        assert_eq!(h, root, "the path recomputes the block root");
    }
}
