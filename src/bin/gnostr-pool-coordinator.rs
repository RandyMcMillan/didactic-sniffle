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
use gnostr_pool_ffi::dashboard;
use gnostr_pool_ffi::ipfs_node::{self, MeshNode, NodeKind};
use gnostr_pool_ffi::chain::{self, btc};
use gnostr_pool_ffi::cpu_miner;
use gnostr_pool_ffi::paths;
use gnostr_pool_ffi::pool_server;
use gnostr_pool_ffi::sidecars;
use gnostr_pool_ffi::swarm;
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

    let ipfs_pool = std::env::var("IPFS_POOL").as_deref() != Ok("0");
    let _ = std::fs::create_dir_all(paths::ipfs_home());
    let mut skip: Vec<String> = Vec::new();
    let mut locks: Vec<String> = Vec::new();
    // Pubsub subscription handles — dropping one unsubscribes, so they are
    // held here for the whole run.
    let mut subs: Vec<ipfs::PubSubSubscription> = Vec::new();

    // --- --connect-only mode ------------------------------------------------
    if args.connect.is_some() && args.pools.is_none() {
        if !ipfs_pool {
            eprintln!("error: IPFS pool nodes disabled (IPFS_POOL=0)");
            std::process::exit(1);
        }
        ipfs_node::reap_orphans(&paths::ipfs_home());
        sidecars::start_ipfs_log_drain(&paths::ipfs_home());
        let Some(node) = ipfs_node::claim_and_start(
                NodeKind::Miner,
                &mut skip,
                &mut locks,
                args.public,
                &paths::ipfs_home(),
            ) else {
            eprintln!("error: no free miner indices");
            std::process::exit(1);
        };
        let _ = std::fs::remove_file(
            paths::ipfs_home().join(format!("{}.nonce", node.name)),
        );
        let _ = std::fs::remove_file(
            paths::ipfs_home().join(format!("{}.shares", node.name)),
        );
        // This node's reward-account wallet for the coinbase split.
        chain::ensure_reward_accounts(&[node.name.clone()], args.gui, &paths::ipfs_home());

        let target =
            match swarm::resolve_target(node.api, args.connect.as_deref().unwrap()) {
                Some(t) => t,
                None => {
                    eprintln!(
                        "error: could not reach peer {}",
                        args.connect.as_deref().unwrap()
                    );
                    std::process::exit(1);
                }
            };
        if swarm::connect_node(node.api, &target) {
            println!("connected via {target}");
        }
        sidecars::subscribe_pool_topics(&node.handle, &mut subs);
        sidecars::start_time_sync(&node, &paths::ipfs_home());
        // This miner measures its hash rate for the mesh's pools.
        sidecars::start_hashrate(&node, &paths::ipfs_home(), paths::debug_quorum());
        sidecars::heartbeat(
                node.name.clone(),
                node.handle.clone(),
                node.peer.clone(),
                btc_node.chain.clone(),
                paths::ipfs_home(),
            );
        if args.public {
            sidecars::start_discovery_sidecar(node.api, node.handle.clone());
        }
        sidecars::start_mempool_feed(node.handle.clone(), btc);
        sidecars::start_template_feed(node.handle.clone(), btc);

        println!("{} up: peer {}", node.name, node.peer);
        println!(
            "  swarm /ip4/127.0.0.1/tcp/{}  api http://127.0.0.1:{}",
            node.swarm, node.api
        );
        println!("  joined mesh via the given peer only; Ctrl-C to stop.");

        if args.no_mine {
            println!("  --no-mine: mesh node only.");
            loop {
                std::thread::sleep(Duration::from_secs(3600));
            }
        }

        // This node's claimed index is its nonce partition (start = index-1,
        // stride = --miners); --nonce-start overrides the start.
        let idx: u32 = node.name["miner-".len()..].parse().unwrap_or(1);
        let nonce_start = args.nonce_start.unwrap_or(idx - 1);
        println!("Pool is live. Starting miner (Ctrl-C to stop)...");
        cpu_miner::start_cpu_miner(
            &node.name,
            node.api,
            nonce_start,
            args.miners,
            gaps_toml.as_deref(),
            args.cpu_percent,
            delay_ms.as_deref(),
            &paths::ipfs_home(),
        );
        return;
    }

    // --- cluster mode -------------------------------------------------------
    let pools = args.pools.unwrap_or(1);
    let mut nodes: Vec<MeshNode> = Vec::new();
    let mut miner_nodes: Vec<MeshNode> = Vec::new();

    if ipfs_pool {
        ipfs_node::reap_orphans(&paths::ipfs_home());
        sidecars::start_ipfs_log_drain(&paths::ipfs_home());
        for _ in 0..pools {
            let Some(node) = ipfs_node::claim_and_start(
                    NodeKind::Pool,
                    &mut skip,
                    &mut locks,
                    args.public,
                    &paths::ipfs_home(),
                ) else {
                eprintln!("error: could not start a pool node");
                std::process::exit(1);
            };
            nodes.push(node);
        }
        // One mesh node per declared miner — --miners N really runs N miners.
        for _ in 0..args.miners {
            let Some(node) = ipfs_node::claim_and_start(
                    NodeKind::Miner,
                    &mut skip,
                    &mut locks,
                    args.public,
                    &paths::ipfs_home(),
                ) else {
                eprintln!("error: could not start a miner node");
                std::process::exit(1);
            };
            let _ = std::fs::remove_file(
                paths::ipfs_home().join(format!("{}.nonce", node.name)),
            );
            let _ = std::fs::remove_file(
                paths::ipfs_home().join(format!("{}.shares", node.name)),
            );
            miner_nodes.push(node);
        }
        // One reward-account wallet per miner for the coinbase split.
        chain::ensure_reward_accounts(
            &miner_nodes.iter().map(|n| n.name.clone()).collect::<Vec<_>>(),
            args.gui,
            &paths::ipfs_home(),
        );

        // Full-mesh connect within the new cluster.
        let all: Vec<&MeshNode> =
            nodes.iter().chain(miner_nodes.iter()).collect();
        for a in &all {
            for b in &all {
                if a.name != b.name {
                    swarm::connect_node(
                        a.api,
                        &format!(
                            "/ip4/127.0.0.1/tcp/{}/p2p/{}",
                            b.swarm, b.peer
                        ),
                    );
                }
            }
        }

        // Branch onto a running mesh through the given peer.
        let mut branch_target = None;
        if let Some(connect) = args.connect.as_deref() {
            match swarm::resolve_target(nodes[0].api, connect) {
                Some(t) => {
                    for n in &all {
                        swarm::connect_node(n.api, &t);
                    }
                    println!("branched onto mesh via {t}");
                    branch_target = Some(t);
                }
                None => {
                    eprintln!("error: could not reach peer {connect}");
                    std::process::exit(1);
                }
            }
        }

        // Join every topic mesh, then time sync, heartbeats + mempool feed.
        for n in &all {
            sidecars::subscribe_pool_topics(&n.handle, &mut subs);
        }
        for n in &all {
            sidecars::start_time_sync(n, &paths::ipfs_home());
            // Pool-verified hash rate: miners measure in BFT-timed windows;
            // pools verify and attest (docs/DECENTRALIZED_MINING_STRATEGY.md).
            sidecars::start_hashrate(n, &paths::ipfs_home(), paths::debug_quorum());
            sidecars::heartbeat(
                    n.name.clone(),
                    n.handle.clone(),
                    n.peer.clone(),
                    btc_node.chain.clone(),
                    paths::ipfs_home(),
                );
            if args.public {
                sidecars::start_discovery_sidecar(n.api, n.handle.clone());
            }
        }
        // Consensus-driven coinbase split: every pool's verified scores
        // become the miner weights in the pool server's coinbase.
        chain::start_reward_split(
            nodes.iter().map(|n| n.name.clone()).collect::<Vec<_>>(),
            paths::ipfs_home(),
            paths::debug_quorum(),
        );
        sidecars::start_mempool_feed(nodes[0].handle.clone(), btc);
        sidecars::start_template_feed(nodes[0].handle.clone(), btc);

        println!("IPFS pool cluster up ({} nodes):", all.len());
        for n in &all {
            println!(
                "  {}: peer {} api http://127.0.0.1:{}",
                n.name, n.peer, n.api
            );
        }

        dashboard::start(
            &all.into_iter().cloned().collect::<Vec<_>>(),
            branch_target.as_deref(),
            args.dashboard,
            &paths::ipfs_home(),
            DASHBOARD_PORT,
        );
    }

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
