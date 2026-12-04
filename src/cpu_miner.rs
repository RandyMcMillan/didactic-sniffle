//! Foreground CPU miner launcher: resolve (or debug-build) the sv2 cpu
//! miner binary, inject the nonce partition / gaps / duty-cycle knobs via
//! env vars and a generated config copy, track the process, and forward its
//! output while counting submitted shares into the heartbeat sidecar file.
//!
//! Extracted from `gnostr-pool-orchestrator`.

use crate::child_reaper::track;
use crate::util;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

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
            let bin = match Command::new("which").arg("cpu_miner_sv2").output()
            {
                Ok(output) if output.status.success() => {
                    let path_str = String::from_utf8_lossy(&output.stdout)
                        .trim()
                        .to_string();
                    PathBuf::from(path_str)
                }
                _ => PathBuf::from("cpu_miner_sv2"),
            };
            return bin.exists().then_some(bin);
        }
    })
    .clone()
}

#[allow(clippy::too_many_arguments)]
pub fn start_cpu_miner(
    miner_name: &str,
    miner_api: u16,
    nonce_start: u32,
    miners_total: u32,
    gaps_toml: Option<&str>,
    cpu_percent: u64,
    delay_ms: Option<&str>,
    shares_topic: &str,
    ipfs_home: &Path,
    pool_endpoint: Option<&str>,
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

    crate::util::log_sidecar_version(
        &format!("sidecar cpu_miner_sv2 ({miner_name})"),
        &binary_path,
        "-V",
    );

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
    let nonce_file = ipfs_home.join(format!("{miner_name}.nonce"));
    let share_file = ipfs_home.join(format!("{miner_name}.shares"));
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
    // Priority policy (keep in sync with chain::start_gui and
    // sidecars::start_hashrate): mining is pure brute force — zero latency
    // sensitivity — so it runs niced (nice -n 10 on unix). Under CPU
    // contention the scheduler serves the quorum pipeline (hashrate
    // verification, time sync, heartbeats) and the share/template path
    // (pool server, TP bitcoinds) first; mining eats only idle cycles.
    // Without this, 5 miners at --cpu-percent 33 oversubscribe every core
    // and the pool holds at "awaiting quorum" forever.
    let mut cmd = if cfg!(unix) {
        let mut c = Command::new("nice");
        c.arg("-n").arg("10").arg(&binary_path);
        c
    } else {
        Command::new(&binary_path)
    };
    cmd.arg("-c")
        .arg(&conf_path)
        .current_dir(&miner_dir)
        // Extended channels carry the anchor-nonce carve (E3.5): the
        // extranonce's last 8 bytes are the delegated anchor nonce. One
        // channel per miner; standard jobs are not requested.
        .env("CPU_MINER__N_STANDARD_CHANNELS", "0")
        .env("CPU_MINER__N_EXTENDED_CHANNELS", "1")
        .env("CPU_MINER__REQUIRES_STANDARD_JOBS", "false")
        // The pool's web API serves the current delegation (E3.5a); the
        // port is pleblottery/config.toml [web_config] listening_port.
        // Both this and the SV2 upstream default to loopback, which only
        // works co-located with the pool — --pool-endpoint rewrites them
        // for a miner on another machine (or pointed at a tunnel).
        .env(
            "CPU_MINER__DELEGATION_URL",
            match pool_endpoint {
                Some(host) => {
                    format!("http://{host}:1337/api/delegation")
                }
                None => "http://127.0.0.1:1337/api/delegation".to_string(),
            },
        )
        // Demo observability (E3.6): a CPU miner wraps a wide nonce space
        // far slower than the block cadence, so re-root the anchor on a
        // schedule instead of waiting for a wrap. Under contention the
        // per-miner CPU rate is a few hundred H/s, so ~500 hashes is a
        // couple of seconds — a re-root fires well within one job window.
        // Real mining leaves this 0 (wrap-only).
        .env("CPU_MINER__ANCHOR_REROOT_HASHES", "500")
        .env("CPU_MINER__CPU_USAGE_PERCENT", cpu_percent.to_string())
        .env("CPU_MINER__NONCE_START", nonce_start.to_string())
        .env("CPU_MINER__NONCE_STRIDE", miners_total.to_string())
        .env("CPU_MINER__IPFS_API", format!("127.0.0.1:{miner_api}"))
        .env("CPU_MINER__MINER_ID", miner_name)
        .env("CPU_MINER__SHARES_TOPIC", shares_topic)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    if let Some(d) = delay_ms {
        cmd.env("CPU_MINER__HASH_DELAY_MS", d);
    }
    if let Some(host) = pool_endpoint {
        cmd.env(
            "CPU_MINER__SERVER_ADDR",
            format!("{host}:{}", crate::pool_server::SV2_LISTEN_PORT),
        );
    }

    let mut child = cmd
        .spawn()
        .expect("failed to start cpu miner binary directly");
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
