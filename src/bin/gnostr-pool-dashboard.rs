//! Pool dashboard — serves the gnostr-pool dashboard (local miner view +
//! network view) from an FFI kubo node.
//!
//! The dashboard is plain HTML/JS mounted at /dashboard/ and talks to the
//! same-origin Kubo CoreAPI (/api/v0/...) this node exposes. No CDN, no npm,
//! no Helia: the browser uses the node's API directly.
//!
//! Env:
//!   POOL_DASHBOARD_REPO  repo path (default: temp dir; repo is reused across runs)
//!   POOL_COORDINATOR     multiaddr of the pool coordinator to connect to,
//!                        e.g. /ip4/127.0.0.1/tcp/4101/p2p/<peer-id>
//!   POOL_DASHBOARD_PORT  API/dashboard port (default: 8199, non-default per
//!                        repo policy)

use gnostr_pool_ffi::{self, Node};
use std::thread;
use std::time::Duration;

// The pool's wire identity is generated from the gnostr_pool crate's Cargo
// metadata (build.rs): bump the crate name or [package.metadata.pool]
// protocol and every consumer follows.
const AGENT_SUFFIX: &str = env!("GNOSTR_POOL_AGENT_SUFFIX");
const PROTO_ID: &str = env!("GNOSTR_POOL_PROTO_ID");
const TOPIC_BLOCKS: &str = env!("GNOSTR_POOL_TOPIC_BLOCKS");
const TOPIC_CONTROL: &str = env!("GNOSTR_POOL_TOPIC_CONTROL");
const TOPIC_MEMPOOL: &str = env!("GNOSTR_POOL_TOPIC_MEMPOOL");
const TOPIC_SHARES: &str = env!("GNOSTR_POOL_TOPIC_SHARES");
const TOPIC_TEMPLATES: &str = env!("GNOSTR_POOL_TOPIC_TEMPLATES");

const POOL_TOPICS: [&str; 5] = [
    TOPIC_SHARES,
    TOPIC_TEMPLATES,
    TOPIC_BLOCKS,
    TOPIC_CONTROL,
    TOPIC_MEMPOOL,
];

// Pool node config: GossipSub on, no public bootstrap, loopback swarm on an
// ephemeral port, no DHT (peers are connected explicitly), mDNS on for LAN.
// Version.AgentSuffix identifies pool nodes as kubo/<ver>/gnostr/pool/v1 on
// /api/v0/id and libp2p identify. __AGENT_SUFFIX__ is substituted at startup.
const POOL_CONFIG: &str = r#"{
    "Pubsub": { "Enabled": true, "Router": "gossipsub" },
    "Bootstrap": [],
    "Addresses": { "Swarm": ["/ip4/127.0.0.1/tcp/0"] },
    "Routing": { "Type": "none" },
    "Discovery": { "MDNS": { "Enabled": true } },
    "Version": { "AgentSuffix": "__AGENT_SUFFIX__" }
}"#;

fn main() {
    if std::env::args().skip(1).any(|a| a == "-V" || a == "--version") {
        println!(
            "gnostr-pool-dashboard {} ({})",
            env!("CARGO_PKG_VERSION"),
            env!("BUILD_GIT_HASH")
        );
        return;
    }
    println!("kubo version: {}", gnostr_pool_ffi::version());

    let repo = std::env::var("POOL_DASHBOARD_REPO").unwrap_or_else(|_| {
        std::env::temp_dir()
            .join("gnostr-pool-dashboard")
            .to_string_lossy()
            .to_string()
    });

    if !std::path::Path::new(&repo).join("config").exists() {
        if let Err(e) = gnostr_pool_ffi::init_repo_with_config(
            &repo,
            &POOL_CONFIG.replace("__AGENT_SUFFIX__", AGENT_SUFFIX),
        ) {
            eprintln!("init repo failed: {e}");
            return;
        }
        println!("initialized pool repo at {repo}");
    } else {
        println!("reusing repo at {repo}");
        // Existing repos predate the suffix in POOL_CONFIG; apply it now so
        // the agent identity is right regardless of when the repo was made.
        match gnostr_pool_ffi::run_command(
            &repo,
            &format!("config Version.AgentSuffix {AGENT_SUFFIX}"),
        ) {
            Ok(_) => {}
            Err(e) => eprintln!("warning: could not set agent suffix: {e}"),
        }
    }

    let node = match Node::start(&repo, true) {
        Ok(n) => n,
        Err(e) => {
            eprintln!("node start failed: {e}");
            return;
        }
    };
    // Shared with the heartbeat thread below.
    let node = std::sync::Arc::new(node);
    println!("peer id: {:?}", node.peer_id());

    // Join the pool swarm if a coordinator address is given.
    if let Ok(coord) = std::env::var("POOL_COORDINATOR") {
        if node.connect(&coord) {
            println!("connected to coordinator: {coord}");
        } else {
            eprintln!(
                "warning: connect to {coord} failed: {:?}",
                gnostr_pool_ffi::last_error()
            );
        }
    }

    // Join all pool topics so this node is part of each mesh even before the
    // UI is opened (the UI additionally streams via /api/v0/pubsub/sub).
    let mut subs = Vec::new();
    for topic in POOL_TOPICS {
        match node.pubsub_subscribe(topic) {
            Ok(sub) => subs.push(sub),
            Err(e) => eprintln!("warning: subscribe {topic}: {e}"),
        }
    }

    // Publish a health heartbeat like every other pool node, so the
    // dashboard itself is a named, stale-detectable citizen of the mesh
    // graph (a quiet dashboard otherwise lingers on the graph as an
    // anonymous node forever).
    {
        let peer = node.peer_id().unwrap_or_default();
        let node = std::sync::Arc::clone(&node);
        thread::spawn(move || loop {
            let ts = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let payload = format!(
                "{{\"type\":\"health\",\"pool\":\"dashboard\",\"peer\":\"{peer}\",\"proto\":\"{PROTO_ID}\",\"ts\":{ts}}}"
            );
            let _ = node.pubsub_publish(TOPIC_CONTROL, payload.as_bytes());
            thread::sleep(Duration::from_secs(5));
        });
    }

    // Mount the vendored dashboard assets and serve API + dashboard on a
    // non-default port. NOTE: start_api exposes the writable CoreAPI; this
    // binds loopback only, and the port is non-default per repo policy.
    let dash_dir = concat!(env!("CARGO_MANIFEST_DIR"), "/dashboard");
    if !node.add_static("/dashboard", dash_dir) {
        eprintln!("warning: failed to mount dashboard assets");
    }

    let port =
        std::env::var("POOL_DASHBOARD_PORT").unwrap_or_else(|_| "8199".into());
    let listen = format!("/ip4/127.0.0.1/tcp/{port}");
    match node.start_api(&listen) {
        Some(_addr) => {
            println!("dashboard:   http://127.0.0.1:{port}/dashboard/");
            println!("kubo WebUI:  http://127.0.0.1:{port}/webui");
            println!("Press Ctrl-C to stop.");
            loop {
                // Keep subscriptions alive and the process running.
                let _ = &subs;
                thread::sleep(Duration::from_secs(1));
            }
        }
        None => eprintln!("start_api failed: {:?}", gnostr_pool_ffi::last_error()),
    }
}
