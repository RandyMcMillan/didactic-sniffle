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
                ("[package]", "name") if !value.is_empty() => name = value.to_string(),
                ("[package.metadata.pool]", "protocol") if !value.is_empty() => {
                    protocol = value.to_string()
                }
                _ => {}
            }
        }
    }

    println!("cargo:rustc-env=GNOSTR_POOL_TOPIC_SHARES={name}/shares/{protocol}");
}
