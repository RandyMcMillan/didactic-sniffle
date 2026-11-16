//! End-to-end: the SV2 template provider serves testnet5 (BIP95). The
//! hand-built genesis goes through the confirm pipeline, and the first
//! `NewTemplate` advertises a coinbase that satisfies the BIP54 timelock
//! rule (`nLockTime == height - 1`, locktime enabled) instead of the legacy
//! `0`/`SEQUENCE_FINAL` pair that would make the block invalid.

use crate::test_chain::testnet5_genesis_chain;
use bitcoin::absolute::LockTime;
use bitcoin::transaction::Version;
use bitcoin::{Amount, OutPoint, ScriptBuf, Sequence, Transaction, TxIn, TxOut, Witness};
use rbitcoin_consensus::{bip34_height_script, block_subsidy, ChainParams};
use rbitcoin_sv2::testutil::TpClient;
use rbitcoin_sv2::{
    run_sv2_tp, Sv2TpConfig, CONSTRAINTS_COOLDOWN_TEST, FEE_DELTA, SETUP_TIMEOUT,
    TEMPLATE_INTERVAL, WRITE_TIMEOUT,
};
use std::sync::Arc;
use std::time::Duration;

use template_distribution_sv2::{NewTemplate, MESSAGE_TYPE_NEW_TEMPLATE};

async fn recv_in_time(c: &mut TpClient) -> rbitcoin_sv2::Frame {
    tokio::time::timeout(Duration::from_secs(10), c.recv())
        .await
        .expect("message in time")
        .expect("message")
}

#[tokio::test(flavor = "multi_thread")]
async fn testnet5_first_template_advertises_a_bip54_coinbase() {
    let tc = testnet5_genesis_chain("sv2-t5-first-template");
    let params = ChainParams::testnet5();
    // Same live-tip rule as the regtest journeys: freeze the node clock at
    // the (genesis) tip so the stale tip keeps templates flowing.
    let tip_time = tc.chain.tip_header().expect("tip").time;
    tc.chain.clock.set_mock(i64::from(tip_time));
    assert_eq!(
        tc.chain.query.tip_height().expect("tip").0, 0,
        "the testnet5 journey starts at the genesis tip"
    );

    let tp = run_sv2_tp(Sv2TpConfig {
        listen: "127.0.0.1:0".parse().unwrap(),
        chain: Arc::clone(&tc.chain),
        authority_secret: [7; 32],
        cert_validity: Duration::from_secs(3600),
        stale_grace: Duration::from_secs(10),
        setup_timeout: SETUP_TIMEOUT,
        idle_timeout: None,
        write_timeout: WRITE_TIMEOUT,
        fee_delta: FEE_DELTA,
        template_interval: TEMPLATE_INTERVAL,
        constraints_cooldown: CONSTRAINTS_COOLDOWN_TEST,
    })
    .await
    .expect("listen");
    let mut c = TpClient::connect(tp.local_addr, tp.authority_pubkey)
        .await
        .expect("handshake");
    c.setup_connection(2, 2, 2, 0).await.unwrap();
    c.recv().await.expect("setup reply");
    c.coinbase_output_constraints(0, 0).await.unwrap();

    let mut f = recv_in_time(&mut c).await;
    assert_eq!(f.msg_type, MESSAGE_TYPE_NEW_TEMPLATE);
    let t: NewTemplate = binary_sv2::from_bytes(&mut f.payload).expect("decode");

    // Height 1: BIP54 says nLockTime == 0 with a non-final sequence. The
    // legacy pair (0, SEQUENCE_FINAL) is indistinguishable in locktime but
    // must never appear in sequence — that is the pin that fails when the
    // template builder ignores the cleanup rules.
    let next_h = 1u32;
    assert_eq!(
        (t.coinbase_tx_locktime, t.coinbase_tx_input_sequence),
        (next_h - 1, rbitcoin_consensus::block::BIP54_COINBASE_SEQUENCE),
        "testnet5 template coinbase must be timelocked with locktime enabled"
    );
    assert_eq!(
        t.coinbase_prefix.as_ref(),
        bip34_height_script(next_h),
        "BIP34 height push for the template's block"
    );
    assert_eq!(
        t.coinbase_tx_value_remaining,
        block_subsidy(next_h, &params) as u64,
        "genesis-only chain: no mempool fees"
    );

    // Reconstruct the coinbase exactly as a miner would from the template
    // and prove it passes the consensus rule it will be judged by.
    let coinbase = Transaction {
        version: Version::TWO,
        lock_time: LockTime::from_consensus(t.coinbase_tx_locktime),
        input: vec![TxIn {
            previous_output: OutPoint::null(),
            script_sig: ScriptBuf::from_bytes(t.coinbase_prefix.as_ref().to_vec()),
            sequence: Sequence::from_consensus(t.coinbase_tx_input_sequence),
            witness: Witness::from_slice(&[[0u8; 32]]),
        }],
        output: vec![TxOut {
            value: Amount::from_sat(t.coinbase_tx_value_remaining),
            script_pubkey: ScriptBuf::from_bytes(vec![0x51]),
        }],
    };
    rbitcoin_consensus::block::check_coinbase_timelock(&coinbase, next_h)
        .expect("the advertised coinbase passes the BIP54 rule");

    tp.shutdown().await;
}
