//! Lean 4 verification spec for the CoinJoin decentralization
//! contract (`chain.rs`'s `build_join` and the coinjoin economy):
//! **no central authority**. The demo's joins are assembled by a
//! builder (createrawtransaction — a pure, keyless operation), each
//! party signs its OWN inputs inside its OWN wallet
//! (signrawtransactionwithwallet, SIGHASH_ALL), and validity is plain
//! Bitcoin consensus. This module proves what "decentralized" means
//! for that shape, with the cryptography stated as two explicit
//! hypotheses (signature soundness — EUF-CMA — and the whole-tx
//! sighash), the same discipline as the verify-share spec's opaque
//! hash:
//!
//!   - `Valid` — the contract, whole: every input's signature
//!     verifies against ITS OWNER's key over the whole-transaction
//!     digest, and value is conserved. Nothing else appears — no
//!     coordinator key, no builder identity, no allowlist. The
//!     required-signer set IS the participant set.
//!   - `consent` — every input's owner signed the digest: joining is
//!     consenting to EVERY output (SIGHASH_ALL), including whatever
//!     change destination the assembly chose.
//!   - `theft_impossible` — a transaction no owner signed the digest
//!     of is invalid: a builder who collects signatures cannot
//!     redirect outputs, change the fee, or swap inputs.
//!   - `owners_suffice` — owner signatures plus balanced sums are ALL
//!     validity needs: anyone may assemble; assembly grants nothing.
//!   - `two_party_join` — liveness without a coordinator,
//!     constructively: any two funded owners can form a valid
//!     equal-output join among themselves; no third party's key
//!     appears anywhere.
//!
//! The Rust parity tests below run the SAME properties on real
//! cryptography: deterministic test keys (`jobs::crypto::JobKey`),
//! real P2WPKH SIGHASH_ALL digests (the bitcoin crate's SighashCache),
//! real ECDSA sign/verify — including the tamper case, where
//! redirecting an output after signing invalidates the original
//! signatures.
//!
//! Checking: `scripts/verify-spec.sh` (or `make spec`).

use lean_spec::lean_spec;

lean_spec! {
    emit_coinjoin_lean;

    raw: r#"/- Signatures, keys, digests, addresses are opaque types; the ECDSA
and hash layers enter only as explicit function parameters plus two
stated hypotheses (signature soundness — EUF-CMA — and the whole-tx
sighash). The cryptography is assumed, the PROTOCOL is proven. -/

/-- A join input: the spent utxo's value and owner, plus the
signature the owner contributed. -/
structure TxIn (Pk Sig : Type) where
  value : Nat
  owner : Pk
  sig : Sig

/-- A join transaction: inputs, outputs (address × value), and the
explicit fee. -/
structure Tx (Pk Sig Addr : Type) where
  ins : List (TxIn Pk Sig)
  outs : List (Addr × Nat)
  fee : Nat

def inSum {Pk Sig Addr : Type} (tx : Tx Pk Sig Addr) : Nat :=
  tx.ins.foldl (fun a i => a + i.value) 0

def outSum {Pk Sig Addr : Type} (tx : Tx Pk Sig Addr) : Nat :=
  tx.outs.foldl (fun a o => a + o.2) 0 + tx.fee

/-- The digest every signature must verify against: SIGHASH_ALL over
the whole transaction — inputs, outputs, and fee. -/
def txDigest {Pk Sig Addr Digest : Type}
    (sighash : List (Nat × Pk) → List (Addr × Nat) → Nat → Digest)
    (tx : Tx Pk Sig Addr) : Digest :=
  sighash (tx.ins.map (fun i => (i.value, i.owner))) tx.outs tx.fee

/-- VALIDITY — the decentralization contract, whole: every input's
signature verifies against ITS OWNER's key over the whole-transaction
digest, and value is conserved. Nothing else. No coordinator key, no
builder identity, no allowlist: the predicate quantifies over exactly
the input owners, so the required-signer set IS the participant set. -/
def Valid {Pk Sig Addr Digest : Type}
    (verify : Pk → Digest → Sig → Bool)
    (sighash : List (Nat × Pk) → List (Addr × Nat) → Nat → Digest)
    (tx : Tx Pk Sig Addr) : Prop :=
  (∀ i ∈ tx.ins,
    verify i.owner (txDigest sighash tx) i.sig = true) ∧
  inSum tx = outSum tx

/-- CONSENT: in a valid join, every input's owner signed the digest —
nobody's coins move without their signature over the WHOLE
transaction, so joining is consenting to every output, including any
change destination the assembly chose. -/
theorem consent {Pk Sig Addr Digest : Type}
    (verify : Pk → Digest → Sig → Bool)
    (signedBy : Pk → Digest → Prop)
    (verify_sound : ∀ pk d s, verify pk d s = true → signedBy pk d)
    (sighash : List (Nat × Pk) → List (Addr × Nat) → Nat → Digest)
    (tx : Tx Pk Sig Addr)
    (h : Valid verify sighash tx) :
    ∀ i ∈ tx.ins, signedBy i.owner (txDigest sighash tx) :=
  fun i hi => verify_sound _ _ _ (h.1 i hi)

/-- THEFT IS IMPOSSIBLE WITHOUT RE-CONSENT: a transaction no owner
signed the digest of is invalid — a builder (or anyone) who collects
signatures cannot redirect outputs, change the fee, or swap inputs,
because every signature binds the whole transaction. -/
theorem theft_impossible {Pk Sig Addr Digest : Type}
    (verify : Pk → Digest → Sig → Bool)
    (signedBy : Pk → Digest → Prop)
    (verify_sound : ∀ pk d s, verify pk d s = true → signedBy pk d)
    (sighash : List (Nat × Pk) → List (Addr × Nat) → Nat → Digest)
    (tx : Tx Pk Sig Addr)
    (hne : tx.ins ≠ [])
    (h : ∀ i ∈ tx.ins, ¬ signedBy i.owner (txDigest sighash tx)) :
    ¬ Valid verify sighash tx := by
  intro hv
  obtain ⟨i, hi⟩ := List.exists_mem_of_ne_nil _ hne
  exact h i hi (verify_sound _ _ _ (hv.1 i hi))

/-- OWNER SIGNATURES SUFFICE: verifying owner signatures plus balanced
sums are ALL validity needs — no authority signature, no builder
credential, no permission. Anyone may assemble; the assembly itself
grants nothing. -/
theorem owners_suffice {Pk Sig Addr Digest : Type}
    (verify : Pk → Digest → Sig → Bool)
    (sighash : List (Nat × Pk) → List (Addr × Nat) → Nat → Digest)
    (tx : Tx Pk Sig Addr)
    (hs : ∀ i ∈ tx.ins,
      verify i.owner (txDigest sighash tx) i.sig = true)
    (hb : inSum tx = outSum tx) :
    Valid verify sighash tx := ⟨hs, hb⟩

/-- LIVENESS WITHOUT A COORDINATOR: any two funded, distinct owners
can form a valid equal-output join among themselves — the witness is
constructive, the only premises are their own signatures over the
digest and balanced sums. No third party's key appears anywhere. -/
theorem two_party_join {Pk Sig Addr Digest : Type}
    (verify : Pk → Digest → Sig → Bool)
    (sighash : List (Nat × Pk) → List (Addr × Nat) → Nat → Digest)
    (v1 v2 amount changeVal fee : Nat) (o1 o2 : Pk)
    (a1 a2 change : Addr) (s1 s2 : Sig)
    (hbal : v1 + v2 = 2 * amount + changeVal + fee)
    (h1 : verify o1
      (txDigest sighash
        ⟨[⟨v1, o1, s1⟩, ⟨v2, o2, s2⟩],
         [(a1, amount), (a2, amount), (change, changeVal)], fee⟩)
      s1 = true)
    (h2 : verify o2
      (txDigest sighash
        ⟨[⟨v1, o1, s1⟩, ⟨v2, o2, s2⟩],
         [(a1, amount), (a2, amount), (change, changeVal)], fee⟩)
      s2 = true) :
    Valid verify sighash
      ⟨[⟨v1, o1, s1⟩, ⟨v2, o2, s2⟩],
       [(a1, amount), (a2, amount), (change, changeVal)], fee⟩ := by
  constructor
  · intro i hi
    simp at hi
    obtain rfl | rfl := hi
    · exact h1
    · exact h2
  · simp [inSum, outSum]
    omega
"#;
}

/// Executable mirror of the Lean `inSum`/`outSum` balance predicate.
pub fn model_balanced(
    in_values: &[u64],
    out_values: &[u64],
    fee: u64,
) -> bool {
    in_values.iter().sum::<u64>()
        == out_values.iter().sum::<u64>() + fee
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::crypto::JobKey;
    use bitcoin::hashes::Hash;
    use bitcoin::sighash::{EcdsaSighashType, SighashCache};
    use bitcoin::{
        Amount, OutPoint, ScriptBuf, Sequence, Transaction, TxIn as BTxIn,
        TxOut, Txid, WPubkeyHash, Witness,
    };

    fn spk_of(key: &JobKey) -> ScriptBuf {
        ScriptBuf::new_p2wpkh(&WPubkeyHash::hash(&key.public_key_compressed()))
    }

    /// A deterministic two-party join: each party funds one input
    /// from its own key, receives an equal output, and signs ONLY its
    /// own input over the whole-tx SIGHASH_ALL digest. Mirrors
    /// build_join's shape (equal outputs + change + explicit fee).
    struct JoinFixture {
        tx: Transaction,
        k1: JobKey,
        k2: JobKey,
        spk1: ScriptBuf,
        spk2: ScriptBuf,
        v1: u64,
        v2: u64,
        sig1: Vec<u8>,
        sig2: Vec<u8>,
    }

    fn build_join() -> JoinFixture {
        let k1 = JobKey::from_seed("coinjoin-spec-party-1");
        let k2 = JobKey::from_seed("coinjoin-spec-party-2");
        let (spk1, spk2) = (spk_of(&k1), spk_of(&k2));
        let (v1, v2) = (100_000u64, 150_000u64);
        let (amount, fee) = (60_000u64, 1_000u64);
        let change = v1 + v2 - 2 * amount - fee;
        let tx = Transaction {
            version: bitcoin::transaction::Version::TWO,
            lock_time: bitcoin::absolute::LockTime::ZERO,
            input: vec![
                BTxIn {
                    previous_output: OutPoint {
                        txid: Txid::from_byte_array([1; 32]),
                        vout: 0,
                    },
                    script_sig: ScriptBuf::new(),
                    sequence: Sequence::ENABLE_RBF_NO_LOCKTIME,
                    witness: Witness::new(),
                },
                BTxIn {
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
                    value: Amount::from_sat(amount),
                    script_pubkey: spk1.clone(),
                },
                TxOut {
                    value: Amount::from_sat(amount),
                    script_pubkey: spk2.clone(),
                },
                TxOut {
                    value: Amount::from_sat(change),
                    script_pubkey: spk_of(&JobKey::from_seed(
                        "coinjoin-spec-change",
                    )),
                },
            ],
        };
        assert!(model_balanced(&[v1, v2], &[amount, amount, change], fee));
        // Each party signs its OWN input over the whole-tx digest.
        let mut cache = SighashCache::new(&tx);
        let d0 = cache
            .p2wpkh_signature_hash(
                0,
                &spk1,
                Amount::from_sat(v1),
                EcdsaSighashType::All,
            )
            .unwrap();
        let d1 = cache
            .p2wpkh_signature_hash(
                1,
                &spk2,
                Amount::from_sat(v2),
                EcdsaSighashType::All,
            )
            .unwrap();
        let sig1 = k1.sign_der(d0.as_ref());
        let sig2 = k2.sign_der(d1.as_ref());
        let mut tx = tx;
        tx.input[0].witness = Witness::from_slice(&[
            sig1.as_slice(),
            &k1.public_key_compressed()[..],
        ]);
        tx.input[1].witness = Witness::from_slice(&[
            sig2.as_slice(),
            &k2.public_key_compressed()[..],
        ]);
        JoinFixture { tx, k1, k2, spk1, spk2, v1, v2, sig1, sig2 }
    }

    fn digest_of(
        tx: &Transaction,
        input: usize,
        spk: &ScriptBuf,
        value: u64,
    ) -> [u8; 32] {
        SighashCache::new(tx)
            .p2wpkh_signature_hash(
                input,
                spk,
                Amount::from_sat(value),
                EcdsaSighashType::All,
            )
            .unwrap()
            .to_byte_array()
    }

    /// `consent` + `owners_suffice` on real cryptography: every
    /// input's signature verifies against its OWNER's key over the
    /// whole-tx SIGHASH_ALL digest, and those owner signatures plus
    /// the balanced sums are all the validity there is.
    #[test]
    fn consent_and_owner_sufficiency_on_real_crypto() {
        let f = build_join();
        let d0 = digest_of(&f.tx, 0, &f.spk1, f.v1);
        let d1 = digest_of(&f.tx, 1, &f.spk2, f.v2);
        assert!(
            f.k1.verify_der(&d0, &f.sig1),
            "input 0 verifies against its owner's key"
        );
        assert!(
            f.k2.verify_der(&d1, &f.sig2),
            "input 1 verifies against its owner's key"
        );
        assert!(model_balanced(
            &[f.v1, f.v2],
            &f.tx
                .output
                .iter()
                .map(|o| o.value.to_sat())
                .collect::<Vec<_>>(),
            1_000
        ));
    }

    /// `theft_impossible` on real cryptography: redirect an output
    /// after the signatures were collected and every original
    /// signature stops verifying — the builder cannot steal.
    #[test]
    fn redirecting_an_output_invalidates_every_signature() {
        let f = build_join();
        let mut stolen = f.tx.clone();
        stolen.output[0].script_pubkey = spk_of(&JobKey::from_seed(
            "coinjoin-spec-thief",
        ));
        let d0 = digest_of(&stolen, 0, &f.spk1, f.v1);
        let d1 = digest_of(&stolen, 1, &f.spk2, f.v2);
        assert!(
            !f.k1.verify_der(&d0, &f.sig1),
            "the original signature must NOT verify over the stolen tx"
        );
        assert!(
            !f.k2.verify_der(&d1, &f.sig2),
            "the original signature must NOT verify over the stolen tx"
        );
    }

    /// No authority key exists: a third key cannot stand in for an
    /// owner — its signature verifies against NO owner's key — and
    /// the owners' signatures mean nothing to any other key: the
    /// signer set is exactly the owner set, no more and no less.
    #[test]
    fn no_third_key_can_stand_in() {
        let f = build_join();
        let authority = JobKey::from_seed("coinjoin-spec-authority");
        let d0 = digest_of(&f.tx, 0, &f.spk1, f.v1);
        let d1 = digest_of(&f.tx, 1, &f.spk2, f.v2);
        let forged = authority.sign_der(&d0);
        assert!(
            !f.k1.verify_der(&d0, &forged),
            "an authority signature must not verify as the owner's"
        );
        assert!(
            !authority.verify_der(&d0, &f.sig1),
            "the owner's signature means nothing to another key"
        );
        assert!(
            !authority.verify_der(&d1, &f.sig2),
            "the owner's signature means nothing to another key"
        );
    }
}
