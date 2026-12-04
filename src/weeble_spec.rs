//! Lean 4 verification spec for the weeble claim anchor
//! (`weeble.rs`, `--enforce-anchor` in `hashrate.rs`).
//!
//! The anchor triple `(weeble, height, wobble)` rides every hashrate
//! window claim; the verifier's whole check rests on one arithmetic
//! fact — the triple is a redundant encoding of the claim's mint time.
//! That fact and its consequences are the theorems here, over the exact
//! Nat model of the production f64 functions:
//!
//!   - `euclidean_identity` — `weeble t H * H + wobble t H = t`: the
//!     reconstruction the freshness check performs is the claim time,
//!     exactly (Euclidean division; the sentinel branch is excluded by
//!     the positive-height hypothesis the verifier enforces).
//!   - `wobble_lt` — the wobble always lies in `[0, H)`: the freshness
//!     window is well-defined.
//!   - `freshness_reduces` — checking bounds on the reconstructed
//!     anchor is the SAME proposition as checking bounds on the mint
//!     time: the verifier's one multiply-add is a complete freshness
//!     test, not an approximation.
//!   - `foreign_detected` — the height-tolerance check is complete:
//!     chains further apart than the tolerance can never pass it.
//!
//! The production fns are f64; the model-parity tests below pin them to
//! the Nat model on sampled inputs (the hashrate_spec pattern).
//! Checking: `scripts/verify-spec.sh`.

use lean_spec::lean_spec;

lean_spec! {
    emit_weeble_lean;

    raw: r#"/-- Seconds per block (the cadence fingerprint), exact model of
`weeble::weeble`. Height 0 is the sentinel branch (chain unreachable),
matching the production function. -/
def weebleN (t H : Nat) : Nat := if H = 0 then 0 else t / H

/-- Position inside the current height cycle, exact model of
`weeble::wobble`. Same sentinel. -/
def wobbleN (t H : Nat) : Nat := if H = 0 then 0 else t % H

/-- The wobble always lies inside the current height cycle: the
freshness window is well-defined. -/
theorem wobble_lt (t H : Nat) (h : 0 < H) : wobbleN t H < H := by
  simp only [wobbleN, if_neg (Nat.ne_of_gt h)]
  exact Nat.mod_lt t h

/-- The load-bearing identity: the anchor triple reconstructs the
claim's mint time exactly. This is Euclidean division — the verifier's
freshness check is one multiply-add, with no approximation. -/
theorem euclidean_identity (t H : Nat) (h : 0 < H) :
    weebleN t H * H + wobbleN t H = t := by
  simp only [weebleN, wobbleN, if_neg (Nat.ne_of_gt h)]
  rw [Nat.mul_comm]
  exact Nat.div_add_mod t H

/-- Freshness soundness, both directions: bounding the reconstructed
anchor is EQUIVALENT to bounding the true mint time. With
`F` the future-tolerance and `A` the max age, the verifier's
`anchor_check` accepts exactly the claims whose mint time lies in
`[now - A, now + F]`. -/
theorem freshness_reduces (t now H A F : Nat) (h : 0 < H) :
    (weebleN t H * H + wobbleN t H ≤ now + F ∧
      now ≤ weebleN t H * H + wobbleN t H + A) ↔
    (t ≤ now + F ∧ now ≤ t + A) := by
  rw [euclidean_identity t H h]

/-- The same-chain tolerance check is complete: heights further apart
than the tolerance can never pass it, no matter what the claim says. -/
theorem foreign_detected (Hc Ho TOL : Nat)
    (h : Ho + TOL < Hc ∨ Hc + TOL < Ho) :
    ¬ (Hc ≤ Ho + TOL ∧ Ho ≤ Hc + TOL) := by
  omega
"#;
}

#[cfg(test)]
mod parity_tests {
    /// The production f64 functions agree with the proved Nat model on
    /// sampled inputs, including the live-captured anchors from the
    /// 2026-12-04 two-machine run (heights 107 and 256).
    #[test]
    fn production_matches_the_nat_model() {
        for (t, h) in [
            (1_796_425_233.0_f64, 256_u64),
            (1_796_425_221.0, 107),
            (1_796_000_500.0, 1000),
            (999.0, 7),
            (600_123_456.7, 1_000_000),
        ] {
            let wbl = crate::weeble::weeble(t, h);
            let wob = crate::weeble::wobble(t, h);
            // model: t / H and t % H over the floored integer time
            let ti = t.floor() as u64;
            assert_eq!(wbl as u64, ti / h, "weeble({t}, {h})");
            assert_eq!(wob as u64, ti % h, "wobble({t}, {h})");
            // the identity the verifier relies on
            assert_eq!(
                wbl * h as f64 + wob,
                (ti / h * h + ti % h) as f64
            );
        }
    }

    /// The sentinel branch: height 0 maps to 0 in both model branches.
    #[test]
    fn sentinel_matches() {
        assert_eq!(crate::weeble::weeble(1_796_000_000.0, 0), 0.0);
        assert_eq!(crate::weeble::wobble(1_796_000_000.0, 0), 0.0);
    }
}
