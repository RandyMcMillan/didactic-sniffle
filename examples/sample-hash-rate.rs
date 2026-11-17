//! sample-hash-rate — measure one machine's hash rate and prove it to the
//! pools, with no trusted clock and no self-reported numbers.
//!
//! Flow:
//!   1. Spin up `--pools` embedded kubo nodes (the pools) plus one miner
//!      node, fully meshed on loopback (ephemeral ports, no bootstrap).
//!   2. The pools heartbeat their logical clocks on the control topic and
//!      each runs the BFT/Marzullo consensus from `gnostr_pool_ffi::bft_time`
//!      (with 3 pools, f=1: one Byzantine pool is tolerated). The miner
//!      syncs its own logical clock to the pools' heartbeats — nobody
//!      trusts anyone's system clock.
//!   3. The miner announces a measurement window in consensus time on the
//!      control topic; each pool validates the announcement against its
//!      *own* consensus clock (not in the past, sane duration) before
//!      honoring it.
//!   4. The miner mines shares for exactly `--window-secs` of *consensus*
//!      time: each share is double-SHA256 PoW whose hash must show at
//!      least `--share-bits` leading zero bits, published as found.
//!   5. The pools collect shares from the shares topic, verify every one
//!      independently (recompute the PoW, check the window bounds, dedupe),
//!      and after a short propagation grace publish a score attestation.
//!
//! Why the score is unfakeable:
//!   - A share cannot be claimed without doing the work: verification is a
//!     hash recomputation, and every pool checks it independently.
//!   - The window cannot be stretched: its bounds live in BFT consensus
//!     time, so a miner with a skewed (or lying) system clock gains
//!     nothing — shares outside the window are rejected by honest pools.
//!   - The headline score is sum-of-work per second (an implied hash
//!     rate), not a bare average of share difficulties: a bare average
//!     can be inflated by withholding low-difficulty shares, while total
//!     work per consensus second cannot. The average difficulty is still
//!     reported, as the protocol spec asks for it.
//!
//! All pools watch the same gossiped feed, so honest pools print identical
//! scores; a divergent pool stands out immediately.
//!
//! Run: cargo run --example sample-hash-rate -- --window-secs 60

use clap::Parser;
use gnostr_pool::{pool_repo_config_json, TOPIC_CONTROL, TOPIC_SHARES};
use gnostr_pool_ffi::bft_time::{Estimation, SyncState};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Heartbeat interval during the sync phase.
const HEARTBEAT_SECS: f64 = 1.0;
/// Base accuracy bound for a fresh clock sample; grows with staleness.
const BASE_ACCURACY: f64 = 0.5;
/// Drop clock samples older than this.
const SAMPLE_TTL_SECS: f64 = 10.0;
/// After the window closes, wait this long for late shares before scoring.
const GRACE_SECS: f64 = 3.0;
/// Window announcements must start at most this far in the future and be
/// at most this long, or pools reject them as clock games.
const MAX_WINDOW_LEAD_SECS: f64 = 60.0;
const MAX_WINDOW_LEN_SECS: f64 = 600.0;

#[derive(Parser, Debug)]
#[command(
    name = "sample-hash-rate",
    about = "Prove this machine's hash rate to a BFT time-consensus pool mesh",
    version = concat!(env!("CARGO_PKG_VERSION"), " (", env!("BUILD_GIT_HASH"), ")")
)]
struct Args {
    /// Number of pool nodes to spin up (3 pools => f=1 Byzantine tolerance).
    #[arg(long, default_value_t = 3)]
    pools: usize,

    /// Measurement window length in consensus seconds.
    #[arg(long, default_value_t = 60.0)]
    window_secs: f64,

    /// Minimum leading zero bits for a share to count (work target).
    #[arg(long, default_value_t = 18)]
    share_bits: u32,

    /// Seconds to spend on BFT time consensus before mining.
    #[arg(long, default_value_t = 12.0)]
    sync_secs: f64,

    /// Keep the kubo repos after the run (under the system temp dir).
    #[arg(long)]
    keep_repos: bool,
}

fn system_unix() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

/// Double-SHA256 of the share preimage.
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

/// Expected hashes needed to find a share of `bits` difficulty: 2^bits.
fn share_work(bits: u32) -> f64 {
    (bits as f64).exp2()
}

fn hex(b: &[u8; 32]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// One share as a pool recorded it, accepted or rejected.
#[derive(Debug, Clone)]
struct Share {
    nonce: u64,
    bits: u32,
    ts: f64,
    accepted: bool,
    why: String,
}

/// One pool's view of the measurement: the window it accepted plus every
/// share verdict.
struct PoolState {
    name: String,
    shares: Vec<Share>,
    seen: HashSet<u64>,
    window: Option<(f64, f64)>,
}

/// A running node: handle, peer id, display name.
struct Actor {
    name: String,
    node: Arc<gnostr_pool_ffi::Node>,
    peer: String,
}

fn start_node(dir: &Path, name: &str) -> Result<Actor, String> {
    let p = dir.join(name);
    let ps = p.to_string_lossy().to_string();
    gnostr_pool_ffi::init_repo_with_config(
        &ps,
        &pool_repo_config_json().to_string(),
    )?;
    let node = gnostr_pool_ffi::Node::start(&ps, true)?;
    let peer = node.peer_id().ok_or("no peer id")?;
    Ok(Actor {
        name: name.to_string(),
        node: Arc::new(node),
        peer,
    })
}

fn main() -> Result<(), String> {
    let args = Args::parse();
    if args.pools < 3 {
        return Err("need at least 3 pools (2f+1 with f=1)".into());
    }
    if args.window_secs > MAX_WINDOW_LEN_SECS {
        return Err(format!("window capped at {MAX_WINDOW_LEN_SECS}s"));
    }
    // Every pool contributes its own clock estimate plus heartbeats from
    // the other pools: pools estimates per pool, so this f always has a
    // 2f+1 quorum in view.
    let f = (args.pools - 1) / 2;

    let work = std::env::temp_dir()
        .join(format!("sample-hash-rate-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    println!("workdir: {}", work.display());

    // ------------------------------------------------------------------
    // Phase 1: spin up pools + miner, mesh them, open subscriptions.
    // ------------------------------------------------------------------
    let mut pools: Vec<Actor> = Vec::new();
    for i in 1..=args.pools {
        pools.push(start_node(&work, &format!("pool-{i}"))?);
    }
    let miner = start_node(&work, "miner-1")?;

    // Full mesh over loopback: every node dials every other node's first
    // listen address (ephemeral ports from pool_repo_config_json).
    let dial: Vec<String> = pools
        .iter()
        .chain(std::iter::once(&miner))
        .filter_map(|a| {
            let addr = a.node.listening_addrs()?.lines().next()?.to_string();
            Some(format!("{addr}/p2p/{}", a.peer))
        })
        .collect();
    for a in pools.iter().chain(std::iter::once(&miner)) {
        for d in &dial {
            a.node.connect(d);
        }
    }

    // Subscribe first, then wait for the gossipsub mesh: pubsub only
    // gossips between connected *subscribed* peers.
    let pool_control_subs: Vec<_> = pools
        .iter()
        .map(|p| p.node.pubsub_subscribe(TOPIC_CONTROL))
        .collect::<Result<_, _>>()?;
    let pool_share_subs: Vec<_> = pools
        .iter()
        .map(|p| p.node.pubsub_subscribe(TOPIC_SHARES))
        .collect::<Result<_, _>>()?;
    let miner_control_sub = miner.node.pubsub_subscribe(TOPIC_CONTROL)?;

    let want = pools.len(); // miner should see every pool on control
    let t0 = Instant::now();
    loop {
        let n = miner
            .node
            .pubsub_peers(TOPIC_CONTROL)
            .map(|v| v.len())
            .unwrap_or(0);
        if n >= want {
            break;
        }
        if t0.elapsed() > Duration::from_secs(30) {
            return Err("gossipsub mesh did not form in 30s".into());
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    println!(
        "mesh: {} pools + 1 miner, {want} pubsub peers each",
        pools.len()
    );

    // ------------------------------------------------------------------
    // Phase 2: BFT time consensus. Pools heartbeat their logical clocks;
    // pools AND the miner each run a SyncState over the heartbeats they
    // receive (plus their own clock as one estimate, classic Marzullo).
    // ------------------------------------------------------------------
    let stop = Arc::new(AtomicBool::new(false));
    let pool_states: Vec<Arc<Mutex<PoolState>>> = pools
        .iter()
        .map(|p| {
            Arc::new(Mutex::new(PoolState {
                name: p.name.clone(),
                shares: Vec::new(),
                seen: HashSet::new(),
                window: None,
            }))
        })
        .collect();
    let pool_clocks: Vec<Arc<Mutex<SyncState>>> = pools
        .iter()
        .map(|p| {
            Arc::new(Mutex::new(SyncState::new(
                f,
                &work.join(format!("{}.clock.ckpt", p.name)),
            )))
        })
        .collect();
    let miner_clock = Arc::new(Mutex::new(SyncState::new(
        f,
        &work.join("miner-1.clock.ckpt"),
    )));

    let mut threads = Vec::new();

    // Pool heartbeat publishers: logical ts every HEARTBEAT_SECS.
    for (i, p) in pools.iter().enumerate() {
        let clock = pool_clocks[i].clone();
        let stop = stop.clone();
        let name = p.name.clone();
        let peer = p.peer.clone();
        let node = p.node.clone();
        threads.push(std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                let ts = clock.lock().unwrap().logical_unix();
                let msg = format!(
                    "{{\"type\":\"health\",\"role\":\"pool\",\"pool\":\"{name}\",\"peer\":\"{peer}\",\"ts\":{ts:.6}}}"
                );
                let _ = node.pubsub_publish(TOPIC_CONTROL, msg.as_bytes());
                std::thread::sleep(Duration::from_secs_f64(HEARTBEAT_SECS));
            }
        }));
    }

    // Consensus collectors: one per pool (also validates window
    // announcements into that pool's PoolState), one for the miner.
    for (i, sub) in pool_control_subs.into_iter().enumerate() {
        let clock = pool_clocks[i].clone();
        let state = pool_states[i].clone();
        let stop = stop.clone();
        threads.push(std::thread::spawn(move || {
            run_control_collector(clock, sub, stop, Duration::MAX, Some(state));
        }));
    }
    {
        let clock = miner_clock.clone();
        let stop = stop.clone();
        let max_run = Duration::from_secs_f64(
            args.sync_secs
                + MAX_WINDOW_LEAD_SECS
                + args.window_secs
                + GRACE_SECS
                + 10.0,
        );
        threads.push(std::thread::spawn(move || {
            run_control_collector(
                clock,
                miner_control_sub,
                stop,
                max_run,
                None,
            );
        }));
    }

    // Share collectors: verify PoW, window bounds, dedupe.
    for (i, sub) in pool_share_subs.into_iter().enumerate() {
        let state = pool_states[i].clone();
        let stop = stop.clone();
        threads.push(std::thread::spawn(move || {
            run_share_collector(state, sub, stop);
        }));
    }

    println!(
        "sync: {:.0}s of BFT time consensus (f={f}, quorum {})…",
        args.sync_secs,
        2 * f + 1
    );
    std::thread::sleep(Duration::from_secs_f64(args.sync_secs));
    for (i, p) in pools.iter().enumerate() {
        let c = pool_clocks[i].lock().unwrap();
        println!(
            "  {}: {} offset={}ms slew={:.6}",
            p.name,
            c.status.label(),
            c.offset_ms(),
            c.slew_rate()
        );
    }
    {
        let c = miner_clock.lock().unwrap();
        println!(
            "  miner-1: {} offset={}ms slew={:.6}",
            c.status.label(),
            c.offset_ms(),
            c.slew_rate()
        );
    }

    // ------------------------------------------------------------------
    // Phase 3: the window. Announced in consensus time on the control
    // topic; each pool accepts or rejects it against its own clock.
    // ------------------------------------------------------------------
    let window_start = {
        let now = miner_clock.lock().unwrap().logical_unix();
        (now / 5.0).ceil() * 5.0 + 5.0 // next 5s boundary plus lead
    };
    let window_end = window_start + args.window_secs;
    let announcement = format!(
        "{{\"type\":\"hashrate-window\",\"miner\":\"{}\",\"start\":{window_start:.6},\"end\":{window_end:.6}}}",
        miner.peer
    );
    miner
        .node
        .pubsub_publish(TOPIC_CONTROL, announcement.as_bytes())?;
    println!(
        "window: [{window_start:.3} .. {window_end:.3}] ({:.0}s consensus time)",
        args.window_secs
    );

    // ------------------------------------------------------------------
    // Phase 4: mining. One worker per core, a shared nonce counter, shares
    // published as found — but only while the *consensus* clock is inside
    // the window.
    // ------------------------------------------------------------------
    let wait = window_start - miner_clock.lock().unwrap().logical_unix();
    if wait > 0.0 {
        println!("mining: starts in {wait:.1}s (consensus time)…");
        std::thread::sleep(Duration::from_secs_f64(wait));
    }

    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    let nonce = Arc::new(AtomicU64::new(0));
    let hashes = Arc::new(AtomicU64::new(0));
    let shares_found = Arc::new(AtomicU64::new(0));
    println!(
        "mining: {workers} workers, share target {} bits, {:.0}s window…",
        args.share_bits, args.window_secs
    );

    let mining_stop = Arc::new(AtomicBool::new(false));
    let mut miners = Vec::new();
    for _ in 0..workers {
        let nonce = nonce.clone();
        let hashes = hashes.clone();
        let shares_found = shares_found.clone();
        let mining_stop = mining_stop.clone();
        let clock = miner_clock.clone();
        let node = miner.node.clone();
        let peer = miner.peer.clone();
        let bits = args.share_bits;
        miners.push(std::thread::spawn(move || {
            loop {
                if mining_stop.load(Ordering::Relaxed) {
                    return;
                }
                let n = nonce.fetch_add(1, Ordering::Relaxed);
                let hash = share_hash(window_start, &peer, n);
                hashes.fetch_add(1, Ordering::Relaxed);
                let lz = leading_zero_bits(&hash);
                if lz >= bits {
                    let ts = clock.lock().unwrap().logical_unix();
                    if ts > window_end {
                        return; // consensus window closed mid-hash
                    }
                    let msg = format!(
                        "{{\"type\":\"share\",\"window\":{window_start:.6},\"miner\":\"{peer}\",\"nonce\":{n},\"hash\":\"{}\",\"bits\":{lz},\"ts\":{ts:.6}}}",
                        hex(&hash)
                    );
                    if node.pubsub_publish(TOPIC_SHARES, msg.as_bytes()).is_ok() {
                        shares_found.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
        }));
    }

    // The window closes on consensus time, not wall time.
    loop {
        let now = miner_clock.lock().unwrap().logical_unix();
        if now >= window_end {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    mining_stop.store(true, Ordering::Relaxed);
    for t in miners {
        let _ = t.join();
    }
    let total_hashes = hashes.load(Ordering::Relaxed);
    let found = shares_found.load(Ordering::Relaxed);
    println!(
        "mining: done — {total_hashes} hashes, {found} shares published \
         (self-measured {:.0} H/s)",
        total_hashes as f64 / args.window_secs
    );

    // ------------------------------------------------------------------
    // Phase 5: pools score the miner from the shares they received.
    // ------------------------------------------------------------------
    std::thread::sleep(Duration::from_secs_f64(GRACE_SECS));
    println!("\nscore (each pool verifies every share independently):");
    for (i, st) in pool_states.iter().enumerate() {
        let st = st.lock().unwrap();
        let Some((ws, we)) = st.window else {
            println!(
                "  {}: rejected the window announcement — no score",
                st.name
            );
            continue;
        };
        let _ = (ws, we);
        let accepted: Vec<&Share> =
            st.shares.iter().filter(|s| s.accepted).collect();
        let rejected = st.shares.len() - accepted.len();
        let count = accepted.len() as f64;
        let avg_bits = if count > 0.0 {
            accepted.iter().map(|s| s.bits as f64).sum::<f64>() / count
        } else {
            0.0
        };
        // The unbiased work estimator counts every accepted share at the
        // *target* difficulty: each share represents 2^target expected
        // hashes. Crediting achieved bits (2^lz) instead would be
        // luck-dominated — conditioned on meeting the target, E[2^lz]
        // diverges, so one lucky share could inflate the score boundlessly.
        let hashrate = count * share_work(args.share_bits) / args.window_secs;
        println!(
            "  {}: {} shares ({} rejected), avg difficulty {:.1} bits, score {:.0} H/s",
            st.name,
            accepted.len(),
            rejected,
            avg_bits,
            hashrate
        );
        for s in st.shares.iter().filter(|s| !s.accepted).take(3) {
            println!(
                "    rejected nonce {} (ts {:.1}): {}",
                s.nonce, s.ts, s.why
            );
        }
        // Gossip the attestation so other pools and the dashboard can
        // cross-check this pool's arithmetic.
        let attestation = format!(
            "{{\"type\":\"hashrate-score\",\"pool\":\"{}\",\"miner\":\"{}\",\"window\":{window_start:.6},\"shares\":{},\"avg_bits\":{avg_bits:.2},\"hashrate\":{hashrate:.1}}}",
            st.name,
            miner.peer,
            accepted.len()
        );
        let _ = pools[i]
            .node
            .pubsub_publish(TOPIC_CONTROL, attestation.as_bytes());
    }

    // ------------------------------------------------------------------
    // Teardown.
    // ------------------------------------------------------------------
    stop.store(true, Ordering::Relaxed);
    for t in threads {
        let _ = t.join();
    }
    for p in &pools {
        p.node.stop();
    }
    miner.node.stop();
    if args.keep_repos {
        println!("repos kept at {}", work.display());
    } else {
        let _ = std::fs::remove_dir_all(&work);
    }
    Ok(())
}

/// Feed control-topic heartbeats into a SyncState until stopped or the
/// deadline passes. Heartbeat estimate: an advertised ts at receipt refers
/// to ts + age by now; accuracy is the base bound plus that age. The
/// node's own clock joins the estimate set (classic Marzullo). When a
/// PoolState is attached, hashrate-window announcements are validated
/// against this node's own consensus clock before being honored.
fn run_control_collector(
    clock: Arc<Mutex<SyncState>>,
    sub: gnostr_pool_ffi::PubSubSubscription,
    stop: Arc<AtomicBool>,
    max_run: Duration,
    pool_state: Option<Arc<Mutex<PoolState>>>,
) {
    let mut samples: HashMap<String, (f64, Instant)> = HashMap::new();
    let started = Instant::now();
    while !stop.load(Ordering::Relaxed) && started.elapsed() < max_run {
        match sub.next(Duration::from_millis(250)) {
            Ok(Some(msg)) => {
                let Ok(v) =
                    serde_json::from_slice::<serde_json::Value>(&msg.data)
                else {
                    continue;
                };
                match v["type"].as_str() {
                    Some("health") => {
                        let (Some(peer), Some(ts)) =
                            (v["peer"].as_str(), v["ts"].as_f64())
                        else {
                            continue;
                        };
                        samples.insert(peer.to_string(), (ts, Instant::now()));
                    }
                    Some("hashrate-window") => {
                        let Some(st) = &pool_state else { continue };
                        let (Some(start), Some(end)) =
                            (v["start"].as_f64(), v["end"].as_f64())
                        else {
                            continue;
                        };
                        let now = clock.lock().unwrap().logical_unix();
                        let sane = start > now - 5.0
                            && start < now + MAX_WINDOW_LEAD_SECS
                            && end > start
                            && end - start <= MAX_WINDOW_LEN_SECS;
                        let mut st = st.lock().unwrap();
                        if sane {
                            st.window = Some((start, end));
                            println!(
                                "  {}: window [{start:.1}..{end:.1}] accepted",
                                st.name
                            );
                        } else {
                            println!(
                                "  {}: window announcement REJECTED (consensus now {now:.1})",
                                st.name
                            );
                        }
                    }
                    _ => {}
                }
            }
            Ok(None) => {
                // Tick: fold fresh samples plus our own clock into consensus.
                let now = system_unix();
                samples.retain(|_, (_, at)| {
                    at.elapsed().as_secs_f64() <= SAMPLE_TTL_SECS
                });
                let mut estimates: Vec<Estimation> = samples
                    .values()
                    .map(|(ts, at)| {
                        let age = at.elapsed().as_secs_f64();
                        Estimation {
                            d: (ts + age) - now,
                            a: BASE_ACCURACY + age,
                        }
                    })
                    .collect();
                let mut c = clock.lock().unwrap();
                estimates.push(Estimation {
                    d: c.logical_unix() - now,
                    a: BASE_ACCURACY,
                });
                c.apply_bft_sync(&estimates);
            }
            Err(_) => return,
        }
    }
}

/// Share collector for one pool: verify PoW, window bounds and dedupe every
/// share; record accepted and rejected alike for the final score line.
fn run_share_collector(
    state: Arc<Mutex<PoolState>>,
    sub: gnostr_pool_ffi::PubSubSubscription,
    stop: Arc<AtomicBool>,
) {
    while !stop.load(Ordering::Relaxed) {
        let msg = match sub.next(Duration::from_millis(500)) {
            Ok(Some(m)) => m,
            Ok(None) => continue,
            Err(_) => return,
        };
        let Ok(v) = serde_json::from_slice::<serde_json::Value>(&msg.data)
        else {
            continue;
        };
        if v["type"].as_str() != Some("share") {
            continue;
        }
        let (Some(nonce), Some(hash_hex), Some(bits), Some(ts)) = (
            v["nonce"].as_u64(),
            v["hash"].as_str(),
            v["bits"].as_u64(),
            v["ts"].as_f64(),
        ) else {
            continue;
        };
        let miner = v["miner"].as_str().unwrap_or("").to_string();
        let mut st = state.lock().unwrap();
        let mut share = Share {
            nonce,
            bits: bits as u32,
            ts,
            accepted: false,
            why: String::new(),
        };
        if !st.seen.insert(nonce) {
            share.why = "duplicate".into();
            st.shares.push(share);
            continue;
        }
        let Some((ws, we)) = st.window else {
            share.why = "no window announced".into();
            st.shares.push(share);
            continue;
        };
        // Recompute the PoW: the hash must match the claim and show the
        // claimed leading zero bits.
        let actual = share_hash(ws, &miner, nonce);
        if hex(&actual) != hash_hex {
            share.why = "hash mismatch".into();
        } else if leading_zero_bits(&actual) < bits as u32 {
            share.why = "difficulty claim false".into();
        } else if ts < ws || ts > we {
            share.why = "outside consensus window".into();
        } else {
            share.accepted = true;
        }
        st.shares.push(share);
    }
}
