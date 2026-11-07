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
use gnostr_pool_ffi::child_reaper::{kill_all, pid_alive, track, tracked};
use gnostr_pool_ffi::ipfs_node::{
    self, MeshNode, NodeKind, MINER_MAX_INDEX, MINER_SWARM_BASE,
    POOL_MAX_INDEX, POOL_SWARM_BASE,
};
use gnostr_pool_ffi::chain::{self, btc};
use gnostr_pool_ffi::sidecars;
use gnostr_pool_ffi::{kubo_api, util};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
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
// Swarm connect / peer resolution
// ---------------------------------------------------------------------------

fn connect_node(api: u16, addr: &str) -> bool {
    for _ in 0..3 {
        if kubo_api::post(api, &format!("/swarm/connect?arg={addr}")).is_some() {
            return true;
        }
        std::thread::sleep(Duration::from_secs(2));
    }
    false
}

/// Echo a dialable multiaddr for the peer. Accepts a full multiaddr, one
/// without the leading slash, or a bare peer ID (probes loopback pool/miner
/// swarm ports, which also connects the probing node).
fn resolve_target(api: u16, target: &str) -> Option<String> {
    if target.starts_with('/') {
        return Some(target.to_string());
    }
    if target.contains("/p2p/") {
        return Some(format!("/{target}"));
    }
    eprintln!("resolving peer ID {target} on loopback ports...");
    for p in (POOL_SWARM_BASE + 1)..=(POOL_SWARM_BASE + POOL_MAX_INDEX) {
        let cand = format!("/ip4/127.0.0.1/tcp/{p}/p2p/{target}");
        if kubo_api::post(api, &format!("/swarm/connect?arg={cand}")).is_some() {
            return Some(cand);
        }
    }
    for p in (MINER_SWARM_BASE + 1)..=(MINER_SWARM_BASE + MINER_MAX_INDEX) {
        let cand = format!("/ip4/127.0.0.1/tcp/{p}/p2p/{target}");
        if kubo_api::post(api, &format!("/swarm/connect?arg={cand}")).is_some() {
            return Some(cand);
        }
    }
    None
}

// ---------------------------------------------------------------------------
// pleblottery pool server + TP peering
// ---------------------------------------------------------------------------

/// Launch pool_server (built first, then exec'ed directly so we track the
/// real process), paying rewards to payout_addr when given. Blocks until the
/// pool accepts sv2 connections.
/// User-facing heartbeat: the run goes quiet after the boot logs while the
/// pool holds for the quorum and then mines. Print one line every 10s so
/// the terminal shows what is happening: awaiting verification, or mining
/// at some height with the verified split live. The tip hash is included
/// so the height is provably live (a new block changes both).
fn start_mining_status() {
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_secs(10));
        let height = btc(&["getblockcount"]).unwrap_or_default();
        let tip = btc(&["getbestblockhash"])
            .map(|h| h.chars().take(8).collect::<String>())
            .unwrap_or_default();
        if std::fs::metadata(chain::coinbase_outputs_path(&ipfs_home())).is_ok() {
            println!(
                "mining: height {height} (tip {tip}…), verified split live — coinbase pays miner-1..miner-N"
            );
        } else {
            println!(
                "awaiting quorum: height {height} (tip {tip}…) — pool holds, no mining until verified"
            );
        }
    });
}

fn start_pool_server(
    payout_addr: Option<&str>,
    first_pool_api: Option<u16>,
) -> Result<Child, String> {
    let pool_conf = root().join("pleblottery/config.toml");
    let mut envs: Vec<(String, String)> = Vec::new();
    if let Some(api) = first_pool_api {
        envs.push(("PLEBLOTTERY_IPFS_API".into(), format!("127.0.0.1:{api}")));
    }
    // Consensus-split coinbase: start_reward_split rewrites this file from
    // the pools' verified hashrate-scores; the pool server re-reads it on
    // every template, so the split follows new attestations without a
    // restart. A missing file means the single configured payout address.
    envs.push((
        "PLEBLOTTERY_COINBASE_OUTPUTS".into(),
        chain::coinbase_outputs_path(&ipfs_home()).to_string_lossy().into_owned(),
    ));
    if DEBUG_QUORUM.load(Ordering::Relaxed) {
        // Debug quorum: the pool picks the split up on the next template
        // from the Template Provider; a 2s TP template interval makes
        // mining start the moment the first split is written.
        envs.push(("PLEBLOTTERY_SV2_INTERVAL".into(), "2".into()));
    }
    // Inject the payout address via a generated config copy so the committed
    // config.toml stays untouched.
    if let Some(addr) = payout_addr {
        if let Ok(text) = std::fs::read_to_string(&pool_conf) {
            let patched = text
                .lines()
                .map(|l| {
                    if l.starts_with("coinbase_output_address") {
                        format!("coinbase_output_address = \"{addr}\"")
                    } else {
                        l.to_string()
                    }
                })
                .collect::<Vec<_>>()
                .join("\n");
            let gen = root().join("pleblottery").join(format!(
                ".generated-pool-config.{}.toml",
                std::process::id()
            ));
            if std::fs::write(&gen, patched).is_ok() {
                envs.push((
                    "PLEBLOTTERY_CONFIG".into(),
                    gen.to_string_lossy().to_string(),
                ));
            }
        }
    }

    // Build first, then exec the binary directly: with `cargo run` the
    // tracked process is cargo, and killing it orphans the actual server.
    // Capture the build output so a failed build says why, not just that.
    let build = Command::new("cargo")
        .args(["build", "--bin", "gnostr-pool-server"])
        .current_dir(root().join("pleblottery"))
        .output()
        .map_err(|e| format!("could not run cargo build: {e}"))?;
    if !build.status.success() {
        return Err(format!(
            "could not build gnostr-pool-server ({})\n{}",
            build.status,
            String::from_utf8_lossy(&build.stderr).trim()
        ));
    }
    let bin = util::target_dir(&root().join("pleblottery"))
        .join("debug/gnostr-pool-server");
    let logf = std::fs::File::create(log_path()).map_err(|e| {
        format!("could not create {}: {e}", log_path().display())
    })?;
    let mut cmd = Command::new(&bin);
    cmd.current_dir(root().join("pleblottery"))
        .stdout(
            logf.try_clone()
                .map_err(|e| format!("could not duplicate log file handle: {e}"))?,
        )
        .stderr(logf);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let child = cmd
        .spawn()
        .map_err(|e| format!("could not spawn {}: {e}", bin.display()))?;
    track(&child);

    for _ in 0..300 {
        if let Ok(log) = std::fs::read_to_string(log_path()) {
            if log.contains("Downstream miners can connect") {
                return Ok(child);
            }
        }
        if !pid_alive(child.id()) {
            return Err(format!(
                "gnostr-pool-server exited before becoming ready; last log lines:\n{}",
                pool_log_tail()
            ));
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    Err(format!(
        "timed out waiting for gnostr-pool-server; last log lines:\n{}",
        pool_log_tail()
    ))
}

/// Last non-empty lines of the pool server's log, for error messages.
fn pool_log_tail() -> String {
    std::fs::read_to_string(log_path())
        .map(|log| {
            log.lines()
                .filter(|l| !l.trim().is_empty())
                .rev()
                .take(15)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_else(|e| format!("({}: {e})", log_path().display()))
}

/// Peer the Template Provider's bitcoind with the main node so blocks the
/// pool finds land on the chain the miner wallet watches. The TP spawns its
/// own bitcoind (datadir .bitcoin-<sv2port>, RPC sv2port+1) on a fresh chain;
/// addnode right after boot syncs it onto the main chain.
fn peer_tp_bitcoind(p2p_port: u16) {
    let Ok(log) = std::fs::read_to_string(log_path()) else {
        return;
    };
    let Some(pos) = log.find("Template Provider running at 127.0.0.1:") else {
        return;
    };
    let rest = &log[pos + "Template Provider running at 127.0.0.1:".len()..];
    let port_str: String =
        rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    let Ok(sv2_port) = port_str.parse::<u16>() else {
        return;
    };
    let tp_dir = root()
        .join("pleblottery/template-provider")
        .join(format!(".bitcoin-{sv2_port}"));
    let tp_rpc = sv2_port + 1;
    let cookie = tp_dir.join("regtest/.cookie");
    for _ in 0..30 {
        if cookie.exists() {
            break;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    if !cookie.exists() {
        eprintln!("warning: could not peer TP bitcoind with the main node;");
        eprintln!("         pool-mined blocks will not reach the miner wallet's chain.");
        return;
    }
    // The cookie file appears slightly before the RPC accepts calls; retry
    // the peering instead of giving up on the first transient refusal.
    let mut ok = false;
    for _ in 0..30 {
        ok = util::run(
            "bitcoin-cli",
            &[
                &format!("-datadir={}", tp_dir.display()),
                "-regtest",
                &format!("-rpcport={tp_rpc}"),
                "addnode",
                &format!("127.0.0.1:{p2p_port}"),
                "add",
            ],
        )
        .is_some();
        if ok {
            break;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    if !ok {
        eprintln!("warning: could not peer TP bitcoind with the main node;");
        eprintln!("         pool-mined blocks will not reach the miner wallet's chain.");
        return;
    }
    println!("TP bitcoind peered with main node — pool blocks land on the main chain.");
    // Wait until the TP has synced the main chain so the miner starts on the
    // real tip instead of a stale private chain (best effort).
    let target: u64 = btc(&["getblockcount"])
        .and_then(|h| h.parse().ok())
        .unwrap_or(0);
    for _ in 0..60 {
        let h: u64 = util::run(
            "bitcoin-cli",
            &[
                &format!("-datadir={}", tp_dir.display()),
                "-regtest",
                &format!("-rpcport={tp_rpc}"),
                "getblockcount",
            ],
        )
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
        if h >= target {
            break;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}

// ---------------------------------------------------------------------------
// CPU miner (foreground): nonce partition + optional gaps + share counting
// ---------------------------------------------------------------------------

/// Forward one miner output line; count "Submitting share" into the
/// heartbeat sidecar file. Routine share accounting and block finds are
/// per-second noise across five miners — the 10s heartbeat already shows
/// the height climbing — so surface only errors and the unusual.
fn count_line(line: &str, share_file: &Path, count: &mut u64) {
    let routine = line.contains("Submitting share")
        || line.contains("SubmitShares.Success")
        || line.contains("share accounting updated")
        || line.contains("Block found");
    if !routine {
        println!("{line}");
    }
    if line.contains("Submitting share") {
        *count += 1;
        let _ = std::fs::write(share_file, count.to_string());
    }
}

/// Resolve the cpu miner binary once. Debug builds compile it in-process
/// (no-op after the first call) and resolve it via `cargo metadata`, which
/// honors CARGO_TARGET_DIR / target-dir overrides (e.g. the shared cargo
/// cache) — the same way every other in-tree binary is resolved.
/// Release builds do not shell out to the build tool: they resolve a
/// system-installed `cpu_miner_sv2` on PATH.
fn cpu_miner_binary() -> Option<PathBuf> {
    static BIN: OnceLock<Option<PathBuf>> = OnceLock::new();
    BIN.get_or_init(|| {
        #[cfg(debug_assertions)]
        {
            let miner_dir = root().join("miner");
            let _ = Command::new("cargo")
                .args(["build", "-q", "--bin", "cpu_miner_sv2"])
                .current_dir(&miner_dir)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            let bin = util::target_dir(&miner_dir).join("debug/cpu_miner_sv2");
            return bin.exists().then_some(bin);
        }
        #[cfg(not(debug_assertions))]
        {
            // Detect system-installed cpu_miner_sv2 via 'which' in release mode
            let bin = match Command::new("which").arg("cpu_miner_sv2").output() {
                Ok(output) if output.status.success() => {
                    let path_str =
                        String::from_utf8_lossy(&output.stdout).trim().to_string();
                    PathBuf::from(path_str)
                }
                _ => PathBuf::from("cpu_miner_sv2"),
            };
            return bin.exists().then_some(bin);
        }
    })
    .clone()
}

fn start_cpu_miner(
    miner_name: &str,
    miner_api: u16,
    nonce_start: u32,
    miners_total: u32,
    gaps_toml: Option<&str>,
    cpu_percent: u64,
    delay_ms: Option<&str>,
) {
    let binary_path = match cpu_miner_binary() {
        Some(p) => p,
        None => {
            eprintln!(
                "warning: cpu_miner_sv2 not found; miner {miner_name} disabled."
            );
            return;
        }
    };

    let miner_dir = root().join("miner");

    let mut conf_path = miner_dir.join("config.toml");
    let mut generated = None;
    if let Some(gaps) = gaps_toml {
        let gen = miner_dir.join(format!(
            ".generated-config.{}-{miner_name}.toml",
            std::process::id()
        ));
        if let Ok(text) = std::fs::read_to_string(&conf_path) {
            if std::fs::write(&gen, format!("{text}\nnonce_gaps = {gaps}\n"))
                .is_ok()
            {
                generated = Some(gen.clone());
                conf_path = gen;
            }
        }
    }
    // Heartbeat sidecars: nonce partition (JSON fragment) + live share count.
    let nonce_file = ipfs_home().join(format!("{miner_name}.nonce"));
    let share_file = ipfs_home().join(format!("{miner_name}.shares"));
    let _ = std::fs::write(
        &nonce_file,
        format!(
            ",\"nonce\":{{\"start\":{nonce_start},\"stride\":{miners_total},\"gaps\":{}}}",
            gaps_toml.unwrap_or("null")
        ),
    );
    let _ = std::fs::write(&share_file, "0");
    println!(
        "CPU miner nonce partition: start {nonce_start} stride {miners_total}{}",
        gaps_toml.map(|g| format!(" gaps {g}")).unwrap_or_default()
    );
    let mut cmd = Command::new(&binary_path);
    cmd.arg("-c")
        .arg(&conf_path)
        .current_dir(&miner_dir)
        .env("CPU_MINER__N_STANDARD_CHANNELS", "1")
        .env("CPU_MINER__CPU_USAGE_PERCENT", cpu_percent.to_string())
        .env("CPU_MINER__NONCE_START", nonce_start.to_string())
        .env("CPU_MINER__NONCE_STRIDE", miners_total.to_string())
        .env("CPU_MINER__IPFS_API", format!("127.0.0.1:{miner_api}"))
        .env("CPU_MINER__MINER_ID", miner_name)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    if let Some(d) = delay_ms {
        cmd.env("CPU_MINER__HASH_DELAY_MS", d);
    }

    let mut child = cmd.spawn().expect("failed to start cpu miner binary directly");
    track(&child);

    // Forward both streams; count submitted shares into the sidecar file.
    let mut share_count = 0u64;
    if let Some(stderr) = child.stderr.take() {
        let sf = share_file.clone();
        std::thread::spawn(move || {
            use std::io::{BufRead, BufReader};
            let mut sc = 0u64;
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                count_line(&line, &sf, &mut sc);
            }
        });
    }
    if let Some(stdout) = child.stdout.take() {
        use std::io::{BufRead, BufReader};
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            count_line(&line, &share_file, &mut share_count);
        }
    }
    let _ = child.wait();
    if let Some(gen) = generated {
        let _ = std::fs::remove_file(gen);
    }
}

// ---------------------------------------------------------------------------
// Dashboard (gnostr-pool-dashboard example binary)
// ---------------------------------------------------------------------------

fn start_dashboard(
    cluster: &[MeshNode],
    branch_target: Option<&str>,
    enabled: bool,
) {
    if !enabled || std::env::var("GNOSTR_POOL_DASHBOARD").as_deref() == Ok("0") {
        return;
    }
    if kubo_api::post(DASHBOARD_PORT, "/id").is_some() {
        println!("Pool dashboard already running: http://127.0.0.1:{DASHBOARD_PORT}/dashboard/");
        // Still join this cluster to the dashboard node, or the new nodes
        // never show up on the mesh graph.
        for n in cluster {
            connect_node(
                DASHBOARD_PORT,
                &format!("/ip4/127.0.0.1/tcp/{}/p2p/{}", n.swarm, n.peer),
            );
        }
        return;
    }
    let _ = Command::new("cargo")
        .args(["build", "--bin", "gnostr-pool-dashboard"])
        .current_dir(root())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let bin = util::target_dir(root()).join("debug/gnostr-pool-dashboard");
    if !bin.exists() {
        eprintln!("warning: dashboard binary not built; skipping dashboard.");
        return;
    }
    let repo = ipfs_home().join("dashboard");
    // Existing dashboard repos predate the suffix baked into the example's
    // init config; set it here when present.
    if repo.join("config").exists() {
        ipfs_node::patch_config(
                &repo,
            vec![(vec!["Version", "AgentSuffix"], AGENT_SUFFIX.into())],
        );
    }
    let logf =
        std::fs::File::create(ipfs_home().join("dashboard.log")).unwrap();
    match Command::new(bin)
        .env("GNOSTR_POOL_DASHBOARD_REPO", &repo)
        .env("GNOSTR_POOL_DASHBOARD_PORT", DASHBOARD_PORT.to_string())
        .stdout(logf.try_clone().unwrap())
        .stderr(logf)
        .spawn()
    {
        Ok(child) => {
            let dpid = track(&child);
            let _ = std::fs::write(
                ipfs_home().join("dashboard.pid"),
                format!("{dpid}\n{}", std::process::id()),
            );
            if ipfs_node::ipfs_node_wait(DASHBOARD_PORT) {
                for n in cluster {
                    connect_node(
                        DASHBOARD_PORT,
                        &format!(
                            "/ip4/127.0.0.1/tcp/{}/p2p/{}",
                            n.swarm, n.peer
                        ),
                    );
                }
                if let Some(t) = branch_target {
                    connect_node(DASHBOARD_PORT, t);
                }
            }
            println!(
                "Pool dashboard: http://127.0.0.1:{DASHBOARD_PORT}/dashboard/"
            );
        }
        Err(e) => eprintln!("warning: could not start dashboard: {e}"),
    }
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
            match resolve_target(node.api, args.connect.as_deref().unwrap()) {
                Some(t) => t,
                None => {
                    eprintln!(
                        "error: could not reach peer {}",
                        args.connect.as_deref().unwrap()
                    );
                    std::process::exit(1);
                }
            };
        if connect_node(node.api, &target) {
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
        start_cpu_miner(
            &node.name,
            node.api,
            nonce_start,
            args.miners,
            gaps_toml.as_deref(),
            args.cpu_percent,
            delay_ms.as_deref(),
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
                    connect_node(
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
            match resolve_target(nodes[0].api, connect) {
                Some(t) => {
                    for n in &all {
                        connect_node(n.api, &t);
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

        start_dashboard(
            &all.into_iter().cloned().collect::<Vec<_>>(),
            branch_target.as_deref(),
            args.dashboard,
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
    let _pool = start_pool_server(None, first_pool_api)
        .expect("gnostr-pool-server failed to start");
    start_mining_status();
    peer_tp_bitcoind(btc_node.p2p_port);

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
            start_cpu_miner(
                &name,
                api,
                start,
                stride,
                gaps_owned.as_deref(),
                cpu_percent,
                delay.as_deref(),
            );
        });
    }
    loop {
        std::thread::sleep(Duration::from_secs(3600));
    }
}
