//! Lean 4 verification spec for the BFT clock (`bft_time.rs`,
//! docs/BFT_TIME.md): the Marzullo consensus window (§3.2) and the
//! monotonic logical time (§3.1).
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
//! The logical clock's monotonicity (§3.1) is a STATE MACHINE property,
//! so it gets a trace spec (same pattern as `verify_share_spec`): the
//! model `tick` forces every emission strictly above the last (the 1 µs
//! forced step), and the theorems quantify over arbitrary
//! candidate-time sequences:
//!
//!   - `tick_emits_above` / `runState_mono` — every emission is
//!     strictly above the previous last; the state never regresses.
//!   - `run_strictly_increasing` — for ANY candidate sequence (jumps
//!     backward, frozen base, lying sync) the emitted timestamps are
//!     strictly increasing.
//!   - `run_never_freezes` — a non-empty trace always advances the
//!     recorded last.
//!
//! Two ROBUSTNESS bounds round out the clock story:
//!
//!   - `adoptRate_in_band` / `adoptTrace_in_band`
//!     (`hashrate::ConsensusClock`, the consumer side): a rate read from
//!     the clock file is adopted only inside the sane band (0.5..=2.0,
//!     modeled per-mille); no sequence of garbage files can push the
//!     extrapolation rate out of the band, and `extrapolation_mono`
//!     keeps the consumer's clock monotone between reads.
//!   - `clampInt_bounds` / `slewPermille_in_band` — the sync's clamp
//!     (`MAX_SLEW_DEVIATION`): whatever the consensus offset, the clock
//!     never runs more than 0.5% fast or slow.
//!
//! Model vs production: the window theorems are pure order theory,
//! stated over Nat and carrying to any linear order (the f64 interval
//! bounds under partial_cmp). The clock model works in exact integer
//! nanoseconds; production's forced step is `last + 1e-6` in f64, which
//! at present-day unix magnitude is ≥ 1 ulp > 0 (the code comment's
//! 238 ns resolution argument), so strict monotonicity carries — the
//! parity test in `bft_time`'s tests drives the production clock down
//! the forced path and matches the model's step exactly. The property
//! tests below demonstrate the window theorems on the production index
//! rule and show the bound is tight: one honest interval short of
//! n − f, the Byzantine side CAN push the window off the truth.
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
  omega

/-- The logical clock's emission state: the last timestamp handed out
(nanoseconds, exact integer model of the f64 unix-seconds clock). -/
structure ClockState where
  last : Nat
  deriving Repr

/-- One emission (BFT_TIME.md §3.1). The candidate time `cand`
(base + elapsed * slew, computed by the caller from the sync state) is
forced strictly above the last emission: if it is not, the clock steps
1 µs (1000 ns) past the last emission instead. The state records what
was emitted. -/
def tick (s : ClockState) (cand : Nat) : ClockState × Nat :=
  if cand ≤ s.last then ({ last := s.last + 1000 }, s.last + 1000)
  else ({ last := cand }, cand)

/-- Run a trace of candidate times: the final state. -/
def runState (s : ClockState) (cs : List Nat) : ClockState :=
  match cs with
  | [] => s
  | c :: cs => runState (tick s c).1 cs

/-- Run a trace of candidate times: the emitted timestamps, in order. -/
def runOuts (s : ClockState) (cs : List Nat) : List Nat :=
  match cs with
  | [] => []
  | c :: cs => (tick s c).2 :: runOuts (tick s c).1 cs

/-- Single step: the emission is strictly above the previous last, and
the state records exactly what was emitted. -/
theorem tick_emits_above (s : ClockState) (cand : Nat) :
    s.last < (tick s cand).2 ∧
      (tick s cand).1.last = (tick s cand).2 := by
  by_cases h : cand ≤ s.last
  · rw [show tick s cand = (⟨s.last + 1000⟩, s.last + 1000) from by
      simp only [tick, ite_eq_left h]]
    exact ⟨by omega, rfl⟩
  · rw [show tick s cand = (⟨cand⟩, cand) from by
      simp only [tick, ite_eq_right h]]
    exact ⟨by omega, rfl⟩

/-- The clock never regresses: the state after any trace is at least
the initial last. -/
theorem runState_mono (s : ClockState) (cs : List Nat) :
    s.last ≤ (runState s cs).last := by
  induction cs generalizing s with
  | nil => simp [runState]
  | cons c cs ih =>
    have h1 : runState s (c :: cs) = runState (tick s c).1 cs := rfl
    rw [h1]
    have h_tick := tick_emits_above s c
    have h_ih := ih (tick s c).1
    rw [h_tick.2] at h_ih
    exact Nat.le_trans (Nat.le_of_lt h_tick.1) h_ih

/-- The monotonicity theorem: for ANY sequence of candidate times —
clock jumps backward, frozen base, lying sync — the emitted timestamps
are strictly increasing, and every emission is above the initial last.
The forced 1 µs step is what makes this unconditional. -/
theorem run_strictly_increasing (s : ClockState) (cs : List Nat) :
    (runOuts s cs).Pairwise (· < ·) ∧
      (∀ o ∈ runOuts s cs, s.last < o) := by
  induction cs generalizing s with
  | nil => simp [runOuts]
  | cons c cs ih =>
    have h_run : runOuts s (c :: cs) =
        (tick s c).2 :: runOuts (tick s c).1 cs := rfl
    rw [h_run]
    obtain ⟨h_pair, h_all⟩ := ih (tick s c).1
    have h_tick := tick_emits_above s c
    have h_all' : ∀ o ∈ runOuts (tick s c).1 cs, (tick s c).2 < o := by
      intro o ho
      rw [← h_tick.2]
      exact h_all o ho
    constructor
    · exact List.Pairwise.cons h_all' h_pair
    · intro o ho
      cases ho with
      | head => exact h_tick.1
      | tail _ h' => exact Nat.lt_trans h_tick.1 (h_all' o h')

/-- Corollary: after any non-empty trace the recorded last is strictly
above the initial last — the clock never freezes. -/
theorem run_never_freezes (s : ClockState) (c : Nat) (cs : List Nat) :
    s.last < (runState s (c :: cs)).last := by
  have h1 : runState s (c :: cs) = runState (tick s c).1 cs := rfl
  rw [h1]
  have h_tick := tick_emits_above s c
  have h_mono := runState_mono (tick s c).1 cs
  rw [h_tick.2] at h_mono
  exact Nat.lt_of_lt_of_le h_tick.1 h_mono

/-- Consumer-side rate adoption (`hashrate::ConsensusClock`), modeled in
per-mille (1000 = 1.0; the sane band is 500..=2000, i.e. 0.5..=2.0): a
rate read from the clock file is adopted only when it lies in the band;
anything else — out-of-band, malformed, or NaN (which fails every
comparison and so lands in the reject path) — keeps the previous rate. -/
def rateSane (r : Nat) : Bool := decide (500 ≤ r) && decide (r ≤ 2000)

def adoptRate (current candidate : Nat) : Nat :=
  if rateSane candidate then candidate else current

/-- The band invariant, single step: an in-band current rate stays
in-band whatever the file claims. -/
theorem adoptRate_in_band (current candidate : Nat)
    (h : 500 ≤ current ∧ current ≤ 2000) :
    500 ≤ adoptRate current candidate ∧
      adoptRate current candidate ≤ 2000 := by
  by_cases hs : rateSane candidate = true
  · simp only [adoptRate, hs, ite_true]
    simp only [rateSane, Bool.and_eq_true, decide_eq_true_eq] at hs
    exact hs
  · simp only [adoptRate, hs, Bool.false_eq_true, ite_false]
    exact h

/-- The band invariant over any trace of file reads: no sequence of
garbage clock files can push the extrapolation rate out of the band. -/
def adoptTrace (current : Nat) : List Nat → Nat
  | [] => current
  | c :: cs => adoptTrace (adoptRate current c) cs

theorem adoptTrace_in_band (current : Nat) (cs : List Nat)
    (h : 500 ≤ current ∧ current ≤ 2000) :
    500 ≤ adoptTrace current cs ∧ adoptTrace current cs ≤ 2000 := by
  induction cs generalizing current with
  | nil => exact h
  | cons c cs ih =>
    exact ih (adoptRate current c) (adoptRate_in_band current c h)

/-- Extrapolation is monotone in elapsed time at any adopted rate (the
band's lower bound is positive), so a consumer's consensus clock never
runs backward between reads. -/
theorem extrapolation_mono (base e1 e2 rate : Nat)
    (h : e1 ≤ e2) :
    base + e1 * rate ≤ base + e2 * rate := by
  have hm : e1 * rate ≤ e2 * rate := Nat.mul_le_mul_right rate h
  omega

/-- Bounded correction (`bft_time::MAX_SLEW_DEVIATION`): the sync clamps
the offset correction before bending the clock. -/
def clampInt (x lo hi : Int) : Int :=
  if x < lo then lo else if hi < x then hi else x

theorem clampInt_bounds (x lo hi : Int) (h : lo ≤ hi) :
    lo ≤ clampInt x lo hi ∧ clampInt x lo hi ≤ hi := by
  by_cases h1 : x < lo
  · rw [show clampInt x lo hi = lo from by
      simp only [clampInt, ite_eq_left h1]]
    omega
  · rw [show clampInt x lo hi = if hi < x then hi else x from by
      simp only [clampInt, ite_eq_right h1]]
    by_cases h2 : hi < x
    · rw [ite_eq_left h2]
      omega
    · rw [ite_eq_right h2]
      omega

/-- The slew in per-mille: 1000 plus the clamped correction — whatever
the consensus offset, the clock never runs more than 0.5% fast or slow
(the §3.1 bounded-correction claim). -/
def slewPermille (correction : Int) : Int :=
  1000 + clampInt correction (-5) 5

theorem slewPermille_in_band (correction : Int) :
    995 ≤ slewPermille correction ∧ slewPermille correction ≤ 1005 := by
  have h := clampInt_bounds correction (-5) 5 (by omega)
  simp only [slewPermille]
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

/// Executable mirror of the Lean `ClockState`/`tick` (times in
/// nanoseconds): the forced-step emission, strictly above `last` —
/// the candidate when it advances, else last + 1 µs.
#[derive(Debug, Default, Clone, Copy)]
pub struct ModelClock {
    pub last: u64,
}

impl ModelClock {
    pub fn tick(&mut self, cand: u64) -> u64 {
        let out = if cand <= self.last {
            self.last + 1000
        } else {
            cand
        };
        self.last = out;
        out
    }
}

/// Executable mirror of the Lean `adoptRate` (per-mille rates: 1000 =
/// 1.0; the band 500..=2000 is the file reader's 0.5..=2.0).
pub fn model_adopt_rate(current: u64, candidate: u64) -> u64 {
    if (500..=2000).contains(&candidate) {
        candidate
    } else {
        current
    }
}

/// Executable mirror of the Lean `slewPermille`.
pub fn model_slew_permille(correction: i64) -> i64 {
    1000 + correction.clamp(-5, 5)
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

    #[test]
    fn model_clock_is_strictly_monotone_under_adversarial_candidates() {
        // run_strictly_increasing demonstrated: backward jumps, frozen
        // candidates, and advancing candidates all emit a strictly
        // increasing sequence, and the forced step is exactly 1 µs.
        let mut c = ModelClock {
            last: 1_000_000,
        };
        let cands = [
            999_999, 1_000_000, 1_000_000, 500, 1_000_100, 1_000_100,
            2_000_000,
        ];
        let mut prev = c.last;
        for &cand in &cands {
            let out = c.tick(cand);
            assert!(out > prev, "emission must strictly increase");
            prev = out;
        }
        let mut c = ModelClock { last: 5_000 };
        assert_eq!(c.tick(0), 6_000, "forced step is 1 µs");
        assert_eq!(c.tick(0), 7_000);
    }

    #[test]
    fn rate_adoption_trace_stays_in_band() {
        // adoptTrace_in_band demonstrated: no candidate sequence pushes
        // the adopted rate out of the band; sane candidates win.
        let mut r = 1000u64;
        for cand in [99_000, 100, 500, 2_000, 2_001, 499, 1_500, 0] {
            r = model_adopt_rate(r, cand);
            assert!((500..=2000).contains(&r), "band after {cand}");
        }
        assert_eq!(r, 1_500, "the last sane candidate wins");
    }

    #[test]
    fn slew_permille_clamps_any_correction() {
        // slewPermille_in_band demonstrated, including the extremes.
        for c in
            [i64::MIN, -1_000_000, -6, -5, 0, 5, 6, 1_000_000, i64::MAX]
        {
            let s = model_slew_permille(c);
            assert!((995..=1005).contains(&s), "band at correction {c}");
        }
        assert_eq!(model_slew_permille(3), 1003);
        assert_eq!(model_slew_permille(-3), 997);
    }
}
