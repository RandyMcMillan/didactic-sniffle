//! Small process/net helpers and CLI spec parsers shared by the
//! coordinator-side binaries. Extracted from `gnostr-pool-coordinator`.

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
    let bad = || format!("invalid --delay '{spec}' (want e.g. 250, 250ms or 2s)");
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
}

/// Cargo's target directory for builds run in `dir`. Resolved via
/// `cargo metadata` so CARGO_TARGET_DIR and ~/.cargo/config.toml target-dir
/// overrides (e.g. a shared cache) are honored; falls back to <dir>/target.
pub fn target_dir(dir: &Path) -> PathBuf {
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
