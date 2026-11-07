//! gnostr-pool — the demo mesh orchestrator (this crate's binary).
//!
//! Boots a local gnostr-pool demo mesh: a regtest rbitcoin node, N pool
//! IPFS nodes + miner nodes (in-process kubo nodes through this crate's FFI
//! lib — no ipfs binary is spawned), the pleblottery SV2 pool, the sv2 CPU
//! miner, the pool dashboard, and optionally a Bitcoin Qt GUI node and a
//! mempool filler. Heartbeats go to gnostr-pool/control/v1, mempool
//! snapshots to gnostr-pool/mempool/v1, both over FFI pubsub.
//!
//! Modes:
//!   --pools N              cluster of N pool nodes + 1 miner, headless
//!   --pools N --dashboard  the same, plus the dashboard on port 8199
//!   --connect <peer>       single miner node joining a running mesh
//!   --pools N --connect P  cluster branched onto a running mesh via P
//!   --public               join the broader IPFS network: default bootstrap
//!                          + public DHT + rendezvous-CID discovery sidecars
//!   --clean                (regtest only) wipe chain, mesh repos and logs
//!                          before booting
//!
//! Run from anywhere: paths resolve relative to this crate
//! (CARGO_MANIFEST_DIR).
//! Build: cargo build   (binary: gnostr-pool)

use clap::Parser;
use gnostr_pool_ffi::cli::{self, Args};
use gnostr_pool_ffi as ipfs;
use gnostr_pool_ffi::child_reaper::{kill_all, tracked};
use gnostr_pool_ffi::chain;
use gnostr_pool_ffi::cpu_miner;
use gnostr_pool_ffi::orchestrator;
use gnostr_pool_ffi::paths;
use gnostr_pool_ffi::pool_server;
use gnostr_pool_ffi::util;
use std::time::Duration;

// ---------------------------------------------------------------------------
// Constants (single source of truth for the demo's ports and identity)
// ---------------------------------------------------------------------------

/// Build identity, stamped by build.rs: `name version (short-hash)`. The hash
/// is "unknown" outside a git checkout. Reported in debug logging so test and
/// debug captures are attributable to the exact commit that produced them.
const BUILD_ID: &str = concat!(
    env!("CARGO_PKG_NAME"),
    " ",
    env!("CARGO_PKG_VERSION"),
    " (",
    env!("BUILD_GIT_HASH"),
    ")"
);

const DASHBOARD_PORT: u16 = 8199;

// ---------------------------------------------------------------------------
// main
// ---------------------------------------------------------------------------

fn main() {
    let args = Args::parse();
    paths::set_debug_quorum(args.debug_quorum);
    if args.debug_quorum {
        println!("debug-quorum: tiny windows (4s), share target 16 bits, 2s aggregator");
    }
    cli::init_logging(args.logging);
    log::debug!("build: {BUILD_ID}");
    paths::set_datadir(args.datadir.clone());
    if let Err(e) = std::fs::create_dir_all(&args.datadir) {
        eprintln!(
            "error: could not create datadir {}: {e}",
            args.datadir.display()
        );
        std::process::exit(1);
    }
    if args.miners < 1 {
        eprintln!("--miners must be a positive integer");
        std::process::exit(1);
    }
    if let Some(ns) = args.nonce_start {
        if ns == u32::MAX {
            // allowed; the u32 range check is clap's, this keeps the boundary
        }
        let _ = ns;
    }
    // --mixed (cluster mode) splits the run's miners into two classes: even
    // positions hash the full 32-bit nonce range, odd positions hash only the
    // --gaps ranges (defaulting to the 'example' preset when --gaps is absent).
    if args.mixed && args.miners < 2 {
        eprintln!("--mixed requires --miners 2 or more");
        std::process::exit(1);
    }
    let gaps_spec = match (args.gaps.as_deref(), args.mixed) {
        (Some(g), _) => Some(g),
        (None, true) => Some("example"),
        (None, false) => None,
    };
    let gaps_toml = match gaps_spec.map(util::gaps_to_toml) {
        Some(Ok(g)) => Some(g),
        Some(Err(e)) => {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
        None => None,
    };
    let delay_ms = match args.delay.as_deref().map(util::delay_to_ms) {
        Some(Ok(d)) => Some(d),
        Some(Err(e)) => {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
        None => None,
    };

    // Kill everything we spawned on Ctrl-C / SIGTERM.
    ctrlc::set_handler(move || {
        let pids = tracked();
        kill_all(&pids);
        std::process::exit(130);
    })
    .expect("failed to install signal handler");

    if args.clean {
        chain::clean_regtest_state(&paths::datadir(), &paths::ipfs_home());
    }

    let btc_node = chain::ensure_chain_node(&paths::datadir());
    let _wallet_ok = chain::start_wallet_sidecar(&btc_node.chain);
    chain::start_tx_spam(args.tx_spam, &btc_node.chain);
    if args.gui {
        chain::start_gui();
    }

    let _ = std::fs::create_dir_all(paths::ipfs_home());
    // Pubsub subscription handles — dropping one unsubscribes, so they are
    // held here for the whole run.
    let mut subs: Vec<ipfs::PubSubSubscription> = Vec::new();

    // --- --connect-only mode ------------------------------------------------
    if args.connect.is_some() && args.pools.is_none() {
        orchestrator::connect_only(&args, &btc_node, gaps_toml.as_deref(), delay_ms.as_deref(), &mut subs);
        return;
    }

    // --- cluster mode -------------------------------------------------------
    let pools = args.pools.unwrap_or(1);
    let (nodes, miner_nodes) = orchestrator::cluster_mesh(
        &args,
        &btc_node,
        pools,
        DASHBOARD_PORT,
        &mut subs,
    );

    if std::env::var("IPFS_MESH_ONLY").as_deref() == Ok("1") {
        println!("IPFS_MESH_ONLY=1: mesh running, mining stack not started. Ctrl-C to stop.");
        loop {
            std::thread::sleep(Duration::from_secs(3600));
        }
    }

    // The coinbase is the pool-verified split, and the pool holds back all
    // work until the mining quorum is verified (docs/
    // DECENTRALIZED_MINING_STRATEGY.md) — there is no fallback payout
    // wallet and no unverified mining.
    println!(
        "coinbase: pool-verified split; mining holds until the quorum is verified"
    );
    let first_pool_api = nodes.first().map(|n| n.api);
    let _pool = pool_server::start_pool_server(
            None,
            first_pool_api,
            &paths::ipfs_home(),
            paths::debug_quorum(),
        )
        .expect("gnostr-pool-server failed to start");
    pool_server::start_mining_status(paths::ipfs_home());
    pool_server::peer_tp_bitcoind(btc_node.p2p_port);

    if miner_nodes.is_empty() {
        eprintln!(
            "no miner node (IPFS disabled); pool is running, Ctrl-C to stop."
        );
        loop {
            std::thread::sleep(Duration::from_secs(3600));
        }
    }
    // One CPU miner per miner node, each with its own nonce partition
    // (nonce-partition rule): without --mixed, position j hashes
    // start = nonce_start + j with stride N over the full (or --gaps) space;
    // with --mixed, even positions run the full range as a class (stride =
    // class size) and odd positions run the gap ranges with theirs.
    let n = miner_nodes.len() as u32;
    let base = args.nonce_start.unwrap_or(0);
    println!("Pool is live. Starting {n} miner(s) (Ctrl-C to stop)...");
    let mut j: u32 = 0;
    for miner in &miner_nodes {
        let (start, stride, gaps) = if args.mixed {
            if j % 2 == 0 {
                (base + j / 2, (n + 1) / 2, None)
            } else {
                (base + j / 2, n / 2, gaps_toml.as_deref())
            }
        } else {
            (base + j, n, gaps_toml.as_deref())
        };
        j += 1;
        let name = miner.name.clone();
        let api = miner.api;
        let gaps_owned = gaps.map(String::from);
        let delay = delay_ms.clone();
        let cpu_percent = args.cpu_percent;
        std::thread::spawn(move || {
            cpu_miner::start_cpu_miner(
                &name,
                api,
                start,
                stride,
                gaps_owned.as_deref(),
                cpu_percent,
                delay.as_deref(),
                &paths::ipfs_home(),
            );
        });
    }
    loop {
        std::thread::sleep(Duration::from_secs(3600));
    }
}
