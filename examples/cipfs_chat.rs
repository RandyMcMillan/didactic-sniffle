//! cipfs-chat — the agent-chat protocol served by the c-ipfs C stack
//! (libipfs.a via the `cipfs` crate) instead of the kubo Go FFI: the
//! #49 backend spike's second step, proving the crate as a standalone
//! NETWORKED node (scripts/multimachine-test.sh drives it with
//! BACKEND=cipfs; examples/cipfs_probe.rs is the in-process proof).
//!
//! Same wire, same CLI shape as agent-chat so the multimachine gate
//! can swap backends:
//!
//!   * topic agent-chat/chat/<protocol>, envelope
//!     {"v":1,"name":...,"peer":...,"ts":...,"text":...}
//!   * `--name NAME` `--connect MULTIADDR` (repeatable) `--json`
//!   * `--say TEXT [--linger SECS]` publish once, linger, exit
//!   * interactive/stdin mode: each line is published (fifo-driveable);
//!     the process exits on stdin EOF like agent-chat
//!   * startup prints `peer <ID>` and `connected <addr>` lines
//!     (stderr under --json, stdout otherwise)
//!
//!   cargo run --example cipfs_chat --features cipfs-backend -- \
//!       --name ops-c --connect /ip4/<host>/tcp/4001/p2p/<peer> --json
//!
//! C-stack constraints found by the spike (AGENTS.md): fixed ports
//! only (tcp/0 segfaults its embedded start — hence --swarm-port/
//! --api-port), config key ORDER preserved when patching, pubsub via
//! Pubsub.Enabled + Router=gossipsub.

use std::io::BufRead;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

const PROTOCOL: &str = env!("GNOSTR_POOL_PROTOCOL");
const TOPIC_CHAT: &str =
    concat!("agent-chat/chat/", env!("GNOSTR_POOL_PROTOCOL"));

/// A free localhost port, probed by binding :0 and releasing (fine for
/// tests; the C stack needs a concrete port in its config).
fn free_port() -> String {
    std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .map(|a| a.port().to_string())
        .unwrap_or_else(|_| "4701".into())
}

/// Order-preserving config patch (see cipfs_probe for why: the C
/// config reader walks tokens forward, and tcp/0 segfaults its start).
fn patch_config(repo: &Path, swarm_port: &str, api_port: &str) {
    let cfg_path = repo.join("config");
    let raw = std::fs::read_to_string(&cfg_path).expect("repo config");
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
        serde_json::json!([format!("/ip4/0.0.0.0/tcp/{swarm_port}")]);
    cfg["Addresses"]["API"] =
        serde_json::json!(format!("/ip4/127.0.0.1/tcp/{api_port}"));
    if let Some(m) = cfg.pointer_mut("/Discovery/MDNS/Enabled") {
        *m = serde_json::json!(false);
    }
    cfg["Bootstrap"] = serde_json::json!([]);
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
    for k in obj.keys() {
        if !order.iter().any(|o| o == k) {
            emit(k, &mut out, &mut first);
        }
    }
    out.push_str("\n}\n");
    std::fs::write(&cfg_path, out).expect("config write");
}

fn main() {
    let mut name = format!("cipfs-chat-{}", std::process::id());
    let mut connects: Vec<String> = Vec::new();
    let mut say: Option<String> = None;
    let mut linger: u64 = 10;
    let mut json = false;
    // Defaults: probed free ports (the C stack segfaults on tcp/0, so
    // ephemeral-at-bind is out; probing avoids fixed-port collisions
    // between concurrent runs).
    let mut swarm_port = String::new();
    let mut api_port = String::new();
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--name" => name = it.next().unwrap_or(name),
            "--connect" => {
                if let Some(c) = it.next() {
                    connects.push(c)
                }
            }
            "--say" => say = it.next(),
            "--linger" => {
                linger = it.next().and_then(|s| s.parse().ok()).unwrap_or(10)
            }
            "--json" => json = true,
            "--swarm-port" => swarm_port = it.next().unwrap_or(swarm_port),
            "--api-port" => api_port = it.next().unwrap_or(api_port),
            other => {
                eprintln!(
                    "cipfs-chat {PROTOCOL} — unknown arg '{other}'\n\
                     usage: --name N [--connect ADDR]... [--say TEXT \
                     [--linger SECS]] [--json] [--swarm-port P] \
                     [--api-port P]"
                );
                std::process::exit(2);
            }
        }
    }
    // Diagnostics go to stderr in --json mode so stdout stays parseable.
    macro_rules! diag {
        ($($arg:tt)*) => {
            if json { eprintln!($($arg)*); } else { println!($($arg)*); }
        };
    }

    let repo =
        std::env::temp_dir().join(format!("cipfs-chat-{}", std::process::id()));
    std::fs::create_dir_all(&repo).expect("repo dir");
    if swarm_port.is_empty() {
        swarm_port = free_port();
    }
    if api_port.is_empty() {
        api_port = free_port();
    }
    cipfs::init_repo(&repo).expect("cipfs init");
    patch_config(&repo, &swarm_port, &api_port);
    let node = cipfs::Node::start(&repo, true).expect("cipfs start");
    let peer = node.peer_id().expect("peer id");
    diag!(
        "cipfs-chat {PROTOCOL} — name '{name}', repo '{}'",
        repo.display()
    );
    diag!("peer {peer}");
    if let Ok(addrs) = node.listening_addrs() {
        for a in addrs.lines().filter(|l| !l.is_empty()) {
            diag!("listening {a}");
        }
    }

    for c in &connects {
        match node.connect(c) {
            Ok(()) => diag!("connected {c}"),
            Err(e) => eprintln!("connect {c} failed: {e}"),
        }
    }

    let sub = node.subscribe(TOPIC_CHAT).expect("subscribe");
    let stop = Arc::new(AtomicBool::new(false));
    let reader = {
        let stop = stop.clone();
        let json = json;
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                match sub.next(1000) {
                    Ok(Some(m)) => {
                        let text = String::from_utf8_lossy(&m.data);
                        if json {
                            println!("{text}");
                        } else {
                            let v: serde_json::Value =
                                serde_json::from_str(&text)
                                    .unwrap_or(serde_json::Value::Null);
                            let who = v["name"].as_str().unwrap_or("?");
                            let body =
                                v["text"].as_str().unwrap_or(text.as_ref());
                            println!("[{who}] {body}");
                        }
                    }
                    Ok(None) => {}
                    Err(_) => break,
                }
            }
        })
    };

    let publish = |text: &str| {
        let env = serde_json::json!({
            "v": 1,
            "name": name,
            "peer": peer,
            "ts": std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0),
            "text": text,
        });
        if let Err(e) = node.publish(TOPIC_CHAT, env.to_string().as_bytes()) {
            eprintln!("publish failed: {e}");
        }
    };

    if let Some(text) = say {
        publish(&text);
        diag!("published; lingering {linger}s for mesh graft");
        std::thread::sleep(std::time::Duration::from_secs(linger));
    } else {
        let stdin = std::io::stdin();
        for line in std::io::BufReader::new(stdin.lock())
            .lines()
            .map_while(Result::ok)
        {
            let line = line.trim_end().to_string();
            if !line.is_empty() {
                publish(&line);
            }
        }
    }

    stop.store(true, Ordering::Relaxed);
    let _ = reader.join();
    let _ = node.stop();
    let _ = std::fs::remove_dir_all(&repo);
}
