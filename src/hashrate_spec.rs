//! Lean 4 verification spec for the pool-verified hash-rate score
//! (`hashrate::window_score`, docs/DECENTRALIZED_MINING_STRATEGY.md —
//! "Why the score cannot be faked").
//!
//! The headline score is `accepted_shares × 2^target_bits / window_secs`
//! in f64. The accounting claims made in prose there become theorems
//! here, stated over the exact integer work numerator:
//!
//!   - `share_work_verified` — the UInt64 bridge: the fixed-width
//!     numerator equals the mathematical product while it fits in 64
//!     bits (explicit no-overflow precondition).
//!   - `expected_work_mono_accepted` — more accepted shares, at least as
//!     much work: withholding shares can only LOWER a miner's score.
//!   - `expected_work_mono_bits` — a higher target credits at least as
//!     much work per share.
//!   - `expected_work_zero` — no accepted shares, zero work: there is no
//!     free lunch in the score.
//!   - `score_mono` — dividing by the window length preserves the order,
//!     so the per-second headline score inherits all of the above.
//!
//! Model vs production: `window_score` computes in f64. `2^bits` is
//! exact in f64 for the protocol's target bits, the product
//! `accepted * 2^bits` is exact below 2^53, and division by 1.0 is
//! exact — the parity test pins production to the integer model over
//! that range, and a sweep demonstrates the monotonicity the theorems
//! prove. Checking: `scripts/verify-spec.sh`.

use lean_spec::lean_spec;

lean_spec! {
    emit_hashrate_lean;

    /// Expected-work numerator for one window: accepted shares times the
    /// per-share target work (2^target_bits), in fixed width.
    fn share_work(accepted: u64, work_per_share: u64) -> u64 [
        pre: "accepted.toNat * work_per_share.toNat < UInt64.size",
        spec: "(share_work accepted work_per_share).toNat = accepted.toNat * work_per_share.toNat",
        tactic: "intro accepted work_per_share h; simp [share_work, UInt64.toNat_mul, Nat.mod_eq_of_lt h]"
    ] {
        accepted * work_per_share
    }

    raw: r#"/-- Expected work of a measurement window in exact arithmetic:
accepted shares times 2^target_bits of expected hashes per share. -/
def expected_work (accepted : Nat) (share_bits : Nat) : Nat :=
  accepted * 2 ^ share_bits

/-- More accepted shares, at least as much work: withholding shares can
only lower a miner's score. -/
theorem expected_work_mono_accepted (a1 a2 b : Nat) (h : a1 ≤ a2) :
    expected_work a1 b ≤ expected_work a2 b := by
  simp only [expected_work]
  exact Nat.mul_le_mul_right (2 ^ b) h

/-- A higher target credits at least as much work per accepted share. -/
theorem expected_work_mono_bits (a b1 b2 : Nat) (h : b1 ≤ b2) :
    expected_work a b1 ≤ expected_work a b2 := by
  simp only [expected_work]
  exact Nat.mul_le_mul_left a (Nat.pow_le_pow_right (by decide) h)

/-- No accepted shares, no work: the score has no free lunch. -/
theorem expected_work_zero (b : Nat) : expected_work 0 b = 0 := by
  simp [expected_work]

/-- Dividing by the window length preserves the work order, so the
per-second headline score inherits the numerator's monotonicity. -/
theorem score_mono (w1 w2 s : Nat) (h : w1 ≤ w2) :
    w1 / s ≤ w2 / s :=
  Nat.div_le_div_right h"#;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_matches_production_window_score() {
        // secs = 1.0 makes the f64 division exact; accepted * 2^bits
        // below 2^53 keeps the f64 product exact, so production equals
        // the integer model bit for bit over this range.
        for accepted in [0u64, 1, 2, 3, 17, 1000, 1_000_000] {
            for bits in [0u32, 1, 8, 12, 20, 24] {
                let Some(work) = accepted.checked_shl(bits) else {
                    continue;
                };
                if work >= (1u64 << 53) {
                    continue;
                }
                let model = share_work(accepted, 1u64 << bits);
                let prod = crate::hashrate::window_score(
                    accepted, bits, 1.0,
                );
                assert_eq!(
                    prod, model as f64,
                    "model must match production (accepted {accepted}, \
                     bits {bits})"
                );
            }
        }
    }

    #[test]
    fn production_score_is_monotone_in_accepted() {
        // The verified theorem is about the integer numerator; f64
        // multiplication and division by positive values are monotone,
        // so the production score inherits it. Sweep to demonstrate.
        let bits = 12u32;
        let secs = 30.0;
        let mut prev = crate::hashrate::window_score(0, bits, secs);
        assert_eq!(prev, 0.0, "no shares, no score");
        for accepted in 1..10_000u64 {
            let score =
                crate::hashrate::window_score(accepted, bits, secs);
            assert!(
                score >= prev,
                "score must not decrease (accepted {accepted})"
            );
            prev = score;
        }
    }
}
