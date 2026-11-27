//! Byzantine fault-tolerant time synchronization for the gnostr-pool mesh.
//!
//! Port of the BFT clock from gnostr-p2p (`src/time.rs`, algorithm described
//! in `docs/BFT_TIME.md`), reduced to `std` so the core crate stays
//! dependency-free. Transport is not part of this module: peers exchange
//! samples over the kubo pubsub control topic (see `src/bin/gnostr-time-sync.rs`).
//!
//! Model: each peer estimate `e_i = (d_i, a_i)` is a clock-difference guess
//! with an accuracy bound. Tolerating `f` Byzantine peers requires at least
//! `2f + 1` estimates. The consensus window is Marzullo's: `m_min` is the
//! `(f+1)`-th largest lower bound `d_i - a_i`, `m_max` the `(f+1)`-th smallest
//! upper bound `d_i + a_i`; sync proceeds only when `m_min <= m_max`, slewing
//! toward the window midpoint. The logical clock is monotonic and checkpoints
//! its adjustment to disk.
//!
//! Note: `docs/BFT_TIME.md` §3.2 writes the window as `sorted(d+a)[f]` /
//! `sorted(d-a)[n-1-f]`. Those index expressions swap the roles of the two
//! bounds — evaluated literally, the window is empty whenever agreeing peers
//! have any accuracy bound `a > 0` (and with `n = 2f+1` it is *always* empty),
//! so a mesh of well-synced nodes would never sync. We implement the bound
//! selection as described by the surrounding text ("reject outliers, update
//! only when sufficient agreement exists"), which is classic Marzullo; the
//! reference implementation's own multi-peer test values produce the same
//! result under both readings.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// How long without a successful sync before the clock turns Unreliable.
const STALE_AFTER: Duration = Duration::from_secs(300);
/// Slew correction clamp: the logical clock may run at most ±0.5% fast/slow.
const MAX_SLEW_DEVIATION: f64 = 0.005;

fn system_unix() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

/// Synchronization status of the clock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClockStatus {
    /// Initial state, not yet synchronized.
    Init,
    /// Synchronized with peers (offset below the slew threshold).
    Synced,
    /// Adjusting gradually toward the consensus offset.
    Slewing,
    /// Clock is unreliable (consensus failure or stale sync).
    Unreliable(String),
}

impl ClockStatus {
    pub fn label(&self) -> &str {
        match self {
            ClockStatus::Init => "init",
            ClockStatus::Synced => "synced",
            ClockStatus::Slewing => "slewing",
            ClockStatus::Unreliable(_) => "unreliable",
        }
    }
}

/// One peer's time estimate: clock difference `d` in seconds with accuracy
/// bound `a` (the peer's true offset lies in `d ± a`).
#[derive(Debug, Clone, Copy)]
pub struct Estimation {
    pub d: f64,
    pub a: f64,
}

/// Core synchronization state machine with monotonicity and persistence.
pub struct SyncState {
    /// Logical-clock reference: unix seconds at `base_instant`.
    base_unix: f64,
    base_instant: Instant,
    /// Slew rate (1.0 = no adjustment).
    slew_rate: f64,
    persistence_path: PathBuf,
    /// Last timestamp handed out; guarantees strict monotonicity.
    last_emitted: f64,
    last_sync_success: Instant,
    /// Byzantine fault budget: at least `2f + 1` estimates are required.
    pub f: usize,
    pub status: ClockStatus,
    /// Set when the clock degrades; the transport layer should gossip it.
    pub pending_alert: Option<String>,
}

impl SyncState {
    /// Create a clock with fault budget `f`, resuming slew/offset state from
    /// `storage_file` when a checkpoint exists.
    ///
    /// Checkpoint format (two lines): `adjustment_ns` then `slew_rate`.
    pub fn new(f: usize, storage_file: &Path) -> Self {
        let mut base_unix = system_unix();
        let mut slew_rate = 1.0;
        let mut status = ClockStatus::Init;
        if let Ok(text) = std::fs::read_to_string(storage_file) {
            let mut lines = text.lines();
            if let (Some(adj), Some(slew)) = (
                lines.next().and_then(|l| l.trim().parse::<i64>().ok()),
                lines.next().and_then(|l| l.trim().parse::<f64>().ok()),
            ) {
                base_unix = system_unix() + adj as f64 / 1e9;
                slew_rate = slew;
                status = ClockStatus::Synced;
            }
        }
        SyncState {
            base_unix,
            base_instant: Instant::now(),
            slew_rate,
            persistence_path: storage_file.to_path_buf(),
            last_emitted: system_unix(),
            last_sync_success: Instant::now(),
            f,
            status,
            pending_alert: None,
        }
    }

    /// Current logical time (unix seconds), strictly monotonic. Marks the
    /// clock Unreliable when no successful sync happened recently.
    pub fn logical_unix(&mut self) -> f64 {
        let elapsed = self.base_instant.elapsed().as_secs_f64();
        let mut current = self.base_unix + elapsed * self.slew_rate;
        // f64 unix seconds has ~238ns resolution at present-day magnitude;
        // 1µs is a safe strictly-forward step.
        if current <= self.last_emitted {
            current = self.last_emitted + 1e-6;
        }
        self.last_emitted = current;
        if self.last_sync_success.elapsed() > STALE_AFTER
            && !matches!(self.status, ClockStatus::Unreliable(_))
        {
            self.pending_alert = Some("Consensus Lost".into());
            self.status = ClockStatus::Unreliable("Timeout".into());
        }
        current
    }

    /// Current offset of the logical clock from system time, milliseconds.
    pub fn offset_ms(&self) -> i64 {
        ((self.last_emitted - system_unix()) * 1000.0).round() as i64
    }

    pub fn slew_rate(&self) -> f64 {
        self.slew_rate
    }

    pub fn last_sync_secs_ago(&self) -> u64 {
        self.last_sync_success.elapsed().as_secs()
    }

    /// Apply a BFT sync round from peer estimates. No-op when fewer than
    /// `2f + 1` estimates are given. On a collapsed consensus window the
    /// clock turns Unreliable and a "Byzantine Partition" alert is queued.
    pub fn apply_bft_sync(&mut self, estimates: &[Estimation]) {
        let n = estimates.len();
        if n < 2 * self.f + 1 {
            return;
        }
        let mut lowers: Vec<f64> =
            estimates.iter().map(|e| e.d - e.a).collect();
        let mut uppers: Vec<f64> =
            estimates.iter().map(|e| e.d + e.a).collect();
        lowers.sort_by(|a, b| {
            a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal)
        });
        uppers.sort_by(|a, b| {
            a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal)
        });

        // Marzullo window: tolerate f liars, so the window must be covered by
        // at least n - f estimate intervals.
        let m_min = lowers[n - 1 - self.f]; // (f+1)-th largest lower bound
        let m_max = uppers[self.f]; // (f+1)-th smallest upper bound

        if m_min <= m_max {
            let offset = (m_min + m_max) / 2.0;
            let now = self.logical_unix();
            self.base_unix = now;
            self.base_instant = Instant::now();
            self.slew_rate = 1.0
                + (offset / 30.0)
                    .clamp(-MAX_SLEW_DEVIATION, MAX_SLEW_DEVIATION);
            self.last_sync_success = Instant::now();
            self.status = if offset.abs() < 0.01 {
                ClockStatus::Synced
            } else {
                ClockStatus::Slewing
            };
            self.persist(now);
        } else {
            self.status = ClockStatus::Unreliable("Byzantine Error".into());
            self.pending_alert = Some("Byzantine Partition".into());
        }
    }

    fn persist(&self, logical_now: f64) {
        let adjustment_ns =
            ((logical_now - system_unix()) * 1e9).round() as i64;
        let _ = std::fs::write(
            &self.persistence_path,
            format!("{adjustment_ns}\n{}\n", self.slew_rate),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_clock_file(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "bft-time-test-{}-{}.clk",
            std::process::id(),
            tag
        ))
    }

    #[test]
    fn init_with_fault_budget() {
        let path = temp_clock_file("init");
        let _ = std::fs::remove_file(&path);
        let state = SyncState::new(1, &path);
        assert_eq!(state.f, 1);
        assert_eq!(state.status, ClockStatus::Init);
        assert!((state.slew_rate() - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn logical_clock_is_monotonic() {
        let path = temp_clock_file("mono");
        let _ = std::fs::remove_file(&path);
        let mut state = SyncState::new(1, &path);
        let mut prev = state.logical_unix();
        for _ in 0..1000 {
            let now = state.logical_unix();
            assert!(now > prev, "clock went backwards: {now} <= {prev}");
            prev = now;
        }
    }

    #[test]
    fn rejects_insufficient_peers() {
        let path = temp_clock_file("few");
        let _ = std::fs::remove_file(&path);
        let mut state = SyncState::new(1, &path);
        let slew_before = state.slew_rate();
        // f = 1 requires >= 3 estimates; give 2.
        state.apply_bft_sync(&[
            Estimation { d: 0.5, a: 0.1 },
            Estimation { d: 0.5, a: 0.1 },
        ]);
        assert_eq!(state.slew_rate(), slew_before);
        assert_eq!(state.status, ClockStatus::Init);
    }

    #[test]
    fn syncs_with_valid_peer_set() {
        let path = temp_clock_file("valid");
        let _ = std::fs::remove_file(&path);
        let mut state = SyncState::new(1, &path);
        // Three agreeing estimates, all near +0.2s.
        let estimates = [
            Estimation { d: 0.20, a: 0.05 },
            Estimation { d: 0.21, a: 0.05 },
            Estimation { d: 0.19, a: 0.05 },
        ];
        state.apply_bft_sync(&estimates);
        assert!(matches!(
            state.status,
            ClockStatus::Synced | ClockStatus::Slewing
        ));
        assert!((state.slew_rate() - 1.0).abs() <= MAX_SLEW_DEVIATION);
        // Checkpoint written.
        assert!(path.exists());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn consensus_rejects_byzantine_outlier() {
        let path = temp_clock_file("outlier");
        let _ = std::fs::remove_file(&path);
        let mut state = SyncState::new(1, &path);
        // Four honest peers near +0.006s, one Byzantine peer claiming +0.25s
        // (same values as the reference implementation's multi-peer test).
        let estimates = [
            Estimation { d: 0.005, a: 0.001 },
            Estimation { d: 0.005, a: 0.001 },
            Estimation { d: 0.007, a: 0.001 },
            Estimation { d: 0.007, a: 0.001 },
            Estimation { d: 0.250, a: 0.001 },
        ];
        state.apply_bft_sync(&estimates);
        assert!(matches!(
            state.status,
            ClockStatus::Synced | ClockStatus::Slewing
        ));
        assert!(state.pending_alert.is_none());
        // The window must sit near +0.006s: slew bends toward the honest
        // peers (positive but tiny), not toward +0.25s.
        assert!(state.slew_rate() > 1.0);
        assert!(state.slew_rate() <= 1.0 + MAX_SLEW_DEVIATION);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn collapsed_window_marks_clock_unreliable() {
        let path = temp_clock_file("collapse");
        let _ = std::fs::remove_file(&path);
        let mut state = SyncState::new(1, &path);
        // Two disjoint clusters: no window can cover n - f = 3 intervals.
        let estimates = [
            Estimation { d: 0.0, a: 0.01 },
            Estimation { d: 0.0, a: 0.01 },
            Estimation { d: 10.0, a: 0.01 },
            Estimation { d: 10.0, a: 0.01 },
        ];
        state.apply_bft_sync(&estimates);
        assert_eq!(
            state.status,
            ClockStatus::Unreliable("Byzantine Error".into())
        );
        assert_eq!(state.pending_alert.as_deref(), Some("Byzantine Partition"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn checkpoint_roundtrip_restores_slew() {
        let path = temp_clock_file("rt");
        let _ = std::fs::remove_file(&path);
        let slew;
        {
            let mut state = SyncState::new(1, &path);
            state.apply_bft_sync(&[
                Estimation { d: 0.3, a: 0.05 },
                Estimation { d: 0.3, a: 0.05 },
                Estimation { d: 0.3, a: 0.05 },
            ]);
            slew = state.slew_rate();
            assert!(slew > 1.0);
        }
        let state = SyncState::new(1, &path);
        assert_eq!(state.status, ClockStatus::Synced);
        assert!((state.slew_rate() - slew).abs() < 1e-12);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn logical_clock_forced_path_matches_the_model() {
        // Trace parity with the verified `tick` (bft_time_spec): with
        // last_emitted far in the future every emission takes the
        // forced path, and production must emit exactly the model's
        // step — strictly increasing, `last + 1e-6` per call (the f64
        // form of the model's 1000 ns; identical expression, identical
        // bits).
        let path = temp_clock_file("forced");
        let _ = std::fs::remove_file(&path);
        let mut state = SyncState::new(1, &path);
        state.last_emitted = state.base_unix + 1e9; // a generation ahead
        let mut prev = state.logical_unix();
        for i in 0..1000 {
            let now = state.logical_unix();
            assert!(now > prev, "forced path must strictly increase");
            assert_eq!(
                now,
                prev + 1e-6,
                "forced step is the model's 1 µs (call {i})"
            );
            prev = now;
        }
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn extreme_offsets_still_clamp_the_slew() {
        // slewPermille_in_band parity (bft_time_spec): whatever the
        // consensus offset — huge, tiny, exactly at the clamp — the
        // adopted slew stays within ±0.5%.
        for d in [1e9f64, -1e9, 1e-9, 30.0, -30.0, 0.15, -0.15, 0.0] {
            let path = temp_clock_file("clamp");
            let _ = std::fs::remove_file(&path);
            let mut state = SyncState::new(1, &path);
            let estimates = [
                Estimation { d, a: 0.001 },
                Estimation { d, a: 0.001 },
                Estimation { d, a: 0.001 },
            ];
            state.apply_bft_sync(&estimates);
            let slew = state.slew_rate();
            assert!(
                (1.0 - MAX_SLEW_DEVIATION..=1.0 + MAX_SLEW_DEVIATION)
                    .contains(&slew),
                "slew {slew} within band at offset {d}"
            );
            let _ = std::fs::remove_file(&path);
        }
    }
}
