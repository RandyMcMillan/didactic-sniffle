//! Lean 4 verification spec for the payout median
//! (`chain::aggregate_rates`, docs/DECENTRALIZED_MINING_STRATEGY.md —
//! "Topology and fault budget": with 3 pools, f = 1).
//!
//! The orchestrator aggregates the pools' attested hash rates per miner
//! by taking the MEDIAN across pools. The fault budget claimed in prose
//! becomes theorems here, stated over the order-theoretic median
//! (`IsMedian`: at least half the attestations are ≤ m and at least half
//! are ≥ m — the property any index-based median of a sorted list
//! satisfies, and the only property the payout uses):
//!
//!   - `majority_is_median` — a strict majority attesting v makes v a
//!     median.
//!   - `median_eq_of_majority` — under a strict majority for v, ANY
//!     median equals v: a Byzantine minority cannot move the payout.
//!     With n = 2f+1 pools, f+1 honest attestations outvote any f
//!     Byzantine values — the f = (pools−1)/2 budget, made precise.
//!   - `medians_unique_of_majority` — under a strict majority any two
//!     medians coincide, so the odd-count index rule and the even-count
//!     average of the two middles agree.
//!
//! Model vs production: rates are f64 in production; the theorems are
//! pure order theory (their proofs use only ≤ reasoning), stated over
//! Nat and carrying to any linear order — f64 rates under the
//! orchestrator's total_cmp sort are such an order. The property tests
//! below demonstrate the theorems on the production index rule and show
//! the bound is tight: with only a bare MINORITY of honest attestations
//! the Byzantine side does move the median.
//!
//! Checking: `scripts/verify-spec.sh`.

use lean_spec::lean_spec;

lean_spec! {
    emit_chain_lean;

    raw: r#"/-- An order-theoretic median of a list: at least half the elements
are ≤ m and at least half are ≥ m. Any index-based median of a sorted
list satisfies this, and the payout only ever uses the median through
these two bounds. -/
def IsMedian (xs : List Nat) (m : Nat) : Prop :=
  xs.length ≤ 2 * (xs.filter (fun x => decide (x ≤ m))).length ∧
  xs.length ≤ 2 * (xs.filter (fun x => decide (m ≤ x))).length

/-- Filter length is monotone under pointwise implication. -/
theorem filter_length_mono (xs : List Nat) (p q : Nat → Bool)
    (h : ∀ x, p x = true → q x = true) :
    (xs.filter p).length ≤ (xs.filter q).length := by
  induction xs with
  | nil => simp
  | cons a xs ih =>
    by_cases hp : p a = true
    · have hq : q a = true := h a hp
      simp only [List.filter_cons, hp, hq, ite_true, List.length_cons]
      omega
    · simp only [List.filter_cons, hp, Bool.false_eq_true, ite_false]
      by_cases hq : q a = true
      · simp only [hq, ite_true, List.length_cons]
        omega
      · simp only [hq, Bool.false_eq_true, ite_false]
        exact ih

/-- Filtering by p and by its complement partitions the list. -/
theorem filter_length_add_neg (xs : List Nat) (p : Nat → Bool) :
    (xs.filter p).length + (xs.filter (fun x => !p x)).length =
      xs.length := by
  induction xs with
  | nil => simp
  | cons a xs ih =>
    by_cases hp : p a = true
    · simp only [List.filter_cons, hp, ite_true, Bool.not_true,
        Bool.false_eq_true, ite_false, List.length_cons]
      omega
    · simp only [List.filter_cons, hp, Bool.false_eq_true, ite_false,
        Bool.not_false, ite_true, List.length_cons]
      omega

/-- A strict majority of attestations for v makes v a median. -/
theorem majority_is_median (xs : List Nat) (v : Nat)
    (h : xs.length <
      2 * (xs.filter (fun x => decide (x = v))).length) :
    IsMedian xs v := by
  have hle : (xs.filter (fun x => decide (x = v))).length ≤
      (xs.filter (fun x => decide (x ≤ v))).length :=
    filter_length_mono xs _ _ (fun x hx => by
      simp only [decide_eq_true_eq] at hx ⊢
      omega)
  have hge : (xs.filter (fun x => decide (x = v))).length ≤
      (xs.filter (fun x => decide (v ≤ x))).length :=
    filter_length_mono xs _ _ (fun x hx => by
      simp only [decide_eq_true_eq] at hx ⊢
      omega)
  constructor <;> omega

/-- The payout-critical direction: under a strict majority for v, ANY
median equals v — a Byzantine minority cannot move it. -/
theorem median_eq_of_majority (xs : List Nat) (v m : Nat)
    (h : xs.length <
      2 * (xs.filter (fun x => decide (x = v))).length)
    (hm : IsMedian xs m) : m = v := by
  obtain ⟨hmle, hmge⟩ := hm
  have hneg_le : (xs.filter (fun x => decide (x ≤ m))).length +
      (xs.filter (fun x => decide (¬ x ≤ m))).length = xs.length := by
    have hp := filter_length_add_neg xs (fun x => decide (x ≤ m))
    simp only [← decide_not] at hp
    exact hp
  have hneg_ge : (xs.filter (fun x => decide (m ≤ x))).length +
      (xs.filter (fun x => decide (¬ m ≤ x))).length = xs.length := by
    have hp := filter_length_add_neg xs (fun x => decide (m ≤ x))
    simp only [← decide_not] at hp
    exact hp
  have hvm : v ≤ m := by
    by_cases hle : v ≤ m
    · exact hle
    · have hmv : m < v := by omega
      have hc : (xs.filter (fun x => decide (x = v))).length ≤
          (xs.filter (fun x => decide (¬ x ≤ m))).length :=
        filter_length_mono xs _ _ (fun x hx => by
          simp only [decide_eq_true_eq] at hx ⊢
          omega)
      omega
  have hmv : m ≤ v := by
    by_cases hle : m ≤ v
    · exact hle
    · have hvm' : v < m := by omega
      have hc : (xs.filter (fun x => decide (x = v))).length ≤
          (xs.filter (fun x => decide (¬ m ≤ x))).length :=
        filter_length_mono xs _ _ (fun x hx => by
          simp only [decide_eq_true_eq] at hx ⊢
          omega)
      omega
  omega

/-- Under a strict majority, any two medians coincide. -/
theorem medians_unique_of_majority (xs : List Nat) (v m m' : Nat)
    (h : xs.length <
      2 * (xs.filter (fun x => decide (x = v))).length)
    (hm : IsMedian xs m) (hm' : IsMedian xs m') : m = m' := by
  have h1 := median_eq_of_majority xs v m h hm
  have h2 := median_eq_of_majority xs v m' h hm'
  omega"#;
}

/// Executable check of the spec's `IsMedian` over integer rates.
pub fn model_is_median(xs: &[u64], m: u64) -> bool {
    let le = xs.iter().filter(|&&x| x <= m).count();
    let ge = xs.iter().filter(|&&x| x >= m).count();
    xs.len() <= 2 * le && xs.len() <= 2 * ge
}

/// The production index rule (`chain::aggregate_rates`): sort, take the
/// middle element for odd counts, the average of the two middles for
/// even counts. Callers guarantee a non-empty list, as production does
/// (a miner enters the map only with at least one attestation).
pub fn model_index_median(xs: &[u64]) -> u64 {
    let mut s = xs.to_vec();
    s.sort_unstable();
    let mid = s.len() / 2;
    if s.len() % 2 == 1 {
        s[mid]
    } else {
        (s[mid - 1] + s[mid]) / 2
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strict_majority_fixes_the_median() {
        // median_eq_of_majority demonstrated on the production index
        // rule: n = 2f+1 pools, f+1 honest attestations of v, f
        // Byzantine values anywhere (zero, dust, huge, near-overflow).
        let v = 225_000u64; // ~a 12-bit share/s at expected work
        let byz = [0u64, 1, 7, v / 2, v - 1, v + 1, 10 * v, u64::MAX / 4];
        for f in 1..=4usize {
            let mut rates = vec![v; f + 1];
            for i in 0..f {
                rates.push(byz[(f + i) % byz.len()]);
            }
            assert_eq!(
                model_index_median(&rates),
                v,
                "strict majority must fix the median (f {f}, \
                 rates {rates:?})"
            );
            assert!(
                model_is_median(&rates, v),
                "v must be an IsMedian (f {f}, rates {rates:?})"
            );
            // medians_unique_of_majority: no other candidate is a
            // median. Spot-check the boundary candidates.
            for m in [0, 1, v - 1, v + 1, 10 * v] {
                assert!(
                    !model_is_median(&rates, m),
                    "no median but v (f {f}, m {m}, rates {rates:?})"
                );
            }
        }
    }

    #[test]
    fn bare_minority_of_honest_attestations_can_be_outvoted() {
        // Tightness: with only f honest of 2f+1 (NO strict majority)
        // the Byzantine side moves the median. This is why the payout
        // needs f+1 agreeing attestations, not f.
        let v = 225_000u64;
        let rates = [v, v, 10 * v, 10 * v, 10 * v];
        assert_eq!(model_index_median(&rates), 10 * v);
        assert!(!model_is_median(&rates, v));
    }
}
