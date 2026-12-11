//! IPFS mesh node lifecycle: claim a free pool/miner index, init the kubo
//! repo with the pool's config pinned, start the in-process node, and reap
//! daemons left behind by dead runs.
//!
//! Extracted from `gnostr-pool-orchestrator`. The port bases are the demo's
//! single source of truth for mesh addressing; `claim_and_start` is
//! retry-safe against port races with concurrent runs.

use crate::child_reaper::pid_alive;
use crate::kubo_api;
use crate::node_ops::{KuboNode, NodeOps};
use crate::util;
use crate::{init_repo, init_repo_networked, Node};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

pub const POOL_SWARM_BASE: u16 = 4100;
pub const POOL_API_BASE: u16 = 5100;
pub const MINER_SWARM_BASE: u16 = 4200;
pub const MINER_API_BASE: u16 = 5200;
pub const POOL_MAX_INDEX: u16 = 60;
pub const MINER_MAX_INDEX: u16 = 99;

/// The pool's wire identity, generated from the pool-bridge crate's Cargo
/// metadata by this crate's build.rs (same source the orchestrator uses).
/// The chain is appended at runtime (`gnostr/pool/v1/regtest`) so identify
/// and /api/v0/id reveal which bitcoin network a node belongs to.
const AGENT_SUFFIX: &str = env!("GNOSTR_POOL_AGENT_SUFFIX");

/// Agent suffix for `chain`: the build-time base plus the chain component,
/// e.g. `gnostr/pool/v1/regtest`. An empty chain yields the bare base.
pub(crate) fn agent_suffix(chain: &str) -> String {
    let chain = chain.trim();
    if chain.is_empty() {
        AGENT_SUFFIX.to_string()
    } else {
        format!("{AGENT_SUFFIX}/{chain}")
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum NodeKind {
    Pool,
    Miner,
}

impl NodeKind {
    fn bases(self) -> (u16, u16, u16) {
        match self {
            NodeKind::Pool => (POOL_SWARM_BASE, POOL_API_BASE, POOL_MAX_INDEX),
            NodeKind::Miner => {
                (MINER_SWARM_BASE, MINER_API_BASE, MINER_MAX_INDEX)
            }
        }
    }
    fn label(self) -> &'static str {
        match self {
            NodeKind::Pool => "pool",
            NodeKind::Miner => "miner",
        }
    }
}

/// Lowest index whose swarm and API ports are both free.
fn claim_index(kind: NodeKind, skip: &[String]) -> Option<u16> {
    let (swarm_b, api_b, max) = kind.bases();
    for i in 1..=max {
        if skip.contains(&format!("{}-{i}", kind.label())) {
            continue;
        }
        if !util::port_in_use(swarm_b + i) && !util::port_in_use(api_b + i) {
            return Some(i);
        }
    }
    None
}

/// Reap daemons from dead runs via `<home>/<name>.pid` (line 1: daemon
/// pid, line 2: owning script pid). A live owner is never touched.
pub fn reap_orphans(home: &Path) {
    let Ok(rd) = std::fs::read_dir(home) else {
        return;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("pid") {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let mut lines = text.lines();
        let dpid: Option<u32> =
            lines.next().and_then(|s| s.trim().parse().ok());
        let opid: Option<u32> =
            lines.next().and_then(|s| s.trim().parse().ok());
        if let Some(o) = opid {
            if pid_alive(o) {
                continue; // owned by a live run
            }
        }
        if let Some(d) = dpid {
            if pid_alive(d) {
                unsafe {
                    libc::kill(d as i32, libc::SIGTERM);
                }
            }
        }
        let _ = std::fs::remove_file(&path);
    }
}

/// Set dotted keys on a kubo repo's config (plain JSON patching — the node
/// reads the file at start, so no CLI round-trip is needed).
pub fn patch_config(repo: &Path, patches: Vec<(Vec<&str>, serde_json::Value)>) {
    let cfg_path = repo.join("config");
    let Ok(text) = std::fs::read_to_string(&cfg_path) else {
        return;
    };
    let Ok(mut cfg) = serde_json::from_str::<serde_json::Value>(&text) else {
        return;
    };
    for (path, value) in patches {
        let (last, parents) = path.split_last().unwrap();
        let mut node = &mut cfg;
        for key in parents {
            if !node.is_object() {
                *node = serde_json::json!({});
            }
            // IndexMut on a missing key vivifies it as Null.
            node = &mut node[*key];
        }
        if !node.is_object() && !node.is_null() {
            *node = serde_json::json!({});
        }
        node[*last] = value;
    }
    if let Ok(out) = serde_json::to_string_pretty(&cfg) {
        let _ = std::fs::write(cfg_path, out);
    }
}

/// Mesh node backend (#49, docs/CIPFS_MIGRATION.md): kubo Go FFI by
/// default; GNOSTR_POOL_BACKEND=cipfs selects the c-ipfs C stack when
/// the binary was built with --features cipfs-backend. An env request
/// for cipfs on a binary without the feature is a hard error — a soak
/// silently running the wrong stack is worse than no soak.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    Kubo,
    #[cfg(feature = "cipfs-backend")]
    Cipfs,
}

/// Wire-format expectation for HTTP pubsub streams: the c-ipfs stack
/// serves multibase payloads. Unlike backend(), this reads ONLY the env
/// and never panics without the feature — sidecar binaries are
/// HTTP-only, built without cipfs-backend, and still need to know what
/// their node's wire looks like (their boot-selection panic was killing
/// every sidecar on the cipfs soak, 2026-12-10).
pub fn http_wire_multibase() -> bool {
    std::env::var("GNOSTR_POOL_BACKEND").as_deref() == Ok("cipfs")
}

pub fn backend() -> Backend {
    let want = std::env::var("GNOSTR_POOL_BACKEND").unwrap_or_default();
    #[cfg(feature = "cipfs-backend")]
    if want == "cipfs" {
        return Backend::Cipfs;
    }
    #[cfg(not(feature = "cipfs-backend"))]
    if want == "cipfs" {
        panic!(
            "GNOSTR_POOL_BACKEND=cipfs but this binary lacks \
             --features cipfs-backend"
        );
    }
    if !want.is_empty() && want != "kubo" {
        eprintln!("warning: unknown GNOSTR_POOL_BACKEND '{want}', using kubo");
    }
    Backend::Kubo
}

/// Create the repo if missing (FFI default config, Ed25519 identity), then
/// pin the pool's config keys in `<repo>/config`. Replaces the old `ipfs init`
/// + `ipfs config` shell-outs; in-process nodes read this config at start.
/// `chain` scopes the agent suffix so identify shows the bitcoin network.
fn ipfs_node_init(
    path: &Path,
    swarm: u16,
    api: u16,
    public: bool,
    chain: &str,
) {
    let p = path.to_string_lossy().to_string();
    if !path.join("config").exists() {
        let rc = if public {
            init_repo_networked(&p)
        } else {
            init_repo(&p)
        };
        if let Err(e) = rc {
            eprintln!("warning: ipfs init failed for {}: {e}", path.display());
            return;
        }
    }
    // Self-repair: an interrupted init/write can leave blocks/ without the
    // flatfs SHARDING marker, which makes every subsequent command fail with
    // "directory missing SHARDING file".
    let blocks = path.join("blocks");
    if blocks.is_dir() && !blocks.join("SHARDING").exists() {
        let _ = std::fs::write(
            blocks.join("SHARDING"),
            "/repo/flatfs/shard/v1/next-to-last/2\n",
        );
    }
    patch_config(path, pool_patches(swarm, api, public, chain));
}

/// The pool's config key set, shared by both backends (the c-ipfs
/// reader is section-scoped since 0.4.9 and ignores keys it does not
/// know; the kubo fork reads them all).
fn pool_patches(
    swarm: u16,
    api: u16,
    public: bool,
    chain: &str,
) -> Vec<(Vec<&'static str>, serde_json::Value)> {
    // Both modes listen on all interfaces for TCP: LAN mode's own
    // comment promises mDNS discovery, and a loopback-only listener
    // makes every mDNS-announced address undialable from another
    // machine — the MM battery's --join leg found exactly that
    // (2026-12-11). Public adds QUIC and the DHT/bootstrap below.
    // The writable API and Gateway stay on loopback either way (the
    // AGENTS.md security rule); the swarm port speaks libp2p only.
    let swarm_cfg = if public {
        serde_json::json!([
            format!("/ip4/0.0.0.0/tcp/{swarm}"),
            format!("/ip4/0.0.0.0/udp/{swarm}/quic-v1"),
        ])
    } else {
        serde_json::json!([format!("/ip4/0.0.0.0/tcp/{swarm}")])
    };
    let mut patches: Vec<(Vec<&str>, serde_json::Value)> = vec![
        (vec!["Pubsub", "Enabled"], true.into()),
        (vec!["Pubsub", "Router"], "gossipsub".into()),
        (vec!["Discovery", "MDNS", "Enabled"], true.into()),
        // NOTE: Swarm.EnableHolePunching + Swarm.RelayClient/Service.Enabled
        // are forced OFF here: enabling the relay stack makes core.NewNode
        // kill the process outright (silent exit 1) when constructed through
        // the FFI, while the same config works under `ipfs daemon`. Hole
        // punching only matters for --public NAT traversal; mDNS + explicit
        // connects cover the demo. The explicit false also heals repos
        // written while the keys were patched to true. Re-enable once the
        // FFI-path death is root-caused in the kubo side.
        (vec!["Swarm", "EnableHolePunching"], false.into()),
        (vec!["Swarm", "RelayClient", "Enabled"], false.into()),
        (vec!["Swarm", "RelayService", "Enabled"], false.into()),
        // Identify as a pool node on /api/v0/id and libp2p identify,
        // chain included: kubo/<ver>[/<commit>]/gnostr/pool/v1/<chain>.
        (vec!["Version", "AgentSuffix"], agent_suffix(chain).into()),
        // Allow the dashboard page to query this node's API cross-origin.
        (
            vec!["API", "HTTPHeaders", "Access-Control-Allow-Origin"],
            serde_json::json!(["*"]),
        ),
        (vec!["Addresses", "Swarm"], swarm_cfg),
        (
            vec!["Addresses", "API"],
            format!("/ip4/127.0.0.1/tcp/{api}").into(),
        ),
        // No Addresses.Gateway: per-node gateways are not started under the
        // FFI (kubo_node_start_gateway wedges the API server — see
        // claim_and_start), and nothing in the demo serves gateway content
        // from pool/miner nodes.
    ];
    if public {
        // Join the broader IPFS network: default bootstrap peers + the
        // public DHT. The pool rendezvous CID (start_discovery_sidecar) is
        // only resolvable while these nodes route on the public DHT.
        patches.push((vec!["Routing", "Type"], "dht".into()));
    } else {
        // Pure LAN mode: no bootstrap, no routing (peers are connected
        // explicitly or found via mDNS).
        patches.push((vec!["Bootstrap"], serde_json::json!([])));
        patches.push((vec!["Routing", "Type"], "none".into()));
    }
    patches
}

/// cipfs backend repo init: the C stack initializes its OWN repo
/// (identity + LMDB datastore), then the pool's key set is patched in —
/// the same file-level JSON patch the kubo path uses (the reader is
/// section-scoped since c-ipfs 0.4.9). Kubo's flatfs SHARDING
/// self-repair does not apply (LMDB datastore).
#[cfg(feature = "cipfs-backend")]
fn cipfs_node_init(
    path: &Path,
    swarm: u16,
    api: u16,
    public: bool,
    chain: &str,
) -> Result<(), String> {
    if !path.join("config").exists() {
        cipfs::init_repo(path).map_err(|e| e.0)?;
    }
    patch_config(path, pool_patches(swarm, api, public, chain));
    Ok(())
}

/// Poll the node's `/id` until the API answers (or ~30s elapse).
pub fn ipfs_node_wait(api: u16) -> bool {
    for _ in 0..30 {
        if kubo_api::post(api, "/id").is_some() {
            return true;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    false
}

#[derive(Clone)]
pub struct MeshNode {
    pub name: String,
    pub api: u16,
    pub swarm: u16,
    pub peer: String,
    /// In-process mesh node behind the backend trait (#49; kubo today,
    /// the selector lands next). Dropping the last handle stops the node.
    pub handle: Arc<dyn NodeOps>,
}

/// Claim the next workable index and start the node, retrying past indices
/// whose nodes fail to come up (port races with concurrent runs). `home` is
/// the mesh runtime dir (per-node repos + `.claims/`); caller passes its
/// `ipfs_home()` equivalent.
pub fn claim_and_start(
    kind: NodeKind,
    skip: &mut Vec<String>,
    locks: &mut Vec<String>,
    public: bool,
    home: &Path,
    chain: &str,
) -> Option<MeshNode> {
    let (swarm_b, api_b, _) = kind.bases();
    for _ in 0..10 {
        let i = claim_index(kind, skip)?;
        skip.push(format!("{}-{i}", kind.label()));
        let name = format!("{}-{i}", kind.label());
        // Cross-run claim lock (mkdir is atomic); steal if the owner is dead.
        let lock_dir = home.join(".claims").join(&name);
        let _ = std::fs::create_dir_all(lock_dir.parent().unwrap());
        if std::fs::create_dir(&lock_dir).is_err() {
            let owner = std::fs::read_to_string(lock_dir.join("owner"))
                .ok()
                .and_then(|s| s.trim().parse::<u32>().ok());
            match owner {
                Some(o) if pid_alive(o) => continue,
                _ => {
                    let _ = std::fs::remove_dir_all(&lock_dir);
                    if std::fs::create_dir(&lock_dir).is_err() {
                        continue;
                    }
                }
            }
        }
        let _ = std::fs::write(
            lock_dir.join("owner"),
            std::process::id().to_string(),
        );

        let path = home.join(&name);
        let (swarm, api) = (swarm_b + i, api_b + i);
        // API binding differs by backend: kubo's FFI Node::start leaves
        // the API down (explicit start_api below), while the c-ipfs
        // online start binds Addresses.API from the config itself — an
        // explicit second bind fails "in use" against its OWN listener
        // (found by tests/backend_mesh.rs).
        let node: Arc<dyn NodeOps> = match backend() {
            Backend::Kubo => {
                log::debug!("{name}: init repo {} (kubo)", path.display());
                ipfs_node_init(&path, swarm, api, public, chain);
                let n = match Node::start(&path.to_string_lossy(), true) {
                    Ok(n) => n,
                    Err(e) => {
                        let _ = std::fs::remove_dir_all(&lock_dir);
                        eprintln!(
                            "{name} failed to start: {e}; trying next index"
                        );
                        continue;
                    }
                };
                log::debug!("{name}: binding API on 127.0.0.1:{api}");
                if n.start_api(&format!("/ip4/127.0.0.1/tcp/{api}")).is_none() {
                    n.stop();
                    let _ = std::fs::remove_dir_all(&lock_dir);
                    eprintln!("{name} API bind failed; trying next index");
                    continue;
                }
                Arc::new(KuboNode::new(n))
            }
            #[cfg(feature = "cipfs-backend")]
            Backend::Cipfs => {
                log::debug!("{name}: init repo {} (cipfs)", path.display());
                if let Err(e) =
                    cipfs_node_init(&path, swarm, api, public, chain)
                {
                    let _ = std::fs::remove_dir_all(&lock_dir);
                    eprintln!(
                        "{name} cipfs init failed: {e}; trying next index"
                    );
                    continue;
                }
                match cipfs::Node::start(&path, true) {
                    Ok(n) => Arc::new(crate::node_ops::CipfsNode::new(n)),
                    Err(e) => {
                        let _ = std::fs::remove_dir_all(&lock_dir);
                        eprintln!(
                            "{name} failed to start: {}; trying next index",
                            e.0
                        );
                        continue;
                    }
                }
            }
        };
        // No start_gateway: kubo_node_start_gateway wedges the API server
        // (listener accepts, HTTP never answers) and the demo serves no
        // gateway content from pool/miner nodes.
        log::debug!("{name}: waiting for API readiness");
        if ipfs_node_wait(api) {
            locks.push(name.clone());
            let peer = node.peer_id().unwrap_or_default();
            return Some(MeshNode {
                name,
                api,
                swarm,
                peer,
                handle: node,
            });
        }
        node.stop();
        let _ = std::fs::remove_dir_all(&lock_dir);
        eprintln!("{name} API readiness check failed; trying next index");
    }
    None
}

/// Runtime dir default for callers that keep repos next to the checkout
/// (the orchestrator's `ipfs_home()`): hidden, outside the vendored ./ipfs
/// source tree so a wipe of this dir never touches source.
pub fn default_home() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(".gnostr/pool/.ipfs")
}
