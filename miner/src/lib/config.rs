//! Runtime configuration. The binary loads it from TOML with `CPU_MINER__*` environment
//! overrides; library users build it directly. The example `config.toml` documents each field.

use crate::error::Sv2CpuMinerError;
use serde::Deserialize;
use std::path::PathBuf;
use stratum_apps::config_helpers::opt_path_from_toml;
use stratum_apps::key_utils::Secp256k1PublicKey;

fn default_nonce_stride() -> u32 {
    1
}

fn default_shares_topic() -> String {
    crate::ipfs_publisher::DEFAULT_SHARES_TOPIC.to_string()
}

/// One run's configuration; see the example `config.toml` for the meaning of each field.
#[derive(Clone, Deserialize)]
pub struct Sv2CpuMinerConfig {
    pub server_addr: String,
    pub auth_pk: Option<Secp256k1PublicKey>,
    pub n_extended_channels: u8,
    pub n_standard_channels: u8,
    pub user_identity: String,
    pub device_id: String,
    pub single_submit: bool,
    pub cpu_usage_percent: u64,
    /// Fixed delay between hash attempts, in milliseconds. Unlike
    /// `cpu_usage_percent` (a duty cycle), this caps the absolute hash rate:
    /// on regtest roughly every other hash is a valid block, so e.g. 1000
    /// slows block discovery to about one block every two seconds.
    /// Default 0: no delay.
    #[serde(default)]
    pub hash_delay_ms: u64,
    /// First nonce tried on each job. Together with `nonce_stride` this
    /// partitions the nonce space so several miners can share one channel
    /// (same extranonce) without duplicating each other's hashes.
    #[serde(default)]
    pub nonce_start: u32,
    /// Nonce increment per hash attempt. Valid: >= 1. A miner with
    /// `nonce_start = k` and `nonce_stride = n` covers nonces k, k+n, k+2n...
    #[serde(default = "default_nonce_stride")]
    pub nonce_stride: u32,
    /// Optional nonce ranges ("gaps") the miner is allowed to hash, given as
    /// half-open `[start, end)` pairs, e.g. `[[1500000000, 2000000000]]`.
    /// The `nonce_start`/`nonce_stride` partition then applies within the
    /// combined gap space. Unset: the full 32-bit nonce space.
    /// Only settable from the config file, not via `CPU_MINER__*`.
    #[serde(default)]
    pub nonce_gaps: Option<Vec<[u32; 2]>>,
    /// Kubo RPC address of the IPFS node this miner gossips shares through,
    /// in `host:port` form (e.g. `127.0.0.1:5201`). Every submitted share is
    /// stored via dag/put and announced on the shares topic (Phase 1 of
    /// GNOSTR_POOL_PLAN.md). Unset: share gossip is off.
    #[serde(default)]
    pub ipfs_api: Option<String>,
    /// The pool's anchor-delegation endpoint (E3.5), e.g.
    /// `http://127.0.0.1:1337/api/delegation`. When set, each extended job
    /// is checked against the pool's current delegation (correlated by
    /// merkle path); on a match the miner grinds the anchor nonce to
    /// re-root the block. Unset: no anchor grinding.
    #[serde(default)]
    pub delegation_url: Option<String>,
    /// Re-root the anchor nonce every N hashes even without a nonce-space
    /// wrap (0 = re-root only on wrap). Real mining leaves this 0 — a wrap
    /// is the natural re-root — but fast-block demos set it short so the
    /// re-root is observable: a CPU miner wraps a wide nonce space far
    /// slower than a 1-second block cadence. Only affects anchor mode.
    #[serde(default)]
    pub anchor_reroot_hashes: u64,
    /// Pubsub topic share announcements are published on. Defaults to the
    /// build-time gnostr-pool topic; the orchestrator overrides it (e.g. a
    /// chain-scoped namespace) so gossip follows the mesh it joins.
    #[serde(default = "default_shares_topic")]
    pub shares_topic: String,
    /// Identity stamped on gossiped shares. Defaults to `user_identity`.
    #[serde(default)]
    pub miner_id: Option<String>,
    pub nominal_hashrate_multiplier: f32,
    #[serde(default)]
    pub requires_standard_jobs: bool,
    #[serde(default, deserialize_with = "opt_path_from_toml")]
    pub log_file: Option<PathBuf>,
}

impl Sv2CpuMinerConfig {
    /// Splits `server_addr` into its host and port. The host may be a DNS name, an IPv4
    /// address, or a bracketed IPv6 address; the brackets are stripped from the result.
    pub fn server_host_and_port(
        &self,
    ) -> Result<(&str, u16), Sv2CpuMinerError> {
        let (host, port) = self.server_addr.rsplit_once(':').ok_or(
            Sv2CpuMinerError::InvalidConfig(
                "server_addr must be in host:port form",
            ),
        )?;
        let port = port.parse().map_err(|_| {
            Sv2CpuMinerError::InvalidConfig(
                "server_addr port must be a number between 0 and 65535",
            )
        })?;
        Ok((host.trim_start_matches('[').trim_end_matches(']'), port))
    }

    /// Checks the invariants the rest of the miner relies on, such as the Str0255 fields
    /// fitting their SV2 wire type.
    pub fn validate(&self) -> Result<(), Sv2CpuMinerError> {
        let (host, _) = self.server_host_and_port()?;
        if host.is_empty() || host.len() > 255 {
            return Err(Sv2CpuMinerError::InvalidConfig(
                "server_addr host must be between 1 and 255 bytes",
            ));
        }

        if self.nominal_hashrate_multiplier <= 0.0 {
            return Err(Sv2CpuMinerError::InvalidConfig(
                "nominal_hashrate_multiplier must be greater than 0.0",
            ));
        }

        if self.cpu_usage_percent == 0 || self.cpu_usage_percent > 100 {
            return Err(Sv2CpuMinerError::InvalidConfig(
                "cpu_usage_percent must be between 1 and 100",
            ));
        }

        if self.nonce_stride == 0 {
            return Err(Sv2CpuMinerError::InvalidConfig(
                "nonce_stride must be at least 1",
            ));
        }

        if let Some(gaps) = &self.nonce_gaps {
            let mut sorted = gaps.clone();
            sorted.sort_unstable();
            for [start, end] in &sorted {
                if start >= end {
                    return Err(Sv2CpuMinerError::InvalidConfig(
                        "nonce_gaps ranges must satisfy start < end",
                    ));
                }
            }
            for pair in sorted.windows(2) {
                if pair[0][1] > pair[1][0] {
                    return Err(Sv2CpuMinerError::InvalidConfig(
                        "nonce_gaps ranges must not overlap",
                    ));
                }
            }
        }

        if let Some(api) = &self.ipfs_api {
            let addr = api.trim_start_matches("http://");
            let valid = addr
                .rsplit_once(':')
                .map(|(host, port)| {
                    !host.is_empty() && port.parse::<u16>().is_ok()
                })
                .unwrap_or(false);
            if !valid {
                return Err(Sv2CpuMinerError::InvalidConfig(
                    "ipfs_api must be in host:port form",
                ));
            }
        }

        if self.n_standard_channels == 0 && self.n_extended_channels == 0 {
            return Err(Sv2CpuMinerError::InvalidConfig(
                "n_standard_channels and n_extended_channels cannot both be 0",
            ));
        }

        if self.requires_standard_jobs && self.n_extended_channels > 0 {
            return Err(Sv2CpuMinerError::InvalidConfig(
                "n_extended_channels must be 0 when requires_standard_jobs is true",
            ));
        }

        if self.user_identity.len() > 255 {
            return Err(Sv2CpuMinerError::InvalidConfig(
                "user_identity must be at most 255 bytes",
            ));
        }

        if self.device_id.len() > 255 {
            return Err(Sv2CpuMinerError::InvalidConfig(
                "device_id must be at most 255 bytes",
            ));
        }

        Ok(())
    }

    /// The nonce-space partition derived from `nonce_start`/`nonce_stride`,
    /// optionally limited to the `nonce_gaps` ranges.
    pub fn nonce_partition(&self) -> crate::miner::NoncePartition {
        let mut gaps: Vec<std::ops::Range<u32>> = self
            .nonce_gaps
            .clone()
            .unwrap_or_default()
            .into_iter()
            .map(|[start, end]| start..end)
            .collect();
        gaps.sort_unstable_by_key(|gap| gap.start);
        crate::miner::NoncePartition {
            start: self.nonce_start,
            stride: self.nonce_stride,
            gaps,
        }
    }

    /// The share gossip publisher, when `ipfs_api` is set. Shares are stamped
    /// with `miner_id`, defaulting to `user_identity`, and announced on
    /// `shares_topic`.
    pub fn share_publisher(
        &self,
    ) -> Option<crate::ipfs_publisher::SharePublisher> {
        let api = self.ipfs_api.as_ref()?;
        Some(crate::ipfs_publisher::SharePublisher::new(
            api,
            self.miner_id
                .clone()
                .unwrap_or_else(|| self.user_identity.clone()),
            &self.shares_topic,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_config() -> Sv2CpuMinerConfig {
        Sv2CpuMinerConfig {
            server_addr: "127.0.0.1:3333".to_string(),
            auth_pk: None,
            n_extended_channels: 1,
            n_standard_channels: 1,
            user_identity: "user".to_string(),
            device_id: "cpu_miner_sv2".to_string(),
            single_submit: false,
            cpu_usage_percent: 100,
            hash_delay_ms: 0,
            nonce_start: 0,
            nonce_stride: 1,
            nonce_gaps: None,
            ipfs_api: None,
            delegation_url: None,
            anchor_reroot_hashes: 0,
            shares_topic: default_shares_topic(),
            miner_id: None,
            nominal_hashrate_multiplier: 1.0,
            requires_standard_jobs: false,
            log_file: None,
        }
    }

    /// Config files written before `hash_delay_ms` existed must still load,
    /// with the field defaulting to 0 (no delay).
    #[test]
    fn deserializes_config_without_hash_delay_ms() {
        let toml_str = r#"
            server_addr = "127.0.0.1:3333"
            n_extended_channels = 1
            n_standard_channels = 1
            user_identity = "user"
            device_id = "cpu_miner_sv2"
            single_submit = false
            cpu_usage_percent = 100
            nominal_hashrate_multiplier = 1.0
        "#;
        let config: Sv2CpuMinerConfig = toml::from_str(toml_str).unwrap();
        assert_eq!(config.hash_delay_ms, 0);
        assert_eq!(config.nonce_stride, 1);
    }

    #[test]
    fn deserializes_config_with_hash_delay_ms() {
        let toml_str = r#"
            server_addr = "127.0.0.1:3333"
            n_extended_channels = 1
            n_standard_channels = 1
            user_identity = "user"
            device_id = "cpu_miner_sv2"
            single_submit = false
            cpu_usage_percent = 100
            nominal_hashrate_multiplier = 1.0
            hash_delay_ms = 1000
        "#;
        let config: Sv2CpuMinerConfig = toml::from_str(toml_str).unwrap();
        assert_eq!(config.hash_delay_ms, 1000);
    }

    #[test]
    fn rejects_zero_nonce_stride() {
        let config = Sv2CpuMinerConfig {
            nonce_stride: 0,
            ..valid_config()
        };
        assert!(matches!(
            config.validate(),
            Err(Sv2CpuMinerError::InvalidConfig(msg)) if msg.contains("nonce_stride")
        ));
    }

    #[test]
    fn rejects_empty_or_overlapping_nonce_gaps() {
        for gaps in [
            vec![[5, 5]],            // empty range
            vec![[9, 5]],            // backwards range
            vec![[0, 10], [5, 15]],  // overlapping
            vec![[10, 20], [0, 15]], // overlapping, given unsorted
        ] {
            let config = Sv2CpuMinerConfig {
                nonce_gaps: Some(gaps.clone()),
                ..valid_config()
            };
            assert!(
                matches!(
                    config.validate(),
                    Err(Sv2CpuMinerError::InvalidConfig(msg)) if msg.contains("nonce_gaps")
                ),
                "{gaps:?} was accepted"
            );
        }
    }

    #[test]
    fn nonce_gaps_flow_into_the_partition_sorted() {
        let config = Sv2CpuMinerConfig {
            nonce_gaps: Some(vec![
                [3_500_000_000, 4_000_000_000],
                [1_500_000_000, 2_000_000_000],
            ]),
            ..valid_config()
        };
        assert!(config.validate().is_ok());
        let partition = config.nonce_partition();
        assert_eq!(
            partition.gaps,
            vec![1_500_000_000..2_000_000_000, 3_500_000_000..4_000_000_000]
        );
        assert_eq!(partition.first_nonce(), 1_500_000_000);
    }

    /// The TOML shape the gnostr-pool orchestrator generates for --gaps must deserialize.
    #[test]
    fn nonce_gaps_parse_from_toml_pairs() {
        let toml = r#"
            server_addr = "127.0.0.1:3333"
            n_extended_channels = 0
            n_standard_channels = 1
            user_identity = "user"
            device_id = "cpu_miner_sv2"
            single_submit = false
            cpu_usage_percent = 100
            nominal_hashrate_multiplier = 1.0
            nonce_gaps = [[1500000000, 2000000000], [2500000000, 3000000000], [3500000000, 4000000000]]
        "#;
        let config: Sv2CpuMinerConfig = toml::from_str(toml).unwrap();
        assert!(config.validate().is_ok());
        assert_eq!(config.nonce_gaps.as_ref().unwrap().len(), 3);
        assert_eq!(config.nonce_partition().first_nonce(), 1_500_000_000);
    }

    #[test]
    fn accepts_valid_config() {
        assert!(valid_config().validate().is_ok());
    }

    #[test]
    fn splits_server_addr_into_host_and_port() {
        for (server_addr, host, port) in [
            ("127.0.0.1:3333", "127.0.0.1", 3333),
            ("mining-server.example:3333", "mining-server.example", 3333),
            ("[::1]:3333", "::1", 3333),
        ] {
            let config = Sv2CpuMinerConfig {
                server_addr: server_addr.to_string(),
                ..valid_config()
            };
            assert_eq!(config.server_host_and_port().unwrap(), (host, port));
        }
    }

    #[test]
    fn rejects_a_server_addr_without_a_usable_port() {
        for server_addr in [
            "mining-server.example",
            "mining-server.example:",
            "mining-server.example:pool",
            "mining-server.example:70000",
        ] {
            let config = Sv2CpuMinerConfig {
                server_addr: server_addr.to_string(),
                ..valid_config()
            };
            assert!(
                matches!(
                    config.validate(),
                    Err(Sv2CpuMinerError::InvalidConfig(msg)) if msg.contains("server_addr")
                ),
                "{server_addr} was accepted"
            );
        }
    }

    #[test]
    fn rejects_a_host_that_cannot_fit_a_str0255() {
        for server_addr in
            [":3333".to_string(), format!("{}:3333", "x".repeat(256))]
        {
            let config = Sv2CpuMinerConfig {
                server_addr: server_addr.clone(),
                ..valid_config()
            };
            assert!(
                matches!(
                    config.validate(),
                    Err(Sv2CpuMinerError::InvalidConfig(msg)) if msg.contains("server_addr host")
                ),
                "{server_addr} was accepted"
            );
        }
    }

    #[test]
    fn rejects_user_identity_over_255_bytes() {
        let config = Sv2CpuMinerConfig {
            user_identity: "x".repeat(256),
            ..valid_config()
        };
        assert!(matches!(
            config.validate(),
            Err(Sv2CpuMinerError::InvalidConfig(msg)) if msg.contains("user_identity")
        ));
    }

    #[test]
    fn rejects_a_config_that_opens_no_channels() {
        let config = Sv2CpuMinerConfig {
            n_standard_channels: 0,
            n_extended_channels: 0,
            ..valid_config()
        };
        assert!(matches!(
            config.validate(),
            Err(Sv2CpuMinerError::InvalidConfig(msg)) if msg.contains("cannot both be 0")
        ));
    }

    #[test]
    fn rejects_extended_channels_when_standard_jobs_are_required() {
        let config = Sv2CpuMinerConfig {
            requires_standard_jobs: true,
            n_extended_channels: 1,
            ..valid_config()
        };
        assert!(matches!(
            config.validate(),
            Err(Sv2CpuMinerError::InvalidConfig(msg)) if msg.contains("requires_standard_jobs")
        ));
    }
}
