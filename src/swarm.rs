//! Swarm connect / peer resolution against a node's CoreAPI: dial a
//! multiaddr (retrying), or resolve a bare peer ID by probing the demo's
//! loopback pool/miner swarm port ranges.
//!
//! Extracted from `gnostr-pool-orchestrator`.

use crate::ipfs_node::{
    MINER_MAX_INDEX, MINER_SWARM_BASE, POOL_MAX_INDEX, POOL_SWARM_BASE,
};
use crate::kubo_api;
use std::time::Duration;

/// Dial `addr` on the node's swarm, retrying up to 3 times (2s apart).
pub fn connect_node(api: u16, addr: &str) -> bool {
    for _ in 0..3 {
        if kubo_api::post(api, &format!("/swarm/connect?arg={addr}")).is_some()
        {
            return true;
        }
        std::thread::sleep(Duration::from_secs(2));
    }
    false
}

/// Echo a dialable multiaddr for the peer. Accepts a full multiaddr, one
/// without the leading slash, or a bare peer ID (probes loopback pool/miner
/// swarm ports, which also connects the probing node).
pub fn resolve_target(api: u16, target: &str) -> Option<String> {
    if target.starts_with('/') {
        return Some(target.to_string());
    }
    if target.contains("/p2p/") {
        return Some(format!("/{target}"));
    }
    eprintln!("resolving peer ID {target} on loopback ports...");
    for p in (POOL_SWARM_BASE + 1)..=(POOL_SWARM_BASE + POOL_MAX_INDEX) {
        let cand = format!("/ip4/127.0.0.1/tcp/{p}/p2p/{target}");
        if kubo_api::post(api, &format!("/swarm/connect?arg={cand}")).is_some()
        {
            return Some(cand);
        }
    }
    for p in (MINER_SWARM_BASE + 1)..=(MINER_SWARM_BASE + MINER_MAX_INDEX) {
        let cand = format!("/ip4/127.0.0.1/tcp/{p}/p2p/{target}");
        if kubo_api::post(api, &format!("/swarm/connect?arg={cand}")).is_some()
        {
            return Some(cand);
        }
    }
    None
}
