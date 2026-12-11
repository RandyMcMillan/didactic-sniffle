//! sv1-probe — connect to a public Stratum V1 pool, subscribe,
//! authorize, and report the session (extranonce, difficulty, every
//! job) for a bounded time. The upstream half of the SV2→SV1 bridge
//! (src/sv1_upstream.rs) exercised live; no shares are submitted.
//!
//!   sv1-probe <host> <port> <user> [pass] [seconds]
//!
//! Example (testnet5's public pool; user = any tb1 address):
//!
//!   sv1-probe stratum.testnet5.com 3333 tb1q... x 60

use gnostr_pool_ffi::sv1_upstream::{Sv1Client, Sv1Event};
use std::time::{Duration, Instant};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 3 {
        eprintln!("usage: sv1-probe <host> <port> <user> [pass] [seconds]");
        std::process::exit(2);
    }
    let host = &args[0];
    let port: u16 = args[1].parse().expect("port");
    let user = &args[2];
    let pass = args.get(3).map(String::as_str).unwrap_or("x");
    let secs: u64 = args.get(4).and_then(|s| s.parse().ok()).unwrap_or(60);

    println!("sv1-probe: {host}:{port} as {user} for {secs}s");
    let mut c = Sv1Client::connect(host, port, Duration::from_secs(15))
        .unwrap_or_else(|e| {
            eprintln!("connect {host}:{port}: {e}");
            std::process::exit(1);
        });
    c.subscribe("gnostr-pool-sv1-probe/0.1")
        .expect("subscribe sent");
    c.authorize(user, pass).expect("authorize sent");

    let deadline = Instant::now() + Duration::from_secs(secs);
    let mut jobs = 0u64;
    while Instant::now() < deadline {
        match c.next_event() {
            Ok(Sv1Event::Subscribed(_, en1, en2)) => {
                println!(
                    "subscribed: extranonce1={en1} extranonce2_size={en2}"
                );
            }
            Ok(Sv1Event::BoolResult(_, ok)) => {
                println!("authorized: {ok}");
                if !ok {
                    std::process::exit(1);
                }
            }
            Ok(Sv1Event::SetDifficulty(d)) => {
                println!("difficulty: {d}");
            }
            Ok(Sv1Event::Notify(j)) => {
                jobs += 1;
                println!(
                    "job {jobs}: id={} prevhash={} nbits={} ntime={} \
                     branches={} clean={}",
                    j.job_id,
                    j.prevhash,
                    j.nbits,
                    j.ntime,
                    j.merkle_branches.len(),
                    j.clean_jobs
                );
            }
            Ok(Sv1Event::Other(m, p)) => {
                println!("push {m}: {p}");
            }
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut => {}
            Err(e) => {
                eprintln!("read: {e}");
                std::process::exit(1);
            }
        }
    }
    println!("done: {jobs} job(s) in {secs}s");
}
