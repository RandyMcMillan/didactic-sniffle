//! Backend-selector mesh validation — the first rung of the #49 soak
//! ladder (docs/CIPFS_MIGRATION.md). Boots two nodes through
//! `ipfs_node::claim_and_start` — the REAL launch path the orchestrator
//! uses, including the GNOSTR_POOL_BACKEND selector — and round-trips
//! pubsub across the grafted mesh. (tests/ffi_mesh.rs boots Node::start
//! directly and stays the kubo-FFI harness; THIS test follows the
//! selector.)
//!
//! Run on either backend:
//!
//!   cargo test --test backend_mesh -- --ignored
//!
//!   GNOSTR_POOL_BACKEND=cipfs cargo test --features cipfs-backend \
//!       --test backend_mesh -- --ignored

use gnostr_pool_ffi::ipfs_node::{self, NodeKind};
use gnostr_pool_ffi::node_ops::NodeOps;
use std::time::Duration;

#[test]
#[ignore = "boots real in-process nodes"]
fn claimed_nodes_roundtrip() {
    let backend =
        std::env::var("GNOSTR_POOL_BACKEND").unwrap_or_else(|_| "kubo".into());
    println!("backend under test: {backend}");
    let home = std::env::temp_dir()
        .join(format!("backend-mesh-{}", std::process::id()));
    std::fs::create_dir_all(&home).unwrap();
    let mut skip = Vec::new();
    let mut locks = Vec::new();

    let a = ipfs_node::claim_and_start(
        NodeKind::Miner,
        &mut skip,
        &mut locks,
        false,
        &home,
        "regtest",
    )
    .expect("node a claims and starts");
    let b = ipfs_node::claim_and_start(
        NodeKind::Miner,
        &mut skip,
        &mut locks,
        false,
        &home,
        "regtest",
    )
    .expect("node b claims and starts");
    println!(
        "a={} (swarm {}) b={} (swarm {})",
        a.peer, a.swarm, b.peer, b.swarm
    );

    let addr = format!("/ip4/127.0.0.1/tcp/{}/p2p/{}", b.swarm, b.peer);
    a.handle.connect(&addr).expect("a dials b");

    let topic = "gnostr-pool/backend-mesh/v1";
    let sa = a.handle.pubsub_subscribe(topic).expect("sub a");
    let sb = b.handle.pubsub_subscribe(topic).expect("sub b");

    let mut grafted = false;
    for _ in 0..20 {
        std::thread::sleep(Duration::from_secs(1));
        let pa = a.handle.pubsub_peers(topic).unwrap_or_default();
        let pb = b.handle.pubsub_peers(topic).unwrap_or_default();
        if !pa.is_empty() && !pb.is_empty() {
            grafted = true;
            break;
        }
    }
    assert!(grafted, "mesh grafted on {backend}");

    a.handle.pubsub_publish(topic, b"ping").expect("publish a");
    let mut got = false;
    for _ in 0..15 {
        if let Ok(Some(m)) = sb.next(Duration::from_secs(1)) {
            if m.data == b"ping" {
                got = true;
                break;
            }
        }
    }
    assert!(got, "a -> b delivered on {backend}");

    b.handle.pubsub_publish(topic, b"pong").expect("publish b");
    let mut got2 = false;
    for _ in 0..15 {
        if let Ok(Some(m)) = sa.next(Duration::from_secs(1)) {
            if m.data == b"pong" {
                got2 = true;
                break;
            }
        }
    }
    assert!(got2, "b -> a delivered on {backend}");

    a.handle.stop();
    b.handle.stop();
    let _ = std::fs::remove_dir_all(&home);
    println!("claimed_nodes_roundtrip: both directions delivered on {backend}");
}
