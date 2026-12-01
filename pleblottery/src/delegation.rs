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

/// What the pool records about a delegated anchor (E3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnchorDelegation {
    /// Template this delegation was detected on. Set by the TP client
    /// handler from the transaction-data response (0 when constructed
    /// without one, e.g. in tests).
    pub template_id: u64,
    /// The template's coinbase merkle path, in the byte order the TP sent
    /// it. Every extended job built from the template carries this exact
    /// path (stratum-core's job factory clones it unchanged), so it is the
    /// miner's correlation key (E3.5): its active job commits to this
    /// delegation's tx set iff the job's merkle path equals this one.
    /// Empty when constructed without the template.
    pub merkle_path: Vec<[u8; 32]>,
    /// Index of the anchor tx in the template's transaction list.
    pub tx_index: usize,
    /// The anchor tx's full witness-encoded bytes (as the TP sent them).
    pub tx_bytes: Vec<u8>,
    /// Every template tx's full witness-encoded bytes, in list order —
    /// needed for the wtxids (the witness-commitment recomputation, and
    /// block assembly). txids are derived.
    pub txs: Vec<Vec<u8>>,
    /// Byte offset of the 8-byte little-endian nonce field within
    /// `tx_bytes`.
    pub nonce_offset: usize,
}

impl AnchorDelegation {
    /// The template txids (internal byte order), in list order.
    pub fn txids(&self) -> Vec<[u8; 32]> {
        self.txs.iter().map(|b| txid_of(b).unwrap_or([0; 32])).collect()
    }
}

/// Find the delegated anchor in a template's witness-encoded tx set.
/// None when no transaction carries a FLAG_NONCE memo section (no join
/// in this template, or the join predates the field).
pub fn detect_delegation(txs: &[Vec<u8>]) -> Option<AnchorDelegation> {
    for (tx_index, tx_bytes) in txs.iter().enumerate() {
        if let Some(nonce_offset) = memo_nonce_offset(tx_bytes) {
            return Some(AnchorDelegation {
                template_id: 0,
                merkle_path: Vec::new(),
                tx_index,
                tx_bytes: tx_bytes.clone(),
                txs: txs.to_vec(),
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

/// The block merkle root with the anchor replaced by a mutated txid:
/// rebuild the tree over [coinbase_txid, ...template txids] where the
/// anchor's leaf is `mutated_anchor_txid`. This is the pool's
/// share-verification basis (E3): the miner bumped the anchor nonce,
/// the anchor txid changed, and the root must follow — verified by
/// reconstruction, never by trusting the share's root.
pub fn block_root(
    coinbase_txid: [u8; 32],
    txids: &[[u8; 32]],
    anchor_index: usize,
    mutated_anchor_txid: [u8; 32],
) -> [u8; 32] {
    let mut leaves = Vec::with_capacity(txids.len() + 1);
    leaves.push(coinbase_txid);
    for (i, txid) in txids.iter().enumerate() {
        leaves.push(if i == anchor_index {
            mutated_anchor_txid
        } else {
            *txid
        });
    }
    merkle_root(&leaves)
}

/// The consensus merkle root of a leaf list: pair adjacent, duplicate
/// the last on odd levels, sha256d each pair, repeat to one.
pub fn merkle_root(leaves: &[[u8; 32]]) -> [u8; 32] {
    let mut layer: Vec<[u8; 32]> = leaves.to_vec();
    while layer.len() > 1 {
        if layer.len() % 2 == 1 {
            layer.push(*layer.last().unwrap());
        }
        let mut next = Vec::with_capacity(layer.len() / 2);
        for pair in layer.chunks(2) {
            let mut buf = [0u8; 64];
            buf[..32].copy_from_slice(&pair[0]);
            buf[32..].copy_from_slice(&pair[1]);
            next.push(sha256d::Hash::hash(&buf).to_byte_array());
        }
        layer = next;
    }
    layer[0]
}

/// The anchor-aware share root (E3.4): split the miner's full extranonce
/// into [coinbase part | anchor nonce (last 8 LE)], rebuild the coinbase
/// (prefix + coinbase part + suffix) and the anchor (issued bytes with
/// the share's anchor nonce at the delegation's offset), and recompute
/// the block root over [coinbase, ...template txids with the anchor
/// replaced]. Returns the root plus the rebuilt coinbase and mutated
/// anchor bytes (the block-assembly half needs them). None on a short
/// extranonce or an unparseable coinbase/anchor.
pub fn anchor_share_root(
    coinbase_prefix: &[u8],
    coinbase_suffix: &[u8],
    full_extranonce: &[u8],
    delegation: &AnchorDelegation,
) -> Option<([u8; 32], Vec<u8>, Vec<u8>)> {
    if full_extranonce.len() < 8 {
        return None;
    }
    // The anchor nonce is the last 8 bytes of the full extranonce. The
    // coinbase commits the FULL extranonce (well-formed — the job's
    // coinbase_tx_prefix/suffix are built for the whole extranonce space,
    // so rebuilding with only the coinbase part would be 8 bytes short and
    // unparseable). The anchor nonce thus appears in the coinbase's
    // extranonce AND mutates the anchor tx; design B recomputes both. The
    // coinbase part stays 0 in anchor mode, so the anchor nonce is the
    // miner's only degree of freedom.
    let anchor_nonce = &full_extranonce[full_extranonce.len() - 8..];
    // The mutated anchor (the share's nonce at the delegation offset).
    let mut mutated_anchor = delegation.tx_bytes.clone();
    mutated_anchor[delegation.nonce_offset..delegation.nonce_offset + 8]
        .copy_from_slice(anchor_nonce);
    let mutated_txid = txid_of(&mutated_anchor)?;
    let mutated_wtxid = wtxid_of(&mutated_anchor);
    // Design B: the anchor is segwit, so mutating it changes its wtxid
    // and the coinbase's witness commitment goes stale — recompute it.
    // Witness merkle root over [0x00..00 (coinbase), ...template wtxids
    // with the mutated anchor at its index].
    let mut wtxids: Vec<[u8; 32]> =
        Vec::with_capacity(delegation.txs.len() + 1);
    wtxids.push([0u8; 32]);
    for (i, tx) in delegation.txs.iter().enumerate() {
        wtxids.push(if i == delegation.tx_index {
            mutated_wtxid
        } else {
            wtxid_of(tx)
        });
    }
    let commitment = witness_commitment(&merkle_root(&wtxids));
    // Rebuild the coinbase (prefix + full extranonce + suffix) with the
    // new witness commitment.
    let mut coinbase = Vec::with_capacity(
        coinbase_prefix.len() + full_extranonce.len() + coinbase_suffix.len(),
    );
    coinbase.extend_from_slice(coinbase_prefix);
    coinbase.extend_from_slice(full_extranonce);
    coinbase.extend_from_slice(coinbase_suffix);
    let coinbase = replace_witness_commitment(&coinbase, &commitment)?;
    let coinbase_txid = txid_of(&coinbase)?;
    let root = block_root(
        coinbase_txid,
        &delegation.txids(),
        delegation.tx_index,
        mutated_txid,
    );
    Some((root, coinbase, mutated_anchor))
}

/// The wtxid of a witness-encoded transaction: sha256d of the full
/// witness serialization (the bytes as the TP sent them).
fn wtxid_of(tx_bytes: &[u8]) -> [u8; 32] {
    sha256d::Hash::hash(tx_bytes).to_byte_array()
}

/// A Bitcoin varint, appended to `out`.
pub fn push_varint(out: &mut Vec<u8>, n: u64) {
    if n < 0xfd {
        out.push(n as u8);
    } else if n <= 0xffff {
        out.push(0xfd);
        out.extend_from_slice(&(n as u16).to_le_bytes());
    } else if n <= 0xffff_ffff {
        out.push(0xfe);
        out.extend_from_slice(&(n as u32).to_le_bytes());
    } else {
        out.push(0xff);
        out.extend_from_slice(&n.to_le_bytes());
    }
}

/// Assemble the anchor-mutated block the pool submits via `submitblock`
/// (E3.4b): the serialized header, the tx count (coinbase + template txs),
/// the coinbase (already carrying the design-B recomputed witness
/// commitment), then the template txs with the mutated anchor at its
/// index. Pure so the block layout is unit-testable; the handler passes
/// the serialized header. The result must deserialize as a consensus block.
pub fn assemble_anchor_block(
    header_serialized: &[u8],
    coinbase: &[u8],
    txs: &[Vec<u8>],
    tx_index: usize,
    mutated_anchor: &[u8],
) -> Vec<u8> {
    let mut block = header_serialized.to_vec();
    push_varint(&mut block, (txs.len() + 1) as u64);
    block.extend_from_slice(coinbase);
    for (i, tx) in txs.iter().enumerate() {
        if i == tx_index {
            block.extend_from_slice(mutated_anchor);
        } else {
            block.extend_from_slice(tx);
        }
    }
    block
}

/// The BIP141 witness commitment: sha256d(witness_merkle_root ||
/// reserved_value), where the reserved value is 32 zero bytes.
fn witness_commitment(wmerkle_root: &[u8; 32]) -> [u8; 32] {
    let mut buf = [0u8; 64];
    buf[..32].copy_from_slice(wmerkle_root);
    sha256d::Hash::hash(&buf).to_byte_array()
}

/// Replace the coinbase's witness-commitment output's 32-byte hash with
/// `commitment`. The output's script is OP_RETURN PUSH36 aa21a9ed<32B>;
/// the magic is searched from the end (the commitment is the last
/// output). None when the coinbase has no witness-commitment output.
fn replace_witness_commitment(
    coinbase: &[u8],
    commitment: &[u8; 32],
) -> Option<Vec<u8>> {
    const MAGIC: [u8; 6] = [0x6a, 0x24, 0xaa, 0x21, 0xa9, 0xed];
    let pos = coinbase
        .windows(MAGIC.len())
        .rposition(|w| w == MAGIC)?;
    let start = pos + MAGIC.len();
    let mut out = coinbase.to_vec();
    out[start..start + 32].copy_from_slice(commitment);
    Some(out)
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
    fn block_root_reconstructs_with_and_without_mutation() {        let txs = vec![filler_tx(9), join_tx(0), filler_tx(8)];
        let d = detect_delegation(&txs).unwrap();
        let cb = [0xaa; 32];
        // Unmutated: block_root equals the independently-built tree over
        // [coinbase, ...txids].
        let expected = merkle_root(
            &[&[cb][..], &d.txids()[..]].concat(),
        );
        assert_eq!(block_root(cb, &d.txids(), d.tx_index, d.txids()[d.tx_index]), expected);
        // Mutated anchor: the root changes, and matches a tree built with
        // the mutated leaf in the anchor's place.
        let mutated = [0xbb; 32];
        let mut leaves = vec![cb];
        leaves.extend_from_slice(&d.txids());
        leaves[1 + d.tx_index] = mutated;
        assert_eq!(
            block_root(cb, &d.txids(), d.tx_index, mutated),
            merkle_root(&leaves),
        );
        assert_ne!(
            block_root(cb, &d.txids(), d.tx_index, mutated),
            expected,
            "a mutated anchor must change the block root"
        );
    }

    /// A coinbase split into (prefix, extranonce, suffix) for the
    /// anchor_share_root test: the extranonce sits in the scriptSig.
    fn coinbase_parts(extranonce: &[u8]) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
        let mut script = b"height-and-pool-tag".to_vec();
        script.extend_from_slice(extranonce);
        // The witness-commitment output (OP_RETURN aa21a9ed<32B>) — a
        // placeholder commitment that design B recomputes.
        let mut wc_spk = vec![0x6a, 0x24, 0xaa, 0x21, 0xa9, 0xed];
        wc_spk.extend_from_slice(&[0x55; 32]);
        let tx = Transaction {
            version: Version::TWO,
            lock_time: LockTime::ZERO,
            input: vec![TxIn {
                previous_output: OutPoint {
                    txid: Txid::from_byte_array([0; 32]),
                    vout: u32::MAX,
                },
                script_sig: ScriptBuf::from(script),
                sequence: Sequence::ENABLE_RBF_NO_LOCKTIME,
                witness: Witness::new(),
            }],
            output: vec![
                TxOut {
                    value: Amount::from_sat(5_000_000_000),
                    script_pubkey: ScriptBuf::new_p2wpkh(
                        &bitcoin::WPubkeyHash::from_byte_array([7; 20]),
                    ),
                },
                TxOut {
                    value: Amount::from_sat(0),
                    script_pubkey: ScriptBuf::from(wc_spk),
                },
            ],
        };
        let full = bitcoin::consensus::serialize(&tx);
        // Split around the extranonce: prefix ends where the extranonce
        // begins, suffix starts where it ends.
        let pos = full
            .windows(extranonce.len())
            .position(|w| w == extranonce)
            .expect("extranonce in the coinbase");
        (
            full[..pos].to_vec(),
            full[pos + extranonce.len()..].to_vec(),
            full,
        )
    }

    #[test]
    fn anchor_share_root_splits_and_reconstructs() {
        let txs = vec![filler_tx(9), join_tx(0), filler_tx(8)];
        let d = detect_delegation(&txs).unwrap();
        let anchor_nonce = 0xdeadbeefu64;
        // The miner's full extranonce is [coinbase part | anchor nonce];
        // the coinbase commits the FULL extranonce (well-formed), and the
        // anchor nonce also mutates the anchor tx.
        let mut full_extranonce = b"pool-prefix".to_vec();
        full_extranonce.extend_from_slice(&anchor_nonce.to_le_bytes());
        let (prefix, suffix, _coinbase_full) = coinbase_parts(&full_extranonce);
        let (root, coinbase, mutated_anchor) = anchor_share_root(
            &prefix,
            &suffix,
            &full_extranonce,
            &d,
        )
        .expect("reconstruction succeeds");
        // The anchor carries the share's nonce at the delegation offset.
        assert_eq!(
            &mutated_anchor[d.nonce_offset..d.nonce_offset + 8],
            &anchor_nonce.to_le_bytes()
        );
        // Design B: the rebuilt coinbase carries the RECOMPUTED witness
        // commitment — witness_commitment(merkle_root of [0x00..00,
        // ...template wtxids with the mutated anchor]).
        let mut wtxids = vec![[0u8; 32]];
        for (i, tx) in d.txs.iter().enumerate() {
            wtxids.push(if i == d.tx_index {
                wtxid_of(&mutated_anchor)
            } else {
                wtxid_of(tx)
            });
        }
        let expected_commitment = witness_commitment(&merkle_root(&wtxids));
        let pos = coinbase
            .windows(6)
            .rposition(|w| w == [0x6a, 0x24, 0xaa, 0x21, 0xa9, 0xed])
            .expect("witness commitment in the rebuilt coinbase");
        assert_eq!(
            &coinbase[pos + 6..pos + 6 + 32],
            &expected_commitment,
            "the witness commitment is recomputed for the mutated anchor"
        );
        // The root matches block_root with the rebuilt (new-commitment)
        // coinbase txid and the mutated anchor txid.
        let cb_txid = txid_of(&coinbase).unwrap();
        let a_txid = txid_of(&mutated_anchor).unwrap();
        assert_eq!(
            root,
            block_root(cb_txid, &d.txids(), d.tx_index, a_txid)
        );
        // A short extranonce is invalid.
        assert!(anchor_share_root(&prefix, &suffix, &[1, 2, 3], &d).is_none());
    }

    /// CROSS-CRATE VECTOR: cpu_miner_sv2's anchor test asserts this exact
    /// root for this exact fixture (same coinbase, same tx set, anchor
    /// nonce 42). A drift in either implementation fails one side.
    /// Regenerate only with a design change, never to silence a mismatch.
    #[test]
    fn anchor_root_matches_the_miner_vector() {
        let txs = vec![filler_tx(9), join_tx(0), filler_tx(8)];
        let d = detect_delegation(&txs).unwrap();
        let mut full_extranonce = b"pool-prefix".to_vec();
        full_extranonce.extend_from_slice(&42u64.to_le_bytes());
        let (prefix, suffix, _coinbase_full) = coinbase_parts(&full_extranonce);
        let (root, _coinbase, _mutated) =
            anchor_share_root(&prefix, &suffix, &full_extranonce, &d)
                .expect("reconstruction succeeds");
        let expected: [u8; 32] = [
            0x5c, 0x3d, 0x2a, 0xdd, 0xe7, 0xe0, 0xc9, 0xe3, 0xc4, 0xa4,
            0x60, 0xa9, 0x1d, 0xf6, 0xee, 0x02, 0x50, 0xc5, 0x0b, 0x26,
            0x21, 0xcf, 0x2e, 0xde, 0xde, 0xe7, 0xd3, 0x26, 0x19, 0x7c,
            0x33, 0x23,
        ];
        assert_eq!(
            root, expected,
            "pool/miner anchor-root drift — pool root was {}",
            root.iter().map(|b| format!("{b:02x}")).collect::<String>()
        );
    }

    /// The consensus merkle fold: a single leaf is its own root; odd
    /// levels duplicate the last leaf; the fold matches an independent
    /// hand-computation for even and odd leaf counts.
    #[test]
    fn merkle_root_matches_the_consensus_fold() {
        let h = |a: [u8; 32], b: [u8; 32]| {
            let mut buf = [0u8; 64];
            buf[..32].copy_from_slice(&a);
            buf[32..].copy_from_slice(&b);
            sha256d::Hash::hash(&buf).to_byte_array()
        };
        let leaf = |x: u8| [x; 32];
        // Single leaf is its own root.
        assert_eq!(merkle_root(&[leaf(1)]), leaf(1));
        // Even (4 leaves): ((a,b),(c,d)).
        let four = [leaf(1), leaf(2), leaf(3), leaf(4)];
        assert_eq!(
            merkle_root(&four),
            h(h(leaf(1), leaf(2)), h(leaf(3), leaf(4)))
        );
        // Odd (3 leaves): the last is duplicated → ((a,b),(c,c)).
        let three = [leaf(1), leaf(2), leaf(3)];
        assert_eq!(
            merkle_root(&three),
            h(h(leaf(1), leaf(2)), h(leaf(3), leaf(3)))
        );
    }

    /// block_root places the mutated anchor txid at the anchor's index and
    /// no other leaf; replacing the anchor with its own txid is a no-op.
    #[test]
    fn block_root_replaces_only_the_anchor_leaf() {
        let cb = [0xaa; 32];
        let txids = [[1; 32], [2; 32], [3; 32], [4; 32]];
        for anchor_index in 0..txids.len() {
            // Replacing the anchor with its own txid is the natural root.
            assert_eq!(
                block_root(cb, &txids, anchor_index, txids[anchor_index]),
                merkle_root(&[&[cb][..], &txids[..]].concat()),
                "self-replacement at index {anchor_index} must be a no-op"
            );
            // A mutated anchor changes the root, and only that leaf moves.
            let mutated = [0xbb; 32];
            let mut expected = vec![cb];
            expected.extend_from_slice(&txids);
            expected[1 + anchor_index] = mutated;
            assert_eq!(
                block_root(cb, &txids, anchor_index, mutated),
                merkle_root(&expected),
                "mutated anchor at index {anchor_index}"
            );
        }
    }

    /// Regression for the malformed-coinbase panic (E3.6): when the
    /// coinbase's extranonce space is the FULL extranonce (as the pool
    /// builds it), anchor_share_root must return Some and a parseable
    /// coinbase — the old carve (coinbase part only) left it 8 bytes short
    /// and returned None, panicking the miner.
    #[test]
    fn anchor_share_root_coinbase_parses_for_a_full_extranoncespace() {
        let txs = vec![filler_tx(9), join_tx(0), filler_tx(8)];
        let d = detect_delegation(&txs).unwrap();
        // The coinbase extranonce space is the full extranonce (coinbase
        // part + anchor nonce), like the pool's job.
        let mut full_extranonce = b"a-much-longer-pool-prefix".to_vec();
        full_extranonce.extend_from_slice(&7u64.to_le_bytes());
        let (prefix, suffix, _full) = coinbase_parts(&full_extranonce);
        let (root, coinbase, mutated) =
            anchor_share_root(&prefix, &suffix, &full_extranonce, &d)
                .expect("a full-extranoncespace coinbase reconstructs");
        // The rebuilt coinbase and the mutated anchor both parse.
        assert!(txid_of(&coinbase).is_some(), "coinbase must parse");
        assert!(txid_of(&mutated).is_some(), "anchor must parse");
        assert_ne!(root, [0; 32]);
    }

    /// The anchor-mutated block the pool submits deserializes as a
    /// consensus block: header + tx count + coinbase + template txs with
    /// the mutated anchor at its index.
    #[test]
    fn assemble_anchor_block_deserializes_with_the_mutated_anchor() {
        use bitcoin::consensus::deserialize;
        use bitcoin::Block;
        let txs = vec![filler_tx(9), join_tx(0), filler_tx(8)];
        let d = detect_delegation(&txs).unwrap();
        let header = bitcoin::blockdata::block::Header {
            version: bitcoin::blockdata::block::Version::TWO,
            prev_blockhash: bitcoin::BlockHash::from_byte_array([0x11; 32]),
            merkle_root: bitcoin::TxMerkleNode::from_byte_array([0x22; 32]),
            time: 1_700_000_000,
            bits: bitcoin::CompactTarget::from_consensus(0x1e00ffff),
            nonce: 42,
        };
        let coinbase = filler_tx(0xaa);
        let mutated = filler_tx(0xcc);
        let block_bytes = assemble_anchor_block(
            &bitcoin::consensus::serialize(&header),
            &coinbase,
            &d.txs,
            d.tx_index,
            &mutated,
        );
        let block: Block =
            deserialize(&block_bytes).expect("assembled block deserializes");
        // coinbase + the template txs, with the mutated anchor in place.
        assert_eq!(block.txdata.len(), d.txs.len() + 1);
        let cb_tx: bitcoin::Transaction = deserialize(&coinbase).unwrap();
        let anchor_tx: bitcoin::Transaction = deserialize(&mutated).unwrap();
        assert_eq!(block.txdata[0].compute_txid(), cb_tx.compute_txid());
        assert_eq!(
            block.txdata[1 + d.tx_index].compute_txid(),
            anchor_tx.compute_txid(),
            "the mutated anchor is at its index"
        );
    }
}
