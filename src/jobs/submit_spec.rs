//! Lean 4 verification spec for the transaction-submission retry policy
//! (`jobs::submit::submit_with_retry`) — the MARA Slipstream-class
//! endpoint ladder. Endpoints are configured PRIVATE-FIRST (the
//! in-process rbitcoin RPC before any public HTTP endpoint), so the
//! policy's ordering guarantees are privacy guarantees: a bug here
//! would leak transactions to public endpoints even when the private
//! path succeeded.
//!
//! The model (`sweepAux` / `policyTrace`, checked with Lean 4.36.0)
//! mirrors the production loop — `rounds` sweeps over the endpoint
//! indices in priority order, stopping at the first acceptance — and
//! proves:
//!
//!   - `head_accept_only_head` — the privacy headline: when the first
//!     (private) endpoint accepts, the trace is exactly [0]; no other
//!     endpoint is ever contacted.
//!   - `accept_is_last` — stop on accept, generally: an accepting index
//!     in the trace is the trace's LAST visit; nothing is contacted
//!     after an acceptance.
//!   - `trace_length_le` — bounded work: at most rounds × endpoints
//!     submissions per call.
//!   - `sweepAux_refused_all` / `sweepAux_accept_last` /
//!     `sweepAux_length_le` — the per-sweep structure the headline
//!     theorems compose from: a refusal sweep visited only refusals, an
//!     acceptance ends its sweep, and a sweep visits at most n indices.
//!
//! The model carries two per-index verdicts: `accepts` (this endpoint
//! takes the tx) and `transport` (the failure was transport-class, so
//! another identical attempt is worthwhile). A sweep repeats only when
//! it saw a transport failure — a DETERMINISTIC refusal (the node read
//! the transaction and said no: "insufficient fee", "nonstandard",
//! "txn-mempool-conflict") stops the policy, because identical bytes
//! can never succeed; the next block's rebuild is the retry. The
//! per-index verdicts are the policy's "never broadcast the same tx
//! twice on the same endpoint back-to-back" abstraction. Production's
//! `rounds.max(1)` is applied at the call site and reproduced in the
//! Rust model.
//!
//! Model vs production: `submit_with_retry_with` is injectable, so the
//! trace-parity tests script `send` to record the ACTUAL visit sequence
//! and compare it against the model's trace step for step — the same
//! harness production provides for its own tests.
//!
//! Checking: `scripts/verify-spec.sh` (or `make spec`).

use lean_spec::lean_spec;

lean_spec! {
    emit_submit_lean;

    raw: r#"/-- One sweep over endpoint indices i, i+1, …, n−1 in priority order,
stopping after the first acceptance: the visited indices in order and
whether an acceptance stopped the sweep. Structurally recursive on the
fuel (instantiated as n − i), stated with projections (no
let-destructuring) so the proofs stay simp-friendly. -/
def sweepAux (fuel i n : Nat) (accepts : Nat → Bool) : List Nat × Bool :=
  match fuel with
  | 0 => ([], false)
  | f + 1 =>
    if i < n then
      if accepts i then ([i], true)
      else
        (i :: (sweepAux f (i + 1) n accepts).1,
         (sweepAux f (i + 1) n accepts).2)
    else ([], false)

/-- The sweep, fueled by the remaining index count. -/
def sweepFrom (i n : Nat) (accepts : Nat → Bool) : List Nat × Bool :=
  sweepAux (n - i) i n accepts

/-- The retry policy's visit trace (`jobs::submit::submit_with_retry`):
`rounds` sweeps from index 0. A sweep stops the policy on acceptance;
otherwise the policy continues ONLY when the sweep saw at least one
transport-class failure — a deterministic refusal (the node read the
transaction and said no) never earns an identical re-send: the next
block's rebuild is the retry, not another sweep. (Production applies
`rounds.max(1)` at the call site; the model takes the effective round
count.) -/
def policyTrace (rounds n : Nat) (accepts transport : Nat → Bool) :
    List Nat :=
  match rounds with
  | 0 => []
  | r + 1 =>
    if (sweepFrom 0 n accepts).2 then
      (sweepFrom 0 n accepts).1
    else if (sweepFrom 0 n accepts).1.any transport then
      (sweepFrom 0 n accepts).1 ++ policyTrace r n accepts transport
    else (sweepFrom 0 n accepts).1

/-- A sweep visits at most `fuel` indices. -/
theorem sweepAux_length_le (fuel i n : Nat) (accepts : Nat → Bool) :
    ((sweepAux fuel i n accepts).1).length ≤ fuel := by
  induction fuel generalizing i with
  | zero => simp [sweepAux]
  | succ f ih =>
    by_cases hi : i < n <;> by_cases ha : accepts i = true <;>
      simp [sweepAux, hi, ha] <;>
      have := ih (i + 1) <;> omega

/-- A sweep that saw no acceptance visited only refusals. -/
theorem sweepAux_refused_all (fuel i n : Nat) (accepts : Nat → Bool)
    (hno : (sweepAux fuel i n accepts).2 = false) :
    ∀ j ∈ (sweepAux fuel i n accepts).1, accepts j = false := by
  induction fuel generalizing i with
  | zero => simp [sweepAux]
  | succ f ih =>
    intro j hj
    by_cases hi : i < n
    · by_cases hai : accepts i = true
      · simp [sweepAux, hi, hai] at hno
      · simp [sweepAux, hi, hai] at hno hj
        cases hj with
        | inl heq =>
          rw [heq]
          cases hb : accepts i
          · rfl
          · exact absurd hb hai
        | inr hj' => exact ih (i + 1) hno j hj'
    · simp [sweepAux, hi] at hj

/-- An acceptance inside a sweep is that sweep's last visit. -/
theorem sweepAux_accept_last (fuel i n : Nat) (accepts : Nat → Bool)
    (j : Nat) (hj : j ∈ (sweepAux fuel i n accepts).1)
    (ha : accepts j = true) :
    ((sweepAux fuel i n accepts).1).getLast? = some j := by
  induction fuel generalizing i with
  | zero => simp [sweepAux] at hj
  | succ f ih =>
    by_cases hi : i < n
    · by_cases hai : accepts i = true
      · simp [sweepAux, hi, hai] at hj
        subst hj
        simp [sweepAux, hi, hai]
      · simp [sweepAux, hi, hai] at hj
        cases hj with
        | inl heq =>
          subst heq
          exact absurd ha hai
        | inr hj' =>
          have hrest := ih (i + 1) hj'
          have hcons : (sweepAux (f + 1) i n accepts).1 =
              i :: (sweepAux f (i + 1) n accepts).1 := by
            simp [sweepAux, hi, hai]
          cases hr : (sweepAux f (i + 1) n accepts).1 with
          | nil =>
            rw [hr] at hj'
            simp at hj'
          | cons b l =>
            rw [hr] at hrest
            rw [hcons, hr]
            exact hrest
    · simp [sweepAux, hi] at hj

/-- The privacy headline: when the first (private) endpoint accepts,
the trace is exactly [0] — no other endpoint is ever contacted. -/
theorem head_accept_only_head (r n : Nat) (accepts transport : Nat → Bool)
    (hn : 0 < n) (h : accepts 0 = true) :
    policyTrace (r + 1) n accepts transport = [0] := by
  cases n with
  | zero => exact absurd hn (Nat.lt_irrefl 0)
  | succ m =>
    simp [policyTrace, sweepFrom, sweepAux, h]

/-- Stop on accept, generally: an accepting index in the trace is the
trace's last visit — nothing is contacted after an acceptance. -/
theorem accept_is_last (r n : Nat) (accepts transport : Nat → Bool)
    (j : Nat)
    (hj : j ∈ policyTrace r n accepts transport) (ha : accepts j = true) :
    (policyTrace r n accepts transport).getLast? = some j := by
  induction r with
  | zero => simp [policyTrace] at hj
  | succ r ih =>
    by_cases hacc : (sweepFrom 0 n accepts).2 = true
    · simp only [policyTrace, hacc, ite_true] at hj ⊢
      exact sweepAux_accept_last (n - 0) 0 n accepts j hj ha
    · simp only [policyTrace, hacc, Bool.false_eq_true, ite_false] at hj ⊢
      by_cases htrans : (sweepFrom 0 n accepts).1.any transport = true
      · simp only [htrans, ite_true] at hj ⊢
        cases List.mem_append.mp hj with
        | inl hvis =>
          have hacc' : (sweepFrom 0 n accepts).2 = false := by
            cases hb : (sweepFrom 0 n accepts).2
            · rfl
            · exact absurd hb hacc
          have href :=
            sweepAux_refused_all (n - 0) 0 n accepts hacc' j hvis
          exact absurd ha (by simp [href])
        | inr hrest =>
          have hlast := ih hrest
          rw [List.getLast?_append, hlast]
          rfl
      · simp only [htrans, Bool.false_eq_true, ite_false] at hj
        have hacc' : (sweepFrom 0 n accepts).2 = false := by
          cases hb : (sweepFrom 0 n accepts).2
          · rfl
          · exact absurd hb hacc
        have href := sweepAux_refused_all (n - 0) 0 n accepts hacc' j hj
        exact absurd ha (by simp [href])

/-- Bounded work: the trace never exceeds rounds × endpoints visits. -/
theorem trace_length_le (r n : Nat) (accepts transport : Nat → Bool) :
    (policyTrace r n accepts transport).length ≤ r * n := by
  induction r with
  | zero => simp [policyTrace]
  | succ r ih =>
    have hlen : ((sweepFrom 0 n accepts).1).length ≤ n := by
      have h := sweepAux_length_le (n - 0) 0 n accepts
      simp only [Nat.sub_zero] at h
      exact h
    by_cases hacc : (sweepFrom 0 n accepts).2 = true
    · simp only [policyTrace, hacc, ite_true, Nat.add_mul, Nat.one_mul]
      omega
    · by_cases htrans :
          (sweepFrom 0 n accepts).1.any transport = true
      · simp only [policyTrace, hacc, Bool.false_eq_true, ite_false,
          htrans, ite_true, List.length_append, Nat.add_mul,
          Nat.one_mul]
        omega
      · simp only [policyTrace, hacc, Bool.false_eq_true, ite_false,
          htrans, List.length_append, Nat.add_mul, Nat.one_mul]
        omega
"#;
}

/// Executable mirror of the Lean `policyTrace`, with production's
/// `rounds.max(1)` applied at the entry point exactly as
/// `submit_with_retry_with` does.
pub fn model_policy_trace(
    n: usize,
    rounds: u32,
    accepts: &dyn Fn(usize) -> bool,
    transport: &dyn Fn(usize) -> bool,
) -> Vec<usize> {
    let mut out = Vec::new();
    for _ in 0..rounds.max(1) {
        let mut accepted = false;
        let mut any_transport = false;
        for i in 0..n {
            out.push(i);
            if accepts(i) {
                accepted = true;
                break;
            }
            any_transport |= transport(i);
        }
        if accepted {
            return out;
        }
        if !any_transport {
            // Deterministic refusals everywhere: identical bytes
            // cannot succeed — the policy stops.
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::submit::{submit_with_retry_with, Endpoint, Submission};
    use std::cell::RefCell;
    use std::time::Duration;

    /// Drive the real retry policy with a scripted `send`, recording the
    /// actual visit sequence for comparison against the model. Refusals
    /// carry a transport-class detail when `transport(i)` (another
    /// round is worthwhile) and a deterministic one otherwise.
    fn scripted_trace(
        n: usize,
        rounds: u32,
        accepts: impl Fn(usize) -> bool,
        transport: impl Fn(usize) -> bool,
    ) -> (Vec<usize>, bool) {
        let eps: Vec<Endpoint> = (0..n)
            .map(|i| Endpoint::Http {
                url: format!("http://endpoint-{i}"),
                auth: None,
            })
            .collect();
        let visits: RefCell<Vec<usize>> = RefCell::new(Vec::new());
        let send = |ep: &Endpoint, _raw: &str| {
            let i = eps.iter().position(|e| e == ep).expect("known");
            visits.borrow_mut().push(i);
            Submission {
                accepted: accepts(i),
                txid: None,
                detail: if transport(i) {
                    "curl to :9 failed (transport)".to_string()
                } else {
                    "nonstandard".to_string()
                },
            }
        };
        let out =
            submit_with_retry_with(&eps, "ab", rounds, Duration::ZERO, &send);
        (visits.into_inner(), out.accepted)
    }

    #[test]
    fn trace_parity_with_production() {
        // head_accept_only_head: the private endpoint accepts, nothing
        // else is ever contacted.
        let (visits, accepted) =
            scripted_trace(3, 2, &|i| i == 0, &|_| false);
        assert!(accepted);
        assert_eq!(
            visits,
            model_policy_trace(3, 2, &|i| i == 0, &|_| false)
        );
        assert_eq!(visits, vec![0], "private accept contacts only [0]");

        // accept_is_last at a middle endpoint.
        let (visits, accepted) =
            scripted_trace(3, 2, &|i| i == 1, &|_| false);
        assert!(accepted);
        assert_eq!(
            visits,
            model_policy_trace(3, 2, &|i| i == 1, &|_| false)
        );
        assert_eq!(visits, vec![0, 1]);

        // All refuse with TRANSPORT failures: full sweeps, every
        // endpoint once per round, in priority order — never the same
        // endpoint back-to-back (n ≥ 2).
        let (visits, accepted) =
            scripted_trace(3, 3, &|_| false, &|_| true);
        assert!(!accepted);
        assert_eq!(
            visits,
            model_policy_trace(3, 3, &|_| false, &|_| true)
        );
        assert_eq!(visits.len(), 9);
        assert!(visits.windows(2).all(|w| w[0] != w[1]));

        // All refuse DETERMINISTICALLY (the block-803 class): exactly
        // one sweep — identical bytes are never re-sent.
        let (visits, accepted) =
            scripted_trace(3, 3, &|_| false, &|_| false);
        assert!(!accepted);
        assert_eq!(
            visits,
            model_policy_trace(3, 3, &|_| false, &|_| false)
        );
        assert_eq!(visits, vec![0, 1, 2], "no futile rounds");

        // rounds = 0 still sweeps once (production's rounds.max(1)).
        let (visits, accepted) =
            scripted_trace(2, 0, &|_| false, &|_| false);
        assert!(!accepted);
        assert_eq!(
            visits,
            model_policy_trace(2, 0, &|_| false, &|_| false)
        );
        assert_eq!(visits, vec![0, 1]);

        // trace_length_le across the battery.
        for rounds in [0u32, 1, 2, 5] {
            let (visits, _) =
                scripted_trace(3, rounds, &|_| false, &|_| true);
            assert!(
                visits.len() <= rounds.max(1) as usize * 3,
                "bounded work (rounds {rounds})"
            );
        }
    }

    #[test]
    fn stateful_second_sweep_acceptance_keeps_the_theorem_shape() {
        // Endpoints can change their verdict between rounds (an endpoint
        // recovers — a TRANSPORT-class failure, exactly the class that
        // earns another round); the model's per-index abstraction does
        // not cover that, but the theorems' SHAPE still holds: the
        // acceptance is the last visit and nothing follows it.
        let calls = RefCell::new(0usize);
        let eps = vec![
            Endpoint::Rpc { port: 18443 },
            Endpoint::Http {
                url: "https://submit.example/tx".into(),
                auth: None,
            },
        ];
        let visits: RefCell<Vec<usize>> = RefCell::new(Vec::new());
        let send = |ep: &Endpoint, _raw: &str| {
            let i = eps.iter().position(|e| e == ep).expect("known");
            visits.borrow_mut().push(i);
            let mut c = calls.borrow_mut();
            *c += 1;
            Submission {
                accepted: *c == 4, // refuse 3, accept the 4th call
                txid: None,
                detail: "curl to :9 failed (transport)".to_string(),
            }
        };
        let out =
            submit_with_retry_with(&eps, "ab", 3, Duration::ZERO, &send);
        assert!(out.accepted);
        assert_eq!(
            visits.into_inner(),
            vec![0, 1, 0, 1],
            "one full sweep, then the private endpoint again, accepted \
             last — nothing after"
        );
    }
}
