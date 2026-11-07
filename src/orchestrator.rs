//! Demo orchestration: the coordinator's per-mode boot sequences.
//!
//! Extracted from `gnostr-pool-coordinator`. `connect_only` boots a single
//! miner node that joins a running mesh through the given peer; `cluster`
//! (added in the next move) boots the full pool + miner mesh. The bin stays
//! the composition root: it parses Args, sets up global state, and dispatches
//! here.

use crate::chain::{self, btc, BtcNode};
use crate::cli::Args;
use crate::cpu_miner;
use crate::dashboard;
use crate::ipfs_node::{self, MeshNode, NodeKind};
use crate::paths;
use crate::sidecars;
use crate::swarm;
use crate::PubSubSubscription;

/// Boot one miner node and join a running mesh through the given peer.
///
/// Mirrors the cluster mode's per-node wiring (topics, time sync, hashrate
/// measurement, heartbeat, mempool/template feeds, optional discovery
/// sidecar) so a joined miner is indistinguishable from a cluster-born one.
pub fn connect_only(
    args: &Args,
    btc_node: &BtcNode,
    gaps_toml: Option<&str>,
    delay_ms: Option<&str>,
    subs: &mut Vec<PubSubSubscription>,
) {
    if std::env::var("IPFS_POOL").as_deref() == Ok("0") {
        eprintln!("error: IPFS pool nodes disabled (IPFS_POOL=0)");
        std::process::exit(1);
    }
    ipfs_node::reap_orphans(&paths::ipfs_home());
    sidecars::start_ipfs_log_drain(&paths::ipfs_home());
    let mut skip: Vec<String> = Vec::new();
    let mut locks: Vec<String> = Vec::new();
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
    sidecars::subscribe_pool_topics(&node.handle, subs);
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
            std::thread::sleep(std::time::Duration::from_secs(3600));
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
        gaps_toml,
        args.cpu_percent,
        delay_ms,
        &paths::ipfs_home(),
    );
}

/// Boot the cluster-mode mesh: `pools` pool nodes + one node per declared
/// miner, fully meshed, branched onto an existing mesh when --connect is
/// given, with topics / time sync / hashrate / heartbeats / feeds wired and
/// the consensus reward split running. Launches the dashboard when enabled.
///
/// Returns the pool and miner node lists (both empty when IPFS_POOL=0
/// disables the mesh). The mining stack (pool server + CPU miners) is
/// started by the caller after this returns.
pub fn cluster_mesh(
    args: &Args,
    btc_node: &BtcNode,
    pools: u32,
    dashboard_port: u16,
    subs: &mut Vec<PubSubSubscription>,
) -> (Vec<MeshNode>, Vec<MeshNode>) {
    let mut nodes: Vec<MeshNode> = Vec::new();
    let mut miner_nodes: Vec<MeshNode> = Vec::new();
    if std::env::var("IPFS_POOL").as_deref() == Ok("0") {
        return (nodes, miner_nodes);
    }
    let mut skip: Vec<String> = Vec::new();
    let mut locks: Vec<String> = Vec::new();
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
        sidecars::subscribe_pool_topics(&n.handle, subs);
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
        dashboard_port,
    );

    (nodes, miner_nodes)
}
