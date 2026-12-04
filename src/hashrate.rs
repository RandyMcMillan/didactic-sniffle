//! Pool-verified hash-rate measurement over the gnostr-pool mesh (see
//! docs/DECENTRALIZED_MINING_STRATEGY.md).
//!
//! Extracted from the `gnostr-hashrate` binary. The node name is the role:
//! `miner-N` announces a measurement window in BFT consensus time, grinds
//! double-SHA256 shares for that window, and publishes each share as found;
//! `pool-N` validates each window against its own consensus clock,
//! recomputes every share's PoW independently, and gossips a
//! `hashrate-score` attestation on the control topic — the dashboard renders
//! those as pool-verified H/s.
//!
//! Trust model: no miner-reported number is ever used. A share counts only
//! if (a) its hash recomputes to the claim, (b) it meets the protocol target
//! bits (not the claimed bits — crediting claimed bits would be farmable
//! with weak shares), and (c) it ARRIVES within the window plus grace on the
//! verifier's own consensus clock.

use crate::pubsub::{publish, spawn_subscription};
use crate::time_sync::system_unix;

/// The claimant's own chain height for the weeble anchor (demo RPC on
/// the fixed local port; the sidecar always runs beside a chain node —
/// the cluster's, or connect-mode's own). 0 when unreachable — the
/// documented weeble/wobble sentinel.
fn chain_height() -> u64 {
    crate::util::run(
        "curl",
        &[
            "-s",
            "-m",
            "2",
            "-u",
            "pleb:pleb",
            "-X",
            "POST",
            "http://127.0.0.1:18443",
            "-H",
            "content-type: application/json",
            "-d",
            "{\"method\":\"getblockcount\",\"params\":[]}",
        ],
    )
    .and_then(|body| {
        serde_json::from_str::<serde_json::Value>(&body)
            .ok()?
            .get("result")?
            .as_u64()
    })
    .unwrap_or(0)
}
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::process::Child;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

// Generated from the pool-bridge crate's Cargo metadata (build.rs) so they
// can never drift from the compiled pool identity.
/// Build-time default topics; the orchestrator passes its derived mesh
/// topics via `--control-topic` / `--hashrate-topic`.
pub const DEFAULT_CONTROL_TOPIC: &str = env!("GNOSTR_POOL_TOPIC_CONTROL");
/// Measurement shares travel on their own topic so the share-DAG collector
/// (which parses `type:"share"` announcements on the shares topic) is not
/// spammed with messages it would only log-and-skip.
pub const DEFAULT_HASHRATE_TOPIC: &str = env!("GNOSTR_POOL_TOPIC_HASHRATE");

/// Everything the miner and verifier roles need, mapped 1:1 from the
/// sidecar's CLI flags.
pub struct HashrateConfig {
    /// kubo API port of the node to publish/subscribe through.
    pub api: u16,
    /// Node name: `miner-N` runs the miner protocol, `pool-N` the pool
    /// protocol. The name IS the role.
    pub name: String,
    /// Peer ID of this node (the miner's identity in shares/windows).
    pub peer: String,
    /// The time-sync sidecar's clock file: this node's BFT consensus clock.
    pub clock_file: PathBuf,
    /// Control topic (resolved by main: `--control-topic` or the
    /// build-time default).
    pub control_topic: String,
    /// Shares topic (resolved the same way).
    pub hashrate_topic: String,
    /// Bitcoin network this mesh mines on, tagged on every attestation so
    /// consumers can drop foreign-chain scores. Empty when unknown.
    pub chain: String,
    /// Weeble-anchor enforcement on window claims: "off" | "warn" | "on"
    /// (the orchestrator's --enforce-anchor, passed through verbatim).
    pub enforce_anchor: String,
    /// Protocol share target: a share must show at least this many leading
    /// zero bits (double-SHA256) to count. Must match on miners and pools.
    pub share_bits: u32,
    /// Measurement window length in consensus seconds.
    pub window_secs: f64,
    /// How far ahead of "now" a window opens when announced.
    pub lead_secs: f64,
    /// After a window closes, wait this long for in-flight shares before
    /// scoring it.
    pub grace_secs: f64,
    /// Miner grinding workers (0 = one per CPU core).
    pub workers: usize,
    /// Reject windows starting further in the future than this.
    pub max_window_lead: f64,
    /// Reject windows longer than this.
    pub max_window_len: f64,
}

/// Double-SHA256 of the share preimage. The window start is bound into the
/// preimage, so shares for a window cannot be pre-mined before that window
/// is announced.
pub fn share_hash(window_start: f64, miner: &str, nonce: u64) -> [u8; 32] {
    let preimage = format!("{window_start}|{miner}|{nonce}");
    let first = Sha256::digest(preimage.as_bytes());
    let second = Sha256::digest(first);
    let mut out = [0u8; 32];
    out.copy_from_slice(&second);
    out
}

/// Leading zero bits of a 32-byte hash: the share's difficulty.
pub fn leading_zero_bits(hash: &[u8; 32]) -> u32 {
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

/// Lowercase hex of a 32-byte hash.
pub fn hex(b: &[u8; 32]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// The time-sync sidecar's BFT clock. Steady state re-reads the ~150-byte
/// clock file on every `now()` (callers poll at most every few ms and the
/// file refreshes once per sync round), so the monotonic extrapolation is
/// the FAILED-READ fallback: a torn, non-atomic rewrite or a missing file
/// must not freeze consensus time. The fallback advances the last good read
/// at the sidecar's recorded slew rate, not wall rate — while the mesh
/// clock is slewing toward a new offset its logical seconds are longer or
/// shorter than wall seconds, and grinding window edges plus verifier
/// arrival bounds must follow consensus time.
pub struct ConsensusClock {
    file: PathBuf,
    logical_at_read: f64,
    read_at: Instant,
    slew_rate: f64,
}

impl ConsensusClock {
    pub fn new(file: PathBuf) -> Self {
        Self {
            file,
            logical_at_read: 0.0,
            read_at: Instant::now(),
            slew_rate: 1.0,
        }
    }

    /// Current consensus (logical) time. Re-reads the clock file on every
    /// call; it is ~150 bytes and callers poll at most every few ms. When
    /// the file is missing or unparseable the last good read is
    /// extrapolated at its recorded slew rather than silently freezing.
    pub fn now(&mut self) -> f64 {
        if let Ok(text) = std::fs::read_to_string(&self.file) {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
                if let Some(ts) = v["logical_ts"].as_f64() {
                    self.logical_at_read = ts;
                    self.read_at = Instant::now();
                    if let Some(sr) = v["slew_rate"].as_f64() {
                        // Only sane rates are usable; garbage falls back
                        // to wall-rate extrapolation.
                        if (0.5..=2.0).contains(&sr) {
                            self.slew_rate = sr;
                        }
                    }
                }
            }
        }
        self.logical_at_read
            + self.read_at.elapsed().as_secs_f64() * self.slew_rate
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

/// Miner role: announce BFT-timed windows on the control topic, grind
/// double-SHA256 shares inside each window, publish them for the pools to
/// verify. Rounds repeat for the life of the node.
pub fn run_miner(args: &HashrateConfig) {
    println!(
        "{}: hash-rate miner on {}/{} \
         (target {} bits, {:.0}s windows)",
        args.name,
        args.control_topic,
        args.hashrate_topic,
        args.share_bits,
        args.window_secs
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
        std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
    } else {
        args.workers
    };

    // One publisher thread: grinding workers forward share payloads over a
    // channel so curls never race each other.
    let (tx, rx) = mpsc::channel::<String>();
    {
        let api = args.api;
        let topic = args.hashrate_topic.clone();
        std::thread::spawn(move || {
            for payload in rx {
                publish(api, &topic, &payload);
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
        let topic = args.hashrate_topic.clone();
        std::thread::spawn(move || loop {
            let (mut sub, rx) = spawn_subscription(api, &topic);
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
        // The weeble claim anchor (src/weeble.rs): cadence fingerprint +
        // freshness token from (consensus time, own chain height) —
        // recomputable by every verifier, replay-resistant by the
        // wobble's per-height wrap. Height 0 (chain unreachable) is the
        // documented sentinel.
        let height = chain_height();
        let wbl = crate::weeble::weeble(now, height);
        let wob = crate::weeble::wobble(now, height);
        let announcement = format!(
            "{{\"type\":\"hashrate-window\",\"miner\":\"{}\",\
             \"miner_name\":\"{}\",\"start\":{window_start:.6},\
             \"end\":{window_end:.6},\"height\":{height},\
             \"weeble\":{wbl:.0},\"wobble\":{wob:.0}}}",
            args.peer, args.name
        );
        publish(args.api, args.control_topic.as_str(), &announcement);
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

        // The window closes on consensus time, not wall time — but the
        // grind LENGTH is bounded by wall time too: with sparse BFT
        // samples the logical clock advances in bursts (each new
        // heartbeat can jump the Marzullo estimate seconds), and a
        // jump landing between spawn and close used to kill the
        // window instantly, leaving rounds with ~2 hashes. Consensus
        // decides WHEN to open and stamps the shares; wall duration
        // guarantees the workers their full window.
        let opened = std::time::Instant::now();
        let wall_limit =
            Duration::from_secs_f64(args.window_secs + args.grace_secs);
        while clock.now() < window_end && opened.elapsed() < wall_limit {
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

/// The window-announcement sanity gate (docs/DECENTRALIZED_MINING_STRATEGY.md
/// "No stretched window"): not backdated (start within 5s of the verifier's
/// consensus now), not too far in the future, positively lasting, and
/// duration-bounded. Pure, so the anti-clock-game policy is unit-testable
/// and mirrored by the verified model (`verify_share_spec`).
pub(crate) fn window_sane(
    now: f64,
    start: f64,
    end: f64,
    max_window_lead: f64,
    max_window_len: f64,
) -> bool {
    start > now - 5.0
        && start < now + max_window_lead
        && end > start
        && end - start <= max_window_len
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

/// What the verifier decided about one share message.
#[derive(Debug, PartialEq, Eq)]
enum ShareVerdict {
    /// Counted: recomputed PoW meets the protocol target.
    Accepted,
    /// Seen and ruled out: counted in the window's `rejected` tally.
    Rejected,
    /// Dropped without a verdict: a share for a window start we are not
    /// tracking (no counter — it may belong to another pool's view).
    Ignored,
}

/// Pure share-verification decision, extracted from the verifier loop so the
/// anti-fake invariants are unit-testable. `miner` is the wire name (the
/// window map key), `receipt` the verifier's own consensus time when the
/// share arrived. Order matters and is part of the security policy:
/// a late share does NOT consume its nonce (the miner may resubmit inside a
/// future window's bound... no — the nonce is window-bound via the preimage,
/// so marking it seen would only wrongly reject a legitimately-timely retry
/// of the same message), while a PoW-failing share DOES (it can never become
/// valid).
fn verify_share(
    ws: &mut WindowState,
    miner: &str,
    win: f64,
    nonce: u64,
    hash_hex: &str,
    receipt: f64,
    share_bits: u32,
    grace_secs: f64,
) -> ShareVerdict {
    if (win - ws.start).abs() > f64::EPSILON {
        return ShareVerdict::Ignored; // stale-window share
    }
    // Arrival bound on OUR clock: a share that reaches us after the window
    // plus grace was not mined inside the window, no matter what timestamp
    // the miner attached.
    if !(ws.start..=ws.end + grace_secs).contains(&receipt) {
        ws.rejected += 1;
        return ShareVerdict::Rejected;
    }
    if !ws.seen.insert(nonce) {
        ws.rejected += 1; // duplicate
        return ShareVerdict::Rejected;
    }
    // Recompute the PoW: the hash must match the claim and meet the
    // PROTOCOL target, not the claimed bits.
    let actual = share_hash(ws.start, miner, nonce);
    let bits = leading_zero_bits(&actual);
    if hex(&actual) != hash_hex || bits < share_bits {
        ws.rejected += 1;
        return ShareVerdict::Rejected;
    }
    ws.accepted += 1;
    ws.bits_sum += bits as u64;
    ShareVerdict::Accepted
}

/// Un-fakeable window score: sum-of-work per consensus second. Each accepted
/// share represents 2^target expected hashes; crediting achieved bits would
/// be luck-dominated, crediting claimed bits farmable with weak shares.
/// `pub(crate)` for `hashrate_spec`'s model-parity tests.
pub(crate) fn window_score(accepted: u64, share_bits: u32, secs: f64) -> f64 {
    accepted as f64 * (share_bits as f64).exp2() / secs
}

/// Anchor freshness bounds. The claim is checked when its window
/// announcement arrives — announce-to-receipt is sub-second on a LAN and
/// a few seconds over WAN slewed clocks, so 30 s is generous without
/// letting an hour-old replay pass. Future tolerance covers clock skew
/// plus the claimant computing its anchor slightly after our `now`.
pub const ANCHOR_MAX_AGE_SECS: f64 = 30.0;
pub const ANCHOR_MAX_FUTURE_SECS: f64 = 10.0;
/// Same-chain tolerance: claims are checked at receipt, so honest peers
/// on one chain differ by at most a couple of blocks of tip propagation
/// even at debug cadence; a foreign chain (the two-regtest case from the
/// 2026-12-04 multi-machine runs: heights 107 vs 256) misses by far.
pub const ANCHOR_HEIGHT_TOL: u64 = 10;

/// Verdict of the weeble-anchor check on one window claim.
#[derive(Debug, PartialEq)]
pub enum AnchorVerdict {
    /// Anchor present, fresh, and on our chain.
    Ok,
    /// No anchor fields (pre-anchor miner) or the height-0 sentinel —
    /// accepted in every mode, logged in warn/on.
    Unanchored,
    /// The anchor reconstructs a claim time outside the freshness
    /// bounds (replayed or wildly skewed).
    Stale { age_secs: f64 },
    /// Fresh, but anchored to a different chain state than ours.
    ForeignChain { claim_height: u64, our_height: u64 },
}

/// Check a window claim's weeble anchor. The triple is a redundant
/// encoding of the claim's mint time — by Euclidean division,
/// `weeble*height + wobble == t_claim` exactly — so the freshness check
/// is one multiply-add against our consensus clock, and the same-chain
/// check compares the claimed height against ours. Pure function of
/// public state: no secrets, no round trips.
pub fn anchor_check(
    weeble: Option<f64>,
    height: Option<u64>,
    wobble: Option<f64>,
    now: f64,
    our_height: u64,
) -> AnchorVerdict {
    let (Some(wbl), Some(h), Some(wob)) = (weeble, height, wobble) else {
        return AnchorVerdict::Unanchored;
    };
    if h == 0 {
        return AnchorVerdict::Unanchored;
    }
    let t_claim = wbl * h as f64 + wob;
    let age = now - t_claim;
    if age > ANCHOR_MAX_AGE_SECS || age < -ANCHOR_MAX_FUTURE_SECS {
        return AnchorVerdict::Stale { age_secs: age };
    }
    if our_height > 0 && h.abs_diff(our_height) > ANCHOR_HEIGHT_TOL {
        return AnchorVerdict::ForeignChain {
            claim_height: h,
            our_height,
        };
    }
    AnchorVerdict::Ok
}

#[cfg(test)]
mod anchor_tests {
    use super::*;

    const H: u64 = 1000;

    fn anchor(t: f64, h: u64) -> (Option<f64>, Option<u64>, Option<f64>) {
        (
            Some(crate::weeble::weeble(t, h)),
            Some(h),
            Some(crate::weeble::wobble(t, h)),
        )
    }

    #[test]
    fn euclidean_identity_reconstructs_claim_time() {
        // the property the whole check rests on: weeble*H + wobble == t
        for (t, h) in [
            (1_796_425_233.0, 256_u64),
            (1_796_000_000.0, 1000),
            (999.0, 7),
        ] {
            let (w, hh, wo) = anchor(t, h);
            assert_eq!(w.unwrap() * hh.unwrap() as f64 + wo.unwrap(), t);
        }
    }

    #[test]
    fn fresh_claim_on_our_chain_passes() {
        let t = 1_796_000_500.0;
        let (w, h, wo) = anchor(t, H);
        assert_eq!(anchor_check(w, h, wo, t + 5.0, H + 3), AnchorVerdict::Ok);
        // boundary: exactly max age and exactly the height tolerance
        assert_eq!(
            anchor_check(w, h, wo, t + ANCHOR_MAX_AGE_SECS, H + 10),
            AnchorVerdict::Ok
        );
    }

    #[test]
    fn stale_and_future_claims_fail() {
        let t = 1_796_000_500.0;
        let (w, h, wo) = anchor(t, H);
        match anchor_check(w, h, wo, t + 31.0, H) {
            AnchorVerdict::Stale { age_secs } => assert!(age_secs > 30.0),
            other => panic!("expected Stale, got {other:?}"),
        }
        assert!(matches!(
            anchor_check(w, h, wo, t - 11.0, H),
            AnchorVerdict::Stale { .. }
        ));
    }

    #[test]
    fn foreign_chain_flagged_past_tolerance() {
        let t = 1_796_000_500.0;
        let (w, h, wo) = anchor(t, H);
        assert_eq!(
            anchor_check(w, h, wo, t + 5.0, H + 11),
            AnchorVerdict::ForeignChain {
                claim_height: H,
                our_height: H + 11
            }
        );
    }

    #[test]
    fn unanchored_and_sentinel_pass_everywhere() {
        assert_eq!(
            anchor_check(None, Some(H), Some(1.0), 1_796_000_000.0, H),
            AnchorVerdict::Unanchored
        );
        assert_eq!(
            anchor_check(Some(0.0), Some(0), Some(0.0), 1_796_000_000.0, H),
            AnchorVerdict::Unanchored
        );
    }
}

/// Pool role: collect window announcements (control topic) and shares
/// (hashrate topic), verify every share independently — recompute the PoW,
/// require the protocol target bits, bound arrivals by the verifier's own
/// consensus clock, dedupe — and attest one `hashrate-score` per miner
/// window on the control topic after the window plus grace closes.
/// A subscription stream that delivers NOTHING is indistinguishable from a
/// dead one at the receiver: `try_recv` returns `Empty` forever, the
/// `Disconnected` resubscribe path never fires, and the sidecar goes
/// deaf while the node's mesh stays healthy (observed on the pool
/// verifier: windows accepted, thousands of shares published, zero
/// arriving — the curl stream had wedged open). Treat silence longer
/// than this as a dead stream and resubscribe.
pub const SUB_STALE_SECS: u64 = 120;

pub fn run_verifier(args: &HashrateConfig) {
    println!(
        "{}: hash-rate verifier on {} (target {} bits)",
        args.name, args.hashrate_topic, args.share_bits
    );
    let mut clock = ConsensusClock::new(args.clock_file.clone());
    let (mut ctl_sub, mut ctl_rx) =
        spawn_subscription(args.api, args.control_topic.as_str());
    let (mut hr_sub, mut hr_rx) =
        spawn_subscription(args.api, args.hashrate_topic.as_str());
    let mut ctl_last = std::time::Instant::now();
    let mut hr_last = std::time::Instant::now();
    let mut windows: HashMap<(String, u64), WindowState> = HashMap::new();
    // Chain tagged on every attestation payload.
    let chain = args.chain.as_str();
    // Latest attested score per miner name; rewritten to the `<name>.scores`
    // sidecar file so the orchestrator can aggregate the pools' verified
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
                    ctl_last = std::time::Instant::now();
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
                    let sane = window_sane(
                        now,
                        start,
                        end,
                        args.max_window_lead,
                        args.max_window_len,
                    );
                    // Weeble-anchor gate (--enforce-anchor): off skips
                    // entirely; warn logs would-reject verdicts and
                    // accepts; on additionally drops stale or
                    // foreign-chain claims from accounting. Unanchored
                    // claims always pass (pre-anchor miners).
                    let mut anchor_ok = true;
                    if args.enforce_anchor != "off" {
                        let verdict = anchor_check(
                            v["weeble"].as_f64(),
                            v["height"].as_u64(),
                            v["wobble"].as_f64(),
                            now,
                            chain_height(),
                        );
                        let on = args.enforce_anchor == "on";
                        match verdict {
                            AnchorVerdict::Ok => {}
                            AnchorVerdict::Unanchored => {
                                println!(
                                    "{}: window from {miner} unanchored \
                                     (pre-anchor miner)",
                                    args.name
                                );
                            }
                            AnchorVerdict::Stale { age_secs } => {
                                println!(
                                    "{}: window from {miner} anchor STALE \
                                     (age {age_secs:.1}s){}",
                                    args.name,
                                    if on { " — dropped" } else { " (warn)" }
                                );
                                anchor_ok = !on;
                            }
                            AnchorVerdict::ForeignChain {
                                claim_height,
                                our_height,
                            } => {
                                println!(
                                    "{}: window from {miner} anchor \
                                     FOREIGN CHAIN (claim h={claim_height}, \
                                     ours {our_height}){}",
                                    args.name,
                                    if on { " — dropped" } else { " (warn)" }
                                );
                                anchor_ok = !on;
                            }
                        }
                    }
                    if sane && anchor_ok {
                        let miner_name = v["miner_name"]
                            .as_str()
                            .unwrap_or(miner)
                            .to_string();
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
                    } else if !sane {
                        println!(
                            "{}: window from {miner} REJECTED (consensus now \
                             {now:.1})",
                            args.name
                        );
                    }
                }
                Err(mpsc::TryRecvError::Empty) => {
                    if ctl_last.elapsed()
                        >= std::time::Duration::from_secs(SUB_STALE_SECS)
                    {
                        println!(
                            "{}: control stream silent for {}s; resubscribing",
                            args.name, SUB_STALE_SECS,
                        );
                        resubscribe(
                            args.api,
                            args.control_topic.as_str(),
                            &mut ctl_sub,
                            &mut ctl_rx,
                            &args.name,
                        );
                        ctl_last = std::time::Instant::now();
                    }
                    break;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    resubscribe(
                        args.api,
                        args.control_topic.as_str(),
                        &mut ctl_sub,
                        &mut ctl_rx,
                        &args.name,
                    );
                    ctl_last = std::time::Instant::now();
                    break;
                }
            }
        }

        // Drain measurement shares.
        loop {
            match hr_rx.try_recv() {
                Ok(line) => {
                    hr_last = std::time::Instant::now();
                    let Ok(v) =
                        serde_json::from_str::<serde_json::Value>(&line)
                    else {
                        continue;
                    };
                    if v["type"].as_str() != Some("hashrate-share") {
                        continue;
                    }
                    let (Some(miner), Some(win), Some(nonce), Some(hash_hex)) = (
                        v["miner"].as_str(),
                        v["window"].as_f64(),
                        v["nonce"].as_u64(),
                        v["hash"].as_str(),
                    ) else {
                        continue;
                    };
                    let Some(ws) =
                        windows.get_mut(&(miner.to_string(), win_key(win)))
                    else {
                        continue; // no accepted window from this miner
                    };
                    let receipt = clock.now();
                    let _ = verify_share(
                        ws,
                        miner,
                        win,
                        nonce,
                        hash_hex,
                        receipt,
                        args.share_bits,
                        args.grace_secs,
                    );
                }
                Err(mpsc::TryRecvError::Empty) => {
                    if hr_last.elapsed()
                        >= std::time::Duration::from_secs(SUB_STALE_SECS)
                    {
                        println!(
                            "{}: hashrate stream silent for {}s; \
                             resubscribing",
                            args.name, SUB_STALE_SECS,
                        );
                        resubscribe(
                            args.api,
                            args.hashrate_topic.as_str(),
                            &mut hr_sub,
                            &mut hr_rx,
                            &args.name,
                        );
                        hr_last = std::time::Instant::now();
                    }
                    break;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    resubscribe(
                        args.api,
                        args.hashrate_topic.as_str(),
                        &mut hr_sub,
                        &mut hr_rx,
                        &args.name,
                    );
                    hr_last = std::time::Instant::now();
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
            let score = window_score(ws.accepted, args.share_bits, secs);
            let avg = if ws.accepted > 0 {
                ws.bits_sum as f64 / ws.accepted as f64
            } else {
                0.0
            };
            let attestation = format!(
                "{{\"type\":\"hashrate-score\",\"pool\":\"{}\",\
                 \"chain\":\"{chain}\",\
                 \"miner\":\"{miner}\",\"miner_name\":\"{}\",\
                 \"window\":{:.6},\"shares\":{},\
                 \"avg_bits\":{avg:.2},\"hashrate\":{score:.1}}}",
                args.name, ws.miner_name, ws.start, ws.accepted
            );
            publish(args.api, args.control_topic.as_str(), &attestation);
            println!(
                "{}: score for {miner}: {} shares ({} rejected), avg \
                 {avg:.1} bits, {score:.0} H/s",
                args.name,
                ws.accepted,
                ws.rejected,
                avg = avg,
                score = score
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
        // Publish the latest scores for the orchestrator's reward split.
        if !latest.is_empty() {
            latest.retain(|_, e| {
                system_unix() - e["ts"].as_f64().unwrap_or(0.0) < 600.0
            });
            if let Ok(text) = serde_json::to_string(&latest) {
                let _ = std::fs::write(&scores_path, text);
            }
        }
        // Prune attested windows long past.
        windows.retain(|_, ws| !(ws.attested && now > ws.end + 600.0));

        std::thread::sleep(Duration::from_millis(100));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn share_hash_known_answer() {
        // Independently computed: double-SHA256 of "12345|miner-1|7".
        let h = share_hash(12345.0, "miner-1", 7);
        assert_eq!(
            hex(&h),
            "15b120888600ca968f644ecac137dbfb8176409ca47c22f44460754d27ee6ce4"
        );
    }

    #[test]
    fn share_hash_is_deterministic() {
        assert_eq!(share_hash(1.5, "m", 42), share_hash(1.5, "m", 42));
        assert_ne!(share_hash(1.5, "m", 42), share_hash(1.5, "m", 43));
        assert_ne!(share_hash(1.5, "m", 42), share_hash(1.5, "n", 42));
    }

    #[test]
    fn leading_zero_bits_counts() {
        assert_eq!(leading_zero_bits(&[0xff; 32]), 0);
        assert_eq!(leading_zero_bits(&[0x00; 32]), 256);
        let mut h = [0u8; 32];
        h[0] = 0x0f; // 0000_1111 -> 4
        assert_eq!(leading_zero_bits(&h), 4);
        h[0] = 0x00;
        h[1] = 0x01; // 8 + 7
        assert_eq!(leading_zero_bits(&h), 15);
    }

    #[test]
    fn hex_formats_lowercase() {
        let mut h = [0u8; 32];
        h[0] = 0xde;
        h[1] = 0xad;
        h[31] = 0xef; // low byte of 0xbeef, kept simple on purpose
        let s = hex(&h);
        assert_eq!(&s[..4], "dead");
        assert!(s.ends_with("ef"));
        assert_eq!(s.len(), 64);
    }

    #[test]
    fn win_key_millis_roundtrip() {
        assert_eq!(win_key(12345.6789), 12_345_679);
        assert_eq!(win_key(0.0), 0);
    }

    fn ws(start: f64, end: f64) -> WindowState {
        WindowState {
            start,
            end,
            miner_name: "miner-1@abcd1234".into(),
            seen: HashSet::new(),
            accepted: 0,
            rejected: 0,
            bits_sum: 0,
            attested: false,
        }
    }

    /// The lowest nonce whose share hash meets `bits`, plus its hash hex —
    /// found by grinding exactly like a miner would.
    fn grind(start: f64, miner: &str, bits: u32) -> (u64, String) {
        let mut n = 0u64;
        loop {
            let h = share_hash(start, miner, n);
            if leading_zero_bits(&h) >= bits {
                return (n, hex(&h));
            }
            n += 1;
        }
    }

    #[test]
    fn share_meeting_target_accepted() {
        let mut w = ws(1000.0, 1004.0);
        let (n, h) = grind(1000.0, "miner-1@abcd1234", 8);
        let v = verify_share(
            &mut w,
            "miner-1@abcd1234",
            1000.0,
            n,
            &h,
            1001.0,
            8,
            1.0,
        );
        assert_eq!(v, ShareVerdict::Accepted);
        assert_eq!(w.accepted, 1);
        assert_eq!(w.rejected, 0);
    }

    #[test]
    fn late_share_rejected_and_does_not_consume_nonce() {
        let mut w = ws(1000.0, 1004.0);
        let (n, h) = grind(1000.0, "miner-1@abcd1234", 8);
        // receipt past end + grace: rejected...
        let v = verify_share(
            &mut w,
            "miner-1@abcd1234",
            1000.0,
            n,
            &h,
            1006.0,
            8,
            1.0,
        );
        assert_eq!(v, ShareVerdict::Rejected);
        assert_eq!(w.rejected, 1);
        // ...and the nonce is NOT marked seen: a retransmit inside the
        // bound (e.g. the first copy was misrouted) still counts.
        let v = verify_share(
            &mut w,
            "miner-1@abcd1234",
            1000.0,
            n,
            &h,
            1002.0,
            8,
            1.0,
        );
        assert_eq!(v, ShareVerdict::Accepted);
        assert_eq!(w.accepted, 1);
    }

    #[test]
    fn duplicate_nonce_rejected() {
        let mut w = ws(1000.0, 1004.0);
        let (n, h) = grind(1000.0, "miner-1@abcd1234", 8);
        assert_eq!(
            verify_share(
                &mut w,
                "miner-1@abcd1234",
                1000.0,
                n,
                &h,
                1001.0,
                8,
                1.0
            ),
            ShareVerdict::Accepted
        );
        assert_eq!(
            verify_share(
                &mut w,
                "miner-1@abcd1234",
                1000.0,
                n,
                &h,
                1001.0,
                8,
                1.0
            ),
            ShareVerdict::Rejected
        );
        assert_eq!(w.accepted, 1);
        assert_eq!(w.rejected, 1);
    }

    #[test]
    fn forged_hash_rejected() {
        // Claimed hash does not recompute from the preimage: rejected and
        // the nonce consumed (a wrong-hash share can never become valid).
        let mut w = ws(1000.0, 1004.0);
        let (_, real) = grind(1000.0, "miner-1@abcd1234", 8);
        let v = verify_share(
            &mut w,
            "miner-1@abcd1234",
            1000.0,
            42,
            &real, // hash belongs to the ground nonce, not 42
            1001.0,
            8,
            1.0,
        );
        assert_eq!(v, ShareVerdict::Rejected);
        assert!(w.seen.contains(&42));
    }

    #[test]
    fn below_protocol_target_rejected_even_if_hash_matches() {
        // A valid 8-bit share presented to a 16-bit-target pool: the hash
        // recomputes fine but fails the PROTOCOL target. Target strength is
        // the pool's call, never the miner's claim.
        let mut w = ws(1000.0, 1004.0);
        let (n, h) = grind(1000.0, "miner-1@abcd1234", 8);
        let v = verify_share(
            &mut w,
            "miner-1@abcd1234",
            1000.0,
            n,
            &h,
            1001.0,
            16,
            1.0,
        );
        assert_eq!(v, ShareVerdict::Rejected);
        assert_eq!(w.rejected, 1);
    }

    #[test]
    fn wrong_window_start_ignored_not_rejected() {
        // A share for a different round of the same miner: no verdict, no
        // counters — it may belong to a window this pool never accepted.
        let mut w = ws(1000.0, 1004.0);
        let (n, h) = grind(2000.0, "miner-1@abcd1234", 8);
        let v = verify_share(
            &mut w,
            "miner-1@abcd1234",
            2000.0,
            n,
            &h,
            1001.0,
            8,
            1.0,
        );
        assert_eq!(v, ShareVerdict::Ignored);
        assert_eq!(w.accepted + w.rejected, 0);
    }

    #[test]
    fn window_score_is_expected_work_per_second() {
        // 4 accepted 8-bit shares over a 4s window: 4 * 256 / 4 = 256 H/s.
        let s = window_score(4, 8, 4.0);
        assert!((s - 256.0).abs() < f64::EPSILON);
        // Linearity in accepted, inverse in secs, exp2 in target bits.
        assert!((window_score(8, 8, 4.0) - 512.0).abs() < f64::EPSILON);
        assert!((window_score(4, 8, 8.0) - 128.0).abs() < f64::EPSILON);
        assert!((window_score(4, 9, 4.0) - 512.0).abs() < f64::EPSILON);
        assert_eq!(window_score(0, 8, 4.0), 0.0);
    }

    fn temp_clock_json(tag: &str, body: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "hashrate-clock-test-{}-{}.json",
            std::process::id(),
            tag
        ));
        std::fs::write(&path, body).unwrap();
        path
    }

    #[test]
    fn consensus_clock_extrapolates_at_slew_rate() {
        // Steady state re-reads the file every call, so extrapolation only
        // runs while reads FAIL (torn non-atomic rewrite, missing file).
        // Exercise exactly that: prime the last good read, remove the file,
        // then measure the fallback advance. Slew 0.5 (outside production
        // range) exaggerates the drift so the test is not a timing flake.
        let base = 1_700_000_000.0;
        let path = temp_clock_json(
            "slew",
            &format!(
                "{{\"offset_ms\":0,\"slew_rate\":0.5,\"status\":\"slewing\",\
                 \"logical_ts\":{base},\"samples\":3}}"
            ),
        );
        let mut clock = ConsensusClock::new(path.clone());
        let t0 = clock.now();
        std::fs::remove_file(&path).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        let advanced = clock.now() - t0;
        assert!(
            advanced < 0.25,
            "slew 0.5 must advance logical time at half wall rate \
             (advanced {advanced}s over 0.3s wall)"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn consensus_clock_wall_rate_when_slew_1() {
        let base = 1_700_000_000.0;
        let path = temp_clock_json(
            "synced",
            &format!(
                "{{\"offset_ms\":0,\"slew_rate\":1.0,\"status\":\"synced\",\
                 \"logical_ts\":{base},\"samples\":3}}"
            ),
        );
        let mut clock = ConsensusClock::new(path.clone());
        let t0 = clock.now();
        std::fs::remove_file(&path).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        let advanced = clock.now() - t0;
        assert!(
            (0.2..=0.6).contains(&advanced),
            "slewing at 1.0 tracks wall (advanced {advanced}s)"
        );
    }

    #[test]
    fn consensus_clock_garbage_slew_falls_back_to_wall() {
        // An out-of-range slew rate must not corrupt the extrapolation.
        let base = 1_700_000_000.0;
        let path = temp_clock_json(
            "garbage",
            &format!(
                "{{\"offset_ms\":0,\"slew_rate\":99.0,\"status\":\"slewing\",\
                 \"logical_ts\":{base},\"samples\":3}}"
            ),
        );
        let mut clock = ConsensusClock::new(path.clone());
        let t0 = clock.now();
        std::fs::remove_file(&path).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        let advanced = clock.now() - t0;
        assert!(
            (0.2..=0.6).contains(&advanced),
            "garbage slew falls back to wall rate (advanced {advanced}s)"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn consensus_clock_missing_file_uses_last_read() {
        let base = 1_700_000_000.0;
        let path = temp_clock_json(
            "missing",
            &format!(
                "{{\"offset_ms\":0,\"slew_rate\":1.0,\"status\":\"synced\",\
                 \"logical_ts\":{base},\"samples\":3}}"
            ),
        );
        let mut clock = ConsensusClock::new(path.clone());
        clock.now();
        std::fs::remove_file(&path).unwrap();
        std::thread::sleep(Duration::from_millis(200));
        // File gone: extrapolate the last good read rather than panic or
        // return 0 — the mesh may be between sync rounds.
        let t = clock.now();
        assert!(t > base, "missing file still extrapolates (t {t})");
    }

    #[test]
    fn consensus_clock_rate_adoption_matches_the_model() {
        // adoptTrace_in_band parity (bft_time_spec): each file rewrite
        // is one adopt step; the reader's private rate must equal the
        // verified model's after every read, garbage included.
        let path = temp_clock_json(
            "adopt",
            "{\"logical_ts\":1700000000.0,\"slew_rate\":1.0}",
        );
        let mut clock = ConsensusClock::new(path.clone());
        let mut model = 1000u64;
        clock.now(); // adopts 1.0 (in band)
        for sr in [1.5f64, 99.0, 0.5, 2.001, 0.499, 2.0] {
            std::fs::write(
                &path,
                format!(
                    "{{\"logical_ts\":1700000000.0,\"slew_rate\":{sr}}}"
                ),
            )
            .unwrap();
            clock.now();
            model = crate::bft_time_spec::model_adopt_rate(
                model,
                (sr * 1000.0) as u64,
            );
            assert_eq!(
                clock.slew_rate,
                model as f64 / 1000.0,
                "adopted rate after sr={sr}"
            );
            assert!(
                (0.5..=2.0).contains(&clock.slew_rate),
                "band invariant at sr={sr}"
            );
        }
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn verify_share_matches_the_trace_model() {
        // Trace parity with the Lean-verified acceptance policy
        // (verify_share_spec): drive the real verify_share and the
        // executable model through the same scripted arrivals and
        // compare verdicts, tallies, and the dedupe set after every
        // event. The script exercises every policy branch: stale window,
        // early arrival (no poison), timely retry, replay, PoW failure
        // (consumes the nonce), replay of the failure, late arrival (no
        // poison), and a second acceptance.
        use crate::verify_share_spec::{
            model_step, Arrival as ModelArrival, ModelState, ModelVerdict,
        };
        let (start, end, grace) = (1_000.0f64, 1_004.0f64, 2.0f64);
        let bits = 4u32;
        let good = (0u64..)
            .find(|&n| leading_zero_bits(&share_hash(start, "m", n)) >= bits)
            .unwrap();
        let good2 = (0u64..)
            .filter(|&n| leading_zero_bits(&share_hash(start, "m", n)) >= bits)
            .nth(1)
            .unwrap();
        let bad = (0u64..)
            .find(|&n| leading_zero_bits(&share_hash(start, "m", n)) < bits)
            .unwrap();

        let mut ws = WindowState {
            start,
            end,
            miner_name: "m".into(),
            seen: HashSet::new(),
            accepted: 0,
            rejected: 0,
            bits_sum: 0,
            attested: false,
        };
        let mut model = ModelState::default();

        let trace = [
            (start + 100.0, good, start + 1.0), // stale window: Ignored
            (start, good, start - 0.5),         // early: Rejected, no poison
            (start, good, start + 1.0),         // timely retry: Accepted
            (start, good, start + 1.5),         // replay: duplicate Rejected
            (start, bad, start + 1.6),          // PoW fail: Rejected, consumes
            (start, bad, start + 1.7), // replay of failure: dup Rejected
            (start, good2, end + grace + 1.0), // late: Rejected, no poison
            (start, good2, end + 0.5), // in-grace retry: Accepted
        ];
        for (i, &(win, nonce, receipt)) in trace.iter().enumerate() {
            let hash_hex = hex(&share_hash(start, "m", nonce));
            let verdict = verify_share(
                &mut ws, "m", win, nonce, &hash_hex, receipt, bits, grace,
            );
            let arrival = ModelArrival {
                in_window: (win - start).abs() <= f64::EPSILON,
                in_bound: (start..=end + grace).contains(&receipt),
                pow_ok: leading_zero_bits(&share_hash(start, "m", nonce))
                    >= bits,
                nonce,
            };
            let expected = model_step(&mut model, &arrival);
            let got = match verdict {
                ShareVerdict::Accepted => ModelVerdict::Accepted,
                ShareVerdict::Rejected => ModelVerdict::Rejected,
                ShareVerdict::Ignored => ModelVerdict::Ignored,
            };
            assert_eq!(got, expected, "verdict mismatch at event {i}");
            assert_eq!(
                ws.accepted, model.accepted,
                "accepted tally at event {i}"
            );
            assert_eq!(
                ws.rejected, model.rejected,
                "rejected tally at event {i}"
            );
            assert_eq!(
                ws.seen.len(),
                model.seen.len(),
                "dedupe set at event {i}"
            );
        }
        assert_eq!(model.accepted, 2, "the two timely valid shares");
        assert_eq!(model.rejected, 5);
    }
}
