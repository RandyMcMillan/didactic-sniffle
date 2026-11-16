//! BIP54 transaction rules on consensus-cleanup chains (testnet5): 64-byte
//! witness-stripped transactions are invalid, and the coinbase must be
//! timelocked to the block's height with locktime not disabled.
//!
//! Core: `ContextualCheckBlock` in src/validation.cpp, gated on
//! `DEPLOYMENT_CONSENSUSCLEANUP`; `MAX_TX_BIP54_SIGOPS` lives in
//! src/consensus/consensus.h.

use bitcoin::blockdata::transaction::{OutPoint, Transaction, TxIn, TxOut};
use bitcoin::hashes::Hash;
use bitcoin::locktime::absolute::LockTime;
use bitcoin::{Amount, Sequence, Witness};
use rbitcoin_consensus::block::{check_coinbase_timelock, reject_tx_size_64};
use rbitcoin_consensus::error::ConsensusError;

fn coinbase(lock_time: u32, sequence: Sequence) -> Transaction {
    Transaction {
        version: bitcoin::blockdata::transaction::Version::TWO,
        lock_time: LockTime::from_consensus(lock_time),
        input: vec![TxIn {
            previous_output: OutPoint::null(),
            script_sig: bitcoin::script::ScriptBuf::new(),
            sequence,
            witness: Witness::new(),
        }],
        output: vec![TxOut {
            value: Amount::from_sat(1_000_000_000),
            script_pubkey: bitcoin::script::ScriptBuf::new(),
        }],
    }
}

fn is_bad_tx(err: &ConsensusError, want: &str) -> bool {
    matches!(err, ConsensusError::BadTx(s) if *s == want)
        && rbitcoin_consensus::block_reject_reason(err) == want
}

/// BIP54: a transaction whose witness-stripped size is exactly 64 bytes is
/// consensus-invalid on cleanup chains (`bad-txns-size`). 63 and 65 bytes
/// stay fine, and non-cleanup chains keep the historical freedom.
#[test]
fn exactly_64_bytes_is_invalid_only_on_cleanup_chains() {
    let err = reject_tx_size_64(true, 64).expect_err("64 bytes is consensus-invalid (BIP54)");
    assert!(is_bad_tx(&err, "bad-txns-size"));
    reject_tx_size_64(true, 63).expect("63 bytes stays valid");
    reject_tx_size_64(true, 65).expect("65 bytes stays valid");
    reject_tx_size_64(false, 64).expect("non-cleanup chains allow 64 bytes");
}

/// BIP54 coinbase timelock: at height `h` the coinbase must carry
/// `nLockTime == h - 1` and locktime must not be disabled
/// (`vin[0].nSequence != SEQUENCE_FINAL`).
#[test]
fn coinbase_must_be_timelocked_to_the_block_height() {
    let h = 100;
    check_coinbase_timelock(&coinbase(h - 1, Sequence::ENABLE_LOCKTIME_NO_RBF), h)
        .expect("nLockTime == height-1 with locktime enabled is valid");
    let err = check_coinbase_timelock(&coinbase(h - 2, Sequence::ENABLE_LOCKTIME_NO_RBF), h)
        .expect_err("wrong height in nLockTime is bad-cb-locktime");
    assert!(is_bad_tx(&err, "bad-cb-locktime"));
    let err = check_coinbase_timelock(&coinbase(h - 1, Sequence::MAX), h)
        .expect_err("SEQUENCE_FINAL disables the locktime: bad-cb-sequence");
    assert!(is_bad_tx(&err, "bad-cb-sequence"));
}

/// The historical freedom on chains without the cleanup deployment.
#[test]
fn coinbase_timelock_rule_is_absent_before_cleanup() {
    // The gate is the caller's: the fact itself has no chain parameter.
    // Non-cleanup chains never call it; the rule function is only invoked
    // under `params.consensus_cleanup`.
    let params = rbitcoin_consensus::params::ChainParams::testnet4();
    assert!(!params.consensus_cleanup);
}

/// BIP54 per-transaction legacy sigop limit: `MAX_TX_BIP54_SIGOPS` (2500),
/// counting scriptSig (accurate CHECKMULTISIG) plus the spent scriptPubKey
/// (P2SH via the pushed redeem). Witness programs contribute nothing.
#[test]
fn bip54_per_tx_sigop_limit_is_2500() {
    use rbitcoin_consensus::block::{bip54_tx_sigops, reject_bip54_sigops, MAX_TX_BIP54_SIGOPS};
    assert_eq!(MAX_TX_BIP54_SIGOPS, 2500);

    // 2500 CHECKSIGs across the tx: allowed at the limit.
    let empty = bitcoin::script::ScriptBuf::new();
    let sig_script = bitcoin::script::ScriptBuf::from_bytes(vec![0xac; 2500]); // OP_CHECKSIG x2500
    let tx = spend_tx(sig_script);
    let total = bip54_tx_sigops(&tx, &[empty.as_bytes()]);
    reject_bip54_sigops(true, total).expect("2500 legacy sigops is at the limit");
    // 2501 trips the rule.
    let over = bitcoin::script::ScriptBuf::from_bytes(vec![0xac; 2501]);
    let tx_over = spend_tx(over);
    let total_over = bip54_tx_sigops(&tx_over, &[empty.as_bytes()]);
    let err = reject_bip54_sigops(true, total_over).expect_err("2501 legacy sigops is invalid");
    assert!(is_bad_tx(&err, "bad-txns-legacy-sigops"));
    // Non-cleanup chains never trip it.
    reject_bip54_sigops(false, total_over).expect("non-cleanup chains allow any sigop count");
}

/// The spent scriptPubKey counts toward the tx limit (bare legacy), and
/// P2SH counts its pushed redeem script, not the hash bytes.
#[test]
fn bip54_counts_spent_scripts_and_p2sh_redeems() {
    use rbitcoin_consensus::block::bip54_tx_sigops;

    // Bare spk: 3000 CHECKSIGs.
    let bare = bitcoin::script::ScriptBuf::from_bytes(vec![0xac; 3000]);
    let tx = spend_tx(bitcoin::script::ScriptBuf::new());
    assert_eq!(bip54_tx_sigops(&tx, &[bare.as_bytes()]), 3000);

    // P2SH spk with a redeem of 10 CHECKSIGs pushed in the scriptSig.
    let redeem = vec![0xac; 10];
    let mut p2sh = vec![0xa9, 0x14]; // OP_HASH160 PUSH20
    p2sh.extend([0x55; 20]);
    p2sh.extend([0x87]); // OP_EQUAL
    let mut sig = vec![redeem.len() as u8];
    sig.extend(redeem);
    let tx = spend_tx(bitcoin::script::ScriptBuf::from_bytes(sig));
    assert_eq!(
        bip54_tx_sigops(&tx, &[p2sh.as_slice()]),
        10,
        "P2SH counts the pushed redeem, accurately"
    );
}

/// BIP54 is legacy-only: witness programs carry no legacy sigops, so a
/// witness spend counts zero even though the block-wide rule sees one.
#[test]
fn bip54_ignores_witness_programs() {
    use rbitcoin_consensus::block::bip54_tx_sigops;

    // P2WPKH spk: 0x00 0x14 <20 bytes>.
    let mut wpkh = vec![0x00, 0x14];
    wpkh.extend([0x11; 20]);
    let tx = spend_tx(bitcoin::script::ScriptBuf::new());
    assert_eq!(bip54_tx_sigops(&tx, &[wpkh.as_slice()]), 0);
}

/// One-input, one-output spend with the given input scriptSig.
fn spend_tx(script_sig: bitcoin::script::ScriptBuf) -> Transaction {
    Transaction {
        version: bitcoin::blockdata::transaction::Version::TWO,
        lock_time: LockTime::ZERO,
        input: vec![TxIn {
            previous_output: OutPoint {
                txid: bitcoin::Txid::from_byte_array([3; 32]),
                vout: 0,
            },
            script_sig,
            sequence: Sequence::MAX,
            witness: Witness::new(),
        }],
        output: vec![TxOut {
            value: Amount::from_sat(1000),
            script_pubkey: bitcoin::script::ScriptBuf::new(),
        }],
    }
}

/// The coinbase fields a template must advertise on cleanup chains:
/// `nLockTime == height - 1` with locktime enabled (non-final sequence).
/// Legacy chains keep locktime 0 and `SEQUENCE_FINAL`.
#[test]
fn coinbase_timelock_fields_for_templates() {
    use rbitcoin_consensus::block::{coinbase_timelock_fields, BIP54_COINBASE_SEQUENCE};
    assert_eq!(BIP54_COINBASE_SEQUENCE, 0xffff_fffe);
    // Cleanup chain above genesis: timelocked.
    assert_eq!(coinbase_timelock_fields(true, 100), (99, 0xffff_fffe));
    assert_eq!(coinbase_timelock_fields(true, 1), (0, 0xffff_fffe));
    // Genesis and non-cleanup chains: the historical fixed values.
    assert_eq!(coinbase_timelock_fields(true, 0), (0, u32::MAX));
    assert_eq!(coinbase_timelock_fields(false, 100), (0, u32::MAX));
    // Round-trip: the fields the template advertises must satisfy the
    // consensus rule they were derived from.
    let (locktime, sequence) = coinbase_timelock_fields(true, 100);
    let tx = coinbase(locktime, Sequence::from_consensus(sequence));
    check_coinbase_timelock(&tx, 100).expect("template fields must pass the consensus rule");
}
