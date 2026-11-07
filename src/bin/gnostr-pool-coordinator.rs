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
use gnostr_pool_ffi as ipfs;
use gnostr_pool_ffi::child_reaper::{kill_all, tracked};
use gnostr_pool_ffi::dashboard;
use gnostr_pool_ffi::ipfs_node::{self, MeshNode, NodeKind};
use gnostr_pool_ffi::chain::{self, btc};
use gnostr_pool_ffi::cpu_miner;
use gnostr_pool_ffi::pool_server;
use gnostr_pool_ffi::sidecars;
use gnostr_pool_ffi::swarm;
use gnostr_pool_ffi::util;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::time::Duration;

// ---------------------------------------------------------------------------
// CLI (this binary's flags are the canonical demo interface)
// ---------------------------------------------------------------------------

#[derive(Parser, Debug)]
#[command(
    name = "gnostr-pool",
    about = "gnostr-pool demo orchestrator",
    version = concat!(env!("CARGO_PKG_VERSION"), " (", env!("BUILD_GIT_HASH"), ")"),
    disable_help_flag = true
)]
struct Args {
    /// Boot a cluster of N pool nodes + 1 miner node.
    ///
    /// Headless; add --dashboard to also serve the dashboard.
    #[arg(
        long,
        help_heading = "Cluster",
        value_parser = clap::value_parser!(u32).range(1..=20)
    )]
    pools: Option<u32>,

    /// Join a running mesh through this peer.
    ///
    /// Accepts a multiaddr or a bare peer ID.
    #[arg(long, help_heading = "Cluster")]
    connect: Option<String>,

    /// Limit the CPU miner to half-open nonce ranges.
    ///
    /// "example" or start-end,start-end,... (start < end <= 2^32-1).
    #[arg(long, help_heading = "Mining")]
    gaps: Option<String>,

    /// Run a mixed miner set (cluster mode, needs --miners >= 2).
    ///
    /// Even positions hash the full 32-bit nonce range, odd positions hash
    /// only the --gaps ranges (defaulting to the 'example' preset).
    #[arg(long, help_heading = "Mining")]
    mixed: bool,

    /// Fixed delay between hash attempts.
    ///
    /// Bare milliseconds, Nms, or (fractional) Ns — e.g. --delay 1s keeps
    /// the chain under the height-4950 subsidy cliff on long runs.
    #[arg(long, help_heading = "Mining")]
    delay: Option<String>,

    /// Declare N cooperating CPU miners in the mesh (nonce stride).
    #[arg(long, help_heading = "Mining", default_value_t = 1)]
    miners: u32,

    /// Override the derived nonce_start partition.
    #[arg(long, help_heading = "Mining")]
    nonce_start: Option<u32>,

    /// (regtest) Self-send 0.001 BTC every SECS seconds.
    ///
    /// Decimals allowed. Currently disabled: needs the regtest signer
    /// (RBITCOIN_PLAN.md Step 4).
    #[arg(long, help_heading = "Chain", default_value_t = 0.0)]
    tx_spam: f64,

    /// CPU usage cap (duty cycle, 1-100) for each CPU miner.
    #[arg(
        long,
        help_heading = "Mining",
        default_value_t = 1,
        value_parser = clap::value_parser!(u64).range(1..=100)
    )]
    cpu_percent: u64,

    /// Also launch a Bitcoin Qt node wired into this regtest network.
    #[arg(long, help_heading = "Chain")]
    gui: bool,

    /// Join the broader IPFS network.
    ///
    /// Default bootstrap peers + public DHT, and every node runs a
    /// discovery sidecar that re-provides the pool's rendezvous CID and
    /// connects out to the other providers.
    #[arg(long, help_heading = "Cluster")]
    public: bool,

    /// (regtest only) Full reset before boot.
    ///
    /// Stop the chain node, pool server, miners and IPFS daemons, then
    /// wipe the regtest chain + wallets, the mesh repos (peer IDs
    /// change!), TP chains and logs.
    #[arg(long, help_heading = "Lifecycle")]
    clean: bool,

    /// Serve the pool dashboard on http://127.0.0.1:8199 (off by default).
    ///
    /// Runs are headless, terminal logging only. GNOSTR_POOL_DASHBOARD=0 forces
    /// it off even with the flag.
    #[arg(long, help_heading = "Cluster")]
    dashboard: bool,

    /// Mesh node only, do not mine.
    #[arg(long, help_heading = "Lifecycle")]
    no_mine: bool,

    /// Debug: assemble the verified mining quorum as fast as possible —
    /// tiny measurement windows (4s), low share target, 2s aggregator.
    /// Measurements are coarser and noisier; for development only.
    #[arg(long, help_heading = "Lifecycle")]
    debug_quorum: bool,

    /// Bitcoin node datadir (created if missing).
    #[arg(long, help_heading = "Chain", default_value = "./data")]
    datadir: PathBuf,

    /// Log verbosity: off, error, warn, info, debug or trace.
    ///
    /// Diagnostics go to stderr; stdout keeps the run summary.
    #[arg(
        long,
        help_heading = "Lifecycle",
        default_value = "info",
        value_parser = parse_log_level
    )]
    logging: log::LevelFilter,

    /// Print short help.
    #[arg(
        short = 'h',
        action = clap::ArgAction::HelpShort,
        help_heading = "Lifecycle"
    )]
    help_short: Option<bool>,

    /// Print verbose help.
    #[arg(
        long = "help",
        action = clap::ArgAction::HelpLong,
        help_heading = "Lifecycle"
    )]
    help_long: Option<bool>,
}

// ---------------------------------------------------------------------------
// Logging: `log` facade with a tiny stderr logger (no env_logger dep).
// ---------------------------------------------------------------------------

fn parse_log_level(s: &str) -> Result<log::LevelFilter, String> {
    s.parse()
        .map_err(|_| format!("invalid --logging level '{s}'"))
}

struct StderrLogger;

impl log::Log for StderrLogger {
    fn enabled(&self, _: &log::Metadata) -> bool {
        true
    }
    fn log(&self, rec: &log::Record) {
        // Stamp every line with the short build hash so a debug capture is
        // self-describing: any log line identifies the commit that built it.
        eprintln!(
            "{:5} {} {}: {}",
            rec.level(),
            env!("BUILD_GIT_HASH"),
            rec.target(),
            rec.args()
        );
    }
    fn flush(&self) {}
}

static LOGGER: StderrLogger = StderrLogger;

fn init_logging(level: log::LevelFilter) {
    let _ = log::set_logger(&LOGGER);
    log::set_max_level(level);
}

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

// The pool's wire identity is generated from the pool-bridge crate's Cargo
// metadata (gnostr-pool/Cargo.toml) by this crate's build.rs: bump the crate
// name or [package.metadata.pool] protocol and every consumer follows. (The
// binary can't depend on the pool-bridge crate itself — that crate depends
// back on this crate's lib, which cargo allows only for dev-dependencies —
// so build.rs re-derives the same env vars from the same metadata file.)
const AGENT_SUFFIX: &str = env!("GNOSTR_POOL_AGENT_SUFFIX");
fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}
/// Bitcoin node datadir, set once from --datadir in main (default ./data).
static DATADIR: OnceLock<PathBuf> = OnceLock::new();

/// Debug knob (see --debug-quorum): tiny measurement windows and a fast
/// aggregator so the verified quorum assembles in seconds. Read by
/// start_hashrate and start_reward_split.
static DEBUG_QUORUM: AtomicBool = AtomicBool::new(false);

fn datadir() -> PathBuf {
    DATADIR
        .get()
        .cloned()
        .unwrap_or_else(|| PathBuf::from("./data"))
}
fn log_path() -> PathBuf {
    root().join("pool_server.log")
}
fn ipfs_home() -> PathBuf {
    // Hidden runtime dir: per-node kubo repos, claims, checkpoints, logs.
    // Kept out of ./ipfs, which is the vendored kubo source tree — --clean
    // may wipe everything under ipfs_home() but must never touch source.
    root().join(".gnostr/pool/.ipfs")
}

// ---------------------------------------------------------------------------
// main
// ---------------------------------------------------------------------------

fn main() {
    let args = Args::parse();
    DEBUG_QUORUM.store(args.debug_quorum, Ordering::Relaxed);
    if args.debug_quorum {
        println!("debug-quorum: tiny windows (4s), share target 16 bits, 2s aggregator");
    }
    init_logging(args.logging);
    log::debug!("build: {BUILD_ID}");
    let _ = DATADIR.set(args.datadir.clone());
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
        chain::clean_regtest_state(&datadir(), &ipfs_home());
    }

    let btc_node = chain::ensure_chain_node(&datadir());
    let _wallet_ok = chain::start_wallet_sidecar(&btc_node.chain);
    chain::start_tx_spam(args.tx_spam, &btc_node.chain);
    if args.gui {
        chain::start_gui();
    }

    let ipfs_pool = std::env::var("IPFS_POOL").as_deref() != Ok("0");
    let _ = std::fs::create_dir_all(ipfs_home());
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
        ipfs_node::reap_orphans(&ipfs_home());
        sidecars::start_ipfs_log_drain(&ipfs_home());
        let Some(node) = ipfs_node::claim_and_start(
                NodeKind::Miner,
                &mut skip,
                &mut locks,
                args.public,
                &ipfs_home(),
            ) else {
            eprintln!("error: no free miner indices");
            std::process::exit(1);
        };
        let _ = std::fs::remove_file(
            ipfs_home().join(format!("{}.nonce", node.name)),
        );
        let _ = std::fs::remove_file(
            ipfs_home().join(format!("{}.shares", node.name)),
        );
        // This node's reward-account wallet for the coinbase split.
        chain::ensure_reward_accounts(&[node.name.clone()], args.gui, &ipfs_home());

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
        sidecars::start_time_sync(&node, &ipfs_home());
        // This miner measures its hash rate for the mesh's pools.
        sidecars::start_hashrate(&node, &ipfs_home(), DEBUG_QUORUM.load(Ordering::Relaxed));
        sidecars::heartbeat(
                node.name.clone(),
                node.handle.clone(),
                node.peer.clone(),
                btc_node.chain.clone(),
                ipfs_home(),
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
            &ipfs_home(),
        );
        return;
    }

    // --- cluster mode -------------------------------------------------------
    let pools = args.pools.unwrap_or(1);
    let mut nodes: Vec<MeshNode> = Vec::new();
    let mut miner_nodes: Vec<MeshNode> = Vec::new();

    if ipfs_pool {
        ipfs_node::reap_orphans(&ipfs_home());
        sidecars::start_ipfs_log_drain(&ipfs_home());
        for _ in 0..pools {
            let Some(node) = ipfs_node::claim_and_start(
                    NodeKind::Pool,
                    &mut skip,
                    &mut locks,
                    args.public,
                    &ipfs_home(),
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
                    &ipfs_home(),
                ) else {
                eprintln!("error: could not start a miner node");
                std::process::exit(1);
            };
            let _ = std::fs::remove_file(
                ipfs_home().join(format!("{}.nonce", node.name)),
            );
            let _ = std::fs::remove_file(
                ipfs_home().join(format!("{}.shares", node.name)),
            );
            miner_nodes.push(node);
        }
        // One reward-account wallet per miner for the coinbase split.
        chain::ensure_reward_accounts(
            &miner_nodes.iter().map(|n| n.name.clone()).collect::<Vec<_>>(),
            args.gui,
            &ipfs_home(),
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
            sidecars::start_time_sync(n, &ipfs_home());
            // Pool-verified hash rate: miners measure in BFT-timed windows;
            // pools verify and attest (docs/DECENTRALIZED_MINING_STRATEGY.md).
            sidecars::start_hashrate(n, &ipfs_home(), DEBUG_QUORUM.load(Ordering::Relaxed));
            sidecars::heartbeat(
                    n.name.clone(),
                    n.handle.clone(),
                    n.peer.clone(),
                    btc_node.chain.clone(),
                    ipfs_home(),
                );
            if args.public {
                sidecars::start_discovery_sidecar(n.api, n.handle.clone());
            }
        }
        // Consensus-driven coinbase split: every pool's verified scores
        // become the miner weights in the pool server's coinbase.
        chain::start_reward_split(
            nodes.iter().map(|n| n.name.clone()).collect::<Vec<_>>(),
            ipfs_home(),
            DEBUG_QUORUM.load(Ordering::Relaxed),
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
            &ipfs_home(),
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
            &ipfs_home(),
            DEBUG_QUORUM.load(Ordering::Relaxed),
        )
        .expect("gnostr-pool-server failed to start");
    pool_server::start_mining_status(ipfs_home());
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
                &ipfs_home(),
            );
        });
    }
    loop {
        std::thread::sleep(Duration::from_secs(3600));
    }
}
