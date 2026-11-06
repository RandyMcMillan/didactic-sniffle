//! gnostr_hashrate — pool-verified hash-rate measurement sidecar for one
//! gnostr-pool mesh node.
//!
//! Implements the protocol proven in examples/sample-hash-rate.rs (see
//! docs/DECENTRALIZED_MINING_STRATEGY.md) against the live mesh. Miner nodes
//! run `--role prover`: they announce a measurement window in BFT consensus
//! time (read from the time-sync sidecar's clock file), grind double-SHA256
//! shares for exactly that window, and publish each share as found. Pool
//! nodes run `--role verifier`: they validate each window against their own
//! consensus clock, recompute every share's PoW independently, and gossip a
//! `hashrate-score` attestation on the control topic — the dashboard already
//! renders those as pool-verified H/s.
//!
//! Trust model: no miner-reported number is ever used. A share counts only
//! if (a) its hash recomputes to the claim, (b) it meets the protocol target
//! bits (not the claimed bits — the PoC compared against the claim, which a
//! miner could under-state to farm weak shares), and (c) it ARRIVES within
//! the window plus grace on the verifier's own consensus clock (the PoC
//! trusted the miner's embedded timestamp, which a miner could backdate).

use clap::{Parser, ValueEnum};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

/// Control topic, generated from the pool-bridge crate's Cargo metadata
/// (build.rs) so it can never drift from the compiled pool identity.
const CONTROL_TOPIC: &str = env!("GNOSTR_POOL_TOPIC_CONTROL");
/// Measurement shares travel on their own topic so the share-DAG collector
/// (which parses `type:"share"` announcements on the shares topic) is not
/// spammed with messages it would only log-and-skip.
const HASHRATE_TOPIC: &str = env!("GNOSTR_POOL_TOPIC_HASHRATE");

#[derive(Parser, Debug)]
#[command(
    name = "gnostr_hashrate",
    about = "Pool-verified hash-rate measurement over the gnostr-pool mesh"
)]
struct Args {
    /// prover (miner): announce windows and grind shares; verifier (pool):
    /// verify shares and attest scores.
    #[arg(long, value_enum)]
    role: Role,

    /// kubo API port of the node to publish/subscribe through.
    #[arg(long)]
    api: u16,

    /// Node name (attestations and log lines).
    #[arg(long)]
    name: String,

    /// Peer ID of this node (the prover's identity in shares/windows).
    #[arg(long, default_value = "")]
    peer: String,

    /// The time-sync sidecar's clock file (`<name>.clock`): this node's BFT
    /// consensus clock, which windows and arrivals are measured against.
    #[arg(long)]
    clock_file: PathBuf,

    /// Protocol share target: a share must show at least this many leading
    /// zero bits (double-SHA256) to count. Must match on prover and pools.
    #[arg(long, default_value_t = 18)]
    share_bits: u32,

    /// Measurement window length in consensus seconds.
    #[arg(long, default_value_t = 30.0)]
    window_secs: f64,

    /// How far ahead of "now" a window opens when announced.
    #[arg(long, default_value_t = 5.0)]
    lead_secs: f64,

    /// After a window closes, wait this long for in-flight shares before
    /// scoring it.
    #[arg(long, default_value_t = 3.0)]
    grace_secs: f64,

    /// Prover grinding workers (0 = one per CPU core).
    #[arg(long, default_value_t = 0)]
    workers: usize,

    /// Reject windows starting further in the future than this.
    #[arg(long, default_value_t = 60.0)]
    max_window_lead: f64,

    /// Reject windows longer than this.
    #[arg(long, default_value_t = 600.0)]
    max_window_len: f64,
}

#[derive(Clone, Copy, PartialEq, ValueEnum, Debug)]
enum Role {
    Prover,
    Verifier,
}

/// base64url-encode without padding + multibase "u" prefix (kubo pubsub
/// topic form).
fn encode_topic(t: &str) -> String {
    const TBL: &[u8] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::from("u");
    for chunk in t.as_bytes().chunks(3) {
        let n = chunk.iter().fold(0u32, |acc, &c| (acc << 8) | c as u32)
            << (8 * (3 - chunk.len()));
        let chars = match chunk.len() {
            3 => 4,
            2 => 3,
            _ => 2,
        };
        for i in 0..chars {
            out.push(TBL[((n >> (18 - 6 * i)) & 63) as usize] as char);
        }
    }
    out
}

/// Decode a multibase base64url ("u"-prefixed, unpadded) string.
fn decode_base64url(s: &str) -> Option<Vec<u8>> {
    let s = s.strip_prefix('u').unwrap_or(s);
    let val = |c: u8| -> Option<u32> {
        match c {
            b'A'..=b'Z' => Some((c - b'A') as u32),
            b'a'..=b'z' => Some((c - b'a' + 26) as u32),
            b'0'..=b'9' => Some((c - b'0' + 52) as u32),
            b'-' => Some(62),
            b'_' => Some(63),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let mut acc = 0u32;
    let mut bits = 0u32;
    for &c in s.as_bytes() {
        acc = (acc << 6) | val(c)?;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

/// Spawn a streaming HTTP pubsub subscription on `topic` and feed decoded
/// payload lines into the returned channel.
fn spawn_subscription(
    api: u16,
    topic: &str,
) -> (Child, mpsc::Receiver<String>) {
    let mut child = Command::new("curl")
        .args([
            "--disable",
            "-sfN",
            "-X",
            "POST",
            &format!(
                "http://127.0.0.1:{api}/api/v0/pubsub/sub?arg={}",
                encode_topic(topic)
            ),
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("failed to start pubsub subscription");
    let stdout = child.stdout.take().expect("subscription stdout");
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        // kubo streams one JSON envelope per line; the message payload is the
        // base64url "data" field.
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            let Ok(env) = serde_json::from_str::<serde_json::Value>(&line)
            else {
                continue;
            };
            let Some(data) = env["data"].as_str() else {
                continue;
            };
            let Some(bytes) = decode_base64url(data) else {
                continue;
            };
            if let Ok(text) = String::from_utf8(bytes) {
                if tx.send(text).is_err() {
                    return;
                }
            }
        }
    });
    (child, rx)
}

/// Publish a payload on `topic` (curl -F file=@-).
fn publish(api: u16, topic: &str, payload: &str) {
    if let Ok(mut c) = Command::new("curl")
        .args([
            "--disable",
            "-sf",
            "-X",
            "POST",
            "-F",
            "file=@-",
            &format!(
                "http://127.0.0.1:{api}/api/v0/pubsub/pub?arg={}",
                encode_topic(topic)
            ),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        if let Some(mut stdin) = c.stdin.take() {
            let _ = stdin.write_all(payload.as_bytes());
        }
        let _ = c.wait();
    }
}

/// Double-SHA256 of the share preimage. The window start is bound into the
/// preimage, so shares for a window cannot be pre-mined before that window
/// is announced.
fn share_hash(window_start: f64, miner: &str, nonce: u64) -> [u8; 32] {
    let preimage = format!("{window_start}|{miner}|{nonce}");
    let first = Sha256::digest(preimage.as_bytes());
    let second = Sha256::digest(first);
    let mut out = [0u8; 32];
    out.copy_from_slice(&second);
    out
}

/// Leading zero bits of a 32-byte hash: the share's difficulty.
fn leading_zero_bits(hash: &[u8; 32]) -> u32 {
    let mut n = 0;
    for b in hash {
        if *b == 0 {
            n += 8;
        } else {
            n += b.leading_zeros();
            break;
        }
    }
    n
}

fn hex(b: &[u8; 32]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn system_unix() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

/// The time-sync sidecar's BFT clock, extrapolated between file reads with
/// the monotonic wall clock so grinding loops see a smooth consensus time
/// (the file itself refreshes once per sync round).
struct ConsensusClock {
    file: PathBuf,
    logical_at_read: f64,
    read_at: Instant,
}

impl ConsensusClock {
    fn new(file: PathBuf) -> Self {
        Self {
            file,
            logical_at_read: 0.0,
            read_at: Instant::now(),
        }
    }

    /// Current consensus (logical) time. Re-reads the clock file on every
    /// call; it is ~150 bytes and callers poll at most every few ms.
    fn now(&mut self) -> f64 {
        if let Ok(text) = std::fs::read_to_string(&self.file) {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
                if let Some(ts) = v["logical_ts"].as_f64() {
                    self.logical_at_read = ts;
                    self.read_at = Instant::now();
                }
            }
        }
        self.logical_at_read + self.read_at.elapsed().as_secs_f64()
    }
}

/// Re-establish a subscription whose curl process exited (mirrors the
/// time-sync sidecar's restart logic).
fn resubscribe(
    api: u16,
    topic: &str,
    sub: &mut Child,
    rx: &mut mpsc::Receiver<String>,
    name: &str,
) {
    let _ = sub.kill();
    let (new_sub, new_rx) = spawn_subscription(api, topic);
    *sub = new_sub;
    *rx = new_rx;
    eprintln!("{name}: pubsub subscription on {topic} restarted");
}

fn main() {
    let args = Args::parse();
    match args.role {
        Role::Prover => run_prover(&args),
        Role::Verifier => run_verifier(&args),
    }
}

/// Miner role: announce BFT-timed windows on the control topic, grind
/// double-SHA256 shares inside each window, publish them for the pools to
/// verify. Rounds repeat for the life of the node.
fn run_prover(args: &Args) {
    println!(
        "{}: hash-rate prover on {CONTROL_TOPIC}/{HASHRATE_TOPIC} \
         (target {} bits, {:.0}s windows)",
        args.name, args.share_bits, args.window_secs
    );
    // The consensus clock comes from the time-sync sidecar; wait for it.
    let t0 = Instant::now();
    while !args.clock_file.exists() {
        if t0.elapsed() > Duration::from_secs(120) {
            eprintln!(
                "{}: clock file never appeared — is gnostr-time-sync running?",
                args.name
            );
            return;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    let workers = if args.workers == 0 {
        std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1)
    } else {
        args.workers
    };

    // One publisher thread: grinding workers forward share payloads over a
    // channel so curls never race each other.
    let (tx, rx) = mpsc::channel::<String>();
    {
        let api = args.api;
        std::thread::spawn(move || {
            for payload in rx {
                publish(api, HASHRATE_TOPIC, &payload);
            }
        });
    }
    // Keep this node joined to the hashrate topic for the whole run. A
    // publish-only node is never grafted into the topic's gossipsub mesh,
    // so its shares would reach no subscriber; an open (drained) sub keeps
    // the mesh membership alive, and the loop respawns it if it drops.
    {
        let api = args.api;
        let name = args.name.clone();
        std::thread::spawn(move || loop {
            let (mut sub, rx) = spawn_subscription(api, HASHRATE_TOPIC);
            for _ in rx.iter() {} // drain until the stream dies
            let _ = sub.kill();
            eprintln!("{name}: hashrate topic keep-alive restarted");
            std::thread::sleep(Duration::from_secs(2));
        });
    }

    let mut round = 0u64;
    loop {
        round += 1;
        let mut clock = ConsensusClock::new(args.clock_file.clone());
        let now = clock.now();
        let window_start = (now / 5.0).ceil() * 5.0 + args.lead_secs;
        let window_end = window_start + args.window_secs;
        let announcement = format!(
            "{{\"type\":\"hashrate-window\",\"miner\":\"{}\",\
             \"miner_name\":\"{}\",\"start\":{window_start:.6},\
             \"end\":{window_end:.6}}}",
            args.peer, args.name
        );
        publish(args.api, CONTROL_TOPIC, &announcement);
        println!(
            "{}: round {round}: window [{window_start:.3}..{window_end:.3}] \
             announced",
            args.name
        );

        // Sleep until the window opens (consensus time, not wall time).
        while clock.now() < window_start {
            std::thread::sleep(Duration::from_millis(100));
        }

        let stop = Arc::new(AtomicBool::new(false));
        let next_nonce = Arc::new(AtomicU64::new(0));
        let hashes = Arc::new(AtomicU64::new(0));
        let found = Arc::new(AtomicU64::new(0));
        let mut handles = Vec::new();
        for _ in 0..workers {
            let stop = stop.clone();
            let nonces = next_nonce.clone();
            let hashes = hashes.clone();
            let found = found.clone();
            let tx = tx.clone();
            let peer = args.peer.clone();
            let bits = args.share_bits;
            let clock_file = args.clock_file.clone();
            handles.push(std::thread::spawn(move || {
                // Each worker extrapolates its own view of consensus time.
                let mut clock = ConsensusClock::new(clock_file);
                loop {
                    if stop.load(Ordering::Relaxed) {
                        return;
                    }
                    let n = nonces.fetch_add(1, Ordering::Relaxed);
                    let hash = share_hash(window_start, &peer, n);
                    hashes.fetch_add(1, Ordering::Relaxed);
                    let lz = leading_zero_bits(&hash);
                    if lz >= bits {
                        let ts = clock.now();
                        if ts > window_end {
                            return; // window closed mid-hash
                        }
                        let payload = format!(
                            "{{\"type\":\"hashrate-share\",\
                             \"window\":{window_start:.6},\"miner\":\"{peer}\",\
                             \"nonce\":{n},\"hash\":\"{}\",\"bits\":{lz},\
                             \"ts\":{ts:.6}}}",
                            hex(&hash)
                        );
                        if tx.send(payload).is_err() {
                            return;
                        }
                        found.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }));
        }

        // The window closes on consensus time, not wall time.
        while clock.now() < window_end {
            std::thread::sleep(Duration::from_millis(50));
        }
        stop.store(true, Ordering::Relaxed);
        for h in handles {
            let _ = h.join();
        }
        let total = hashes.load(Ordering::Relaxed);
        println!(
            "{}: round {round}: {} hashes, {} shares published \
             (self-measured {:.0} H/s)",
            args.name,
            total,
            found.load(Ordering::Relaxed),
            total as f64 / args.window_secs
        );
    }
}

/// One miner's measurement window as this pool recorded it.
struct WindowState {
    start: f64,
    end: f64,
    miner_name: String,
    seen: HashSet<u64>,
    accepted: u64,
    rejected: u64,
    bits_sum: u64,
    attested: bool,
}

/// Window map key: (miner peer, window start in millis). Keying by start
/// keeps a miner's next window from clobbering its previous one while the
/// previous is still inside the attestation grace.
fn win_key(start: f64) -> u64 {
    (start * 1000.0).round() as u64
}

/// Pool role: collect window announcements (control topic) and shares
/// (hashrate topic), verify every share independently — recompute the PoW,
/// require the protocol target bits, bound arrivals by the verifier's own
/// consensus clock, dedupe — and attest one `hashrate-score` per miner
/// window on the control topic after the window plus grace closes.
fn run_verifier(args: &Args) {
    println!(
        "{}: hash-rate verifier on {HASHRATE_TOPIC} (target {} bits)",
        args.name, args.share_bits
    );
    let mut clock = ConsensusClock::new(args.clock_file.clone());
    let (mut ctl_sub, mut ctl_rx) = spawn_subscription(args.api, CONTROL_TOPIC);
    let (mut hr_sub, mut hr_rx) = spawn_subscription(args.api, HASHRATE_TOPIC);
    let mut windows: HashMap<(String, u64), WindowState> = HashMap::new();
    // Latest attested score per miner name; rewritten to the `<name>.scores`
    // sidecar file so the coordinator can aggregate the pools' verified
    // rates into the reward split.
    let mut latest: HashMap<String, serde_json::Value> = HashMap::new();
    let scores_path = args
        .clock_file
        .with_file_name(format!("{}.scores", args.name));

    loop {
        // Drain control: window announcements (heartbeats are skipped).
        loop {
            match ctl_rx.try_recv() {
                Ok(line) => {
                    let Ok(v) =
                        serde_json::from_str::<serde_json::Value>(&line)
                    else {
                        continue;
                    };
                    if v["type"].as_str() != Some("hashrate-window") {
                        continue;
                    }
                    let (Some(miner), Some(start), Some(end)) = (
                        v["miner"].as_str(),
                        v["start"].as_f64(),
                        v["end"].as_f64(),
                    ) else {
                        continue;
                    };
                    let now = clock.now();
                    let sane = start > now - 5.0
                        && start < now + args.max_window_lead
                        && end > start
                        && end - start <= args.max_window_len;
                    if sane {
                        let miner_name =
                            v["miner_name"].as_str().unwrap_or(miner).to_string();
                        windows.insert(
                            (miner.to_string(), win_key(start)),
                            WindowState {
                                start,
                                end,
                                miner_name,
                                seen: HashSet::new(),
                                accepted: 0,
                                rejected: 0,
                                bits_sum: 0,
                                attested: false,
                            },
                        );
                        println!(
                            "{}: window from {miner} [{start:.1}..{end:.1}] \
                             accepted",
                            args.name
                        );
                    } else {
                        println!(
                            "{}: window from {miner} REJECTED (consensus now \
                             {now:.1})",
                            args.name
                        );
                    }
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    resubscribe(
                        args.api,
                        CONTROL_TOPIC,
                        &mut ctl_sub,
                        &mut ctl_rx,
                        &args.name,
                    );
                    break;
                }
            }
        }

        // Drain measurement shares.
        loop {
            match hr_rx.try_recv() {
                Ok(line) => {
                    let Ok(v) =
                        serde_json::from_str::<serde_json::Value>(&line)
                    else {
                        continue;
                    };
                    if v["type"].as_str() != Some("hashrate-share") {
                        continue;
                    }
                    let (Some(miner), Some(win), Some(nonce), Some(hash_hex)) =
                        (
                            v["miner"].as_str(),
                            v["window"].as_f64(),
                            v["nonce"].as_u64(),
                            v["hash"].as_str(),
                        )
                    else {
                        continue;
                    };
                    let Some(ws) =
                        windows.get_mut(&(miner.to_string(), win_key(win)))
                    else {
                        continue; // no accepted window from this miner
                    };
                    if (win - ws.start).abs() > f64::EPSILON {
                        continue; // stale-window share
                    }
                    // Arrival bound on OUR clock: a share that reaches us
                    // after the window plus grace was not mined inside the
                    // window, no matter what timestamp the miner attached.
                    let receipt = clock.now();
                    if !(ws.start..=ws.end + args.grace_secs).contains(&receipt)
                    {
                        ws.rejected += 1;
                        continue;
                    }
                    if !ws.seen.insert(nonce) {
                        ws.rejected += 1; // duplicate
                        continue;
                    }
                    // Recompute the PoW: the hash must match the claim and
                    // meet the PROTOCOL target, not the claimed bits.
                    let actual = share_hash(ws.start, miner, nonce);
                    if hex(&actual) != hash_hex
                        || leading_zero_bits(&actual) < args.share_bits
                    {
                        ws.rejected += 1;
                        continue;
                    }
                    ws.accepted += 1;
                    ws.bits_sum += leading_zero_bits(&actual) as u64;
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    resubscribe(
                        args.api,
                        HASHRATE_TOPIC,
                        &mut hr_sub,
                        &mut hr_rx,
                        &args.name,
                    );
                    break;
                }
            }
        }

        // Attest windows that closed grace seconds ago.
        let now = clock.now();
        for ((miner, _), ws) in windows.iter_mut() {
            if ws.attested || now <= ws.end + args.grace_secs {
                continue;
            }
            ws.attested = true;
            let secs = ws.end - ws.start;
            // Sum-of-work per consensus second: each accepted share
            // represents 2^target expected hashes. Crediting achieved bits
            // would be luck-dominated; crediting claimed bits would be
            // farmable with weak shares.
            let score =
                ws.accepted as f64 * (args.share_bits as f64).exp2() / secs;
            let avg = if ws.accepted > 0 {
                ws.bits_sum as f64 / ws.accepted as f64
            } else {
                0.0
            };
            let attestation = format!(
                "{{\"type\":\"hashrate-score\",\"pool\":\"{}\",\
                 \"miner\":\"{miner}\",\"miner_name\":\"{}\",\
                 \"window\":{:.6},\"shares\":{},\
                 \"avg_bits\":{avg:.2},\"hashrate\":{score:.1}}}",
                args.name, ws.miner_name, ws.start, ws.accepted
            );
            publish(args.api, CONTROL_TOPIC, &attestation);
            println!(
                "{}: score for {miner}: {} shares ({} rejected), avg \
                 {avg:.1} bits, {score:.0} H/s",
                args.name, ws.accepted, ws.rejected, avg = avg, score = score
            );
            latest.insert(
                ws.miner_name.clone(),
                serde_json::json!({
                    "hashrate": score,
                    "window": ws.start,
                    "shares": ws.accepted,
                    "ts": system_unix(),
                }),
            );
        }
        // Publish the latest scores for the coordinator's reward split.
        if !latest.is_empty() {
            latest.retain(|_, e| system_unix() - e["ts"].as_f64().unwrap_or(0.0) < 600.0);
            if let Ok(text) = serde_json::to_string(&latest) {
                let _ = std::fs::write(&scores_path, text);
            }
        }
        // Prune attested windows long past.
        windows.retain(|_, ws| !(ws.attested && now > ws.end + 600.0));

        std::thread::sleep(Duration::from_millis(100));
    }
}
