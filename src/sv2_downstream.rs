//! SV2 downstream server — the miner-facing half of the SV2→SV1
//! bridge. cpu_miner_sv2's client ALWAYS runs the Noise NX handshake
//! (auth_pk=None skips responder authentication only — the session is
//! encrypted either way; there is no plaintext mode), so this server
//! answers as the Responder under a per-process throwaway authority
//! keypair and carries every frame over the encrypted transport. The
//! bridge feeds the miner fixed-merkle-root standard jobs translated
//! from the upstream SV1 pool's `mining.notify` (src/sv1_upstream.rs)
//! and forwards its shares as `mining.submit`. The upstream pool
//! validates PoW — the bridge's accept is bookkeeping, not consensus.
//!
//! Wire notes, pinned to the stratum-core rev in Cargo.lock
//! (gnostr-org fork e4db109): the NX handshake is the initiator's
//! 64-byte ellswift ephemeral, answered by the responder's 234-byte
//! act (ephemeral ‖ encrypted static ‖ encrypted certificate); after
//! the transport split, each frame's 6-byte plaintext header and each
//! ≤4096-byte payload chunk is AEAD-sealed separately (16-byte MAC
//! each — a 22-byte encrypted header leads every frame). The codec's
//! Handshake/Transport state machine enforces the step order and
//! consumes the decrypt state on error (a failed open desyncs the
//! nonce stream; the session must die). The fixed-root job model
//! bakes each channel's extranonce2 INTO the coinbase, so every
//! (notify, channel) pair gets its own merkle root and bridge job_id,
//! mapped back to the SV1 job on submit. U256 targets ride the wire
//! little-endian; prev_hash and merkle roots are the internal
//! (sha256d output) byte order.

use crate::sv1_job_map;
use crate::sv1_upstream::{Sv1Client, Sv1Event, Sv1Job};
use codec_sv2::{
    Decoded, Decrypted, Handshake, NoiseDecoder, NoiseEncoder,
    TransportDecryptState, TransportEncryptState,
};
use framing_sv2::framing::SerializedFrame;
use noise_sv2::{Responder, ELLSWIFT_ENCODING_SIZE};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const MT_SETUP_CONNECTION: u8 = 0x00;
const MT_SETUP_CONNECTION_SUCCESS: u8 = 0x01;
const MT_OPEN_STANDARD: u8 = 0x10;
const MT_OPEN_STANDARD_SUCCESS: u8 = 0x11;
const MT_NEW_MINING_JOB: u8 = 0x15;
const MT_SUBMIT_STANDARD: u8 = 0x1a;
const MT_SUBMIT_SUCCESS: u8 = 0x1c;
const MT_SUBMIT_ERROR: u8 = 0x1d;
const MT_SET_NEW_PREV_HASH: u8 = 0x20;
const MT_SET_TARGET: u8 = 0x21;

/// How long the responder certificate the handshake signs stays
/// valid. Miners connect unauthenticated (auth_pk=None), so nothing
/// checks it beyond structure; one year keeps logs boring.
const AUTHORITY_CERT_VALIDITY: Duration = Duration::from_secs(31_536_000);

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

/// The bridge's SV2 authority identity: one throwaway keypair per
/// process, generated at startup and shared by every miner session
/// (each session still gets fresh ephemeral + static keys from its
/// own Responder). Raw bytes, not secp256k1 types, so the root
/// crate's secp256k1 0.28 never meets noise_sv2's newer one.
pub struct Authority {
    pubkey: [u8; 32],
    secret: [u8; 32],
}

fn generate_authority() -> Authority {
    let secp = secp256k1::Secp256k1::new();
    let kp = secp256k1::Keypair::new(&secp, &mut rand::thread_rng());
    Authority {
        pubkey: kp.x_only_public_key().0.serialize(),
        secret: kp.secret_key().secret_bytes(),
    }
}

fn proto_err(what: &str, e: impl std::fmt::Debug) -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        format!("{what}: {e:?}"),
    )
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
    authority: Authority,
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
    let authority = generate_authority();
    println!("bridge: SV2 authority pubkey {}", hex_of(&authority.pubkey));
    let shared = Arc::new(Shared {
        authority,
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

fn hex_of(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// The PLAINTEXT inner frame — the AEAD plaintext the codec seals for
/// transport. Header per framing_sv2::header::Header: extension_type
/// u16 LE (bit 15 = channel_msg), msg_type u8, payload length u24 LE.
fn frame(msg_type: u8, channel_bit: bool, payload: &[u8]) -> Vec<u8> {
    let ext: u16 = if channel_bit { 0x8000 } else { 0x0000 };
    let mut out = Vec::with_capacity(6 + payload.len());
    out.extend_from_slice(&ext.to_le_bytes());
    out.push(msg_type);
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes()[..3]);
    out.extend_from_slice(payload);
    out
}

fn w_u32(v: u32) -> Vec<u8> {
    v.to_le_bytes().to_vec()
}

/// One decrypted message, or an idle tick.
enum Msg {
    Frame(u8, Vec<u8>),
    Idle,
}

enum ChunkRead {
    Filled,
    Idle,
}

/// Read exactly `n` bytes from the miner and hand them to the decoder
/// (whose writable window is exactly `n` after an Incomplete(n)). A
/// read timeout BEFORE the first byte is an idle tick; once a chunk
/// has started, timeouts are ridden out — a partial chunk can never
/// be skipped without desyncing the cipher's nonce stream.
fn read_chunk(
    s: &mut TcpStream,
    n: usize,
    decoder: &mut NoiseDecoder,
) -> std::io::Result<ChunkRead> {
    let mut buf = vec![0u8; n];
    let mut got = 0usize;
    while got < n {
        match s.read(&mut buf[got..]) {
            Ok(0) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "miner closed",
                ));
            }
            Ok(m) => got += m,
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                if got == 0 {
                    return Ok(ChunkRead::Idle);
                }
            }
            Err(e) => return Err(e),
        }
    }
    let w = decoder.writable();
    if w.len() != n {
        return Err(proto_err(
            "decoder window",
            format!("wanted {n}, window {}", w.len()),
        ));
    }
    w.copy_from_slice(&buf);
    Ok(ChunkRead::Filled)
}

/// The Noise NX responder handshake: read the initiator's 64-byte
/// ellswift hello, answer with our act (the codec's Handshake state
/// machine enforces the step order), and split the resulting
/// transport ciphers. Handshake reads never idle-tick — the miner may
/// take arbitrarily long to say hello.
fn handshake(
    s: &mut TcpStream,
    authority: &Authority,
) -> std::io::Result<(
    NoiseEncoder,
    TransportEncryptState,
    NoiseDecoder,
    TransportDecryptState,
)> {
    let responder = Responder::from_authority_kp(
        &authority.pubkey,
        &authority.secret,
        AUTHORITY_CERT_VALIDITY,
    )
    .map_err(|e| proto_err("authority key", e))?;
    let hs = Handshake::responder(responder);
    let mut decoder = NoiseDecoder::new();
    let mut encoder = NoiseEncoder::new();
    loop {
        match decoder.next_handshake_frame::<Responder>() {
            Ok(Decoded::Frame(msg)) => {
                let hello: [u8; ELLSWIFT_ENCODING_SIZE] =
                    msg.payload().try_into().map_err(|_| {
                        proto_err("handshake hello size", msg.payload().len())
                    })?;
                let (reply, transport) = hs
                    .step_1(hello)
                    .map_err(|e| proto_err("handshake step_1", e))?;
                let out = encoder.encode_handshake(reply);
                s.write_all(out.as_ref())?;
                let (enc, dec) = transport.split();
                return Ok((encoder, enc, decoder, dec));
            }
            Ok(Decoded::Incomplete(0)) => continue,
            Ok(Decoded::Incomplete(n)) => {
                while matches!(read_chunk(s, n, &mut decoder)?, ChunkRead::Idle)
                {
                }
            }
            Err(e) => return Err(proto_err("handshake decode", e)),
        }
    }
}

/// One decrypted transport message, or an idle tick. The decrypt
/// state rides in and out of the codec per round; on error the codec
/// consumes it by design (a failed AEAD open desyncs the nonce
/// stream), so an Err here kills the session. `at_boundary` tracks
/// whether the decoder sits between complete frames: only there is a
/// read timeout an idle tick, never mid-frame.
fn next_message(
    s: &mut TcpStream,
    decoder: &mut NoiseDecoder,
    dec: &mut Option<TransportDecryptState>,
    at_boundary: &mut bool,
) -> std::io::Result<Msg> {
    loop {
        let state = dec
            .take()
            .ok_or_else(|| proto_err("decrypt state", "consumed"))?;
        match decoder.next_transport_frame(state) {
            Ok(Decrypted::Frame(mut f, st)) => {
                *dec = Some(st);
                *at_boundary = true;
                return Ok(Msg::Frame(
                    f.header().msg_type(),
                    f.payload().to_vec(),
                ));
            }
            Ok(Decrypted::Incomplete(0, st)) => {
                // Bytes for the next frame are already buffered; call
                // again without reading.
                *dec = Some(st);
            }
            Ok(Decrypted::Incomplete(n, st)) => {
                *dec = Some(st);
                match read_chunk(s, n, decoder)? {
                    ChunkRead::Filled => *at_boundary = false,
                    ChunkRead::Idle => {
                        if *at_boundary {
                            return Ok(Msg::Idle);
                        }
                    }
                }
            }
            Err(e) => return Err(proto_err("transport decode", e)),
        }
    }
}

/// Encrypt and send one message: the plaintext 6-byte-header frame is
/// the AEAD plaintext; the codec seals the header and each payload
/// chunk separately.
fn send_frame(
    s: &mut TcpStream,
    encoder: &mut NoiseEncoder,
    enc: &mut TransportEncryptState,
    msg_type: u8,
    channel_bit: bool,
    payload: &[u8],
) -> std::io::Result<()> {
    let plain = frame(msg_type, channel_bit, payload);
    let sf = SerializedFrame::<Vec<u8>>::from_bytes(plain)
        .map_err(|e| proto_err("frame build", e))?;
    let out = encoder
        .encode_transport(sf, enc)
        .map_err(|e| proto_err("frame encrypt", e))?;
    s.write_all(out.as_ref())
}

/// A miner channel this session has opened, with the per-channel
/// fan-out cursors: the last prevhash announced (a job on a new tip
/// goes out as a future job + SetNewPrevHash pair; a job on the SAME
/// tip carries min_ntime immediately and needs no SetNewPrevHash) and
/// the last difficulty sent (SetTarget only on change).
struct MinerChannel {
    id: u32,
    en2: String,
    last_prev: Option<[u8; 32]>,
    last_diff: Option<u64>,
}

fn serve_miner(mut s: TcpStream, shared: Arc<Shared>) -> std::io::Result<()> {
    s.set_read_timeout(Some(Duration::from_millis(250)))?;
    let (mut encoder, mut enc, mut decoder, dec) =
        handshake(&mut s, &shared.authority)?;
    let mut dec = Some(dec);
    let mut at_boundary = true;
    println!("bridge: miner handshake complete (noise NX)");
    let mut channels: Vec<MinerChannel> = Vec::new();
    let mut seen_gen = 0u64;
    // (upstream request id, channel, sequence) awaiting a verdict.
    let mut pending: Vec<(u64, u32, u32)> = Vec::new();
    loop {
        match next_message(&mut s, &mut decoder, &mut dec, &mut at_boundary)? {
            Msg::Frame(MT_SETUP_CONNECTION, _) => {
                // used_version u16 = 2, flags u32 = 0.
                let mut p = 2u16.to_le_bytes().to_vec();
                p.extend_from_slice(&w_u32(0));
                send_frame(
                    &mut s,
                    &mut encoder,
                    &mut enc,
                    MT_SETUP_CONNECTION_SUCCESS,
                    false,
                    &p,
                )?;
            }
            Msg::Frame(MT_OPEN_STANDARD, payload) => {
                if payload.len() < 4 {
                    continue;
                }
                let request_id =
                    u32::from_le_bytes(payload[0..4].try_into().unwrap());
                let (channel_id, en2, target_le, prefix) = {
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
                                 // extranonce_prefix is the FULL extranonce baked
                                 // into this channel's coinbases (en1 ‖ en2) — the
                                 // miner's standard channel reads its
                                 // full_extranonce_size from its length.
                    let mut prefix = st.en1.clone();
                    prefix.extend_from_slice(&unhex(&en2).unwrap_or_default());
                    (channel_id, en2, t, prefix)
                };
                // OpenStandardMiningChannelSuccess: request_id |
                // channel_id | target U256 | extranonce_prefix B032 |
                // group_channel_id. One group per channel; group ids
                // live at +1_000_000 because the miner rejects a group
                // id equal to any channel id (spec 5.2.3 namespace).
                let group_channel_id = channel_id + 1_000_000;
                let mut p = w_u32(request_id);
                p.extend_from_slice(&w_u32(channel_id));
                p.extend_from_slice(&target_le);
                p.push(prefix.len() as u8);
                p.extend_from_slice(&prefix);
                p.extend_from_slice(&w_u32(group_channel_id));
                send_frame(
                    &mut s,
                    &mut encoder,
                    &mut enc,
                    MT_OPEN_STANDARD_SUCCESS,
                    false,
                    &p,
                )?;
                channels.push(MinerChannel {
                    id: channel_id,
                    en2,
                    last_prev: None,
                    last_diff: None,
                });
                println!("bridge: miner channel {channel_id} open");
            }
            Msg::Frame(MT_SUBMIT_STANDARD, payload) => {
                // SubmitSharesStandard: channel_id | sequence_number |
                // job_id | nonce | ntime — 5 x u32.
                if payload.len() != 20 {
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
                    send_verdict(
                        &mut s,
                        &mut encoder,
                        &mut enc,
                        channel_id,
                        seq,
                        ok,
                    )?;
                }
            }
            Msg::Frame(mt, payload) => {
                eprintln!(
                    "bridge: ignoring message type {mt:#04x} \
                     ({} bytes)",
                    payload.len()
                );
            }
            Msg::Idle => {}
        }

        // Fan out when the generation moved.
        let mut st = shared.state.lock().unwrap();
        if st.generation != seen_gen && st.job.is_some() && !channels.is_empty()
        {
            seen_gen = st.generation;
            let difficulty = st.difficulty;
            for ch in channels.iter_mut() {
                let Some(root) = st.job.as_ref().and_then(|j| {
                    unhex(&ch.en2).and_then(|e| j.merkle_root_for(&e))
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
                        en2_hex: ch.en2.clone(),
                    },
                );
                // NewMiningJob: channel_id | job_id |
                // min_ntime Sv2Option<u32> | version | merkle_root.
                // A job on a NEW tip goes out as a future job
                // (min_ntime None) activated by the SetNewPrevHash
                // that follows — the miner's mining task panics if a
                // job activates before any chain tip exists. A job on
                // an already-announced tip carries min_ntime Some and
                // needs no SetNewPrevHash.
                let new_tip = ch.last_prev != Some(prev);
                let mut p = w_u32(ch.id);
                p.extend_from_slice(&w_u32(job_id));
                if new_tip {
                    p.push(0);
                } else {
                    p.push(1);
                    p.extend_from_slice(&w_u32(ntime));
                }
                p.extend_from_slice(&w_u32(version));
                p.extend_from_slice(&root);
                send_frame(
                    &mut s,
                    &mut encoder,
                    &mut enc,
                    MT_NEW_MINING_JOB,
                    true,
                    &p,
                )?;
                if new_tip {
                    // SetNewPrevHash: channel_id | job_id | prev_hash |
                    // min_ntime | nbits.
                    let mut q = w_u32(ch.id);
                    q.extend_from_slice(&w_u32(job_id));
                    q.extend_from_slice(&prev);
                    q.extend_from_slice(&w_u32(ntime));
                    q.extend_from_slice(&w_u32(nbits));
                    send_frame(
                        &mut s,
                        &mut encoder,
                        &mut enc,
                        MT_SET_NEW_PREV_HASH,
                        true,
                        &q,
                    )?;
                    ch.last_prev = Some(prev);
                }
                // SetTarget only when the difficulty moved.
                if ch.last_diff != Some(difficulty.to_bits()) {
                    let mut t = sv1_job_map::difficulty_to_target(difficulty);
                    t.reverse();
                    let mut r = w_u32(ch.id);
                    r.extend_from_slice(&t);
                    send_frame(
                        &mut s,
                        &mut encoder,
                        &mut enc,
                        MT_SET_TARGET,
                        true,
                        &r,
                    )?;
                    ch.last_diff = Some(difficulty.to_bits());
                }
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
            send_verdict(&mut s, &mut encoder, &mut enc, channel_id, seq, ok)?;
        }
    }
}

fn send_verdict(
    s: &mut TcpStream,
    encoder: &mut NoiseEncoder,
    enc: &mut TransportEncryptState,
    channel_id: u32,
    seq: u32,
    ok: bool,
) -> std::io::Result<()> {
    if ok {
        // SubmitSharesSuccess: channel_id | last_sequence_number |
        // new_submits_accepted_count u32 | new_shares_sum u64.
        let mut p = w_u32(channel_id);
        p.extend_from_slice(&w_u32(seq));
        p.extend_from_slice(&w_u32(1));
        p.extend_from_slice(&0u64.to_le_bytes());
        send_frame(s, encoder, enc, MT_SUBMIT_SUCCESS, true, &p)
    } else {
        // SubmitSharesError: channel_id | sequence_number |
        // error_code Str0255 (u8 len + bytes) — nothing after it.
        let mut p = w_u32(channel_id);
        p.extend_from_slice(&w_u32(seq));
        let code = b"rejected-by-upstream";
        p.push(code.len() as u8);
        p.extend_from_slice(code);
        send_frame(s, encoder, enc, MT_SUBMIT_ERROR, true, &p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codec_sv2::InitiatorSent;
    use noise_sv2::{Initiator, INITIATOR_EXPECTED_HANDSHAKE_MESSAGE_SIZE};

    /// A Shared whose upstream writer goes nowhere (a loopback socket
    /// pair); the test never submits.
    fn test_shared() -> Arc<Shared> {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let dummy = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        Arc::new(Shared {
            authority: generate_authority(),
            state: Mutex::new(SharedState {
                user: "test".into(),
                en1: vec![1, 2, 3, 4],
                en2_size: 4,
                difficulty: 1.0,
                job: None,
                generation: 0,
                next_job_id: 1,
                jobs: HashMap::new(),
                next_en2: 0,
                next_submit_id: 1_000_000,
                submit_results: HashMap::new(),
            }),
            writer: Mutex::new(dummy),
        })
    }

    /// Read one handshake frame as the initiator (waiting on the
    /// responder's 234-byte act).
    fn read_handshake_reply(
        s: &mut TcpStream,
        decoder: &mut NoiseDecoder,
    ) -> [u8; INITIATOR_EXPECTED_HANDSHAKE_MESSAGE_SIZE] {
        loop {
            match decoder.next_handshake_frame::<InitiatorSent>() {
                Ok(Decoded::Frame(msg)) => {
                    return msg.payload().try_into().unwrap();
                }
                Ok(Decoded::Incomplete(0)) => continue,
                Ok(Decoded::Incomplete(n)) => {
                    let mut buf = vec![0u8; n];
                    s.read_exact(&mut buf).unwrap();
                    decoder.writable().copy_from_slice(&buf);
                }
                Err(e) => panic!("handshake decode: {e:?}"),
            }
        }
    }

    /// Read one transport frame (test client side; 5s socket timeout,
    /// so no idle handling — a timeout is a failure).
    fn read_transport(
        s: &mut TcpStream,
        decoder: &mut NoiseDecoder,
        dec: &mut Option<TransportDecryptState>,
    ) -> (u8, Vec<u8>) {
        loop {
            let state = dec.take().unwrap();
            match decoder.next_transport_frame(state) {
                Ok(Decrypted::Frame(mut f, st)) => {
                    *dec = Some(st);
                    return (f.header().msg_type(), f.payload().to_vec());
                }
                Ok(Decrypted::Incomplete(0, st)) => *dec = Some(st),
                Ok(Decrypted::Incomplete(n, st)) => {
                    *dec = Some(st);
                    let mut buf = vec![0u8; n];
                    s.read_exact(&mut buf).unwrap();
                    decoder.writable().copy_from_slice(&buf);
                }
                Err(e) => panic!("transport decode: {e:?}"),
            }
        }
    }

    /// The full downstream transport, hermetic: a real Noise NX
    /// initiator (without_pk — exactly cpu_miner_sv2's auth_pk=None
    /// mode) against serve_miner, then SetupConnection and
    /// OpenStandardMiningChannel round trips over the encrypted
    /// transport.
    #[test]
    fn noise_handshake_and_first_messages_round_trip() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let shared = test_shared();
        let server = std::thread::spawn(move || {
            let (s, _) = listener.accept().unwrap();
            serve_miner(s, shared)
        });

        let mut s = TcpStream::connect(addr).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut encoder = NoiseEncoder::new();
        let mut decoder = NoiseDecoder::new();

        // Handshake: hello out, act in, transport ciphers split.
        let initiator = Initiator::without_pk().unwrap();
        let (hello, hs) = Handshake::initiator(initiator).step_0().unwrap();
        let hello = encoder.encode_handshake(hello);
        s.write_all(hello.as_ref()).unwrap();
        let reply = read_handshake_reply(&mut s, &mut decoder);
        let (mut enc, mut dec) = hs.step_2(reply).unwrap().split();
        let mut dec = Some(dec);

        // SetupConnection -> Success (used_version 2).
        let mut p = 2u16.to_le_bytes().to_vec();
        p.extend_from_slice(&w_u32(0));
        let sf = SerializedFrame::<Vec<u8>>::from_bytes(frame(
            MT_SETUP_CONNECTION,
            false,
            &p,
        ))
        .unwrap();
        let out = encoder.encode_transport(sf, &mut enc).unwrap();
        s.write_all(out.as_ref()).unwrap();
        let (mt, payload) = read_transport(&mut s, &mut decoder, &mut dec);
        assert_eq!(mt, MT_SETUP_CONNECTION_SUCCESS);
        assert_eq!(&payload[..2], &2u16.to_le_bytes());

        // OpenStandardMiningChannel -> Success echoes the request id
        // and carries channel_id, target, and the en2 prefix.
        let p = w_u32(7);
        let sf = SerializedFrame::<Vec<u8>>::from_bytes(frame(
            MT_OPEN_STANDARD,
            false,
            &p,
        ))
        .unwrap();
        let out = encoder.encode_transport(sf, &mut enc).unwrap();
        s.write_all(out.as_ref()).unwrap();
        let (mt, payload) = read_transport(&mut s, &mut decoder, &mut dec);
        assert_eq!(mt, MT_OPEN_STANDARD_SUCCESS);
        assert_eq!(&payload[..4], &7u32.to_le_bytes());
        assert_eq!(&payload[4..8], &1u32.to_le_bytes());
        // extranonce_prefix = en1(4) ‖ en2(4) as B032, then the group
        // id at +1_000_000 (test en1 = [1,2,3,4], first en2 = 0).
        assert_eq!(payload.len(), 4 + 4 + 32 + 1 + 8 + 4);
        assert_eq!(payload[40], 8);
        assert_eq!(&payload[41..49], &[1, 2, 3, 4, 0, 0, 0, 0]);
        assert_eq!(&payload[49..53], &1_000_001u32.to_le_bytes());

        // Dropping the socket ends the session with an EOF error.
        drop(s);
        let err = server.join().unwrap().unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::UnexpectedEof);
    }
}
