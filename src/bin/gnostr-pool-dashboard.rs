//! Pool dashboard — serves the gnostr-pool dashboard (local miner view +
//! network view) from an FFI kubo node.
//!
//! Thin wrapper over `gnostr_pool_ffi::dashboard`: the module owns the node
//! lifecycle (repo init/heal, pool-topic subscriptions, heartbeat, asset
//! mount, API bind). This binary handles `-V`, the env knobs, the optional
//! orchestrator dial, and the park-forever loop.
//!
//! The dashboard is plain HTML/JS mounted at /dashboard/ and talks to the
//! same-origin Kubo CoreAPI (/api/v0/...) this node exposes. No CDN, no npm,
//! no Helia: the browser uses the node's API directly.
//!
//! Env:
//!   POOL_DASHBOARD_REPO  repo path (default: temp dir; repo is reused across runs)
//!   POOL_ORCHESTRATOR     multiaddr of the pool orchestrator to connect to,
//!                        e.g. /ip4/127.0.0.1/tcp/4101/p2p/<peer-id>
//!   POOL_DASHBOARD_PORT  API/dashboard port (default: 8199, non-default per
//!                        repo policy)

use gnostr_pool_ffi::{self, dashboard::Dashboard};

fn main() {
    if std::env::args()
        .skip(1)
        .any(|a| a == "-V" || a == "--version")
    {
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
    let port: u16 = std::env::var("POOL_DASHBOARD_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(8199);
    let assets =
        std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/dashboard"));

    // The chain the orchestrator mines (empty when standalone): topics are
    // chain-scoped, so the dashboard joins exactly the mesh it belongs to.
    let chain = std::env::var("POOL_DASHBOARD_CHAIN").unwrap_or_default();
    let topics = std::env::var("POOL_DASHBOARD_PROTOCOL_KEY")
        .ok()
        .filter(|k| !k.trim().is_empty())
        .map(|k| gnostr_pool_ffi::topics::MeshTopics::from_key(&k, &chain))
        .unwrap_or_else(|| {
            gnostr_pool_ffi::topics::MeshTopics::derive(None, &chain)
        });
    if let Some(k) = &topics.key {
        println!("dashboard on private protocol mesh {k}");
    }

    let scope =
        std::env::var("POOL_DASHBOARD_SCOPE").unwrap_or_else(|_| chain.clone());
    let spec = gnostr_pool_ffi::heartbeat::HeartbeatSpec {
        name: "dashboard".into(),
        ident: String::new(),
        peer: String::new(),
        role: "dashboard".into(),
        cluster: std::env::var("POOL_DASHBOARD_CLUSTER")
            .unwrap_or_else(|_| "standalone".into()),
        chain: std::env::var("POOL_DASHBOARD_NETWORK")
            .unwrap_or_else(|_| chain.clone()),
        scope,
        proto_id: topics.proto_id.clone(),
        private: topics.key.is_some(),
        enforce_anchor: std::env::var("POOL_DASHBOARD_ENFORCE_ANCHOR")
            .unwrap_or_else(|_| "off".into()),
        swarm_port: None,
        sv2_port: None,
        payout_pubkey: None,
    };
    let dash = match Dashboard::start_with_spec(
        std::path::Path::new(&repo),
        assets,
        port,
        &topics,
        spec,
    ) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("dashboard start failed: {e}");
            return;
        }
    };
    println!("peer id: {:?}", dash.peer_id());

    // Join the pool swarm if a orchestrator address is given.
    if let Ok(orch) = std::env::var("POOL_ORCHESTRATOR") {
        if dash.connect(&orch) {
            println!("connected to orchestrator: {orch}");
        } else {
            eprintln!(
                "warning: connect to {orch} failed: {:?}",
                gnostr_pool_ffi::last_error()
            );
        }
    }

    // NOTE: start_api exposes the writable CoreAPI; the module binds loopback
    // only, on the non-default port passed above (8199 in the demo).
    // The read-only tx lookup behind tx.html rides its own loopback
    // port (dashboard::TX_LOOKUP_PORT), proxying getrawtransaction
    // from the chain node.
    gnostr_pool_ffi::dashboard::start_tx_lookup(
        gnostr_pool_ffi::chain::RPC_PORT,
    );
    println!("dashboard:   http://127.0.0.1:{port}/dashboard/");
    println!("kubo WebUI:  http://127.0.0.1:{port}/webui");
    println!("Press Ctrl-C to stop.");
    loop {
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
}
