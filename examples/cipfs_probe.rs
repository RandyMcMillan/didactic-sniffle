//! cipfs-backend spike (#49): prove the `cipfs` crate (the c-ipfs C
//! stack via libipfs.a) can serve as an in-process mesh node backend
//! alongside the kubo Go FFI. Boots one node of EACH stack in this
//! process, connects them over loopback, and exchanges pubsub messages
//! on a scratch topic in BOTH directions — the crate-level
//! cross-implementation proof that scripts/multimachine-test.sh runs at
//! daemon level.
//!
//! Build & run (cipfs-sys downloads the pinned per-platform libipfs.a
//! on first build; CIPFS_LIB_DIR overrides with a local build):
//!
//!   cargo run --example cipfs_probe --features cipfs-backend
//!
//! Exits nonzero when any check fails. Loopback-only, ephemeral ports,
//! no bootstrap — collision-free with a running demo.

use std::path::Path;
use std::time::Duration;

const TOPIC: &str = "gnostr-pool/cipfs-spike/v1";

/// A free localhost port, probed by binding :0 and releasing (the C
/// stack segfaults on tcp/0 configs, so it needs a concrete port).
fn free_port() -> String {
    std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .map(|a| a.port().to_string())
        .unwrap_or_else(|_| "4701".into())
}

/// Loopback-only, ephemeral-port, no-bootstrap patch on the repo config
/// file, applied after init and before start. The c-ipfs C config
/// reader is ORDER-SENSITIVE — it fails with "Addresses token not
/// found" on valid JSON whose keys were re-sorted (serde_json's Map is
/// alphabetical) — so the patch keeps the init-written key order: the
/// top-level order is scanned from the raw text and the file is
/// re-emitted in exactly that order, with values patched in place.
/// Applied identically to both stacks (kubo tolerates any order).
fn patch_config(repo: &Path, swarm: &str, api: &str) {
    let cfg_path = repo.join("config");
    let raw = std::fs::read_to_string(&cfg_path).expect("repo config");
    // Top-level keys sit at the SHALLOWEST indent (the c-ipfs writer
    // uses one space, kubo's two) — scan that indent's keys in order.
    let min_indent = raw
        .lines()
        .filter(|l| l.trim_start().starts_with('"'))
        .map(|l| l.len() - l.trim_start().len())
        .filter(|i| *i > 0)
        .min()
        .unwrap_or(1);
    let order: Vec<String> = raw
        .lines()
        .filter(|l| {
            let t = l.trim_start();
            t.starts_with('"') && l.len() - t.len() == min_indent
        })
        .filter_map(|l| l.trim_start().split('"').nth(1).map(str::to_string))
        .collect();
    let mut cfg: serde_json::Value =
        serde_json::from_str(&raw).expect("repo config parses");
    cfg["Addresses"]["Swarm"] =
        serde_json::json!([format!("/ip4/127.0.0.1/tcp/{swarm}")]);
    cfg["Addresses"]["API"] =
        serde_json::json!(format!("/ip4/127.0.0.1/tcp/{api}"));
    if let Some(m) = cfg.pointer_mut("/Discovery/MDNS/Enabled") {
        *m = serde_json::json!(false);
    }
    cfg["Bootstrap"] = serde_json::json!([]);
    // Pubsub on: the vendored kubo fork gates it behind Pubsub.Enabled
    // (ipfs/ffi/kubo.go), NOT upstream's Experimental.Pubsub; the
    // c-ipfs stack treats unknown keys as inert.
    cfg["Pubsub"]["Enabled"] = serde_json::json!(true);
    cfg["Pubsub"]["Router"] = serde_json::json!("gossipsub");
    let obj = cfg.as_object().expect("config object");
    let mut out = String::from("{");
    let mut first = true;
    let emit = |k: &str, out: &mut String, first: &mut bool| {
        let Some(v) = obj.get(k) else { return };
        if !*first {
            out.push(',');
        }
        let body = serde_json::to_string_pretty(v)
            .expect("value")
            .replace('\n', "\n  ");
        out.push_str(&format!(
            "\n  {}: {}",
            serde_json::to_string(k).expect("key"),
            body
        ));
        *first = false;
    };
    for k in &order {
        emit(k, &mut out, &mut first);
    }
    // Keys the patch ADDED (not in the scanned order) go last.
    for k in obj.keys() {
        if !order.iter().any(|o| o == k) {
            emit(k, &mut out, &mut first);
        }
    }
    out.push_str("\n}\n");
    std::fs::write(&cfg_path, out).expect("config write");
}

fn main() {
    let mut failures = 0;
    let mut check = |name: &str, ok: bool| {
        if ok {
            println!("ok: {name}");
        } else {
            println!("FAIL: {name}");
            failures += 1;
        }
    };

    let base = std::env::temp_dir()
        .join(format!("cipfs-probe-{}", std::process::id()));
    let kubo_repo = base.join("kubo");
    let cipfs_repo = base.join("cipfs");
    std::fs::create_dir_all(&kubo_repo).unwrap();
    std::fs::create_dir_all(&cipfs_repo).unwrap();

    println!("cipfs (libipfs.a) version: {}", cipfs::version());

    // The cipfs C-stack node (the #49 candidate replacement). Started
    // FIRST: the kubo FFI archive embeds a Go runtime with its own
    // signal handling — bring the C stack up before it (coexistence
    // probe ordering; a cipfs start after the Go runtime is up is
    // exercised by the rest of the probe regardless).
    cipfs::init_repo(&cipfs_repo).expect("cipfs init");
    // Concrete ports for the C stack: tcp/0 segfaults its start, so
    // probe free ones (kubo takes tcp/0 as usual).
    let c_swarm = free_port();
    let c_api = free_port();
    patch_config(&cipfs_repo, &c_swarm, &c_api);
    println!("step: cipfs init done");
    let cnode = cipfs::Node::start(&cipfs_repo, true).expect("cipfs start");
    println!("step: cipfs start done");

    // The kubo Go FFI node (the pool's current mesh stack).
    gnostr_pool_ffi::init_repo_networked(kubo_repo.to_str().unwrap())
        .expect("kubo init");
    patch_config(&kubo_repo, "0", "0");
    let kubo = gnostr_pool_ffi::Node::start(kubo_repo.to_str().unwrap(), true)
        .expect("kubo start");
    println!("step: kubo start done");

    // Connect kubo -> cipfs over loopback.
    let addrs = cnode.listening_addrs().expect("cipfs listening addrs");
    println!("step: cipfs addrs:\n{addrs}");
    let peer = cnode.peer_id().expect("peer id");
    println!("step: cipfs peer {peer}");
    let addr = addrs
        .lines()
        .find(|l| l.contains("/ip4/127.0.0.1/tcp/"))
        .expect("a loopback tcp addr")
        .to_string();
    let dial = format!("{addr}/p2p/{peer}");
    check("swarm connect kubo -> cipfs", kubo.connect(&dial));
    println!("  dialed {dial}");

    // Both subscribe; wait for the gossipsub graft (each side must see
    // the other on the topic before publishes flow).
    let ksub = kubo.pubsub_subscribe(TOPIC).expect("kubo subscribe");
    let csub = cnode.subscribe(TOPIC).expect("cipfs subscribe");
    let mut grafted = false;
    for _ in 0..20 {
        std::thread::sleep(Duration::from_secs(1));
        let k_sees = !kubo.pubsub_peers(TOPIC).unwrap_or_default().is_empty();
        let c_sees = cnode
            .pubsub_peers(TOPIC)
            .map(|s| s.lines().any(|l| !l.is_empty()))
            .unwrap_or(false);
        if k_sees && c_sees {
            grafted = true;
            break;
        }
    }
    check(
        "mesh grafted (both sides see the other on the topic)",
        grafted,
    );

    // Forward: cipfs publishes, kubo receives.
    cnode
        .publish(TOPIC, b"cipfs-to-kubo")
        .expect("cipfs publish");
    let mut fwd = false;
    for _ in 0..15 {
        if let Ok(Some(m)) = ksub.next(Duration::from_secs(1)) {
            if m.data == b"cipfs-to-kubo" {
                fwd = true;
                break;
            }
        }
    }
    check("pubsub forward (cipfs -> kubo)", fwd);

    // Reverse: kubo publishes, cipfs receives.
    kubo.pubsub_publish(TOPIC, b"kubo-to-cipfs")
        .expect("kubo publish");
    let mut rev = false;
    for _ in 0..15 {
        if let Ok(Some(m)) = csub.next(1000) {
            if m.data == b"kubo-to-cipfs" {
                rev = true;
                break;
            }
        }
    }
    check("pubsub reverse (kubo -> cipfs)", rev);

    cnode.stop().expect("cipfs stop");
    kubo.stop();
    let _ = std::fs::remove_dir_all(&base);

    if failures > 0 {
        println!("cipfs_probe: {failures} failure(s)");
        std::process::exit(1);
    }
    println!("cipfs_probe: both stacks exchanged pubsub in-process");
}
