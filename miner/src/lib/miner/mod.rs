//! Hashing. Each channel gets a [`standard::StandardChannelMiner`] or an
//! [`extended::ExtendedChannelMiner`] that hashes the channel's active job in its own task and
//! submits shares. The throttle window and the start-up hashrate measurement live here too.

pub mod extended;
pub mod standard;

use std::ops::Range;
use stratum_apps::stratum_core::bitcoin::{
    CompactTarget,
    blockdata::block::{Header, Version},
    hashes::sha256d::Hash,
};
use stratum_apps::stratum_core::channels_sv2::target::u256_to_block_hash;
use tokio::time::Duration;
use tracing::{error, info};

/// Duration of each CPU throttling cycle in milliseconds
/// The miner will work for N% of this window, then sleep for (100-N)% of this window
pub const CPU_THROTTLE_WINDOW_MS: u64 = 100;

/// Nonce-space partition for one miner process. `gaps` limits hashing to the
/// union of the given half-open nonce ranges; the combined gap space is then
/// treated as the nonce space: hashing starts at virtual index `start` and
/// advances by `stride`, so miners sharing a channel (same extranonce) can
/// cover disjoint nonce ranges instead of duplicating each other's work.
/// The default (`start = 0`, `stride = 1`, no gaps) covers the full space.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NoncePartition {
    pub start: u32,
    pub stride: u32,
    /// Half-open nonce ranges `[start, end)` the miner is allowed to hash,
    /// sorted and non-overlapping. Empty means the full 32-bit space.
    pub gaps: Vec<Range<u32>>,
}

impl Default for NoncePartition {
    fn default() -> Self {
        Self {
            start: 0,
            stride: 1,
            gaps: Vec::new(),
        }
    }
}

impl NoncePartition {
    /// Total number of nonces this partition's space contains: the combined
    /// size of the gaps, or the full 32-bit space when there are none.
    fn space(&self) -> u64 {
        if self.gaps.is_empty() {
            return 1 << 32;
        }
        self.gaps
            .iter()
            .map(|gap| u64::from(gap.end - gap.start))
            .sum()
    }

    /// The nonce at virtual index `idx` of the (possibly gap-limited) space.
    fn nonce_at(&self, index: u64) -> u32 {
        if self.gaps.is_empty() {
            return index as u32;
        }
        let mut rest = index;
        for gap in &self.gaps {
            let len = u64::from(gap.end - gap.start);
            if rest < len {
                return gap.start + rest as u32;
            }
            rest -= len;
        }
        // index < space() by construction, so this is unreachable
        self.gaps[0].start
    }

    /// The virtual index of `nonce` in the gap-limited space, if it is covered.
    fn index_of(&self, nonce: u32) -> Option<u64> {
        let mut base = 0;
        for gap in &self.gaps {
            if gap.contains(&nonce) {
                return Some(base + u64::from(nonce - gap.start));
            }
            base += u64::from(gap.end - gap.start);
        }
        None
    }

    /// First nonce this partition hashes on each job.
    pub fn first_nonce(&self) -> u32 {
        self.nonce_at(u64::from(self.start) % self.space())
    }

    /// Next nonce after `nonce`, wrapping within the partition and skipping
    /// anything outside the gaps.
    pub fn next(&self, nonce: u32) -> u32 {
        if self.gaps.is_empty() {
            return nonce.wrapping_add(self.stride);
        }
        let space = self.space();
        // A nonce outside the gaps should not occur here; restart at start.
        let index = self
            .index_of(nonce)
            .unwrap_or(u64::from(self.start) % space);
        self.nonce_at((index + u64::from(self.stride)) % space)
    }
}

/// Measures the hashrate of this CPU for 1 second
/// Returns the hashrate in hashes per second
pub async fn measure_hashrate(cpu_usage_percent: u64) -> f32 {
    // Simple fixed values for benchmarking - we just need a valid header structure
    let version = Version::from_consensus(536870912);
    let prev_hash = [0; 32];
    let merkle_root = [0; 32];
    let bits = CompactTarget::from_consensus(545259519);

    let mut nonce = 0;
    let mut ntime = 0;
    let mut hash_count = 0u64;

    // Time-based throttling: work for cpu_usage_percent ms, then sleep for (100-cpu_usage_percent)ms in CPU_THROTTLE_WINDOW_MS windows
    let work_duration_ms = cpu_usage_percent;
    let sleep_duration_ms = CPU_THROTTLE_WINDOW_MS - cpu_usage_percent;
    let mut window_start = std::time::Instant::now();

    let start_time = std::time::Instant::now();
    let duration = std::time::Duration::from_secs(1);

    info!("Starting hashrate measurement...");

    loop {
        // Check if we've exceeded our measurement duration
        if start_time.elapsed() >= duration {
            break;
        }

        // Time-based CPU throttling
        if cpu_usage_percent < 100 {
            let elapsed_in_window = window_start.elapsed().as_millis() as u64;
            if elapsed_in_window >= work_duration_ms {
                // Time to sleep for the throttle period
                tokio::time::sleep(Duration::from_millis(sleep_duration_ms))
                    .await;
                window_start = std::time::Instant::now(); // Reset window
            }
        }

        // Create the block header
        let header = Header {
            version,
            prev_blockhash: u256_to_block_hash(prev_hash.into()),
            merkle_root: (*Hash::from_bytes_ref(&merkle_root)).into(),
            time: ntime,
            bits,
            nonce,
        };

        // Perform the hash (this is what we're measuring)
        let _hash = header.block_hash();
        hash_count += 1;

        // Increment nonce for next iteration
        nonce = match nonce.checked_add(1) {
            Some(n) => n,
            None => {
                // Nonce overflow, increment time and reset nonce
                ntime = match ntime.checked_add(1) {
                    Some(t) => t,
                    None => {
                        error!(
                            "Both nonce and ntime overflowed during hashrate measurement"
                        );
                        break;
                    }
                };
                0
            }
        };

        // Yield to prevent blocking the runtime
        tokio::task::yield_now().await;
    }

    let elapsed_secs = start_time.elapsed().as_secs_f32();
    let hashrate = hash_count as f32 / elapsed_secs;

    info!(
        "Hashrate measurement complete... total available CPU hashrate: {} H/s",
        format_number_with_underscores(hashrate as u64)
    );

    hashrate
}

/// Formats a number with underscores for better readability
/// e.g., 1000 -> "1_000", 1000000 -> "1_000_000"
pub fn format_number_with_underscores(num: u64) -> String {
    let num_str = num.to_string();
    let mut result = String::new();
    let chars: Vec<char> = num_str.chars().collect();

    for (i, ch) in chars.iter().enumerate() {
        if i > 0 && (chars.len() - i) % 3 == 0 {
            result.push('_');
        }
        result.push(*ch);
    }

    result
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The gaps from the example config: three half-million-nonce windows.
    fn example_partition(start: u32, stride: u32) -> NoncePartition {
        NoncePartition {
            start,
            stride,
            gaps: vec![
                1_500_000_000..2_000_000_000,
                2_500_000_000..3_000_000_000,
                3_500_000_000..4_000_000_000,
            ],
        }
    }

    #[test]
    fn without_gaps_next_matches_the_full_space() {
        let partition = NoncePartition {
            start: 3,
            stride: 7,
            gaps: Vec::new(),
        };
        assert_eq!(partition.first_nonce(), 3);
        assert_eq!(partition.next(10), 17);
        assert_eq!(partition.next(u32::MAX - 2), 4); // wraps
    }

    #[test]
    fn first_nonce_maps_into_the_gaps() {
        // virtual index 0 is the first gap's start
        assert_eq!(example_partition(0, 1).first_nonce(), 1_500_000_000);
        // virtual index 500_000_000 crosses into the second gap
        assert_eq!(
            example_partition(500_000_000, 1).first_nonce(),
            2_500_000_000
        );
        // a start beyond the combined space wraps
        assert_eq!(
            example_partition(1_500_000_000, 1).first_nonce(),
            1_500_000_000
        );
    }

    #[test]
    fn next_walks_the_gaps_and_skips_everything_between() {
        let partition = example_partition(0, 1);
        assert_eq!(partition.next(1_500_000_000), 1_500_000_001);
        // the gap boundary jumps straight to the next gap's start
        assert_eq!(partition.next(1_999_999_999), 2_500_000_000);
        // the last nonce of the last gap wraps to the first gap's start
        assert_eq!(partition.next(3_999_999_999), 1_500_000_000);
    }

    #[test]
    fn stride_partitions_the_gap_space() {
        let partition = example_partition(0, 4);
        assert_eq!(partition.next(1_500_000_000), 1_500_000_004);
        // stride crossing a boundary lands inside the next gap
        assert_eq!(partition.next(1_999_999_998), 2_500_000_002);
    }

    #[test]
    fn partitions_with_strides_cover_the_gap_space_disjointly() {
        // two miners, stride 2, over one small gap: their walks never meet
        // and together they cover the gap
        let even = NoncePartition {
            start: 0,
            stride: 2,
            gaps: vec![10..14],
        };
        let odd = NoncePartition {
            start: 1,
            stride: 2,
            gaps: vec![10..14],
        };
        let walk = |p: &NoncePartition| {
            let mut seen = vec![p.first_nonce()];
            while seen.len() < 2 {
                seen.push(p.next(*seen.last().unwrap()));
            }
            seen
        };
        assert_eq!(walk(&even), vec![10, 12]);
        assert_eq!(walk(&odd), vec![11, 13]);
        assert_eq!(even.next(12), 10, "the walk wraps within the gap");
        assert_eq!(odd.next(13), 11, "the walk wraps within the gap");
    }
}
