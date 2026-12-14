//! Real cryptography for the jobs pipeline (P2) — the replacements for
//! the toy's `DefaultHasher` stand-ins (SipHash is 64-bit and not
//! cryptographic; the toy's pubkeys were always `0x02`-prefixed, which
//! is wrong for half of all real keys, and its "signatures" ignored
//! DER and low-S entirely).
//!
//! Determinism rule: identical inputs produce identical bytes on every
//! run and every machine — the whole point of the payout/audit pipeline
//! is that both orchestrators compute the same anchors independently.

use bitcoin::amount::Amount;
use bitcoin::hashes::sha256;
use bitcoin::hashes::Hash;
use bitcoin::sighash::{EcdsaSighashType, LegacySighash, SighashCache};
use bitcoin::transaction::{Transaction, TxIn, TxOut};
use bitcoin::{OutPoint, Script, ScriptBuf, Sequence};
use secp256k1::{Message, PublicKey, Secp256k1, SecretKey};

/// Domain separator for the deterministic job keys: SHA256 over this
/// prefix plus the seed — reproducible everywhere, and obviously not
/// key material for anything else.
const KEY_DOMAIN: &[u8] = b"gnostr-pool:jobs:key:v1:";

/// A signing key pair for one job identity, deterministic from `seed`
/// (the caller derives the seed from pool state, e.g. the miner name
/// and the window — same state, same key, on both machines).
#[derive(Debug, Clone)]
pub struct JobKey {
    secret: SecretKey,
    public: PublicKey,
}

impl JobKey {
    pub fn from_seed(seed: &str) -> Self {
        let digest = sha256(&[KEY_DOMAIN, seed.as_bytes()].concat());
        let secret = SecretKey::from_slice(&digest)
            .expect("SHA256 output is within the secp256k1 group order with overwhelming probability");
        let secp = Secp256k1::new();
        let public = PublicKey::from_secret_key(&secp, &secret);
        Self { secret, public }
    }

    /// Wrap an existing secp256k1 secret key (e.g. a persisted payout key).
    pub fn from_secret(secret: SecretKey) -> Self {
        let public = PublicKey::from_secret_key(&Secp256k1::new(), &secret);
        Self { secret, public }
    }

    /// Compressed SEC encoding — 33 bytes, parity prefix 0x02/0x03
    /// (the toy hardcoded 0x02 and produced invalid keys half the time).
    pub fn public_key_compressed(&self) -> [u8; 33] {
        self.public.serialize()
    }

    /// ECDSA sign + DER encode. secp256k1's signer produces normalized
    /// low-S signatures by construction ( consensus requirement the toy
    /// did not model).
    pub fn sign_der(&self, digest: &[u8; 32]) -> Vec<u8> {
        let secp = Secp256k1::new();
        let msg = Message::from_digest(*digest);
        secp.sign_ecdsa(&msg, &self.secret).serialize_der().to_vec()
    }

    /// Verify a DER signature against this public key (used by tests
    /// and by the cross-check path on the peer orchestrator).
    pub fn verify_der(&self, digest: &[u8; 32], der: &[u8]) -> bool {
        let secp = Secp256k1::new();
        let Ok(sig) = secp256k1::ecdsa::Signature::from_der(der) else {
            return false;
        };
        secp.verify_ecdsa(&Message::from_digest(*digest), &sig, &self.public)
            .is_ok()
    }
}

/// Plain SHA-256, one place, so the pipeline never reaches for ad-hoc
/// hashers again.
pub fn sha256(data: &[u8]) -> [u8; 32] {
    sha256::Hash::hash(data).to_byte_array()
}

/// Which ECDSA sighash algorithm binds a payout leg. `All` is the
/// default for pool payouts; `Single` reproduces the CoinJoin-style
/// per-output binding from the toy — with its one-hash quirk modeled
/// by the real implementation, not by us.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SighashFlag {
    All,
    Single,
}

impl SighashFlag {
    fn ecdsa_type(self) -> EcdsaSighashType {
        match self {
            Self::All => EcdsaSighashType::All,
            Self::Single => EcdsaSighashType::Single,
        }
    }
}

/// The digest a miner signs for one payout leg: the legacy sighash of a
/// transaction with one input per participant (null prevouts in the
/// unsigned skeleton) and the payout output set. `All` binds every
/// output; `Single` binds only the output whose index equals the input
/// index — the CoinJoin per-output pairing from the toy.
///
/// Out-of-range indexes PANIC rather than reproduce the legacy
/// one-hash quirk (SIGHASH_SINGLE with input index >= output count
/// digests to the uint256 1): the quirk is consensus behavior of the
/// algorithm and stays pinned in the tests below via the raw cache,
/// but it is unreachable through this API by construction, not by
/// call-site discipline.
///
/// `script_pubkey` is the locking script of the input being spent — the
/// sighash commits to it; for the pool's legs this is the pool's
/// provisional input script and identical on both orchestrators.
pub fn payout_sighash(
    input_index: usize,
    num_inputs: usize,
    script_pubkey: &Script,
    outputs: &[TxOut],
    flag: SighashFlag,
) -> [u8; 32] {
    assert!(
        input_index < num_inputs,
        "input index {input_index} out of range for {num_inputs} inputs"
    );
    assert!(
        flag != SighashFlag::Single || input_index < outputs.len(),
        "SIGHASH_SINGLE input index {input_index} has no output to bind \
         ({} outputs)",
        outputs.len()
    );
    let tx = payout_tx(num_inputs, outputs);
    let cache = SighashCache::new(&tx);
    let ty = flag.ecdsa_type();
    let hash: LegacySighash = cache
        .legacy_signature_hash(input_index, script_pubkey, ty.to_u32())
        .expect("legacy sighash");
    hash.to_byte_array()
}

/// The unsigned skeleton the sighash is computed over: `num_inputs`
/// null prevouts, the payout outputs. Spending-relevant fields stay at
/// consensus defaults so the digest is stable across machines.
fn payout_tx(num_inputs: usize, outputs: &[TxOut]) -> Transaction {
    Transaction {
        version: bitcoin::transaction::Version::TWO,
        lock_time: bitcoin::locktime::absolute::LockTime::ZERO,
        input: (0..num_inputs.max(1))
            .map(|_| TxIn {
                previous_output: OutPoint::null(),
                script_sig: ScriptBuf::new(),
                sequence: Sequence::MAX,
                witness: bitcoin::Witness::default(),
            })
            .collect(),
        output: outputs.to_vec(),
    }
}

/// Convenience: a pay-to-pubkey-hash-style output is NOT what the pool
/// uses (payouts go to the miners' addresses), but for the sighash
/// tests and the cross-check path an amount+script pair is all we need.
pub fn payout_output(amount_sats: u64, spk: ScriptBuf) -> TxOut {
    TxOut {
        value: Amount::from_sat(amount_sats),
        script_pubkey: spk,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bitcoin::script::Builder;

    fn spk(tag: &str) -> ScriptBuf {
        let bytes: &bitcoin::script::PushBytes =
            tag.as_bytes().try_into().expect("tag fits pushdata");
        Builder::new().push_int(1).push_slice(bytes).into_script()
    }

    fn fixture_outputs() -> Vec<TxOut> {
        vec![
            payout_output(100_000, spk("alice")),
            payout_output(50_000, spk("bob")),
            payout_output(200_000, spk("charlie")),
        ]
    }

    #[test]
    fn key_derivation_is_deterministic() {
        let a = JobKey::from_seed("miner-1:window-7");
        let b = JobKey::from_seed("miner-1:window-7");
        let c = JobKey::from_seed("miner-2:window-7");
        assert_eq!(a.public_key_compressed(), b.public_key_compressed());
        assert_ne!(a.public_key_compressed(), c.public_key_compressed());
    }

    #[test]
    fn compressed_pubkey_has_real_parity_prefix() {
        // Across many seeds both 0x02 and 0x03 must appear — the toy's
        // always-0x02 encoding was invalid half the time.
        let mut seen02 = false;
        let mut seen03 = false;
        for i in 0..64 {
            let k = JobKey::from_seed(&format!("parity-probe-{i}"));
            match k.public_key_compressed()[0] {
                0x02 => seen02 = true,
                0x03 => seen03 = true,
                other => panic!("bad compressed prefix {other:#04x}"),
            }
        }
        assert!(seen02 && seen03, "both parity prefixes must occur");
    }

    #[test]
    fn sign_verify_roundtrip_and_der_low_s() {
        let key = JobKey::from_seed("roundtrip");
        let digest = sha256(b"payout digest");
        let der = key.sign_der(&digest);
        assert!(key.verify_der(&digest, &der));
        assert!(!key.verify_der(&sha256(b"other digest"), &der));
        // Consensus low-S: normalizing an already-low-S signature is a
        // no-op, so the bytes must be identical after normalize_s.
        let seq = secp256k1::ecdsa::Signature::from_der(&der).unwrap();
        let mut normalized = seq;
        normalized.normalize_s();
        assert_eq!(normalized.serialize_der(), seq.serialize_der());
    }

    #[test]
    fn sighash_is_deterministic_and_output_sensitive() {
        let spk_input = spk("pool-input");
        let outs = fixture_outputs();
        let n = outs.len();
        let h1 = payout_sighash(0, n, &spk_input, &outs, SighashFlag::All);
        let h2 = payout_sighash(0, n, &spk_input, &outs, SighashFlag::All);
        assert_eq!(h1, h2);

        let mut changed = outs.clone();
        changed[1] = payout_output(50_001, spk("bob"));
        let h3 = payout_sighash(0, n, &spk_input, &changed, SighashFlag::All);
        assert_ne!(h1, h3, "any output change must change the digest");

        let h_single =
            payout_sighash(1, n, &spk_input, &outs, SighashFlag::Single);
        assert_ne!(h1, h_single, "flag change must change the digest");
    }

    /// The raw legacy digest with NO range guard — test-only, so the
    /// SIGHASH_SINGLE hash-1 quirk stays pinned at the algorithm layer
    /// while `payout_sighash` rejects out-of-range indexes.
    fn raw_legacy_digest(
        input_index: usize,
        num_inputs: usize,
        spk: &Script,
        outs: &[TxOut],
        flag: SighashFlag,
    ) -> [u8; 32] {
        let tx = payout_tx(num_inputs, outs);
        SighashCache::new(&tx)
            .legacy_signature_hash(input_index, spk, flag.ecdsa_type().to_u32())
            .expect("legacy sighash")
            .to_byte_array()
    }

    #[test]
    fn sighash_single_quirk_index_beyond_outputs_is_one() {
        // The SIGHASH_SINGLE bug, locked in at the algorithm layer:
        // when the input index is >= the number of outputs, the legacy
        // digest is the uint256 1 — consensus behavior every
        // implementation must reproduce exactly. Four inputs, three
        // outputs, signing with input 3, through the RAW cache because
        // `payout_sighash` rejects this index (guard tests below).
        // rust-bitcoin represents the constant with the 1 in byte 0
        // (the C++ uint256 little-endian memory image), not the last
        // byte.
        let spk_input = spk("pool-input");
        let outs = fixture_outputs();
        let h = raw_legacy_digest(
            outs.len(),
            outs.len() + 1,
            &spk_input,
            &outs,
            SighashFlag::Single,
        );
        let mut one = [0u8; 32];
        one[0] = 1;
        assert_eq!(h, one);
    }

    #[test]
    #[should_panic(expected = "out of range")]
    fn payout_sighash_rejects_input_index_beyond_num_inputs() {
        let spk_input = spk("pool-input");
        let outs = fixture_outputs();
        let _ = payout_sighash(3, 3, &spk_input, &outs, SighashFlag::All);
    }

    #[test]
    #[should_panic(expected = "no output to bind")]
    fn payout_sighash_rejects_single_index_beyond_outputs() {
        // Four inputs, three outputs, Single with input 3: the legacy
        // hash-1 quirk is unreachable through the payout API.
        let spk_input = spk("pool-input");
        let outs = fixture_outputs();
        let _ = payout_sighash(
            outs.len(),
            outs.len() + 1,
            &spk_input,
            &outs,
            SighashFlag::Single,
        );
    }

    /// Visual proof run: the CoinJoin payout pipeline (keys, sighash,
    /// signature, quirk vector, audit anchor) exercised on EVERY
    /// network the pool boots — run with `cargo test -- --nocapture`
    /// to see the artifacts. The same state must produce the same
    /// bytes on regtest, custom signet and testnet5; the prints make
    /// the determinism checkable by eye, not just by assertion.
    #[test]
    fn coinjoin_visual_proofs_on_every_network() {
        for net in [
            crate::chain::ChainNet::Regtest,
            crate::chain::ChainNet::Signet,
            crate::chain::ChainNet::Testnet5,
        ] {
            let net_name = net.as_str();
            println!(
                "\n=== network: {net_name} (p2p {}, payout {}) ===",
                net.p2p_port(),
                net.payout_addr()
            );

            // Deterministic job key for a miner/window on this network.
            let miner = "miner-1";
            let window = 42u64;
            let key =
                JobKey::from_seed(&format!("{miner}:{window}:{net_name}"));
            let pubkey_hex: String = key
                .public_key_compressed()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            println!("key seed : {miner}:{window}:{net_name}");
            println!("pubkey   : {pubkey_hex}");

            // Payout legs: three participants, one input each.
            let spk_input = spk("pool-input");
            let outs = fixture_outputs();
            let index = 1usize;
            let all = payout_sighash(
                index,
                outs.len(),
                &spk_input,
                &outs,
                SighashFlag::All,
            );
            let single = payout_sighash(
                index,
                outs.len(),
                &spk_input,
                &outs,
                SighashFlag::Single,
            );
            println!("sighash All    [{}] : {}", index, hex(&all));
            println!("sighash Single [{}] : {}", index, hex(&single));

            // Sign the SINGLE digest the CoinJoin way and show the DER.
            let sig = key.sign_der(&single);
            println!("signature DER   : {}", hex(&sig));
            println!("verify          : {}", key.verify_der(&single, &sig));

            // The quirk vector, per network (raw cache — the payout
            // API rejects this index by construction).
            let quirk = raw_legacy_digest(
                outs.len(),
                outs.len() + 1,
                &spk_input,
                &outs,
                SighashFlag::Single,
            );
            println!("quirk (i>=outs) : {}", hex(&quirk));

            // The audit anchor payload this window would carry.
            let payload = format!(
                "{{\"w\":{window},\"tip\":\"{net_name}:4726\",\"n\":{}}}",
                outs.len()
            );
            println!("anchor payload  : {payload}");
            println!(
                "anchor size     : {}/{} bytes",
                payload.len(),
                crate::jobs::MAX_OP_RETURN_PAYLOAD
            );
            assert!(payload.len() <= crate::jobs::MAX_OP_RETURN_PAYLOAD);
        }
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }
}
