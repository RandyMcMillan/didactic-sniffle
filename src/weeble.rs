//! The weeble claim anchor — formula credit: asyncgit's `weeble` and
//! `wobble` modules (gnostr repo). Two pure functions of (logical time,
//! block height) that anyone can recompute from public mesh state:
//!
//! - **weeble = time / height** — the network's average seconds per
//!   block: a slowly drifting cadence fingerprint that differs by
//!   orders of magnitude across chains, so an anchor stamped with it
//!   cannot collide across meshes or chain states.
//! - **wobble = time % height** — cycles every second and wraps at each
//!   new height: a freshness token. A replayed claim's wobble no longer
//!   matches the current window, which gives attestations replay
//!   resistance without any new secret material.
//!
//! Both take the BFT LOGICAL clock, not the wall clock: wobble
//! agreement between nodes then doubles as a live clock-convergence
//! proof. Height is the claimant's own chain view — on a single-chain
//! mesh every node computes the same anchor; divergent heights across
//! a mesh expose chain divergence rather than hiding it.

/// Average seconds per block at (`logical_ts`, `height`), floored to
/// whole seconds like the asyncgit reference. 0 when `height` is 0
/// (chain unknown / pre-genesis), matching the reference's sentinel.
pub fn weeble(logical_ts: f64, height: u64) -> f64 {
    if height == 0 {
        return 0.0;
    }
    (logical_ts / height as f64).floor()
}

/// Position inside the current cadence cycle: `logical_ts % height`,
/// floored. 0 when `height` is 0.
pub fn wobble(logical_ts: f64, height: u64) -> f64 {
    if height == 0 {
        return 0.0;
    }
    (logical_ts % height as f64).floor()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_height_is_the_zero_sentinel() {
        assert_eq!(weeble(1_796_000_000.0, 0), 0.0);
        assert_eq!(wobble(1_796_000_000.0, 0), 0.0);
    }

    #[test]
    fn weeble_is_floored_seconds_per_block() {
        // 600_000_000 s over 1_000_000 blocks = 600 s/block exactly.
        assert_eq!(weeble(600_000_000.0, 1_000_000), 600.0);
        // asyncgit reference: mainnet-shaped values floor to ~600.
        assert_eq!(weeble(600_123_456.7, 1_000_000), 600.0);
    }

    #[test]
    fn wobble_cycles_and_wraps_with_height() {
        assert_eq!(wobble(1_000_007.0, 100), 7.0);
        // one height later the window wraps: same clock, new height
        // (1_000_007 = 101 * 9901 + 6)
        assert_eq!(wobble(1_000_007.0, 101), 6.0);
        // wobble is always inside [0, height)
        let w = wobble(1_796_418_900.0, 4418);
        assert!((0.0..4418.0).contains(&w));
    }

    #[test]
    fn anchor_distinguishes_chain_states() {
        // the same instant anchored on two chains never collides
        let t = 1_796_418_900.0;
        assert_ne!(weeble(t, 4_418), weeble(t, 920_000));
        assert_ne!(wobble(t, 4_418), wobble(t, 920_000));
    }
}
