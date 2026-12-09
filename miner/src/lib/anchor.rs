//! The anchor-nonce delegation, miner side (docs/ANCHOR_NONCE.md, E3.5).
//!
//! When the pool's current template carries a coinjoin anchor with a
//! FLAG_NONCE memo section, it delegates the anchor nonce to extended-
//! channel miners: the miner carves the last 8 bytes of its rollable
//! extranonce as the anchor nonce, increments it to re-root the block
//! (a fresh 2^32 header-nonce space at the same ntime), and reports it
//! in every share. The pool verifies by reconstruction — so the miner
//! must recompute the root EXACTLY as the pool does.
//!
//! The math here mirrors `pleblottery/src/delegation.rs`
//! (`anchor_share_root`, design B: the anchor is segwit, so a bump
//! changes its wtxid and the coinbase's witness commitment is
//! recomputed). Keep the two in lockstep: the test below asserts the
//! same hardcoded root as the pool crate's delegation test — a
//! cross-crate vector, so a drift on either side fails loudly.
//!
//! The delegation arrives over the pool's HTTP API (`GET
//! /api/delegation`), fetched once per job activation and re-fetched on
//! each nonce-space wrap. Correlation is by merkle path: the active
//! job's path equals the delegation's iff the job commits to the same
//! transaction set (the job factory clones the template's path
//! unchanged).

use serde::Deserialize;
use stratum_apps::stratum_core::bitcoin::hashes::{Hash, sha256d};
use stratum_apps::stratum_core::bitcoin::{Transaction, consensus};

/// The pool's `GET /api/delegation` payload. Byte fields are base64;
/// decoded form is [`DecodedDelegation`]. `null` (no anchor on the
/// current template) deserializes to `Option::None` at the fetch site.
#[derive(Clone, Debug, Deserialize)]
pub struct Delegation {
    pub template_id: u64,
    pub merkle_path: Vec<String>,
    pub tx_index: usize,
    pub nonce_offset: usize,
    pub tx_bytes: String,
    pub txs: Vec<String>,
}

/// The delegation with every byte field decoded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodedDelegation {
    pub template_id: u64,
    pub merkle_path: Vec<[u8; 32]>,
    pub tx_index: usize,
    pub nonce_offset: usize,
    pub tx_bytes: Vec<u8>,
    pub txs: Vec<Vec<u8>>,
}

impl Delegation {
    /// Decode the base64 fields. None when any field is malformed — a
    /// corrupt delegation is no delegation (the miner mines on without
    /// the anchor rather than grind an unverifiable root).
    pub fn decode(&self) -> Option<DecodedDelegation> {
        use base64::Engine as _;
        let b64 = base64::engine::general_purpose::STANDARD;
        let dec32 = |s: &str| -> Option<[u8; 32]> {
            b64.decode(s).ok()?.try_into().ok()
        };
        Some(DecodedDelegation {
            template_id: self.template_id,
            merkle_path: self
                .merkle_path
                .iter()
                .map(|s| dec32(s))
                .collect::<Option<Vec<_>>>()?,
            tx_index: self.tx_index,
            nonce_offset: self.nonce_offset,
            tx_bytes: b64.decode(&self.tx_bytes).ok()?,
            txs: self
                .txs
                .iter()
                .map(|s| b64.decode(s).ok())
                .collect::<Option<Vec<_>>>()?,
        })
    }
}

/// Fetch the pool's current delegation. None on any failure — transport,
/// HTTP status, JSON, or a `null` payload (no anchor this template). The
/// caller treats None as "mine without the anchor".
pub async fn fetch_delegation(url: &str) -> Option<DecodedDelegation> {
    let resp = reqwest::Client::new().get(url).send().await;
    let resp = match resp {
        Ok(r) => r,
        Err(e) => {
            tracing::info!("anchor fetch: http error: {e}");
            return None;
        }
    };
    let body = match resp.error_for_status() {
        Ok(r) => match r.text().await {
            Ok(t) => t,
            Err(e) => {
                tracing::info!("anchor fetch: body error: {e}");
                return None;
            }
        },
        Err(e) => {
            tracing::info!("anchor fetch: status error: {e}");
            return None;
        }
    };
    let parsed: Option<Delegation> = match serde_json::from_str(&body) {
        Ok(p) => p,
        Err(e) => {
            tracing::info!(
                "anchor fetch: json error: {e} body {}",
                &body[..body.len().min(80)]
            );
            return None;
        }
    };
    match parsed {
        Some(d) => {
            let dec = d.decode();
            if dec.is_none() {
                tracing::info!("anchor fetch: base64 decode failed");
            }
            dec
        }
        None => None,
    }
}

/// The txid (internal byte order) of a witness-encoded transaction.
fn txid_of(tx_bytes: &[u8]) -> Option<[u8; 32]> {
    let tx: Transaction = consensus::deserialize(tx_bytes).ok()?;
    Some(tx.compute_txid().to_byte_array())
}

/// The wtxid of a witness-encoded transaction: sha256d of the full
/// witness serialization (the bytes as the TP sent them).
fn wtxid_of(tx_bytes: &[u8]) -> [u8; 32] {
    sha256d::Hash::hash(tx_bytes).to_byte_array()
}

/// The consensus merkle root of a leaf list: pair adjacent, duplicate
/// the last on odd levels, sha256d each pair, repeat to one.
fn merkle_root(leaves: &[[u8; 32]]) -> [u8; 32] {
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

/// The block merkle root with the anchor replaced by a mutated txid.
fn block_root(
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

/// The BIP141 witness commitment: sha256d(witness_merkle_root ||
/// reserved_value), the reserved value 32 zero bytes.
fn witness_commitment(wmerkle_root: &[u8; 32]) -> [u8; 32] {
    let mut buf = [0u8; 64];
    buf[..32].copy_from_slice(wmerkle_root);
    sha256d::Hash::hash(&buf).to_byte_array()
}

/// Replace the coinbase's witness-commitment output's 32-byte hash. The
/// output's script is OP_RETURN PUSH36 aa21a9ed<32B>; the magic is
/// searched from the end (the commitment is the last output).
fn replace_witness_commitment(
    coinbase: &[u8],
    commitment: &[u8; 32],
) -> Option<Vec<u8>> {
    const MAGIC: [u8; 6] = [0x6a, 0x24, 0xaa, 0x21, 0xa9, 0xed];
    let pos = coinbase.windows(MAGIC.len()).rposition(|w| w == MAGIC)?;
    let start = pos + MAGIC.len();
    let mut out = coinbase.to_vec();
    out[start..start + 32].copy_from_slice(commitment);
    Some(out)
}

/// The anchor-aware block root (design B, mirror of the pool's
/// `anchor_share_root`): split the full extranonce into [coinbase part |
/// anchor nonce (last 8 LE)], rebuild the coinbase with the recomputed
/// witness commitment, mutate the anchor, and fold the block tree.
/// Returns the root; the coinbase and mutated anchor stay pool-side
/// (the pool assembles a found block, the miner only needs the root).
/// None on a short extranonce or an unparseable coinbase/anchor.
pub fn anchor_share_root(
    coinbase_prefix: &[u8],
    coinbase_suffix: &[u8],
    full_extranonce: &[u8],
    delegation: &DecodedDelegation,
) -> Option<[u8; 32]> {
    if full_extranonce.len() < 8 {
        return None;
    }
    // The anchor nonce is the last 8 bytes of the full extranonce. The
    // coinbase commits the FULL extranonce (well-formed: the pool builds
    // the coinbase's scriptSig for the whole extranonce space, and the
    // standard merkle_root_from_path does the same), so the anchor nonce
    // appears in the coinbase's extranonce AND mutates the anchor tx; the
    // design-B reconstruction recomputes both. The coinbase part (the
    // bytes before the anchor nonce) stays 0 in anchor mode, so the anchor
    // nonce remains the miner's only degree of freedom.
    let anchor_nonce = &full_extranonce[full_extranonce.len() - 8..];
    let mut mutated_anchor = delegation.tx_bytes.clone();
    mutated_anchor[delegation.nonce_offset..delegation.nonce_offset + 8]
        .copy_from_slice(anchor_nonce);
    let mutated_txid = txid_of(&mutated_anchor)?;
    let mutated_wtxid = wtxid_of(&mutated_anchor);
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
    let mut coinbase = Vec::with_capacity(
        coinbase_prefix.len() + full_extranonce.len() + coinbase_suffix.len(),
    );
    coinbase.extend_from_slice(coinbase_prefix);
    coinbase.extend_from_slice(full_extranonce);
    coinbase.extend_from_slice(coinbase_suffix);
    let coinbase = replace_witness_commitment(&coinbase, &commitment)?;
    let coinbase_txid = txid_of(&coinbase)?;
    let txids: Vec<[u8; 32]> = delegation
        .txs
        .iter()
        .map(|b| txid_of(b).unwrap_or([0; 32]))
        .collect();
    Some(block_root(
        coinbase_txid,
        &txids,
        delegation.tx_index,
        mutated_txid,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use stratum_apps::stratum_core::bitcoin::absolute::LockTime;
    use stratum_apps::stratum_core::bitcoin::transaction::Version;
    use stratum_apps::stratum_core::bitcoin::{
        Amount, OutPoint, ScriptBuf, Sequence, TxIn, TxOut, Txid, WPubkeyHash,
        Witness,
    };

    /// The same fixture as pleblottery's delegation test: a join-shaped
    /// tx (2 inputs, 2 equal P2WPKH outputs, FLAG_NONCE memo anchor).
    fn join_tx(nonce: u64) -> Vec<u8> {
        let mut payload = vec![0x11u8; 32];
        payload.push(4); // FLAG_NONCE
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
                        &WPubkeyHash::from_byte_array([3; 20]),
                    ),
                },
                TxOut {
                    value: Amount::from_sat(50_000),
                    script_pubkey: ScriptBuf::new_p2wpkh(
                        &WPubkeyHash::from_byte_array([4; 20]),
                    ),
                },
                TxOut {
                    value: Amount::from_sat(0),
                    script_pubkey: ScriptBuf::from(spk),
                },
            ],
        };
        let b = consensus::serialize(&tx);
        b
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
                    &WPubkeyHash::from_byte_array([seed; 20]),
                ),
            }],
        };
        consensus::serialize(&tx)
    }

    fn coinbase_parts(extranonce: &[u8]) -> (Vec<u8>, Vec<u8>) {
        let mut script = b"height-and-pool-tag".to_vec();
        script.extend_from_slice(extranonce);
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
                        &WPubkeyHash::from_byte_array([7; 20]),
                    ),
                },
                TxOut {
                    value: Amount::from_sat(0),
                    script_pubkey: ScriptBuf::from(wc_spk),
                },
            ],
        };
        let full = consensus::serialize(&tx);
        let pos = full
            .windows(extranonce.len())
            .position(|w| w == extranonce)
            .expect("extranonce in the coinbase");
        (
            full[..pos].to_vec(),
            full[pos + extranonce.len()..].to_vec(),
        )
    }

    /// The delegation for the fixture above, as the pool would serve it.
    fn fixture_delegation() -> DecodedDelegation {
        let txs = vec![filler_tx(9), join_tx(0), filler_tx(8)];
        let tx_bytes = txs[1].clone();
        // The memo anchor is the last output and the nonce its last 8
        // bytes; the 4-byte locktime follows, so the nonce sits at
        // len - 12. The pool's detect_delegation walks the structure to
        // the same byte.
        let nonce_offset = tx_bytes.len() - 12;
        DecodedDelegation {
            template_id: 7,
            merkle_path: vec![],
            tx_index: 1,
            nonce_offset,
            tx_bytes,
            txs,
        }
    }

    /// CROSS-CRATE VECTOR: this exact root is asserted by pleblottery's
    /// delegation test too. A drift in either implementation fails one
    /// side. Regenerate only with a design change, never to silence a
    /// mismatch.
    const ANCHOR_ROOT_42: [u8; 32] = [
        0x5c, 0x3d, 0x2a, 0xdd, 0xe7, 0xe0, 0xc9, 0xe3, 0xc4, 0xa4, 0x60, 0xa9,
        0x1d, 0xf6, 0xee, 0x02, 0x50, 0xc5, 0x0b, 0x26, 0x21, 0xcf, 0x2e, 0xde,
        0xde, 0xe7, 0xd3, 0x26, 0x19, 0x7c, 0x33, 0x23,
    ];

    #[test]
    fn anchor_root_matches_the_pool_vector() {
        let d = fixture_delegation();
        // The coinbase commits the FULL extranonce (coinbase part + anchor
        // nonce), matching the pool's construction.
        let mut full_extranonce = b"pool-prefix".to_vec();
        full_extranonce.extend_from_slice(&42u64.to_le_bytes());
        let (prefix, suffix) = coinbase_parts(&full_extranonce);
        let root = anchor_share_root(&prefix, &suffix, &full_extranonce, &d)
            .expect("reconstruction succeeds");
        assert_eq!(
            root,
            ANCHOR_ROOT_42,
            "miner/pool anchor-root drift — root was {}",
            root.iter().map(|b| format!("{b:02x}")).collect::<String>()
        );
    }

    #[test]
    fn decode_rejects_malformed_base64() {
        let d = Delegation {
            template_id: 1,
            merkle_path: vec!["!!!".to_string()],
            tx_index: 0,
            nonce_offset: 0,
            tx_bytes: "AA==".to_string(),
            txs: vec![],
        };
        assert!(d.decode().is_none());
    }
}
