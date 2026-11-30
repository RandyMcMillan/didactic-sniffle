//! Process-wide runtime paths and flags for the demo orchestrator.
//!
//! Extracted from `gnostr-pool-orchestrator`: the demo keeps all mutable
//! runtime state in one hidden tree and derives every path from it, so the
//! whole run is relocatable and `--clean` has exactly one tree to wipe.
//!
//! `DATADIR` is set once from `--datadir` in main; until then `datadir()`
//! falls back to the `./data` default. `DEBUG_QUORUM` is the --debug-quorum
//! knob (tiny measurement windows, fast aggregator).
//!
//! Library modules do NOT read these statics: they receive `ipfs_home` as a
//! `&Path`/`PathBuf` parameter and the quorum flag by value, so they stay
//! unit-testable. Only the bin's composition root reads this module.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

static DATADIR: OnceLock<PathBuf> = OnceLock::new();
static NETWORK_LABEL: OnceLock<String> = OnceLock::new();
static DEBUG_QUORUM: AtomicBool = AtomicBool::new(false);

/// Crate root (CARGO_MANIFEST_DIR): every demo path resolves relative to the
/// checkout, so the binary runs identically from any working directory.
pub fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

/// Set once from `--datadir` in main (default ./data).
/// The network label stamped on every log line (designer ask): the
/// MESH SCOPE — "regtest", "testnet5", "signet" (global), or
/// "signet-<fp8>" (custom signet, fingerprint of its challenge) — so
/// any captured line names the network it came from. Set once at boot.
pub fn set_network_label(label: String) {
    let _ = NETWORK_LABEL.set(label);
}

/// The boot-time network label, or None before it is set.
pub fn network_label() -> Option<&'static str> {
    NETWORK_LABEL.get().map(String::as_str)
}

pub fn set_datadir(d: PathBuf) {
    let _ = DATADIR.set(d);
}

pub fn datadir() -> PathBuf {
    DATADIR
        .get()
        .cloned()
        .unwrap_or_else(|| PathBuf::from("./data"))
}

/// Hidden runtime dir: per-node kubo repos, claims, checkpoints, logs.
/// Kept out of ./ipfs, which is the vendored kubo source tree — --clean
/// may wipe everything under ipfs_home() but must never touch source.
pub fn ipfs_home() -> PathBuf {
    root().join(".gnostr/pool/.ipfs")
}

/// --debug-quorum: tiny measurement windows (4s), low share target, 2s
/// aggregator so the verified quorum assembles in seconds.
pub fn set_debug_quorum(v: bool) {
    DEBUG_QUORUM.store(v, Ordering::Relaxed);
}

pub fn debug_quorum() -> bool {
    DEBUG_QUORUM.load(Ordering::Relaxed)
}
