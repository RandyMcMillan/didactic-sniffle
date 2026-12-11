//! SV1→SV2 job translation core — the pure half of the bridge's
//! downstream phase (src/sv1_upstream.rs is the wire half). Everything
//! here is byte-level and unit-tested against constructed coinbases:
//! the SV2 server loop (next phase) composes these into NewTemplate /
//! SetNewPrevHash / SubmitSharesStandard handling.
//!
//! The SV1 coinbase arrives split around the extranonce:
//!   coinbase = coinb1 ‖ extranonce1 ‖ extranonce2 ‖ coinb2
//! coinb1 ends inside the input's scriptSig (it carries the script
//! length varint + the script prefix); coinb2 resumes after the
//! extranonce: script tail, sequence, outputs, locktime. The merkle
//! path uses txids (legacy serialization — no witness), matching how
//! pools build the commitment.

/// A parsed SV1 coinbase split: everything the SV2 NewTemplate needs
/// to hand the payout structure to a standard-job miner.
#[derive(Debug, PartialEq)]
pub struct CoinbaseSplit {
    /// coinb1 verbatim — the SV2 coinbase_prefix.
    pub prefix: Vec<u8>,
    /// The transaction outputs (the SV1 pool's payout structure).
    pub outputs: Vec<bitcoin::TxOut>,
    pub locktime: u32,
    /// Bytes of scriptSig still owed between the extranonce and the
    /// sequence (coinb2's leading script tail length).
    pub script_tail_len: usize,
}

fn read_varint(b: &[u8], pos: &mut usize) -> Option<u64> {
    let first = *b.get(*pos)?;
    *pos += 1;
    match first {
        0xfd => {
            let v = u16::from_le_bytes(b.get(*pos..*pos + 2)?.try_into().ok()?);
            *pos += 2;
            Some(v as u64)
        }
        0xfe => {
            let v = u32::from_le_bytes(b.get(*pos..*pos + 4)?.try_into().ok()?);
            *pos += 4;
            Some(v as u64)
        }
        0xff => {
            let v = u64::from_le_bytes(b.get(*pos..*pos + 8)?.try_into().ok()?);
            *pos += 8;
            Some(v)
        }
        v => Some(v as u64),
    }
}

fn hex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
        .collect()
}

/// Parse the SV1 coinb1/coinb2 pair given the total extranonce length
/// (extranonce1 bytes + extranonce2_size, from the subscribe result).
pub fn parse_coinbase_split(
    coinb1: &str,
    coinb2: &str,
    extranonce_total: usize,
) -> Option<CoinbaseSplit> {
    let b1 = hex(coinb1)?;
    let b2 = hex(coinb2)?;
    // Walk coinb1 to the scriptSig length: version(4) + input
    // count(1..) + prev txid(32) + vout(4), then the varint.
    let mut pos = 4;
    let n_in = read_varint(&b1, &mut pos)?;
    if n_in != 1 {
        return None; // a coinbase has exactly one input
    }
    pos += 32 + 4;
    let script_len = read_varint(&b1, &mut pos)? as usize;
    let script_in_b1 = b1.len().checked_sub(pos)?;
    // coinb2: [script tail][sequence(4)][outputs varint + outputs][locktime(4)]
    let script_tail_len =
        script_len.checked_sub(script_in_b1 + extranonce_total)?;
    if b2.len() < script_tail_len + 4 + 4 {
        return None;
    }
    let mut p = script_tail_len + 4; // skip the tail + sequence
    let n_out = read_varint(&b2, &mut p)?;
    let mut outputs = Vec::new();
    for _ in 0..n_out {
        // amount(8) + script len varint + script
        let start = p;
        let amount = u64::from_le_bytes(b2.get(p..p + 8)?.try_into().ok()?);
        p += 8;
        let slen = read_varint(&b2, &mut p)? as usize;
        let script =
            bitcoin::ScriptBuf::from_bytes(b2.get(p..p + slen)?.to_vec());
        p += slen;
        let _ = start;
        outputs.push(bitcoin::TxOut {
            value: bitcoin::Amount::from_sat(amount),
            script_pubkey: script,
        });
    }
    let locktime = u32::from_le_bytes(b2.get(p..p + 4)?.try_into().ok()?);
    Some(CoinbaseSplit {
        prefix: b1,
        outputs,
        locktime,
        script_tail_len,
    })
}

/// SV1 difficulty (pdiff) to the 32-byte big-endian target the SV2
/// SetTarget carries: target = floor(0xFFFF * 2^208 / d).
pub fn difficulty_to_target(d: f64) -> [u8; 32] {
    let diff1: f64 = 65535.0 * 2f64.powi(208);
    let t = diff1 / d.max(f64::MIN_POSITIVE);
    // Decompose the f64 into 32 big-endian bytes by repeated division
    // — exact while the quotient stays inside the mantissa, which it
    // does for every pool-realistic difficulty.
    let mut out = [0u8; 32];
    let mut rem = t;
    for i in (0..32).rev() {
        let q = (rem / 256.0).floor();
        out[i] = (rem - q * 256.0) as u8;
        rem = q;
    }
    out
}

/// SV1 notify prevhash (hex, big-endian display order) to the
/// internal little-endian byte order the SV2 prev_hash carries.
pub fn prevhash_to_internal(prevhash_hex: &str) -> Option<[u8; 32]> {
    let mut b = hex(prevhash_hex)?;
    if b.len() != 32 {
        return None;
    }
    b.reverse();
    let mut out = [0u8; 32];
    out.copy_from_slice(&b);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use bitcoin::consensus::Encodable;
    use bitcoin::hashes::Hash;

    /// Build a structurally real coinbase, split it the way an SV1
    /// pool would, and prove the parser recovers the outputs and
    /// locktime byte-exactly.
    #[test]
    fn coinbase_split_roundtrip() {
        let script_sig = vec![0x51u8; 40]; // 40-byte scriptSig
        let tx = bitcoin::Transaction {
            version: bitcoin::transaction::Version(2),
            lock_time: bitcoin::absolute::LockTime::from_height(9308).unwrap(),
            input: vec![bitcoin::TxIn {
                previous_output: bitcoin::OutPoint::null(),
                script_sig: bitcoin::ScriptBuf::from_bytes(script_sig),
                sequence: bitcoin::Sequence::MAX,
                witness: bitcoin::Witness::default(),
            }],
            output: vec![
                bitcoin::TxOut {
                    value: bitcoin::Amount::from_sat(50_0000_0000),
                    script_pubkey: bitcoin::ScriptBuf::new_op_return(b"anchor"),
                },
                bitcoin::TxOut {
                    value: bitcoin::Amount::from_sat(12_3456),
                    script_pubkey: bitcoin::ScriptBuf::new_p2wpkh(
                        &bitcoin::WPubkeyHash::from_byte_array([7u8; 20]),
                    ),
                },
            ],
        };
        let mut raw = Vec::new();
        tx.consensus_encode(&mut raw).unwrap();
        // Split: extranonce lives in the LAST 12 bytes of the
        // scriptSig; coinb1 ends right before it, coinb2 resumes
        // after it.
        // Header layout: version(4) + in-count(1) + prevout(36) +
        // script varint(1) = 42 bytes to script start.
        let script_start = 4 + 1 + 36 + 1;
        let en_total = 12;
        let cut1 = script_start + (40 - en_total);
        let coinb1 = &raw[..cut1];
        let coinb2 = &raw[cut1 + en_total..];
        let split = parse_coinbase_split(
            &coinb1
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>(),
            &coinb2
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>(),
            en_total,
        )
        .expect("parses");
        assert_eq!(split.prefix, coinb1);
        assert_eq!(split.outputs.len(), 2);
        assert_eq!(split.outputs[0].value.to_sat(), 50_0000_0000);
        assert_eq!(split.outputs[1].value.to_sat(), 12_3456);
        assert_eq!(split.outputs[1].script_pubkey, tx.output[1].script_pubkey);
        assert_eq!(split.locktime, 9308);
        assert_eq!(split.script_tail_len, 0);
    }

    #[test]
    fn difficulty_one_is_pdiff1() {
        let t = difficulty_to_target(1.0);
        // pdiff-1: 00..00FFFF followed by 26 zero bytes.
        assert_eq!(&t[..4], &[0, 0, 0, 0]);
        assert_eq!(&t[4..6], &[0xff, 0xff]);
        assert!(t[6..].iter().all(|&b| b == 0));
        // d=256 shifts the FFFF down one byte.
        let t256 = difficulty_to_target(256.0);
        assert_eq!(&t256[..5], &[0, 0, 0, 0, 0]);
        assert_eq!(&t256[5..7], &[0xff, 0xff]);
    }

    #[test]
    fn prevhash_reverses_into_internal_order() {
        let display =
            "d4ba827b1c5c5aede756a1d9cf75a709f61cc9b6d81b27e50000001200000000";
        let internal = prevhash_to_internal(display).unwrap();
        assert_eq!(internal[31], 0xd4);
        assert_eq!(internal[0], 0x00);
        assert!(prevhash_to_internal("abcd").is_none());
    }
}
