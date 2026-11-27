//! Lean 4 verification spec for the BFT clock's Marzullo consensus
//! window (`bft_time::SyncState::apply_bft_sync`, docs/BFT_TIME.md §3.2).
//!
//! The clock syncs only when the consensus window is non-empty and
//! slews toward its midpoint; the mesh's measurement windows (and so
//! the hash-rate scores and the payout behind them) anchor to this
//! clock. The safety claim — a Byzantine minority cannot move the
//! consensus off the honest agreement — becomes theorems here, over the
//! order-theoretic selection (`IsKLargest` / `IsKSmallest`: the
//! characterization any sorted-index selection satisfies):
//!
//!   - `marzullo_min_le` — if at least n − f lower bounds are ≤ t (every
//!     honest interval contains t), the (f+1)-th largest lower is ≤ t,
//!     no matter what the Byzantine f claim.
//!   - `le_marzullo_max` — symmetrically for the (f+1)-th smallest
//!     upper bound.
//!   - `window_covers_truth` — the two halves together: with at least
//!     n − f honest intervals containing the true offset t, the
//!     consensus window contains t. (The production gate n ≥ 2f+1 is
//!     what makes n − f ≥ f + 1 honest intervals achievable.)
//!   - `midpoint_mem_window` — the chosen offset (the window midpoint)
//!     stays inside the window, so it inherits the coverage bound.
//!
//! Model vs production: intervals are f64 in production; the theorems
//! are pure order theory (only ≤ reasoning), stated over Nat and
//! carrying to any linear order. The property tests demonstrate the
//! theorems on the production index rule and show the bound is tight:
//! one honest interval short of n − f, the Byzantine side CAN push the
//! window off the truth.
//!
//! Checking: `scripts/verify-spec.sh`.

use lean_spec::lean_spec;

lean_spec! {
    emit_bft_time_lean;

    raw: r#"/-- The (k+1)-th largest element of a list, order-theoretically: at
most k elements exceed it, and more than k elements are ≥ it. Any
sorted-index selection of the (k+1)-th largest satisfies this. -/
def IsKLargest (xs : List Nat) (k : Nat) (m : Nat) : Prop :=
  (xs.filter (fun x => decide (m < x))).length ≤ k ∧
  k < (xs.filter (fun x => decide (m ≤ x))).length

/-- The (k+1)-th smallest element, order-theoretically: at most k
elements are below it, and more than k are ≤ it. -/
def IsKSmallest (xs : List Nat) (k : Nat) (m : Nat) : Prop :=
  (xs.filter (fun x => decide (x < m))).length ≤ k ∧
  k < (xs.filter (fun x => decide (x ≤ m))).length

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

/-- Honest lower bounds pin the window's left edge: if at least n − f
lowers are ≤ t (every honest interval contains t), then the (f+1)-th
largest lower is ≤ t, no matter what the Byzantine f claim. -/
theorem marzullo_min_le (lowers : List Nat) (f : Nat) (t : Nat) (m : Nat)
    (hsel : IsKLargest lowers f m)
    (hhonest : lowers.length ≤
      (lowers.filter (fun x => decide (x ≤ t))).length + f) :
    m ≤ t := by
  obtain ⟨hsmall, hbig⟩ := hsel
  have hpart : (lowers.filter (fun x => decide (x ≤ t))).length +
      (lowers.filter (fun x => decide (¬ x ≤ t))).length =
        lowers.length := by
    have hp := filter_length_add_neg lowers (fun x => decide (x ≤ t))
    simp only [← decide_not] at hp
    exact hp
  by_cases hmt : m ≤ t
  · exact hmt
  · have htm : t < m := by omega
    have hmono : (lowers.filter (fun x => decide (m ≤ x))).length ≤
        (lowers.filter (fun x => decide (¬ x ≤ t))).length :=
      filter_length_mono lowers _ _ (fun x hx => by
        simp only [decide_eq_true_eq] at hx ⊢
        omega)
    omega

/-- Honest upper bounds pin the window's right edge, symmetrically. -/
theorem le_marzullo_max (uppers : List Nat) (f : Nat) (t : Nat) (m : Nat)
    (hsel : IsKSmallest uppers f m)
    (hhonest : uppers.length ≤
      (uppers.filter (fun x => decide (t ≤ x))).length + f) :
    t ≤ m := by
  obtain ⟨hsmall, hbig⟩ := hsel
  have hpart : (uppers.filter (fun x => decide (t ≤ x))).length +
      (uppers.filter (fun x => decide (¬ t ≤ x))).length =
        uppers.length := by
    have hp := filter_length_add_neg uppers (fun x => decide (t ≤ x))
    simp only [← decide_not] at hp
    exact hp
  by_cases hmt : t ≤ m
  · exact hmt
  · have htm : m < t := by omega
    have hmono : (uppers.filter (fun x => decide (x ≤ m))).length ≤
        (uppers.filter (fun x => decide (¬ t ≤ x))).length :=
      filter_length_mono uppers _ _ (fun x hx => by
        simp only [decide_eq_true_eq] at hx ⊢
        omega)
    omega

/-- The coverage theorem: when at least n − f intervals contain the true
offset t, the Marzullo consensus window contains t — the Byzantine
minority cannot push the window off the truth. -/
theorem window_covers_truth (lowers uppers : List Nat) (f : Nat) (t : Nat)
    (m_min m_max : Nat)
    (hmin : IsKLargest lowers f m_min)
    (hmax : IsKSmallest uppers f m_max)
    (hlow : lowers.length ≤
      (lowers.filter (fun x => decide (x ≤ t))).length + f)
    (hup : uppers.length ≤
      (uppers.filter (fun x => decide (t ≤ x))).length + f) :
    m_min ≤ t ∧ t ≤ m_max :=
  ⟨marzullo_min_le lowers f t m_min hmin hlow,
   le_marzullo_max uppers f t m_max hmax hup⟩

/-- The chosen offset — the window midpoint — stays inside the window,
so it inherits the coverage bound. -/
theorem midpoint_mem_window (m_min m_max t : Nat)
    (h1 : m_min ≤ t) (h2 : t ≤ m_max) :
    m_min ≤ (m_min + m_max) / 2 ∧ (m_min + m_max) / 2 ≤ m_max := by
  omega"#;
}

/// Production's window edges (`bft_time::SyncState::apply_bft_sync`):
/// the (f+1)-th largest lower bound and the (f+1)-th smallest upper
/// bound via the sorted index rule, behind the 2f+1 gate. Returns None
/// exactly when production refuses to sync (too few estimates or a
/// collapsed window).
pub fn model_window(
    lowers: &[u64],
    uppers: &[u64],
    f: usize,
) -> Option<(u64, u64)> {
    if lowers.len() != uppers.len() || lowers.len() < 2 * f + 1 {
        return None;
    }
    let mut lo = lowers.to_vec();
    let mut up = uppers.to_vec();
    lo.sort_unstable();
    up.sort_unstable();
    let n = lo.len();
    let m_min = lo[n - 1 - f];
    let m_max = up[f];
    if m_min <= m_max {
        Some((m_min, m_max))
    } else {
        None
    }
}

/// Executable `IsKLargest`: at most k elements exceed m, and more than
/// k elements are ≥ m.
pub fn model_is_klargest(xs: &[u64], k: usize, m: u64) -> bool {
    xs.iter().filter(|&&x| x > m).count() <= k
        && k < xs.iter().filter(|&&x| x >= m).count()
}

/// Executable `IsKSmallest`: at most k elements are below m, and more
/// than k are ≤ m.
pub fn model_is_ksmallest(xs: &[u64], k: usize, m: u64) -> bool {
    xs.iter().filter(|&&x| x < m).count() <= k
        && k < xs.iter().filter(|&&x| x <= m).count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_covers_truth_under_honest_majority() {
        // window_covers_truth demonstrated on the production index
        // rule: n = 2f+1 intervals, n − f of them honest (containing
        // the true offset t), f Byzantine claiming anything.
        let t = 1_000_000u64; // the true offset, in some fixed unit
        let errs = [3u64, 5, 8, 13, 21];
        for f in 1..=3usize {
            let n = 2 * f + 1;
            let honest_low: Vec<u64> =
                (0..n - f).map(|i| t - errs[i % errs.len()]).collect();
            let honest_up: Vec<u64> =
                (0..n - f).map(|i| t + errs[i % errs.len()]).collect();
            // Adversarial Byzantine intervals: exclude t from below,
            // from above, or claim an absurdly wide bracket.
            for &(bl, bu) in
                &[(0u64, 1u64), (100 * t, 100 * t + 1), (0, 100 * t)]
            {
                let mut lowers = honest_low.clone();
                let mut uppers = honest_up.clone();
                for _ in 0..f {
                    lowers.push(bl);
                    uppers.push(bu);
                }
                let (m_min, m_max) = model_window(&lowers, &uppers, f)
                    .expect("honest coverage must yield a window");
                assert!(
                    m_min <= t && t <= m_max,
                    "window must cover the truth (f {f}, byz \
                     [{bl}, {bu}])"
                );
                assert!(model_is_klargest(&lowers, f, m_min));
                assert!(model_is_ksmallest(&uppers, f, m_max));
                let mid = (m_min + m_max) / 2;
                assert!(
                    m_min <= mid && mid <= m_max,
                    "midpoint stays in the window"
                );
            }
        }
    }

    #[test]
    fn one_honest_interval_short_and_the_window_moves() {
        // Tightness: with only n − f − 1 honest intervals, the
        // Byzantine f CAN push the window off the truth — this is why
        // the window demands coverage by n − f intervals.
        let t = 1_000_000u64;
        let f = 1; // n = 3
        let lowers = [t - 5, 2 * t, 2 * t];
        let uppers = [t + 5, 2 * t + 10, 2 * t + 10];
        let (m_min, m_max) =
            model_window(&lowers, &uppers, f).expect("window exists");
        assert!(t < m_min, "byzantine values push the truth out");
        assert!(m_min <= m_max);
    }
}
