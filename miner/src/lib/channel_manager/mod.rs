//! Channel and group state for one connection, and the handling of every mining message.
//!
//! Every channel belongs to a group (sv2-spec 5.2.3). A message addressed to a group id fans
//! out to that group's members; one addressed to a channel id reaches that channel alone.

use crate::miner::format_number_with_underscores;
use std::collections::HashMap;
use stratum_apps::stratum_core::channels_sv2::client::group::GroupChannel;
use stratum_apps::stratum_core::mining_sv2::{
    OpenExtendedMiningChannelOwned, OpenStandardMiningChannelOwned,
};
use stratum_apps::stratum_core::parsers_sv2::MiningOwned;
use stratum_apps::utils::types::{Message, OutboundFrame};

use crate::miner::extended::ExtendedChannelMiner;
use crate::miner::standard::StandardChannelMiner;

use crate::error::Sv2CpuMinerError;
use tokio_util::sync::CancellationToken;

use tracing::info;

mod mining_message_handler;

/// Owns the open channels, their group membership and the mining task behind each channel.
pub struct ChannelManager {
    user_identity: String,
    nominal_hashrate_per_channel: f32,
    single_submit: bool,
    cpu_usage_percent: u64,
    hash_delay: std::time::Duration,
    nonce_partition: crate::miner::NoncePartition,
    requires_standard_jobs: bool,
    share_publisher: Option<crate::ipfs_publisher::SharePublisher>,
    delegation_url: Option<String>,
    anchor_reroot_hashes: u64,
    extended_channels: HashMap<u32, ExtendedChannelMiner>,
    standard_channels: HashMap<u32, StandardChannelMiner>,
    group_channels: HashMap<u32, GroupChannel>,
    /// Open requests awaiting their Success, keyed by request_id. A
    /// `not-ready-to-open-channel` rejection re-sends the pending request
    /// (the pool holds channel opens while it has no template — e.g. the
    /// TP's IBD gate on a fresh chain); Success removes the entry.
    pending_opens: HashMap<u32, MiningOwned>,
    /// Delay before the not-ready retry re-sends a pending open. A field
    /// so tests can shrink it.
    open_retry_delay: std::time::Duration,
    upstream_sender: async_channel::Sender<OutboundFrame>,
    cancellation_token: CancellationToken,
}

impl ChannelManager {
    pub fn new(
        user_identity: String,
        nominal_hashrate_per_channel: f32,
        single_submit: bool,
        cpu_usage_percent: u64,
        hash_delay: std::time::Duration,
        nonce_partition: crate::miner::NoncePartition,
        requires_standard_jobs: bool,
        upstream_sender: async_channel::Sender<OutboundFrame>,
        cancellation_token: CancellationToken,
        share_publisher: Option<crate::ipfs_publisher::SharePublisher>,
        delegation_url: Option<String>,
        anchor_reroot_hashes: u64,
    ) -> Self {
        Self {
            user_identity,
            nominal_hashrate_per_channel,
            single_submit,
            cpu_usage_percent,
            hash_delay,
            nonce_partition,
            requires_standard_jobs,
            share_publisher,
            delegation_url,
            anchor_reroot_hashes,
            extended_channels: HashMap::new(),
            standard_channels: HashMap::new(),
            group_channels: HashMap::new(),
            pending_opens: HashMap::new(),
            open_retry_delay: std::time::Duration::from_secs(5),
            upstream_sender,
            cancellation_token,
        }
    }

    /// Requests `n_standard_channels` standard and `n_extended_channels` extended channels,
    /// each advertising this miner's per-channel hashrate scaled by
    /// `nominal_hashrate_multiplier`. The channels themselves are created with the unscaled
    /// figure once the mining server answers with `OpenMiningChannel.Success`.
    pub async fn open_channels(
        &mut self,
        n_standard_channels: u8,
        n_extended_channels: u8,
        nominal_hashrate_multiplier: f32,
    ) -> Result<(), Sv2CpuMinerError> {
        let advertised_hashrate_per_channel =
            self.nominal_hashrate_per_channel * nominal_hashrate_multiplier;

        for i in 0..n_standard_channels {
            info!(
                "Sending OpenStandardMiningChannel with nominal hashrate: {} H/s",
                format_number_with_underscores(
                    advertised_hashrate_per_channel as u64
                )
            );
            let open_standard_mining_channel = OpenStandardMiningChannelOwned {
                request_id: i as u32,
                user_identity: self
                    .user_identity
                    .clone()
                    .try_into()
                    .expect("user_identity length checked at config load"),
                nominal_hash_rate: advertised_hashrate_per_channel,
                max_target: [0xFF_u8; 32].into(), // allow maximum possible target
            };
            let frame = OutboundFrame::from_message(Message::Mining(
                MiningOwned::OpenStandardMiningChannel(
                    open_standard_mining_channel.clone(),
                ),
            ))?;
            self.pending_opens.insert(
                i as u32,
                MiningOwned::OpenStandardMiningChannel(
                    open_standard_mining_channel,
                ),
            );
            self.upstream_sender.send(frame).await?;
        }

        for i in 0..n_extended_channels {
            info!(
                "Sending OpenExtendedMiningChannel with nominal hashrate: {} H/s",
                format_number_with_underscores(
                    advertised_hashrate_per_channel as u64
                )
            );
            let open_extended_mining_channel = OpenExtendedMiningChannelOwned {
                request_id: i as u32 + n_standard_channels as u32,
                user_identity: self
                    .user_identity
                    .clone()
                    .try_into()
                    .expect("user_identity length checked at config load"),
                nominal_hash_rate: advertised_hashrate_per_channel,
                max_target: [0xFF_u8; 32].into(), // allow maximum possible target
                // 8 rollable bytes: the anchor-nonce carve (E3.5) needs
                // them; without a delegation they stay zero.
                min_extranonce_size: 8,
            };
            let frame = OutboundFrame::from_message(Message::Mining(
                MiningOwned::OpenExtendedMiningChannel(
                    open_extended_mining_channel.clone(),
                ),
            ))?;
            self.pending_opens.insert(
                i as u32 + n_standard_channels as u32,
                MiningOwned::OpenExtendedMiningChannel(
                    open_extended_mining_channel,
                ),
            );
            self.upstream_sender.send(frame).await?;
        }

        Ok(())
    }
}
