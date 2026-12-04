//! gnostr_hashrate — pool-verified hash-rate measurement sidecar for one
//! gnostr-pool mesh node.
//!
//! Thin CLI over `gnostr_pool_ffi::hashrate` (see docs/
//! DECENTRALIZED_MINING_STRATEGY.md). The node name is the role: `miner-N`
//! announces a measurement window in BFT consensus time (read from the
//! time-sync sidecar's clock file), grinds double-SHA256 shares for exactly
//! that window, and publishes each share as found for the pools to verify.
//! `pool-N` validates each window against its own consensus clock,
//! recomputes every share's PoW independently, and gossips a
//! `hashrate-score` attestation on the control topic — the dashboard
//! already renders those as pool-verified H/s.

use clap::Parser;
use gnostr_pool_ffi::hashrate::{self, HashrateConfig};
use std::path::PathBuf;

#[derive(Parser, Debug)]
#[command(
    name = "gnostr_hashrate",
    about = "Pool-verified hash-rate measurement over the gnostr-pool mesh",
    version = concat!(env!("CARGO_PKG_VERSION"), " (", env!("BUILD_GIT_HASH"), ")")
)]
struct Args {
    /// kubo API port of the node to publish/subscribe through.
    #[arg(long)]
    api: u16,

    /// Node name: `miner-N` runs the miner protocol (windows + share
    /// grinding); `pool-N` runs the pool protocol (verification +
    /// attestation). The name IS the role.
    #[arg(long)]
    name: String,

    /// Peer ID of this node (the miner's identity in shares/windows).
    #[arg(long, default_value = "")]
    peer: String,

    /// The time-sync sidecar's clock file (`<name>.clock`): this node's BFT
    /// consensus clock, which windows and arrivals are measured against.
    #[arg(long)]
    clock_file: PathBuf,
    /// Control topic override (orchestrator passes its derived mesh topics).
    /// Falls back to the build-time topic.
    #[arg(long)]
    control_topic: Option<String>,
    /// Shares topic override (same derivation as control_topic).
    #[arg(long)]
    hashrate_topic: Option<String>,

    /// Bitcoin network this mesh mines on; tagged on attestations. Empty
    /// when run standalone (orchestrator passes its --chain).
    #[arg(long, default_value = "")]
    chain: String,

    /// Weeble-anchor enforcement on window claims (the orchestrator's
    /// --enforce-anchor, passed through): off | warn | on.
    #[arg(long, default_value = "off", value_parser = ["off", "warn", "on"])]
    enforce_anchor: String,

    /// Protocol share target: a share must show at least this many leading
    /// zero bits (double-SHA256) to count. Must match on miners and pools.
    #[arg(long, default_value_t = 18)]
    share_bits: u32,

    /// Measurement window length in consensus seconds.
    #[arg(long, default_value_t = 15.0)]
    window_secs: f64,

    /// How far ahead of "now" a window opens when announced.
    #[arg(long, default_value_t = 3.0)]
    lead_secs: f64,

    /// After a window closes, wait this long for in-flight shares before
    /// scoring it.
    #[arg(long, default_value_t = 2.0)]
    grace_secs: f64,

    /// Miner grinding workers (0 = one per CPU core).
    #[arg(long, default_value_t = 0)]
    workers: usize,

    /// Reject windows starting further in the future than this.
    #[arg(long, default_value_t = 60.0)]
    max_window_lead: f64,

    /// Reject windows longer than this.
    #[arg(long, default_value_t = 600.0)]
    max_window_len: f64,
}

fn main() {
    let args = Args::parse();
    let cfg = HashrateConfig {
        api: args.api,
        name: args.name.clone(),
        peer: args.peer,
        clock_file: args.clock_file,
        control_topic: args
            .control_topic
            .unwrap_or_else(|| hashrate::DEFAULT_CONTROL_TOPIC.into()),
        hashrate_topic: args
            .hashrate_topic
            .unwrap_or_else(|| hashrate::DEFAULT_HASHRATE_TOPIC.into()),
        chain: args.chain,
        enforce_anchor: args.enforce_anchor,
        share_bits: args.share_bits,
        window_secs: args.window_secs,
        lead_secs: args.lead_secs,
        grace_secs: args.grace_secs,
        workers: args.workers,
        max_window_lead: args.max_window_lead,
        max_window_len: args.max_window_len,
    };
    if args.name.starts_with("miner-") {
        hashrate::run_miner(&cfg);
    } else {
        hashrate::run_verifier(&cfg);
    }
}
