//! Mesh health heartbeat (v2): one typed JSON builder shared by pool,
//! miner, and dashboard nodes.
//!
//! Every heartbeat keeps the v1 fields (`type`, `pool`, `peer`, `proto`,
//! `chain`, `v`, `ts`, plus `nonce`/`shares`/`clock`) and adds the v2
//! observability fields the Pool Mesh display needs to tell the truth
//! across machines: `role`, `cluster` (which deployment a node belongs
//! to — per-node `@fp` idents cannot tell machines apart), `scope` +
//! `private` (chain scope and `--protocol` segregation), `tip` (chain
//! height + full block hash so a same-scope chain fork is visible),
//! `enforce_anchor`, `swarm_port`, `sv2_port`, and `neighbors` (direct
//! GossipSub peers so remote-to-remote edges render without browser
//! access to remote loopback APIs).

use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::path::Path;
use std::time::Duration;

use crate::node_ops::NodeOps;
use crate::topics::MeshTopics;

/// Chain tip snapshot gossiped in every health heartbeat.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChainTip {
    pub height: u64,
    pub hash: String,
    pub chainwork: String,
}

/// Per-node identity and deployment fields carried on every heartbeat.
#[derive(Clone, Debug)]
pub struct HeartbeatSpec {
    pub name: String,
    pub ident: String,
    pub peer: String,
    /// `"pool"`, `"miner"`, or `"dashboard"`.
    pub role: String,
    /// Stable per-deployment ID (persisted random hex, or hashed
    /// `--cluster-label`). Never a machine hostname.
    pub cluster: String,
    /// Bitcoin network (`"regtest"`, `"testnet5"`, `"signet"`).
    pub chain: String,
    /// Mesh scope (`"regtest"`, `"signet-<fp8>"`, …).
    pub scope: String,
    pub proto_id: String,
    /// True when `--protocol` derived a private namespace.
    pub private: bool,
    /// `"off"`, `"warn"`, or `"on"`.
    pub enforce_anchor: String,
    pub swarm_port: Option<u16>,
    pub sv2_port: Option<u16>,
    /// Miner's compressed secp256k1 payout pubkey (hex), binding
    /// `payout-register` signatures to this libp2p peer ID.
    pub payout_pubkey: Option<String>,
}

/// The deployment's cluster ID: SHA-256(label)[..16] when `--cluster-label`
/// is given (the raw label never goes on the wire), otherwise a random
/// 16-hex ID persisted at `<ipfs_home>/cluster-id` so restarts of one
/// checkout keep one cluster identity.
pub fn cluster_id(ipfs_home: &Path, label: Option<&str>) -> String {
    if let Some(raw) = label.map(str::trim).filter(|l| !l.is_empty()) {
        let digest = Sha256::digest(raw.as_bytes());
        return hex_prefix(&digest, 16);
    }
    let path = ipfs_home.join("cluster-id");
    if let Ok(existing) = std::fs::read_to_string(&path) {
        let trimmed = existing.trim();
        if trimmed.len() >= 8 && trimmed.chars().all(|c| c.is_ascii_hexdigit())
        {
            return trimmed.to_string();
        }
    }
    let id = format!("{:016x}", rand::random::<u64>());
    let _ = std::fs::create_dir_all(ipfs_home);
    let _ = std::fs::write(&path, format!("{id}\n"));
    id
}

fn hex_prefix(bytes: &[u8], chars: usize) -> String {
    let mut s = String::with_capacity(chars);
    for b in bytes {
        if s.len() >= chars {
            break;
        }
        s.push_str(&format!("{b:02x}"));
    }
    s.truncate(chars);
    s
}

fn http_client() -> &'static reqwest::blocking::Client {
    static CLIENT: std::sync::OnceLock<reqwest::blocking::Client> =
        std::sync::OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::blocking::Client::builder()
            .pool_max_idle_per_host(4)
            .timeout(Duration::from_secs(2))
            .build()
            .unwrap_or_default()
    })
}

/// Probe the local chain node's tip over persistent HTTP (no curl exec in
/// the 5s heartbeat loop). Returns None when RPC is not up yet.
pub fn fetch_chain_tip(port: u16) -> Option<ChainTip> {
    let url = format!("http://127.0.0.1:{port}");
    let body = json!({
        "jsonrpc": "1.0",
        "id": "heartbeat",
        "method": "getblockchaininfo",
        "params": [],
    })
    .to_string();
    let text = http_client()
        .post(&url)
        .basic_auth(crate::chain::RPC_USER, Some(crate::chain::RPC_PASSWORD))
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body)
        .send()
        .ok()?
        .text()
        .ok()?;
    let resp: Value = serde_json::from_str(&text).ok()?;
    let result = resp.get("result")?;
    Some(ChainTip {
        height: result.get("blocks")?.as_u64()?,
        hash: result.get("bestblockhash")?.as_str()?.to_string(),
        chainwork: result
            .get("chainwork")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
    })
}

/// Sorted, deduplicated direct GossipSub peers on the control and shares
/// topics — enough to reconstruct remote-to-remote mesh edges from
/// heartbeats alone.
pub fn collect_neighbors(
    node: &dyn NodeOps,
    topics: &MeshTopics,
) -> Vec<String> {
    let mut set = BTreeSet::new();
    for topic in [&topics.control, &topics.shares] {
        if let Ok(peers) = node.pubsub_peers(topic) {
            for p in peers {
                if !p.is_empty() {
                    set.insert(p);
                }
            }
        }
    }
    set.into_iter().collect()
}

/// Render one health heartbeat as JSON. `extra` carries the dynamic miner
/// fields (`nonce`, `shares`, `clock`) read by the caller.
pub fn render(
    spec: &HeartbeatSpec,
    ts: u64,
    tip: Option<&ChainTip>,
    neighbors: &[String],
    extra: &Map<String, Value>,
) -> String {
    let mut map = Map::new();
    map.insert("type".into(), json!("health"));
    map.insert("pool".into(), json!(spec.ident));
    map.insert("peer".into(), json!(spec.peer));
    map.insert("proto".into(), json!(spec.proto_id));
    map.insert("chain".into(), json!(spec.chain));
    map.insert(
        "v".into(),
        json!(format!(
            "{} ({})",
            env!("CARGO_PKG_VERSION"),
            env!("BUILD_GIT_HASH")
        )),
    );
    map.insert("ts".into(), json!(ts));
    map.insert("role".into(), json!(spec.role));
    map.insert("cluster".into(), json!(spec.cluster));
    map.insert("scope".into(), json!(spec.scope));
    map.insert("private".into(), json!(spec.private));
    map.insert("enforce_anchor".into(), json!(spec.enforce_anchor));
    if let Some(t) = tip {
        map.insert(
            "tip".into(),
            json!({
                "height": t.height,
                "hash": t.hash,
                "chainwork": t.chainwork,
            }),
        );
    }
    if let Some(p) = spec.swarm_port {
        map.insert("swarm_port".into(), json!(p));
    }
    if let Some(p) = spec.sv2_port {
        map.insert("sv2_port".into(), json!(p));
    }
    if let Some(pk) = &spec.payout_pubkey {
        map.insert("payout_pubkey".into(), json!(pk));
    }
    if !neighbors.is_empty() {
        map.insert("neighbors".into(), json!(neighbors));
    }
    for (k, v) in extra {
        map.insert(k.clone(), v.clone());
    }
    Value::Object(map).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cluster_id_persists_and_hashes_labels() {
        let dir = std::env::temp_dir()
            .join(format!("gnostr-cluster-id-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let a = cluster_id(&dir, None);
        let b = cluster_id(&dir, None);
        assert_eq!(a.len(), 16);
        assert_eq!(a, b, "persisted across calls");
        let other = cluster_id(&dir.join("other"), None);
        assert_ne!(a, other, "distinct deployments get distinct IDs");

        let labeled = cluster_id(&dir, Some("  rig-alpha  "));
        assert_eq!(labeled.len(), 16);
        assert_eq!(
            labeled,
            cluster_id(&dir.join("elsewhere"), Some("rig-alpha"))
        );
        assert!(!labeled.contains("rig-alpha"), "raw label never on wire");
        assert_ne!(labeled, a);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn render_keeps_v1_fields_and_adds_v2_context() {
        let spec = HeartbeatSpec {
            name: "miner-1".into(),
            ident: "miner-1@01234567".into(),
            peer: "12D3KooWPeer".into(),
            role: "miner".into(),
            cluster: "abcdef0123456789".into(),
            chain: "signet".into(),
            scope: "signet-deadbeef".into(),
            proto_id: "gnostr-pool/v1/signet-deadbeef".into(),
            private: false,
            enforce_anchor: "warn".into(),
            swarm_port: Some(4201),
            sv2_port: None,
            payout_pubkey: Some(
                "02aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
                    .into(),
            ),
        };
        let tip = ChainTip {
            height: 42,
            hash: "00000000000000000000000000000000000000000000000000000000000000ff"
                .into(),
            chainwork: "0000000000000000000000000000000000000000000000000000000000000054"
                .into(),
        };
        let mut extra = Map::new();
        extra.insert("shares".into(), json!(7));
        let neighbors = vec!["12D3KooWNeighbor".to_string()];
        let out = render(&spec, 1_700_000_000, Some(&tip), &neighbors, &extra);
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["type"], "health");
        assert_eq!(v["pool"], "miner-1@01234567");
        assert_eq!(v["peer"], "12D3KooWPeer");
        assert_eq!(v["chain"], "signet");
        assert_eq!(v["ts"], 1_700_000_000);
        assert_eq!(v["shares"], 7);
        assert!(v["v"].as_str().unwrap().contains('('));
        assert_eq!(v["role"], "miner");
        assert_eq!(v["cluster"], "abcdef0123456789");
        assert_eq!(v["scope"], "signet-deadbeef");
        assert_eq!(v["private"], false);
        assert_eq!(v["enforce_anchor"], "warn");
        assert_eq!(v["tip"]["height"], 42);
        assert_eq!(v["tip"]["hash"], tip.hash);
        assert_eq!(v["swarm_port"], 4201);
        assert!(v.get("sv2_port").is_none());
        assert_eq!(v["neighbors"], json!(["12D3KooWNeighbor"]));

        let bare = render(&spec, 1, None, &[], &Map::new());
        let bv: Value = serde_json::from_str(&bare).unwrap();
        assert!(bv.get("tip").is_none());
        assert!(bv.get("neighbors").is_none());
    }
}
