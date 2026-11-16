//! BIP54 header rules on testnet5 (BIP95): the timewarp grace widens from
//! the BIP94 600s to 2h at period-first heights, and the last block of a
//! difficulty period may not be timestamped earlier than the period's first
//! block (the Murch-Zawy negative-interval fix).
//!
//! Core: `ContextualCheckBlockHeader` in src/validation.cpp, gated on
//! `DEPLOYMENT_CONSENSUSCLEANUP`; `MAX_TIMEWARP_BIP54 = 2 * 60 * 60` in
//! src/consensus/consensus.h.

use bitcoin::block::{Header, Version};
use bitcoin::hashes::Hash;
use bitcoin::{BlockHash, CompactTarget, TxMerkleNode};
use rbitcoin_consensus::error::ConsensusError;
use rbitcoin_consensus::header::*;
use rbitcoin_consensus::params::ChainParams;
use rbitcoin_primitives::Height;

const PARENT_TIME: u32 = 1_800_000;

fn bare_header(time: u32) -> Header {
    Header {
        version: Version::from_consensus(4),
        prev_blockhash: BlockHash::from_byte_array([7; 32]),
        merkle_root: TxMerkleNode::from_byte_array([9; 32]),
        time,
        bits: CompactTarget::from_consensus(0x1a0fffff),
        nonce: 0,
    }
}

fn is_bad_header(err: &ConsensusError, want: &str) -> bool {
    matches!(err, ConsensusError::BadHeader(s) if *s == want)
        && rbitcoin_consensus::block_reject_reason(err) == want
}

/// BIP54: at a period-first height the header may be at most 2h before its
/// parent (`MAX_TIMEWARP_BIP54`); testnet5 has the cleanup rules from genesis.
#[test]
fn testnet5_timewarp_grace_is_two_hours_at_period_first() {
    let params = ChainParams::testnet5();
    check_timewarp(
        &params,
        Height(2016),
        PARENT_TIME,
        &bare_header(PARENT_TIME - MAX_TIMEWARP_BIP54),
    )
    .expect("exactly 2h before the parent is allowed");
    let err = check_timewarp(
        &params,
        Height(2016),
        PARENT_TIME,
        &bare_header(PARENT_TIME - MAX_TIMEWARP_BIP54 - 1),
    )
    .expect_err("more than 2h before the parent is a timewarp");
    assert!(is_bad_header(&err, "time-timewarp-attack"));
}

/// BIP94 keeps its 600s grace on testnet4; cleanup chains take the wider one.
#[test]
fn timewarp_grace_stays_ten_minutes_on_bip94_chains() {
    let params = ChainParams::testnet4();
    check_timewarp(
        &params,
        Height(2016),
        PARENT_TIME,
        &bare_header(PARENT_TIME - MAX_TIMEWARP),
    )
    .expect("600s before the parent is allowed on testnet4");
    let err = check_timewarp(
        &params,
        Height(2016),
        PARENT_TIME,
        &bare_header(PARENT_TIME - MAX_TIMEWARP - 1),
    )
    .expect_err("601s before the parent is a timewarp on testnet4");
    assert!(is_bad_header(&err, "time-timewarp-attack"));
}

/// No cleanup, no BIP94 (mainnet): there is no period-first timestamp rule.
#[test]
fn timewarp_rule_is_absent_without_bip94_or_cleanup() {
    let params = ChainParams::mainnet();
    check_timewarp(
        &params,
        Height(2016),
        PARENT_TIME,
        &bare_header(PARENT_TIME - 10 * MAX_TIMEWARP_BIP54),
    )
    .expect("mainnet has no timewarp check");
}

/// The timewarp check only runs at period-first heights.
#[test]
fn timewarp_rule_skips_non_boundary_heights() {
    let params = ChainParams::testnet5();
    check_timewarp(&params, Height(2017), PARENT_TIME, &bare_header(PARENT_TIME - 86_400))
        .expect("off-boundary headers carry no timewarp rule");
}

/// BIP54 negative intervals: the last block of a difficulty period
/// (`height % 2016 == 2015`) may not be earlier than the period's first block.
#[test]
fn testnet5_last_block_of_period_may_not_precede_period_first() {
    let params = ChainParams::testnet5();
    let first_time = PARENT_TIME - 2015 * 600;
    check_negative_interval(&params, Height(2015), Some(first_time), &bare_header(first_time))
        .expect("equal to the period first time is allowed");
    let err = check_negative_interval(
        &params,
        Height(2015),
        Some(first_time),
        &bare_header(first_time - 1),
    )
    .expect_err("earlier than the period first block is a negative interval");
    assert!(is_bad_header(&err, "time-negative-interval"));
}

/// Only the period's last block carries the rule, and only on cleanup chains.
#[test]
fn negative_interval_gates_on_height_and_cleanup_flag() {
    let params = ChainParams::testnet5();
    // One block earlier (not the period's last): free to predate the period.
    check_negative_interval(&params, Height(2014), Some(0), &bare_header(0))
        .expect("non-last blocks carry no negative-interval rule");
    // Chains without the cleanup deployment keep the historical freedom.
    let t4 = ChainParams::testnet4();
    let err = check_negative_interval(&t4, Height(2015), Some(1), &bare_header(0));
    assert!(err.is_ok(), "testnet4 predates BIP54");
}

/// A cleanup chain at the period's last block without the caller-supplied
/// period-first header is an internal error, never a silent skip.
#[test]
fn negative_interval_requires_the_period_first_header() {
    let params = ChainParams::testnet5();
    let err = check_negative_interval(&params, Height(2015), None, &bare_header(PARENT_TIME))
        .expect_err("missing period first header must not skip the rule");
    assert!(is_bad_header(&err, "missing period first header"));
}
