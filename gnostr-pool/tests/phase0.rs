//! Phase 0 verification: two kubo-ffi nodes (orchestrator + miner) with
//! PubSub enabled, connected over loopback. Proves:
//!  - share announcements gossip via CIDs on `gnostr-pool/shares/v1`
//!  - DAG-CBOR blocks are put on one node and fetched by CID from the other
//!  - pinning round-trips

use std::time::Duration;

use gnostr_pool::{
    pool_repo_config_json, PoolNode, ShareAnnouncement, TOPIC_SHARES,
};

/// Deterministic test config: the pool default minus mDNS. With mDNS on,
/// the two in-process nodes discover and dial each other concurrently with
/// the test's explicit connect, and the racing TLS handshakes fail the
/// dial (clientHello where serverHello is expected). The test dials
/// explicitly, so discovery serves no purpose here.
fn test_repo_config() -> serde_json::Value {
    let mut cfg = pool_repo_config_json();
    cfg["Discovery"]["MDNS"]["Enabled"] = false.into();
    cfg
}

fn temp_repo(tag: &str) -> String {
    let dir = std::env::temp_dir().join(format!(
        "gnostr-pool-test-{}-{}-{}",
        tag,
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir.to_string_lossy().to_string()
}

async fn connect(a: &PoolNode, b: &PoolNode) {
    let b_id = b.peer_id().expect("b peer id");
    let b_addrs = b.listening_addrs();
    let addr = b_addrs
        .iter()
        .find(|a| a.contains("/ip4/127.0.0.1/"))
        .unwrap_or_else(|| panic!("b has no loopback addr: {b_addrs:?}"));
    a.connect(&format!("{addr}/p2p/{b_id}"))
        .await
        .expect("connect");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn phase0_pubsub_and_dag_roundtrip() {
    let orchestrator = PoolNode::start_with_config(
        &temp_repo("orchestrator"),
        &test_repo_config(),
    )
    .await
    .expect("orchestrator node");
    let miner =
        PoolNode::start_with_config(&temp_repo("miner"), &test_repo_config())
            .await
            .expect("miner node");

    connect(&miner, &orchestrator).await;

    // Miner listens for share announcements.
    let mut rx = miner
        .subscribe::<ShareAnnouncement>(TOPIC_SHARES, 16)
        .await
        .expect("subscribe");

    let announcement = ShareAnnouncement {
        cid: "bafybeigdyrzt5sfp7udm7hu76uh7y26nf3efuylqabf3oclgtqy55fbzdi"
            .into(),
        share_difficulty: 1.5,
        timestamp: 1_761_800_000,
        miner_id: "miner-1".into(),
    };

    // Publish until the gossip mesh carries it (subscription propagation is
    // asynchronous in GossipSub).
    let received = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            orchestrator
                .publish(TOPIC_SHARES, &announcement)
                .await
                .expect("publish");
            if let Ok(Some(msg)) =
                tokio::time::timeout(Duration::from_secs(1), rx.recv()).await
            {
                break msg;
            }
        }
    })
    .await
    .expect("share announcement never arrived");

    assert_eq!(received, announcement);

    // DAG-CBOR put on orchestrator, fetch by CID from miner (Bitswap).
    // Valid CBOR: {"hello": "world"} — the pinner must be able to walk it.
    let share_cbor = vec![
        0xa1, 0x65, b'h', b'e', b'l', b'l', b'o', 0x65, b'w', b'o', b'r', b'l',
        b'd',
    ];
    let cid = orchestrator
        .dag_put("dag-cbor", &share_cbor, true)
        .await
        .expect("dag put");

    let fetched = miner.dag_get(&cid).await.expect("dag get");
    assert_eq!(fetched, share_cbor);

    // Pin round-trip.
    miner.pin_add(&cid).await.expect("pin add");
    let pins = miner.pin_ls().await.expect("pin ls");
    assert!(pins.iter().any(|c| c == &cid));
    miner.pin_rm(&cid).await.expect("pin rm");
}
