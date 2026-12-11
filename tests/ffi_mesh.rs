//! FFI integration tests: real in-process kubo nodes through the library.
//!
//! These tests boot actual kubo nodes via the Go FFI (`Node::start`), wire
//! them into meshes, and verify peer connectivity and pubsub propagation —
//! the first automated coverage of the module layer above the raw binding
//! (the `ipfs/test/rust-ffi-test` harness covers the binding itself).
//!
//! They are `#[ignore]`d by default (each boots real nodes and takes
//! seconds): run them explicitly with:
//!
//!     cargo test --test ffi_mesh -- --ignored
//!     cargo test --test ffi_mesh -- --ignored --nocapture   # verbose
//!
//! Scaling: `mesh_propagates_to_all` takes its node count from
//! GNOSTR_TEST_MESH_N (default 5). The linear-topology test goes higher:
//!
//!     GNOSTR_TEST_MESH_N=60 cargo test --test ffi_mesh -- --ignored linear

use gnostr_pool_ffi::ipfs_node::patch_config;
use gnostr_pool_ffi::{init_repo, Node};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A node plus its bookkeeping for the test.
struct TestNode {
    node: Node,
    peer: String,
    swarm_port: u16,
    #[allow(dead_code)]
    dir: PathBuf,
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn test_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "gnostr-ffi-test-{}-{}-{}",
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

/// Boot one LAN-mode node: pubsub on, mDNS off (deterministic topology —
/// peers come only from explicit connects), no bootstrap/routing, relay and
/// hole-punch stacks off (they kill core.NewNode under the FFI — see
/// ipfs_node::ipfs_node_init).
fn spawn_node(home: &Path, name: &str) -> TestNode {
    let dir = home.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    init_repo(&dir.to_string_lossy()).expect("init_repo");

    let swarm_port = free_port();
    patch_config(
        &dir,
        vec![
            (vec!["Pubsub", "Enabled"], true.into()),
            (vec!["Discovery", "MDNS", "Enabled"], false.into()),
            (vec!["Swarm", "EnableHolePunching"], false.into()),
            (vec!["Swarm", "RelayClient", "Enabled"], false.into()),
            (vec!["Swarm", "RelayService", "Enabled"], false.into()),
            (vec!["Bootstrap"], serde_json::json!([])),
            (vec!["Routing", "Type"], "none".into()),
            (
                vec!["Addresses", "Swarm"],
                serde_json::json!([format!("/ip4/127.0.0.1/tcp/{swarm_port}")]),
            ),
        ],
    );

    let node = Node::start(&dir.to_string_lossy(), true)
        .unwrap_or_else(|e| panic!("{name}: node start failed: {e}"));
    let peer = node
        .peer_id()
        .unwrap_or_else(|| panic!("{name}: no peer id right after start"));
    TestNode {
        node,
        peer,
        swarm_port,
        dir,
    }
}

fn connect(a: &TestNode, b: &TestNode) {
    let addr = format!("/ip4/127.0.0.1/tcp/{}/p2p/{}", b.swarm_port, b.peer);
    assert!(
        a.node.connect(&addr),
        "{} -> {} connect failed ({addr})",
        a.peer,
        b.peer
    );
}

/// Dial is async on the swarm; wait until `a` reports `b` as a peer.
fn wait_connected(a: &TestNode, b: &TestNode, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if a.node.swarm_peers().iter().any(|p| p.contains(&b.peer)) {
            return;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    panic!(
        "{} never saw {} in swarm peers",
        &a.peer[..12.min(a.peer.len())],
        &b.peer[..12.min(b.peer.len())]
    );
}

/// Wait until the publisher's gossipsub mesh for `topic` includes `want`
/// peers. Publishing before the mesh forms silently drops messages.
fn wait_pubsub_mesh(
    publisher: &Node,
    topic: &str,
    want: &[String],
    timeout: Duration,
) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Ok(peers) = publisher.pubsub_peers(topic) {
            if want
                .iter()
                .all(|w| peers.iter().any(|p| p.contains(w.as_str())))
            {
                return;
            }
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    let have = publisher.pubsub_peers(topic).unwrap_or_default().join(", ");
    panic!(
        "pubsub mesh never formed: want {} peers, have [{have}]",
        want.len()
    );
}

fn short(peer: &str) -> &str {
    &peer[..12.min(peer.len())]
}

/// Poll a subscription until a message from `from` arrives, skipping any
/// others (a node's own subscription also receives its own publishes).
fn recv_from(
    sub: &gnostr_pool_ffi::PubSubSubscription,
    from: &str,
    timeout: Duration,
) -> Vec<u8> {
    let deadline = Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(
            !remaining.is_zero(),
            "timed out waiting for a message from {from}"
        );
        let msg = sub
            .next(remaining)
            .expect("next errored")
            .expect("subscription closed before the expected message");
        if msg.from == from {
            return msg.data;
        }
    }
}

/// Publish with retry until the payload crosses to the subscriber: a
/// gossipsub publish that races mesh formation is dropped forever (no
/// retransmission), so readiness alone cannot guarantee first-packet
/// delivery. Each attempt is a fresh message (new sequence number), and
/// mismatched messages are skipped.
fn publish_with_retry(
    publisher: &Node,
    sub: &gnostr_pool_ffi::PubSubSubscription,
    topic: &str,
    payload: &[u8],
    from: &str,
    timeout: Duration,
) {
    let deadline = Instant::now() + timeout;
    loop {
        publisher.pubsub_publish(topic, payload).expect("publish");
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(!remaining.is_zero(), "message never crossed the chain");
        match sub.next(remaining.min(Duration::from_secs(5))) {
            Ok(Some(msg)) if msg.from == from && msg.data == payload => return,
            Ok(Some(_)) | Ok(None) => continue, // keep retrying
            Err(e) => panic!("next errored: {e}"),
        }
    }
}

/// Starter test: two nodes, one dial, identity + one pubsub round-trip.
#[test]
#[ignore = "boots real kubo nodes via the FFI"]
fn two_nodes_pubsub_roundtrip() {
    let home = test_dir("two");
    let alice = spawn_node(&home, "alice");
    let bob = spawn_node(&home, "bob");

    connect(&alice, &bob);
    wait_connected(&alice, &bob, Duration::from_secs(15));
    wait_connected(&bob, &alice, Duration::from_secs(15));

    let topic = format!("gnostr-test/two/{}", std::process::id());
    let alice_sub = Arc::new(
        alice
            .node
            .pubsub_subscribe(&topic)
            .expect("alice subscribe"),
    );
    let bob_sub =
        Arc::new(bob.node.pubsub_subscribe(&topic).expect("bob subscribe"));

    // Both ends subscribed; wait for the mesh to include both peers.
    wait_pubsub_mesh(
        &alice.node,
        &topic,
        &[bob.peer.clone()],
        Duration::from_secs(30),
    );

    let payload = b"hello ffi mesh".to_vec();
    alice
        .node
        .pubsub_publish(&topic, &payload)
        .expect("alice publish");

    // Bob must receive it, attributed to Alice's peer id.
    let data = recv_from(&*bob_sub, &alice.peer, Duration::from_secs(20));
    assert_eq!(data, payload, "payload corrupted in transit");

    // The other direction too (gossipsub is symmetric here).
    bob.node
        .pubsub_publish(&topic, b"reply")
        .expect("bob publish");
    let reply = recv_from(&*alice_sub, &bob.peer, Duration::from_secs(20));
    assert_eq!(reply, b"reply");

    match Arc::try_unwrap(alice_sub) {
        Ok(sub) => sub.unsubscribe().expect("alice unsubscribe"),
        Err(_) => panic!("alice_sub still shared"),
    }
    drop(bob_sub);
    alice.node.stop();
    bob.node.stop();
    let _ = std::fs::remove_dir_all(&home);
}

/// Small mesh: full connect, one publisher, every other node must receive.
/// Node count via GNOSTR_TEST_MESH_N (default 5).
#[test]
#[ignore = "boots real kubo nodes via the FFI"]
fn mesh_propagates_to_all() {
    let n: usize = std::env::var("GNOSTR_TEST_MESH_N")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(5);
    assert!(n >= 2, "mesh needs at least 2 nodes");
    let home = test_dir("mesh");
    let nodes: Vec<TestNode> = (0..n)
        .map(|i| spawn_node(&home, &format!("node-{i}")))
        .collect();

    // Full mesh (small n only — this is O(n^2) dials).
    assert!(n <= 12, "full mesh is O(n^2); use linear_mesh for larger n");
    for a in &nodes {
        for b in &nodes {
            if a.peer != b.peer {
                connect(a, b);
            }
        }
    }
    for a in &nodes {
        for b in &nodes {
            if a.peer != b.peer {
                wait_connected(a, b, Duration::from_secs(15));
            }
        }
    }

    let topic = format!("gnostr-test/mesh/{}", std::process::id());
    let publisher = &nodes[0];
    let subscribers: Vec<_> = nodes[1..]
        .iter()
        .map(|n| Arc::new(n.node.pubsub_subscribe(&topic).expect("subscribe")))
        .collect();

    let want: Vec<String> = nodes[1..].iter().map(|n| n.peer.clone()).collect();
    wait_pubsub_mesh(&publisher.node, &topic, &want, Duration::from_secs(60));

    let payload = format!("block-for-mesh-{}", std::process::id()).into_bytes();
    publisher
        .node
        .pubsub_publish(&topic, &payload)
        .expect("publish");

    let deadline = Instant::now() + Duration::from_secs(30);
    for (sub, node) in subscribers.iter().zip(&nodes[1..]) {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let msg =
            sub.next(remaining)
                .expect("next errored")
                .unwrap_or_else(|| {
                    panic!(
                        "{} never received the mesh message",
                        short(&node.peer)
                    )
                });
        assert_eq!(msg.data, payload);
        assert_eq!(
            msg.from,
            publisher.peer,
            "{} got the message from the wrong sender",
            short(&node.peer)
        );
    }

    for n in &nodes {
        n.node.stop();
    }
    let _ = std::fs::remove_dir_all(&home);
}

/// Larger-network simulation seed: a linear chain topology (node i dials
/// node i-1 only — O(n) dials, gossipsub relays down the line). Scales to
/// GNOSTR_TEST_MESH_N=60+ without the dial storm. The publisher is node 0
/// and the assertion target is the LAST node: propagation across the whole
/// chain must arrive intact and attributed.
#[test]
#[ignore = "boots many real kubo nodes via the FFI; set GNOSTR_TEST_MESH_N"]
fn linear_mesh_propagates_end_to_end() {
    let n: usize = std::env::var("GNOSTR_TEST_MESH_N")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(20);
    assert!(n >= 2, "chain needs at least 2 nodes");
    let home = test_dir("linear");
    let nodes: Vec<TestNode> = (0..n)
        .map(|i| spawn_node(&home, &format!("node-{i:03}")))
        .collect();

    // Chain: i -> i-1. Gossipsub gossip does the rest.
    for w in nodes.windows(2) {
        connect(&w[1], &w[0]);
    }
    for w in nodes.windows(2) {
        wait_connected(&w[1], &w[0], Duration::from_secs(15));
        // give the reverse direction a moment for the gossip mesh
        wait_connected(&w[0], &w[1], Duration::from_secs(15));
    }

    // The real pool mesh subscribes EVERY node to the pool topics, and a
    // chain must too: gossipsub subscription announcements travel one hop,
    // so a lone tail subscription never reaches the publisher and its
    // fanout would be empty. With all nodes subscribed, meshes form hop by
    // hop along the chain and a publish relays down the line.
    let topic = format!("gnostr-test/linear/{}", std::process::id());
    let publisher = &nodes[0];
    // Subscribe tail-first so the publisher joins last and its mesh grafts
    // toward already-subscribed neighbors at subscribe time.
    let subs: Vec<_> = nodes
        .iter()
        .rev()
        .map(|n| Arc::new(n.node.pubsub_subscribe(&topic).expect("subscribe")))
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();

    // Readiness: every node must see its neighbors' subscriptions — that
    // is the SUB announcements having propagated along the whole chain.
    let deadline = Instant::now() + Duration::from_secs(120);
    for (i, node) in nodes.iter().enumerate() {
        while node
            .node
            .pubsub_peers(&topic)
            .map(|p| p.is_empty())
            .unwrap_or(true)
        {
            assert!(
                Instant::now() < deadline,
                "node {i} never saw a subscribed neighbor after 120s"
            );
            std::thread::sleep(Duration::from_millis(300));
        }
    }

    // Delivery across the chain is the only reliable mesh-formed signal,
    // and first packets can race mesh formation — so publish with retry.
    let payload = format!("chain-tip-{n}-{}", std::process::id()).into_bytes();
    publish_with_retry(
        &publisher.node,
        &subs[n - 1],
        &topic,
        &payload,
        &publisher.peer,
        Duration::from_secs(120),
    );

    for node in &nodes {
        node.node.stop();
    }
    let _ = std::fs::remove_dir_all(&home);
}

/// Byzantine clock injectors on the live transport — the Marzullo
/// coverage theorem's live analog (docs/BFT_TIME.md §5.1 and §3.2,
/// machine-checked in spec/lean/GnostrBftTime.lean): f lying heartbeat
/// publishers among 2f+1 cannot move the consensus window off the
/// truth; f+1 liars break the coverage precondition and move it — but
/// the slew clamp still bounds the correction. The strategy doc's
/// "Larger network simulation" next phase, first increment: the
/// injector + assertion pattern at f=1, n=3.
#[test]
#[ignore = "boots real kubo nodes via the FFI"]
fn byzantine_clock_injectors() {
    use gnostr_pool_ffi::bft_time::{ClockStatus, Estimation, SyncState};
    use gnostr_pool_ffi::bft_time_spec::model_window;
    use gnostr_pool_ffi::time_sync::system_unix;

    let f = 1usize;
    let n_pub = 2 * f + 1; // heartbeat senders: 2 honest + 1 liar at f=1
    let home = test_dir("byz-clock");
    let nodes: Vec<TestNode> = (0..=n_pub)
        .map(|i| spawn_node(&home, &format!("node-{i}")))
        .collect();
    let observer = &nodes[0];
    for p in &nodes[1..] {
        connect(observer, p);
    }
    for p in &nodes[1..] {
        wait_connected(observer, p, Duration::from_secs(15));
    }

    let topic = format!("gnostr-test/byz-clock/{}", std::process::id());
    let sub =
        Arc::new(observer.node.pubsub_subscribe(&topic).expect("subscribe"));

    // Publish the heartbeats over the real mesh: honest publishers
    // advertise true time, the Byzantine one advertises now + 1h. The
    // retry helper proves each payload crossed the transport.
    let lie = 3600.0f64;
    let mut advertised: Vec<f64> = Vec::new();
    for (i, p) in nodes[1..].iter().enumerate() {
        let ts = system_unix() + if i + 1 == n_pub { lie } else { 0.0 };
        advertised.push(ts);
        let payload = format!(
            "{{\"type\":\"health\",\"peer\":\"{}\",\"ts\":{ts}}}",
            p.peer
        );
        publish_with_retry(
            &p.node,
            &sub,
            &topic,
            payload.as_bytes(),
            &p.peer,
            Duration::from_secs(30),
        );
    }

    // Estimates exactly as the time-sync sidecar builds them (fresh
    // samples: accuracy = the 0.5s base bound, age ~ 0).
    let now = system_unix();
    let estimates: Vec<Estimation> = advertised
        .iter()
        .map(|&ts| Estimation {
            d: ts - now,
            a: 0.5,
        })
        .collect();

    // The verified model in a shifted Nat frame (all bounds positive):
    // within budget, the window covers the truth.
    let frame = 4000.0f64;
    let to_ms = |x: f64| ((x + frame) * 1000.0).round() as u64;
    let truth = to_ms(0.0);
    let window_of = |es: &[Estimation]| {
        let lowers: Vec<u64> = es.iter().map(|e| to_ms(e.d - e.a)).collect();
        let uppers: Vec<u64> = es.iter().map(|e| to_ms(e.d + e.a)).collect();
        model_window(&lowers, &uppers, f)
    };
    let (m_min, m_max) =
        window_of(&estimates).expect("window exists within budget");
    assert!(
        m_min <= truth && truth <= m_max,
        "window_covers_truth, live: [{m_min}, {m_max}] must contain          the truth {truth}"
    );

    // And the real SyncState syncs WITHOUT bending toward the lie: the
    // honest midpoint keeps the slew at ~1.0, nowhere near the clamp a
    // 1-hour offset would force.
    let mut state = SyncState::new(f, &home.join("clock-ckpt"));
    state.apply_bft_sync(&estimates);
    assert!(
        matches!(state.status, ClockStatus::Synced | ClockStatus::Slewing),
        "honest majority syncs (status {:?})",
        state.status
    );
    assert!(
        (state.slew_rate() - 1.0).abs() < 0.001,
        "honest majority keeps the slew near 1.0 (got {})",
        state.slew_rate()
    );

    // Budget broken: f+1 = 2 liars of 3. The coverage precondition
    // fails and the window moves off the truth (the tightness direction
    // of the theorem, live)...
    let broken = vec![
        Estimation { d: 0.0, a: 0.5 },
        Estimation { d: lie, a: 0.5 },
        Estimation { d: lie, a: 0.5 },
    ];
    let (m_min2, m_max2) =
        window_of(&broken).expect("the lying window still exists");
    assert!(
        m_min2 > truth,
        "tightness, live: the Byzantine majority-of-window pushes the \
         truth out ([{m_min2}, {m_max2}] excludes {truth})"
    );

    // ...but the clamp still bounds the correction: the slew saturates
    // at exactly +0.5%, never more (slewPermille_in_band, live).
    let mut state2 = SyncState::new(f, &home.join("clock2-ckpt"));
    state2.apply_bft_sync(&broken);
    assert_eq!(
        state2.slew_rate(),
        1.0 + 0.005,
        "the slew saturates at the clamp, never beyond"
    );

    for n in &nodes {
        n.node.stop();
    }
    let _ = std::fs::remove_dir_all(&home);
}

/// The weeble anchor's end-to-end enforcement proof (the replay
/// scenario): an --enforce-anchor=on verifier receives two window claims
/// over the real mesh, identical except the anchor — one minted at the
/// verifier's consensus now, one REPLAYED (anchor 300 s old, window
/// fields sane so only the anchor differs). Only the fresh miner may
/// receive a hashrate-score attestation.
#[test]
#[ignore = "boots real kubo nodes via the FFI"]
fn stale_anchor_claim_dropped_by_enforcing_verifier() {
    let home = test_dir("anchor-replay");
    let verifier = spawn_node(&home, "verifier");
    let publisher = spawn_node(&home, "publisher");
    connect(&verifier, &publisher);
    wait_connected(&verifier, &publisher, Duration::from_secs(10));

    // The verifier sidecar subscribes over the node's HTTP API.
    let verifier_api = free_port();
    verifier
        .node
        .start_api(&format!("/ip4/127.0.0.1/tcp/{verifier_api}"))
        .expect("verifier start_api");

    // Pin the verifier's consensus clock (seeded clock file): its now()
    // is T0 + elapsed, so the test mints a provably stale anchor without
    // sleeping. No chain node runs here, so chain_height() is 0 and the
    // foreign-chain leg is inert — this test isolates freshness.
    const T0: f64 = 1_000_000.0;
    let clock_file = home.join("verifier.clock");
    std::fs::write(
        &clock_file,
        format!("{{\"logical_ts\":{T0},\"slew_rate\":1.0}}"),
    )
    .unwrap();
    // The clock file must ADVANCE — ConsensusClock re-reads it on every
    // now(), so a static file freezes the verifier's time (observed: the
    // attestation pass never fires). Ticker mimics the time-sync sidecar.
    {
        let cf = clock_file.clone();
        let t_start = Instant::now();
        std::thread::spawn(move || loop {
            let ts = T0 + t_start.elapsed().as_secs_f64();
            let _ = std::fs::write(
                &cf,
                format!("{{\"logical_ts\":{ts},\"slew_rate\":1.0}}"),
            );
            std::thread::sleep(Duration::from_millis(200));
        });
    }

    let ctl = "test/anchor-replay/ctl";
    let cfg = gnostr_pool_ffi::hashrate::HashrateConfig {
        api: verifier_api,
        name: "pool-anchor-test".into(),
        peer: verifier.peer.clone(),
        clock_file: clock_file.clone(),
        control_topic: ctl.into(),
        hashrate_topic: "test/anchor-replay/hr".into(),
        chain: "regtest".into(),
        enforce_anchor: "on".into(),
        share_bits: 8,
        window_secs: 2.0,
        lead_secs: 1.0,
        grace_secs: 1.0,
        workers: 1,
        max_window_lead: 120.0,
        max_window_len: 120.0,
    };
    std::thread::spawn(move || {
        gnostr_pool_ffi::hashrate::run_verifier(&cfg);
    });

    let sub = publisher
        .node
        .pubsub_subscribe(ctl)
        .expect("subscribe control");
    // Mesh must include the verifier before publishing (gossipsub drops
    // first packets to unmeshed topics).
    wait_pubsub_mesh(
        &publisher.node,
        ctl,
        &[verifier.peer.clone()],
        Duration::from_secs(20),
    );

    let h: u64 = 1000;
    let window = |miner: &str, t_claim: f64| {
        let wbl = gnostr_pool_ffi::weeble::weeble(t_claim, h);
        let wob = gnostr_pool_ffi::weeble::wobble(t_claim, h);
        format!(
            "{{\"type\":\"hashrate-window\",\"miner\":\"{miner}\",\
             \"miner_name\":\"{miner}@test\",\"start\":{},\"end\":{},\
             \"height\":{h},\"weeble\":{wbl:.0},\"wobble\":{wob:.0}}}",
            T0 + 3.0,
            T0 + 5.0
        )
    };
    publisher
        .node
        .pubsub_publish(ctl, window("fake-stale", T0 - 300.0).as_bytes())
        .expect("publish stale");
    publisher
        .node
        .pubsub_publish(ctl, window("fake-fresh", T0 + 1.0).as_bytes())
        .expect("publish fresh");

    // The verifier attests each registered window after end + grace
    // (T0+6 in its clock, seconds away in wall time). Collect until the
    // fresh miner's score arrives or the deadline passes. The deadline
    // is patience, not the assertion — a quiet box attests in ~6 s, but
    // 25 s red-failed under a concurrent full-cluster soak (2026-12-10)
    // and on loaded CI runners; 60 s keeps the signal without the
    // false alarm.
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut fresh_scored = false;
    let mut stale_scored = false;
    while Instant::now() < deadline && !fresh_scored {
        match sub.next(Duration::from_secs(2)) {
            Ok(Some(msg)) => {
                let Ok(text) = String::from_utf8(msg.data) else {
                    continue;
                };
                if !text.contains("hashrate-score") {
                    continue;
                }
                if text.contains("fake-fresh") {
                    fresh_scored = true;
                }
                if text.contains("fake-stale") {
                    stale_scored = true;
                }
            }
            Ok(None) => {}
            Err(e) => panic!("control sub errored: {e}"),
        }
    }
    assert!(
        fresh_scored,
        "fresh-anchored claim must be attested by the verifier"
    );
    assert!(
        !stale_scored,
        "stale-anchored (replayed) claim must be dropped under \
         --enforce-anchor=on"
    );
}
