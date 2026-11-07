//! Build script: derive the pool's libp2p identity strings from Cargo
//! package metadata, so the agent suffix, pubsub topic prefix and protocol
//! version have a single source of truth (this crate's Cargo.toml):
//!
//!   [package]                name     = "gnostr-pool"   (topic prefix)
//!   [package.metadata.pool]  protocol = "v1"
//!
//! Emitted as compile-time env vars (read with env!() in src/lib.rs):
//!   GNOSTR_POOL_PROTOCOL       e.g. "v1"
//!   GNOSTR_POOL_AGENT_SUFFIX   e.g. "gnostr/pool/v1"  (name with '-' -> '/',
//!                              plus the protocol version)
//!
//! The orchestrator (the parent crate's `gnostr-pool` binary) reads the same
//! identity through this crate's compiled consts, so the runtime identity can
//! never drift from the compiled one.

use std::env;
use std::fs;

fn main() {
    emit_build_stamp();
    let manifest = env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR");
    let toml_path = format!("{manifest}/Cargo.toml");
    let toml = fs::read_to_string(&toml_path).expect("read Cargo.toml");
    println!("cargo:rerun-if-changed={toml_path}");

    // Minimal scan for `protocol = "..."` inside [package.metadata.pool];
    // no TOML parser dependency for one key.
    let mut protocol = String::from("v1");
    let mut in_pool_meta = false;
    for line in toml.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_pool_meta = line == "[package.metadata.pool]";
            continue;
        }
        if in_pool_meta && line.starts_with("protocol") {
            if let Some(v) = line.split('=').nth(1) {
                let v = v.trim().trim_matches('"');
                if !v.is_empty() {
                    protocol = v.to_string();
                }
            }
        }
    }

    let name = env::var("CARGO_PKG_NAME").expect("CARGO_PKG_NAME");
    let agent = format!("{}/{}", name.replace('-', "/"), protocol);
    println!("cargo:rustc-env=GNOSTR_POOL_PROTOCOL={protocol}");
    println!("cargo:rustc-env=GNOSTR_POOL_AGENT_SUFFIX={agent}");
    println!("cargo:rustc-env=GNOSTR_POOL_PROTO_ID={name}/{protocol}");
    for kind in ["shares", "templates", "blocks", "control", "mempool"] {
        println!(
            "cargo:rustc-env=GNOSTR_POOL_TOPIC_{}={name}/{kind}/{protocol}",
            kind.to_uppercase()
        );
    }
}

/// Build provenance: emit BUILD_GIT_HASH (short HEAD hash, `unknown` outside
/// a git checkout) and BUILD_NAME (`{name}@{version} ({hash})`) so every
/// binary can stamp -V/--version with the commit it was built from. Honors
/// BUILD_GIT_COMMIT_ID for `git archive` tarballs. Never fails the build.
fn emit_build_stamp() {
    rerun_if_git_moves();
    let hash = build_git_hash();
    println!("cargo:rerun-if-env-changed=BUILD_GIT_COMMIT_ID");
    println!("cargo:rustc-env=BUILD_GIT_HASH={hash}");
    println!(
        "cargo:rustc-env=BUILD_NAME={}@{} ({hash})",
        env!("CARGO_PKG_NAME"),
        env!("CARGO_PKG_VERSION")
    );
}

/// Short HEAD hash; `unknown` when git is unavailable.
fn build_git_hash() -> String {
    if let Ok(commit) = std::env::var("BUILD_GIT_COMMIT_ID") {
        return commit.chars().take(7).collect();
    }
    let Ok(out) = std::process::Command::new("git")
        .args(["rev-parse", "--short=7", "--verify", "HEAD"])
        .output()
    else {
        return "unknown".into();
    };
    if !out.status.success() {
        return "unknown".into();
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()
        .map(str::to_string)
        .unwrap_or_else(|| "unknown".into())
}

/// Ask cargo to re-run this script when the checkout advances to a new commit
/// (HEAD move or branch update), so BUILD_GIT_HASH tracks the current commit.
/// No-op outside a git checkout (e.g. `git archive` tarballs).
fn rerun_if_git_moves() {
    let Ok(manifest) = std::env::var("CARGO_MANIFEST_DIR") else {
        return;
    };
    let mut dir = std::path::PathBuf::from(manifest);
    loop {
        let git = dir.join(".git");
        if git.is_dir() {
            println!("cargo:rerun-if-changed={}", git.join("HEAD").display());
            println!(
                "cargo:rerun-if-changed={}",
                git.join("refs/heads").display()
            );
            return;
        }
        if !dir.pop() {
            return;
        }
    }
}
