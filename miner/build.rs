//! Build script: derive the pool's pubsub topic identity from the canonical
//! source — the gnostr-pool bridge crate's Cargo metadata
//! (../gnostr-pool/Cargo.toml):
//!
//!   [package]                name     = "gnostr-pool"   (topic prefix)
//!   [package.metadata.pool]  protocol = "v1"
//!
//! Emitted as compile-time env vars (read with env!() in
//! src/lib/ipfs_publisher.rs):
//!   GNOSTR_POOL_TOPIC_SHARES   e.g. "gnostr-pool/shares/v1"
//!
//! Falls back to the current defaults when the sibling crate is not present
//! (e.g. the miner built standalone outside this monorepo).

use std::env;
use std::fs;
use std::path::Path;

fn main() {
    emit_build_stamp();
    let manifest = env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR");
    let toml_path = Path::new(&manifest).join("../gnostr-pool/Cargo.toml");
    println!("cargo:rerun-if-changed={}", toml_path.display());

    let mut name = String::from("gnostr-pool");
    let mut protocol = String::from("v1");
    if let Ok(toml) = fs::read_to_string(&toml_path) {
        // Minimal scan; no TOML parser dependency for two keys.
        let mut section = String::new();
        for line in toml.lines() {
            let line = line.trim();
            if line.starts_with('[') {
                section = line.to_string();
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let value = value.trim().trim_matches('"');
            match (section.as_str(), key.trim()) {
                ("[package]", "name") if !value.is_empty() => {
                    name = value.to_string()
                }
                ("[package.metadata.pool]", "protocol")
                    if !value.is_empty() =>
                {
                    protocol = value.to_string()
                }
                _ => {}
            }
        }
    }

    println!(
        "cargo:rustc-env=GNOSTR_POOL_TOPIC_SHARES={name}/shares/{protocol}"
    );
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
