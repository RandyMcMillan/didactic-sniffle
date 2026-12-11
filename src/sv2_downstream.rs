//! SV2 downstream server — the miner-facing half of the SV2→SV1
//! bridge. Our cpu_miner_sv2 connects over PLAINTEXT SV2 (its config
//! carries no noise keys, matching pleblottery); the bridge feeds it
//! fixed-merkle-root standard jobs translated from the upstream SV1
//! pool's `mining.notify` (src/sv1_upstream.rs) and forwards its
//! shares as `mining.submit`. The upstream pool validates PoW — the
//! bridge's accept is bookkeeping, not consensus.
//!
//! Wire notes, pinned to the stratum-core rev in Cargo.lock
//! (gnostr-org fork e4db109): a plaintext frame is a 6-byte header —
//! extension byte (MSB = channel bit) + message type + 3-byte
//! little-endian length — then the binary_sv2 payload. The fixed-root
//! job model bakes each channel's extranonce2 INTO the coinbase, so
//! every (notify, channel) pair gets its own merkle root and bridge
//! job_id, mapped back to the SV1 job on submit. U256 targets ride
//! the wire little-endian; prev_hash and merkle roots are the
//! internal (sha256d output) byte order.

use crate::sv1_job_map;
use crate::sv1_upstream::{Sv1Client, Sv1Event, Sv1Job};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const MT_SETUP_CONNECTION: u8 = 0x00;
const MT_SETUP_CONNECTION_SUCCESS: u8 = 0x01;
const MT_OPEN_STANDARD: u8 = 0x11;
const MT_OPEN_STANDARD_SUCCESS: u8 = 0x12;
const MT_NEW_MINING_JOB: u8 = 0x15;
const MT_SUBMIT_STANDARD: u8 = 0x1a;
const MT_SUBMIT_SUCCESS: u8 = 0x1c;
const MT_SUBMIT_ERROR: u8 = 0x1d;
const MT_SET_NEW_PREV_HASH: u8 = 0x20;
const MT_SET_TARGET: u8 = 0x21;

fn sha256d(b: &[u8]) -> [u8; 32] {
    use bitcoin::hashes::{sha256d, Hash};
    sha256d::Hash::hash(b).to_byte_array()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
        .collect()
}

/// One notify, parsed and ready to fan out per channel.
struct JobState {
    sv1: Sv1Job,
    split: sv1_job_map::CoinbaseSplit,
    extranonce1: Vec<u8>,
    coinb2_raw: Vec<u8>,
}

impl JobState {
    /// coinbase = coinb1 ‖ en1 ‖ en2 ‖ coinb2, folded with the
    /// notify's branches (coinbase = leftmost leaf, branches are
    /// right siblings in internal byte order — the SV1 convention).
    fn merkle_root_for(&self, en2: &[u8]) -> Option<[u8; 32]> {
        let mut raw = self.split.prefix.clone();
        raw.extend_from_slice(&self.extranonce1);
        raw.extend_from_slice(en2);
        raw.extend_from_slice(&self.coinb2_raw);
        let mut h = sha256d(&raw);
        for b in &self.sv1.merkle_branches {
            let branch = unhex(b)?;
            if branch.len() != 32 {
                return None;
            }
            let mut pair = Vec::with_capacity(64);
            pair.extend_from_slice(&h);
            pair.extend_from_slice(&branch);
            h = sha256d(&pair);
        }
        Some(h)
    }
}

struct JobCtx {
    sv1_job_id: String,
    en2_hex: String,
}

struct SharedState {
    user: String,
    en1: Vec<u8>,
    en2_size: usize,
    difficulty: f64,
    job: Option<JobState>,
    generation: u64,
    next_job_id: u32,
    jobs: HashMap<u32, JobCtx>,
    next_en2: u64,
    next_submit_id: u64,
    submit_results: HashMap<u64, bool>,
}

pub struct Shared {
    state: Mutex<SharedState>,
    writer: Mutex<TcpStream>,
}

/// Connect + subscribe + authorize upstream, then serve miners on
/// `listen_port` forever. Blocking; run on its own thread.
pub fn run(
    host: &str,
    port: u16,
    user: &str,
    pass: &str,
    listen_port: u16,
) -> std::io::Result<()> {
    let upstream = Sv1Client::connect(host, port, Duration::from_secs(30))?;
    let writer = upstream.writer_clone()?;
    let shared = Arc::new(Shared {
        state: Mutex::new(SharedState {
            user: user.to_string(),
            en1: Vec::new(),
            en2_size: 0,
            difficulty: 1.0,
            job: None,
            generation: 0,
            next_job_id: 1,
            jobs: HashMap::new(),
            next_en2: 0,
            next_submit_id: 1_000_000,
            submit_results: HashMap::new(),
        }),
        writer: Mutex::new(writer),
    });

    // Upstream reader: subscribe/authorize, jobs, difficulty, and
    // submit verdicts (correlated by request id).
    {
        let shared = Arc::clone(&shared);
        let mut upstream = upstream;
        let user = user.to_string();
        let pass = pass.to_string();
        std::thread::spawn(move || {
            let _ = upstream.subscribe("gnostr-pool-sv2-bridge/0.1");
            let _ = upstream.authorize(&user, &pass);
            loop {
                match upstream.next_event() {
                    Ok(Sv1Event::Subscribed(_, en1, en2_size)) => {
                        let mut st = shared.state.lock().unwrap();
                        st.en1 = unhex(&en1).unwrap_or_default();
                        st.en2_size = en2_size as usize;
                        println!(
                            "bridge: subscribed en1={en1} \
                             en2_size={en2_size}"
                        );
                    }
                    Ok(Sv1Event::BoolResult(id, ok)) => {
                        let mut st = shared.state.lock().unwrap();
                        if id < 1_000_000 {
                            println!("bridge: upstream bool id={id} {ok}");
                        } else {
                            st.submit_results.insert(id, ok);
                        }
                    }
                    Ok(Sv1Event::SetDifficulty(d)) => {
                        let mut st = shared.state.lock().unwrap();
                        st.difficulty = d;
                        st.generation += 1;
                        println!("bridge: difficulty {d}");
                    }
                    Ok(Sv1Event::Notify(job)) => {
                        let mut st = shared.state.lock().unwrap();
                        let en_total = st.en1.len() + st.en2_size;
                        match sv1_job_map::parse_coinbase_split(
                            &job.coinb1,
                            &job.coinb2,
                            en_total,
                        ) {
                            Some(split) => {
                                let coinb2_raw =
                                    unhex(&job.coinb2).unwrap_or_default();
                                st.job = Some(JobState {
                                    sv1: job.clone(),
                                    split,
                                    extranonce1: st.en1.clone(),
                                    coinb2_raw,
                                });
                                st.generation += 1;
                                println!(
                                    "bridge: job {} ntime={}",
                                    job.job_id, job.ntime
                                );
                            }
                            None => eprintln!(
                                "bridge: unparsable coinbase for {}",
                                job.job_id
                            ),
                        }
                    }
                    Ok(Sv1Event::Other(m, _)) => {
                        eprintln!("bridge: upstream push {m}");
                    }
                    Err(e) => {
                        eprintln!("bridge: upstream read: {e}");
                        std::thread::sleep(Duration::from_secs(1));
                    }
                }
            }
        });
    }

    let listener = TcpListener::bind(("127.0.0.1", listen_port))?;
    println!("bridge: miners connect on 127.0.0.1:{listen_port}");
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        let shared = Arc::clone(&shared);
        std::thread::spawn(move || {
            if let Err(e) = serve_miner(stream, shared) {
                eprintln!("bridge: miner session ended: {e}");
            }
        });
    }
    Ok(())
}

fn frame(msg_type: u8, channel_bit: bool, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(6 + payload.len());
    out.push(if channel_bit { 0x80 } else { 0x00 });
    out.push(msg_type);
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes()[..3]);
    out.extend_from_slice(payload);
    out
}

fn w_u32(v: u32) -> Vec<u8> {
    v.to_le_bytes().to_vec()
}

enum ReadOutcome {
    Frame(u8, Vec<u8>),
    Idle,
}

/// Read one frame; a timeout BEFORE the first header byte is an idle
/// tick (never a desync — partial frames error out).
fn read_frame(s: &mut TcpStream) -> std::io::Result<ReadOutcome> {
    let mut hdr = [0u8; 6];
    let mut got = 0usize;
    while got < 6 {
        match s.read(&mut hdr[got..]) {
            Ok(0) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "miner closed",
                ))
            }
            Ok(n) => got += n,
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                if got == 0 {
                    return Ok(ReadOutcome::Idle);
                }
            }
            Err(e) => return Err(e),
        }
    }
    let msg_type = hdr[1];
    let len = u32::from_le_bytes([hdr[2], hdr[3], hdr[4], 0]) as usize;
    let mut payload = vec![0u8; len];
    // A frame in progress never idles: ride out read timeouts until
    // the payload is complete (read_exact would surface the socket's
    // EAGAIN as a hard error mid-frame and kill the session).
    let mut got = 0usize;
    while got < len {
        match s.read(&mut payload[got..]) {
            Ok(0) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "miner closed mid-frame",
                ))
            }
            Ok(n) => got += n,
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut => {}
            Err(e) => return Err(e),
        }
    }
    Ok(ReadOutcome::Frame(msg_type, payload))
}

fn serve_miner(mut s: TcpStream, shared: Arc<Shared>) -> std::io::Result<()> {
    s.set_read_timeout(Some(Duration::from_millis(250)))?;
    let mut channels: Vec<(u32, String)> = Vec::new();
    let mut seen_gen = 0u64;
    // (upstream request id, channel, sequence) awaiting a verdict.
    let mut pending: Vec<(u64, u32, u32)> = Vec::new();
    loop {
        match read_frame(&mut s)? {
            ReadOutcome::Frame(MT_SETUP_CONNECTION, _) => {
                // used_version u16 = 2, flags u32 = 0.
                let mut p = 2u16.to_le_bytes().to_vec();
                p.extend_from_slice(&w_u32(0));
                s.write_all(&frame(MT_SETUP_CONNECTION_SUCCESS, false, &p))?;
            }
            ReadOutcome::Frame(MT_OPEN_STANDARD, payload) => {
                if payload.len() < 4 {
                    continue;
                }
                let request_id =
                    u32::from_le_bytes(payload[0..4].try_into().unwrap());
                let (channel_id, en2, target_le) = {
                    let mut st = shared.state.lock().unwrap();
                    let channel_id = (channels.len() + 1) as u32;
                    let en2 = format!(
                        "{:0width$x}",
                        st.next_en2,
                        width = (st.en2_size * 2).max(2)
                    );
                    st.next_en2 += 1;
                    let mut t =
                        sv1_job_map::difficulty_to_target(st.difficulty);
                    t.reverse(); // wire targets are little-endian U256
                    (channel_id, en2, t)
                };
                let en2_bytes = unhex(&en2).unwrap_or_default();
                let mut p = w_u32(request_id);
                p.extend_from_slice(&w_u32(channel_id));
                p.extend_from_slice(&target_le);
                p.push(en2_bytes.len() as u8);
                p.extend_from_slice(&en2_bytes);
                s.write_all(&frame(MT_OPEN_STANDARD_SUCCESS, false, &p))?;
                channels.push((channel_id, en2));
                println!("bridge: miner channel {channel_id} open");
            }
            ReadOutcome::Frame(MT_SUBMIT_STANDARD, payload) => {
                if payload.len() != 24 {
                    continue;
                }
                let f: Vec<u32> = payload
                    .chunks_exact(4)
                    .map(|c| u32::from_le_bytes(c.try_into().unwrap()))
                    .collect();
                let (channel_id, seq, job_id, nonce, ntime) =
                    (f[0], f[1], f[2], f[3], f[4]);
                let verdict = {
                    let mut st = shared.state.lock().unwrap();
                    let ctx = st
                        .jobs
                        .get(&job_id)
                        .map(|c| (c.sv1_job_id.clone(), c.en2_hex.clone()));
                    match ctx {
                        Some((sv1_job_id, en2_hex)) => {
                            let id = st.next_submit_id;
                            st.next_submit_id += 1;
                            let submit_user = st.user.clone();
                            let sent = {
                                let mut w = shared.writer.lock().unwrap();
                                Sv1Client::submit_on(
                                    &mut w,
                                    id,
                                    &submit_user,
                                    &sv1_job_id,
                                    &en2_hex,
                                    &format!("{ntime:08x}"),
                                    &format!("{nonce:08x}"),
                                )
                            };
                            match sent {
                                Ok(()) => {
                                    pending.push((id, channel_id, seq));
                                    None
                                }
                                Err(e) => {
                                    eprintln!("bridge: upstream submit: {e}");
                                    Some(false)
                                }
                            }
                        }
                        None => Some(false),
                    }
                };
                if let Some(ok) = verdict {
                    send_verdict(&mut s, channel_id, seq, ok)?;
                }
            }
            ReadOutcome::Frame(_, _) => {}
            ReadOutcome::Idle => {}
        }

        // Fan out when the generation moved.
        let mut st = shared.state.lock().unwrap();
        if st.generation != seen_gen && st.job.is_some() && !channels.is_empty()
        {
            seen_gen = st.generation;
            let difficulty = st.difficulty;
            for (channel_id, en2) in channels.clone() {
                let Some(root) = st.job.as_ref().and_then(|j| {
                    unhex(&en2).and_then(|e| j.merkle_root_for(&e))
                }) else {
                    continue;
                };
                let (sv1_job_id, ntime, version, nbits, prev) = {
                    let j = st.job.as_ref().unwrap();
                    (
                        j.sv1.job_id.clone(),
                        u32::from_str_radix(&j.sv1.ntime, 16).unwrap_or(0),
                        u32::from_str_radix(&j.sv1.version, 16).unwrap_or(2),
                        u32::from_str_radix(&j.sv1.nbits, 16).unwrap_or(0),
                        sv1_job_map::prevhash_to_internal(&j.sv1.prevhash)
                            .unwrap_or([0u8; 32]),
                    )
                };
                let job_id = st.next_job_id;
                st.next_job_id += 1;
                st.jobs.insert(
                    job_id,
                    JobCtx {
                        sv1_job_id,
                        en2_hex: en2,
                    },
                );
                // NewMiningJob: channel_id | job_id |
                // min_ntime Sv2Option<u32> | version | merkle_root.
                let mut p = w_u32(channel_id);
                p.extend_from_slice(&w_u32(job_id));
                p.push(1);
                p.extend_from_slice(&w_u32(ntime));
                p.extend_from_slice(&w_u32(version));
                p.extend_from_slice(&root);
                s.write_all(&frame(MT_NEW_MINING_JOB, true, &p))?;
                // SetNewPrevHash: channel_id | job_id | prev_hash |
                // min_ntime | nbits.
                let mut q = w_u32(channel_id);
                q.extend_from_slice(&w_u32(job_id));
                q.extend_from_slice(&prev);
                q.extend_from_slice(&w_u32(ntime));
                q.extend_from_slice(&w_u32(nbits));
                s.write_all(&frame(MT_SET_NEW_PREV_HASH, true, &q))?;
                let mut t = sv1_job_map::difficulty_to_target(difficulty);
                t.reverse();
                let mut r = w_u32(channel_id);
                r.extend_from_slice(&t);
                s.write_all(&frame(MT_SET_TARGET, true, &r))?;
            }
        }
        // Verdicts for pending submits.
        let mut resolved = Vec::new();
        pending.retain(|(upid, channel_id, seq)| {
            match st.submit_results.remove(upid) {
                Some(ok) => {
                    resolved.push((*channel_id, *seq, ok));
                    false
                }
                None => true,
            }
        });
        drop(st);
        for (channel_id, seq, ok) in resolved {
            send_verdict(&mut s, channel_id, seq, ok)?;
        }
    }
}

fn send_verdict(
    s: &mut TcpStream,
    channel_id: u32,
    seq: u32,
    ok: bool,
) -> std::io::Result<()> {
    if ok {
        let mut p = w_u32(channel_id);
        p.extend_from_slice(&w_u32(seq));
        p.extend_from_slice(&w_u32(1));
        p.extend_from_slice(&w_u32(0));
        s.write_all(&frame(MT_SUBMIT_SUCCESS, true, &p))
    } else {
        let mut p = w_u32(channel_id);
        p.extend_from_slice(&w_u32(seq));
        let code = b"rejected-by-upstream";
        p.push(code.len() as u8);
        p.extend_from_slice(code);
        p.push(0); // no error details
        s.write_all(&frame(MT_SUBMIT_ERROR, true, &p))
    }
}
