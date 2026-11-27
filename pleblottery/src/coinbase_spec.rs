//! Lean 4 verification spec for the consensus-split coinbase
//! (`coinbase::distribute`, docs/DECENTRALIZED_MINING_STRATEGY.md "the
//! split is in the block itself").
//!
//! The split is stated in exact integer arithmetic (weights as natural
//! numbers), the money invariants are proved in Lean 4, and production
//! runs the SAME arithmetic, so the theorems hold of the coinbase
//! builder itself. Invariants proved (over ALL inputs, not samples):
//!
//!   A. `each_floor_le` — every output is at most the template value.
//!   B. `sum_floors_le` — the floors never over-assign: Σ floors ≤ value,
//!      so the remainder `value - assigned` never saturates.
//!   C. `exact_sum` — the remainder rule keeps the total exact:
//!      assigned + (value - assigned) = value, to the satoshi.
//!   D. `top_output_positive` — the remainder recipient's output is never
//!      dust, so the zero-filter can only remove minor zero-floor
//!      outputs, never the remainder recipient.
//!
//! The UInt64 bridge theorems (`floor_share_verified`,
//! `close_top_verified`) tie the fixed-width model functions to the
//! unbounded Nat arithmetic the list theorems quantify over, under an
//! explicit no-overflow precondition (`value * weight < 2^64`).
//!
//! Model vs production: THERE IS NO GAP. Production `distribute` floors
//! via `coinbase::floor_share_wide` — a u128 intermediate, so the
//! product of any two u64 values/weights fits and the floor is the
//! mathematical floor for every conceivable coinbase value and weight.
//! The Lean theorems quantify over unbounded Nat; u128 arithmetic IS Nat
//! arithmetic below 2^128, and invariant A keeps every result inside
//! u64. The parity test below is therefore unconditional. (History:
//! weights used to travel as f64 ratios; a fractional weight is no
//! longer the wire format — `parse_split` skips such entries.)
//!
//! The module also proves the QUORUM GATE policy (`quorum_unverified` +
//! `split_outputs`, the strategy doc's "Live payout" rule): while split
//! mode is configured but no verified weights exist, the pool hands out
//! no work and no coinbase pays anyone. `gate_holds_when_unverified`,
//! `gate_fallback_only_unconfigured`, and `gate_distribute_requires_quorum`
//! pin the decision table; the IO shell (env var, file read) collapses
//! to the two booleans `configured` and `hasPayable` (missing,
//! unreadable, malformed, and empty files all count as not payable —
//! exactly `quorum_unverified`'s semantics). The gate's IO shell itself
//! is exercised end-to-end by `scripts/audit-trail.sh`.
//!
//! Checking: `scripts/verify-spec.sh` emits the module via
//! `gnostr-spec-emit` and runs `lean` on it when a toolchain is
//! installed.

use lean_spec::lean_spec;

lean_spec! {
    emit_coinbase_lean;

    /// Integer model of one split output: floor(value * weight / total).
    /// Production computes the identical floor via
    /// `coinbase::floor_share_wide` (u128 intermediate); this UInt64 form
    /// is the fixed-width anchor the bridge theorem is stated about.
    fn floor_share(value: u64, weight: u64, total_weight: u64) -> u64 [
        pre: "weight ≤ total_weight ∧ 0 < total_weight ∧ value.toNat * weight.toNat < UInt64.size",
        spec: "(floor_share value weight total_weight).toNat = value.toNat * weight.toNat / total_weight.toNat",
        tactic: "intro value weight total_weight h; obtain ⟨_, _, hbound⟩ := h; simp only [floor_share, UInt64.toNat_div, UInt64.toNat_mul]; rw [Nat.mod_eq_of_lt hbound]"
    ] {
        value * weight / total_weight
    }

    /// The remainder recipient's final value: its own floor plus the
    /// rounding remainder. Invariant C (`exact_sum`) is what makes this
    /// exact; the precondition `assigned ≤ value` is invariant B.
    fn close_top(top_share: u64, assigned: u64, value: u64) -> u64 [
        pre: "top_share ≤ assigned ∧ assigned ≤ value",
        spec: "(close_top top_share assigned value).toNat = top_share.toNat + (value.toNat - assigned.toNat)",
        tactic: "intro top_share assigned value h; obtain ⟨htop, hle⟩ := h; have htop' := UInt64.le_iff_toNat_le.mp htop; have hle' := UInt64.le_iff_toNat_le.mp hle; have h1 := top_share.toNat_lt; have h2 := assigned.toNat_lt; have h3 := value.toNat_lt; simp only [close_top, UInt64.toNat_add, UInt64.toNat_sub]; omega"
    ] {
        top_share + (value - assigned)
    }

    raw: r#"/-- Invariant B: per-output floors never over-assign the template value. -/
theorem sum_floors_le (v : Nat) (W : Nat) (hW : 0 < W) :
    ∀ ws : List Nat, ws.sum = W →
      (ws.map (fun w => v * w / W)).sum ≤ v := by
  intro ws hsum
  have key : ∀ ws : List Nat,
      (ws.map (fun w => v * w / W)).sum * W ≤ v * ws.sum := by
    intro ws
    induction ws with
    | nil => simp
    | cons w ws ih =>
      simp only [List.map_cons, List.sum_cons, Nat.add_mul, Nat.mul_add]
      have h1 : v * w / W * W ≤ v * w := Nat.div_mul_le_self _ _
      omega
  have h := key ws
  rw [hsum] at h
  exact Nat.le_of_mul_le_mul_right h hW

/-- Invariant A: every single output is at most the template value. -/
theorem each_floor_le (v : Nat) (W : Nat) (hW : 0 < W) :
    ∀ ws : List Nat, ws.sum = W →
      ∀ x ∈ ws.map (fun w => v * w / W), x ≤ v := by
  intro ws hsum x hx
  have aux : ∀ xs : List Nat, x ∈ xs → x ≤ xs.sum := by
    intro xs h
    induction xs with
    | nil => simp at h
    | cons a xs ih =>
      rcases List.mem_cons.mp h with rfl | h'
      · simp only [List.sum_cons]
        omega
      · have ih' := ih h'
        simp only [List.sum_cons]
        omega
  have hle : x ≤ (ws.map (fun w => v * w / W)).sum := aux _ hx
  have hsum_le := sum_floors_le v W hW ws hsum
  omega

/-- Invariant C: adding the rounding remainder to any single output keeps
the total exact — the split pays the template value to the satoshi. -/
theorem exact_sum (v : Nat) (W : Nat) (hW : 0 < W)
    (ws : List Nat) (hsum : ws.sum = W) :
    (ws.map (fun w => v * w / W)).sum +
      (v - (ws.map (fun w => v * w / W)).sum) = v := by
  have h := sum_floors_le v W hW ws hsum
  omega

/-- Invariant D: with a positive template value, the output that receives
the rounding remainder is never dust — the zero-filter in `distribute`
can only remove minor zero-floor outputs, never the remainder recipient.
The weights are presented as `wtop :: rest`; any list with a designated
largest element decomposes this way. Note the proof needs neither
`0 < W` (implied by `0 < wtop` and the sum) nor wtop to be the largest:
any positive weight suffices. -/
theorem top_output_positive (v : Nat) (W : Nat)
    (wtop : Nat) (rest : List Nat)
    (hsum : wtop + rest.sum = W) (hwtop : 0 < wtop) (hv : 0 < v) :
    0 < v * wtop / W +
      (v - (v * wtop / W + (rest.map (fun w => v * w / W)).sum)) := by
  by_cases h : 0 < v * wtop / W
  · omega
  · have h0 : v * wtop / W = 0 := Nat.eq_zero_of_not_pos h
    have hrest : rest.sum < W := by omega
    have key : (rest.map (fun w => v * w / W)).sum * W ≤ v * rest.sum := by
      have key2 : ∀ xs : List Nat,
          (xs.map (fun w => v * w / W)).sum * W ≤ v * xs.sum := by
        intro xs
        induction xs with
        | nil => simp
        | cons w xs ih =>
          simp only [List.map_cons, List.sum_cons, Nat.add_mul, Nat.mul_add]
          have h1 : v * w / W * W ≤ v * w := Nat.div_mul_le_self _ _
          omega
      exact key2 rest
    have hS : (rest.map (fun w => v * w / W)).sum < v := by
      have h2 : v * rest.sum < v * W :=
        Nat.mul_lt_mul_of_pos_left hrest hv
      by_cases hcase : (rest.map (fun w => v * w / W)).sum < v
      · exact hcase
      · have hvs : v ≤ (rest.map (fun w => v * w / W)).sum :=
          Nat.not_lt.mp hcase
        have h1 : v * W ≤ (rest.map (fun w => v * w / W)).sum * W :=
          Nat.mul_le_mul_right W hvs
        omega
    omega

/-- The quorum gate (`coinbase::quorum_unverified` + `split_outputs`,
docs/DECENTRALIZED_MINING_STRATEGY.md "Live payout"): while split mode
is configured but no verified weights exist, the pool hands out no work
and no coinbase pays anyone. The IO shell (the env var, the file read)
collapses to two booleans: whether split mode is configured, and whether
the split file yielded at least one payable entry (missing, unreadable,
malformed, or empty all count as not payable). -/
inductive GateDecision where
  | hold
  | fallback
  | distribute
  deriving DecidableEq, Repr

def quorumGate (configured hasPayable : Bool) : GateDecision :=
  if !configured then GateDecision.fallback
  else if hasPayable then GateDecision.distribute
  else GateDecision.hold

/-- Fail closed: configured-but-unverified holds — no jobs, no blocks,
no coinbase pays anyone. -/
theorem gate_holds_when_unverified (hp : Bool) :
    quorumGate true hp = GateDecision.hold ↔ hp = false := by
  cases hp <;> simp [quorumGate]

/-- The single-address fallback exists only outside split mode. -/
theorem gate_fallback_only_unconfigured (configured hp : Bool)
    (h : quorumGate configured hp = GateDecision.fallback) :
    configured = false := by
  cases configured <;> cases hp <;> simp [quorumGate] at h ⊢

/-- The money direction: the ONLY route to distributing the split is a
configured pool with at least one payable verified entry — there is no
path from an unverified quorum to a payable coinbase. -/
theorem gate_distribute_requires_quorum (configured hp : Bool)
    (h : quorumGate configured hp = GateDecision.distribute) :
    configured = true ∧ hp = true := by
  cases configured <;> cases hp <;> simp [quorumGate] at h ⊢

/-- Serialized size of a coinbase TxOut whose script is `scriptLen`
bytes: 8 (value) + 1 (compactsize length; scripts ≤ 252) + script. -/
def outputSize (scriptLen : Nat) : Nat := 8 + 1 + scriptLen

/-- Per-output sigop cost at the ×4 scale (a legacy OP_CHECKSIG costs 4
in Core's sigop-cost units). -/
def outputSigopCost (legacySigops : Nat) : Nat := legacySigops * 4

/-- The pool's split-mode reserve (`config::split_aware_constraints`):
MAX_SPLIT_OUTPUTS slots at 34 bytes / 4 sigop-cost each. -/
def splitReserveSize : Nat := 32 * 34

def splitReserveSigops : Nat := 32 * 4

/-- Sufficiency, with the precondition made explicit: any split of at
most 32 outputs whose scripts are at most 25 bytes — the P2PKH class:
P2PKH (25), P2SH (23), P2WPKH (22) — fits the size reserve. -/
theorem reserve_covers_p2pkh_class (sizes : List Nat)
    (hlen : sizes.length ≤ 32) (h : ∀ s ∈ sizes, s ≤ 25) :
    (sizes.map outputSize).sum ≤ splitReserveSize := by
  have step : ∀ l : List Nat, (∀ s ∈ l, s ≤ 25) →
      (l.map outputSize).sum ≤ l.length * 34 := by
    intro l hl
    induction l with
    | nil => simp
    | cons s l ih =>
      have hs : s ≤ 25 := hl s (by simp)
      have hrest := ih (fun x hx => hl x (by simp [hx]))
      simp only [List.map_cons, List.sum_cons, List.length_cons,
        outputSize, Nat.add_mul, Nat.one_mul]
      omega
  have hsum := step sizes h
  simp only [splitReserveSize]
  omega

/-- The precondition is NECESSARY: P2WSH and P2TR outputs carry 34-byte
scripts (43-byte TxOuts), and 32 of them overflow the 34-per-slot
reserve. The reserve's "worst case (legacy P2PKH)" reasoning holds only
for the P2PKH class — a split paying segwit-v0-multisig or taproot
addresses under-declares its constraint. -/
theorem reserve_overflows_witness_outputs :
    splitReserveSize < ((List.replicate 32 34).map outputSize).sum := by
  decide

/-- Sigop side, sufficiency: at most one legacy sigop per output (every
single-sig class, and every witness program, which costs zero) fits the
sigop reserve. -/
theorem sigop_reserve_covers_single_sig (ops : List Nat)
    (hlen : ops.length ≤ 32) (h : ∀ o ∈ ops, o ≤ 1) :
    (ops.map outputSigopCost).sum ≤ splitReserveSigops := by
  have step : ∀ l : List Nat, (∀ o ∈ l, o ≤ 1) →
      (l.map outputSigopCost).sum ≤ l.length * 4 := by
    intro l hl
    induction l with
    | nil => simp
    | cons o l ih =>
      have ho : o ≤ 1 := hl o (by simp)
      have hrest := ih (fun x hx => hl x (by simp [hx]))
      simp only [List.map_cons, List.sum_cons, List.length_cons,
        outputSigopCost, Nat.add_mul, Nat.one_mul]
      omega
  have hsum := step ops h
  simp only [splitReserveSigops]
  omega

/-- And its gap: bare 3-of-3 multisig outputs carry 3 legacy sigops
(cost 12 each), and 32 of them overflow the sigop reserve. -/
theorem sigop_reserve_overflows_multisig :
    splitReserveSigops <
      ((List.replicate 32 3).map outputSigopCost).sum := by
  decide"#;
}

/// Executable integer model of the full `distribute` algorithm: floors
/// via the same exact helper production uses
/// (`coinbase::floor_share_wide`), the rounding remainder to the first
/// strictly largest weight (production's tie-break), zero-value outputs
/// filtered. Empty or all-zero weights fall back to the single
/// full-value output, mirroring `distribute`'s `total_w == 0` fallback.
pub fn model_distribute(value: u64, weights: &[u64]) -> Vec<u64> {
    let total: u64 = weights.iter().sum();
    if total == 0 {
        return vec![value];
    }
    let mut sats: Vec<u64> = weights
        .iter()
        .map(|&w| crate::coinbase::floor_share_wide(value, w, total))
        .collect();
    let assigned: u64 = sats.iter().sum();
    let mut top = 0;
    for i in 1..weights.len() {
        if weights[i] > weights[top] {
            top = i;
        }
    }
    sats[top] = close_top(sats[top], assigned, value);
    sats.into_iter().filter(|&v| v > 0).collect()
}

/// Executable mirror of the Lean `quorumGate` — the decision the
/// production gate implements across `quorum_unverified` and
/// `split_outputs`. The env-var/file IO collapses to two booleans; see
/// the module docs for the exact mapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateDecision {
    Hold,
    Fallback,
    Distribute,
}

pub fn model_quorum_gate(
    configured: bool,
    has_payable: bool,
) -> GateDecision {
    if !configured {
        GateDecision::Fallback
    } else if has_payable {
        GateDecision::Distribute
    } else {
        GateDecision::Hold
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bitcoin::{Address, Network, ScriptBuf};
    use std::str::FromStr;

    // Addresses derived from fixed keys, same policy as the coinbase
    // tests: a bad transcription would silently weaken nothing here, but
    // keep the fixtures real anyway. Seed 0 is not a valid secret key
    // and all-0xFF exceeds the curve order, so miners use seeds 1..=n
    // and the fallback uses 200.
    fn addr(seed: u8) -> Address {
        use bitcoin::key::CompressedPublicKey;
        use bitcoin::secp256k1::{PublicKey, Secp256k1, SecretKey};
        let secp = Secp256k1::new();
        let sk = SecretKey::from_slice(&[seed; 32]).expect("valid key");
        let pk = PublicKey::from_secret_key(&secp, &sk);
        Address::p2wpkh(&CompressedPublicKey(pk), Network::Regtest)
    }

    fn production_sats(value: u64, weights: &[u64]) -> Vec<u64> {
        let fallback: ScriptBuf = addr(200).script_pubkey();
        let outputs: Vec<(String, ScriptBuf, u64)> = weights
            .iter()
            .enumerate()
            .map(|(i, &w)| {
                (
                    format!("miner-{}", i + 1),
                    addr((i + 1) as u8).script_pubkey(),
                    w,
                )
            })
            .collect();
        crate::coinbase::distribute(value, outputs, &fallback)
            .iter()
            .map(|o| o.value.to_sat())
            .collect()
    }

    #[test]
    fn model_matches_production() {
        // Unconditional: production floors via the same exact helper the
        // model uses, so parity holds for ALL inputs — including the
        // adversarial cases below where a u64 product would overflow
        // (the u128 intermediate keeps the floor exact). The vectors
        // cover: single output, ties, first-max tie-breaks, zero-floor
        // minorities (value < n), the realistic 50 BTC regtest subsidy,
        // and 21M BTC against skewed weights.
        let weight_sets: Vec<Vec<u64>> = vec![
            vec![1],
            vec![1, 1],
            vec![1, 3],
            vec![2, 1, 1],
            vec![1, 1, 1],
            vec![5, 3, 2],
            vec![1, 2, 3],
            vec![7, 7, 7, 7],
            vec![1; 16],
            vec![999_999_937, 1],
            vec![32_000_000_000_000, 1],
            vec![1_000_000_000; 8],
        ];
        let values = [
            1u64,
            2,
            3,
            7,
            100,
            101,
            777,
            100_000,
            5_000_000_000,
            1_000_000_000_000,
            2_100_000_000_000_000,
        ];
        for weights in &weight_sets {
            for &value in &values {
                let model = model_distribute(value, weights);
                let prod = production_sats(value, weights);
                assert_eq!(
                    model, prod,
                    "model must match production (value {value}, \
                     weights {weights:?})"
                );
                let sum: u64 = prod.iter().sum();
                assert_eq!(sum, value, "invariant C in production");
                assert!(
                    prod.iter().all(|&s| s > 0),
                    "no dust outputs (invariants B + D)"
                );
            }
        }
    }

    #[test]
    fn wide_floor_matches_the_verified_model_in_its_precondition() {
        // floor_share_wide (production, u128) must agree with the
        // UInt64-verified floor_share wherever the bridge theorem
        // floor_share_verified applies (value * weight < 2^64); beyond
        // that range the u128 form remains the exact Nat floor.
        for value in [0u64, 1, 3, 777, 5_000_000_000, u64::MAX / 4] {
            for weight in [0u64, 1, 2, 7, 1_000_000] {
                for total in [1u64, 2, 10, 1_000_000] {
                    if weight > total
                        || (value as u128) * (weight as u128) >= (1u128 << 64)
                    {
                        continue;
                    }
                    assert_eq!(
                        floor_share(value, weight, total),
                        crate::coinbase::floor_share_wide(value, weight, total),
                        "u128 floor must match the verified model \
                         (value {value}, weight {weight}, total {total})"
                    );
                }
            }
        }
    }

    #[test]
    fn model_empty_and_zero_weights_fall_back() {
        // Mirrors distribute's total_w <= 0 fallback: one output paying
        // the full value to the fallback script.
        assert_eq!(model_distribute(500, &[]), vec![500]);
        assert_eq!(model_distribute(500, &[0, 0]), vec![500]);
    }

    #[test]
    fn quorum_gate_decision_table() {
        // The three production regimes.
        assert_eq!(model_quorum_gate(false, false), GateDecision::Fallback);
        assert_eq!(model_quorum_gate(false, true), GateDecision::Fallback);
        assert_eq!(model_quorum_gate(true, false), GateDecision::Hold);
        assert_eq!(model_quorum_gate(true, true), GateDecision::Distribute);
        // gate_distribute_requires_quorum demonstrated over the full
        // table: distribute appears ONLY at (configured, payable), and
        // fallback only outside split mode.
        for configured in [false, true] {
            for hp in [false, true] {
                let d = model_quorum_gate(configured, hp);
                if d == GateDecision::Distribute {
                    assert!(configured && hp);
                }
                if d == GateDecision::Fallback {
                    assert!(!configured);
                }
                if !configured || !hp {
                    assert_ne!(
                        d,
                        GateDecision::Distribute,
                        "no path from an unverified quorum to a \
                         payable coinbase"
                    );
                }
            }
        }
    }

    #[test]
    fn output_size_model_matches_bitcoin_types() {
        // Parity for the reserve model: outputSize(scriptLen) is the
        // real serialized TxOut size for every address class the split
        // could pay, and the reserve constants tie to MAX_SPLIT_OUTPUTS.
        use bitcoin::{Amount, ScriptBuf, TxOut};
        let cases: [(ScriptBuf, u64); 4] = [
            // P2PKH: 25-byte script (the reserve's namesake).
            (
                ScriptBuf::from_bytes(
                    [vec![0x76, 0xa9, 0x14], vec![0u8; 20], vec![0x88, 0xac]]
                        .concat(),
                ),
                34,
            ),
            // P2WPKH: 22-byte script.
            (
                ScriptBuf::from_bytes(
                    [vec![0x00, 0x14], vec![0u8; 20]].concat(),
                ),
                31,
            ),
            // P2WSH: 34-byte script — LARGER than the 34-byte slot.
            (
                ScriptBuf::from_bytes(
                    [vec![0x00, 0x20], vec![0u8; 32]].concat(),
                ),
                43,
            ),
            // P2TR: 34-byte script — same overflow class.
            (
                ScriptBuf::from_bytes(
                    [vec![0x51, 0x20], vec![0u8; 32]].concat(),
                ),
                43,
            ),
        ];
        for (script, expect_size) in cases {
            let out = TxOut {
                value: Amount::from_sat(1),
                script_pubkey: script.clone(),
            };
            assert_eq!(
                out.size() as u64,
                expect_size,
                "TxOut size for script len {}",
                script.len()
            );
            // The Lean model: outputSize s = 8 + 1 + s.
            assert_eq!(
                expect_size,
                8 + 1 + script.len() as u64,
                "model outputSize parity"
            );
        }
        // The overflow witness on REAL types: 32 P2TR outputs exceed
        // the reserve — reserve_overflows_witness_outputs demonstrated
        // with the bitcoin crate's own serialization.
        let p2tr = TxOut {
            value: Amount::from_sat(1),
            script_pubkey: ScriptBuf::from_bytes(
                [vec![0x51, 0x20], vec![0u8; 32]].concat(),
            ),
        };
        let split_total: usize =
            (0..crate::coinbase::MAX_SPLIT_OUTPUTS).map(|_| p2tr.size()).sum();
        let reserve = crate::coinbase::MAX_SPLIT_OUTPUTS * 34;
        assert!(
            split_total > reserve,
            "32 taproot outputs ({split_total}) overflow the reserve \
             ({reserve}) — the P2PKH-class precondition is necessary"
        );
    }
}
