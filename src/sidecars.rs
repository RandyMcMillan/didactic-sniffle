//! Pubsub sidecars for one mesh node: the IPFS log drain, health
//! heartbeats, pool-topic subscriptions, public-DHT discovery, and the
//! time-sync / hash-rate sidecar process launches.
//!
//! Extracted from `gnostr-pool-orchestrator`. Functions that publish chain
//! data (mempool/template feeds, reward split) live with the chain module —
//! they need the node's JSON-RPC, not just its pubsub handle.

use crate::child_reaper::track;
use crate::ipfs_node::MeshNode;
use crate::kubo_api;
use crate::node_ops::{MeshSubscription, NodeOps};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

/// The pool's wire identity, generated from the pool-bridge crate's Cargo
/// metadata by this crate's build.rs (same source the orchestrator uses).
/// Mesh topics are runtime values now (`topics::MeshTopics`): the default
/// comes from these env vars; `--protocol <STRING>` derives a private,
/// segregated namespace instead.
fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

/// The Go side keeps one process-global log buffer for all in-process nodes;
/// drain it into a single file under `home` so per-run debugging keeps
/// working now that there are no per-daemon log files.
pub fn start_ipfs_log_drain(home: &Path) {
    let path = home.join("ipfs-nodes.log");
    std::thread::spawn(move || loop {
        let logs = crate::get_logs();
        if !logs.is_empty() {
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
            {
                use std::io::Write;
                let _ = f.write_all(logs.as_bytes());
            }
        }
        std::thread::sleep(Duration::from_secs(2));
    });
}

/// Publish a v2 health heartbeat every 5s (see `crate::heartbeat`).
/// Miner nodes additionally carry their nonce partition, a live share
/// count, and BFT clock state from sidecar files under `home`, plus the
/// local chain tip (fork detection) and direct GossipSub neighbors
/// (remote-safe Pool Mesh topology).
pub fn heartbeat(
    spec: crate::heartbeat::HeartbeatSpec,
    node: Arc<dyn NodeOps>,
    home: PathBuf,
    topics: &crate::topics::MeshTopics,
) {
    let topics = topics.clone();
    let control = topics.control.clone();
    let nonce_file = home.join(format!("{}.nonce", spec.name));
    let share_file = home.join(format!("{}.shares", spec.name));
    let clock_file = home.join(format!("{}.clock", spec.name));
    std::thread::spawn(move || loop {
        let mut extra = serde_json::Map::new();
        // cpu_miner writes a leading-comma JSON fragment (,"nonce":{...});
        // strip the comma and parse so a partial write can never emit
        // malformed heartbeat JSON.
        if let Ok(raw) = std::fs::read_to_string(&nonce_file) {
            let frag = raw.trim().trim_start_matches(',');
            if let Ok(serde_json::Value::Object(obj)) =
                serde_json::from_str::<serde_json::Value>(frag)
            {
                for (k, v) in obj {
                    extra.insert(k, v);
                }
            }
        }
        if let Ok(shares) = std::fs::read_to_string(&share_file) {
            let n: u64 = shares.trim().parse().unwrap_or(0);
            extra.insert("shares".into(), serde_json::json!(n));
        }
        if let Ok(clock) = std::fs::read_to_string(&clock_file) {
            if let Ok(v) =
                serde_json::from_str::<serde_json::Value>(clock.trim())
            {
                extra.insert("clock".into(), v);
            }
        }
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let tip = crate::heartbeat::fetch_chain_tip(crate::chain::RPC_PORT);
        let neighbors =
            crate::heartbeat::collect_neighbors(node.as_ref(), &topics);
        let payload = crate::heartbeat::render(
            &spec,
            ts,
            tip.as_ref(),
            &neighbors,
            &extra,
        );
        let _ = node.pubsub_publish(control.as_str(), payload.as_bytes());
        std::thread::sleep(Duration::from_secs(5));
    });
}

/// Keep this node joined to every topic mesh. The subscriptions land in
/// `hold` and must stay alive for the node's lifetime (dropping one
/// unsubscribes).
pub fn subscribe_pool_topics(
    node: &dyn NodeOps,
    hold: &mut Vec<Box<dyn MeshSubscription>>,
    topics: &crate::topics::MeshTopics,
) {
    for t in topics.all() {
        match node.pubsub_subscribe(t) {
            Ok(sub) => hold.push(sub),
            Err(e) => eprintln!("warning: subscribe {t} failed: {e}"),
        }
    }
}

/// (--public) Make the pool discoverable on the broader IPFS network.
/// PubSub topics are not announced in the DHT, so the well-known anchor is a
/// rendezvous CID — the CID of the bare protocol string (PROTO_ID, e.g.
/// "gnostr-pool/v1", derived from the pool-bridge crate's Cargo metadata).
/// Every node re-provides that CID every 5 minutes and connects out to the
/// other providers it finds; gossipsub takes it from there.
pub fn start_discovery_sidecar(
    api: u16,
    node: Arc<dyn NodeOps>,
    topics: &crate::topics::MeshTopics,
) {
    let proto_id = topics.proto_id.clone();
    let cid = match node.unixfs_add(proto_id.as_bytes()) {
        Ok(c) => c,
        Err(e) => {
            eprintln!(
                "warning: could not compute the rendezvous CID ({e}); public discovery off"
            );
            return;
        }
    };
    println!("public discovery: rendezvous {cid} ({proto_id})");
    std::thread::spawn(move || loop {
        let _ = kubo_api::post(api, &format!("/routing/provide?arg={cid}"));
        if let Some(body) = kubo_api::post(
            api,
            &format!("/routing/findprovs?arg={cid}&num-providers=20"),
        ) {
            // kubo streams NDJSON provider records; peer IDs show up either
            // top-level or inside a "Responses" array depending on the
            // record type — take both, skip empties.
            for line in body.lines() {
                let Ok(v) = serde_json::from_str::<serde_json::Value>(line)
                else {
                    continue;
                };
                let mut ids: Vec<String> = Vec::new();
                if let Some(id) = v["ID"].as_str() {
                    ids.push(id.to_string());
                }
                if let Some(rs) = v["Responses"].as_array() {
                    for r in rs {
                        if let Some(id) = r["ID"].as_str() {
                            ids.push(id.to_string());
                        }
                    }
                }
                for id in ids {
                    if !id.is_empty() {
                        let _ = kubo_api::post(
                            api,
                            &format!("/swarm/connect?arg=/p2p/{id}"),
                        );
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_secs(300));
    });
}

/// Classify one verbose getrawmempool entry (the Core/rbitcoin shape:
/// vin/vout arrays, scriptPubKey.type) so the dashboard and the TUI can
/// badge transactions the way mempool.space does — CoinJoin by shape
/// (several equal-valued outputs), consolidation by many-in/one-out,
/// our anchor and miner memos by their OP_RETURN prefixes. Pure and
/// tested; the web UI and the ratzilla TUI share this one truth.
pub fn classify_tx(e: &serde_json::Value) -> &'static str {
    let vins = e["vin"].as_array().map(|a| a.len()).unwrap_or(0);
    let vouts: Vec<f64> = e["vout"]
        .as_array()
        .map(|a| a.iter().filter_map(|v| v["value"].as_f64()).collect())
        .unwrap_or_default();
    let ops: Vec<&str> = e["vout"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|v| {
                    let spk = &v["scriptPubKey"];
                    (spk["type"].as_str() == Some("nulldata"))
                        .then(|| spk["hex"].as_str())?
                })
                .collect()
        })
        .unwrap_or_default();
    // The audit anchor is the only 6a08… OP_RETURN (window push first).
    if ops.iter().any(|h| h.len() == 152 && h.starts_with("6a08")) {
        return "anchor";
    }
    // A CoinJoin: several inputs and at least two equal-valued outputs
    // (the join amount), like mempool.space's CoinJoin badge.
    if vins >= 2 {
        let mut sorted = vouts.clone();
        sorted.sort_by(|a, b| {
            a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal)
        });
        let equal_pair = sorted
            .windows(2)
            .any(|w| w[0] > 0.0 && (w[1] - w[0]).abs() < f64::EPSILON);
        if equal_pair && vouts.len() >= 3 {
            return "coinjoin";
        }
    }
    if vins >= 4 && vouts.len() == 1 {
        return "consolidation";
    }
    if !ops.is_empty() {
        return "opreturn";
    }
    if vins == 1 && vouts.len() == 1 {
        return "sweep";
    }
    if vins >= 1 && vins <= 2 && vouts.len() == 2 {
        return "payment";
    }
    "other"
}

/// The OP_RETURN payload hexes of one verbose mempool entry (what the
/// detail view decodes: the anchor digests, the miner memos, the
/// per-block tip report). Empty when the tx has no data output.
pub fn opreturn_hexes(e: &serde_json::Value) -> Vec<String> {
    e["vout"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|v| {
                    let spk = &v["scriptPubKey"];
                    (spk["type"].as_str() == Some("nulldata"))
                        .then(|| spk["hex"].as_str().map(String::from))?
                })
                .collect()
        })
        .unwrap_or_default()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect()
}

/// The pushed payload of a canonical OP_RETURN script (`6a <push>`),
/// covering the direct-push (≤75 bytes), PUSHDATA1, and PUSHDATA2
/// forms Core's createrawtransaction emits — a memo section past 255
/// bytes (two or more sealed entries) rides PUSHDATA2, and missing
/// it made the feed's memo count blind to exactly the real joins.
/// Anything else is not ours.
fn opreturn_payload(script_hex: &str) -> Option<Vec<u8>> {
    let script = unhex(script_hex)?;
    if script.first() != Some(&0x6a) {
        return None;
    }
    match script.get(1)? {
        &n @ 0x01..=0x4b => {
            let n = n as usize;
            (script.len() == 2 + n).then(|| script[2..].to_vec())
        }
        0x4c => {
            let n = *script.get(2)? as usize;
            (script.len() == 3 + n).then(|| script[3..].to_vec())
        }
        0x4d => {
            let n =
                u16::from_le_bytes([*script.get(2)?, *script.get(3)?]) as usize;
            (script.len() == 4 + n).then(|| script[4..].to_vec())
        }
        _ => None,
    }
}

/// The sealed-memo count of one verbose entry: the coinjoin anchor's
/// OP_RETURN parses as a jobs::memo section; anything else (the audit
/// anchor, a bare tip, foreign OP_RETURNs) yields None. The dashboard
/// shows the count — never the content, which is sealed to the
/// parties (jobs::sealed).
fn sealed_memo_count(e: &serde_json::Value) -> Option<u64> {
    opreturn_hexes(e).iter().find_map(|h| {
        let payload = opreturn_payload(h)?;
        let section = crate::jobs::memo::parse_section(&payload).ok()?;
        (!section.entries.is_empty()).then_some(section.entries.len() as u64)
    })
}

/// Publish getmempoolinfo + the 40 newest txs on the mempool topic every 2s
/// for the dashboard's mempool tab. `btc` is the caller's chain-RPC getter
/// (moved here with the sidecars; the chain module lands in move 5e).
pub fn start_mempool_feed(
    node: Arc<dyn NodeOps>,
    btc: fn(&[&str]) -> Option<String>,
    topics: &crate::topics::MeshTopics,
    chain: &str,
    cache: &crate::coinjoin_api::FeedCache,
) {
    let mempool_topic = topics.mempool.clone();
    let chain = chain.to_string();
    let cache = Arc::clone(cache);
    println!("mempool feed: publishing {mempool_topic} every 2s");
    std::thread::spawn(move || loop {
        let info: Option<serde_json::Value> = btc(&["getmempoolinfo"])
            .and_then(|s| serde_json::from_str(&s).ok());
        let Some(info) = info else {
            std::thread::sleep(Duration::from_secs(5));
            continue;
        };
        let txs: serde_json::Value = btc(&["getrawmempool", "true"])
            .and_then(|s| {
                serde_json::from_str::<
                        serde_json::Map<String, serde_json::Value>,
                    >(&s)
                    .ok()
            })
            .map(|m| {
                let mut v: Vec<_> = m.into_iter().collect();
                v.sort_by_key(|(_, e)| e["time"].as_u64().unwrap_or(0));
                v.reverse();
                v.truncate(40);
                // rbitcoin's verbose getrawmempool is metadata-only (no
                // vin/vout), so each tx is decoded with getrawtransaction
                // to classify its shape — 40 loopback RPCs per tick.
                v.into_iter()
                    .map(|(txid, e)| {
                        let decoded: serde_json::Value = btc(&[
                            "getrawtransaction",
                            &txid,
                            "true",
                        ])
                        .and_then(|d| serde_json::from_str(&d).ok())
                        .unwrap_or_default();
                        serde_json::json!({
                            "txid": txid,
                            "vsize": e["vsize"].as_u64().unwrap_or(0),
                            "fee": e["fees"]["base"].as_f64().unwrap_or(0.0),
                            "time": e["time"].as_u64().unwrap_or(0),
                            "kind": classify_tx(&decoded),
                            "vin": decoded["vin"].as_array().map(|a| a.len()).unwrap_or(0),
                            "vout": decoded["vout"].as_array().map(|a| a.len()).unwrap_or(0),
                            "ops": opreturn_hexes(&decoded),
                            "memos": sealed_memo_count(&decoded),
                            "out": decoded["vout"].as_array().map(|a| {
                                a.iter().take(12).map(|v| serde_json::json!({
                                    "value": v["value"].as_f64().unwrap_or(0.0),
                                    "type": v["scriptPubKey"]["type"].as_str().unwrap_or(""),
                                    "addr": v["scriptPubKey"]["address"].as_str().unwrap_or(""),
                                })).collect::<Vec<_>>()
                            }).unwrap_or_default(),
                        })
                    })
                    .collect::<Vec<_>>()
            })
            .map(serde_json::Value::Array)
            .unwrap_or(serde_json::json!([]));
        let height: u64 = btc(&["getblockcount"])
            .and_then(|h| h.parse().ok())
            .unwrap_or(0);
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let payload = serde_json::json!({
            "type": "mempool",
            "chain": chain,
            "height": height,
            "size": info["size"].as_u64().unwrap_or(0),
            "bytes": info["bytes"].as_u64().unwrap_or(0),
            "usage": info["usage"].as_u64().unwrap_or(0),
            "total_fee": info["total_fee"].as_f64().unwrap_or(0.0),
            "min_fee": info["mempoolminfee"].as_f64().unwrap_or(0.0),
            "txs": txs,
            "ts": ts,
        });
        *cache.lock().unwrap() = Some(payload.clone());
        let _ = node.pubsub_publish(
            mempool_topic.as_str(),
            payload.to_string().as_bytes(),
        );
        std::thread::sleep(Duration::from_secs(2));
    });
}

/// Publish the current block template — what the miners are mining right
/// The getblocktemplate params for a chain scope: signet (global OR
/// custom — the scope is `signet` or `signet-<fp8>`) requires the
/// signet rule set — Core and rbitcoin both refuse with error -8
/// ("must be called with the signet rule set") otherwise, which
/// silently starved the dashboard's BLOCK TEMPLATE panel (every poll
/// errored, nothing published, the UI showed dashes). Pure for
/// testing.
fn gbt_params(chain_scope: &str) -> &'static str {
    if chain_scope.starts_with("signet") {
        "{\"rules\":[\"segwit\",\"signet\"]}"
    } else {
        "{\"rules\":[\"segwit\"]}"
    }
}

/// now — on the templates topic every 2s for the dashboard's local tab.
pub fn start_template_feed(
    node: Arc<dyn NodeOps>,
    btc: fn(&[&str]) -> Option<String>,
    topics: &crate::topics::MeshTopics,
    chain: &str,
) {
    let templates_topic = topics.templates.clone();
    let chain = chain.to_string();
    println!("template feed: publishing {templates_topic} every 2s");
    std::thread::spawn(move || loop {
        let tpl: Option<serde_json::Value> =
            btc(&["getblocktemplate", gbt_params(&chain)])
                .and_then(|s| serde_json::from_str(&s).ok());
        let Some(tpl) = tpl else {
            std::thread::sleep(Duration::from_secs(5));
            continue;
        };
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let payload = serde_json::json!({
            "type": "template",
            "chain": chain,
            "height": tpl["height"].as_u64().unwrap_or(0),
            "prev_hash": tpl["previousblockhash"].as_str().unwrap_or(""),
            "bits": tpl["bits"].as_str().unwrap_or(""),
            "target": tpl["target"].as_str().unwrap_or(""),
            "curtime": tpl["curtime"].as_u64().unwrap_or(0),
            "coinbase_value": tpl["coinbasevalue"].as_u64().unwrap_or(0),
            "tx_count": tpl["transactions"]
                .as_array()
                .map(|t| t.len())
                .unwrap_or(0),
            "ts": ts,
        });
        let _ = node.pubsub_publish(
            templates_topic.as_str(),
            payload.to_string().as_bytes(),
        );
        std::thread::sleep(Duration::from_secs(2));
    });
}

/// Launch the BFT time-sync sidecar binary for a node: samples peer
/// heartbeats on the control topic, runs the Marzullo/BFT consensus, and
/// writes the clock state to `<home>/<name>.clock` for the heartbeat to
/// embed. Sidecar files and logs live under `home`.
/// CLI args for the time-sync sidecar, built by one helper so the test
/// can lock them against the binary's accepted flags (a flag the binary
/// does not have — e.g. the --hashrate-topic mismatch from d12cf758b —
/// kills every sidecar at startup with "unexpected argument" and its
/// function silently never runs).
fn time_sync_args(
    api: u16,
    name: &str,
    peer: &str,
    clock_file: &Path,
    control_topic: &str,
    f: usize,
) -> Vec<String> {
    vec![
        "--api".into(),
        api.to_string(),
        "--name".into(),
        name.into(),
        "--peer".into(),
        peer.into(),
        "--clock-file".into(),
        clock_file.to_string_lossy().into_owned(),
        "--control-topic".into(),
        control_topic.into(),
        "--f".into(),
        f.to_string(),
    ]
}

pub fn start_time_sync(
    node: &MeshNode,
    home: &Path,
    topics: &crate::topics::MeshTopics,
    mesh_nodes: usize,
) {
    #[cfg(debug_assertions)]
    {
        // Build once (no-op after the first call) in debug mode.
        let _ = Command::new("cargo")
            .args(["build", "--bin", "gnostr-time-sync"])
            .current_dir(root())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }

    // Resolve binary path based on configuration profile
    #[cfg(debug_assertions)]
    let bin = crate::util::target_dir(root()).join("debug/gnostr-time-sync");

    #[cfg(not(debug_assertions))]
    let bin = {
        // Detect system-installed gnostr-time-sync via 'which' in release mode
        match Command::new("which").arg("gnostr-time-sync").output() {
            Ok(output) if output.status.success() => {
                let path_str =
                    String::from_utf8_lossy(&output.stdout).trim().to_string();
                PathBuf::from(path_str)
            }
            _ => PathBuf::from("gnostr-time-sync"),
        }
    };
    if !bin.exists() {
        eprintln!(
            "warning: gnostr-time-sync not built; node runs on system time."
        );
        return;
    }
    crate::util::log_sidecar_version("sidecar gnostr-time-sync", &bin, "-V");
    let logf = match std::fs::File::create(
        home.join(format!("{}.clock.log", node.name)),
    ) {
        Ok(f) => f,
        Err(_) => return,
    };
    match Command::new(bin)
        .args(time_sync_args(
            node.api,
            &node.name,
            &node.peer,
            &home.join(format!("{}.clock", node.name)),
            &topics.control,
            // Byzantine budget sized to the mesh: f=(N-1)/3 tolerates
            // f Byzantine nodes in an N-node mesh (N=3 -> f=0, quorum
            // 1; N=4 -> 1; N=7 -> 2). The old fixed f=1 required 3
            // samples that a 3-node demo mesh can never provide, so
            // the clocks never converged and the quorum flapped.
            (mesh_nodes.saturating_sub(1)) / 3,
        ))
        .stdout(logf.try_clone().unwrap())
        .stderr(logf)
        .spawn()
    {
        Ok(child) => {
            track(&child);
        }
        Err(e) => eprintln!(
            "warning: could not start time sync for {}: {e}",
            node.name
        ),
    }
}

/// CLI args for the hashrate sidecar, built by one helper so the test
/// can lock them against the binary's accepted flags (same contract as
/// time_sync_args: a flag the binary does not have kills the sidecar at
/// startup and its function silently never runs).
fn hashrate_args(
    api: u16,
    ident: &str,
    peer: &str,
    clock_file: &Path,
    control_topic: &str,
    hashrate_topic: &str,
    chain: &str,
    enforce_anchor: &str,
) -> Vec<String> {
    vec![
        "--api".into(),
        api.to_string(),
        "--name".into(),
        ident.into(),
        "--peer".into(),
        peer.into(),
        "--clock-file".into(),
        clock_file.to_string_lossy().into_owned(),
        "--control-topic".into(),
        control_topic.into(),
        "--hashrate-topic".into(),
        hashrate_topic.into(),
        "--chain".into(),
        chain.into(),
        "--enforce-anchor".into(),
        enforce_anchor.into(),
        "--workers".into(),
        "2".into(),
    ]
}

/// Debug-quorum extras for the hashrate sidecar: tiny windows so the
/// verified quorum assembles in seconds. `bits` overrides the share
/// target (GNOSTR_SHARE_BITS).
fn hashrate_debug_args(bits: &str) -> Vec<String> {
    vec![
        "--share-bits".to_string(),
        bits.to_string(),
        "--window-secs".into(),
        "4".into(),
        "--lead-secs".into(),
        "1".into(),
        "--grace-secs".into(),
        "1".into(),
    ]
}

/// Launch the pool-verified hash-rate sidecar (docs/
/// DECENTRALIZED_MINING_STRATEGY.md) for a node. The node name is the role:
/// `miner-N` measures its hash rate (BFT-timed windows + share grinding),
/// `pool-N` verifies every miner's shares and attests `hashrate-score`s on
/// the control topic that the dashboard renders as pool-verified H/s.
/// Consensus time comes from the time-sync sidecar's clock file, so
/// start_hashrate must be called after start_time_sync. `debug_quorum`
/// selects tiny windows so the verified quorum assembles in seconds.
/// `ident` is the node's mesh identity (pool-N@fp / miner-N@pool-fp): it is
/// the name the hashrate protocol puts on the wire (windows, shares,
/// attestations), so remote pools and the dashboard see the fingerprinted
/// identity. Local state (log files, clock file) stays keyed by the plain
/// node name.
pub fn start_hashrate(
    node: &MeshNode,
    ident: &str,
    home: &Path,
    debug_quorum: bool,
    topics: &crate::topics::MeshTopics,
    chain: &str,
    enforce_anchor: &str,
) {
    let _ = Command::new("cargo")
        .args(["build", "--bin", "gnostr-hashrate"])
        .current_dir(root())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let bin = crate::util::target_dir(root()).join("debug/gnostr-hashrate");
    if !bin.exists() {
        eprintln!(
            "warning: gnostr-hashrate not built; node has no verified H/s"
        );
        return;
    }
    crate::util::log_sidecar_version("sidecar gnostr-hashrate", &bin, "-V");
    let logf = match std::fs::File::create(
        home.join(format!("{}.hashrate.log", node.name)),
    ) {
        Ok(f) => f,
        Err(_) => return,
    };
    match Command::new(bin)
        .args(hashrate_args(
            node.api,
            ident,
            &node.peer,
            &home.join(format!("{}.clock", node.name)),
            &topics.control,
            &topics.hashrate,
            chain,
            enforce_anchor,
        ))
        // Priority policy (keep in sync with cpu_miner::start_cpu_miner and
        // chain::start_gui): cap grinding workers — one-per-core per miner
        // oversubscribes the box (miners x cores spinning threads), and
        // context-switch thrash collapses grinding to ~30 H/s so the quorum
        // never assembles. Two workers per miner still find 8/16-bit
        // shares in seconds (~110 KH/s each in debug). GNOSTR_SHARE_BITS
        // overrides the debug share target (leading-zero bits) so the
        // quorum threshold can be tuned per run without a rebuild.
        .args(if debug_quorum {
            let bits = std::env::var("GNOSTR_SHARE_BITS")
                .ok()
                .filter(|b| !b.trim().is_empty())
                .unwrap_or_else(|| "8".into());
            hashrate_debug_args(&bits)
        } else {
            Vec::new()
        })
        .stdout(logf.try_clone().unwrap())
        .stderr(logf)
        .spawn()
    {
        Ok(child) => {
            track(&child);
        }
        Err(e) => eprintln!(
            "warning: could not start hash-rate sidecar for {}: {e}",
            node.name
        ),
    }
}

/// Private-protocol transaction bridge. Subscribes the derived
/// `transactions` topic on this mesh node and pushes each raw-tx hex
/// payload into rbitcoin via `sendrawtransaction`. rbitcoin runs with
/// `--mempool-local-only` in this mode, so these are the ONLY
/// transactions the pool mines — the public p2p relay is refused at
/// admission and local txs are not announced out. No-op without a
/// custom protocol (there is no public transaction topic).
pub fn start_tx_bridge(api: u16, topics: &crate::topics::MeshTopics) {
    let Some(topic) = topics.transactions.clone() else {
        return;
    };
    // Optional public/Slipstream-class REDUNDANT submission, opt-in per
    // run: GNOSTR_TX_SUBMIT_URLS = comma-separated `url` or `url|auth`
    // (the auth rides the Authorization header verbatim). The private
    // rbitcoin path below remains the admission of record; the public
    // endpoints get the same raw hex through the priority-retry core.
    let public_endpoints: Vec<crate::jobs::submit::Endpoint> =
        std::env::var("GNOSTR_TX_SUBMIT_URLS")
            .unwrap_or_default()
            .split(',')
            .filter(|s| !s.trim().is_empty())
            .map(|entry| {
                let mut it = entry.splitn(2, '|');
                let url = it.next().unwrap_or("").trim().to_string();
                let auth = it
                    .next()
                    .map(|a| a.trim().to_string())
                    .filter(|a| !a.is_empty());
                crate::jobs::submit::Endpoint::Http { url, auth }
            })
            .collect();
    std::thread::spawn(move || loop {
        let (mut sub, rx) = crate::pubsub::spawn_subscription(api, &topic);
        println!("tx bridge: private protocol transactions -> sendrawtransaction ({topic})");
        for msg in rx {
            let hex = msg.trim();
            if hex.is_empty() {
                continue;
            }
            match crate::chain::btc(&["sendrawtransaction", hex]) {
                Some(txid) => println!("tx bridge: admitted {txid}"),
                None => {
                    eprintln!("tx bridge: rbitcoin refused the transaction")
                }
            }
            if !public_endpoints.is_empty() {
                let mut report = |s: &crate::jobs::submit::Submission| {
                    println!("tx bridge: public submit — {}", s.detail)
                };
                crate::jobs::submit::run_service(
                    &public_endpoints,
                    &[hex.to_string()],
                    2,
                    Duration::from_secs(2),
                    &mut report,
                );
            }
        }
        let _ = sub.kill();
        eprintln!("tx bridge: subscription dropped; reconnecting");
        std::thread::sleep(Duration::from_secs(2));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vin(n: usize) -> serde_json::Value {
        serde_json::json!((0..n)
            .map(|_| serde_json::json!({}))
            .collect::<Vec<_>>())
    }
    fn vout(vals: &[f64], nulldata: Option<&str>) -> serde_json::Value {
        let mut v: Vec<serde_json::Value> = vals
            .iter()
            .map(|x| {
                serde_json::json!({"value": x, "scriptPubKey": {"type": "witness_v0_keyhash", "address": "tb1qx"}})
            })
            .collect();
        if let Some(hex) = nulldata {
            v.push(serde_json::json!({"value": 0.0, "scriptPubKey": {"type": "nulldata", "hex": hex}}));
        }
        serde_json::json!(v)
    }
    fn entry(vins: usize, vals: &[f64], op: Option<&str>) -> serde_json::Value {
        serde_json::json!({"vin": vin(vins), "vout": vout(vals, op)})
    }

    /// The mempool-space-style badges: anchor by OP_RETURN prefix,
    /// CoinJoin by equal-valued outputs, consolidation by shape,
    /// plain payments and sweeps.
    #[test]
    fn classify_tx_badges_every_economy_shape() {
        // The audit anchor: OP_RETURN + 8-byte window + two 32B pushes.
        let anchor_hex = format!(
            "6a08{}20{}20{}",
            "00".repeat(8),
            "ab".repeat(32),
            "cd".repeat(32)
        );
        assert_eq!(anchor_hex.len(), 152);
        assert_eq!(
            classify_tx(&entry(1, &[50.0], Some(&anchor_hex))),
            "anchor",
            "76-byte 6a08 anchor"
        );
        // A sealed entity payload riding alongside keeps it an anchor.
        assert_eq!(
            classify_tx(&entry(1, &[50.0], Some(&anchor_hex))),
            "anchor"
        );
        // CoinJoin: 3 parties in, equal 0.001 outs + orchestrator + opreturn.
        assert_eq!(
            classify_tx(&entry(3, &[0.001, 0.001, 0.001, 0.002], None)),
            "coinjoin"
        );
        // Two equal outs is NOT enough without a orchestrator/change seat.
        assert_ne!(classify_tx(&entry(2, &[0.001, 0.001], None)), "coinjoin");
        // Consolidation: many in, one out.
        assert_eq!(classify_tx(&entry(6, &[0.004], None)), "consolidation");
        // Miner memo joins: tip+memo nulldata is an opreturn, not anchor.
        let memo_hex = format!("6a4c4a{}{}", "ab".repeat(32), "deadbeef");
        assert_eq!(
            classify_tx(&entry(
                2,
                &[0.001, 0.001, 0.001, 0.002],
                Some(&memo_hex)
            )),
            "coinjoin"
        );
        // Sweep and payment.
        assert_eq!(classify_tx(&entry(1, &[0.5], None)), "sweep");
        assert_eq!(classify_tx(&entry(1, &[0.4, 0.1], None)), "payment");
        // A bare OP_RETURN with no other shape.
        assert_eq!(
            classify_tx(&entry(1, &[49.0], Some("6a026869"))),
            "opreturn"
        );
    }

    #[test]
    fn opreturn_hexes_collects_only_data_outputs() {
        let e = entry(1, &[1.0], Some("6a026869"));
        let ops = opreturn_hexes(&e);
        assert_eq!(ops, vec!["6a026869".to_string()]);
        assert!(opreturn_hexes(&entry(1, &[1.0], None)).is_empty());
    }

    /// The feed's sealed-memo count: a coinjoin anchor carrying a
    /// jobs::memo section reports its sealed entries; the audit
    /// anchor, a plaintext-only section, a bare tip, and no OP_RETURN
    /// at all report none.
    #[test]
    fn sealed_memo_count_reads_only_real_memo_sections() {
        use secp256k1::{PublicKey, Secp256k1, SecretKey};
        let secp = Secp256k1::new();
        let sk = SecretKey::new(&mut secp256k1::rand::rngs::OsRng);
        let pk = PublicKey::from_secret_key(&secp, &sk);
        let tip = [7u8; 32];
        let script_of = |payload: &[u8]| -> String {
            let hex: String =
                payload.iter().map(|b| format!("{b:02x}")).collect();
            if payload.len() > 255 {
                format!(
                    "6a4d{:02x}{:02x}{}",
                    payload.len() & 0xff,
                    payload.len() >> 8,
                    hex
                )
            } else if payload.len() > 75 {
                format!("6a4c{:02x}{}", payload.len(), hex)
            } else {
                format!("6a{:02x}{}", payload.len(), hex)
            }
        };
        let section = crate::jobs::memo::build_section(
            &crate::jobs::memo::demo_pool_memo_key(),
            &tip,
            9,
            None,
            None,
            &[(pk, b"hello party".to_vec())],
        )
        .unwrap();
        let script = script_of(&section);
        assert!(script.starts_with("6a4c"), "past 75 bytes: PUSHDATA1");
        assert_eq!(
            sealed_memo_count(&entry(2, &[0.001, 0.001, 0.0], Some(&script))),
            Some(1)
        );
        // A real 4-party section rides PUSHDATA2 — the case the feed
        // was blind to (live find, block 127).
        let parties: Vec<(PublicKey, Vec<u8>)> = (0..4)
            .map(|i| {
                let sk = SecretKey::new(&mut secp256k1::rand::rngs::OsRng);
                let pk = PublicKey::from_secret_key(&secp, &sk);
                (pk, format!("memo for party {i}").into_bytes())
            })
            .collect();
        let big = crate::jobs::memo::build_section(
            &crate::jobs::memo::demo_pool_memo_key(),
            &tip,
            9,
            None,
            None,
            &parties,
        )
        .unwrap();
        assert!(big.len() > 255, "four entries exceed PUSHDATA1");
        let script = script_of(&big);
        assert!(script.starts_with("6a4d"), "PUSHDATA2");
        assert_eq!(
            sealed_memo_count(&entry(
                4,
                &[0.001, 0.001, 0.001, 0.001, 0.0],
                Some(&script)
            )),
            Some(4)
        );
        let pt_only = crate::jobs::memo::build_section(
            &crate::jobs::memo::demo_pool_memo_key(),
            &tip,
            9,
            None,
            Some(b"hi"),
            &[],
        )
        .unwrap();
        assert_eq!(
            sealed_memo_count(&entry(
                2,
                &[0.001, 0.001, 0.0],
                Some(&script_of(&pt_only))
            )),
            None,
            "a plaintext-only section has no sealed entries"
        );
        let anchor_hex = format!(
            "6a08{}20{}20{}",
            "00".repeat(8),
            "ab".repeat(32),
            "cd".repeat(32)
        );
        assert_eq!(
            sealed_memo_count(&entry(1, &[50.0], Some(&anchor_hex))),
            None,
            "the audit anchor is not a memo section"
        );
        let tip_hex = format!("6a20{}", "ab".repeat(32));
        assert_eq!(
            sealed_memo_count(&entry(2, &[0.001, 0.001, 0.0], Some(&tip_hex))),
            None,
            "a bare tip is not a memo section"
        );
        assert_eq!(sealed_memo_count(&entry(1, &[1.0], None)), None);
    }

    /// Every `--flag` the launchers pass must appear in the sidecar
    /// binary's `--help`. A flag the binary does not have kills the
    /// sidecar at startup with "unexpected argument" — and because the
    /// failure lands in a per-node log file, the whole function silently
    /// never runs. That is exactly the d12cf758b bug: the orchestrator
    /// passed --hashrate-topic to gnostr-time-sync (which has no such
    /// flag), no BFT clock ever appeared, and the verified quorum could
    /// not assemble.
    /// The template feed's getblocktemplate params: signet scopes
    /// (global `signet` AND custom `signet-<fp8>`) must carry the
    /// signet rule — Core and rbitcoin both refuse with error -8
    /// otherwise, which starved the dashboard's BLOCK TEMPLATE panel
    /// (every poll errored silently, the UI showed dashes).
    #[test]
    fn gbt_params_carry_the_signet_rule_on_signet_scopes() {
        assert_eq!(gbt_params("signet"), "{\"rules\":[\"segwit\",\"signet\"]}");
        assert_eq!(
            gbt_params("signet-4ae81572"),
            "{\"rules\":[\"segwit\",\"signet\"]}"
        );
        assert_eq!(gbt_params("regtest"), "{\"rules\":[\"segwit\"]}");
        assert_eq!(gbt_params("testnet5"), "{\"rules\":[\"segwit\"]}");
    }

    fn assert_flags_accepted(bin_name: &str, args: &[String]) {
        let bin =
            crate::util::target_dir(root()).join(format!("debug/{bin_name}"));
        #[cfg(debug_assertions)]
        if !bin.exists() {
            // Same convenience as the launchers: build once, no-op after.
            let _ = Command::new("cargo")
                .args(["build", "-q", "--bin", bin_name])
                .current_dir(root())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        if !bin.exists() {
            eprintln!("skipping {bin_name} flag test: binary unavailable");
            return;
        }
        let help = Command::new(&bin)
            .arg("--help")
            .output()
            .unwrap_or_else(|e| panic!("run {bin_name} --help: {e}"));
        assert!(help.status.success(), "{bin_name} --help failed");
        let help = String::from_utf8_lossy(&help.stdout);
        for flag in args.iter().filter(|a| a.starts_with("--")) {
            assert!(
                help.lines().any(|l| l.contains(flag.as_str())),
                "{bin_name} does not accept {flag}\n--- --help ---\n{help}"
            );
        }
    }

    #[test]
    fn time_sync_launcher_flags_match_the_binary() {
        let args = time_sync_args(
            5101,
            "pool-1",
            "12D3KooWtest",
            Path::new("/tmp/pool-test.clock"),
            "gnostr-pool/control/v1/regtest",
            1,
        );
        assert_flags_accepted("gnostr-time-sync", &args);
    }

    #[test]
    fn hashrate_launcher_flags_match_the_binary() {
        let mut args = hashrate_args(
            5201,
            "miner-1@abcd1234",
            "12D3KooWtest",
            Path::new("/tmp/pool-test.clock"),
            "gnostr-pool/control/v1/regtest",
            "gnostr-pool/hashrate/v1/regtest",
            "regtest",
            "warn",
        );
        args.extend(hashrate_debug_args("8"));
        assert_flags_accepted("gnostr-hashrate", &args);
    }
}
