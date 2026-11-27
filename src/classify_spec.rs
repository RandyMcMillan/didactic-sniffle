//! Lean 4 verification spec for the mempool badge classifier
//! (`sidecars::classify_tx`) — the "one truth" the dashboard and the
//! TUI share for badging transactions the way mempool.space does. A
//! misclassification is user-facing (wrong badges on the feed the
//! CoinJoin API serves), and the rules are a priority decision table —
//! exactly the shape where an ordering slip silently re-badges a whole
//! class of transactions.
//!
//! The model (checked with Lean 4.36.0) abstracts a transaction to
//! (input count, output values in satoshis, anchor-shaped-OP_RETURN
//! flag, any-data-output flag) and mirrors production's rule order:
//! anchor, coinjoin, consolidation, opreturn, sweep, payment, other.
//! Theorems:
//!
//!   - `anchor_dominates` / `anchor_iff` — an anchor-shaped transaction
//!     is always badged anchor, whatever else its shape suggests, and
//!     the anchor badge implies the anchor shape (the audit trail's
//!     on-chain form can never be mislabeled).
//!   - `coinjoin_shape` / `coinjoin_outranks_opreturn` — the coinjoin
//!     badge implies the join shape (≥ 2 inputs, ≥ 3 outputs, an equal
//!     positive pair), and a data-carrying transaction with the join
//!     shape is still badged coinjoin — the money-shape rules outrank
//!     the generic data badge.
//!   - `consolidation_shape` — many-in/one-out, no anchor, no join
//!     shape.
//!   - `other_iff_nothing_matched` — exhaustiveness with content: the
//!     other badge means every rule failed; the table has no gaps and
//!     no overlaps beyond its stated priority.
//!
//! Model vs production: production compares f64 output VALUES with an
//! `f64::EPSILON` tolerance; the model uses exact Nat satoshis. The
//! bridge: real entries carry satoshi-grid values (exact multiples of
//! 1e-8, exactly representable in f64 up to 2^53), and distinct grid
//! points differ by ≥ 1e-8 > EPSILON — so on real data the EPSILON
//! comparison IS exact equality. (Sub-satoshi values, which no verbose
//! mempool entry carries, would be the model's fidelity boundary; the
//! parity tests demonstrate both sides.) The parity tests below drive
//! the real `classify_tx` with constructed verbose entries and compare
//! against the model across the shape grid.
//!
//! Checking: `scripts/verify-spec.sh` (or `make spec`).

use lean_spec::lean_spec;

lean_spec! {
    emit_classify_lean;

    raw: r#"/-- The mempool badge taxonomy (`sidecars::classify_tx`). -/
inductive Badge where
  | anchor
  | coinjoin
  | consolidation
  | opreturn
  | sweep
  | payment
  | other
  deriving DecidableEq, Repr

/-- Several equal-valued positive outputs (the join amount). Production
compares f64 values with an EPSILON tolerance; on the satoshi grid
(every real entry's values are exact multiples of 1e-8, and distinct
multiples differ by at least 1e-8 > EPSILON) that comparison IS exact
equality, so the model uses Nat satoshis. -/
def hasEqualPair (vs : List Nat) : Bool :=
  vs.any fun v => decide (0 < v) && decide (2 ≤ vs.count v)

/-- The decision table, in production's priority order: the audit
anchor by its OP_RETURN shape; CoinJoin by several equal positive
outputs; consolidation by many-in/one-out; any other data output;
sweep; payment; else other. -/
def classify (vins : Nat) (vouts : List Nat) (anchorOp anyOp : Bool) :
    Badge :=
  if anchorOp then Badge.anchor
  else if 2 ≤ vins && hasEqualPair vouts && 3 ≤ vouts.length then
    Badge.coinjoin
  else if 4 ≤ vins && vouts.length = 1 then Badge.consolidation
  else if anyOp then Badge.opreturn
  else if vins = 1 && vouts.length = 1 then Badge.sweep
  else if 1 ≤ vins && vins ≤ 2 && vouts.length = 2 then Badge.payment
  else Badge.other

/-- The anchor dominates: an anchor-shaped transaction is always badged
anchor, whatever else its shape suggests. -/
theorem anchor_dominates (vins : Nat) (vouts : List Nat) (anyOp : Bool) :
    classify vins vouts true anyOp = Badge.anchor := by
  simp [classify]

/-- An anchor is never misclassified: the anchor badge implies the
anchor shape fired. -/
theorem anchor_iff (vins : Nat) (vouts : List Nat) (anchorOp anyOp : Bool) :
    classify vins vouts anchorOp anyOp = Badge.anchor ↔ anchorOp = true := by
  constructor
  · intro h
    cases ha : anchorOp
    · exfalso
      by_cases g2 : (decide (2 ≤ vins) && hasEqualPair vouts &&
        decide (3 ≤ vouts.length)) = true <;>
      by_cases g3 : (decide (4 ≤ vins) &&
        decide (vouts.length = 1)) = true <;>
      by_cases g4 : anyOp = true <;>
      by_cases g5 : (decide (vins = 1) &&
        decide (vouts.length = 1)) = true <;>
      by_cases g6 : (decide (1 ≤ vins) && decide (vins ≤ 2) &&
        decide (vouts.length = 2)) = true <;>
      simp [classify, ha, g2, g3, g4, g5, g6] at h
    · rfl
  · intro h
    simp [classify, h]

/-- CoinJoin soundness: the coinjoin badge implies the join shape —
at least two inputs, at least three outputs, and an equal positive
pair — and no anchor shape. -/
theorem coinjoin_shape (vins : Nat) (vouts : List Nat) (anchorOp anyOp : Bool)
    (h : classify vins vouts anchorOp anyOp = Badge.coinjoin) :
    anchorOp = false ∧ 2 ≤ vins ∧ hasEqualPair vouts = true ∧
      3 ≤ vouts.length := by
  by_cases g1 : anchorOp = true <;>
    by_cases g2 : (decide (2 ≤ vins) && hasEqualPair vouts &&
      decide (3 ≤ vouts.length)) = true <;>
    by_cases g3 : (decide (4 ≤ vins) && decide (vouts.length = 1)) = true <;>
    by_cases g4 : anyOp = true <;>
    by_cases g5 : (decide (vins = 1) && decide (vouts.length = 1)) = true <;>
    by_cases g6 : (decide (1 ≤ vins) && decide (vins ≤ 2) &&
      decide (vouts.length = 2)) = true <;>
    simp_all [classify, Bool.and_eq_true, decide_eq_true_eq] <;> omega

/-- The priority the doc promises: a transaction that carries a data
output but ALSO has the join shape is badged coinjoin, not opreturn —
the money-shape rules outrank the generic data badge. -/
theorem coinjoin_outranks_opreturn (vins : Nat) (vouts : List Nat)
    (h2 : 2 ≤ vins) (hp : hasEqualPair vouts = true)
    (h3 : 3 ≤ vouts.length) (anyOp : Bool) :
    classify vins vouts false anyOp = Badge.coinjoin := by
  simp [classify, h2, hp, h3]

/-- Consolidation soundness: the consolidation badge implies
many-in/one-out, no anchor, and no join shape. -/
theorem consolidation_shape (vins : Nat) (vouts : List Nat)
    (anchorOp anyOp : Bool)
    (h : classify vins vouts anchorOp anyOp = Badge.consolidation) :
    anchorOp = false ∧ 4 ≤ vins ∧ vouts.length = 1 ∧
      ¬ (2 ≤ vins ∧ hasEqualPair vouts = true ∧ 3 ≤ vouts.length) := by
  by_cases g1 : anchorOp = true <;>
    by_cases g2 : (decide (2 ≤ vins) && hasEqualPair vouts &&
      decide (3 ≤ vouts.length)) = true <;>
    by_cases g3 : (decide (4 ≤ vins) && decide (vouts.length = 1)) = true <;>
    by_cases g4 : anyOp = true <;>
    by_cases g5 : (decide (vins = 1) && decide (vouts.length = 1)) = true <;>
    by_cases g6 : (decide (1 ≤ vins) && decide (vins ≤ 2) &&
      decide (vouts.length = 2)) = true <;>
    simp_all [classify, Bool.and_eq_true, decide_eq_true_eq] <;> omega

/-- Exhaustiveness with content: the other badge means EVERY rule
failed — the table has no gaps and no overlaps beyond its stated
priority. -/
theorem other_iff_nothing_matched (vins : Nat) (vouts : List Nat)
    (anchorOp anyOp : Bool) :
    classify vins vouts anchorOp anyOp = Badge.other ↔
      anchorOp = false ∧
      ¬ (2 ≤ vins ∧ hasEqualPair vouts = true ∧ 3 ≤ vouts.length) ∧
      ¬ (4 ≤ vins ∧ vouts.length = 1) ∧
      anyOp = false ∧
      ¬ (vins = 1 ∧ vouts.length = 1) ∧
      ¬ (1 ≤ vins ∧ vins ≤ 2 ∧ vouts.length = 2) := by
  constructor
  · intro h
    have h1 : anchorOp = false := by
      cases ha : anchorOp
      · rfl
      · simp [classify, ha] at h
    have h4 : anyOp = false := by
      cases ha : anyOp
      · rfl
      · exfalso
        by_cases g2 : (decide (2 ≤ vins) && hasEqualPair vouts &&
          decide (3 ≤ vouts.length)) = true
        · simp [classify, h1, g2] at h
        · by_cases g3 : (decide (4 ≤ vins) &&
            decide (vouts.length = 1)) = true
          · simp [classify, h1, g2, g3] at h
          · simp [classify, h1, g2, g3, ha] at h
    refine ⟨h1, ?_, ?_, h4, ?_, ?_⟩
    · rintro ⟨a, b, c⟩
      simp [classify, h1, a, b, c] at h
    · rintro ⟨a, b⟩
      simp [classify, h1, a, b] at h
    · rintro ⟨a, b⟩
      simp [classify, h1, h4, a, b] at h
    · rintro ⟨a, b, c⟩
      simp [classify, h1, h4, a, b, c] at h
  · intro ⟨h1, h2n, h3n, h4, h5n, h6n⟩
    simp [classify, h1, h2n, h3n, h4, h5n, h6n, and_assoc]
"#;
}

/// Executable mirror of the Lean `classify` over the abstracted shape.
/// `vouts_sats` includes every output's value (data outputs contribute
/// 0), exactly as production's value list does.
pub fn model_classify(
    vins: usize,
    vouts_sats: &[u64],
    anchor_op: bool,
    any_op: bool,
) -> &'static str {
    let has_equal_pair = vouts_sats
        .iter()
        .any(|&v| v > 0 && vouts_sats.iter().filter(|&&w| w == v).count() >= 2);
    if anchor_op {
        "anchor"
    } else if vins >= 2 && has_equal_pair && vouts_sats.len() >= 3 {
        "coinjoin"
    } else if vins >= 4 && vouts_sats.len() == 1 {
        "consolidation"
    } else if any_op {
        "opreturn"
    } else if vins == 1 && vouts_sats.len() == 1 {
        "sweep"
    } else if (1..=2).contains(&vins) && vouts_sats.len() == 2 {
        "payment"
    } else {
        "other"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The audit anchor's OP_RETURN shape: OP_RETURN + 8-byte window
    /// push + two 32-byte digest pushes = 76 bytes = 152 hex chars.
    fn anchor_hex() -> String {
        format!(
            "6a08{}20{}20{}",
            "00".repeat(8),
            "ab".repeat(32),
            "cd".repeat(32)
        )
    }

    /// A non-anchor nulldata payload (a miner memo).
    fn memo_hex() -> String {
        "6a0b1234567890".to_string()
    }

    /// Build a verbose getrawmempool entry the way production reads it.
    fn entry(
        vins: usize,
        vouts_sats: &[u64],
        op_hex: Option<&str>,
    ) -> serde_json::Value {
        let vin: Vec<_> =
            (0..vins).map(|_| serde_json::json!({})).collect();
        let mut vout: Vec<_> = vouts_sats
            .iter()
            .map(|&s| {
                serde_json::json!({
                    "value": s as f64 / 1e8,
                    "scriptPubKey": {"type": "wpkh", "hex": "0014"}
                })
            })
            .collect();
        if let Some(hex) = op_hex {
            vout.push(serde_json::json!({
                "value": 0.0,
                "scriptPubKey": {"type": "nulldata", "hex": hex}
            }));
        }
        serde_json::json!({"vin": vin, "vout": vout})
    }

    /// The model inputs abstracted from the same entry.
    fn model_of(
        vins: usize,
        vouts_sats: &[u64],
        op_hex: Option<&str>,
    ) -> &'static str {
        let mut sats = vouts_sats.to_vec();
        let mut anchor = false;
        let mut any = false;
        if let Some(hex) = op_hex {
            sats.push(0);
            any = true;
            anchor = hex.len() == 152 && hex.starts_with("6a08");
        }
        model_classify(vins, &sats, anchor, any)
    }

    #[test]
    fn model_matches_production_across_the_shape_grid() {
        let anchor = anchor_hex();
        let memo = memo_hex();
        let vout_shapes: Vec<Vec<u64>> = vec![
            vec![],
            vec![5_000],
            vec![5_000, 5_000],
            vec![5_000, 5_000, 5_000],
            vec![1_000, 2_000, 3_000],
            vec![7, 7, 1, 9],
            vec![1_000_000_000, 1_000_000_000, 3],
        ];
        let mut seen: std::collections::HashSet<&'static str> =
            std::collections::HashSet::new();
        for vins in [0usize, 1, 2, 3, 4, 6] {
            for sats in &vout_shapes {
                for op in [None, Some(memo.as_str()), Some(anchor.as_str())] {
                    let e = entry(vins, sats, op);
                    let production = crate::sidecars::classify_tx(&e);
                    assert_eq!(
                        production,
                        model_of(vins, sats, op),
                        "badge parity (vins {vins}, sats {sats:?},                          op {:?})",
                        op.map(|h| &h[..8.min(h.len())])
                    );
                    seen.insert(production);
                }
            }
        }
        // Non-vacuity: the grid must exercise EVERY badge class — a
        // malformed entry constructor would make both sides agree on
        // "other" for everything and this test would prove nothing.
        for badge in [
            "anchor",
            "coinjoin",
            "consolidation",
            "opreturn",
            "sweep",
            "payment",
            "other",
        ] {
            assert!(
                seen.contains(badge),
                "the parity grid must produce the {badge} badge"
            );
        }
    }

    #[test]
    fn the_documented_priorities_on_production() {
        // anchor_dominates: an anchor-shaped tx with the join shape is
        // still the anchor.
        let e = entry(3, &[5_000, 5_000, 5_000], Some(&anchor_hex()));
        assert_eq!(crate::sidecars::classify_tx(&e), "anchor");
        // coinjoin_outranks_opreturn: a memo-carrying join is coinjoin.
        let e = entry(3, &[5_000, 5_000, 5_000], Some(&memo_hex()));
        assert_eq!(crate::sidecars::classify_tx(&e), "coinjoin");
        // The equal pair must be positive: zero-valued outputs (data
        // outputs) never form the join pair.
        let e = entry(2, &[0, 0], None);
        assert_ne!(crate::sidecars::classify_tx(&e), "coinjoin");
    }

    #[test]
    fn epsilon_equality_is_exact_on_the_satoshi_grid() {
        // The model/production bridge: distinct satoshi values differ
        // by at least 1e-8, far above f64::EPSILON, so the production
        // tolerance IS exact equality on real data...
        let one_sat = 1.0f64 / 1e8;
        let two_sat = 2.0f64 / 1e8;
        assert!((two_sat - one_sat).abs() >= f64::EPSILON);
        // ...while genuinely sub-satoshi differences (which no verbose
        // entry carries) fall inside the tolerance — the documented
        // fidelity boundary of the Nat model.
        assert!((1e-17f64 - 0.0f64).abs() < f64::EPSILON);
    }
}
