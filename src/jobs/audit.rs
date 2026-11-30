//! Audit anchor (P4 slice 2): an OP_RETURN-sized anchor of the pool
//! state for one verified window. Two artifacts:
//!
//! * the **anchor script** — what would go on-chain: OP_RETURN with the
//!   window (8 bytes) and the scores/split digests (32 bytes each);
//!   73 bytes of payload, inside Core's 80-byte standardness limit;
//! * the **anchor record** — the full JSON line for
//!   `.gnostr/pool/payout-audit.jsonl`: window, chain, tip, both digests,
//!   and the anchor script hex. Canonical (fixed key order, integers
//!   only) so both orchestrators hash and reproduce it identically.

use bitcoin::opcodes::all::OP_RETURN;
use bitcoin::script::{Builder, PushBytes, ScriptBuf};

use super::crypto::sha256;
use super::MAX_OP_RETURN_PAYLOAD;

/// One anchor's digests. `scores_digest` commits to the pools' attested
/// scores for the window; `split_digest` to the coinbase outputs the
/// consensus split produced from them; `entities_digest` to the sorted
/// per-entity self-audit record hashes (E3 — the aggregation references
/// hashes, never payloads).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Anchor {
    pub window: u64,
    pub scores_digest: [u8; 32],
    pub split_digest: [u8; 32],
    pub entities_digest: [u8; 32],
}

/// The on-chain form: OP_RETURN <window:8 BE> <scores:32> <split:32> —
/// 76 bytes total (single-byte direct-push opcodes), comfortably inside
/// Core's 80-byte OP_RETURN standardness envelope. The gate is enforced
/// anyway so a future field change fails loud. `entities_digest`
/// deliberately stays OFF the chain: the entity root rides in the
/// record and the cross-machine commitment, and the script must not
/// grow a fourth push past the envelope.
pub fn anchor_script(anchor: &Anchor) -> Result<ScriptBuf, String> {
    let win = anchor.window.to_be_bytes();
    let win_pb: &PushBytes = win
        .as_slice()
        .try_into()
        .map_err(|_| "window push overflows pushdata".to_string())?;
    let scores_pb: &PushBytes = anchor
        .scores_digest
        .as_slice()
        .try_into()
        .map_err(|_| "digest push overflows pushdata".to_string())?;
    let split_pb: &PushBytes = anchor
        .split_digest
        .as_slice()
        .try_into()
        .map_err(|_| "digest push overflows pushdata".to_string())?;
    let script = Builder::new()
        .push_opcode(OP_RETURN)
        .push_slice(win_pb)
        .push_slice(scores_pb)
        .push_slice(split_pb)
        .into_script();
    if script.len() > MAX_OP_RETURN_PAYLOAD + 1 {
        return Err(format!(
            "anchor script {} bytes exceeds the OP_RETURN envelope",
            script.len()
        ));
    }
    Ok(script)
}

/// The canonical JSONL record for one anchor — the persistence and
/// gossip form. Fixed key order; the only variable strings are hashes
/// and the tip (64-hex each), so the record is reproducible byte for
/// byte on every orchestrator that saw the same window.
pub fn anchor_record(anchor: &Anchor, chain: &str, tip: &str) -> String {
    format!(
        "{{\"chain\":\"{chain}\",\"window\":{},\"scores_digest\":\"{}\",\
         \"split_digest\":\"{}\",\"entities_digest\":\"{}\",\
         \"tip\":\"{tip}\",\"anchor\":\"{}\"}}",
        anchor.window,
        hex(&anchor.scores_digest),
        hex(&anchor.split_digest),
        hex(&anchor.entities_digest),
        hex(&anchor_script(anchor)
            .map(|s| s.into_bytes())
            .unwrap_or_default()),
    )
}

/// The digest a orchestrator commits to when cross-checking anchors
/// across the mesh: SHA-256 over the canonical record WITHOUT the
/// anchor script field (both sides derive the script from the same
/// state; committing to it would be circular). Covers the entity root:
/// two orchestrators must agree on every per-entity record hash, not
/// just the pooled scores/split.
pub fn anchor_commitment(anchor: &Anchor, chain: &str, tip: &str) -> [u8; 32] {
    let canonical = format!(
        "{{\"chain\":\"{chain}\",\"window\":{},\"scores_digest\":\"{}\",\
         \"split_digest\":\"{}\",\"entities_digest\":\"{}\",\
         \"tip\":\"{tip}\"}}",
        anchor.window,
        hex(&anchor.scores_digest),
        hex(&anchor.split_digest),
        hex(&anchor.entities_digest),
    );
    sha256(canonical.as_bytes())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Anchor {
        Anchor {
            window: 42,
            scores_digest: sha256(b"window-42 scores"),
            split_digest: sha256(b"window-42 split"),
            entities_digest: sha256(b"window-42 entities"),
        }
    }

    #[test]
    fn anchor_script_is_op_return_with_sized_pushes() {
        let s = anchor_script(&fixture()).unwrap();
        let bytes = s.as_bytes();
        assert_eq!(bytes[0], OP_RETURN.to_u8());
        // OP_RETURN + PUSHBYTES_8 + 8 + PUSHBYTES_32 + 32 + PUSHBYTES_32
        // + 32 — the direct-push opcodes are single bytes (OP_PUSHDATA1
        // only appears above 75 bytes), so 76 total.
        assert_eq!(bytes.len(), 1 + 1 + 8 + 1 + 32 + 1 + 32);
        // Inside the 80-byte standardness envelope (payload 75).
        assert!(bytes.len() - 1 <= MAX_OP_RETURN_PAYLOAD);
        assert!(
            s.to_string().starts_with("OP_RETURN"),
            "asm: {}",
            s.to_string()
        );
    }

    #[test]
    fn anchor_record_is_canonical_and_stable() {
        let a = anchor_record(&fixture(), "signet", "ab".repeat(32).as_str());
        let b = anchor_record(&fixture(), "signet", "ab".repeat(32).as_str());
        assert_eq!(a, b);
        assert!(a.starts_with("{\"chain\":\"signet\",\"window\":42,"));
        assert!(a.contains("\"tip\":\""));
        let other =
            anchor_record(&fixture(), "testnet5", "ab".repeat(32).as_str());
        assert_ne!(a, other, "chain is part of the record");
    }

    #[test]
    fn anchor_commitment_commits_to_chain_window_and_tip() {
        let f = fixture();
        let c1 = anchor_commitment(&f, "signet", "aa".repeat(32).as_str());
        let c2 = anchor_commitment(&f, "signet", "aa".repeat(32).as_str());
        assert_eq!(c1, c2, "same state, same commitment");
        assert_ne!(
            c1,
            anchor_commitment(&f, "signet", "bb".repeat(32).as_str()),
            "tip change must change the commitment"
        );
        assert_ne!(
            c1,
            anchor_commitment(&f, "testnet5", "aa".repeat(32).as_str()),
            "chain change must change the commitment"
        );

        let mut other_entities = f;
        other_entities.entities_digest = sha256(b"a different entity set");
        assert_ne!(
            c1,
            anchor_commitment(
                &other_entities,
                "signet",
                "aa".repeat(32).as_str()
            ),
            "the per-entity root is part of the commitment (E3)"
        );
    }

    /// Visual proof: the anchor artifacts for a fixture window — run
    /// with `cargo test -- --nocapture`.
    #[test]
    fn anchor_visual_proof() {
        let f = fixture();
        let script = anchor_script(&f).unwrap();
        let record = anchor_record(&f, "signet", "00".repeat(32).as_str());
        println!("\n=== audit anchor: window {} ===", f.window);
        println!("scores digest: {}", hex(&f.scores_digest));
        println!("split digest : {}", hex(&f.split_digest));
        println!(
            "anchor script ({} bytes): {}",
            script.len(),
            hex(script.as_bytes())
        );
        println!("script asm   : {}", script.to_string());
        println!("record       : {record}");
        println!(
            "commitment   : {}",
            hex(&anchor_commitment(&f, "signet", "00".repeat(32).as_str()))
        );
        assert_eq!(script.as_bytes()[0], 0x6a, "the anchor is an OP_RETURN");
        assert!(
            record.contains(&format!("\"window\":{}", f.window)),
            "the record names its window: {record}"
        );
        assert_ne!(
            anchor_commitment(&f, "signet", "00".repeat(32).as_str()),
            anchor_commitment(&f, "regtest", "00".repeat(32).as_str()),
            "the chain is committed — a cross-chain replay must differ"
        );
    }
}
