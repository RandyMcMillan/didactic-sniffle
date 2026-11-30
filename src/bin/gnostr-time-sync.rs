//! bft_time_sync — BFT time-agreement sidecar for one gnostr-pool mesh node.
//!
//! Thin CLI over `gnostr_pool_ffi::time_sync`: subscribes to the
//! `gnostr-pool/control/v1` heartbeat topic through the node's kubo HTTP API,
//! turns each peer heartbeat's `ts` into a clock estimate, and runs the BFT
//! consensus from `gnostr_pool_ffi::bft_time` (see docs/BFT_TIME.md).
//!
//! Every sync round writes a JSON clock state to `--clock-file`
//! (`{"offset_ms", "slew_rate", "status", "logical_ts", "samples"}`), which
//! the orchestrator's heartbeat publisher embeds so the whole mesh — and the
//! dashboard — can see every node's clock health. Consensus failures are
//! gossiped back to the control topic as `{"type":"clock-alert", ...}`.

use clap::Parser;
use gnostr_pool_ffi::time_sync::{self, TimeSyncConfig};
use std::path::PathBuf;

#[derive(Parser, Debug)]
#[command(
    name = "bft_time_sync",
    about = "BFT mesh time sync over the gnostr-pool control topic",
    version = concat!(env!("CARGO_PKG_VERSION"), " (", env!("BUILD_GIT_HASH"), ")")
)]
struct Args {
    /// kubo API port of the node to sample through.
    #[arg(long)]
    api: u16,

    /// Node name (used in alerts and log lines).
    #[arg(long)]
    name: String,

    /// Peer ID of this node (excluded from its own estimate set).
    #[arg(long, default_value = "")]
    peer: String,

    /// Write the clock state JSON here after every sync round.
    #[arg(long)]
    clock_file: PathBuf,
    /// Control topic override (orchestrator passes its derived mesh topics).
    /// Falls back to the build-time topic.
    #[arg(long)]
    control_topic: Option<String>,

    /// Byzantine fault budget; at least 2f+1 fresh samples are required.
    #[arg(long, default_value_t = 1)]
    f: usize,

    /// Seconds between sync rounds (should match the heartbeat interval).
    #[arg(long, default_value_t = 5.0)]
    interval: f64,

    /// Drop peer samples older than this many seconds.
    #[arg(long, default_value_t = 20.0)]
    sample_ttl: f64,
}

fn main() {
    let args = Args::parse();
    let cfg = TimeSyncConfig {
        api: args.api,
        name: args.name,
        peer: args.peer,
        clock_file: args.clock_file,
        control_topic: args
            .control_topic
            .unwrap_or_else(|| time_sync::DEFAULT_CONTROL_TOPIC.into()),
        f: args.f,
        interval: args.interval,
        sample_ttl: args.sample_ttl,
    };
    time_sync::run(&cfg);
}
