use anyhow::Result;
use sv2_services::client::service::event::{Sv2ClientEvent, Sv2ClientEventError};
use sv2_services::client::service::outcome::Sv2ClientOutcome;
use sv2_services::client::service::subprotocols::template_distribution::handler::Sv2TemplateDistributionClientHandler;
use sv2_services::client::service::subprotocols::template_distribution::trigger::TemplateDistributionClientTrigger;
use sv2_services::roles_logic_sv2::template_distribution_sv2::{
    NewTemplate, RequestTransactionDataError, RequestTransactionDataSuccess, SetNewPrevHash,
};
use sv2_services::server::service::event::Sv2ServerEvent;
use sv2_services::server::service::subprotocols::mining::trigger::MiningServerTrigger;
use tracing::{error, info};

use std::sync::Arc;
use tokio::sync::RwLock;

use crate::utils::bip34_block_height;

#[derive(Debug, Clone)]
pub struct PlebLotteryTemplateDistributionClientHandler {
    current_height: Arc<RwLock<u64>>,
    coinbase_output_max_additional_size: u32,
    coinbase_output_max_additional_sigops: u16,
    shared_state: crate::state::SharedStateHandle,
}

impl PlebLotteryTemplateDistributionClientHandler {
    pub fn new(
        coinbase_output_max_additional_size: u32,
        coinbase_output_max_additional_sigops: u16,
        shared_state: crate::state::SharedStateHandle,
    ) -> Self {
        Self {
            current_height: Arc::new(RwLock::new(0)),
            coinbase_output_max_additional_size,
            coinbase_output_max_additional_sigops,
            shared_state,
        }
    }
}

impl Sv2TemplateDistributionClientHandler
    for PlebLotteryTemplateDistributionClientHandler
{
    async fn start(
        &mut self,
    ) -> Result<Sv2ClientOutcome<'static>, Sv2ClientEventError> {
        Ok(Sv2ClientOutcome::TriggerNewEvent(Box::new(
            Sv2ClientEvent::TemplateDistributionTrigger(
                TemplateDistributionClientTrigger::SetCoinbaseOutputConstraints(
                    self.coinbase_output_max_additional_size,
                    self.coinbase_output_max_additional_sigops,
                ),
            ),
        )))
    }

    async fn handle_new_template(
        &self,
        template: NewTemplate<'static>,
    ) -> Result<Sv2ClientOutcome<'static>, Sv2ClientEventError> {
        info!(
            "Received NewTemplate message from Template Provider: {}",
            template
        );
        let current_height =
            match bip34_block_height(&template.coinbase_prefix.to_vec()) {
                Ok(height) => height.checked_sub(1).unwrap_or(0), // Subtract 1 to get the **current** height
                Err(_) => 0,
            };

        {
            let mut height = self.current_height.write().await;
            if current_height != *height {
                *height = current_height;
                info!("Current Block Height: {}", current_height);
            }
        }

        let template_id = template.template_id;
        let outcome = Sv2ClientOutcome::TriggerNewEvent(Box::new(
            Sv2ClientEvent::MultipleEvents(Box::new(vec![
                // Forward the template to the mining server (job creation).
                Sv2ClientEvent::SendEventToSiblingServerService(Box::new(
                    Sv2ServerEvent::MiningTrigger(
                        MiningServerTrigger::NewTemplate(template),
                    ),
                )),
                // And request the full transaction set: the anchor-nonce
                // delegation (E3) is detected from it when it arrives.
                Sv2ClientEvent::TemplateDistributionTrigger(
                    TemplateDistributionClientTrigger::TransactionDataNeeded(
                        template_id,
                    ),
                ),
            ])),
        ));
        Ok(outcome)
    }

    async fn handle_set_new_prev_hash(
        &self,
        prev_hash: SetNewPrevHash<'static>,
    ) -> Result<Sv2ClientOutcome<'static>, Sv2ClientEventError> {
        info!(
            "Received SetNewPrevHash message from Template Provider: {}",
            prev_hash
        );
        let outcome = Sv2ClientOutcome::TriggerNewEvent(Box::new(
            Sv2ClientEvent::SendEventToSiblingServerService(Box::new(
                Sv2ServerEvent::MiningTrigger(
                    MiningServerTrigger::SetNewPrevHash(prev_hash),
                ),
            )),
        ));
        Ok(outcome)
    }

    async fn handle_request_transaction_data_success(
        &self,
        transaction_data: RequestTransactionDataSuccess<'static>,
    ) -> Result<Sv2ClientOutcome<'static>, Sv2ClientEventError> {
        // The full witness-encoded tx set for the latest template. Detect
        // the anchor-nonce delegation (E3): the join whose memo section
        // carries FLAG_NONCE. Stored in shared state for job creation and
        // share verification; absent when the template has no such join.
        let txs: Vec<Vec<u8>> = transaction_data
            .transaction_list
            .into_inner()
            .into_iter()
            .map(|b| b.to_vec())
            .collect();
        let template_id = transaction_data.template_id;
        let mut delegation = crate::delegation::detect_delegation(&txs).map(
            |mut d| {
                d.template_id = template_id;
                d
            },
        );
        {
            let mut state = self.shared_state.write().await;
            // The miner's correlation key (E3.5): the template's coinbase
            // merkle path, passed through to every extended job unchanged.
            // Attach it only while the latest template IS this one — a
            // newer template's own tx data is already in flight and will
            // overwrite the delegation; a stale path would mis-correlate.
            if let Some(d) = delegation.as_mut() {
                if let Some(t) = &state.latest_template {
                    if t.template_id == template_id {
                        d.merkle_path = t
                            .merkle_path
                            .to_vec()
                            .into_iter()
                            .filter_map(|e| e.try_into().ok())
                            .collect();
                    }
                }
            }
            state.delegation = delegation.clone();
        }
        match &delegation {
            Some(d) => info!(
                "anchor delegation: tx index {} nonce offset {} ({} template txs)",
                d.tx_index,
                d.nonce_offset,
                d.txids().len()
            ),
            None => info!("no FLAG_NONCE anchor in this template's tx set"),
        }
        Ok(Sv2ClientOutcome::Ok)
    }

    async fn handle_request_transaction_data_error(
        &self,
        _error: RequestTransactionDataError<'static>,
    ) -> Result<Sv2ClientOutcome<'static>, Sv2ClientEventError> {
        error!("Received unexpected RequestTransactionDataError");
        Err(Sv2ClientEventError::UnsupportedMessage)
    }
}

#[cfg(test)]
mod tests {
    use bitcoin::consensus::{deserialize, serialize};
    use bitcoin::Transaction;
    use sv2_services::roles_logic_sv2::codec_sv2::binary_sv2::{
        Seq0255, B0255, B064K,
    };
    use sv2_services::roles_logic_sv2::job_creator::JobsCreators;
    use sv2_services::roles_logic_sv2::template_distribution_sv2::NewTemplate;

    /// BIP54 (testnet5): a template advertising the height-timelocked
    /// coinbase (`nLockTime = height - 1`, non-final sequence) must produce
    /// an extended job whose prefix + extranonce + suffix rebuilds to
    /// exactly that coinbase. This is the production hop between our SV2
    /// template provider and the miners: the pool hands the job out, the
    /// miner returns shares against it, and the pool's SubmitSolution
    /// coinbase must still carry these fields or rbitcoin rejects the block
    /// (`bad-cb-locktime` / `bad-cb-sequence`). A library regression that
    /// hardcoded locktime 0 would fail here.
    #[test]
    fn extended_job_coinbase_carries_the_templates_bip54_timelock() {
        const HEIGHT: u32 = 100;
        const LOCKTIME: u32 = HEIGHT - 1;
        const SEQUENCE: u32 = 0xffff_fffe;
        const EXTRANONCE_LEN: u8 = 16;

        let output = bitcoin::TxOut {
            value: bitcoin::Amount::from_sat(50 * 100_000_000),
            script_pubkey: bitcoin::ScriptBuf::from_bytes(vec![0x51]),
        };
        let mut template = NewTemplate {
            template_id: 7,
            future_template: false,
            version: 0x2000_0000,
            coinbase_tx_version: 2,
            coinbase_prefix: B0255::try_from(vec![0x03, 0x51, 0x52, 0x53])
                .expect("prefix"),
            coinbase_tx_input_sequence: SEQUENCE,
            coinbase_tx_value_remaining: 50 * 100_000_000,
            coinbase_tx_outputs_count: 1,
            coinbase_tx_outputs: B064K::try_from(serialize(&output))
                .expect("outputs"),
            coinbase_tx_locktime: LOCKTIME,
            merkle_path: Seq0255::new(Vec::new()).expect("path"),
        };

        let mut creators = JobsCreators::new(EXTRANONCE_LEN);
        let job = creators
            .on_new_template(&mut template, false, vec![])
            .expect("extended job");

        // Rebuild the coinbase exactly like the miner (and like
        // `extended_job_to_non_segwit` documents): prefix + extranonce
        // space + suffix.
        let mut raw = job.coinbase_tx_prefix.to_vec();
        raw.extend_from_slice(&[0u8; EXTRANONCE_LEN as usize]);
        raw.extend_from_slice(job.coinbase_tx_suffix.inner_as_ref());
        let coinbase: Transaction =
            deserialize(&raw).expect("rebuilt coinbase deserializes");

        assert_eq!(coinbase.lock_time.to_consensus_u32(), LOCKTIME);
        assert_eq!(coinbase.input[0].sequence.to_consensus_u32(), SEQUENCE);
        assert_ne!(
            coinbase.input[0].sequence,
            bitcoin::Sequence::MAX,
            "BIP54: a SEQUENCE_FINAL coinbase disables the height timelock"
        );
    }
}
