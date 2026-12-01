//! Mining on an extended channel. Jobs arrive as `NewExtendedMiningJob`, addressed to the
//! channel or to its group. The extranonce is kept at zero and the merkle root computed once
//! per job, so only nonce and ntime are rolled.

use crate::error::Sv2CpuMinerError;
use crate::ipfs_publisher::{SharePublisher, ShareRecord, hash_difficulty};
use stratum_apps::stratum_core::bitcoin::{
    CompactTarget, Target,
    blockdata::block::{Header, Version},
    hashes::sha256d::Hash,
};
use stratum_apps::stratum_core::channels_sv2::client::extended::ExtendedChannel;
use stratum_apps::stratum_core::channels_sv2::client::share_accounting::ShareValidationResult;
use stratum_apps::stratum_core::channels_sv2::extranonce_manager::ExtranoncePrefix;
use stratum_apps::stratum_core::channels_sv2::merkle_root::merkle_root_from_path;
use stratum_apps::stratum_core::channels_sv2::target::{
    bytes_to_hex, u256_to_block_hash,
};
use stratum_apps::stratum_core::mining_sv2::{
    NewExtendedMiningJobOwned, SetNewPrevHashOwned, SubmitSharesExtendedOwned,
};
use stratum_apps::stratum_core::parsers_sv2::MiningOwned;
use stratum_apps::sync::SharedRw;
use stratum_apps::utils::types::{Message, OutboundFrame};

use super::{CPU_THROTTLE_WINDOW_MS, NoncePartition};

/// How often a mining task re-fetches the pool's anchor delegation while
/// waiting for this job's delegation to arrive (it lands just after the
/// job; see `last_delegation_fetch`).
const DELEGATION_REFETCH_INTERVAL: Duration = Duration::from_millis(200);

use tokio::time::Duration;
use tokio_util::sync::CancellationToken;
use tracing::{debug, error, info, warn};

/// An extended channel and the task hashing on its active job. A new active job or prev hash
/// replaces the task.
pub struct ExtendedChannelMiner {
    extended_channel: SharedRw<ExtendedChannel>,
    upstream_sender: async_channel::Sender<OutboundFrame>,
    global_cancellation_token: CancellationToken,
    miner_cancellation_token: CancellationToken,
    single_submit_cancellation_token: Option<CancellationToken>,
    cpu_usage_percent: u64,
    hash_delay: Duration,
    nonce_partition: NoncePartition,
    share_publisher: Option<SharePublisher>,
    /// The pool's anchor-delegation endpoint (E3.5); unset means no
    /// anchor grinding.
    delegation_url: Option<String>,
    /// Scheduled re-root interval in hashes (0 = wrap-only); see config.
    anchor_reroot_hashes: u64,
    /// Per-channel share sequence, shared by every mining task of this
    /// channel. Anchor-carved shares bypass `validate_share` (its root
    /// math is the standard one and would reject them), so the accounting
    /// cannot be the sequence source — this counter is, for every share.
    share_sequence: std::sync::Arc<std::sync::atomic::AtomicU32>,
}

impl ExtendedChannelMiner {
    pub fn new(
        extended_channel: ExtendedChannel,
        cpu_usage_percent: u64,
        hash_delay: Duration,
        nonce_partition: NoncePartition,
        single_submit: bool,
        upstream_sender: async_channel::Sender<OutboundFrame>,
        global_cancellation_token: CancellationToken,
        share_publisher: Option<SharePublisher>,
        delegation_url: Option<String>,
        anchor_reroot_hashes: u64,
    ) -> Self {
        let miner_cancellation_token = CancellationToken::new();
        let single_submit_cancellation_token = if single_submit {
            Some(CancellationToken::new())
        } else {
            None
        };
        Self {
            extended_channel: SharedRw::new(extended_channel),
            upstream_sender,
            global_cancellation_token,
            miner_cancellation_token,
            single_submit_cancellation_token,
            cpu_usage_percent,
            hash_delay,
            nonce_partition,
            share_publisher,
            delegation_url,
            anchor_reroot_hashes,
            share_sequence: std::sync::Arc::new(
                std::sync::atomic::AtomicU32::new(0),
            ),
        }
    }

    /// Full extranonce size of this channel, which every member of a group must share.
    pub fn full_extranonce_size(&self) -> Result<usize, Sv2CpuMinerError> {
        Ok(self
            .extended_channel
            .read(|channel| channel.get_full_extranonce_size())?)
    }

    pub fn set_extranonce_prefix(
        &mut self,
        extranonce_prefix: ExtranoncePrefix,
    ) -> Result<(), Sv2CpuMinerError> {
        self.extended_channel.write(|channel| {
            channel.set_extranonce_prefix(extranonce_prefix)
        })??;
        Ok(())
    }

    /// Stores the job. If it is already active, that is, it carries a `min_ntime`, mining
    /// restarts on it at once.
    pub fn on_new_extended_mining_job(
        &mut self,
        new_extended_mining_job: NewExtendedMiningJobOwned,
    ) -> Result<(), Sv2CpuMinerError> {
        self.extended_channel.write(|channel| {
            channel.on_new_extended_mining_job(new_extended_mining_job.clone())
        })??;

        // this is a non-future job
        // we should start mining immediately
        if let Some(_min_ntime) = new_extended_mining_job.min_ntime.into_inner()
        {
            if !self.miner_cancellation_token.is_cancelled() {
                // trigger miner cancellation token to kill task of past job
                self.miner_cancellation_token.cancel();
            }
            self.miner_cancellation_token = CancellationToken::new();

            let upstream_sender = self.upstream_sender.clone();
            let global_cancellation_token =
                self.global_cancellation_token.clone();
            let miner_cancellation_token =
                self.miner_cancellation_token.clone();
            let extended_channel = self.extended_channel.clone();
            let cpu_usage_percent = self.cpu_usage_percent;
            let hash_delay = self.hash_delay;
            let nonce_partition = self.nonce_partition.clone();
            let single_submit_cancellation_token =
                self.single_submit_cancellation_token.clone();
            let share_publisher = self.share_publisher.clone();
            let delegation_url = self.delegation_url.clone();
            let anchor_reroot_hashes = self.anchor_reroot_hashes;
            let share_sequence = self.share_sequence.clone();

            tokio::spawn(async move {
                mine_job(
                    extended_channel,
                    upstream_sender,
                    global_cancellation_token,
                    miner_cancellation_token,
                    single_submit_cancellation_token,
                    cpu_usage_percent,
                    hash_delay,
                    nonce_partition,
                    share_publisher,
                    delegation_url,
                    anchor_reroot_hashes,
                    share_sequence,
                )
                .await;
            });
        }

        Ok(())
    }

    /// Activates the referenced future job and restarts mining on the new chain tip.
    pub fn on_set_new_prev_hash(
        &mut self,
        set_new_prev_hash: SetNewPrevHashOwned,
    ) -> Result<(), Sv2CpuMinerError> {
        self.extended_channel.write(|channel| {
            channel.on_set_new_prev_hash(set_new_prev_hash.clone())
        })??;

        if !self.miner_cancellation_token.is_cancelled() {
            // trigger miner cancellation token to kill task of past job
            self.miner_cancellation_token.cancel();
        }
        self.miner_cancellation_token = CancellationToken::new();

        // Extract needed values from self before spawning
        let upstream_sender = self.upstream_sender.clone();
        let global_cancellation_token = self.global_cancellation_token.clone();
        let miner_cancellation_token = self.miner_cancellation_token.clone();
        let extended_channel = self.extended_channel.clone();
        let cpu_usage_percent = self.cpu_usage_percent;
        let hash_delay = self.hash_delay;
        let nonce_partition = self.nonce_partition.clone();
        let single_submit_cancellation_token =
            self.single_submit_cancellation_token.clone();
        let share_publisher = self.share_publisher.clone();
        let delegation_url = self.delegation_url.clone();
        let anchor_reroot_hashes = self.anchor_reroot_hashes;
        let share_sequence = self.share_sequence.clone();

        tokio::spawn(async move {
            mine_job(
                extended_channel,
                upstream_sender,
                global_cancellation_token,
                miner_cancellation_token,
                single_submit_cancellation_token,
                cpu_usage_percent,
                hash_delay,
                nonce_partition,
                share_publisher,
                delegation_url,
                anchor_reroot_hashes,
                share_sequence,
            )
            .await;
        });

        Ok(())
    }

    pub fn set_target(
        &mut self,
        target: Target,
    ) -> Result<(), Sv2CpuMinerError> {
        self.extended_channel
            .write(|channel| channel.set_target(target))??;
        Ok(())
    }

    /// Records a `SubmitShares.Success` batch on the channel's share accounting.
    /// Returns the updated totals: (acknowledged shares, acknowledged work sum).
    pub fn on_share_acknowledgement(
        &mut self,
        new_submits_accepted_count: u32,
        new_shares_sum: u64,
    ) -> Result<(u32, u64), Sv2CpuMinerError> {
        Ok(self.extended_channel.write(|channel| {
            channel.on_share_acknowledgement(
                new_submits_accepted_count,
                new_shares_sum,
            );
            let share_accounting = channel.get_share_accounting();
            (
                share_accounting.get_acknowledged_shares(),
                share_accounting.get_acknowledged_work_sum(),
            )
        })?)
    }

    /// Records a `SubmitShares.Error` on the channel's share accounting.
    /// Returns the updated total of rejected shares.
    pub fn on_share_rejection(
        &mut self,
        error_code: &str,
    ) -> Result<u32, Sv2CpuMinerError> {
        Ok(self.extended_channel.write(|channel| {
            channel.on_share_rejection(error_code);
            channel.get_share_accounting().get_rejected_shares_count()
        })?)
    }
}

/// Hashes the channel's active job, rolling nonce and ntime, until cancelled. Works for
/// `cpu_usage_percent` of every throttle window and sleeps for the rest.
///
/// E3.5 anchor mode: when the pool delegates the coinjoin anchor for this
/// job's template (fetched from `delegation_url`, correlated by the job's
/// merkle path), the last 8 bytes of the rollable extranonce become the
/// anchor nonce. Each time the nonce partition wraps, the anchor nonce
/// increments and the block root is recomputed (design B — the same
/// witness-commitment recomputation the pool verifies with), giving a
/// fresh 2^32 header-nonce space at the same ntime. Anchor-carved shares
/// bypass the channel's `validate_share` (its root math is the standard
/// one and would reject them); the pool's reconstruction is the real
/// check, and the pre-check against the channel target already gates
/// submission.
#[allow(clippy::too_many_arguments)]
async fn mine_job(
    extended_channel: SharedRw<ExtendedChannel>,
    upstream_sender: async_channel::Sender<OutboundFrame>,
    global_cancellation_token: CancellationToken,
    miner_cancellation_token: CancellationToken,
    single_submit_cancellation_token: Option<CancellationToken>,
    cpu_usage_percent: u64,
    hash_delay: Duration,
    nonce_partition: NoncePartition,
    share_publisher: Option<SharePublisher>,
    delegation_url: Option<String>,
    anchor_reroot_hashes: u64,
    share_sequence: std::sync::Arc<std::sync::atomic::AtomicU32>,
) {
    if let Some(ref single_submit_cancellation_token) =
        single_submit_cancellation_token
    {
        if single_submit_cancellation_token.is_cancelled() {
            info!("Single submit enabled, cancelling miner task");
            return;
        }
    }

    let Ok((
        channel_id,
        active_job,
        channel_target,
        nbits,
        prevhash,
        extranonce_size,
    )) = extended_channel.read(|channel| {
        let chain_tip = channel
            .get_chain_tip()
            .expect("channel must have chain tip");
        (
            channel.get_channel_id(),
            channel
                .get_active_job()
                .expect("channel must have active job")
                .clone(),
            *channel.get_target(),
            chain_tip.nbits(),
            u256_to_block_hash(chain_tip.prev_hash()),
            channel.get_rollable_extranonce_size() as usize,
        )
    })
    else {
        error!("Channel lock poisoned, stopping the miner task");
        return;
    };

    let job_id = active_job.job_message.job_id;
    let version = active_job.job_message.version;

    let mut nonce = nonce_partition.first_nonce();
    let job_min_ntime = active_job
        .job_message
        .min_ntime
        .clone()
        .into_inner()
        .expect("only active jobs allowed");
    let job_activated_at = std::time::Instant::now();

    // Time-based throttling: work for cpu_usage_percent ms, then sleep for (100-cpu_usage_percent)ms in CPU_THROTTLE_WINDOW_MS windows
    let work_duration_ms = cpu_usage_percent;
    let sleep_duration_ms = CPU_THROTTLE_WINDOW_MS - cpu_usage_percent;
    let mut window_start = std::time::Instant::now();

    // avoid rolling extranonce to save CPU hashpower
    // merkle root calculation would introduce overhead
    let mut extranonce = vec![0; extranonce_size];

    // E3.5: fetch the pool's anchor delegation and correlate it with this
    // job by merkle path (the job factory clones the template's path
    // unchanged, so a match means the job commits to the delegation's tx
    // set). On a match the last 8 extranonce bytes become the anchor
    // nonce; the coinbase commits only the bytes before them.
    let mut anchor_delegation: Option<crate::anchor::DecodedDelegation> =
        match &delegation_url {
            Some(url) => crate::anchor::fetch_delegation(url).await,
            None => None,
        };
    if let Some(d) = &anchor_delegation {
        let job_path = active_job.job_message.merkle_path.as_slice();
        let matches = job_path.len() == d.merkle_path.len()
            && job_path
                .iter()
                .zip(d.merkle_path.iter())
                .all(|(e, h)| e.as_ref() == h);
        if !matches {
            anchor_delegation = None;
        } else if extranonce_size < 8 {
            warn!(
                "anchor delegation matches job {} but rollable extranonce {} < 8 — mining without the anchor",
                job_id, extranonce_size
            );
            anchor_delegation = None;
        } else {
            info!(
                "anchor delegation matched job {} (template {}) — grinding the anchor nonce",
                job_id, d.template_id
            );
        }
    }
    let mut anchor_nonce: u64 = 0;
    // Hashes since the last anchor re-root; the scheduled re-root
    // (anchor_reroot_hashes > 0) fires on this, the natural one on wrap.
    let mut hashes_since_reroot: u64 = 0;
    // The pool sets the delegation from the TP's transaction data, which
    // lands just AFTER the job reaches the miner — so the job-start fetch
    // usually sees the PREVIOUS template's delegation (a merkle mismatch)
    // and the miner would lag one template forever. Re-fetch on a timer
    // until this job's delegation arrives. Start in the past so the first
    // loop iteration fetches immediately (mine_job tasks can churn faster
    // than the interval on a fast chain, so waiting a full interval would
    // mean never fetching).
    let mut last_delegation_fetch =
        std::time::Instant::now() - DELEGATION_REFETCH_INTERVAL;

    let mut full_extranonce =
        [active_job.extranonce_prefix.clone(), extranonce.clone()].concat();
    let mut merkle_root: [u8; 32] = match &anchor_delegation {
        Some(d) => crate::anchor::anchor_share_root(
            active_job.job_message.coinbase_tx_prefix.as_bytes(),
            active_job.job_message.coinbase_tx_suffix.as_bytes(),
            &full_extranonce,
            d,
        )
        .expect("anchor root must compute"),
        None => merkle_root_from_path(
            active_job.job_message.coinbase_tx_prefix.as_bytes(),
            active_job.job_message.coinbase_tx_suffix.as_bytes(),
            &full_extranonce,
            active_job.job_message.merkle_path.as_slice(),
        )
        .expect("merkle root must be valid"),
    };

    loop {
        tokio::select! {
            _ = global_cancellation_token.cancelled() => {
                debug!("miner task cancelled... channel id: {} job id: {}", channel_id, job_id);
                break;
            }
            _ = miner_cancellation_token.cancelled() => {
                debug!("miner task cancelled... channel id: {} job id: {}", channel_id, job_id);
                break;
            }
            _ = tokio::task::yield_now() => {
                // Time-based CPU throttling
                if cpu_usage_percent < 100 {
                    let elapsed_in_window = window_start.elapsed().as_millis() as u64;
                    if elapsed_in_window >= work_duration_ms {
                        // Time to sleep for the throttle period
                        tokio::time::sleep(Duration::from_millis(sleep_duration_ms)).await;
                        window_start = std::time::Instant::now(); // Reset window
                    }
                }
                // Fixed per-hash delay (config hash_delay_ms): unlike the
                // duty-cycle throttle above, this caps the absolute hash rate.
                if !hash_delay.is_zero() {
                    tokio::time::sleep(hash_delay).await;
                }

                // Re-fetch the delegation on a timer until this job's
                // delegation arrives (see last_delegation_fetch). On a
                // merkle match, switch to anchor mode: carve the anchor
                // nonce into the extranonce and recompute the root.
                if anchor_delegation.is_none()
                    && last_delegation_fetch.elapsed()
                        >= DELEGATION_REFETCH_INTERVAL
                {
                    last_delegation_fetch = std::time::Instant::now();
                    if let Some(url) = &delegation_url {
                        if let Some(d) = crate::anchor::fetch_delegation(url).await
                        {
                            let job_path =
                                active_job.job_message.merkle_path.as_slice();
                            let matches = job_path.len()
                                == d.merkle_path.len()
                                && job_path
                                    .iter()
                                    .zip(d.merkle_path.iter())
                                    .all(|(e, h)| e.as_ref() == h);
                            if !matches {
                                let hx = |b: &[u8]| {
                                    b.iter()
                                        .map(|x| format!("{x:02x}"))
                                        .collect::<String>()
                                };
                                info!(
                                    "anchor delegation present but no match: job {} jobmp_len {} jobmp0 {} | tmpl {} dmp_len {} dmp0 {}",
                                    job_id,
                                    job_path.len(),
                                    job_path.first().map(|e| hx(e.as_ref())).unwrap_or_default(),
                                    d.template_id,
                                    d.merkle_path.len(),
                                    d.merkle_path.first().map(|h| hx(h)).unwrap_or_default(),
                                );
                            }
                            if matches && extranonce_size >= 8 {
                                info!(
                                    "anchor delegation matched job {} (template {}) — grinding the anchor nonce",
                                    job_id, d.template_id
                                );
                                let n = extranonce_size;
                                extranonce[n - 8..].copy_from_slice(
                                    &anchor_nonce.to_le_bytes(),
                                );
                                full_extranonce = [
                                    active_job.extranonce_prefix.clone(),
                                    extranonce.clone(),
                                ]
                                .concat();
                                merkle_root = crate::anchor::anchor_share_root(
                                    active_job
                                        .job_message
                                        .coinbase_tx_prefix
                                        .as_bytes(),
                                    active_job
                                        .job_message
                                        .coinbase_tx_suffix
                                        .as_bytes(),
                                    &full_extranonce,
                                    &d,
                                )
                                .expect("anchor root must compute");
                                anchor_delegation = Some(d);
                            }
                        }
                    }
                }

                // A block header timestamp claims when the header was built, so it may only
                // advance as real seconds pass.
                let elapsed_seconds =
                    u32::try_from(job_activated_at.elapsed().as_secs()).unwrap_or(u32::MAX);
                let ntime = job_min_ntime.saturating_add(elapsed_seconds);

                let header = Header {
                    version: Version::from_consensus(version as i32),
                    prev_blockhash: prevhash,
                    merkle_root: (*Hash::from_bytes_ref(&merkle_root)).into(),
                    time: ntime,
                    bits: CompactTarget::from_consensus(nbits),
                    nonce,
                };

                // mine the header
                let hash = header.block_hash();

                // convert the header hash to a target type for easy comparison
                let raw_hash: [u8; 32] = *hash.to_raw_hash().as_ref();
                let hash_as_target = Target::from_le_bytes(raw_hash);

                // is share valid?
                if hash_as_target <= channel_target {
                    // The per-channel counter is the sequence source for
                    // every share: anchor-carved shares bypass
                    // `validate_share`, so the accounting cannot order them.
                    let sequence_number = share_sequence
                        .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                        + 1;
                    let share = SubmitSharesExtendedOwned {
                        channel_id,
                        sequence_number,
                        job_id,
                        nonce,
                        ntime,
                        version,
                        extranonce: extranonce.clone().try_into().expect("extranonce must be serializable"),
                    };
                    let share_validation_result = if anchor_delegation.is_some() {
                        // Anchor-carved: the channel's validate_share
                        // recomputes the root the standard way (full
                        // extranonce in the coinbase) and would reject
                        // every one of these; the pool's reconstruction is
                        // the real check. Log a network-target hit — the
                        // pool assembles and submits the block.
                        if Target::from_compact(CompactTarget::from_consensus(nbits)).is_met_by(hash) {
                            info!("Block found (anchor-mutated)! hash: {}, share: {}", hash, share);
                        }
                        Ok(ShareValidationResult::Valid(hash.to_raw_hash()))
                    } else {
                        let Ok(result) = extended_channel.write(|channel| {
                            channel.validate_share(share.clone())
                        }) else {
                            error!("Channel lock poisoned, stopping the miner task");
                            return;
                        };
                        result
                    };

                    // the channel re-derives the share from its own job state and decides
                    // whether it is worth submitting; only validated shares advance the
                    // sequence number
                    match share_validation_result {
                        Err(e) => {
                            warn!("Not submitting share rejected by channel validation: {:?}, share: {}", e, share);
                        }
                        Ok(result) => {
                            if let ShareValidationResult::BlockFound(hash) = result {
                                info!("Block found! hash: {}, share: {}", hash, share);
                            }

                            let submit = async {
                                let frame = OutboundFrame::from_message(Message::Mining(
                                    MiningOwned::SubmitSharesExtended(share.clone()),
                                ))?;
                                upstream_sender.send(frame).await?;
                                Ok::<(), Sv2CpuMinerError>(())
                            };

                            match submit.await {
                                Ok(()) => {
                                    info!("Submitting share: {}", share);
                                    if let Some(ref publisher) = share_publisher {
                                        publisher.publish_share(ShareRecord {
                                            channel_id,
                                            sequence_number: share.sequence_number,
                                            job_id,
                                            nonce,
                                            ntime,
                                            version,
                                            extranonce: bytes_to_hex(&extranonce),
                                            share_difficulty: hash_difficulty(&raw_hash),
                                            // stamped by the publisher
                                            miner_id: String::new(),
                                            ts: std::time::SystemTime::now()
                                                .duration_since(std::time::UNIX_EPOCH)
                                                .map(|d| d.as_secs())
                                                .unwrap_or(0),
                                        });
                                    }
                                    if let Some(ref single_submit_cancellation_token) = single_submit_cancellation_token {
                                        info!("Single submit enabled, cancelling miner task");
                                        single_submit_cancellation_token.cancel();
                                        break;
                                    }
                                }
                                Err(e) => {
                                    error!("Failed to submit share: {}", e);
                                }
                            }
                        }
                    }
                }

                // the search space is nonce by ntime, and ntime advances with the clock, so
                // exhausting the nonce range just starts it again against a later timestamp.
                // In anchor mode the wrap instead re-roots: bump the anchor
                // nonce, recompute the block root (design B), and the same
                // ntime serves a fresh 2^32 header-nonce space.
                let next = nonce_partition.next(nonce);
                hashes_since_reroot += 1;
                let scheduled = anchor_reroot_hashes > 0
                    && hashes_since_reroot >= anchor_reroot_hashes;
                if anchor_delegation.is_some() && (next <= nonce || scheduled) {
                    anchor_nonce = anchor_nonce.wrapping_add(1);
                    hashes_since_reroot = 0;
                    let n = extranonce_size;
                    extranonce[n - 8..]
                        .copy_from_slice(&anchor_nonce.to_le_bytes());
                    full_extranonce = [
                        active_job.extranonce_prefix.clone(),
                        extranonce.clone(),
                    ]
                    .concat();
                    merkle_root = crate::anchor::anchor_share_root(
                        active_job.job_message.coinbase_tx_prefix.as_bytes(),
                        active_job.job_message.coinbase_tx_suffix.as_bytes(),
                        &full_extranonce,
                        anchor_delegation.as_ref().expect("anchor mode"),
                    )
                    .expect("anchor root must compute");
                    debug!(
                        "anchor re-root: anchor nonce {} root {}",
                        anchor_nonce,
                        merkle_root.iter().map(|b| format!("{b:02x}")).collect::<String>()
                    );
                }
                nonce = next;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use stratum_apps::stratum_core::binary_sv2::Sv2OptionOwned;
    use tokio::time::timeout;

    // A coinbase that parses once a 32-byte full extranonce is inserted, split here as a
    // 28-byte prefix plus 4 rollable bytes. The bytes come from the channels_sv2 client tests.
    const COINBASE_TX_PREFIX: &[u8] = &[
        2, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 255, 255, 255, 255, 34, 82, 0,
    ];
    const COINBASE_TX_SUFFIX: &[u8] = &[
        255, 255, 255, 255, 2, 0, 242, 5, 42, 1, 0, 0, 0, 22, 0, 20, 235, 225,
        183, 220, 194, 147, 204, 170, 14, 231, 67, 168, 111, 137, 223, 130, 88,
        194, 8, 252, 0, 0, 0, 0, 0, 0, 0, 0, 38, 106, 36, 170, 33, 169, 237,
        226, 246, 28, 63, 113, 209, 222, 253, 63, 169, 153, 223, 163, 105, 83,
        117, 92, 105, 6, 137, 121, 153, 98, 180, 139, 235, 216, 54, 151, 78,
        140, 249, 0, 0, 0, 0,
    ];

    /// A miner whose job 1 is active under `channel_target`, with the mining task spawned but
    /// not yet started: a current-thread runtime only runs it once the test awaits.
    fn miner_with_active_job(
        channel_target: Target,
    ) -> (ExtendedChannelMiner, async_channel::Receiver<OutboundFrame>) {
        let channel = ExtendedChannel::new(
            1,
            "user".to_string(),
            ExtranoncePrefix::from_wire(vec![0; 28]).unwrap(),
            channel_target,
            1.0,
            true,
            4,
            None,
        )
        .unwrap();
        let (upstream_sender, receiver) = async_channel::unbounded();
        let mut miner = ExtendedChannelMiner::new(
            channel,
            100,
            Duration::ZERO,
            NoncePartition::default(),
            false,
            upstream_sender,
            CancellationToken::new(),
            None,
            None,
            0,
        );
        miner
            .on_new_extended_mining_job(NewExtendedMiningJobOwned {
                channel_id: 1,
                job_id: 1,
                min_ntime: Sv2OptionOwned::new(None),
                version: 536870912,
                version_rolling_allowed: true,
                merkle_path: vec![].try_into().unwrap(),
                coinbase_tx_prefix: COINBASE_TX_PREFIX
                    .to_vec()
                    .try_into()
                    .unwrap(),
                coinbase_tx_suffix: COINBASE_TX_SUFFIX
                    .to_vec()
                    .try_into()
                    .unwrap(),
            })
            .unwrap();
        miner
            .on_set_new_prev_hash(SetNewPrevHashOwned {
                channel_id: 1,
                job_id: 1,
                prev_hash: [0u8; 32].into(),
                nbits: 453040064,
                min_ntime: 1745596970,
            })
            .unwrap();
        (miner, receiver)
    }

    /// A NewExtendedMiningJob that carries a min_ntime is already active (sv2-spec 5.3.16), so
    /// mining must restart on it at once instead of waiting for a SetNewPrevHash.
    #[tokio::test]
    async fn a_job_that_arrives_active_restarts_mining_at_once() {
        let (mut miner, _receiver) =
            miner_with_active_job(Target::from_le_bytes([0xff; 32]));
        let job_1_mining_task_token = miner.miner_cancellation_token.clone();

        miner
            .on_new_extended_mining_job(NewExtendedMiningJobOwned {
                channel_id: 1,
                job_id: 2,
                min_ntime: Sv2OptionOwned::new(Some(1745596980)),
                version: 536870912,
                version_rolling_allowed: true,
                merkle_path: vec![].try_into().unwrap(),
                coinbase_tx_prefix: COINBASE_TX_PREFIX
                    .to_vec()
                    .try_into()
                    .unwrap(),
                coinbase_tx_suffix: COINBASE_TX_SUFFIX
                    .to_vec()
                    .try_into()
                    .unwrap(),
            })
            .unwrap();

        assert!(
            job_1_mining_task_token.is_cancelled(),
            "the mining task of job 1 kept running"
        );
        assert!(!miner.miner_cancellation_token.is_cancelled());
        miner.miner_cancellation_token.cancel();
    }

    /// The miner's pre-check uses the channel target, relaxed here after the job became active,
    /// so it finds "shares" at once; the job keeps its unreachable target, so the channel rejects
    /// every one of them and none may be submitted.
    #[tokio::test]
    async fn shares_the_channel_rejects_are_not_submitted() {
        let mut unreachable = [0u8; 32];
        unreachable[0] = 1;
        let (mut miner, receiver) =
            miner_with_active_job(Target::from_le_bytes(unreachable));
        miner.set_target(Target::from_le_bytes([0xff; 32])).unwrap();

        assert!(
            timeout(Duration::from_millis(300), receiver.recv())
                .await
                .is_err(),
            "a share the channel rejected was submitted"
        );
        miner.miner_cancellation_token.cancel();
    }

    #[test]
    fn poisoned_lock_is_an_error_not_a_panic() {
        let channel = ExtendedChannel::new(
            1,
            "user".to_string(),
            ExtranoncePrefix::from_wire(vec![0; 28]).unwrap(),
            Target::from_le_bytes([0xff; 32]),
            1.0,
            true,
            4,
            None,
        )
        .unwrap();
        let (upstream_sender, _receiver) = async_channel::unbounded();
        let mut miner = ExtendedChannelMiner::new(
            channel,
            100,
            Duration::ZERO,
            NoncePartition::default(),
            false,
            upstream_sender,
            CancellationToken::new(),
            None,
            None,
            0,
        );

        let poison = catch_unwind(AssertUnwindSafe(|| {
            let _ = miner
                .extended_channel
                .write(|_channel| -> () { panic!("poison") });
        }));
        assert!(poison.is_err());

        assert!(matches!(
            miner.set_target(Target::from_le_bytes([1; 32])),
            Err(Sv2CpuMinerError::PoisonLock)
        ));
        assert!(matches!(
            miner.full_extranonce_size(),
            Err(Sv2CpuMinerError::PoisonLock)
        ));
    }
}
