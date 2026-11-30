//! pleblottery pool server launcher + Template Provider peering.
//!
//! Extracted from `gnostr-pool-orchestrator`. Builds the pool server, injects
//! the consensus coinbase split and an optional payout override via a
//! generated config copy (the committed config.toml stays untouched), tracks
//! the real process, and waits for the sv2 listen line. `peer_tp_bitcoind`
//! syncs the TP's private bitcoind onto the main chain so pool blocks land
//! where the miner wallet watches.

use crate::chain::{self, btc};
use crate::child_reaper::{pid_alive, track};
use crate::util;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::Duration;

fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

/// The orchestrator keeps the pool server log at the checkout root.
fn log_path() -> PathBuf {
    root().join("pool_server.log")
}

/// The sv2 downstream listen port the pool server binds (pleblottery
/// `config.toml` `listening_port = 3333`). The orchestrator's listener
/// watchdog probes this; a copy here avoids importing pleblottery's
/// config parser for one constant — keep the two in sync.
pub const SV2_LISTEN_PORT: u16 = 3333;

/// User-facing heartbeat: the run goes quiet after the boot logs while the
/// pool holds for the quorum and then mines. Print one line every 10s so
/// the terminal shows what is happening: a SYNC line while the chain node
/// is in IBD or trailing its header tip (both nodes' blocks/headers and
/// the sidecar's peer count), then awaiting-verification, then mining at
/// some height with the verified split live. The tip hash is included
/// IN FULL so the height is provably live (a new block changes both).
pub fn start_mining_status(ipfs_home: PathBuf) {
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_secs(10));
        // getblockcount alone reads like a lie on a headers-first node:
        // during IBD the connected tip trails the header tip by days
        // (the designer's "mining height isn't correct" report — the
        // number was the connected tip, the synced sidecar was at
        // 333k). Show both whenever they differ.
        let info = btc(&["getblockchaininfo"]);
        let height_of = |key: &str| {
            info.as_deref()
                .and_then(|s| {
                    serde_json::from_str::<serde_json::Value>(s).ok()
                })
                .and_then(|v| v[key].as_u64())
        };
        let blocks = height_of("blocks").unwrap_or_default();
        let headers = height_of("headers").unwrap_or(blocks);
        let ibd = info
            .as_deref()
            .and_then(|s| {
                serde_json::from_str::<serde_json::Value>(s).ok()
            })
            .and_then(|v| v["initialblockdownload"].as_bool())
            .unwrap_or(false);
        let tip = btc(&["getbestblockhash"]).unwrap_or_default();
        // While the chain node syncs, the heartbeat is a SYNC line:
        // both nodes' blocks/headers and the sidecar's peer count, so
        // the climb is visible from the orchestrator terminal instead
        // of tailing two debug.logs (the designer's ask). Core's own
        // per-block UpdateTip lines stay in data-wallet/<chain>/
        // debug.log; rbitcoin's chunk lines follow --logging via
        // --log-level in rbitcoin-node.log.
        if ibd || headers > blocks {
            let side = chain::wbtc(None, &["getblockchaininfo"]);
            let side_of = |key: &str| {
                side.as_deref()
                    .and_then(|s| {
                        serde_json::from_str::<serde_json::Value>(s).ok()
                    })
                    .and_then(|v| v[key].as_u64())
            };
            let side_blocks = side_of("blocks").unwrap_or_default();
            let side_headers = side_of("headers").unwrap_or(side_blocks);
            let peers = chain::wbtc(None, &["getconnectioncount"])
                .and_then(|s| s.trim().parse::<u64>().ok())
                .unwrap_or(0);
            println!(
                "syncing: chain node {blocks} blocks / {headers} headers \
                 (tip {tip}) ← sidecar {side_blocks} blocks / \
                 {side_headers} headers ({peers} peers)"
            );
            continue;
        }
        let height = format!("{blocks}");
        let split = std::fs::metadata(chain::coinbase_outputs_path(&ipfs_home))
            .is_ok()
            .then(|| {
                std::fs::read_to_string(chain::coinbase_outputs_path(
                    &ipfs_home,
                ))
                .ok()
                .and_then(|t| {
                    serde_json::from_str::<serde_json::Value>(&t).ok()
                })
                .and_then(|v| v["total_hashrate"].as_f64())
                .map(crate::util::human_hashrate)
            })
            .flatten();
        // The network the chain node follows, for scale: our verified
        // quorum vs the whole testnet5 hashpower (rbitcoin implements
        // getnetworkhashps from the difficulty).
        let network_hr = btc(&["getnetworkhashps"])
            .and_then(|h| h.parse::<f64>().ok())
            .map(crate::util::human_hashrate);
        if split.is_some() {
            println!(
                "mining: height {height} (tip {tip}), verified split live — quorum {} (network {}) — coinbase pays miner-1..miner-N",
                split.as_deref().unwrap_or("unknown"),
                network_hr.as_deref().unwrap_or("unknown"),
            );
        } else {
            println!(
                "awaiting quorum: height {height} (tip {tip}) — pool holds, no mining until verified (network {})",
                network_hr.as_deref().unwrap_or("unknown"),
            );
        }
    });
}

/// Launch pool_server (built first, then exec'ed directly so we track the
/// real process), paying rewards to `payout_addr` when given. Blocks until
/// the pool accepts sv2 connections.
///
/// Priority policy (keep in sync with cpu_miner::start_cpu_miner,
/// chain::start_gui, sidecars::start_hashrate): the pool server
/// deliberately runs at NORMAL priority — it is on the share/template
/// latency path (miners submit sv2 shares to it), so it must not be
/// descheduled under contention. Only pure-burn work (CPU miners, grinding
/// workers) and UI chrome (the Qt node) run niced.
pub fn start_pool_server(
    payout_addr: Option<&str>,
    first_pool_api: Option<u16>,
    shares_topic: &str,
    ipfs_home: &Path,
    debug_quorum: bool,
) -> Result<Child, String> {
    let pool_conf = root().join("pleblottery/config.toml");
    let mut envs: Vec<(String, String)> = Vec::new();
    if let Some(api) = first_pool_api {
        envs.push(("PLEBLOTTERY_IPFS_API".into(), format!("127.0.0.1:{api}")));
    }
    // The share DAG collects share announcements from the pool node's pubsub;
    // the orchestrator passes its (possibly chain-scoped) shares topic so the
    // collector follows the mesh this server belongs to.
    envs.push(("PLEBLOTTERY_SHARES_TOPIC".into(), shares_topic.into()));
    // Consensus-split coinbase: start_reward_split rewrites this file from
    // the pools' verified hashrate-scores; the pool server re-reads it on
    // every template, so the split follows new attestations without a
    // restart. A missing file means the single configured payout address.
    envs.push((
        "PLEBLOTTERY_COINBASE_OUTPUTS".into(),
        chain::coinbase_outputs_path(ipfs_home)
            .to_string_lossy()
            .into_owned(),
    ));
    if debug_quorum {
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
    util::log_sidecar_version("sidecar gnostr-pool-server", &bin, "-V");
    let logf = std::fs::File::create(log_path()).map_err(|e| {
        format!("could not create {}: {e}", log_path().display())
    })?;
    let mut cmd = Command::new(&bin);
    cmd.current_dir(root().join("pleblottery"))
        .stdout(
            logf.try_clone().map_err(|e| {
                format!("could not duplicate log file handle: {e}")
            })?,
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
pub fn peer_tp_bitcoind(p2p_port: u16) {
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
