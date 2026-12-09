//! Lean 4 verification spec for the CoinJoin decentralization
//! contract (`chain.rs`'s `build_join` and the coinjoin economy):
//! **no central authority**. The construction is SIGHASH_SINGLE:
//! each party signs its OWN input inside its OWN wallet
//! (`signrawtransactionwithwallet ... "SINGLE"`), and that signature
//! commits to the shared input set plus the output AT THE SAME INDEX
//! — the party's own equal output — and nothing else. The pool's
//! role is pure assembly: collect the signed legs, order the outputs
//! so party i's equal output sits at input i's index, append the
//! zero-value OP_RETURN anchor, and mine the block. There is no
//! coordinator output and no change: the excess (inputs − equal
//! outputs) is the transaction fee, collected by the block producer
//! through the coinbase. This module proves what "decentralized"
//! means for that shape, with the cryptography stated as two explicit
//! hypotheses (signature soundness — EUF-CMA — and the per-leg
//! sighash), the same discipline as the verify-share spec's opaque
//! hash:
//!
//!   - `Valid` — the contract, whole: inputs pair with outputs by
//!     index (the zip IS the SINGLE alignment), every input's
//!     signature verifies against ITS OWNER's key over ITS leg's
//!     digest, and value is conserved. Nothing else appears — no
//!     coordinator key, no builder identity, no allowlist. The
//!     required-signer set IS the participant set.
//!   - `consent` — every input's owner signed ITS leg: joining is
//!     consenting to the input set and to the signer's own output,
//!     exactly — no more (SINGLE commits to no other output), no
//!     less.
//!   - `theft_impossible` — a non-empty join whose legs no owners
//!     signed is invalid: the builder cannot redirect any party's
//!     output, reorder outputs, or swap inputs without that party's
//!     signature failing.
//!   - `owners_suffice` — owner signatures plus the index alignment
//!     and balanced sums are ALL validity needs: anyone may assemble;
//!     the assembly itself grants nothing.
//!   - `two_party_join` — liveness without a coordinator,
//!     constructively: any two funded owners can form a valid
//!     equal-output join among themselves; no third party's key
//!     appears anywhere.
//!   - `zero_tail_irrelevant` — the anchor is free: appending
//!     zero-value outputs past the legs (the memo anchor's home)
//!     preserves validity, so memo bytes can carry anything without
//!     touching a single signature.
//!
//! The Rust parity tests below run the SAME properties on real
//! cryptography: deterministic test keys (`jobs::crypto::JobKey`),
//! real P2WPKH SIGHASH_SINGLE digests (the bitcoin crate's
//! SighashCache), real ECDSA sign/verify — including the per-leg
//! isolation case: tampering with one party's output invalidates
//! THAT party's signature and leaves every other signature valid.
//!
//! Checking: `scripts/verify-spec.sh` (or `make spec`).

use lean_spec::lean_spec;

lean_spec! {
    emit_coinjoin_lean;

    raw: r#"/- Signatures, keys, digests, addresses are opaque types; the ECDSA
and hash layers enter only as explicit function parameters plus two
stated hypotheses (signature soundness — EUF-CMA — and the per-leg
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

/-- The per-leg digest — SIGHASH_SINGLE semantics: the digest that
signer i signs commits to the shared INPUT SET and to the output AT
INPUT i's INDEX — nothing else. The pool's assembly grants nothing
beyond pairing signed legs in index order. -/
def legDigest {Pk Sig Addr Digest : Type}
    (sighash : List (Nat × Pk) → Addr × Nat → Digest)
    (tx : Tx Pk Sig Addr) (out : Addr × Nat) : Digest :=
  sighash (tx.ins.map (fun i => (i.value, i.owner))) out

/-- VALIDITY — the decentralization contract, whole: every input i
(paired with output i by the zip — that pairing IS the SINGLE index
alignment) carries its OWNER's signature over that leg's digest,
every input HAS its output (no orphan inputs), and value is
conserved. Nothing else. No coordinator key, no builder identity, no
allowlist: the predicate quantifies over exactly the input owners,
so the required-signer set IS the participant set. -/
def Valid {Pk Sig Addr Digest : Type}
    (verify : Pk → Digest → Sig → Bool)
    (sighash : List (Nat × Pk) → Addr × Nat → Digest)
    (tx : Tx Pk Sig Addr) : Prop :=
  tx.ins.length ≤ tx.outs.length ∧
  (∀ p ∈ tx.ins.zip tx.outs,
    verify p.1.owner (legDigest sighash tx p.2) p.1.sig = true) ∧
  inSum tx = outSum tx

/-- CONSENT, per leg: in a valid join, every input's owner signed the
digest of their own leg — the shared input set plus their own equal
output, exactly. SINGLE commits to no other output: nobody consents
to (or is liable for) anyone else's leg. -/
theorem consent {Pk Sig Addr Digest : Type}
    (verify : Pk → Digest → Sig → Bool)
    (signedBy : Pk → Digest → Prop)
    (verify_sound : ∀ pk d s, verify pk d s = true → signedBy pk d)
    (sighash : List (Nat × Pk) → Addr × Nat → Digest)
    (tx : Tx Pk Sig Addr)
    (h : Valid verify sighash tx) :
    ∀ p ∈ tx.ins.zip tx.outs,
      signedBy p.1.owner (legDigest sighash tx p.2) :=
  fun p hp => verify_sound _ _ _ (h.2.1 p hp)

/-- THEFT IS IMPOSSIBLE WITHOUT THE OWNER'S RE-SIGNATURE: a non-empty
join whose legs no owners signed is invalid — a builder who collects
signatures cannot redirect any party's output, reorder outputs, or
swap inputs, because each leg's signature binds exactly the input
set and that party's own output at its index. -/
theorem theft_impossible {Pk Sig Addr Digest : Type}
    (verify : Pk → Digest → Sig → Bool)
    (signedBy : Pk → Digest → Prop)
    (verify_sound : ∀ pk d s, verify pk d s = true → signedBy pk d)
    (sighash : List (Nat × Pk) → Addr × Nat → Digest)
    (tx : Tx Pk Sig Addr)
    (hne : tx.ins.zip tx.outs ≠ [])
    (h : ∀ p ∈ tx.ins.zip tx.outs,
      ¬ signedBy p.1.owner (legDigest sighash tx p.2)) :
    ¬ Valid verify sighash tx := by
  intro hv
  obtain ⟨p, hp⟩ := List.exists_mem_of_ne_nil _ hne
  exact h p hp (verify_sound _ _ _ (hv.2.1 p hp))

/-- OWNER SIGNATURES SUFFICE: verifying owner signatures plus the
index alignment and balanced sums are ALL validity needs — no
authority signature, no builder credential, no permission. Anyone
may assemble; the assembly itself grants nothing. -/
theorem owners_suffice {Pk Sig Addr Digest : Type}
    (verify : Pk → Digest → Sig → Bool)
    (sighash : List (Nat × Pk) → Addr × Nat → Digest)
    (tx : Tx Pk Sig Addr)
    (hlen : tx.ins.length ≤ tx.outs.length)
    (hs : ∀ p ∈ tx.ins.zip tx.outs,
      verify p.1.owner (legDigest sighash tx p.2) p.1.sig = true)
    (hb : inSum tx = outSum tx) :
    Valid verify sighash tx := ⟨hlen, hs, hb⟩

/-- LIVENESS WITHOUT A COORDINATOR: any two funded, distinct owners
can form a valid equal-output join among themselves — the witness is
constructive, the only premises are their own signatures over their
own legs and balanced sums. No third party's key appears anywhere. -/
theorem two_party_join {Pk Sig Addr Digest : Type}
    (verify : Pk → Digest → Sig → Bool)
    (sighash : List (Nat × Pk) → Addr × Nat → Digest)
    (v1 v2 amount fee : Nat) (o1 o2 : Pk)
    (a1 a2 : Addr) (s1 s2 : Sig)
    (hbal : v1 + v2 = 2 * amount + fee)
    (h1 : verify o1
      (legDigest sighash
        ⟨[⟨v1, o1, s1⟩, ⟨v2, o2, s2⟩],
         [(a1, amount), (a2, amount)], fee⟩
        (a1, amount))
      s1 = true)
    (h2 : verify o2
      (legDigest sighash
        ⟨[⟨v1, o1, s1⟩, ⟨v2, o2, s2⟩],
         [(a1, amount), (a2, amount)], fee⟩
        (a2, amount))
      s2 = true) :
    Valid verify sighash
      ⟨[⟨v1, o1, s1⟩, ⟨v2, o2, s2⟩],
       [(a1, amount), (a2, amount)], fee⟩ := by
  refine ⟨?_, ?_, ?_⟩
  · simp
  · intro p hp
    simp at hp
    obtain rfl | rfl := hp
    · exact h1
    · exact h2
  · simp [inSum, outSum]
    omega

/-- THE ANCHOR IS FREE: appending zero-value outputs past the legs —
the memo anchor's home — preserves validity. The zip truncates at
the shorter list, so no leg ever pairs with the tail; the tail's
values are zero, so the balance is untouched. The memo bytes can
therefore carry anything without touching a single signature. -/
theorem zero_tail_irrelevant {Pk Sig Addr Digest : Type}
    (verify : Pk → Digest → Sig → Bool)
    (sighash : List (Nat × Pk) → Addr × Nat → Digest)
    (tx : Tx Pk Sig Addr)
    (extra : List (Addr × Nat))
    (hzero : ∀ o ∈ extra, o.2 = 0)
    (h : Valid verify sighash tx) :
    Valid verify sighash ⟨tx.ins, tx.outs ++ extra, tx.fee⟩ := by
  obtain ⟨hlen, hsig, hbal⟩ := h
  have hzip : ∀ (ins : List (TxIn Pk Sig))
      (outs extra : List (Addr × Nat)),
      ins.length ≤ outs.length →
      ins.zip (outs ++ extra) = ins.zip outs := by
    intro ins
    induction ins with
    | nil => intro outs extra _; rfl
    | cons i is ih =>
      intro outs extra hle
      cases outs with
      | nil => exact absurd hle (Nat.not_succ_le_zero _)
      | cons o os =>
        have hle' : is.length ≤ os.length :=
          Nat.le_of_succ_le_succ hle
        show (i, o) :: is.zip (os ++ extra) = (i, o) :: is.zip os
        rw [ih os extra hle']
  have hsum : ∀ (xs : List (Addr × Nat)) (acc : Nat),
      (∀ o ∈ xs, o.2 = 0) →
      xs.foldl (fun a o => a + o.2) acc = acc := by
    intro xs
    induction xs with
    | nil => intro acc _; rfl
    | cons x xs ih =>
      intro acc hxs
      show xs.foldl (fun a o => a + o.2) (acc + x.2) = acc
      rw [hxs x List.mem_cons_self, Nat.add_zero]
      exact ih acc fun o ho => hxs o (List.mem_cons_of_mem x ho)
  refine ⟨?_, ?_, ?_⟩
  · rw [List.length_append]
    exact Nat.le_trans hlen (Nat.le_add_right _ _)
  · intro p hp
    rw [hzip tx.ins tx.outs extra hlen] at hp
    exact hsig p hp
  · show tx.ins.foldl (fun a i => a + i.value) 0
        = (tx.outs ++ extra).foldl (fun a o => a + o.2) 0 + tx.fee
    rw [List.foldl_append, hsum extra _ hzero]
    exact hbal

/-- FEE IS BOUNDED BY THE LEG MARGINS: when every input exceeds the
round amount by at most `cap`, the sum of the inputs is at most
n × (amount + cap). A utxo far above the amount can never hide in a
join: the construction burns the excess as fee, so the builder must
bound the legs (chain.rs's LEG_EXCESS_CAP_SATS) — and this is the
guarantee the bound buys. -/
theorem leg_sum_bound (ins : List Nat) (amount cap : Nat)
    (h : ∀ v ∈ ins, v ≤ amount + cap) :
    ∀ acc, ins.foldl (fun a v => a + v) acc
      ≤ acc + ins.length * (amount + cap) := by
  revert h
  induction ins with
  | nil => intro _ acc; simp
  | cons v vs ih =>
    intro h acc
    have hv : v ≤ amount + cap := h v List.mem_cons_self
    have hvs := ih (fun u hu => h u (List.mem_cons_of_mem v hu)) (acc + v)
    simp only [List.foldl_cons, List.length_cons]
    calc vs.foldl (fun a v => a + v) (acc + v)
        ≤ acc + v + vs.length * (amount + cap) := hvs
      _ ≤ acc + (vs.length + 1) * (amount + cap) := by
          rw [Nat.add_mul, Nat.one_mul]
          omega

/-- The fee form: with the outputs paying the round amount per leg,
the transaction fee — inputs minus the equal outputs — is at most
n × cap. A catastrophic fee is unrepresentable when the legs are
capped. -/
theorem fee_within_cap (ins : List Nat) (amount cap : Nat)
    (h : ∀ v ∈ ins, v ≤ amount + cap)
    (hle : ins.length * amount ≤ ins.foldl (fun a v => a + v) 0) :
    ins.foldl (fun a v => a + v) 0 - ins.length * amount
      ≤ ins.length * cap := by
  have hb := leg_sum_bound ins amount cap h 0
  simp only [Nat.zero_add] at hb
  rw [Nat.mul_add] at hb
  omega
"#;
}

/// Executable mirror of the Lean `inSum`/`outSum` balance predicate.
pub fn model_balanced(in_values: &[u64], out_values: &[u64], fee: u64) -> bool {
    in_values.iter().sum::<u64>() == out_values.iter().sum::<u64>() + fee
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

    /// A deterministic two-party join in the SIGHASH_SINGLE
    /// construction: each party funds one input from its own key,
    /// receives an equal output AT ITS INPUT'S INDEX, and signs ONLY
    /// its own leg; the excess is the explicit fee (the block
    /// producer's). Mirrors build_join's shape — equal outputs in
    /// input order, no change, no coordinator output (the zero-value
    /// OP_RETURN anchor carries no value and is omitted here).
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
        let (v1, v2) = (61_000u64, 62_000u64);
        let (amount, fee) = (60_000u64, 3_000u64);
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
            ],
        };
        assert!(model_balanced(&[v1, v2], &[amount, amount], fee));
        // Each party signs its OWN leg — the shared input set plus
        // the output at its own index — SIGHASH_SINGLE.
        let mut cache = SighashCache::new(&tx);
        let d0 = cache
            .p2wpkh_signature_hash(
                0,
                &spk1,
                Amount::from_sat(v1),
                EcdsaSighashType::Single,
            )
            .unwrap();
        let d1 = cache
            .p2wpkh_signature_hash(
                1,
                &spk2,
                Amount::from_sat(v2),
                EcdsaSighashType::Single,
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
        JoinFixture {
            tx,
            k1,
            k2,
            spk1,
            spk2,
            v1,
            v2,
            sig1,
            sig2,
        }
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
                EcdsaSighashType::Single,
            )
            .unwrap()
            .to_byte_array()
    }

    /// `consent` + `owners_suffice` on real cryptography: every
    /// input's signature verifies against its OWNER's key over ITS
    /// leg's SIGHASH_SINGLE digest, and those owner signatures plus
    /// the index alignment and balanced sums are all the validity
    /// there is.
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
            3_000
        ));
    }

    /// The SIGHASH_SINGLE isolation property, on real cryptography:
    /// tampering with ONE party's output invalidates THAT party's
    /// signature and leaves every other signature valid — each
    /// signature protects exactly its own leg, so the pool cannot
    /// redirect any party's output, and no party's signature covers
    /// anyone else's leg.
    #[test]
    fn tampering_with_one_leg_leaves_the_other_signatures_valid() {
        let f = build_join();
        let mut tampered = f.tx.clone();
        tampered.output[1].script_pubkey =
            spk_of(&JobKey::from_seed("coinjoin-spec-thief"));
        let d0 = digest_of(&tampered, 0, &f.spk1, f.v1);
        let d1 = digest_of(&tampered, 1, &f.spk2, f.v2);
        assert!(
            f.k1.verify_der(&d0, &f.sig1),
            "leg 0 is untouched: its signature still verifies"
        );
        assert!(
            !f.k2.verify_der(&d1, &f.sig2),
            "leg 1 was redirected: its signature must fail"
        );
        let mut tampered = f.tx.clone();
        tampered.output[0].script_pubkey =
            spk_of(&JobKey::from_seed("coinjoin-spec-thief"));
        let d0 = digest_of(&tampered, 0, &f.spk1, f.v1);
        let d1 = digest_of(&tampered, 1, &f.spk2, f.v2);
        assert!(
            !f.k1.verify_der(&d0, &f.sig1),
            "leg 0 was redirected: its signature must fail"
        );
        assert!(
            f.k2.verify_der(&d1, &f.sig2),
            "leg 1 is untouched: its signature still verifies"
        );
    }

    /// `theft_impossible` on real cryptography: redirect one party's
    /// output after the signatures were collected and THAT party's
    /// signature stops verifying — the join is invalid even though
    /// every other leg still checks out. The builder cannot steal.
    #[test]
    fn redirecting_an_output_invalidates_the_join() {
        let f = build_join();
        let mut stolen = f.tx.clone();
        stolen.output[0].script_pubkey =
            spk_of(&JobKey::from_seed("coinjoin-spec-thief"));
        let d0 = digest_of(&stolen, 0, &f.spk1, f.v1);
        assert!(
            !f.k1.verify_der(&d0, &f.sig1),
            "the redirected leg's signature must NOT verify"
        );
    }

    /// `zero_tail_irrelevant` on real cryptography: append the
    /// zero-value OP_RETURN memo anchor past the legs and every leg
    /// signature still verifies — SIGHASH_SINGLE commits to the
    /// leg's own output only — and the balance is untouched. A
    /// NONZERO append breaks the balance: value cannot ride the
    /// tail.
    #[test]
    fn appending_the_zero_value_anchor_preserves_every_signature() {
        let f = build_join();
        let mut anchored = f.tx.clone();
        let mut spk = vec![0x6a, 0x14];
        spk.extend_from_slice(&[0x42; 20]);
        anchored.output.push(TxOut {
            value: Amount::from_sat(0),
            script_pubkey: ScriptBuf::from(spk),
        });
        let d0 = digest_of(&anchored, 0, &f.spk1, f.v1);
        let d1 = digest_of(&anchored, 1, &f.spk2, f.v2);
        assert!(
            f.k1.verify_der(&d0, &f.sig1),
            "the anchor sits outside leg 0's signature"
        );
        assert!(
            f.k2.verify_der(&d1, &f.sig2),
            "the anchor sits outside leg 1's signature"
        );
        assert!(model_balanced(&[f.v1, f.v2], &[60_000, 60_000, 0], 3_000));
        assert!(
            !model_balanced(&[f.v1, f.v2], &[60_000, 60_000, 1], 3_000),
            "a nonzero tail breaks the balance — value cannot hide"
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
