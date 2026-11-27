//! Lean 4 verification spec for the share-acceptance policy
//! (`hashrate::verify_share`, docs/DECENTRALIZED_MINING_STRATEGY.md —
//! the live verifier's anti-fake core).
//!
//! The acceptance policy is a STATE MACHINE, so unlike the pure-function
//! specs (coinbase, score, median, Marzullo window) the theorems here
//! quantify over arrival TRACES, not single calls. The model mirrors
//! `verify_share`'s check order exactly: a share for another window is
//! ignored; an out-of-bound share is rejected WITHOUT consuming its
//! nonce; a consumed nonce rejects as a duplicate; a PoW failure DOES
//! consume its nonce; only an in-window, in-bound, fresh, PoW-valid
//! share is accepted. The arrival's three checks are deterministic
//! functions of the share and the verifier's own clock — the trace
//! theorems rely on that determinism. Proved (checked with Lean 4.36.0):
//!
//!   - `run_conserves` — the two tallies together grow by exactly the
//!     number of in-window arrivals: every in-window share gets a
//!     verdict, and no verdict is lost.
//!   - `accepted_implies_valid` — the accepted tally grows only via
//!     in-window, in-bound, PoW-valid arrivals: no credit without work.
//!   - `replay_never_double_accepts` — no arrival can be accepted twice:
//!     an accept consumes the nonce, and a consumed nonce rejects as a
//!     duplicate. (A double-accept would be direct score inflation —
//!     `accepted` feeds `window_score` → the median → the coinbase.)
//!   - `out_of_bound_rejection_preserves_seen` — the no-poison property:
//!     a share rejected for arriving outside the bound leaves no trace
//!     in the dedupe set.
//!   - `timely_retry_after_late_rejection` — the liveness corollary: a
//!     PoW-valid share rejected as out-of-bound is accepted on retry
//!     inside the bound. The griefing attack — replay a miner's share
//!     early to burn its nonce — does not work.
//!
//! The Rust `model_step` below is the executable mirror; the trace-parity
//! test in `hashrate`'s tests drives the REAL `verify_share` and this
//! model through the same scripted arrivals and compares verdicts,
//! tallies, and the dedupe set after every event.
//!
//! Checking: `scripts/verify-spec.sh`.

use lean_spec::lean_spec;

lean_spec! {
    emit_verify_share_lean;

    raw: r#"/-- The verifier's per-window state (model of `hashrate::WindowState`):
consumed nonces and the accepted/rejected tallies. -/
structure VState where
  seen : List Nat
  accepted : Nat
  rejected : Nat
  deriving Repr

/-- One share arrival at the verifier. `in_window` is the stale-window
check (the share's window start matches the tracked window); `in_bound`
the verifier-clock arrival bound; `pow_ok` the recomputed-PoW check.
All three are deterministic functions of the share and the verifier's
own clock — the trace theorems rely on that determinism. -/
structure Arrival where
  in_window : Bool
  in_bound : Bool
  pow_ok : Bool
  nonce : Nat

/-- What the verifier decided about one share message. -/
inductive Verdict where
  | ignored
  | rejected
  | accepted
  deriving DecidableEq, Repr

/-- The acceptance policy, mirroring `verify_share`'s check order: a
share for another window is ignored (no counter); an out-of-bound share
is rejected WITHOUT consuming its nonce (a timely retry must not be
deduped); a consumed nonce rejects as a duplicate; a PoW failure DOES
consume its nonce (it can never become valid); only an in-window,
in-bound, fresh, PoW-valid share is accepted. -/
def step (s : VState) (e : Arrival) : VState × Verdict :=
  if !e.in_window then (s, Verdict.ignored)
  else if !e.in_bound then
    ({ s with rejected := s.rejected + 1 }, Verdict.rejected)
  else if s.seen.contains e.nonce then
    ({ s with rejected := s.rejected + 1 }, Verdict.rejected)
  else if !e.pow_ok then
    ({ s with seen := e.nonce :: s.seen, rejected := s.rejected + 1 },
     Verdict.rejected)
  else
    ({ s with seen := e.nonce :: s.seen, accepted := s.accepted + 1 },
     Verdict.accepted)

/-- Run a trace of arrivals from a state. -/
def run (s : VState) (es : List Arrival) : VState :=
  es.foldl (fun st e => (step st e).1) s

/-- Conservation: the two tallies together grow by exactly the number of
in-window arrivals — every in-window share gets a verdict, and a verdict
is never lost. -/
theorem run_conserves (s : VState) (es : List Arrival) :
    (run s es).accepted + (run s es).rejected =
      s.accepted + s.rejected +
        (es.filter (fun e => e.in_window)).length := by
  induction es generalizing s with
  | nil => simp [run]
  | cons e es ih =>
    have h_run : run s (e :: es) = run (step s e).1 es := by
      simp only [run, List.foldl_cons]
    have step_sum : (step s e).1.accepted + (step s e).1.rejected =
        s.accepted + s.rejected +
          (if e.in_window then 1 else 0) := by
      simp only [step]
      by_cases hw : e.in_window = true <;>
        by_cases hb : e.in_bound = true <;>
          by_cases hc : s.seen.contains e.nonce = true <;>
            by_cases hp : e.pow_ok = true <;>
              simp only [hw, hb, hc, hp, Bool.not_true, Bool.not_false,
                ite_true, ite_false, Bool.false_eq_true] <;>
                omega
    rw [h_run, ih (step s e).1, step_sum]
    by_cases hw : e.in_window = true <;> simp [hw] <;> omega

/-- No credit without valid work: the accepted tally grows by at most
the number of in-window, in-bound, PoW-valid arrivals — there is no
accept path that skips the bound or the PoW recompute. -/
theorem accepted_implies_valid (s : VState) (es : List Arrival) :
    (run s es).accepted ≤
      s.accepted +
        (es.filter
          (fun e => e.in_window && e.in_bound && e.pow_ok)).length := by
  induction es generalizing s with
  | nil => simp [run]
  | cons e es ih =>
    have h_run : run s (e :: es) = run (step s e).1 es := by
      simp only [run, List.foldl_cons]
    rw [h_run]
    have h := ih (step s e).1
    have step_acc : (step s e).1.accepted ≤
        s.accepted +
          (if e.in_window && e.in_bound && e.pow_ok then 1 else 0) := by
      simp only [step]
      by_cases hw : e.in_window = true <;>
        by_cases hb : e.in_bound = true <;>
          by_cases hc : s.seen.contains e.nonce = true <;>
            by_cases hp : e.pow_ok = true <;>
              simp only [hw, hb, hc, hp, Bool.not_true, Bool.not_false,
                Bool.and_true, Bool.and_false, ite_true, ite_false,
                Bool.false_eq_true] <;>
                omega
    by_cases hf : (e.in_window && e.in_bound && e.pow_ok) = true
    · rw [ite_eq_left hf] at step_acc
      simp only [List.filter_cons, ite_eq_left hf, List.length_cons]
      omega
    · rw [ite_eq_right hf] at step_acc
      simp only [List.filter_cons, ite_eq_right hf]
      omega

/-- Replay never double-accepts: no arrival can be accepted twice in a
row, from any state — an accept consumes the nonce, and a consumed nonce
rejects as a duplicate. -/
theorem replay_never_double_accepts (s : VState) (e : Arrival) :
    ¬ ((step s e).2 = Verdict.accepted ∧
        (step (step s e).1 e).2 = Verdict.accepted) := by
  simp only [step]
  by_cases hw : e.in_window = true <;>
    by_cases hb : e.in_bound = true <;>
      by_cases hc : s.seen.contains e.nonce = true <;>
        by_cases hp : e.pow_ok = true <;>
          simp only [hw, hb, hc, hp, Bool.not_true, Bool.not_false,
            ite_true, ite_false, Bool.false_eq_true] <;>
            simp_all

/-- An out-of-bound rejection does NOT consume the nonce: the seen set
is unchanged. This is the no-poison property — a share rejected for
arriving outside the bound leaves no trace that could dedupe a later,
timely retry of the same message. -/
theorem out_of_bound_rejection_preserves_seen (s : VState) (e : Arrival)
    (hw : e.in_window = true) (hb : e.in_bound = false) :
    (step s e).1.seen = s.seen ∧
      (step s e).2 = Verdict.rejected ∧
      (step s e).1.rejected = s.rejected + 1 := by
  simp only [step, hw, hb, Bool.not_true, Bool.not_false, ite_true]
  exact ⟨rfl, rfl, rfl⟩

/-- The liveness corollary: a PoW-valid share rejected as out-of-bound
is accepted when retried inside the bound (same nonce, fresh in `seen`).
The griefing attack — replay a miner's share early to burn its nonce —
does not work. -/
theorem timely_retry_after_late_rejection (s : VState) (late retry : Arrival)
    (hw : late.in_window = true) (hb : late.in_bound = false)
    (hfresh : s.seen.contains late.nonce = false)
    (hsame : retry.nonce = late.nonce)
    (hw2 : retry.in_window = true) (hb2 : retry.in_bound = true)
    (hp2 : retry.pow_ok = true) :
    (step s late).2 = Verdict.rejected ∧
      (step (step s late).1 retry).2 = Verdict.accepted := by
  have h1 : step s late =
      ({ s with rejected := s.rejected + 1 }, Verdict.rejected) := by
    simp only [step, hw, hb, Bool.not_true, Bool.not_false, ite_true,
      ite_false, Bool.false_eq_true]
  rw [h1]
  refine ⟨rfl, ?_⟩
  simp only [step, hw2, hb2, hp2, hsame, hfresh, Bool.not_true,
    ite_false, Bool.false_eq_true]"#;
}

/// One share arrival at the verifier — the executable mirror of the
/// Lean `Arrival`. The three checks are deterministic functions of the
/// share and the verifier's own clock.
#[derive(Debug, Clone, Copy)]
pub struct Arrival {
    pub in_window: bool,
    pub in_bound: bool,
    pub pow_ok: bool,
    pub nonce: u64,
}

/// The verifier's per-window state — the executable mirror of the Lean
/// `VState` (`seen` as a Vec; entries are only pushed when absent, so
/// it stays duplicate-free like the production HashSet).
#[derive(Debug, Default)]
pub struct ModelState {
    pub seen: Vec<u64>,
    pub accepted: u64,
    pub rejected: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelVerdict {
    Ignored,
    Rejected,
    Accepted,
}

/// The acceptance policy — the executable mirror of the Lean `step`,
/// in the same check order as `hashrate::verify_share`.
pub fn model_step(s: &mut ModelState, e: &Arrival) -> ModelVerdict {
    if !e.in_window {
        return ModelVerdict::Ignored;
    }
    if !e.in_bound {
        s.rejected += 1;
        return ModelVerdict::Rejected;
    }
    if s.seen.contains(&e.nonce) {
        s.rejected += 1;
        return ModelVerdict::Rejected;
    }
    if !e.pow_ok {
        s.seen.push(e.nonce);
        s.rejected += 1;
        return ModelVerdict::Rejected;
    }
    s.seen.push(e.nonce);
    s.accepted += 1;
    ModelVerdict::Accepted
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_replay_and_retry_mirror_the_theorems() {
        let mut s = ModelState::default();
        let good = Arrival {
            in_window: true,
            in_bound: true,
            pow_ok: true,
            nonce: 7,
        };
        // replay_never_double_accepts
        assert_eq!(model_step(&mut s, &good), ModelVerdict::Accepted);
        assert_eq!(model_step(&mut s, &good), ModelVerdict::Rejected);
        // out_of_bound_rejection_preserves_seen +
        // timely_retry_after_late_rejection
        let late = Arrival {
            in_window: true,
            in_bound: false,
            pow_ok: true,
            nonce: 9,
        };
        assert_eq!(model_step(&mut s, &late), ModelVerdict::Rejected);
        assert!(!s.seen.contains(&9), "late rejection must not poison");
        let retry = Arrival {
            in_bound: true,
            ..late
        };
        assert_eq!(model_step(&mut s, &retry), ModelVerdict::Accepted);
    }

    #[test]
    fn model_conserves_verdicts() {
        // run_conserves: tallies grow by exactly the in-window count.
        let mut s = ModelState::default();
        let trace = [
            Arrival {
                in_window: false,
                in_bound: true,
                pow_ok: true,
                nonce: 1,
            },
            Arrival {
                in_window: true,
                in_bound: false,
                pow_ok: true,
                nonce: 2,
            },
            Arrival {
                in_window: true,
                in_bound: true,
                pow_ok: false,
                nonce: 3,
            },
            Arrival {
                in_window: true,
                in_bound: true,
                pow_ok: true,
                nonce: 4,
            },
        ];
        for e in &trace {
            model_step(&mut s, e);
        }
        assert_eq!(s.accepted + s.rejected, 3);
        assert_eq!(s.accepted, 1);
    }
}
