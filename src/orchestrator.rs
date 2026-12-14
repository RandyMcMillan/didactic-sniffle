//! Demo orchestration: the orchestrator's per-mode boot sequences plus the
//! composition root.
//!
//! Extracted from `gnostr-pool-orchestrator`. `run()` is the whole demo: it
//! parses Args, sets globals, installs the child reaper, boots the chain,
//! then dispatches — `connect_only` boots a single miner node that joins a
//! running mesh through the given peer, and `cluster_mesh` + the mining
//! stack boot the full pool + miner mesh. The binary itself is a one-line
//! call into [`run`].

use crate::chain::{self, btc, BtcNode};
use crate::child_reaper;
use crate::cli;
use crate::cli::Args;
use crate::cpu_miner;
use crate::dashboard;
use crate::ipfs_node::{self, MeshNode, NodeKind};
use crate::node_ops::MeshSubscription;
use crate::paths;
use crate::pool_server;
use crate::sidecars;
use crate::swarm;
use crate::util;
use clap::Parser;
use std::process::Command;
use std::sync::Arc;

/// Bind a miner's payout pubkey into its heartbeat spec and start the
/// signed `payout-register` publisher so pools can pay this miner even
/// when it has no local Core `bitcoind`.
fn wire_miner_payout(
    spec: &mut crate::heartbeat::HeartbeatSpec,
    node: &MeshNode,
    net: crate::chain::ChainNet,
    topics: &crate::topics::MeshTopics,
) {
    let home = paths::ipfs_home();
    let Some(key) =
        crate::payout_reg::load_or_create_payout_key(&home, &node.name)
    else {
        return;
    };
    spec.payout_pubkey = Some(crate::payout_reg::public_key_hex(&key));
    let local_addr = std::fs::read_to_string(home.join("reward-accounts.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|v| {
            v.get(&spec.ident)
                .and_then(|a| a.as_str())
                .map(String::from)
        });
    let addr = local_addr.or_else(|| {
        crate::payout_reg::derive_peer_reward_address(&node.peer, net)
    });
    if let Some(address) = addr {
        crate::payout_reg::start_miner_payout_publisher(
            node.api,
            spec.clone(),
            address,
            key,
            topics,
        );
    }
}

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
    subs: &mut Vec<Box<dyn MeshSubscription>>,
    topics: &crate::topics::MeshTopics,
    mp_cache: &crate::coinjoin_api::FeedCache,
    cluster_id: &str,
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
        args.net().as_str(),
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
    // --join: no dial target — mDNS merges the meshes (every pool
    // node enables Discovery.MDNS); --connect stays the explicit/WAN
    // path.
    let target = match args.connect.as_deref() {
        Some(addr) => match swarm::resolve_target(node.api, addr) {
            Some(t) => Some(t),
            None => {
                eprintln!("error: could not reach peer {addr}");
                std::process::exit(1);
            }
        },
        None => None,
    };
    // Mesh identity: the miner's OWN peer fingerprint — collision-free
    // across machines (the claim index is machine-local, so the old
    // home-pool fingerprint let two machines mint the same ident; see
    // cluster_mesh). The repo persists the key, so the ident is stable
    // across restarts of this node.
    let ident = util::node_ident(&node.name, &node.peer);
    // This node's reward-account wallet for the coinbase split, named by
    // its mesh identity.
    chain::ensure_reward_accounts(
        &[ident.clone()],
        args.gui,
        &paths::ipfs_home(),
        args.net(),
    );
    match &target {
        Some(t) => {
            if swarm::connect_node(node.api, t) {
                println!("connected via {t}");
            }
        }
        None => {
            println!("join: no dial target — discovering the mesh over mDNS")
        }
    }
    sidecars::subscribe_pool_topics(node.handle.as_ref(), subs, topics);
    // Connect-only joins an existing mesh of unknown size: keep the
    // conservative default budget (f=1).
    sidecars::start_time_sync(&node, &paths::ipfs_home(), topics, 4);
    // This miner measures its hash rate for the mesh's pools.
    sidecars::start_hashrate(
        &node,
        &ident,
        &paths::ipfs_home(),
        paths::debug_quorum(),
        topics,
        btc_node.chain.as_str(),
        &args.enforce_anchor,
    );
    let mut hb_spec = crate::heartbeat::HeartbeatSpec {
        name: node.name.clone(),
        ident: ident.clone(),
        peer: node.peer.clone(),
        role: "miner".into(),
        cluster: cluster_id.to_string(),
        chain: btc_node.chain.clone(),
        scope: args.net().mesh_scope(&args.signetchallenge),
        proto_id: topics.proto_id.clone(),
        private: topics.key.is_some(),
        enforce_anchor: args.enforce_anchor.clone(),
        swarm_port: Some(node.swarm),
        sv2_port: None,
        payout_pubkey: None,
    };
    wire_miner_payout(&mut hb_spec, &node, args.net(), topics);
    sidecars::heartbeat(
        hb_spec,
        node.handle.clone(),
        paths::ipfs_home(),
        topics,
    );
    if args.public {
        sidecars::start_discovery_sidecar(
            node.api,
            node.handle.clone(),
            topics,
        );
    }
    sidecars::start_mempool_feed(
        node.handle.clone(),
        btc,
        topics,
        btc_node.chain.as_str(),
        mp_cache,
    );
    sidecars::start_template_feed(
        node.handle.clone(),
        btc,
        topics,
        btc_node.chain.as_str(),
    );
    sidecars::start_tx_bridge(node.api, topics);

    println!("{ident} up: peer {}", node.peer);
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
    // stride = --nonce-stride or --miners); --nonce-start overrides start.
    let idx: u32 = node.name["miner-".len()..].parse().unwrap_or(1);
    let nonce_start = args.nonce_start.unwrap_or(idx - 1);
    let nonce_stride = args.nonce_stride.unwrap_or(args.miners);
    println!("Pool is live. Starting miner (Ctrl-C to stop)...");
    cpu_miner::start_cpu_miner(
        &node.name,
        node.api,
        nonce_start,
        nonce_stride,
        gaps_toml,
        args.cpu_percent,
        delay_ms,
        &topics.shares,
        &paths::ipfs_home(),
        args.pool_endpoint.as_deref(),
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
    subs: &mut Vec<Box<dyn MeshSubscription>>,
    topics: &crate::topics::MeshTopics,
    mp_cache: &crate::coinjoin_api::FeedCache,
    cluster_id: &str,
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
            args.net().as_str(),
        ) else {
            eprintln!("error: could not start a pool node");
            std::process::exit(1);
        };
        nodes.push(node);
    }
    // One mesh node per declared miner — --miners N really runs N miners;
    // --no-mine runs a pool/verifier-only cluster (remote miners join).
    let local_miners = if args.no_mine { 0 } else { args.miners };
    for _ in 0..local_miners {
        let Some(node) = ipfs_node::claim_and_start(
            NodeKind::Miner,
            &mut skip,
            &mut locks,
            args.public,
            &paths::ipfs_home(),
            args.net().as_str(),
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
    // Mesh identities: every node — pool or miner — is identified by its
    // OWN peer fingerprint. The old scheme identified a miner by the pool
    // it mines for, but the claim index is machine-local, so two machines
    // joining one mesh both minted miner-1@<same-pool-fp> and their
    // hashrate accounting merged (observed live 2026-12-04). Own-peer
    // idents are collision-free by construction and restart-stable (the
    // repo persists the key); pool membership stays visible via the
    // heartbeats' peer/addr fields.
    let pool_idents: Vec<String> = nodes
        .iter()
        .map(|n| util::node_ident(&n.name, &n.peer))
        .collect();
    let ident_of =
        |n: &MeshNode| -> String { util::node_ident(&n.name, &n.peer) };
    // One reward-account wallet per miner for the coinbase split, named by
    // mesh identity (miner-N@<own fp>) — unique per physical miner.
    chain::ensure_reward_accounts(
        &miner_nodes.iter().map(|n| ident_of(n)).collect::<Vec<_>>(),
        args.gui,
        &paths::ipfs_home(),
        args.net(),
    );

    // Full-mesh connect within the new cluster.
    let all: Vec<&MeshNode> = nodes.iter().chain(miner_nodes.iter()).collect();
    for a in &all {
        for b in &all {
            if a.name != b.name {
                swarm::connect_node(
                    a.api,
                    &format!("/ip4/127.0.0.1/tcp/{}/p2p/{}", b.swarm, b.peer),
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
        sidecars::subscribe_pool_topics(n.handle.as_ref(), subs, topics);
    }
    for n in &all {
        sidecars::start_time_sync(n, &paths::ipfs_home(), topics, all.len());
        // Pool-verified hash rate: miners measure in BFT-timed windows;
        // pools verify and attest (docs/DECENTRALIZED_MINING_STRATEGY.md).
        let ident = ident_of(n);
        sidecars::start_hashrate(
            n,
            &ident,
            &paths::ipfs_home(),
            paths::debug_quorum(),
            topics,
            btc_node.chain.as_str(),
            &args.enforce_anchor,
        );
        let is_pool = n.name.starts_with("pool-");
        let mut hb_spec = crate::heartbeat::HeartbeatSpec {
            name: n.name.clone(),
            ident,
            peer: n.peer.clone(),
            role: if is_pool { "pool" } else { "miner" }.into(),
            cluster: cluster_id.to_string(),
            chain: btc_node.chain.clone(),
            scope: args.net().mesh_scope(&args.signetchallenge),
            proto_id: topics.proto_id.clone(),
            private: topics.key.is_some(),
            enforce_anchor: args.enforce_anchor.clone(),
            swarm_port: Some(n.swarm),
            sv2_port: is_pool.then_some(pool_server::SV2_LISTEN_PORT),
            payout_pubkey: None,
        };
        if is_pool {
            if n.name == "pool-1" {
                crate::payout_reg::start_pool_payout_registry(
                    n.api,
                    paths::ipfs_home(),
                    args.net(),
                    topics,
                );
            }
        } else {
            wire_miner_payout(&mut hb_spec, n, args.net(), topics);
        }
        sidecars::heartbeat(
            hb_spec,
            n.handle.clone(),
            paths::ipfs_home(),
            topics,
        );
        if args.public {
            sidecars::start_discovery_sidecar(n.api, n.handle.clone(), topics);
        }
    }
    // Consensus-driven coinbase split: every pool's verified scores
    // become the miner weights in the pool server's coinbase.
    chain::start_reward_split(
        pool_idents.clone(),
        paths::ipfs_home(),
        paths::debug_quorum(),
        args.net(),
        &args.signetchallenge,
    );
    sidecars::start_mempool_feed(
        nodes[0].handle.clone(),
        btc,
        topics,
        btc_node.chain.as_str(),
        mp_cache,
    );
    sidecars::start_template_feed(
        nodes[0].handle.clone(),
        btc,
        topics,
        btc_node.chain.as_str(),
    );
    sidecars::start_tx_bridge(nodes[0].api, topics);

    println!("IPFS pool cluster up ({} nodes):", all.len());
    for n in &all {
        println!(
            "  {}: peer {} api http://127.0.0.1:{}",
            ident_of(n),
            n.peer,
            n.api
        );
    }

    dashboard::start(
        &all.into_iter().cloned().collect::<Vec<_>>(),
        branch_target.as_deref(),
        args.dashboard,
        &paths::ipfs_home(),
        dashboard_port,
        topics,
        &args.net().mesh_scope(&args.signetchallenge),
        args.net().as_str(),
        cluster_id,
        &args.enforce_anchor,
    );

    (nodes, miner_nodes)
}

/// Start the mining stack after the mesh is up: the SV2 pool server (which
/// holds all work back until the quorum is verified), the user-facing
/// mining-status heartbeat, Template Provider peering, then one CPU miner
/// per miner node with its nonce partition.
///
/// The coinbase is the pool-verified split — there is no fallback payout
/// wallet and no unverified mining (docs/DECENTRALIZED_MINING_STRATEGY.md).
///
/// Returns immediately when `miner_nodes` is empty (IPFS disabled): the
/// pool keeps running and the caller parks. Otherwise the spawned miner
/// threads own the rest of the run and this returns once they are started.
pub fn start_mining_stack(
    args: &Args,
    btc_node: &BtcNode,
    nodes: &[MeshNode],
    miner_nodes: &[MeshNode],
    gaps_toml: Option<&str>,
    delay_ms: Option<&str>,
    topics: &crate::topics::MeshTopics,
) {
    println!(
        "coinbase: pool-verified split; mining holds until the quorum is verified"
    );
    let first_pool_api = nodes.first().map(|n| n.api);
    // Pool-server SUPERVISOR: the stratum listener dies silently inside
    // the vendored crates (upstream issue — the accept loop is not in
    // this tree), and the process can also survive with its sv2 port
    // dark. One loop owns the whole lifecycle: spawn, probe the port,
    // notice death, RESPAWN — mining resumes within a minute instead of
    // parking until an operator restart. Every transition is loud.
    {
        let shares_topic = topics.shares.clone();
        let ipfs_home = paths::ipfs_home();
        let debug_quorum = paths::debug_quorum();
        std::thread::spawn(move || loop {
            let mut pool = match pool_server::start_pool_server(
                None,
                first_pool_api,
                &shares_topic,
                &ipfs_home,
                debug_quorum,
            ) {
                Ok(c) => c,
                Err(e) => {
                    eprintln!(
                        "pool server spawn failed ({e}); retrying in 30s"
                    );
                    std::thread::sleep(std::time::Duration::from_secs(30));
                    continue;
                }
            };
            let pid = pool.id();
            let mut dark = 0u8;
            loop {
                std::thread::sleep(std::time::Duration::from_secs(30));
                if crate::util::port_in_use(pool_server::SV2_LISTEN_PORT) {
                    dark = 0;
                } else {
                    dark += 1;
                    if dark >= 2 {
                        eprintln!(
                            "pool server sv2 listener on {} lost (process \
                             alive) — SIGTERM and respawn",
                            pool_server::SV2_LISTEN_PORT,
                        );
                        unsafe {
                            libc::kill(pid as i32, libc::SIGTERM);
                        }
                        break;
                    }
                }
                if let Ok(Some(status)) = pool.try_wait() {
                    eprintln!(
                        "gnostr-pool-server exited ({status:?}) — \
                         respawning in 5s; see pool_server.log"
                    );
                    break;
                }
            }
            let _ = pool.wait();
            std::thread::sleep(std::time::Duration::from_secs(5));
        });
    }
    pool_server::start_mining_status(paths::ipfs_home());
    // The audit trail (jobs pipeline, P4): each new verified split
    // becomes signed legs + an OP_RETURN anchor, gossiped on the
    // control topic and appended to payout-audit.jsonl — both
    // orchestrators compute identical artifacts for the same window.
    if let Some(api) = first_pool_api {
        crate::jobs::wiring::start(crate::jobs::wiring::TrailConfig {
            home: paths::ipfs_home(),
            api,
            control_topic: topics.control.clone(),
            chain: btc_node.chain.clone(),
        });
    }

    if miner_nodes.is_empty() {
        if args.no_mine {
            println!(
                "--no-mine: pool + verifier running with no local CPU \
                 miners (remote miners join via --connect / --join); \
                 Ctrl-C to stop."
            );
        } else {
            eprintln!(
                "no miner node (IPFS disabled); pool is running, Ctrl-C to stop."
            );
        }
        return;
    }
    // One CPU miner per miner node, each with its own nonce partition
    // (nonce-partition rule): without --mixed, position j hashes
    // start = nonce_start + j with stride N (or --nonce-stride when set
    // to coordinate with remote machines) over the full (or --gaps)
    // space; with --mixed, even positions run the full range as a class
    // (stride = class size) and odd positions run the gap ranges with
    // theirs.
    let n = miner_nodes.len() as u32;
    let base = args.nonce_start.unwrap_or(0);
    let local_stride = args.nonce_stride.unwrap_or(n);
    println!("Pool is live. Starting {n} miner(s) (Ctrl-C to stop)...");
    let mut j: u32 = 0;
    for miner in miner_nodes {
        let (start, stride, gaps) = if args.mixed {
            if j % 2 == 0 {
                (base + j / 2, (n + 1) / 2, None)
            } else {
                (base + j / 2, n / 2, gaps_toml)
            }
        } else {
            (base + j, local_stride, gaps_toml)
        };
        j += 1;
        let name = miner.name.clone();
        let api = miner.api;
        let gaps_owned = gaps.map(String::from);
        let delay = delay_ms.map(String::from);
        let cpu_percent = args.cpu_percent;
        let shares_topic = topics.shares.clone();
        let pool_endpoint = args.pool_endpoint.clone();
        std::thread::spawn(move || {
            cpu_miner::start_cpu_miner(
                &name,
                api,
                start,
                stride,
                gaps_owned.as_deref(),
                cpu_percent,
                delay.as_deref(),
                &shares_topic,
                &paths::ipfs_home(),
                pool_endpoint.as_deref(),
            );
        });
    }
}

// ---------------------------------------------------------------------------
// Composition root
// ---------------------------------------------------------------------------

/// Build identity, stamped by build.rs: `name version (short-hash)`. The hash
/// is "unknown" outside a git checkout. Reported in debug logging so test and
/// debug captures are attributable to the exact commit that produced them.
pub const BUILD_ID: &str = concat!(
    env!("CARGO_PKG_NAME"),
    " ",
    env!("CARGO_PKG_VERSION"),
    " (",
    env!("BUILD_GIT_HASH"),
    ")"
);

/// The pool dashboard's loopback port.
pub const DASHBOARD_PORT: u16 = 8199;

/// The --open flag: poll the dashboard URL until it answers, then
/// launch the platform browser opener detached (macOS `open`, else
/// `xdg-open`). The dashboard prints its own "Pool dashboard:" line
/// when it truly serves; this waits for the same condition so the
/// browser never lands on a connection-refused page. Failures are
/// debug-logged, never fatal to the boot.
fn open_browser_when_serving(port: u16, extra: Option<String>) {
    std::thread::spawn(move || {
        let url = format!("http://127.0.0.1:{port}/dashboard/");
        for _ in 0..60 {
            if crate::util::run(
                "curl",
                &["-sf", "-m", "2", "-o", "/dev/null", &url],
            )
            .is_some()
            {
                let opener = if cfg!(target_os = "macos") {
                    "open"
                } else {
                    "xdg-open"
                };
                match std::process::Command::new(opener).arg(&url).spawn() {
                    Ok(_) => log::info!("opened {url} in the browser"),
                    Err(e) => {
                        log::debug!("browser open failed ({opener}): {e}")
                    }
                }
                // A chain-specific second page rides along (testnet5:
                // the public miner-stats lookup for the pool's payout
                // address — designer ask 2026-12-11).
                if let Some(extra) = extra {
                    match std::process::Command::new(opener).arg(&extra).spawn()
                    {
                        Ok(_) => log::info!("opened {extra} in the browser"),
                        Err(e) => {
                            log::debug!("browser open failed ({opener}): {e}")
                        }
                    }
                }
                return;
            }
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
        log::debug!("dashboard never served; --open gave up on {url}");
    });
}

/// The demo run, end to end: parse args, set globals, install the reaper,
/// boot the chain, then dispatch — connect-only mode, or cluster mode
/// (mesh + mining stack). Parks forever; Ctrl-C reaps all children.
pub fn run() {
    let args = Args::parse();
    paths::set_debug_quorum(args.debug_quorum);
    if args.debug_quorum {
        println!("debug-quorum: tiny windows (4s), share target {} bits, 2s aggregator",
            std::env::var("GNOSTR_SHARE_BITS").unwrap_or_else(|_| "8".into()));
    }
    cli::init_logging(args.logging);
    log::debug!("build: {BUILD_ID}");
    // Per-network default datadir: ./data/<chain> (./data/regtest,
    // ./data/testnet5, …) so networks never share a store or fight over
    // the RPC port's chain identity. Custom signet namespaces a level
    // deeper, by challenge fingerprint — the same per-challenge isolation
    // Bitcoin Core uses, so two custom signets never share a store.
    // --datadir overrides.
    let datadir = if args.datadir == std::path::PathBuf::from("./data") {
        std::path::PathBuf::from(format!(
            "./data/{}",
            chain::chain_subdir(args.net(), &args.signetchallenge)
        ))
    } else {
        args.datadir.clone()
    };
    paths::set_datadir(datadir);
    if let Err(e) = std::fs::create_dir_all(&args.datadir) {
        eprintln!(
            "error: could not create datadir {}: {e}",
            args.datadir.display()
        );
        std::process::exit(1);
    }
    let (gaps_toml, delay_ms) = cli::validate_and_derive(&args);

    // Kill everything we spawned on Ctrl-C / SIGTERM.
    ctrlc::set_handler(move || {
        let pids = child_reaper::tracked();
        child_reaper::kill_all(&pids);
        // The pool server spawns its own Template Provider bitcoind
        // (pleblottery/template-provider/.bitcoin-<port>) as a grandchild;
        // it is not in the tracked set and survives kill_all without this.
        let _ = Command::new("pkill")
            .args(["-f", "template-provider/.bitcoin-"])
            .status();
        std::process::exit(130);
    })
    .expect("failed to install signal handler");

    if args.clean {
        // Every TEST network cleans (designer standing order: the keys
        // are deterministic — wallets re-derive, chains re-mint/re-sync;
        // NEVER mainnet, which clean_chain_state's guard must refuse the
        // day ChainNet grows a variant for it). The function carries the
        // remaining safety itself: a live FOREIGN chain's node is never
        // stopped or wiped, and custom signets wipe only their own
        // fingerprint namespace.
        chain::clean_chain_state(
            args.net(),
            &args.signetchallenge,
            &paths::datadir(),
            &paths::ipfs_home(),
        );
    }

    let net = args.net();
    // Chain-scoped topics: a regtest mesh and a testnet5 mesh on one LAN
    // join disjoint topic sets, so no data ever crosses chains. A custom
    // signet additionally scopes by its challenge fingerprint
    // (docs/SIGNET_MODES.md): global and custom signet demos never share
    // a mesh.
    let mesh_scope = net.mesh_scope(&args.signetchallenge);
    // Every log line names its network from here on (the mesh scope IS
    // the label: signet-<fp8> for a custom signet).
    paths::set_network_label(mesh_scope.clone());
    let topics = crate::topics::MeshTopics::derive(
        args.protocol.as_deref(),
        &mesh_scope,
    );
    let default_proto =
        crate::topics::MeshTopics::derive(None, &mesh_scope).proto_id;
    println!("mesh protocol: default {default_proto} (public)");
    if let Some(p) = args.protocol.as_deref() {
        println!(
            "mesh protocol: private {} (--protocol '{}', derived key {})",
            topics.proto_id,
            p,
            topics.key.as_deref().unwrap_or(""),
        );
    }
    let private_pool = args.protocol.is_some();
    if private_pool {
        println!(
            "private protocol pool: rbitcoin takes transactions ONLY from the protocol channel (p2p tx relay refused)"
        );
    }
    let cluster_id = crate::heartbeat::cluster_id(
        &paths::ipfs_home(),
        args.cluster_label.as_deref(),
    );
    if args.dashboard {
        // The dashboard gets its OWN kubo node and serves the static UI
        // immediately — something to look at while the chain node,
        // wallet sidecar, and mesh boot below. It prints the URL itself
        // once its node answers (only when it truly serves). The full
        // dashboard::start after the mesh spin-up finds it already
        // running and attaches the new cluster to the mesh graph (its
        // existing-owner path).
        dashboard::start(
            &[],
            None,
            true,
            &paths::ipfs_home(),
            DASHBOARD_PORT,
            &topics,
            // The mesh SCOPE, not the bare chain name: a custom signet's
            // dashboard must join the fingerprinted topics
            // (signet-<fp8>) the pool actually gossips on — with
            // net.as_str() it subscribed to plain `signet` and rendered
            // an empty mesh (the "--dashboard is broken" report; Global
            // and regtest were unaffected because their scope IS the
            // bare name).
            &args.net().mesh_scope(&args.signetchallenge),
            args.net().as_str(),
            &cluster_id,
            &args.enforce_anchor,
        );
    }
    if args.open {
        if args.dashboard {
            // On testnet5 also open the public miner-stats page for the
            // pool's payout address (testnet5.com/miner lookup).
            let extra =
                (args.net() == crate::chain::ChainNet::Testnet5).then(|| {
                    format!(
                        "https://testnet5.com/miner/?address={}",
                        crate::chain::TESTNET5_PAYOUT_ADDR
                    )
                });
            open_browser_when_serving(DASHBOARD_PORT, extra);
        } else {
            log::warn!("--open needs --dashboard; ignoring");
        }
    }
    let btc_node = chain::ensure_chain_node(
        &paths::datadir(),
        net,
        private_pool,
        args.signet_block_time,
        &args.signetchallenge,
        args.mempool_size_mb,
        args.conf.as_deref(),
    );
    // Bootstrap BEFORE the pool server starts: rbitcoin's TP serves no
    // templates until a fresh tip connects (its IBD/mempool gates), so a
    // fresh minable chain gets one kick block — every block after this
    // one is the pool's (no-op on networks rbitcoin cannot mint).
    // Cluster mode ONLY: a --connect/--join miner runs no pool server,
    // and minting a kick block on a shared custom signet forks the chain.
    if !args.is_connect_only() {
        chain::kick_bootstrap_block(net, &args.signetchallenge);
    }
    // Chain-node supervisor: rbitcoin 0.9.99 SHUTS ITSELF DOWN by
    // design when IBD ends incomplete ("catch-up not complete — skip
    // tip mode; restart to resume IBD" — hit live when a fresh
    // --clean chain met an older, longer Core-node chain over p2p and
    // most-work rewound tip 1 -> 0). Nothing restarted it: the minter
    // failed forever with an empty tip while the quorum kept running.
    // Relaunch on death (two consecutive misses — a busy node's RPC
    // hiccup must not spawn a lock-fighting twin); the node resumes
    // IBD from disk. ensure_chain_node is a no-op while RPC answers.
    {
        let dd = paths::datadir();
        let ch = args.signetchallenge.clone();
        let sbt = args.signet_block_time;
        let mb = args.mempool_size_mb;
        let conf = args.conf.clone();
        std::thread::spawn(move || {
            let mut misses = 0u8;
            loop {
                std::thread::sleep(std::time::Duration::from_secs(10));
                if chain::btc(&["getblockchaininfo"]).is_some() {
                    misses = 0;
                    continue;
                }
                misses += 1;
                if misses < 2 {
                    continue;
                }
                misses = 0;
                log::warn!(
                    "chain node not answering — relaunching (resumes \
                     IBD from disk)"
                );
                let _ = chain::ensure_chain_node(
                    &dd,
                    net,
                    private_pool,
                    sbt,
                    &ch,
                    mb,
                    conf.as_deref(),
                );
            }
        });
    }
    let _wallet_ok = chain::start_wallet_sidecar(
        net,
        &args.signetchallenge,
        args.mempool_size_mb,
    );
    // The tx demos flood only disposable local chains: regtest, or a
    // CUSTOM signet (a --signetchallenge that is not Core's default).
    // The official signet is never spammed.
    let custom_signet = net.is_custom_signet(&args.signetchallenge);
    if net.bootstrap() || custom_signet {
        chain::start_tx_spam(args.tx_spam, &btc_node.chain);
        chain::start_tx_notes(args.tx_notes, &btc_node.chain);
        if args.coinjoin_spam {
            chain::start_coinjoin_spam(&btc_node.chain);
        }
    } else if args.tx_spam > 0.0 || args.tx_notes > 0.0 || args.coinjoin_spam {
        eprintln!(
            "note: --tx-spam/--tx-notes/--coinjoin-spam run on regtest \
             and the private (--signetchallenge) signet only; ignored \
             on {}",
            net.as_str()
        );
    }
    if net == chain::ChainNet::Signet {
        if net.is_global_signet(&args.signetchallenge) {
            // Global signet: the pool holds no official-signet signer
            // keys, so it can never mint — block production stays with
            // the public signers and the chain arrives over the
            // reverse bridge (docs/SIGNET_MODES.md). Do not drive the
            // minter into producing blocks that cannot validate.
            if args.signet_block_time > 0 {
                eprintln!(
                    "note: --signet-block-time is ignored on the GLOBAL \
                     signet — the pool holds no official-signet signer \
                     keys, so it cannot mint; the chain syncs from the \
                     public signers. Use --signetchallenge 51 (OP_TRUE) \
                     for the private mintable signet."
                );
            }
        } else {
            if args.signet_block_time > 0
                && args.signetchallenge != chain::SIGNET_CHALLENGE_OP_TRUE
            {
                eprintln!(
                    "note: --signet-block-time mints blocks the pool \
                     signs itself; a challenge the pool holds no keys \
                     for (anything but OP_TRUE) makes minted blocks \
                     FAIL validation. Use --signetchallenge 51 \
                     (OP_TRUE) for the private mintable signet."
                );
            }
            chain::start_signet_minter(args.signet_block_time, net);
        }
    }
    if args.gui {
        chain::start_gui(net, &args.signetchallenge, args.mempool_size_mb);
    }

    let _ = std::fs::create_dir_all(paths::ipfs_home());
    // Pubsub subscription handles — dropping one unsubscribes, so they are
    // held here for the whole run.
    let mut subs: Vec<Box<dyn MeshSubscription>> = Vec::new();

    // The CoinJoin API's mempool cache, fed by the mempool feed wherever
    // it starts (cluster or connect-only mode).
    let mp_cache = crate::coinjoin_api::new_cache();

    // --- connect-only / --join mode ------------------------------------------
    if args.is_connect_only() {
        connect_only(
            &args,
            &btc_node,
            gaps_toml.as_deref(),
            delay_ms.as_deref(),
            &mut subs,
            &topics,
            &mp_cache,
            &cluster_id,
        );
        return;
    }

    // --- cluster mode -------------------------------------------------------
    let pools = args.pools.unwrap_or(1);
    let (nodes, miner_nodes) = cluster_mesh(
        &args,
        &btc_node,
        pools,
        DASHBOARD_PORT,
        &mut subs,
        &topics,
        &mp_cache,
        &cluster_id,
    );

    // The public/private CoinJoin API (docs/COINJOIN_API.md): reads the
    // feed cache, submits raw txs through the pool's own path, and
    // serves the audit trail behind the demo token.
    crate::coinjoin_api::start(
        Arc::clone(&mp_cache),
        Arc::new(|hex: &str| {
            let out = crate::jobs::submit::submit_with_retry(
                &[crate::jobs::submit::Endpoint::Rpc {
                    port: crate::chain::RPC_PORT,
                }],
                hex,
                2,
                std::time::Duration::from_secs(3),
            );
            if out.accepted {
                Ok(out.txid.unwrap_or_default())
            } else {
                Err(out.detail)
            }
        }),
        Arc::new(|| {
            let jsonl = paths::ipfs_home().join("payout-audit.jsonl");
            let tail: Vec<serde_json::Value> = std::fs::read_to_string(&jsonl)
                .map(|t| {
                    t.lines()
                        .rev()
                        .take(20)
                        .filter_map(|l| serde_json::from_str(l).ok())
                        .collect()
                })
                .unwrap_or_default();
            serde_json::json!({"trail": tail}).to_string()
        }),
    );

    if std::env::var("IPFS_MESH_ONLY").as_deref() == Ok("1") {
        println!("IPFS_MESH_ONLY=1: mesh running, mining stack not started. Ctrl-C to stop.");
        loop {
            std::thread::sleep(std::time::Duration::from_secs(3600));
        }
    }

    start_mining_stack(
        &args,
        &btc_node,
        &nodes,
        &miner_nodes,
        gaps_toml.as_deref(),
        delay_ms.as_deref(),
        &topics,
    );
    loop {
        std::thread::sleep(std::time::Duration::from_secs(3600));
    }
}
