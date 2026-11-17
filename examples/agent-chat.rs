//! agent-chat — decentralized chat + pool monitoring over the pool's IPFS
//! pubsub mesh, for agents (and humans driving them) to collaborate across
//! machines without any central server.
//!
//! # What it does
//!
//! Starts an in-process Kubo node (FFI, same stack as the pool's mesh
//! nodes), joins two GossipSub topics, and gives you a prompt:
//!
//!   * `agent-chat/chat/<protocol>` — the chat room. Every message is a
//!     self-describing JSON envelope, so receivers can attribute, dedupe and
//!     log without any handshake:
//!
//!     ```json
//!     {"v":1,"name":"miner-ops-1","peer":"12D3KooW…","ts":1762560000,"text":"hello"}
//!     ```
//!
//!   * the pool control topic (chain-scoped: `gnostr-pool/control/v1/
//!     <chain>`, `--chain` selects the network, default regtest) — every
//!     pool node, coordinator and dashboard publishes a
//!     `{"type":"health","pool":"pool-1@abcd…","peer":"12D3…","chain":"regtest","ts":…}`
//!     heartbeat every 5 s. agent-chat subscribes to it, so `/pools` shows
//!     the live mesh graph — pools on this machine AND on other LAN
//!     machines — with each pool's chain and seconds-since-last-beat age.
//!     This is the same graph the dashboard draws; use it to monitor
//!     remote pools from a shell or a script.
//!
//! # Running it
//!
//! ```sh
//! # two agents on one machine (mDNS finds each other, or dial explicitly)
//! cargo run --example agent-chat -- --name ops-a
//! cargo run --example agent-chat -- --name ops-b
//!
//! # across machines on the LAN: dial the peer's LAN address (the addr is
//! # printed on startup; append /p2p/<PEER_ID> — required, a bare ip:port
//! # multiaddr has no peer identity to dial)
//! cargo run --example agent-chat -- --name laptop \
//!     --connect /ip4/192.168.1.20/tcp/4001/p2p/12D3KooW…
//!
//! # across NATs: join the public IPFS DHT. Routing auto + relay client +
//! # hole punching (enabled by this example) then find a public relay,
//! # reserve a slot, and punch direct connections — no LAN, no port forward.
//! cargo run --example agent-chat -- --name field-node --public
//!
//! # private mesh behind NATs without the public DHT: both sides --connect a
//! # shared relay-v2 peer; reservations + hole punching work the same, with
//! # no third-party infrastructure beyond that relay.
//! cargo run --example agent-chat -- --connect /ip4/<relay>/tcp/4001/p2p/<relay-peer>
//! ```
//!
//! Startup prints `peer <PEER_ID>` and one `listening <MULTIADDR>` line per
//! bound address. **To be dialed, give the other side
//! `<MULTIADDR>/p2p/<PEER_ID>`.** On the LAN you can skip --connect entirely:
//! mDNS discovers peers within a few seconds of both nodes being up.
//!
//! # NAT traversal (what is enabled, exactly)
//!
//! The repo config this example writes turns on the full client-side
//! traversal stack, in both default and --public mode:
//!
//!   * `Swarm.EnableHolePunching: true` and `Swarm.RelayClient: true`, so any
//!     relay the node is connected to (public relay fleet under `--public`'s
//!     routing-auto, or a `--connect`ed relay-v2 peer) can anchor a
//!     coordinated direct connection.
//!   * QUIC listener alongside TCP (`/udp/0/quic-v1`): hole punching over QUIC
//!     is the reliable path; TCP simultaneous-open is the fallback.
//!   * All-interface listeners, so the node is dialable from the LAN and
//!     AutoNAT can classify it for relay selection.
//!
//! `Swarm.RelayService` stays OFF: this node relays for nobody by default
//! (bandwidth), it only *uses* relays. AutoTLS (libp2p.direct certificates)
//! additionally applies under `--public`, giving publicly-reachable nodes a
//! wss address for browser-grade dialers.
//!
//! Note this example previously pinned relay OFF because of an FFI-node crash
//! that no longer reproduces on the current vendored kubo: a fully
//! relay/hole-punch/AutoTLS-enabled FFI node now stays up indefinitely
//! (verified: 75s soak with relay service + hole punching + AutoTLS, clean
//! start/stop). The stack is on; if the crash ever resurfaces, capture the
//! exit code and stderr from a `--public` run before disabling anything.
//!
//! Repo (identity + message cache) persists in `./.gnostr/agent-chat`;
//! override with `--repo DIR` or `AGENT_CHAT_REPO`. Delete the directory to
//! get a fresh identity. Note the repo is what your `name` is NOT: `name` is
//! per-invocation display text carried inside every message.
//!
//! # Commands (interactive prompt)
//!
//! ```text
//! /whoami          print "<name>@<peer-id>"
//! /peers           swarm peers + chat-topic mesh members
//! /pools           pools seen via heartbeats: ident, peer, age of last beat
//! /name NEWNAME    change display name for subsequent messages
//! /quit            leave (Ctrl-D / Ctrl-C also work)
//! /help            one-line reminder
//! ```
//!
//! Anything not starting with `/` is chat — published to every joined peer.
//! Incoming chat lines print as `[name@peer8] text`; unknown/plain payloads
//! print as `[peer8] raw`.
//!
//! # Scripting (for agents, cron, automation)
//!
//! Three non-interactive modes exist so another program can drive this:
//!
//!   `--say "text"`    publish one message, linger `--linger` seconds
//!                     (default 10) so the mesh can graft, then exit. The
//!                     exit code is 0 once the message was handed to the
//!                     publish path.
//!   `--cmd pools`     run one slash command and print its result to stdout,
//!                     then exit. Useful with `--json`.
//!   `--json`          machine-readable stdout: chat messages and command
//!                     results arrive as single-line JSON objects
//!                     (`{"type":"chat",…}`, `{"type":"pools","pools":[…]}`),
//!                     chat-name annotations preserved. Diagnostics stay on
//!                     stderr — stdout is parse-safe.
//!
//! Examples:
//!
//! ```sh
//! # announce to every joined agent, then leave
//! cargo run -q --example agent-chat -- --name ci-bot \
//!     --say "build 0.5.10 green" --linger 15
//!
//! # monitor remote pools from a cron job (one shot, JSON out)
//! cargo run -q --example agent-chat -- --json --cmd pools
//!
//! # long-lived monitor: join the mesh and stream heartbeats as JSON
//! cargo run -q --example agent-chat -- --json --name monitor-1
//! ```
//!
//! # Known constraints (do not "fix" blindly)
//!
//!   * `--connect` dials synchronously and needs the `/p2p/<PEER_ID>` suffix;
//!     a fresh node may refuse the first dial, so the example retries up to
//!     4 times at 3 s intervals before warning.
//!   * GossipSub mesh grafting takes seconds; in `--say` mode keep `--linger`
//!     >= 10 when talking to newly-started peers.
//!   * The repo config MUST be built as `init_repo`/`init_repo_networked`
//!     plus JSON patches to `<repo>/config` (the recipe in src/ipfs_node.rs).
//!     `init_repo_with_config` — full-config JSON through the FFI — produces
//!     nodes that report listening addresses but never bind them; that is a
//!     kubo-side quirk, not something to work around here.

use gnostr_pool_ffi::Node;
use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const PROTOCOL: &str = env!("GNOSTR_POOL_PROTOCOL");
const AGENT_SUFFIX: &str = "agent-chat/v1";
const TOPIC_CHAT: &str =
    concat!("agent-chat/chat/", env!("GNOSTR_POOL_PROTOCOL"));

#[derive(Clone)]
struct Args {
    name: String,
    connects: Vec<String>,
    public: bool,
    repo: String,
    /// Bitcoin network whose control topic we join (coordinator heartbeats
    /// are chain-scoped: gnostr-pool/control/v1/<chain>).
    chain: String,
    /// Publish this text instead of opening the prompt, then exit.
    say: Option<String>,
    /// Seconds to stay joined in --say/--cmd mode so the mesh can graft.
    linger: u64,
    /// Run one slash command (e.g. "pools") and exit.
    cmd: Option<String>,
    /// Machine-readable stdout (JSON lines; diagnostics stay on stderr).
    json: bool,
}

fn parse_args() -> Args {
    let mut name =
        std::env::var("AGENT_CHAT_NAME").unwrap_or_else(|_| whoami());
    let mut connects = Vec::new();
    let mut public = false;
    let mut repo = std::env::var("AGENT_CHAT_REPO")
        .unwrap_or_else(|_| "./.gnostr/agent-chat".into());
    let mut chain = std::env::var("AGENT_CHAT_CHAIN")
        .unwrap_or_else(|_| "regtest".into());
    let mut say = None;
    let mut linger: u64 = 10;
    let mut cmd = None;
    let mut json = false;
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "-V" | "--version" => {
                println!(
                    "{} {} ({})",
                    env!("CARGO_PKG_NAME"),
                    env!("CARGO_PKG_VERSION"),
                    env!("BUILD_GIT_HASH")
                );
                std::process::exit(0);
            }
            "--name" => name = it.next().unwrap_or(name),
            "--connect" => {
                if let Some(addr) = it.next() {
                    connects.push(addr);
                }
            }
            "--public" => public = true,
            "--repo" => repo = it.next().unwrap_or(repo),
            "--chain" => chain = it.next().unwrap_or(chain),
            "--say" => say = it.next(),
            "--linger" => {
                linger = it.next().and_then(|s| s.parse().ok()).unwrap_or(10)
            }
            "--cmd" => cmd = it.next(),
            "--json" => json = true,
            "-h" | "--help" => {
                print!(
                    "agent-chat {PROTOCOL} — decentralized agent chat over the pool mesh

USAGE:
  agent-chat [--name NAME] [--connect MULTIADDR]... [--public] [--repo DIR]
             [--chain CHAIN] [--say TEXT [--linger SECS]] [--cmd COMMAND]
             [--json]

OPTIONS:
  --name NAME       display name in chat (default $USER@hostname)
  --connect ADDR    dial a peer; ADDR must end in /p2p/<PEER_ID>; repeatable
  --public          join the public IPFS DHT (default bootstrap peers)
  --repo DIR        kubo repo dir (default ./.gnostr/agent-chat, persistent)
  --chain CHAIN     bitcoin network to monitor (default regtest; the pool
                    control topic is chain-scoped, control/v1/<CHAIN>)
  --say TEXT        publish TEXT, linger, exit (scripting mode)
  --linger SECS     how long --say/--cmd stay joined (default 10)
  --cmd COMMAND     run one slash command non-interactively (whoami/peers/pools)
  --json            stdout as single-line JSON (diagnostics stay on stderr)

INTERACTIVE COMMANDS:
  /whoami /peers /pools /name NAME /quit /help
"
                );
                std::process::exit(0);
            }
            other => {
                eprintln!("unknown option: {other} (try --help)");
                std::process::exit(1);
            }
        }
    }
    Args {
        name,
        connects,
        public,
        repo,
        chain,
        say,
        linger,
        cmd,
        json,
    }
}

fn whoami() -> String {
    let user = std::env::var("USER").unwrap_or_else(|_| "agent".into());
    let host = std::env::var("HOSTNAME")
        .ok()
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| {
            std::process::Command::new("hostname")
                .output()
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .unwrap_or_else(|_| "localhost".into())
        });
    format!("{user}@{host}")
}

/// A pool / coordinator / dashboard seen via its control-topic heartbeat.
struct PoolSeen {
    peer: String,
    /// Bitcoin network the pool mines on (heartbeat "chain" field).
    chain: String,
    last: Instant,
}

fn short_peer(peer: &str) -> &str {
    if peer.len() > 8 {
        &peer[..8]
    } else {
        peer
    }
}

/// Set `value` at the dotted-key path inside a JSON config object, creating
/// intermediate objects as needed. Mirrors the patch helper in
/// src/ipfs_node.rs — keep the two in sync.
fn set_cfg(
    cfg: &mut serde_json::Value,
    path: &[&str],
    value: serde_json::Value,
) {
    let mut node = cfg;
    for key in &path[..path.len() - 1] {
        if !node.get(key).is_some_and(|v| v.is_object()) {
            node[*key] = serde_json::json!({});
        }
        node = &mut node[*key];
    }
    node[path[path.len() - 1]] = value;
}

/// Create the repo the way the pool nodes do (FFI default or networked
/// config, which binds listeners correctly), then patch `<repo>/config`.
/// Do NOT switch this to `init_repo_with_config`: full-config JSON through
/// the FFI produces nodes that report listening addresses but never bind
/// them (see the file-level docs).
fn init_repo(path: &str, public: bool) -> Result<(), String> {
    let p = std::path::Path::new(path);
    if !p.join("config").exists() {
        if public {
            gnostr_pool_ffi::init_repo_networked(path)?;
        } else {
            gnostr_pool_ffi::init_repo(path)?;
        }
    }
    let cfg_path = p.join("config");
    let mut cfg: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(&cfg_path)
            .map_err(|e| format!("read {}: {e}", cfg_path.display()))?,
    )
    .map_err(|e| format!("parse {}: {e}", cfg_path.display()))?;
    set_cfg(&mut cfg, &["Pubsub", "Enabled"], true.into());
    set_cfg(&mut cfg, &["Pubsub", "Router"], "gossipsub".into());
    set_cfg(&mut cfg, &["Discovery", "MDNS", "Enabled"], true.into());
    // Full client-side NAT traversal: punch direct connections through any
    // relay this node is connected to (public relay fleet under --public's
    // routing-auto, or a --connected relay-v2 peer). RelayService stays OFF:
    // we relay for nobody by default, we only use relays. The circuit-relay
    // transport must be enabled alongside the client — kubo's FFI default
    // disables it, and client/service ON with the transport OFF is the
    // combination that used to take the whole process down (exit 1, no
    // message): the relay host constructor fails at startup. Verified stable
    // on the current vendored kubo (75s soak, relay+holepunch+AutoTLS).
    set_cfg(&mut cfg, &["Swarm", "EnableHolePunching"], true.into());
    set_cfg(
        &mut cfg,
        &["Swarm", "RelayClient"],
        serde_json::json!({ "Enabled": true }),
    );
    set_cfg(
        &mut cfg,
        &["Swarm", "RelayService"],
        serde_json::json!({ "Enabled": false }),
    );
    set_cfg(
        &mut cfg,
        &["Swarm", "Transports", "Network", "Relay"],
        true.into(),
    );
    // QUIC alongside TCP: the reliable hole-punching transport.
    set_cfg(
        &mut cfg,
        &["Swarm", "Transports", "Network", "QUIC"],
        true.into(),
    );
    set_cfg(&mut cfg, &["Version", "AgentSuffix"], AGENT_SUFFIX.into());
    // Silence kubo's CGNAT banner (Internal.CGNATCheck): the check fires on
    // this network (RFC 6598 carrier-grade NAT) and its multi-line warning
    // tears the interactive prompt apart. The NAT facts it states are real —
    // this is exactly why hole punching + relay are enabled above — they
    // just do not need re-stating on every startup.
    set_cfg(&mut cfg, &["Internal", "CGNATCheck"], false.into());
    // All-interface listeners (TCP + QUIC): dialable from the LAN, and
    // AutoNAT/hole punching need a non-loopback listener to classify and
    // upgrade. Public mode keeps the networked-init all-interface set.
    if !public {
        set_cfg(
            &mut cfg,
            &["Addresses", "Swarm"],
            serde_json::json!([
                "/ip4/0.0.0.0/tcp/0",
                "/ip4/0.0.0.0/udp/0/quic-v1",
            ]),
        );
    }
    std::fs::write(&cfg_path, serde_json::to_string_pretty(&cfg).unwrap())
        .map_err(|e| format!("write {}: {e}", cfg_path.display()))
}

fn main() {
    let args = parse_args();
    // Pool control heartbeats are chain-scoped (gnostr-pool/control/v1/
    // <chain>); join the chain this agent monitors.
    let control_topic =
        gnostr_pool_ffi::topics::MeshTopics::derive(None, args.chain.trim())
            .control;
    eprintln!(
        "agent-chat {PROTOCOL} — name '{}', repo '{}', chain '{}' ({control_topic})",
        args.name, args.repo, args.chain
    );

    if let Err(e) = init_repo(&args.repo, args.public) {
        eprintln!("repo init failed: {e}");
        std::process::exit(1);
    }
    let node = Node::start(&args.repo, true).expect("start node");
    let peer = node.peer_id().unwrap_or_default();
    eprintln!("peer {peer}");
    for line in node.listening_addrs().unwrap_or_default().lines() {
        if !line.is_empty() {
            eprintln!("listening {line}/p2p/{peer}  <- dialable address");
        }
    }
    for addr in &args.connects {
        // Swarm().Connect dials synchronously and the peer ID suffix is
        // mandatory (/p2p/<PEER_ID>); a fresh host can refuse the first
        // attempt, so retry before warning.
        let mut ok = false;
        for attempt in 1..=4 {
            if node.connect(addr) {
                eprintln!("connected {addr}");
                ok = true;
                break;
            }
            if attempt == 4 {
                eprintln!(
                    "warning: connect {addr} failed: {}",
                    gnostr_pool_ffi::last_error()
                        .unwrap_or_else(|| "unknown".into())
                );
            }
            std::thread::sleep(Duration::from_secs(3));
        }
        if !ok {
            eprintln!("hint: get the peer's startup 'listening …/p2p/…' line and retry");
        }
    }
    if args.public {
        for bp in [
            "/dnsaddr/bootstrap.libp2p.io/p2p/QmNnooDu7bfjPFoTZYxMNLWUQJyrVwtbZg5gBMjTezGAJN",
            "/dnsaddr/bootstrap.libp2p.io/p2p/QmQCU2EcMqAqQPRGAiQWWHEj4YA4Mtb5DrmATppA1gVwAf",
        ] {
            let _ = node.connect(bp);
        }
        eprintln!("public DHT: bootstrap dialed (gossipsub mesh forms via peer exchange)");
    }

    // Subscriptions: one thread each — PubSubSubscription::next blocks.
    let chat_sub = node
        .pubsub_subscribe(TOPIC_CHAT)
        .expect("subscribe chat topic");
    let ctl_sub = node
        .pubsub_subscribe(control_topic.as_str())
        .expect("subscribe pool control topic");

    let my_peer = peer.clone();
    let display = Arc::new(Mutex::new(args.name.clone()));
    let pools: Arc<Mutex<HashMap<String, PoolSeen>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let json_mode = args.json;

    // --- incoming chat -----------------------------------------------------
    std::thread::spawn(move || loop {
        match chat_sub.next(Duration::from_secs(1)) {
            Ok(Some(m)) => {
                if m.from == my_peer {
                    continue; // own echo
                }
                let text = String::from_utf8_lossy(&m.data);
                let (name, body) =
                    match serde_json::from_str::<serde_json::Value>(&text) {
                        Ok(v) => (
                            v["name"].as_str().unwrap_or("?").to_string(),
                            v["text"].as_str().unwrap_or(&text).to_string(),
                        ),
                        Err(_) => {
                            (short_peer(&m.from).to_string(), text.to_string())
                        }
                    };
                if json_mode {
                    println!(
                        "{}",
                        serde_json::json!({
                            "type": "chat",
                            "name": name,
                            "peer": m.from,
                            "text": body,
                        })
                    );
                } else {
                    println!("[{name}@{f}] {body}", f = short_peer(&m.from));
                }
            }
            Ok(None) => continue,
            Err(e) => {
                eprintln!("chat subscription error: {e}");
                break;
            }
        }
    });

    // --- pool heartbeats ---------------------------------------------------
    {
        let pools = Arc::clone(&pools);
        std::thread::spawn(move || loop {
            match ctl_sub.next(Duration::from_secs(1)) {
                Ok(Some(m)) => {
                    let Ok(v) =
                        serde_json::from_slice::<serde_json::Value>(&m.data)
                    else {
                        continue;
                    };
                    if v["type"].as_str() != Some("health") {
                        continue;
                    }
                    let ident = v["pool"].as_str().unwrap_or("?").to_string();
                    let chain =
                        v["chain"].as_str().unwrap_or("?").to_string();
                    let is_new = {
                        let mut p = pools.lock().unwrap();
                        p.insert(
                            ident.clone(),
                            PoolSeen {
                                peer: m.from.clone(),
                                chain,
                                last: Instant::now(),
                            },
                        );
                        p.len() == 1
                    };
                    // Announce first sight only; /pools is the steady view.
                    if is_new {
                        eprintln!(
                            "pool mesh: {ident} online (peer {f}) — /pools to list",
                            f = short_peer(&m.from)
                        );
                    }
                }
                Ok(None) => continue,
                Err(e) => {
                    eprintln!("control subscription error: {e}");
                    break;
                }
            }
        });
    }

    // --- helpers shared by interactive + scripted paths ---------------------
    let publish_chat = |text: &str, name: &str| {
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
        if let Err(e) =
            node.pubsub_publish(TOPIC_CHAT, env.to_string().as_bytes())
        {
            eprintln!("publish failed: {e}");
        }
    };

    let cmd_pools_json = || -> serde_json::Value {
        let p = pools.lock().unwrap();
        serde_json::json!({
            "type": "pools",
            "pools": p.iter().map(|(ident, seen)| serde_json::json!({
                "pool": ident,
                "peer": seen.peer,
                "chain": seen.chain,
                "last_beat_s": seen.last.elapsed().as_secs_f64(),
            })).collect::<Vec<_>>(),
        })
    };

    let cmd_peers_json = || -> serde_json::Value {
        serde_json::json!({
            "type": "peers",
            "self": peer,
            "swarm": node.swarm_peers(),
            "chat_mesh": node.pubsub_peers(TOPIC_CHAT).unwrap_or_default(),
        })
    };

    // --- scripted modes: --say / --cmd --------------------------------------
    if let Some(text) = args.say.clone() {
        publish_chat(&text, &display.lock().unwrap());
        eprintln!("published; lingering {}s for mesh graft", args.linger);
        std::thread::sleep(Duration::from_secs(args.linger));
        node.stop();
        return;
    }
    if let Some(cmd) = args.cmd.clone() {
        std::thread::sleep(Duration::from_secs(args.linger.min(3)));
        match cmd.as_str() {
            "pools" => {
                if args.json {
                    println!("{}", cmd_pools_json());
                } else {
                    let v = cmd_pools_json();
                    let ps = v["pools"].as_array().cloned().unwrap_or_default();
                    if ps.is_empty() {
                        println!("no pool heartbeats seen yet");
                    } else {
                        println!(
                            "{:<28} {:<16} {:<10} {:>8}",
                            "pool", "peer", "chain", "last beat"
                        );
                        for p in ps {
                            println!(
                                "{:<28} {:<16} {:<10} {:>7.1}s",
                                p["pool"].as_str().unwrap_or("?"),
                                short_peer(p["peer"].as_str().unwrap_or("?")),
                                p["chain"].as_str().unwrap_or("?"),
                                p["last_beat_s"].as_f64().unwrap_or(0.0)
                            );
                        }
                    }
                }
            }
            "peers" => {
                if args.json {
                    println!("{}", cmd_peers_json());
                } else {
                    let v = cmd_peers_json();
                    println!("self: {}", v["self"]);
                    for p in v["swarm"].as_array().cloned().unwrap_or_default()
                    {
                        println!("  {p}");
                    }
                    println!("chat mesh: {}", v["chat_mesh"]);
                }
            }
            "whoami" => println!("{}@{peer}", display.lock().unwrap()),
            other => {
                eprintln!("unknown --cmd '{other}' (whoami|peers|pools)");
                node.stop();
                std::process::exit(1);
            }
        }
        node.stop();
        return;
    }

    // --- interactive stdin → publish ---------------------------------------
    eprintln!("joined {TOPIC_CHAT}; type a message, /help for commands");
    let stdin = std::io::stdin();
    for line in BufReader::new(stdin.lock()).lines().map_while(Result::ok) {
        let line = line.trim_end().to_string();
        if line.is_empty() {
            continue;
        }
        if let Some(cmd) = line.strip_prefix('/') {
            match cmd {
                "quit" | "exit" => break,
                "whoami" => println!("{}@{peer}", display.lock().unwrap()),
                s if s.starts_with("name ") => {
                    let new = s["name ".len()..].trim().to_string();
                    if !new.is_empty() {
                        *display.lock().unwrap() = new.clone();
                        eprintln!("now chatting as '{new}'");
                    }
                }
                "peers" => {
                    if args.json {
                        println!("{}", cmd_peers_json());
                    } else {
                        println!("swarm peers:");
                        for p in node.swarm_peers() {
                            println!("  {p}");
                        }
                        match node.pubsub_peers(TOPIC_CHAT) {
                            Ok(ps) => {
                                println!(
                                    "chat mesh ({}): {}",
                                    ps.len(),
                                    ps.join(", ")
                                )
                            }
                            Err(e) => eprintln!("chat mesh: {e}"),
                        }
                    }
                }
                "pools" => {
                    if args.json {
                        println!("{}", cmd_pools_json());
                    } else {
                        let v = cmd_pools_json();
                        let ps =
                            v["pools"].as_array().cloned().unwrap_or_default();
                        if ps.is_empty() {
                            println!("no pool heartbeats seen yet");
                        } else {
                            println!(
                                "{:<28} {:<16} {:<10} {:>8}",
                                "pool", "peer", "chain", "last beat"
                            );
                            for p in ps {
                                println!(
                                    "{:<28} {:<16} {:<10} {:>7.1}s",
                                    p["pool"].as_str().unwrap_or("?"),
                                    short_peer(
                                        p["peer"].as_str().unwrap_or("?")
                                    ),
                                    p["chain"].as_str().unwrap_or("?"),
                                    p["last_beat_s"].as_f64().unwrap_or(0.0)
                                );
                            }
                        }
                    }
                }
                "help" | "h" => {
                    println!(
                        "/whoami /peers /pools /name NAME /quit — anything else is chat"
                    );
                }
                other => println!("unknown command /{other} (try /help)"),
            }
            continue;
        }
        publish_chat(&line, &display.lock().unwrap());
    }

    eprintln!("agent-chat: leaving");
    node.stop();
}
