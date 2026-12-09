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
//! The module also carries the verifier's WINDOW ADMISSION gate
//! (`hashrate::window_sane`, the strategy doc's "No stretched window" —
//! the third pillar of the anti-fake triad next to `GnostrVerifyShare`'s
//! acceptance policy and `GnostrHashrate`'s score monotonicity):
//!
//!   - `sane_no_backdating` / `sane_bounded_lead` /
//!     `sane_positive_duration` / `sane_bounded_duration` — every
//!     admitted window starts within 5 s of the verifier's consensus
//!     now, opens within the lead bound, and spans at most the protocol
//!     maximum.
//!   - `sane_arrival_horizon` — the composite: a share counted for a
//!     sane window (in-window and inside the arrival bound) arrived
//!     within a bounded horizon around the verifier's now — no credit
//!     from the far future or the deep past.
//!
//! Finally, the module proves the PoW IDENTITY sound
//! (`hashrate::share_hash`'s preimage `start|miner|nonce`):
//!
//!   - `shareDecode_encode` / `sharePreimage_injective` — distinct
//!     (window, miner, nonce) triples have distinct preimages, even
//!     with '|' characters in miner names: the digit-pure numeric
//!     fields (f64/u64 Display never contain '|') force the split
//!     points. A preimage collision would let one identity's share
//!     count for another, defeating the dedupe set and per-miner
//!     scoring; SHA-256 collision resistance lifts
//!     preimage-distinctness to hash-distinctness.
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
    ite_false, Bool.false_eq_true]

/-- The window-announcement sanity gate (`hashrate::window_sane`,
docs/DECENTRALIZED_MINING_STRATEGY.md "No stretched window"), in exact
arithmetic: not backdated (`now < start + 5` is the Nat-faithful form
of `start > now - 5`), lead-bounded, positively lasting, and
duration-bounded (`fin ≤ start + maxLen` is `end - start ≤ maxLen`
without truncated subtraction). Times model as Nat; the production
predicate is pure order arithmetic on f64, which exact arithmetic
mirrors at any magnitude where the constants are exact. -/
def windowSane (now start fin maxLead maxLen : Nat) : Bool :=
  decide (now < start + 5) &&
  decide (start < now + maxLead) &&
  decide (start < fin) &&
  decide (fin ≤ start + maxLen)

/-- Admission implies the backdating bound: a sane window starts within
5 seconds of the verifier's consensus now. -/
theorem sane_no_backdating {now start fin maxLead maxLen : Nat}
    (h : windowSane now start fin maxLead maxLen = true) :
    now < start + 5 := by
  simp only [windowSane, Bool.and_eq_true, decide_eq_true_eq] at h
  obtain ⟨⟨⟨h1, _⟩, _⟩, _⟩ := h
  exact h1

/-- Admission implies the lead bound: no window opening far in the
verifier's future. -/
theorem sane_bounded_lead {now start fin maxLead maxLen : Nat}
    (h : windowSane now start fin maxLead maxLen = true) :
    start < now + maxLead := by
  simp only [windowSane, Bool.and_eq_true, decide_eq_true_eq] at h
  obtain ⟨⟨⟨_, h2⟩, _⟩, _⟩ := h
  exact h2

/-- Admission implies positive duration. -/
theorem sane_positive_duration {now start fin maxLead maxLen : Nat}
    (h : windowSane now start fin maxLead maxLen = true) :
    start < fin := by
  simp only [windowSane, Bool.and_eq_true, decide_eq_true_eq] at h
  obtain ⟨⟨_, h3⟩, _⟩ := h
  exact h3

/-- Admission implies the duration bound — the "no stretched window"
pillar: a window can never span more than the protocol maximum. -/
theorem sane_bounded_duration {now start fin maxLead maxLen : Nat}
    (h : windowSane now start fin maxLead maxLen = true) :
    fin ≤ start + maxLen := by
  simp only [windowSane, Bool.and_eq_true, decide_eq_true_eq] at h
  obtain ⟨_, h4⟩ := h
  exact h4

/-- The composite freshness horizon: a share counted for a sane window
(in-window, and inside the verifier's arrival bound
`start ≤ receipt ≤ fin + grace`) arrived within the bounded horizon
around the verifier's now — no credit from the far future, none from
the deep past. With the trace theorems this closes the freshness story:
every accepted share was mined inside a bounded, fresh window. -/
theorem sane_arrival_horizon
    {now start fin maxLead maxLen grace receipt : Nat}
    (h : windowSane now start fin maxLead maxLen = true)
    (harr_lo : start ≤ receipt) (harr_hi : receipt ≤ fin + grace) :
    now < receipt + 5 ∧
      receipt ≤ now + maxLead + maxLen + grace := by
  simp only [windowSane, Bool.and_eq_true, decide_eq_true_eq] at h
  obtain ⟨⟨⟨h1, h2⟩, h3⟩, h4⟩ := h
  omega

/-- Split a list at the first occurrence of `stop` (self-contained copy
of the anchor module's helper — each Lean module stands alone). -/
def takeUntil (stop : Char) : List Char → Option (List Char × List Char)
  | [] => none
  | x :: xs =>
    if x == stop then some ([], xs)
    else (takeUntil stop xs).map fun (pre, rest) => (x :: pre, rest)

theorem takeUntil_append {stop : Char} {xs rest : List Char}
    (h : ∀ c ∈ xs, c ≠ stop) :
    takeUntil stop (xs ++ stop :: rest) = some (xs, rest) := by
  induction xs with
  | nil => simp [takeUntil]
  | cons c xs ih =>
    have hc : c ≠ stop := h c (by simp)
    have hrest := ih (fun c' hc' => h c' (by simp [hc']))
    simp [takeUntil, hc, hrest]

/-- The share PoW preimage (`hashrate::share_hash`):
`start | miner | nonce`. The window start and nonce render digit-pure
(f64 Display and u64 Display never contain '|'); the miner name is
arbitrary wire data. -/
def sharePreimage (startR miner nonceR : List Char) : List Char :=
  startR ++ '|' :: (miner ++ '|' :: nonceR)

/-- The preimage decoder: the first '|' ends the start field (start is
'|'-free); the nonce is '|-free, so the last '|' — found by splitting
the reverse — begins the nonce field. The miner name is whatever lies
between, '|' characters included. -/
def shareDecode (s : List Char) :
    Option (List Char × List Char × List Char) := do
  let (startR, rest) ← takeUntil '|' s
  let (nonceRev, minerRev) ← takeUntil '|' rest.reverse
  some (startR, minerRev.reverse, nonceRev.reverse)

/-- Roundtrip: the decoder inverts the encoder whenever the numeric
fields are '|'-free — the miner name needs no restriction. -/
theorem shareDecode_encode {startR miner nonceR : List Char}
    (hstart : ∀ c ∈ startR, c ≠ '|')
    (hnonce : ∀ c ∈ nonceR, c ≠ '|') :
    shareDecode (sharePreimage startR miner nonceR) =
      some (startR, miner, nonceR) := by
  have h1 : takeUntil '|' (sharePreimage startR miner nonceR) =
      some (startR, miner ++ '|' :: nonceR) :=
    takeUntil_append hstart
  have hnr : ∀ c ∈ nonceR.reverse, c ≠ '|' := by
    intro c hc
    rw [List.mem_reverse] at hc
    exact hnonce c hc
  have h2 : takeUntil '|' (nonceR.reverse ++ '|' :: miner.reverse) =
      some (nonceR.reverse, miner.reverse) := takeUntil_append hnr
  simp [shareDecode, h1, h2]

/-- The PoW identity is sound: distinct (window, miner, nonce) triples
have distinct preimages — even with '|' characters in miner names, the
digit-pure numeric fields force the split points. A collision here
would let one identity's share count for another, silently defeating
the dedupe set and per-miner scoring; this theorem is why that cannot
happen. (SHA-256 collision resistance lifts preimage-distinctness to
hash-distinctness.) -/
theorem sharePreimage_injective {a1 m1 n1 a2 m2 n2 : List Char}
    (ha1 : ∀ c ∈ a1, c ≠ '|') (hn1 : ∀ c ∈ n1, c ≠ '|')
    (ha2 : ∀ c ∈ a2, c ≠ '|') (hn2 : ∀ c ∈ n2, c ≠ '|')
    (h : sharePreimage a1 m1 n1 = sharePreimage a2 m2 n2) :
    a1 = a2 ∧ m1 = m2 ∧ n1 = n2 := by
  have h1 := shareDecode_encode (miner := m1) ha1 hn1
  have h2 := shareDecode_encode (miner := m2) ha2 hn2
  rw [h] at h1
  rw [h2] at h1
  have h3 := Option.some.inj h1
  obtain ⟨e1, e23⟩ := Prod.mk.inj h3
  obtain ⟨e2, e3⟩ := Prod.mk.inj e23
  exact ⟨e1.symm, e2.symm, e3.symm⟩"#;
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

/// Executable mirror of the Lean `sharePreimage` — expression-identical
/// to the format string inside `hashrate::share_hash`; the parity test
/// compares double-SHA256 outputs.
pub fn model_share_preimage(start: f64, miner: &str, nonce: u64) -> String {
    format!("{start}|{miner}|{nonce}")
}

/// Executable mirror of the Lean `windowSane` — kept
/// expression-identical to production's `hashrate::window_sane`; the
/// parity test pins the two on a boundary grid.
pub fn model_window_sane(
    now: f64,
    start: f64,
    fin: f64,
    max_lead: f64,
    max_len: f64,
) -> bool {
    start > now - 5.0
        && start < now + max_lead
        && fin > start
        && fin - start <= max_len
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

    #[test]
    fn window_sane_matches_production_on_a_boundary_grid() {
        // Parity with the extracted production predicate over a grid
        // straddling every boundary of the gate.
        let now = 1_700_000_000.0f64;
        for start_off in [-10.0, -5.0, -4.999, -1.0, 0.0, 1.0, 29.0, 30.0, 31.0]
        {
            for len in [0.0, 0.5, 4.0, 30.0, 30.001, 60.0] {
                let start = now + start_off;
                let fin = start + len;
                for (lead, max_len) in
                    [(30.0, 30.0), (60.0, 30.0), (30.0, 60.0)]
                {
                    assert_eq!(
                        model_window_sane(now, start, fin, lead, max_len),
                        crate::hashrate::window_sane(
                            now, start, fin, lead, max_len
                        ),
                        "model must match production (start_off \
                         {start_off}, len {len}, lead {lead}, \
                         max_len {max_len})"
                    );
                }
            }
        }
    }

    #[test]
    fn window_gate_bounds_demonstrated() {
        // The four admission bounds of the verified gate, on concrete
        // values: each violation is rejected, and an admitted window
        // satisfies the arrival horizon.
        let (now, lead, max_len, grace) =
            (1_000.0f64, 30.0f64, 30.0f64, 2.0f64);
        // Backdated beyond 5s.
        assert!(!model_window_sane(now, now - 6.0, now - 2.0, lead, max_len));
        // Too far in the future.
        assert!(!model_window_sane(
            now,
            now + 31.0,
            now + 35.0,
            lead,
            max_len
        ));
        // Zero duration.
        assert!(!model_window_sane(now, now, now, lead, max_len));
        // Stretched past the protocol maximum.
        assert!(!model_window_sane(now, now, now + 31.0, lead, max_len));
        // Admitted: inside the horizon.
        let (start, fin) = (now + 1.0, now + 25.0);
        assert!(model_window_sane(now, start, fin, lead, max_len));
        for receipt in [start, (start + fin) / 2.0, fin + grace] {
            assert!(receipt >= start && receipt <= fin + grace);
            assert!(
                receipt <= now + lead + max_len + grace,
                "arrival horizon (receipt {receipt})"
            );
            assert!(now < receipt + 5.0, "no credit from the deep past");
        }
    }

    fn sha256d(b: &[u8]) -> [u8; 32] {
        use sha2::{Digest, Sha256};
        let first = Sha256::digest(b);
        let second = Sha256::digest(first);
        let mut out = [0u8; 32];
        out.copy_from_slice(&second);
        out
    }

    #[test]
    fn model_preimage_matches_share_hash() {
        // Parity: the verified encoding IS the production preimage —
        // double-SHA256 of the model equals share_hash, across plain,
        // fractional, and adversarial ('|'-carrying, empty) miner names.
        for start in [1.0f64, 1_700_000_000.0, 0.5, 12345.25] {
            for miner in ["m", "miner-1", "", "a|b", "we|rd|name"] {
                for nonce in [0u64, 7, u64::MAX] {
                    assert_eq!(
                        sha256d(
                            model_share_preimage(start, miner, nonce)
                                .as_bytes()
                        ),
                        crate::hashrate::share_hash(start, miner, nonce),
                        "preimage parity ({start}, {miner:?}, {nonce})"
                    );
                }
            }
        }
    }

    #[test]
    fn preimage_identity_holds_even_with_pipe_miners() {
        // sharePreimage_injective demonstrated: confusable triples —
        // pipes shifted between fields, digits that could regroup —
        // all hash distinctly, because the digit-pure numeric fields
        // force the split points.
        let triples: [(f64, &str, u64); 6] = [
            (1.0, "2|3", 4),   // "1|2|3|4"
            (1.0, "2", 34),    // "1|2|34" — not "1|2|3|4"
            (1.0, "2|3|4", 0), // "1|2|3|4|0"
            (12.0, "3", 4),    // "12|3|4"
            (1.0, "", 0),      // "1||0"
            (1.0, "|", 0),     // "1|||0"
        ];
        let mut hashes = std::collections::HashSet::new();
        for &(start, miner, nonce) in &triples {
            let h = crate::hashrate::share_hash(start, miner, nonce);
            assert!(
                hashes.insert(h),
                "preimage collision at ({start}, {miner:?}, {nonce})"
            );
        }
        // The well-formedness premise: f64 renderings never contain
        // '|' — including the special values.
        for v in [
            0.0f64,
            -0.0,
            1.5,
            -42.0,
            1e300,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NAN,
        ] {
            assert!(
                !format!("{v}").contains('|'),
                "f64 Display must be pipe-free ({v})"
            );
        }
    }
}
