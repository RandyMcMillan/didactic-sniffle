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

use gnostr_pool::{self, Node};
use std::thread;
use std::time::Duration;

const POOL_TOPICS: [&str; 5] = [
    "gnostr-pool/shares/v1",
    "gnostr-pool/templates/v1",
    "gnostr-pool/blocks/v1",
    "gnostr-pool/control/v1",
    "gnostr-pool/mempool/v1",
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

// Agent suffix identifying pool nodes (kubo's Version.AgentSuffix knob —
// the "kubo/" prefix stays because the transport still is kubo). Keep in
// sync with gnostr_pool's AGENT_SUFFIX / the run script's PROTO_ID.
const AGENT_SUFFIX: &str = "gnostr/pool/v1";

fn main() {
    println!("kubo version: {}", gnostr_pool::version());

    let repo = std::env::var("POOL_DASHBOARD_REPO").unwrap_or_else(|_| {
        std::env::temp_dir()
            .join("gnostr-pool-dashboard")
            .to_string_lossy()
            .to_string()
    });

    if !std::path::Path::new(&repo).join("config").exists() {
        if let Err(e) =
            gnostr_pool::init_repo_with_config(&repo, &POOL_CONFIG.replace("__AGENT_SUFFIX__", AGENT_SUFFIX))
        {
            eprintln!("init repo failed: {e}");
            return;
        }
        println!("initialized pool repo at {repo}");
    } else {
        println!("reusing repo at {repo}");
        // Existing repos predate the suffix in POOL_CONFIG; apply it now so
        // the agent identity is right regardless of when the repo was made.
        match gnostr_pool::run_command(&repo, &format!("config Version.AgentSuffix {AGENT_SUFFIX}")) {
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
    println!("peer id: {:?}", node.peer_id());

    // Join the pool swarm if a coordinator address is given.
    if let Ok(coord) = std::env::var("POOL_COORDINATOR") {
        if node.connect(&coord) {
            println!("connected to coordinator: {coord}");
        } else {
            eprintln!(
                "warning: connect to {coord} failed: {:?}",
                gnostr_pool::last_error()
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

    // Mount the vendored dashboard assets and serve API + dashboard on a
    // non-default port. NOTE: start_api exposes the writable CoreAPI; this
    // binds loopback only, and the port is non-default per repo policy.
    let dash_dir = concat!(env!("CARGO_MANIFEST_DIR"), "/dashboard");
    if !node.add_static("/dashboard", dash_dir) {
        eprintln!("warning: failed to mount dashboard assets");
    }

    let port = std::env::var("POOL_DASHBOARD_PORT").unwrap_or_else(|_| "8199".into());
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
        None => eprintln!("start_api failed: {:?}", gnostr_pool::last_error()),
    }
}
