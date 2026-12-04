//! Small process/net helpers and CLI spec parsers shared by the
//! orchestrator-side binaries. Extracted from `gnostr-pool-orchestrator`.

use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// Run a command to completion; return trimmed stdout on success.
pub fn run(cmd: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(cmd).args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Like [`run`], but the failure carries the exit status and stderr —
/// the difference between "connection refused", "HTTP 500: wallet is
/// rescanning", and "timed out" is the whole diagnosis, and `run`'s
/// bare None made the demo loop guess.
pub fn run_diagnosed(cmd: &str, args: &[&str]) -> Result<String, String> {
    let out = Command::new(cmd)
        .args(args)
        .output()
        .map_err(|e| format!("spawn {cmd}: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "{cmd} exited {}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Print one `<name>: <version>` line for a sidecar binary we are about to
/// spawn, so every run's log (and the dashboard of what a smoke actually
/// exercised) records exactly which build of each sidecar took part. The
/// sidecar's own stdout goes to a log file; this line goes to the
/// orchestrator's stdout unconditionally — it is diagnostics, not chatter, so
/// there is no quiet flag. `version_flag` is usually "-V"; bitcoin-qt wants
/// "-version". A sidecar that cannot answer is reported as such rather than
/// silently skipped — a missing version line means either the binary is
/// stale (pre-version-stamp) or the flag drifted, both worth knowing.
pub fn log_sidecar_version(name: &str, bin: &Path, version_flag: &str) {
    let reported = Command::new(bin)
        .arg(version_flag)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .next()
                .unwrap_or("")
                .trim()
                .to_string()
        });
    match reported {
        Some(v) if !v.is_empty() => println!("{name}: {v}"),
        _ => println!("{name}: (no version output from `{version_flag}`)"),
    }
}

/// Human-readable hashrate: 950 H/s, 12.4 KH/s, 1.1 MH/s, …
/// The width log lines wrap at: the terminal's, capped at the repo's
/// 80-column rule, floored at 40 so a pathologically narrow terminal
/// does not shred messages. Detected via TIOCGWINSZ on stderr (the
/// logger writes there); COLUMNS and then 80 when detection fails.
pub fn log_wrap_width() -> usize {
    let detected = {
        #[repr(C)]
        struct Winsize {
            row: u16,
            col: u16,
            xpixel: u16,
            ypixel: u16,
        }
        let mut ws = Winsize { row: 0, col: 0, xpixel: 0, ypixel: 0 };
        // SAFETY: TIOCGWINSZ writes a winsize into the provided pointer;
        // fd 2 is always valid to query (failure leaves ws untouched).
        let rc = unsafe {
            libc::ioctl(2, libc::TIOCGWINSZ, &mut ws as *mut Winsize)
        };
        if rc == 0 && ws.col > 0 {
            Some(usize::from(ws.col))
        } else {
            std::env::var("COLUMNS").ok().and_then(|c| c.parse().ok())
        }
    };
    detected.unwrap_or(80).clamp(40, 80)
}

/// Greedy word-wrap for log lines: breaks at spaces, indents
/// continuation lines `indent` spaces (aligning under the message
/// start), and NEVER splits a token — an identifier longer than the
/// available width stays whole on its own line (a hash broken across
/// lines breaks copy-paste; overflow beats elision). Pure for testing.
pub fn wrap_log_line(text: &str, indent: usize, width: usize) -> String {
    let avail = width.saturating_sub(indent).max(16);
    let mut out = String::new();
    let mut col = 0usize;
    for word in text.split(' ') {
        let wlen = word.chars().count();
        if col > 0 && col + 1 + wlen > avail {
            out.push('\n');
            out.push_str(&" ".repeat(indent));
            out.push_str(word);
            col = wlen;
        } else {
            if col > 0 {
                out.push(' ');
                col += 1;
            }
            out.push_str(word);
            col += wlen;
        }
    }
    out
}

pub fn human_hashrate(hps: f64) -> String {
    if hps >= 1e12 {
        format!("{:.2} TH/s", hps / 1e12)
    } else if hps >= 1e9 {
        format!("{:.2} GH/s", hps / 1e9)
    } else if hps >= 1e6 {
        format!("{:.2} MH/s", hps / 1e6)
    } else if hps >= 1e3 {
        format!("{:.1} KH/s", hps / 1e3)
    } else {
        format!("{hps:.0} H/s")
    }
}

/// True when something is already listening on loopback `port`.
pub fn port_in_use(port: u16) -> bool {
    TcpStream::connect_timeout(
        &([127, 0, 0, 1], port).into(),
        Duration::from_millis(200),
    )
    .is_ok()
}

/// Normalize a `--gaps` spec ("a-b,c-d" or the literal "example") into the
/// TOML array form the miner config wants: "[[a, b], [c, d]]".
pub fn gaps_to_toml(spec: &str) -> Result<String, String> {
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

/// `--delay` accepts a bare millisecond count, a 250ms form, or (fractional)
/// seconds; normalize to milliseconds for CPU_MINER__HASH_DELAY_MS.
pub fn delay_to_ms(spec: &str) -> Result<String, String> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gaps_example_preset_expands() {
        assert_eq!(
            gaps_to_toml("example").unwrap(),
            "[[1500000000, 2000000000], [2500000000, 3000000000], [3500000000, 4000000000]]"
        );
    }

    #[test]
    fn gaps_parses_custom_ranges() {
        assert_eq!(gaps_to_toml("1-2,3-4").unwrap(), "[[1, 2], [3, 4]]");
        assert!(gaps_to_toml("5-2").is_err()); // start >= end
        assert!(gaps_to_toml("0-4294967296").is_err()); // > u32::MAX
        assert!(gaps_to_toml("abc").is_err());
        assert!(gaps_to_toml("1").is_err()); // no dash
    }

    #[test]
    fn delay_forms_normalize() {
        assert_eq!(delay_to_ms("250").unwrap(), "250");
        assert_eq!(delay_to_ms("250ms").unwrap(), "250");
        assert_eq!(delay_to_ms("2s").unwrap(), "2000");
        assert_eq!(delay_to_ms("1.5s").unwrap(), "1500");
        assert!(delay_to_ms("fast").is_err());
        assert!(delay_to_ms("").is_err());
    }

    #[test]
    fn run_captures_stdout() {
        assert_eq!(run("echo", &["hello"]).unwrap(), "hello");
        assert!(run("false", &[]).is_none());
    }

    #[test]
    fn sidecar_version_reporting() {
        // A binary that answers the flag: the helper must not panic and
        // must surface its first output line (goes to stdout).
        log_sidecar_version("test echo", Path::new("/bin/echo"), "-V");
        // A binary that exits nonzero on the flag: the fallthrough branch
        // ("no version output") must also not panic.
        log_sidecar_version("test false", Path::new("/bin/false"), "-V");
        // A path that does not exist at all.
        log_sidecar_version(
            "test missing",
            Path::new("/nonexistent/sidecar"),
            "-V",
        );
    }

    #[test]
    fn node_ident_fingerprint_shortens_peer() {
        use sha2::{Digest, Sha256};
        let peer = "12D3KooWMR2JQkyMZXb1qcJLQPMUxAmEcDjAFEjoNVfk4bTqpij6";
        let expect: String = Sha256::digest(peer.as_bytes())
            .iter()
            .take(4)
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(short_peer(peer), expect);
        assert_eq!(node_ident("pool-1", peer), format!("pool-1@{expect}"));
        // distinct peers -> distinct fingerprints, and no raw prefix leak:
        // every Ed25519 peer id starts with the same base58 header.
        let other = "12D3KooWAjSZS1PLs4R6GCpLjxdMza8yXHJqXB61U8T6FMUsyaQw";
        assert_ne!(short_peer(peer), short_peer(other));
        assert!(!short_peer(peer).starts_with("12D3KooW"));
        // empty input still yields a stable fingerprint
        assert_eq!(node_ident("pool-1", ""), "pool-1@e3b0c442");
    }
}

/// A cargo binary that works even under a stripped PATH (nohup,
/// systemd, non-login ssh — observed on a droplet where the bare
/// spawn failed and surfaced as a misleading "rbitcoin-node
/// unavailable"): $CARGO, then `cargo` on PATH, then the standard
/// rustup shim location, else the bare name so the spawn error can
/// still name what was tried.
pub fn cargo_bin() -> String {
    if let Ok(c) = std::env::var("CARGO") {
        if !c.is_empty() && Path::new(&c).is_file() {
            return c;
        }
    }
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let c = dir.join("cargo");
            if c.is_file() {
                return c.to_string_lossy().to_string();
            }
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        let c = PathBuf::from(home).join(".cargo/bin/cargo");
        if c.is_file() {
            return c.to_string_lossy().to_string();
        }
    }
    "cargo".to_string()
}

/// Cargo's target directory for builds run in `dir`. Resolved via
/// `cargo metadata` so CARGO_TARGET_DIR and ~/.cargo/config.toml target-dir
/// overrides (e.g. a shared cache) are honored; falls back to <dir>/target.
pub fn target_dir(dir: &Path) -> PathBuf {
    let resolved = Command::new(cargo_bin())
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

/// Short fingerprint of a libp2p peer ID: the first 8 hex characters of its
/// SHA-256. A plain prefix truncation does NOT work — Ed25519 peer IDs all
/// share the same base58 multihash header (12D3KooW…), so the first
/// characters collide for every node. The hash is uniform across key types,
/// and anyone holding the peer ID can re-verify it, so the fingerprint
/// inherits the peer ID's self-verifying trust.
pub fn short_peer(peer: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(peer.as_bytes());
    digest.iter().take(4).map(|b| format!("{b:02x}")).collect()
}

/// A node's mesh-visible identity: `<name>@<short peer fingerprint>`, e.g.
/// `pool-1@AbCdEf12`. Names alone collide the moment two machines both boot
/// a `pool-1`; the fingerprint makes every node identifiable in heartbeats,
/// logs, and the dashboard with zero coordination.
pub fn node_ident(name: &str, peer: &str) -> String {
    format!("{name}@{}", short_peer(peer))
}

#[cfg(test)]
mod wrap_tests {
    use super::wrap_log_line;

    /// The wrap contract: breaks at spaces under the width, indents
    /// continuations to the message column, never splits a token.
    #[test]
    fn wraps_at_word_boundaries_with_aligned_indent() {
        let out = wrap_log_line(
            "signet bridge: carried headers 1..=333000 to the chain \
             node (header walk)",
            10,
            40,
        );
        for (i, line) in out.lines().enumerate() {
            if i > 0 {
                assert!(line.starts_with("          "), "{line}");
            }
            assert!(
                line.chars().count() <= 40
                    || !line.trim_start().contains(' '),
                "overlong lines only when one token overflows: {line}"
            );
        }
        assert!(out.contains("1..=333000"), "tokens stay whole");
        // Round-trips: removing the indent yields the original words.
        let joined: Vec<&str> = out
            .lines()
            .map(|l| l.trim())
            .collect();
        assert_eq!(
            joined.join(" "),
            "signet bridge: carried headers 1..=333000 to the chain \
             node (header walk)"
        );
    }

    #[test]
    fn long_identifiers_overflow_instead_of_splitting() {
        let hash = "a".repeat(64);
        let out = wrap_log_line(&format!("tip {hash} ok"), 8, 40);
        assert!(
            out.lines().any(|l| l.trim() == hash),
            "the hash stays whole on its own line: {out}"
        );
        assert!(!out.contains(&"a".repeat(65)), "no duplication");
    }

    #[test]
    fn short_lines_pass_through_untouched() {
        assert_eq!(wrap_log_line("hello world", 8, 80), "hello world");
    }
}
