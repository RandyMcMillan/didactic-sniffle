//! Pool dashboard module — an in-process kubo node that serves the pool
//! dashboard (static assets + the loopback CoreAPI the browser UI talks to)
//! and participates in the pool mesh like every other node: it subscribes to
//! all pool topics and publishes a health heartbeat, so the dashboard is a
//! named, stale-detectable citizen of the mesh graph.
//!
//! Used by the `gnostr-pool-dashboard` binary (src/bin/gnostr-pool-dashboard.rs),
//! which the orchestrator spawns as a child process when `--dashboard` is
//! passed; the binary handles `-V`, repo/port env vars, and the orchestrator
//! dial, then parks on the returned [`Dashboard`] — dropping it stops the
//! heartbeat and the node.
//!
//! NOTE: `start_api` exposes the writable CoreAPI; the listener is loopback
//! only, on the non-default port the caller passes (8199 in the demo).

use crate::node_ops::{KuboNode, MeshSubscription, NodeOps};
use crate::Node;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

// The pool's agent suffix (kubo/<ver>[/<commit>]/gnostr/pool/v1/<chain>) is
// composed at runtime from the build-time base in ipfs_node::agent_suffix,
// since the chain is a runtime value (see build.rs::emit_pool_identity).

// Dashboard node config: GossipSub on, no public bootstrap, loopback swarm on
// an ephemeral port, no DHT (peers are connected explicitly), mDNS on for
// LAN. Relay/hole-punching keys are pinned OFF: enabling the relay stack
// makes core.NewNode kill the process outright (silent exit 1) when
// constructed through the FFI. __AGENT_SUFFIX__ is substituted at startup.
const POOL_CONFIG: &str = r#"{
    "Pubsub": { "Enabled": true, "Router": "gossipsub" },
    "Bootstrap": [],
    "Addresses": { "Swarm": ["/ip4/127.0.0.1/tcp/0"] },
    "Routing": { "Type": "none" },
    "Discovery": { "MDNS": { "Enabled": true } },
    "Swarm": {
        "EnableHolePunching": false,
        "RelayClient": { "Enabled": false },
        "RelayService": { "Enabled": false }
    },
    "API": { "HTTPHeaders": { "Access-Control-Allow-Origin": ["*"] } },
    "Version": { "AgentSuffix": "__AGENT_SUFFIX__" }
}"#;

/// A running in-process dashboard node.
pub struct Dashboard {
    node: Arc<dyn NodeOps>,
    /// Subscription handles — dropping one unsubscribes, so they live here.
    _subs: Vec<Box<dyn MeshSubscription>>,
    stop: Arc<AtomicBool>,
    heartbeat: Option<JoinHandle<()>>,
    repo: PathBuf,
    port: u16,
}

impl Dashboard {
    /// Start the dashboard node: init (or heal) the repo, join every pool
    /// topic mesh, start the heartbeat, mount `assets` at /dashboard, and
    /// bind the API + dashboard on loopback `port`.
    pub fn start(
        repo: &Path,
        assets: &Path,
        port: u16,
        topics: &crate::topics::MeshTopics,
        chain: &str,
    ) -> Result<Self, String> {
        let repo_str = repo.to_string_lossy().to_string();
        let node: Arc<dyn NodeOps> = match crate::ipfs_node::backend() {
            crate::ipfs_node::Backend::Kubo => {
                if !repo.join("config").exists() {
                    crate::init_repo_with_config(
                        &repo_str,
                        &POOL_CONFIG.replace(
                            "__AGENT_SUFFIX__",
                            &crate::ipfs_node::agent_suffix(chain),
                        ),
                    )?;
                } else {
                    // Existing repos may predate the suffix baked into
                    // POOL_CONFIG; heal it so the agent identity is right
                    // regardless of when the repo was made.
                    heal_agent_suffix(repo, chain);
                }
                Arc::new(KuboNode::new(Node::start(&repo_str, true)?))
            }
            #[cfg(feature = "cipfs-backend")]
            crate::ipfs_node::Backend::Cipfs => {
                // The C stack inits its own repo (identity + LMDB), then
                // POOL_CONFIG's values land as file patches; the swarm
                // gets a probed port because tcp/0 segfaults its start.
                if !repo.join("config").exists() {
                    cipfs::init_repo(repo).map_err(|e| e.0)?;
                }
                let swarm_port = crate::node_ops::free_loopback_port();
                // Addresses.API is bound by the c-ipfs online start
                // itself, so it is patched to the dashboard port here and
                // the explicit start_api below is kubo-only.
                crate::ipfs_node::patch_config(
                    repo,
                    vec![
                        (
                            vec!["Addresses", "API"],
                            format!("/ip4/127.0.0.1/tcp/{port}").into(),
                        ),
                        (vec!["Pubsub", "Enabled"], true.into()),
                        (vec!["Pubsub", "Router"], "gossipsub".into()),
                        (vec!["Bootstrap"], serde_json::json!([])),
                        (
                            vec!["Addresses", "Swarm"],
                            serde_json::json!([format!(
                                "/ip4/127.0.0.1/tcp/{swarm_port}"
                            )]),
                        ),
                        (vec!["Routing", "Type"], "none".into()),
                        (vec!["Discovery", "MDNS", "Enabled"], true.into()),
                        (
                            vec![
                                "API",
                                "HTTPHeaders",
                                "Access-Control-Allow-Origin",
                            ],
                            serde_json::json!(["*"]),
                        ),
                        (
                            vec!["Version", "AgentSuffix"],
                            crate::ipfs_node::agent_suffix(chain).into(),
                        ),
                    ],
                );
                Arc::new(crate::node_ops::CipfsNode::new(
                    cipfs::Node::start(repo, true).map_err(|e| e.0)?,
                ))
            }
        };

        // Join all pool topics so this node is part of each mesh even before
        // the UI is opened (the UI additionally streams via
        // /api/v0/pubsub/sub).
        let mut subs = Vec::new();
        for topic in topics.all() {
            match node.pubsub_subscribe(topic) {
                Ok(sub) => subs.push(sub),
                Err(e) => {
                    eprintln!("warning: dashboard subscribe {topic}: {e}")
                }
            }
        }

        let stop = Arc::new(AtomicBool::new(false));
        let heartbeat = {
            let node = Arc::clone(&node);
            let stop = Arc::clone(&stop);
            let peer = node.peer_id().unwrap_or_default();
            let proto_id = topics.proto_id.clone();
            let control = topics.control.clone();
            let chain = chain.to_string();
            thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    let ts = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_secs())
                        .unwrap_or(0);
                    let ident = crate::util::node_ident("dashboard", &peer);
                    // Same build-stamp contract as the pool/miner
                    // heartbeats (sidecars.rs): the peers view renders
                    // THIS version — the wire AgentVersion is the kubo
                    // fork's hardcoded override.
                    let payload = format!(
                        "{{\"type\":\"health\",\"pool\":\"{ident}\",\"peer\":\"{peer}\",\"proto\":\"{proto_id}\",\"chain\":\"{chain}\",\"v\":\"{} ({})\",\"ts\":{ts}}}",
                        env!("CARGO_PKG_VERSION"),
                        env!("BUILD_GIT_HASH"),
                    );
                    let _ = node
                        .pubsub_publish(control.as_str(), payload.as_bytes());
                    thread::sleep(Duration::from_secs(5));
                }
            })
        };

        if node
            .add_static("/dashboard", &assets.to_string_lossy())
            .is_err()
        {
            eprintln!(
                "warning: dashboard: failed to mount {}",
                assets.display()
            );
        }
        // The pool's own build stamp, served beside the UI: the agent
        // card must show OUR cargo version + build hash — the wire
        // AgentVersion is the vendored kubo fork's override
        // ('gnostr-pool/0.43.1') and says nothing about the pool build
        // (the designer's report). A dedicated dir, NOT the repo root:
        // the repo config carries the node's private key.
        let www = repo.join("www");
        if std::fs::create_dir_all(&www).is_ok() {
            let info = format!(
                "{{\"name\":\"gnostr-pool\",\"version\":\"{}\",\"git\":\"{}\"}}",
                env!("CARGO_PKG_VERSION"),
                env!("BUILD_GIT_HASH")
            );
            if std::fs::write(www.join("build-info.json"), info).is_ok()
                && node.add_static("/build", &www.to_string_lossy()).is_err()
            {
                eprintln!("warning: dashboard: failed to mount /build");
            }
        }
        if crate::ipfs_node::backend() == crate::ipfs_node::Backend::Kubo {
            node.start_api(&format!("/ip4/127.0.0.1/tcp/{port}"))?;
        } else if !crate::ipfs_node::ipfs_node_wait(port) {
            return Err("dashboard API never became ready".into());
        }

        Ok(Dashboard {
            node,
            _subs: subs,
            stop,
            heartbeat: Some(heartbeat),
            repo: repo.to_path_buf(),
            port,
        })
    }

    /// Dial a peer multiaddr from the dashboard node (mesh joins).
    pub fn connect(&self, addr: &str) -> bool {
        self.node.connect(addr).is_ok()
    }

    pub fn peer_id(&self) -> Option<String> {
        self.node.peer_id().ok()
    }

    pub fn repo(&self) -> &Path {
        &self.repo
    }

    pub fn port(&self) -> u16 {
        self.port
    }
}

impl Drop for Dashboard {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.heartbeat.take() {
            let _ = h.join();
        }
        // _subs drop here (unsubscribe), then the node Arc; the node stops
        // when the heartbeat thread's clone is the last one released.
    }
}

/// Set Version.AgentSuffix on an existing repo's config (plain JSON patch —
/// the node reads the file at start, so no CLI round-trip is needed). The
/// chain is included so identify reveals the bitcoin network.
fn heal_agent_suffix(repo: &Path, chain: &str) {
    let cfg_path = repo.join("config");
    let Ok(text) = std::fs::read_to_string(&cfg_path) else {
        return;
    };
    let Ok(mut cfg) = serde_json::from_str::<serde_json::Value>(&text) else {
        return;
    };
    // IndexMut vivifies missing keys as Null, then as objects on descent.
    cfg["Version"]["AgentSuffix"] =
        crate::ipfs_node::agent_suffix(chain).into();
    if let Ok(out) = serde_json::to_string_pretty(&cfg) {
        let _ = std::fs::write(cfg_path, out);
    }
}

// ---------------------------------------------------------------------------
// Dashboard cluster launcher (extracted from gnostr-pool-orchestrator)
// ---------------------------------------------------------------------------

use crate::child_reaper::track;
use crate::ipfs_node::{self, MeshNode};
use crate::{kubo_api, swarm, util};
use std::process::{Command, Stdio};

fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

/// Spawn the `gnostr-pool-dashboard` example binary as a tracked child and
/// dial it into the cluster mesh. No-op unless `enabled` and the dashboard
/// env kill-switch (`GNOSTR_POOL_DASHBOARD=0`) is unset; when a dashboard is
/// already listening on `port`, the cluster nodes are still dialed into it.
pub fn start(
    cluster: &[MeshNode],
    branch_target: Option<&str>,
    enabled: bool,
    home: &Path,
    port: u16,
    topics: &crate::topics::MeshTopics,
    chain: &str,
) {
    if !enabled || std::env::var("GNOSTR_POOL_DASHBOARD").as_deref() == Ok("0")
    {
        return;
    }
    // A listener on the port is not necessarily a USABLE dashboard: a
    // dashboard from a killed run can hold the port for a moment while it
    // dies (the already-running probe races the death), and an orphaned
    // pre-chain-scope dashboard would keep gossiping the unscoped topics.
    // Accept an existing dashboard only when it is subscribed to OUR
    // chain-scoped control topic. Identity comes from the dashboard's own
    // SUBSCRIPTIONS, never the agent string: the vendored kubo fork
    // overrides AgentVersion with its own version ('gnostr-pool/0.43.1'),
    // so an agent-based check mismatches EVERY dashboard — the AGENTS.md
    // wire-identity gotcha ("nothing may parse the agent string for the
    // chain"). The agent check made every boot kill-or-warn on a healthy
    // dashboard, and the kill/respawn race is how --dashboard ended up
    // dead with the URL already printed.
    if kubo_api::post(port, "/id").is_some() {
        let subs: Vec<String> = kubo_api::post(port, "/pubsub/ls")
            .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
            .and_then(|v| {
                v["Strings"].as_array().map(|a| {
                    a.iter()
                        .filter_map(|t| {
                            t.as_str()
                                .and_then(crate::topics::decode_base64url)
                                .and_then(|b| String::from_utf8(b).ok())
                        })
                        .collect()
                })
            })
            .unwrap_or_default();
        if subs.iter().any(|t| t == &topics.control) {
            println!(
                "Pool dashboard already running: http://127.0.0.1:{port}/dashboard/"
            );
            // Still join this cluster to the dashboard node, or the new
            // nodes never show up on the mesh graph.
            for n in cluster {
                swarm::connect_node(
                    port,
                    &format!("/ip4/127.0.0.1/tcp/{}/p2p/{}", n.swarm, n.peer),
                );
            }
            return;
        }
        eprintln!(
            "dashboard on {port} is stale (not subscribed to {}) — \
             respawning",
            topics.control
        );
        // Kill only a dashboard whose owner is dead — the same rule as
        // ipfs_node::reap_orphans: a live owner is never touched.
        // Otherwise we would murder a healthy dashboard owned by another
        // live orchestrator on this box; a live-owned agent mismatch
        // (different --chain/--protocol run) attaches with a warning
        // instead.
        let mut owned_alive = false;
        if let Ok(pid) = std::fs::read_to_string(home.join("dashboard.pid")) {
            let mut lines = pid.lines();
            let dpid: Option<u32> =
                lines.next().and_then(|l| l.trim().parse().ok());
            let owner: Option<u32> =
                lines.next().and_then(|l| l.trim().parse().ok());
            owned_alive = owner.is_some_and(crate::child_reaper::pid_alive);
            if !owned_alive {
                if let Some(d) = dpid {
                    unsafe {
                        libc::kill(d as i32, libc::SIGTERM);
                    }
                }
            }
        }
        if owned_alive {
            eprintln!(
                "dashboard on {port} is owned by a live process but is not \
                 subscribed to {} — NOT killing it; joining this cluster \
                 to it. Check that both runs use the same \
                 --chain/--protocol.",
                topics.control
            );
            for n in cluster {
                swarm::connect_node(
                    port,
                    &format!("/ip4/127.0.0.1/tcp/{}/p2p/{}", n.swarm, n.peer),
                );
            }
            return;
        }
        for _ in 0..20 {
            if !util::port_in_use(port) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
    }
    let _ = Command::new("cargo")
        .args(["build", "--bin", "gnostr-pool-dashboard"])
        .current_dir(root())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let bin = util::target_dir(root()).join("debug/gnostr-pool-dashboard");
    if !bin.exists() {
        eprintln!("warning: dashboard binary not built; skipping dashboard.");
        return;
    }
    let repo = home.join("dashboard");
    // Existing dashboard repos predate the suffix baked into the example's
    // init config; set it here when present.
    if repo.join("config").exists() {
        ipfs_node::patch_config(
            &repo,
            vec![(
                vec!["Version", "AgentSuffix"],
                ipfs_node::agent_suffix(chain).into(),
            )],
        );
    }
    // The launcher runs as early as possible in the boot — possibly
    // before anything else has created the mesh home (the create at
    // orchestrator boot happens later on this path). Create it here
    // rather than panic on the log file, and degrade like the
    // not-built case if the filesystem genuinely refuses.
    let _ = std::fs::create_dir_all(home);
    let logf = match std::fs::File::create(home.join("dashboard.log")) {
        Ok(f) => f,
        Err(e) => {
            eprintln!(
                "warning: dashboard log not creatable in {} ({e}); \
                 skipping dashboard.",
                home.display()
            );
            return;
        }
    };
    let mut cmd = Command::new(bin);
    cmd.env("POOL_DASHBOARD_REPO", &repo)
        .env("POOL_DASHBOARD_PORT", port.to_string());
    if let Some(key) = &topics.key {
        // Only the derived key crosses to the child — never the raw
        // protocol string.
        cmd.env("POOL_DASHBOARD_PROTOCOL_KEY", key);
    }
    cmd.env("POOL_DASHBOARD_CHAIN", chain);
    match cmd.stdout(logf.try_clone().unwrap()).stderr(logf).spawn() {
        Ok(child) => {
            let dpid = track(&child);
            let _ = std::fs::write(
                home.join("dashboard.pid"),
                format!("{dpid}\n{}", std::process::id()),
            );
            if ipfs_node::ipfs_node_wait(port) {
                for n in cluster {
                    swarm::connect_node(
                        port,
                        &format!(
                            "/ip4/127.0.0.1/tcp/{}/p2p/{}",
                            n.swarm, n.peer
                        ),
                    );
                }
                if let Some(t) = branch_target {
                    swarm::connect_node(port, t);
                }
            }
            println!("Pool dashboard: http://127.0.0.1:{port}/dashboard/");
        }
        Err(e) => eprintln!("warning: could not start dashboard: {e}"),
    }
}
