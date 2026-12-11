//! sv2-sv1-bridge — serve our SV2 miners from a public Stratum V1
//! pool: upstream subscribe/authorize + job translation + share
//! forwarding (src/sv2_downstream.rs).
//!
//!   sv2-sv1-bridge <host> <port> <user> [pass] [listen-port]
//!
//! Example (testnet5's public pool; user = any tb1 address):
//!
//!   sv2-sv1-bridge stratum.testnet5.com 3333 tb1q... x 34255
//!
//! Then point cpu_miner_sv2's server_addr at 127.0.0.1:34255.

use gnostr_pool_ffi::sv2_downstream;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 3 {
        eprintln!(
            "usage: sv2-sv1-bridge <host> <port> <user> [pass] \
             [listen-port]"
        );
        std::process::exit(2);
    }
    let host = &args[0];
    let port: u16 = args[1].parse().expect("port");
    let user = &args[2];
    let pass = args.get(3).map(String::as_str).unwrap_or("x");
    let listen: u16 = args.get(4).and_then(|s| s.parse().ok()).unwrap_or(34255);
    println!(
        "sv2-sv1-bridge: upstream {host}:{port} as {user}, \
         downstream 127.0.0.1:{listen}"
    );
    if let Err(e) = sv2_downstream::run(host, port, user, pass, listen) {
        eprintln!("bridge: {e}");
        std::process::exit(1);
    }
}
