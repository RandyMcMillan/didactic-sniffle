//! Dashboard-as-peer interop coverage. The dashboard is technically a
//! peer (src/dashboard.rs): an in-process kubo node that joins every
//! chain-scoped pool topic mesh, publishes a health heartbeat the pools'
//! BFT time sync samples, and serves the UI plus the loopback CoreAPI
//! the browser streams from. These tests pin that contract end to end:
//!
//!   1. the UI is served (static mount),
//!   2. the same-origin CoreAPI answers and identifies the peer,
//!   3. the peer is subscribed to every pool topic (how it reads the
//!      chain),
//!   4. dashboard -> pool: its health heartbeat reaches a pool node's
//!      control subscription with the exact schema time_sync consumes,
//!   5. pool -> dashboard: a pool-published message streams out of the
//!      dashboard's /api/v0/pubsub/sub — the browser's data path.
//!
//! Ignored by default (boots real kubo nodes via the FFI):
//!
//!   cargo test --test dashboard_interop -- --ignored

use gnostr_pool_ffi::dashboard::Dashboard;
use gnostr_pool_ffi::topics::MeshTopics;
use gnostr_pool_ffi::{init_repo, Node};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn test_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "gnostr-dash-test-{}-{}-{}",
        tag,
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Boot a bare pool-side node: pubsub on, no discovery, explicit
/// connects only (the ffi_mesh recipe, via a plain JSON config patch —
/// the same mechanism dashboard::heal_agent_suffix uses).
fn spawn_pool_node(home: &Path, name: &str) -> (Node, String, u16) {
    let dir = home.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    init_repo(&dir.to_string_lossy()).expect("init_repo");
    let swarm_port = free_port();
    let cfg_path = dir.join("config");
    let mut cfg: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(&cfg_path).unwrap(),
    )
    .unwrap();
    cfg["Pubsub"] =
        serde_json::json!({"Enabled": true, "Router": "gossipsub"});
    cfg["Bootstrap"] = serde_json::json!([]);
    cfg["Routing"] = serde_json::json!({"Type": "none"});
    cfg["Discovery"] = serde_json::json!({"MDNS": {"Enabled": false}});
    cfg["Swarm"] = serde_json::json!({
        "EnableHolePunching": false,
        "RelayClient": {"Enabled": false},
        "RelayService": {"Enabled": false},
    });
    cfg["Addresses"] = serde_json::json!(
        {"Swarm": [format!("/ip4/127.0.0.1/tcp/{swarm_port}")]}
    );
    std::fs::write(
        &cfg_path,
        serde_json::to_string_pretty(&cfg).unwrap(),
    )
    .unwrap();
    let node =
        Node::start(&dir.to_string_lossy(), true).expect("pool node start");
    let peer = node.peer_id().expect("pool peer id");
    (node, peer, swarm_port)
}

#[test]
#[ignore = "boots real kubo nodes via the FFI"]
fn dashboard_peer_interop() {
    let home = test_dir("interop");
    let topics = MeshTopics::derive(None, "regtest");
    let port = free_port();
    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("dashboard");
    let dash =
        Dashboard::start(&home.join("dash-repo"), &assets, port, &topics,
            "regtest")
        .expect("dashboard start");
    let base = format!("http://127.0.0.1:{port}");
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();

    // 1. The UI is served from the static mount.
    let body = client
        .get(format!("{base}/dashboard/"))
        .send()
        .expect("GET /dashboard/")
        .text()
        .unwrap();
    assert!(
        body.contains("<title>gnostr-pool Dashboard</title>"),
        "the dashboard HTML is served from the static mount"
    );

    // 2. The same-origin CoreAPI answers and identifies the peer.
    let dash_peer = dash.peer_id().expect("dashboard peer id");
    let id = client
        .post(format!("{base}/api/v0/id"))
        .send()
        .expect("POST /api/v0/id")
        .text()
        .unwrap();
    assert!(
        id.contains(&dash_peer),
        "/api/v0/id reports the dashboard peer {dash_peer}"
    );

    // 3. The peer joined every chain-scoped pool topic mesh — this is
    // how the dashboard "reads the chain" (AGENTS.md wire-identity note).
    // The API answers with multibase base64url topic forms (the
    // verified topics codec), so compare against the encoded names.
    let subs = client
        .post(format!("{base}/api/v0/pubsub/ls"))
        .send()
        .expect("POST /api/v0/pubsub/ls")
        .text()
        .unwrap();
    for t in topics.all() {
        let encoded = gnostr_pool_ffi::topics::encode_topic(t);
        assert!(
            subs.contains(&encoded),
            "dashboard subscribed to {t} (wire form {encoded})"
        );
    }

    // 4. Dashboard -> pool: connect the two peers and receive the
    // dashboard's 5s health heartbeat on the pool node's control
    // subscription, with the exact schema the time-sync sidecar samples
    // (type/peer/proto/chain/ts — src/time_sync.rs).
    let (pool, pool_peer, pool_port) = spawn_pool_node(&home, "pool-0");
    let dash_addr =
        format!("/ip4/127.0.0.1/tcp/{pool_port}/p2p/{pool_peer}");
    assert!(dash.connect(&dash_addr), "dashboard dials the pool peer");
    let deadline = Instant::now() + Duration::from_secs(15);
    while !pool
        .swarm_peers()
        .iter()
        .any(|p| p.contains(&dash_peer))
    {
        assert!(Instant::now() < deadline, "pool never saw the dashboard");
        std::thread::sleep(Duration::from_millis(200));
    }
    let ctrl = topics.control.clone();
    let sub = pool.pubsub_subscribe(&ctrl).expect("pool subscribe");
    let deadline = Instant::now() + Duration::from_secs(30);
    let heartbeat = loop {
        let remaining =
            deadline.saturating_duration_since(Instant::now());
        assert!(!remaining.is_zero(), "no dashboard heartbeat received");
        match sub.next(remaining.min(Duration::from_secs(10))) {
            Ok(Some(m)) if m.from == dash_peer => break m,
            Ok(_) => continue,
            Err(e) => panic!("subscription errored: {e}"),
        }
    };
    let hb: serde_json::Value =
        serde_json::from_slice(&heartbeat.data).expect("heartbeat JSON");
    assert_eq!(hb["type"].as_str(), Some("health"));
    assert_eq!(hb["peer"].as_str(), Some(dash_peer.as_str()));
    assert_eq!(hb["chain"].as_str(), Some("regtest"));
    assert_eq!(hb["proto"].as_str(), Some(topics.proto_id.as_str()));
    assert!(hb["ts"].as_u64().unwrap_or(0) > 0);

    // 5. Pool -> dashboard: subscribe THROUGH the dashboard's API (the
    // browser's streaming data path) and receive a pool-published
    // message. This kubo requires multibase topic args and answers with
    // multibase data fields — both are the verified topics codec's
    // wire form. The subscription only delivers post-open publishes,
    // so publish in a retry loop while reading.
    let payload = format!(
        "{{\"type\":\"health\",\"pool\":\"pool-0\",\"peer\":\"{pool_peer}\",\"ts\":1}}"
    );
    let want_wire = gnostr_pool_ffi::topics::encode_topic(&payload);
    let encoded_topic = gnostr_pool_ffi::topics::encode_topic(&ctrl);
    let mut stream =
        TcpStream::connect(("127.0.0.1", port)).expect("stream connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    write!(
        stream,
        "POST /api/v0/pubsub/sub?arg={encoded_topic} HTTP/1.1\r\n\
         Host: 127.0.0.1:{port}\r\nContent-Length: 0\r\n\r\n"
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        assert!(
            Instant::now() < deadline,
            "the pool message never streamed through the dashboard API"
        );
        // (Re)publish: gossipsub drops publishes that race mesh formation.
        pool.pubsub_publish(&ctrl, payload.as_bytes())
            .expect("pool publish");
        match stream.read(&mut chunk) {
            Ok(0) => panic!("dashboard API stream closed early"),
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if String::from_utf8_lossy(&buf).contains(&want_wire) {
                    break;
                }
            }
            Err(_) => continue, // read timeout: publish again
        }
    }

    drop(sub);
    pool.stop();
    drop(dash);
    let _ = std::fs::remove_dir_all(&home);
}
