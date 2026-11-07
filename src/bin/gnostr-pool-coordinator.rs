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
use std::io::Write;
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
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

const POOL_SWARM_BASE: u16 = 4100;
const POOL_API_BASE: u16 = 5100;
const MINER_SWARM_BASE: u16 = 4200;
const MINER_API_BASE: u16 = 5200;
const POOL_MAX_INDEX: u16 = 60;
const MINER_MAX_INDEX: u16 = 99;
const DASHBOARD_PORT: u16 = 8199;

// The pool's wire identity is generated from the pool-bridge crate's Cargo
// metadata (gnostr-pool/Cargo.toml) by this crate's build.rs: bump the crate
// name or [package.metadata.pool] protocol and every consumer follows. (The
// binary can't depend on the pool-bridge crate itself — that crate depends
// back on this crate's lib, which cargo allows only for dev-dependencies —
// so build.rs re-derives the same env vars from the same metadata file.)
const AGENT_SUFFIX: &str = env!("GNOSTR_POOL_AGENT_SUFFIX");
const PROTO_ID: &str = env!("GNOSTR_POOL_PROTO_ID");
const TOPIC_SHARES: &str = env!("GNOSTR_POOL_TOPIC_SHARES");
const TOPIC_TEMPLATES: &str = env!("GNOSTR_POOL_TOPIC_TEMPLATES");
const TOPIC_BLOCKS: &str = env!("GNOSTR_POOL_TOPIC_BLOCKS");
const TOPIC_CONTROL: &str = env!("GNOSTR_POOL_TOPIC_CONTROL");
const TOPIC_MEMPOOL: &str = env!("GNOSTR_POOL_TOPIC_MEMPOOL");

const POOL_TOPICS: [&str; 5] = [
    TOPIC_SHARES,
    TOPIC_TEMPLATES,
    TOPIC_BLOCKS,
    TOPIC_CONTROL,
    TOPIC_MEMPOOL,
];
/// Last height with a nonzero regtest subsidy (halving every 150 blocks;
/// 50 BTC >> 33 == 0).
const LAST_SUBSIDY_HEIGHT: u64 = 4949;

/// Node network/RPC settings — hardcoded (no conf file) so every checkout
/// on every machine runs the node identically; the chain, ports and auth
/// never drift.
const RPC_USER: &str = "pleb";
const RPC_PASSWORD: &str = "pleb";
const P2P_PORT: u16 = 18444;
const RPC_PORT: u16 = 18443;
const FALLBACK_FEE: &str = "0.00001";
/// The --gui Qt node runs on its own datadir/RPC port (the main node keeps
/// RPC_PORT), so both can be up at once.
const QT_RPC_PORT: u16 = 18543;
const QT_P2P_PORT: u16 = 18445;
/// Headless wallet sidecar: the in-tree Core bitcoind from `make core`,
/// holding the test-vector HD wallet so fill_mempool / --tx-spam can sign.
/// Its own datadir and ports, so it runs next to rbitcoin (chain) and Qt.
const WALLET_RPC_PORT: u16 = 18643;
const WALLET_P2P_PORT: u16 = 18646;

/// SV2 Template Provider listen address served by the rbitcoin node;
/// pleblottery's committed config.toml already points here.
const SV2_TP_ADDR: &str = "127.0.0.1:8442";

/// Pool payout and maturity-bootstrap address on regtest: the deterministic
/// BIP39 test-vector wallet (m/44'/1'/0'/0/0) — pleblottery's
/// `default_payout_address()` (src/regtest.rs) derives this exact string,
/// pinned by its unit test. Public keys; never real funds.
const REGTEST_PAYOUT_ADDR: &str =
    "bcrt1qz754rp9kk9vdewx4wm7pstvm0u2rwlgy6276fh";

/// BIP39 test-vector HD account key at m/44'/1'/0' — the demo wallet that
/// owns the regtest bootstrap coinbases. Same key material as
/// examples/fill_mempool.rs and pleblottery; never real funds. NOTE:
/// pleblottery's BIP32_ROOT_XPRV does NOT derive this account (its
/// tprv8hJX… root maps elsewhere); the account-level key is authoritative —
/// pinned by FIRST_RECEIVE_PUBKEY / FIRST_LEGACY_ADDRESS.
const HD_ACCOUNT_XPRV: &str = "tprv8g1nJcBzrQy3NKfYUhU23uQ1fGptLiiTzrpnVCmz88NEMsjoVxFyBK6fwC89TQFrXGK18YAJKgKSdippujScJUNBZgtJR1T7Xh9grNZa8F2";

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

/// Cargo's target directory for builds run in `dir`. Resolved via
/// `cargo metadata` so CARGO_TARGET_DIR and ~/.cargo/config.toml target-dir
/// overrides (e.g. a shared cache) are honored; falls back to <dir>/target.
fn target_dir(dir: &Path) -> PathBuf {
    let resolved = Command::new("cargo")
        .args(["metadata", "--no-deps", "--format-version", "1"])
        .current_dir(dir)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| {
            serde_json::from_slice::<serde_json::Value>(&o.stdout).ok()
        })
        .and_then(|v| v["target_directory"].as_str().map(String::from));
    resolved
        .map(PathBuf::from)
        .unwrap_or_else(|| dir.join("target"))
}

// ---------------------------------------------------------------------------
// Child PID registry — everything we spawn dies with us (SIGTERM first,
// matching the process-group cleanup contract of this binary).
// ---------------------------------------------------------------------------

fn kill_all(children: &[u32]) {
    for pid in children {
        unsafe {
            libc::kill(*pid as i32, libc::SIGTERM);
        }
    }
}

/// Global list of child PIDs (tracked processes are killed at exit).
fn pids() -> &'static Mutex<Vec<u32>> {
    static PIDS: OnceLock<Mutex<Vec<u32>>> = OnceLock::new();
    PIDS.get_or_init(|| Mutex::new(Vec::new()))
}

fn track(child: &Child) -> u32 {
    let pid = child.id();
    pids().lock().unwrap().push(pid);
    pid
}

fn pid_alive(pid: u32) -> bool {
    unsafe { libc::kill(pid as i32, 0) == 0 }
}

// ---------------------------------------------------------------------------
// Small helpers
// ---------------------------------------------------------------------------

/// Run a command to completion; return trimmed stdout on success.
fn run(cmd: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(cmd).args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// JSON-RPC against the main chain node (rbitcoin-node).
fn btc(args: &[&str]) -> Option<String> {
    rpc(RPC_PORT, None, args)
}

/// JSON-RPC against the wallet sidecar: node-level calls with None, wallet
/// calls with Some(name) (bitcoin-cli's -rpcwallet maps to the
/// /wallet/<name> URL prefix).
fn wbtc(wallet: Option<&str>, args: &[&str]) -> Option<String> {
    rpc(WALLET_RPC_PORT, wallet, args)
}

/// JSON-RPC against the --gui Qt node (only up with --gui, on its own
/// datadir/ports). Wallet calls with Some(name) map to /wallet/<name>.
fn qbtc(wallet: Option<&str>, args: &[&str]) -> Option<String> {
    rpc(QT_RPC_PORT, wallet, args)
}

/// JSON-RPC against a Core-shaped node on `port`. Speaks Core's HTTP Basic
/// shape, which rbitcoin accepts via --rpc-cookie-file. Args follow
/// bitcoin-cli conventions: each param is parsed as JSON when possible
/// ("101", "true"), otherwise passed as a string. Returns the unwrapped
/// `result` (strings unquoted), like bitcoin-cli's stdout.
fn rpc(port: u16, wallet: Option<&str>, args: &[&str]) -> Option<String> {
    let params: Vec<serde_json::Value> = args[1..]
        .iter()
        .map(|a| {
            serde_json::from_str(a)
                .unwrap_or_else(|_| serde_json::Value::String(a.to_string()))
        })
        .collect();
    let body = serde_json::json!({
        "jsonrpc": "1.0",
        "id": "gnostr-pool",
        "method": args[0],
        "params": params,
    });
    let userpass = format!("{RPC_USER}:{RPC_PASSWORD}");
    let path = match wallet {
        Some(w) => format!("/wallet/{w}"),
        None => "/".to_string(),
    };
    let url = format!("http://127.0.0.1:{port}{path}");
    let out = run(
        "curl",
        &[
            "-sf",
            "-u",
            &userpass,
            "--data-binary",
            &body.to_string(),
            "-H",
            "content-type: application/json",
            &url,
        ],
    )?;
    let v: serde_json::Value = serde_json::from_str(&out).ok()?;
    if !v["error"].is_null() {
        return None;
    }
    match &v["result"] {
        serde_json::Value::String(s) => Some(s.clone()),
        other => Some(other.to_string()),
    }
}

fn port_in_use(port: u16) -> bool {
    TcpStream::connect_timeout(
        &([127, 0, 0, 1], port).into(),
        Duration::from_millis(200),
    )
    .is_ok()
}

/// POST to a kubo node's CoreAPI; returns the body on success.
/// Bounded: a hung API call fails after 5s instead of blocking the run.
fn kubo_api(api_port: u16, path: &str) -> Option<String> {
    log::trace!("kubo_api :{api_port} {path}");
    // Keep --disable first so user curl defaults cannot alter local API requests.
    let out = run(
        "curl",
        &[
            "--disable",
            "-sf",
            "-m",
            "5",
            "-X",
            "POST",
            &format!("http://127.0.0.1:{api_port}/api/v0{path}"),
        ],
    );
    if out.is_none() {
        log::debug!("kubo_api :{api_port} {path} -> no answer");
    }
    out
}

fn gaps_to_toml(spec: &str) -> Result<String, String> {
    let spec = if spec == "example" {
        "1500000000-2000000000,2500000000-3000000000,3500000000-4000000000"
    } else {
        spec
    };
    let mut parts = Vec::new();
    for pair in spec.split(',') {
        let (s, e) = pair.split_once('-').ok_or_else(|| {
            format!("invalid --gaps range '{pair}' (want start-end)")
        })?;
        let s: u64 = s
            .parse()
            .map_err(|_| format!("invalid --gaps range '{pair}'"))?;
        let e: u64 = e
            .parse()
            .map_err(|_| format!("invalid --gaps range '{pair}'"))?;
        if s >= e || e > u32::MAX as u64 {
            return Err(format!(
                "invalid --gaps range '{pair}' (want start < end <= 2^32-1)"
            ));
        }
        parts.push(format!("[{s}, {e}]"));
    }
    Ok(format!("[{}]", parts.join(", ")))
}

/// --delay accepts a bare millisecond count, a 250ms form, or (fractional)
/// seconds; normalize to milliseconds for CPU_MINER__HASH_DELAY_MS.
fn delay_to_ms(spec: &str) -> Result<String, String> {
    let bad =
        || format!("invalid --delay '{spec}' (want e.g. 250, 250ms or 2s)");
    let digits = spec.strip_suffix("ms").unwrap_or(spec);
    if !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()) {
        return Ok(digits.to_string());
    }
    if let Some(secs) = spec.strip_suffix('s') {
        let s: f64 = secs.parse().map_err(|_| bad())?;
        return Ok(format!("{}", (s * 1000.0) as u64));
    }
    Err(bad())
}

// ---------------------------------------------------------------------------
// chain node bootstrap (rbitcoin)
// ---------------------------------------------------------------------------

/// (--clean, regtest only) Wipe everything a run creates so the boot that
/// follows is a fresh slate: the regtest chain + wallets, the IPFS mesh
/// repos (peer IDs change!), the TP side chains, leftover pool/miner
/// processes and the logs. Refuses to touch a node running a non-regtest
/// chain.
fn clean_regtest_state() {
    println!("--clean: resetting chain, mesh state and logs...");
    // Stop sibling runs first — they own the miners, pool server and
    // daemons we are about to kill, and a live owner would keep racing the
    // reset. Exclude ourselves (our own cmdline matches the pattern: the
    // binary is named gnostr-pool, whether run directly or via cargo run).
    let self_pid = std::process::id().to_string();
    if let Some(pids) = run("pgrep", &["-f", "gnostr-pool"]) {
        for pid in pids.lines() {
            let pid = pid.trim();
            if pid.is_empty() || pid == self_pid {
                continue;
            }
            println!("--clean: stopping sibling run pid {pid}");
            if let Ok(p) = pid.parse::<i32>() {
                unsafe {
                    libc::kill(p, libc::SIGTERM);
                }
            }
        }
    }
    // Leftover pool processes from previous runs.
    for pat in [
        "src/bin/gnostr-pool-server",
        "miner",
        "template-provider/.bitcoin-",
    ] {
        let _ = Command::new("pkill").args(["-f", pat]).status();
    }
    // A stale GUI node holds its datadir lock and blocks the next --gui.
    // Wait for it to die before its datadir is wiped below.
    let qt_pat = format!("bitcoin-qt.*-datadir={}", qt_datadir());
    let _ = Command::new("pkill").args(["-f", &qt_pat]).status();
    let qt_gone =
        || run("pgrep", &["-f", &qt_pat]).is_none_or(|p| p.is_empty());
    for _ in 0..15 {
        if qt_gone() {
            break;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    // The wallet sidecar (in-tree bitcoind) likewise holds ./data-wallet;
    // its argv carries the canonical datadir path. Wait for it to actually
    // die — a slow exit would still hold the RPC port when the fresh
    // sidecar starts below, and our RPCs would hit the stale process.
    let wallet_dir = wallet_data_dir();
    let wallet_pat = wallet_dir.to_string_lossy().to_string();
    let _ = Command::new("pkill").args(["-f", &wallet_pat]).status();
    let wallet_gone =
        || run("pgrep", &["-f", &wallet_pat]).is_none_or(|p| p.is_empty());
    for _ in 0..15 {
        if wallet_gone() {
            break;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    // IPFS daemons recorded in pidfiles are ours by definition; --clean
    // kills them regardless of whether their owning run is still alive.
    if let Ok(rd) = std::fs::read_dir(ipfs_home()) {
        for entry in rd.flatten() {
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) != Some("pid") {
                continue;
            }
            if let Ok(text) = std::fs::read_to_string(&path) {
                if let Some(Ok(dpid)) =
                    text.lines().next().map(|l| l.trim().parse::<i32>())
                {
                    unsafe {
                        libc::kill(dpid, libc::SIGTERM);
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    // Stop the chain node, but only once we know it mines regtest — never
    // wipe a real chain's datadir. Bounded waits: escalate to SIGTERM, then
    // SIGKILL if the node will not stop politely.
    if let Some(info) = btc(&["getblockchaininfo"]) {
        let chain = serde_json::from_str::<serde_json::Value>(&info)
            .ok()
            .and_then(|v| v["chain"].as_str().map(String::from))
            .unwrap_or_else(|| "unknown".into());
        if chain != "regtest" {
            eprintln!("error: --clean refused: the running node is on chain '{chain}'.");
            std::process::exit(1);
        }
        println!("--clean: stopping the chain node...");
        let _ = btc(&["stop"]);
        for _ in 0..60 {
            if btc(&["getblockchaininfo"]).is_none() {
                break;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    }
    // rbitcoin's argv carries `--datadir <abs path>`; match on the
    // canonical path itself so the pattern fits both argv forms.
    let data = chain_datadir();
    let datadir_pat = data.to_string_lossy().to_string();
    let node_gone =
        || run("pgrep", &["-f", &datadir_pat]).is_none_or(|p| p.is_empty());
    for _ in 0..30 {
        if node_gone() {
            break;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    if !node_gone() {
        println!("--clean: node still running; sending SIGTERM...");
        let _ = Command::new("pkill").args(["-f", &datadir_pat]).status();
        for _ in 0..15 {
            if node_gone() {
                break;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    }
    if !node_gone() {
        println!("--clean: node ignored SIGTERM; sending SIGKILL...");
        let _ = Command::new("pkill")
            .args(["-9", "-f", &datadir_pat])
            .status();
        for _ in 0..10 {
            if node_gone() {
                break;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    }
    // rbitcoin keeps the whole chain state in the datadir root (no
    // regtest/blocks+chainstate split); the cookie and SV2 key inside are
    // regenerated at the next boot.
    let _ = std::fs::remove_dir_all(datadir());
    let _ = std::fs::remove_dir_all(wallet_datadir());
    // The Qt datadir too: its stale (longer) chain would otherwise reorg
    // the fresh one the moment Qt peers back in.
    let _ = std::fs::remove_dir_all(qt_datadir());
    let _ = std::fs::remove_dir_all(ipfs_home());
    // TP side chains live in template-provider/.bitcoin-<port>.
    let tp_dir = root().join("pleblottery/template-provider");
    if let Ok(rd) = std::fs::read_dir(&tp_dir) {
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with(".bitcoin-") {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
    }
    let _ = std::fs::remove_file(log_path());
    let _ = std::fs::remove_file(root().join("qt-node.log"));
    let _ = std::fs::remove_file(root().join("rbitcoin-node.log"));
    let _ = std::fs::remove_file(root().join("wallet-node.log"));
    println!(
        "--clean: wiped regtest chain, Qt + sidecar wallets, mesh repos, \
         TP chains and logs."
    );
}

struct BtcNode {
    chain: String,
    p2p_port: u16,
}

/// The rbitcoin-node binary, building it from the in-tree workspace first
/// when missing (debug profile is plenty for regtest).
fn ensure_rbitcoin_built() -> Option<PathBuf> {
    let rbitcoin = root().join("rbitcoin");
    let bin = target_dir(&rbitcoin).join("debug/rbitcoin-node");
    if bin.exists() {
        return Some(bin);
    }
    println!("building rbitcoin-node (first run only)...");
    let ok = Command::new("cargo")
        .args(["build", "-p", "rbitcoin-node"])
        .current_dir(&rbitcoin)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .ok()?
        .success();
    if ok && bin.exists() {
        Some(bin)
    } else {
        eprintln!(
            "error: could not build rbitcoin-node in {}",
            rbitcoin.display()
        );
        None
    }
}

/// Write a secret file (RPC cookie, SV2 authority key) owner-only.
fn write_secret(path: &Path, content: &str) {
    use std::os::unix::fs::PermissionsExt;
    if std::fs::write(path, content).is_ok() {
        let _ = std::fs::set_permissions(
            path,
            std::fs::Permissions::from_mode(0o600),
        );
    }
}

/// 32 bytes of randomness as hex (SV2 TP authority secret).
fn random_hex_32() -> String {
    use std::io::Read;
    let mut buf = [0u8; 32];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        let _ = f.read_exact(&mut buf);
    }
    buf.iter().map(|b| format!("{b:02x}")).collect()
}

/// The chain datadir, canonicalized so pgrep patterns and rbitcoin's argv
/// agree on one absolute spelling of the path.
fn chain_datadir() -> PathBuf {
    let _ = std::fs::create_dir_all(datadir());
    std::fs::canonicalize(datadir()).unwrap_or_else(|_| datadir())
}

fn ensure_chain_node() -> BtcNode {
    if btc(&["getblockchaininfo"]).is_none() {
        let Some(bin) = ensure_rbitcoin_built() else {
            eprintln!("error: rbitcoin-node unavailable; cannot boot a chain");
            std::process::exit(1);
        };
        let data = chain_datadir();
        // RPC auth (Core-format cookie; rbitcoin accepts Basic against it)
        // and the SV2 TP authority key live in the datadir as 0600 files —
        // never in argv, where `ps` would show them.
        write_secret(
            &data.join("rpc.cookie"),
            &format!("{RPC_USER}:{RPC_PASSWORD}"),
        );
        let key_path = data.join("sv2-authority.key");
        if !key_path.exists() {
            write_secret(&key_path, &random_hex_32());
        }
        let logf = std::fs::File::create(root().join("rbitcoin-node.log"))
            .expect("create rbitcoin-node.log");
        // Network, datadir and listeners explicit on the command line (no
        // conf file) so the node can never boot onto the wrong chain.
        // rbitcoin has no -daemon; it stays our child and dies with us.
        let child = Command::new(&bin)
            .args([
                "--network",
                "regtest",
                "--datadir",
                &data.to_string_lossy(),
                "--rpc-listen",
                &format!("127.0.0.1:{RPC_PORT}"),
                "--rpc-cookie-file",
                &data.join("rpc.cookie").to_string_lossy(),
                "--sv2-tp-listen",
                SV2_TP_ADDR,
                "--sv2-tp-authority-sec-file",
                &key_path.to_string_lossy(),
            ])
            .stdout(logf.try_clone().expect("clone log fd"))
            .stderr(logf)
            .spawn();
        println!(
            "rbitcoin-node launching: --network regtest --datadir {} \
             (rpc 127.0.0.1:{RPC_PORT}, sv2-tp {SV2_TP_ADDR}, p2p {P2P_PORT})",
            data.display(),
        );
        match child {
            Ok(c) => {
                track(&c);
            }
            Err(e) => {
                eprintln!("error: could not launch rbitcoin-node: {e}");
                std::process::exit(1);
            }
        }
        for _ in 0..30 {
            if btc(&["getblockchaininfo"]).is_some() {
                break;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    }

    let info: serde_json::Value =
        serde_json::from_str(&btc(&["getblockchaininfo"]).unwrap_or_default())
            .unwrap_or(serde_json::Value::Null);
    let chain = info["chain"].as_str().unwrap_or("unknown").to_string();
    println!("Bitcoin node chain: {chain}");

    if chain == "regtest" {
        // No wallet RPC (rbitcoin has none by design): maturity bootstrap
        // mines to the deterministic test-vector address, whose key the
        // demo signer (and --gui wallet) already controls.
        let height: u64 = btc(&["getblockcount"])
            .and_then(|h| h.parse().ok())
            .unwrap_or(0);
        if height < 101 {
            let _ = btc(&[
                "generatetoaddress",
                &(101 - height).to_string(),
                REGTEST_PAYOUT_ADDR,
            ]);
        }
        if height > LAST_SUBSIDY_HEIGHT {
            eprintln!(
                "warning: regtest chain is at height {height} — the block \
                 subsidy has\n\x20        halved to 0 BTC (halving every 150 \
                 blocks), so pool coinbases\n\x20        pay nothing. For \
                 visible rewards, reset the chain with --clean."
            );
        }
    }
    BtcNode {
        chain,
        p2p_port: P2P_PORT,
    }
}

// ---------------------------------------------------------------------------
// Wallet sidecar: in-tree Core bitcoind holding the test-vector HD wallet
// ---------------------------------------------------------------------------

/// The sidecar's datadir (its own, so it can run next to the chain node and
/// a --gui Qt). Local to the checkout by default, like ./data.
fn wallet_datadir() -> String {
    std::env::var("BITCOIN_WALLET_DATADIR")
        .unwrap_or_else(|_| "./data-wallet".to_string())
}

/// Canonical absolute spelling (created if missing), so argv and pgrep
/// patterns agree on one path.
fn wallet_data_dir() -> PathBuf {
    let p = PathBuf::from(wallet_datadir());
    let _ = std::fs::create_dir_all(&p);
    std::fs::canonicalize(&p).unwrap_or(p)
}

/// A Bitcoin Core binary: BITCOIND_BIN / BITCOIN_CLI_BIN wins, then the
/// in-tree submodule build (`make core`), then PATH.
fn core_bin(name: &str) -> Option<String> {
    let env_key = match name {
        "bitcoind" => "BITCOIND_BIN",
        "bitcoin-cli" => "BITCOIN_CLI_BIN",
        _ => "",
    };
    if let Ok(p) = std::env::var(env_key) {
        if !p.is_empty() && Path::new(&p).exists() {
            return Some(p);
        }
    }
    let local =
        root().join(format!("rbitcoin/third_party/bitcoin/build/bin/{name}"));
    if local.exists() {
        return Some(local.to_string_lossy().to_string());
    }
    run("which", &[name])
}

/// Start (or attach to) the wallet sidecar and make sure the demo HD wallet
/// `miner-hd` exists with the test-vector descriptors imported, so it owns
/// the bootstrap and pool coinbases. Returns true when the wallet RPC is
/// usable. No-op (false) on non-regtest chains.
fn start_wallet_sidecar(chain: &str) -> bool {
    if chain != "regtest" {
        return false;
    }
    if wbtc(None, &["getblockchaininfo"]).is_none() {
        let Some(bin) = core_bin("bitcoind") else {
            eprintln!(
                "note: bitcoind not found (run `make core`) — wallet sidecar \
                 off; fill_mempool and --tx-spam need it."
            );
            return false;
        };
        let data = wallet_data_dir();
        let logf = match std::fs::File::create(root().join("wallet-node.log"))
        {
            Ok(f) => f,
            Err(e) => {
                eprintln!("warning: could not create wallet-node.log: {e}");
                return false;
            }
        };
        // Like rbitcoin-node, the sidecar stays our child and dies with us.
        // It only ever peers with the chain node (addnode) and never mines.
        let child = Command::new(&bin)
            .args([
                "-regtest",
                "-server=1",
                "-listen=0",
                &format!("-datadir={}", data.display()),
                &format!("-rpcuser={RPC_USER}"),
                &format!("-rpcpassword={RPC_PASSWORD}"),
                &format!("-fallbackfee={FALLBACK_FEE}"),
                &format!("-port={WALLET_P2P_PORT}"),
                &format!("-rpcport={WALLET_RPC_PORT}"),
                &format!("-addnode=127.0.0.1:{P2P_PORT}"),
            ])
            .stdout(logf.try_clone().expect("clone log fd"))
            .stderr(logf)
            .spawn();
        match child {
            Ok(c) => {
                track(&c);
                println!(
                    "wallet sidecar launching: {bin}\n  datadir: {} (rpc \
                     127.0.0.1:{WALLET_RPC_PORT}, peered to the chain node)",
                    data.display()
                );
            }
            Err(e) => {
                eprintln!("warning: could not launch wallet sidecar: {e}");
                return false;
            }
        }
        for _ in 0..30 {
            if wbtc(None, &["getblockchaininfo"]).is_some() {
                break;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    }
    if wbtc(None, &["getblockchaininfo"]).is_none() {
        eprintln!(
            "warning: wallet sidecar RPC did not come up on :{WALLET_RPC_PORT}"
        );
        return false;
    }
    // Attached or freshly started: make sure it peers with the chain node.
    let _ = wbtc(None, &["addnode", &format!("127.0.0.1:{P2P_PORT}"), "add"]);
    ensure_hd_wallet()
}

/// Create/load `miner-hd` and make sure it owns the demo payout key:
/// import the test-vector BIP44 receive/change chains (legacy pkh +
/// bech32 wpkh) when it does not. Fresh imports rescan from 0, so the
/// wallet picks up every bootstrap and pool coinbase paying
/// REGTEST_PAYOUT_ADDR. `call` is the node's RPC (sidecar or Qt) and
/// `node` names it in messages — both nodes keep their own wallet copy
/// (a wallet dir loads into only one node), tracking the same keys.
fn ensure_hd_wallet_on(
    call: &dyn Fn(Option<&str>, &[&str]) -> Option<String>,
    node: &str,
) -> bool {
    const WALLET: &str = "miner-hd";
    let loaded = call(Some(WALLET), &["getwalletinfo"]).is_some()
        || call(None, &["loadwallet", WALLET]).is_some()
        || call(
            None,
            // blank=true: no random seed descriptors, only what we import.
            &[
                "createwallet",
                WALLET,
                "false",
                "true",
                "",
                "false",
                "true",
                "true",
            ],
        )
        .is_some();
    if !loaded {
        eprintln!("warning: could not create/load {node} wallet '{WALLET}'");
        return false;
    }
    if owns_payout_addr_on(call, WALLET) {
        return true;
    }
    let bodies = [
        format!("pkh({HD_ACCOUNT_XPRV}/0/*)"),
        format!("pkh({HD_ACCOUNT_XPRV}/1/*)"),
        format!("wpkh({HD_ACCOUNT_XPRV}/0/*)"),
        format!("wpkh({HD_ACCOUNT_XPRV}/1/*)"),
    ];
    let mut descs = Vec::new();
    for (i, body) in bodies.iter().enumerate() {
        let desc = call(None, &["getdescriptorinfo", body]).and_then(|out| {
            let v = serde_json::from_str::<serde_json::Value>(&out).ok()?;
            // Core v32 getdescriptorinfo strips private keys from its
            // `descriptor` field; keep our tprv body and take only the
            // checksum.
            let c = v["checksum"].as_str()?;
            Some(format!("{body}#{c}"))
        });
        let Some(d) = desc else {
            eprintln!("warning: getdescriptorinfo failed on the {node}");
            return false;
        };
        descs.push(serde_json::json!({
            "desc": d, "timestamp": 0, "active": true,
            "internal": i % 2 == 1, "range": [0, 999],
        }));
    }
    let payload = serde_json::Value::Array(descs).to_string();
    if call(Some(WALLET), &["importdescriptors", &payload]).is_none() {
        eprintln!("warning: importdescriptors failed on the {node}");
        return false;
    }
    // importdescriptors reports per-item failures inside a successful call;
    // the real contract is that the wallet ends up owning the payout key.
    if !owns_payout_addr_on(call, WALLET) {
        eprintln!("warning: descriptor import did not take on the {node}");
        return false;
    }
    println!(
        "{node} wallet '{WALLET}': test-vector HD descriptors imported \
         (rescanning from 0)"
    );
    true
}

fn ensure_hd_wallet() -> bool {
    ensure_hd_wallet_on(&|wallet, args| wbtc(wallet, args), "sidecar")
}

/// Does the node's wallet own REGTEST_PAYOUT_ADDR (i.e. the test-vector
/// descriptors are imported)?
fn owns_payout_addr_on(
    call: &dyn Fn(Option<&str>, &[&str]) -> Option<String>,
    wallet: &str,
) -> bool {
    call(Some(wallet), &["getaddressinfo", REGTEST_PAYOUT_ADDR])
        .and_then(|out| serde_json::from_str::<serde_json::Value>(&out).ok())
        .and_then(|v| v["ismine"].as_bool())
        .unwrap_or(false)
}

/// Load miner-hd into the GUI as well: the Qt node keeps its own copy of
/// the test-vector HD wallet (same descriptors, same keys — a wallet dir
/// loads into only one node), so the bootstrap coins and test spends show
/// up next to the miner-N reward wallets.
fn ensure_qt_hd_wallet() {
    ensure_hd_wallet_on(&|wallet, args| qbtc(wallet, args), "Qt GUI node");
}

// ---------------------------------------------------------------------------
// --tx-spam mempool filler (regtest only)
// ---------------------------------------------------------------------------

fn start_tx_spam(secs: f64, chain: &str) {
    if secs <= 0.0 || chain != "regtest" {
        return;
    }
    // rbitcoin has no wallet RPC by design; self-sends sign through the
    // wallet sidecar's 'miner-hd' (the bootstrap coinbases it owns).
    if wbtc(Some("miner-hd"), &["getwalletinfo"]).is_none() {
        eprintln!(
            "note: --tx-spam needs the wallet sidecar (unavailable) — off"
        );
        return;
    }
    println!("--tx-spam: self-sending 0.001 BTC every {secs}s from 'miner-hd'");
    std::thread::spawn(move || loop {
        let addr = wbtc(Some("miner-hd"), &["getnewaddress"]);
        // sendtoaddress address amount "" "" subtractfeefromamount=true
        let _sent = addr.and_then(|a| {
            wbtc(
                Some("miner-hd"),
                &["sendtoaddress", &a, "0.001", "", "", "true"],
            )
        });
        // Failures (e.g. the 25-unconfirmed-descendant limit) just skip one
        // interval; the pool mines several regtest blocks per second.
        std::thread::sleep(Duration::from_secs_f64(secs));
    });
}

// ---------------------------------------------------------------------------
// --gui: Qt node for watching the miner-N reward wallets
// ---------------------------------------------------------------------------

/// The --gui Qt node's datadir (its own, so both nodes can be up at once).
/// Local to the checkout by default, like the main node's ./data.
fn qt_datadir() -> String {
    std::env::var("BITCOIN_QT_DATADIR")
        .unwrap_or_else(|_| "./data-qt".to_string())
}

fn start_gui() -> Option<String> {
    // BITCOIN_QT_BIN wins; then the in-tree build (`make install-gui`);
    // otherwise whatever `which` finds on PATH.
    let qt_bin = std::env::var("BITCOIN_QT_BIN")
        .ok()
        .filter(|p| !p.is_empty())
        .or_else(|| {
            let local = root().join("bin/bitcoin-qt");
            local.exists().then(|| local.to_string_lossy().to_string())
        })
        .or_else(|| run("which", &["bitcoin-qt"]))
        .unwrap_or_default();
    if qt_bin.is_empty() || !Path::new(&qt_bin).exists() {
        eprintln!("warning: bitcoin-qt not found (PATH or in-tree bundle)");
        eprintln!(
            "         run `make install-gui` or set BITCOIN_QT_BIN to a \
             bitcoin-qt path."
        );
        return None;
    }
    let qt_datadir = qt_datadir();
    // bitcoin-qt (unlike bitcoind -daemon) refuses a missing datadir.
    if let Err(e) = std::fs::create_dir_all(&qt_datadir) {
        eprintln!("warning: could not create Qt datadir {qt_datadir}: {e}");
        return None;
    }
    let cli_datadir = qt_datadir.clone();
    let cli = move |args: &[&str]| -> Option<String> {
        let mut a: Vec<String> = vec![
            "-regtest".to_string(),
            format!("-datadir={cli_datadir}"),
            format!("-rpcuser={RPC_USER}"),
            format!("-rpcpassword={RPC_PASSWORD}"),
            format!("-rpcport={QT_RPC_PORT}"),
        ];
        a.extend(args.iter().map(|s| s.to_string()));
        let aref: Vec<&str> = a.iter().map(String::as_str).collect();
        run("bitcoin-cli", &aref)
    };

    // A Qt on this datadir already holds the lock: attach when its RPC
    // answers; otherwise it is stale (e.g. started without -server=1) — kill
    // it and relaunch below.
    let qt_pat = format!("bitcoin-qt.*-datadir={qt_datadir}");
    let qt_alive =
        || run("pgrep", &["-f", &qt_pat]).is_some_and(|p| !p.is_empty());
    let mut attached = false;
    if qt_alive() {
        for _ in 0..5 {
            if cli(&["getblockchaininfo"]).is_some() {
                attached = true;
                break;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
        if attached {
            println!("Qt node already running on {qt_datadir} — attaching.");
        } else {
            println!(
                "stale Qt node holds {qt_datadir} (RPC dead) — restarting it."
            );
            let _ = Command::new("pkill").args(["-f", &qt_pat]).status();
            for _ in 0..10 {
                if !qt_alive() {
                    break;
                }
                std::thread::sleep(Duration::from_secs(1));
            }
        }
    }
    if !attached && port_in_use(QT_RPC_PORT) {
        println!("Qt node RPC port {QT_RPC_PORT} already in use — attaching to the running GUI.");
        attached = true;
    }
    if !attached {
        let logf = std::fs::File::create(root().join("qt-node.log")).ok()?;
        match Command::new(&qt_bin)
            .args([
                "-regtest",
                "-server=1",
                "-listen=1",
                &format!("-datadir={qt_datadir}"),
                &format!("-rpcuser={RPC_USER}"),
                &format!("-rpcpassword={RPC_PASSWORD}"),
                &format!("-fallbackfee={FALLBACK_FEE}"),
                &format!("-port={QT_P2P_PORT}"),
                &format!("-rpcport={QT_RPC_PORT}"),
            ])
            .stdout(logf.try_clone().ok()?)
            .stderr(logf)
            .spawn()
        {
            Ok(child) => {
                track(&child);
                println!("Qt node launching: {qt_bin}");
                println!(
                    "  datadir: {qt_datadir} (explicit, overrides any default)"
                );
            }
            Err(e) => {
                eprintln!("warning: could not launch bitcoin-qt: {e}");
                return None;
            }
        }
    }
    // Wait for the GUI's RPC (the coordinator creates the miner-N reward
    // wallets on it via ensure_reward_accounts), and peer it onto the main
    // node's chain so it sees the pool's blocks.
    for _ in 0..90 {
        if cli(&["getblockchaininfo"]).is_some() {
            break;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    if cli(&["getblockchaininfo"]).is_none() {
        eprintln!("warning: Qt node RPC did not come up; reward wallets unavailable in the GUI.");
    }
    // Peer the GUI node onto the main node's chain.
    let _ = cli(&["addnode", &format!("127.0.0.1:{P2P_PORT}"), "add"]);
    // The GUI also gets the test-vector HD wallet: the bootstrap coins
    // show next to the miner-N reward wallets.
    ensure_qt_hd_wallet();
    None
}

/// One reward-account wallet per miner, for the consensus-driven coinbase
/// split (docs/DECENTRALIZED_MINING_STRATEGY.md): wallet `miner-N` on the
/// accounting node collects miner-N's share of the block reward, so the
/// split is auditable per miner instead of landing in one pooled wallet.
/// The wallets live on the --gui Qt node when it is up (a wallet dir can be
/// loaded by only one node, and the GUI must list them) and otherwise on
/// the wallet sidecar. The miner -> address map is (re)written to
/// `ipfs_home()/reward-accounts.json` for the payout path to consume.
fn ensure_reward_accounts(miner_names: &[String], on_qt: bool) {
    if miner_names.is_empty() {
        return;
    }
    let node = if on_qt { "Qt GUI node" } else { "wallet sidecar" };
    let call = |wallet: Option<&str>, args: &[&str]| -> Option<String> {
        if on_qt {
            qbtc(wallet, args)
        } else {
            wbtc(wallet, args)
        }
    };
    if call(None, &["getblockchaininfo"]).is_none() {
        eprintln!("note: reward accounts skipped — {node} RPC not answering");
        return;
    }
    let mut accounts = serde_json::Map::new();
    for name in miner_names {
        // createwallet errors when the wallet already exists (a previous
        // run persisted it in the datadir) — load it instead.
        if call(None, &["createwallet", name]).is_none() {
            let _ = call(None, &["loadwallet", name]);
        }
        match call(Some(name), &["getnewaddress"]) {
            Some(addr) => {
                println!("reward account {name}: {addr} ({node})");
                accounts.insert(name.clone(), addr.into());
            }
            None => eprintln!(
                "warning: could not open miner wallet '{name}' on the {node}"
            ),
        }
    }
    if !accounts.is_empty() {
        let path = ipfs_home().join("reward-accounts.json");
        if let Err(e) = std::fs::write(
            &path,
            serde_json::to_string_pretty(&serde_json::Value::Object(accounts))
                .unwrap_or_default(),
        ) {
            eprintln!("warning: could not write {}: {e}", path.display());
        }
    }
}

// ---------------------------------------------------------------------------
// IPFS node lifecycle (claim, init, start, reap)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum NodeKind {
    Pool,
    Miner,
}

impl NodeKind {
    fn bases(self) -> (u16, u16, u16) {
        match self {
            NodeKind::Pool => (POOL_SWARM_BASE, POOL_API_BASE, POOL_MAX_INDEX),
            NodeKind::Miner => {
                (MINER_SWARM_BASE, MINER_API_BASE, MINER_MAX_INDEX)
            }
        }
    }
    fn label(self) -> &'static str {
        match self {
            NodeKind::Pool => "pool",
            NodeKind::Miner => "miner",
        }
    }
}

/// Lowest index whose swarm and API ports are both free.
fn claim_index(kind: NodeKind, skip: &[String]) -> Option<u16> {
    let (swarm_b, api_b, max) = kind.bases();
    for i in 1..=max {
        if skip.contains(&format!("{}-{i}", kind.label())) {
            continue;
        }
        if !port_in_use(swarm_b + i) && !port_in_use(api_b + i) {
            return Some(i);
        }
    }
    None
}

/// Reap daemons from dead runs via $IPFS_HOME/<name>.pid (line 1: daemon
/// pid, line 2: owning script pid). A live owner is never touched.
fn reap_orphans() {
    let Ok(rd) = std::fs::read_dir(ipfs_home()) else {
        return;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("pid") {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let mut lines = text.lines();
        let dpid: Option<u32> =
            lines.next().and_then(|s| s.trim().parse().ok());
        let opid: Option<u32> =
            lines.next().and_then(|s| s.trim().parse().ok());
        if let Some(o) = opid {
            if pid_alive(o) {
                continue; // owned by a live run
            }
        }
        if let Some(d) = dpid {
            if pid_alive(d) {
                unsafe {
                    libc::kill(d as i32, libc::SIGTERM);
                }
            }
        }
        let _ = std::fs::remove_file(&path);
    }
}

/// Set dotted keys on a kubo repo's config (plain JSON patching — the node
/// reads the file at start, so no CLI round-trip is needed).
fn patch_config(repo: &Path, patches: Vec<(Vec<&str>, serde_json::Value)>) {
    let cfg_path = repo.join("config");
    let Ok(text) = std::fs::read_to_string(&cfg_path) else {
        return;
    };
    let Ok(mut cfg) = serde_json::from_str::<serde_json::Value>(&text) else {
        return;
    };
    for (path, value) in patches {
        let (last, parents) = path.split_last().unwrap();
        let mut node = &mut cfg;
        for key in parents {
            if !node.is_object() {
                *node = serde_json::json!({});
            }
            // IndexMut on a missing key vivifies it as Null.
            node = &mut node[*key];
        }
        if !node.is_object() && !node.is_null() {
            *node = serde_json::json!({});
        }
        node[*last] = value;
    }
    if let Ok(out) = serde_json::to_string_pretty(&cfg) {
        let _ = std::fs::write(cfg_path, out);
    }
}

/// Create the repo if missing (FFI default config, Ed25519 identity), then
/// pin the pool's config keys in <repo>/config. Replaces the old `ipfs init`
/// + `ipfs config` shell-outs; in-process nodes read this config at start.
fn ipfs_node_init(path: &Path, swarm: u16, api: u16, public: bool) {
    let p = path.to_string_lossy().to_string();
    if !path.join("config").exists() {
        let rc = if public {
            ipfs::init_repo_networked(&p)
        } else {
            ipfs::init_repo(&p)
        };
        if let Err(e) = rc {
            eprintln!("warning: ipfs init failed for {}: {e}", path.display());
            return;
        }
    }
    // Self-repair: an interrupted init/write can leave blocks/ without the
    // flatfs SHARDING marker, which makes every subsequent command fail with
    // "directory missing SHARDING file".
    let blocks = path.join("blocks");
    if blocks.is_dir() && !blocks.join("SHARDING").exists() {
        let _ = std::fs::write(
            blocks.join("SHARDING"),
            "/repo/flatfs/shard/v1/next-to-last/2\n",
        );
    }
    // Public mode listens on all interfaces (TCP + QUIC) so remote pools can
    // be dialed and hole punching has a non-loopback listener to upgrade to;
    // LAN mode stays on loopback. API and Gateway stay on loopback either way.
    let swarm_cfg = if public {
        serde_json::json!([
            format!("/ip4/0.0.0.0/tcp/{swarm}"),
            format!("/ip4/0.0.0.0/udp/{swarm}/quic-v1"),
        ])
    } else {
        serde_json::json!([format!("/ip4/127.0.0.1/tcp/{swarm}")])
    };
    let mut patches: Vec<(Vec<&str>, serde_json::Value)> = vec![
        (vec!["Pubsub", "Enabled"], true.into()),
        (vec!["Discovery", "MDNS", "Enabled"], true.into()),
        // NOTE: Swarm.EnableHolePunching + Swarm.RelayClient/Service.Enabled
        // are forced OFF here: enabling the relay stack makes core.NewNode
        // kill the process outright (silent exit 1) when constructed through
        // the FFI, while the same config works under `ipfs daemon`. Hole
        // punching only matters for --public NAT traversal; mDNS + explicit
        // connects cover the demo. The explicit false also heals repos
        // written while the keys were patched to true. Re-enable once the
        // FFI-path death is root-caused in the kubo side.
        (vec!["Swarm", "EnableHolePunching"], false.into()),
        (vec!["Swarm", "RelayClient", "Enabled"], false.into()),
        (vec!["Swarm", "RelayService", "Enabled"], false.into()),
        // Identify as a pool node on /api/v0/id and libp2p identify.
        (vec!["Version", "AgentSuffix"], AGENT_SUFFIX.into()),
        // Allow the dashboard page to query this node's API cross-origin.
        (
            vec!["API", "HTTPHeaders", "Access-Control-Allow-Origin"],
            serde_json::json!(["*"]),
        ),
        (vec!["Addresses", "Swarm"], swarm_cfg),
        (
            vec!["Addresses", "API"],
            format!("/ip4/127.0.0.1/tcp/{api}").into(),
        ),
        // No Addresses.Gateway: per-node gateways are not started under the
        // FFI (kubo_node_start_gateway wedges the API server — see
        // claim_and_start), and nothing in the demo serves gateway content
        // from pool/miner nodes.
    ];
    if public {
        // Join the broader IPFS network: default bootstrap peers + the
        // public DHT. The pool rendezvous CID (start_discovery_sidecar) is
        // only resolvable while these nodes route on the public DHT.
        patches.push((vec!["Routing", "Type"], "dht".into()));
    } else {
        // Pure LAN mode: no bootstrap, no routing (peers are connected
        // explicitly or found via mDNS).
        patches.push((vec!["Bootstrap"], serde_json::json!([])));
        patches.push((vec!["Routing", "Type"], "none".into()));
    }
    patch_config(path, patches);
}

fn ipfs_node_wait(api: u16) -> bool {
    for _ in 0..30 {
        if kubo_api(api, "/id").is_some() {
            return true;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    false
}

#[derive(Clone)]
struct MeshNode {
    name: String,
    api: u16,
    swarm: u16,
    peer: String,
    /// In-process kubo node (FFI). Dropping the last handle stops the node.
    handle: Arc<ipfs::Node>,
}

/// Claim the next workable index and start the node, retrying past indices
/// whose nodes fail to come up (port races with concurrent runs).
fn claim_and_start(
    kind: NodeKind,
    skip: &mut Vec<String>,
    locks: &mut Vec<String>,
    public: bool,
) -> Option<MeshNode> {
    let (swarm_b, api_b, _) = kind.bases();
    for _ in 0..10 {
        let i = claim_index(kind, skip)?;
        skip.push(format!("{}-{i}", kind.label()));
        let name = format!("{}-{i}", kind.label());
        // Cross-run claim lock (mkdir is atomic); steal if the owner is dead.
        let lock_dir = ipfs_home().join(".claims").join(&name);
        let _ = std::fs::create_dir_all(lock_dir.parent().unwrap());
        if std::fs::create_dir(&lock_dir).is_err() {
            let owner = std::fs::read_to_string(lock_dir.join("owner"))
                .ok()
                .and_then(|s| s.trim().parse::<u32>().ok());
            match owner {
                Some(o) if pid_alive(o) => continue,
                _ => {
                    let _ = std::fs::remove_dir_all(&lock_dir);
                    if std::fs::create_dir(&lock_dir).is_err() {
                        continue;
                    }
                }
            }
        }
        let _ = std::fs::write(
            lock_dir.join("owner"),
            std::process::id().to_string(),
        );

        let path = ipfs_home().join(&name);
        let (swarm, api) = (swarm_b + i, api_b + i);
        log::debug!("{name}: init repo {}", path.display());
        ipfs_node_init(&path, swarm, api, public);
        log::debug!("{name}: starting in-process kubo node");
        let node = match ipfs::Node::start(&path.to_string_lossy(), true) {
            Ok(n) => n,
            Err(e) => {
                let _ = std::fs::remove_dir_all(&lock_dir);
                eprintln!("{name} failed to start: {e}; trying next index");
                continue;
            }
        };
        log::debug!("{name}: binding API on 127.0.0.1:{api}");
        if node
            .start_api(&format!("/ip4/127.0.0.1/tcp/{api}"))
            .is_none()
        {
            node.stop();
            let _ = std::fs::remove_dir_all(&lock_dir);
            eprintln!("{name} API bind failed; trying next index");
            continue;
        }
        // No start_gateway: kubo_node_start_gateway wedges the API server
        // (listener accepts, HTTP never answers) and the demo serves no
        // gateway content from pool/miner nodes.
        log::debug!("{name}: waiting for API readiness");
        if ipfs_node_wait(api) {
            locks.push(name.clone());
            let peer = node.peer_id().unwrap_or_default();
            return Some(MeshNode {
                name,
                api,
                swarm,
                peer,
                handle: Arc::new(node),
            });
        }
        node.stop();
        let _ = std::fs::remove_dir_all(&lock_dir);
        eprintln!("{name} API readiness check failed; trying next index");
    }
    None
}

// ---------------------------------------------------------------------------
// Pubsub sidecars: heartbeats, topic subscriptions, mempool feed
// ---------------------------------------------------------------------------

/// The Go side keeps one process-global log buffer for all in-process nodes;
/// drain it into a single file so per-run debugging keeps working now that
/// there are no per-daemon log files.
fn start_ipfs_log_drain() {
    let path = ipfs_home().join("ipfs-nodes.log");
    std::thread::spawn(move || loop {
        let logs = ipfs::get_logs();
        if !logs.is_empty() {
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
            {
                let _ = f.write_all(logs.as_bytes());
            }
        }
        std::thread::sleep(Duration::from_secs(2));
    });
}

/// Publish a health heartbeat every 5s. Miner nodes additionally carry their
/// nonce partition and a live share count maintained in sidecar files; every
/// node embeds its BFT clock state when the time-sync sidecar is running.
fn heartbeat(name: String, node: Arc<ipfs::Node>, peer: String, chain: String) {
    let nonce_file = ipfs_home().join(format!("{name}.nonce"));
    let share_file = ipfs_home().join(format!("{name}.shares"));
    let clock_file = ipfs_home().join(format!("{name}.clock"));
    std::thread::spawn(move || loop {
        let mut extra =
            std::fs::read_to_string(&nonce_file).unwrap_or_default();
        if let Ok(shares) = std::fs::read_to_string(&share_file) {
            let n: u64 = shares.trim().parse().unwrap_or(0);
            extra.push_str(&format!(",\"shares\":{n}"));
        }
        if let Ok(clock) = std::fs::read_to_string(&clock_file) {
            let clock = clock.trim();
            if !clock.is_empty() {
                extra.push_str(&format!(",\"clock\":{clock}"));
            }
        }
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let payload = format!(
            "{{\"type\":\"health\",\"pool\":\"{name}\",\"peer\":\"{peer}\",\"proto\":\"{PROTO_ID}\",\"chain\":\"{chain}\",\"ts\":{ts}{extra}}}"
        );
        let _ = node.pubsub_publish(TOPIC_CONTROL, payload.as_bytes());
        std::thread::sleep(Duration::from_secs(5));
    });
}

/// Keep this node joined to every topic mesh. The subscriptions land in
/// `hold` and must stay alive for the node's lifetime (dropping one
/// unsubscribes).
fn subscribe_pool_topics(
    node: &ipfs::Node,
    hold: &mut Vec<ipfs::PubSubSubscription>,
) {
    for t in POOL_TOPICS {
        match node.pubsub_subscribe(t) {
            Ok(sub) => hold.push(sub),
            Err(e) => eprintln!("warning: subscribe {t} failed: {e}"),
        }
    }
}

/// (--public) Make the pool discoverable on the broader IPFS network.
/// PubSub topics are not announced in the DHT, so the well-known anchor is a
/// rendezvous CID — the CID of the bare protocol string (PROTO_ID, e.g.
/// "gnostr-pool/v1", derived from the pool-bridge crate's Cargo metadata).
/// Every node re-provides that CID every 5 minutes and connects out to the
/// other providers it finds; gossipsub takes it from there.
fn start_discovery_sidecar(api: u16, node: Arc<ipfs::Node>) {
    let cid = match node.unixfs_add_bytes(PROTO_ID.as_bytes()) {
        Ok(c) => c,
        Err(e) => {
            eprintln!(
                "warning: could not compute the rendezvous CID ({e}); public discovery off"
            );
            return;
        }
    };
    println!("public discovery: rendezvous {cid} ({PROTO_ID})");
    std::thread::spawn(move || loop {
        let _ = kubo_api(api, &format!("/routing/provide?arg={cid}"));
        if let Some(body) = kubo_api(
            api,
            &format!("/routing/findprovs?arg={cid}&num-providers=20"),
        ) {
            // kubo streams NDJSON provider records; peer IDs show up either
            // top-level or inside a "Responses" array depending on the
            // record type — take both, skip empties.
            for line in body.lines() {
                let Ok(v) = serde_json::from_str::<serde_json::Value>(line)
                else {
                    continue;
                };
                let mut ids: Vec<String> = Vec::new();
                if let Some(id) = v["ID"].as_str() {
                    ids.push(id.to_string());
                }
                if let Some(rs) = v["Responses"].as_array() {
                    for r in rs {
                        if let Some(id) = r["ID"].as_str() {
                            ids.push(id.to_string());
                        }
                    }
                }
                for id in ids {
                    if !id.is_empty() {
                        let _ = kubo_api(
                            api,
                            &format!("/swarm/connect?arg=/p2p/{id}"),
                        );
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_secs(300));
    });
}

/// Publish getmempoolinfo + the 40 newest txs on gnostr-pool/mempool/v1
/// every 2s for the dashboard's mempool tab.
fn start_mempool_feed(node: Arc<ipfs::Node>) {
    std::thread::spawn(move || loop {
        let info: Option<serde_json::Value> = btc(&["getmempoolinfo"])
            .and_then(|s| serde_json::from_str(&s).ok());
        let Some(info) = info else {
            std::thread::sleep(Duration::from_secs(5));
            continue;
        };
        let txs: serde_json::Value = btc(&["getrawmempool", "true"])
            .and_then(|s| {
                serde_json::from_str::<
                        serde_json::Map<String, serde_json::Value>,
                    >(&s)
                    .ok()
            })
            .map(|m| {
                let mut v: Vec<_> = m.into_iter().collect();
                v.sort_by_key(|(_, e)| e["time"].as_u64().unwrap_or(0));
                v.reverse();
                v.truncate(40);
                v.into_iter()
                    .map(|(txid, e)| {
                        serde_json::json!({
                            "txid": txid,
                            "vsize": e["vsize"].as_u64().unwrap_or(0),
                            "fee": e["fees"]["base"].as_f64().unwrap_or(0.0),
                            "time": e["time"].as_u64().unwrap_or(0),
                        })
                    })
                    .collect::<Vec<_>>()
            })
            .map(serde_json::Value::Array)
            .unwrap_or(serde_json::json!([]));
        let height: u64 = btc(&["getblockcount"])
            .and_then(|h| h.parse().ok())
            .unwrap_or(0);
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let payload = serde_json::json!({
            "type": "mempool",
            "height": height,
            "size": info["size"].as_u64().unwrap_or(0),
            "bytes": info["bytes"].as_u64().unwrap_or(0),
            "usage": info["usage"].as_u64().unwrap_or(0),
            "total_fee": info["total_fee"].as_f64().unwrap_or(0.0),
            "min_fee": info["mempoolminfee"].as_f64().unwrap_or(0.0),
            "txs": txs,
            "ts": ts,
        });
        let _ =
            node.pubsub_publish(TOPIC_MEMPOOL, payload.to_string().as_bytes());
        std::thread::sleep(Duration::from_secs(2));
    });
    println!("mempool feed: publishing {TOPIC_MEMPOOL} every 2s");
}

/// Publish the current block template — what the miners are mining right
/// now — on gnostr-pool/templates/v1 every 2s for the dashboard's local tab.
fn start_template_feed(node: Arc<ipfs::Node>) {
    std::thread::spawn(move || loop {
        let tpl: Option<serde_json::Value> =
            btc(&["getblocktemplate", "{\"rules\":[\"segwit\"]}"])
                .and_then(|s| serde_json::from_str(&s).ok());
        let Some(tpl) = tpl else {
            std::thread::sleep(Duration::from_secs(5));
            continue;
        };
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let payload = serde_json::json!({
            "type": "template",
            "height": tpl["height"].as_u64().unwrap_or(0),
            "prev_hash": tpl["previousblockhash"].as_str().unwrap_or(""),
            "bits": tpl["bits"].as_str().unwrap_or(""),
            "target": tpl["target"].as_str().unwrap_or(""),
            "curtime": tpl["curtime"].as_u64().unwrap_or(0),
            "coinbase_value": tpl["coinbasevalue"].as_u64().unwrap_or(0),
            "tx_count": tpl["transactions"]
                .as_array()
                .map(|t| t.len())
                .unwrap_or(0),
            "ts": ts,
        });
        let _ = node
            .pubsub_publish(TOPIC_TEMPLATES, payload.to_string().as_bytes());
        std::thread::sleep(Duration::from_secs(2));
    });
    println!("template feed: publishing {TOPIC_TEMPLATES} every 2s");
}

/// Launch the BFT time-sync sidecar for a node: samples peer heartbeats on
/// the control topic, runs the Marzullo/BFT consensus, and writes the clock
/// state to `$IPFS_HOME/<name>.clock` for the heartbeat to embed.
fn start_time_sync(node: &MeshNode) {
    #[cfg(debug_assertions)]
    {
        // Build once (no-op after the first call) in debug mode.
        let _ = Command::new("cargo")
            .args(["build", "--bin", "gnostr-time-sync"])
            .current_dir(root())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }

    // Resolve binary path based on configuration profile
    #[cfg(debug_assertions)]
    let bin = target_dir(root()).join("debug/gnostr-time-sync");

    #[cfg(not(debug_assertions))]
    let bin = {
        // Detect system-installed gnostr-time-sync via 'which' in release mode
        match Command::new("which").arg("gnostr-time-sync").output() {
            Ok(output) if output.status.success() => {
                let path_str = String::from_utf8_lossy(&output.stdout).trim().to_string();
                PathBuf::from(path_str)
            }
            _ => PathBuf::from("gnostr-time-sync"),
        }
    };
    if !bin.exists() {
        eprintln!(
            "warning: gnostr-time-sync not built; node runs on system time."
        );
        return;
    }
    let logf = match std::fs::File::create(
        ipfs_home().join(format!("{}.clock.log", node.name)),
    ) {
        Ok(f) => f,
        Err(_) => return,
    };
    match Command::new(bin)
        .args([
            "--api",
            &node.api.to_string(),
            "--name",
            &node.name,
            "--peer",
            &node.peer,
            "--clock-file",
            &ipfs_home()
                .join(format!("{}.clock", node.name))
                .to_string_lossy(),
        ])
        .stdout(logf.try_clone().unwrap())
        .stderr(logf)
        .spawn()
    {
        Ok(child) => {
            track(&child);
        }
        Err(e) => eprintln!(
            "warning: could not start time sync for {}: {e}",
            node.name
        ),
    }
}

/// Launch the pool-verified hash-rate sidecar (docs/
/// DECENTRALIZED_MINING_STRATEGY.md) for a node. The node name is the role:
/// `miner-N` measures its hash rate (BFT-timed windows + share grinding),
/// `pool-N` verifies every miner's shares and attests `hashrate-score`s on
/// the control topic that the dashboard renders as pool-verified H/s.
/// Consensus time comes from the time-sync sidecar's clock file, so
/// start_hashrate must be called after start_time_sync.
fn start_hashrate(node: &MeshNode) {
    let _ = Command::new("cargo")
        .args(["build", "--bin", "gnostr-hashrate"])
        .current_dir(root())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let bin = target_dir(root()).join("debug/gnostr-hashrate");
    if !bin.exists() {
        eprintln!(
            "warning: gnostr-hashrate not built; node has no verified H/s"
        );
        return;
    }
    let logf = match std::fs::File::create(
        ipfs_home().join(format!("{}.hashrate.log", node.name)),
    ) {
        Ok(f) => f,
        Err(_) => return,
    };
    match Command::new(bin)
        .args([
            "--api",
            &node.api.to_string(),
            "--name",
            &node.name,
            "--peer",
            &node.peer,
            "--clock-file",
            &ipfs_home()
                .join(format!("{}.clock", node.name))
                .to_string_lossy(),
        ])
        .args(if DEBUG_QUORUM.load(Ordering::Relaxed) {
            [
                "--share-bits",
                "16",
                "--window-secs",
                "4",
                "--lead-secs",
                "1",
                "--grace-secs",
                "1",
            ]
            .as_slice()
        } else {
            [""; 0].as_slice()
        })
        .stdout(logf.try_clone().unwrap())
        .stderr(logf)
        .spawn()
    {
        Ok(child) => {
            track(&child);
        }
        Err(e) => eprintln!(
            "warning: could not start hash-rate sidecar for {}: {e}",
            node.name
        ),
    }
}

/// Aggregate the pools' verified hashrate-scores (their `<pool>.scores`
/// sidecar files) into the coinbase split the pool server reads (docs/
/// DECENTRALIZED_MINING_STRATEGY.md): each miner's weight is its median
/// verified H/s across pools over the total. Miners without a fresh score
/// (nothing verified in the last 3 minutes) or without a reward-account
/// address are not paid; when nobody is eligible the split file is removed
/// and the pool pays the single configured address again.
fn start_reward_split(pool_names: Vec<String>) {
    if pool_names.is_empty() {
        return;
    }
    let debug = DEBUG_QUORUM.load(Ordering::Relaxed);
    let stale_after = if debug { 60.0 } else { 180.0 };
    let interval = if debug { 2 } else { 10 };
    std::thread::spawn(move || {
        let mut last_summary = String::new();
        let mut first_score_at: Option<f64> = None;
        loop {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs_f64();

            // Verified rates per miner, one entry per pool's attestation.
            let mut by_miner: std::collections::HashMap<String, Vec<f64>> =
                std::collections::HashMap::new();
            for p in &pool_names {
                let Ok(text) =
                    std::fs::read_to_string(ipfs_home().join(format!("{p}.scores")))
                else {
                    continue;
                };
                let Ok(v) = serde_json::from_str::<serde_json::Value>(&text)
                else {
                    continue;
                };
                let Some(entries) = v.as_object() else {
                    continue;
                };
                for (miner, e) in entries {
                    let (Some(hr), Some(ts)) =
                        (e["hashrate"].as_f64(), e["ts"].as_f64())
                    else {
                        continue;
                    };
                    if now - ts > stale_after {
                        continue;
                    }
                    by_miner.entry(miner.clone()).or_default().push(hr);
                }
            }

            // Miner name -> reward-account address (created at spin-up).
            let accounts: std::collections::HashMap<String, String> =
                std::fs::read_to_string(
                    ipfs_home().join("reward-accounts.json"),
                )
                .ok()
                .and_then(|t| serde_json::from_str(&t).ok())
                .unwrap_or_default();

            // Debug quorum: once the first miner is verified, hold the
            // announcement until EVERY miner with a reward account has a
            // fresh score — up to 45s more (a few measurement rounds) —
            // so the single announced split is the full quorum, not
            // whoever happened to attest first. Anchored to the first
            // score, not to aggregator start (mesh boot takes most of
            // the lead time).
            let complete = accounts.is_empty()
                || accounts.keys().all(|m| by_miner.contains_key(m));
            if !complete && last_summary.is_empty() {
                let first = *first_score_at.get_or_insert(now);
                if !debug || now - first < 45.0 {
                    std::thread::sleep(Duration::from_secs(interval));
                    continue;
                }
            }
            if complete {
                first_score_at = None;
            }

            let mut rates: Vec<(String, String, f64)> = Vec::new();
            let mut total = 0.0f64;
            for (miner, mut hrs) in by_miner {
                hrs.sort_by(f64::total_cmp);
                let mid = hrs.len() / 2;
                let median = if hrs.len() % 2 == 1 {
                    hrs[mid]
                } else {
                    (hrs[mid - 1] + hrs[mid]) / 2.0
                };
                if median <= 0.0 {
                    continue;
                }
                let Some(addr) = accounts.get(&miner) else {
                    continue;
                };
                total += median;
                rates.push((miner, addr.clone(), median));
            }

            let path = coinbase_outputs_path();
            if total <= 0.0 || rates.is_empty() {
                let _ = std::fs::remove_file(&path);
            } else {
                // Sort by miner name so the printed summary is stable across
                // rounds (HashMap iteration order would flip it constantly).
                rates.sort_by(|a, b| a.0.cmp(&b.0));
                let outputs: Vec<_> = rates
                    .iter()
                    .map(|(m, a, r)| {
                        serde_json::json!({
                            "miner": m,
                            "address": a,
                            "weight": r / total,
                        })
                    })
                    .collect();
                let body =
                    serde_json::json!({ "updated": now, "outputs": outputs });
                if let Ok(text) = serde_json::to_string_pretty(&body) {
                    // The Template Provider only emits SetNewPrevHash on tip
                    // changes; during the hold nobody mined, so the tip is
                    // frozen and the pool's channels would sit in
                    // ChainTipNotSet forever. Mine ONE kick block so the TP
                    // emits a fresh activation and mining can start.
                    let first_split = std::fs::metadata(&path).is_err();
                    if std::fs::write(&path, text).is_ok() && first_split {
                        let _ = btc(&[
                            "generatetoaddress",
                            "1",
                            REGTEST_PAYOUT_ADDR,
                        ]);
                        println!("quorum verified: kick block mined, templates resume");
                    }
                }
                let summary = rates
                    .iter()
                    .map(|(m, _, r)| format!("{m}={:.1}%", 100.0 * r / total))
                    .collect::<Vec<_>>()
                    .join(" ");
                let changed = summary != last_summary;
                // Debug quorum: fluctuating 4s-window scores would spam a
                // new line every aggregation — announce the split once.
                if changed && (!debug || last_summary.is_empty()) {
                    println!("reward split: {summary}");
                }
                if changed {
                    last_summary = summary;
                }
            }
            std::thread::sleep(Duration::from_secs(interval));
        }
    });
}

// ---------------------------------------------------------------------------
// Swarm connect / peer resolution
// ---------------------------------------------------------------------------

fn connect_node(api: u16, addr: &str) -> bool {
    for _ in 0..3 {
        if kubo_api(api, &format!("/swarm/connect?arg={addr}")).is_some() {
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
        if kubo_api(api, &format!("/swarm/connect?arg={cand}")).is_some() {
            return Some(cand);
        }
    }
    for p in (MINER_SWARM_BASE + 1)..=(MINER_SWARM_BASE + MINER_MAX_INDEX) {
        let cand = format!("/ip4/127.0.0.1/tcp/{p}/p2p/{target}");
        if kubo_api(api, &format!("/swarm/connect?arg={cand}")).is_some() {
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
        if std::fs::metadata(coinbase_outputs_path()).is_ok() {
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

/// The consensus-split coinbase outputs the pool server reads (env
/// `PLEBLOTTERY_COINBASE_OUTPUTS`): rewritten from the pools' verified
/// hashrate-scores by `start_reward_split`. Runtime state, so it lives in
/// ipfs_home() next to the scores files it aggregates — never in the
/// pleblottery source tree.
fn coinbase_outputs_path() -> PathBuf {
    ipfs_home().join("coinbase-outputs.json")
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
        coinbase_outputs_path().to_string_lossy().into_owned(),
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
    let bin = target_dir(&root().join("pleblottery"))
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
        ok = run(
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
        let h: u64 = run(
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
            let bin = target_dir(&miner_dir).join("debug/cpu_miner_sv2");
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
    if kubo_api(DASHBOARD_PORT, "/id").is_some() {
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
    let bin = target_dir(root()).join("debug/gnostr-pool-dashboard");
    if !bin.exists() {
        eprintln!("warning: dashboard binary not built; skipping dashboard.");
        return;
    }
    let repo = ipfs_home().join("dashboard");
    // Existing dashboard repos predate the suffix baked into the example's
    // init config; set it here when present.
    if repo.join("config").exists() {
        patch_config(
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
            if ipfs_node_wait(DASHBOARD_PORT) {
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
    let gaps_toml = match gaps_spec.map(gaps_to_toml) {
        Some(Ok(g)) => Some(g),
        Some(Err(e)) => {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
        None => None,
    };
    let delay_ms = match args.delay.as_deref().map(delay_to_ms) {
        Some(Ok(d)) => Some(d),
        Some(Err(e)) => {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
        None => None,
    };

    // Kill everything we spawned on Ctrl-C / SIGTERM.
    ctrlc::set_handler(move || {
        let pids = pids().lock().unwrap().clone();
        kill_all(&pids);
        std::process::exit(130);
    })
    .expect("failed to install signal handler");

    if args.clean {
        clean_regtest_state();
    }

    let btc_node = ensure_chain_node();
    let _wallet_ok = start_wallet_sidecar(&btc_node.chain);
    start_tx_spam(args.tx_spam, &btc_node.chain);
    if args.gui {
        start_gui();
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
        reap_orphans();
        start_ipfs_log_drain();
        let Some(node) = claim_and_start(
            NodeKind::Miner,
            &mut skip,
            &mut locks,
            args.public,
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
        ensure_reward_accounts(&[node.name.clone()], args.gui);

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
        subscribe_pool_topics(&node.handle, &mut subs);
        start_time_sync(&node);
        // This miner measures its hash rate for the mesh's pools.
        start_hashrate(&node);
        heartbeat(
            node.name.clone(),
            node.handle.clone(),
            node.peer.clone(),
            btc_node.chain.clone(),
        );
        if args.public {
            start_discovery_sidecar(node.api, node.handle.clone());
        }
        start_mempool_feed(node.handle.clone());
        start_template_feed(node.handle.clone());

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
        reap_orphans();
        start_ipfs_log_drain();
        for _ in 0..pools {
            let Some(node) = claim_and_start(
                NodeKind::Pool,
                &mut skip,
                &mut locks,
                args.public,
            ) else {
                eprintln!("error: could not start a pool node");
                std::process::exit(1);
            };
            nodes.push(node);
        }
        // One mesh node per declared miner — --miners N really runs N miners.
        for _ in 0..args.miners {
            let Some(node) = claim_and_start(
                NodeKind::Miner,
                &mut skip,
                &mut locks,
                args.public,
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
        ensure_reward_accounts(
            &miner_nodes.iter().map(|n| n.name.clone()).collect::<Vec<_>>(),
            args.gui,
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
            subscribe_pool_topics(&n.handle, &mut subs);
        }
        for n in &all {
            start_time_sync(n);
            // Pool-verified hash rate: miners measure in BFT-timed windows;
            // pools verify and attest (docs/DECENTRALIZED_MINING_STRATEGY.md).
            start_hashrate(n);
            heartbeat(
                n.name.clone(),
                n.handle.clone(),
                n.peer.clone(),
                btc_node.chain.clone(),
            );
            if args.public {
                start_discovery_sidecar(n.api, n.handle.clone());
            }
        }
        // Consensus-driven coinbase split: every pool's verified scores
        // become the miner weights in the pool server's coinbase.
        start_reward_split(
            nodes.iter().map(|n| n.name.clone()).collect::<Vec<_>>(),
        );
        start_mempool_feed(nodes[0].handle.clone());
        start_template_feed(nodes[0].handle.clone());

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
