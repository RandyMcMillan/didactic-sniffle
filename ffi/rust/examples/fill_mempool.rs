//! Mempool filler for the gnostr-pool regtest demo: draw a fresh address
//! from the miner's HD wallet, send it a random amount, repeat until Ctrl+C
//! or the spendable balance runs out. Fees come out of the sent amount
//! (subtractfeefromamount), so the loop never dies on a fee shortfall — the
//! outputs just shrink as the balance drains.
//!
//! Talks to the node through `bitcoin-cli` (no extra dependencies); expects
//! the node/wallet layout created by run-bitcoin-miner.sh.
//!
//!   cargo run --example fill_mempool
//!   cargo run --example fill_mempool -- --sleep 0.2 --max 0.01

use clap::Parser;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Parser)]
#[command(about = "Fill the regtest mempool with random-amount self-sends")]
struct Args {
    /// Seconds between sends (decimals allowed; the pool mines several
    /// regtest blocks per second, so sub-second builds a visible backlog).
    #[arg(long, default_value = "0")]
    sleep: f64,
    /// Minimum send amount in BTC.
    #[arg(long, default_value = "0.00001")]
    min: f64,
    /// Maximum send amount in BTC.
    #[arg(long, default_value = "0.005")]
    max: f64,
    /// Wallet to spend from.
    #[arg(long, default_value = "miner-hd")]
    wallet: String,
    /// Path to bitcoin.conf (defaults to ../bitcoin.conf next to this crate).
    #[arg(long)]
    conf: Option<String>,
    /// Node datadir (defaults to ../data next to this crate).
    #[arg(long)]
    datadir: Option<String>,
}

struct Cli {
    base: Vec<String>,
    wallet_args: Vec<String>,
}

impl Cli {
    fn new(conf: &str, datadir: &str, wallet: &str) -> Self {
        let base = vec![
            "bitcoin-cli".to_string(),
            format!("-conf={conf}"),
            format!("-datadir={datadir}"),
        ];
        let mut wallet_args = base.clone();
        wallet_args.push(format!("-rpcwallet={wallet}"));
        Cli { base, wallet_args }
    }

    fn run(&self, wallet: bool, args: &[&str]) -> Result<String, String> {
        let argv = if wallet { &self.wallet_args } else { &self.base };
        let out = Command::new(&argv[0])
            .args(&argv[1..])
            .args(args)
            .output()
            .map_err(|e| format!("bitcoin-cli spawn failed: {e}"))?;
        if !out.status.success() {
            return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    fn balance(&self) -> Result<f64, String> {
        self.run(true, &["getbalance"])?
            .parse()
            .map_err(|e| format!("bad getbalance output: {e}"))
    }

    fn mempool_size(&self) -> Option<u64> {
        let info = self.run(false, &["getmempoolinfo"]).ok()?;
        let v: serde_json::Value = serde_json::from_str(&info).ok()?;
        v["size"].as_u64()
    }
}

/// xorshift64 seeded from the clock — demo-grade randomness, no rand crate.
struct Rng(u64);

impl Rng {
    fn new() -> Self {
        let seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x9e3779b97f4a7c15);
        Rng(seed | 1)
    }

    fn next_f64(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
}

fn fmt_btc(v: f64) -> String {
    format!("{v:.8}")
}

fn main() {
    let args = Args::parse();
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let conf = args
        .conf
        .unwrap_or_else(|| root.join("bitcoin.conf").display().to_string());
    let datadir = args
        .datadir
        .unwrap_or_else(|| root.join("data").display().to_string());
    let cli = Cli::new(&conf, &datadir, &args.wallet);

    let running = Arc::new(AtomicBool::new(true));
    let r = running.clone();
    ctrlc::set_handler(move || r.store(false, Ordering::SeqCst))
        .expect("failed to install Ctrl+C handler");

    if let Err(e) = cli.balance() {
        eprintln!(
            "error: wallet '{}' not available on {datadir} (is the node up?): {e}",
            args.wallet
        );
        std::process::exit(1);
    }
    println!(
        "filling mempool from wallet '{}' (random {}..{} BTC per send)",
        args.wallet,
        fmt_btc(args.min),
        fmt_btc(args.max)
    );
    println!("Ctrl+C to stop.");

    let mut rng = Rng::new();
    let mut n: u64 = 0;
    while running.load(Ordering::SeqCst) {
        let bal = match cli.balance() {
            Ok(b) => b,
            Err(e) => {
                eprintln!("balance query failed: {e}");
                std::process::exit(1);
            }
        };
        // Stop when the balance cannot cover even a minimum send + fee.
        if bal <= args.min * 2.0 {
            println!("balance {bal:.8} BTC exhausted after {n} send(s).");
            break;
        }
        let addr = match cli.run(true, &["getnewaddress"]) {
            Ok(a) => a,
            Err(_) => {
                std::thread::sleep(Duration::from_secs(1));
                continue;
            }
        };
        // Uniform random amount in [min, max], capped at half the balance.
        let amt = (args.min + rng.next_f64() * (args.max - args.min)).min(bal / 2.0);
        let amt_str = fmt_btc(amt);
        let txid = cli.run(
            true,
            &[
                "-named",
                "sendtoaddress",
                &format!("address={addr}"),
                &format!("amount={amt_str}"),
                "subtractfeefromamount=true",
            ],
        );
        match txid {
            Ok(t) if t.len() == 64 && t.chars().all(|c| c.is_ascii_hexdigit()) => {
                n += 1;
                let mp = cli.mempool_size().map(|s| s.to_string()).unwrap_or("?".into());
                println!(
                    "#{n:<5} {amt_str} BTC -> {addr}  txid {}…  mempool {mp}",
                    &t[..12]
                );
            }
            other => {
                let msg = other.unwrap_or_else(|e| e);
                eprintln!("send failed: {msg}");
                eprintln!("stopping after {n} send(s).");
                std::process::exit(1);
            }
        }
        if args.sleep > 0.0 {
            std::thread::sleep(Duration::from_secs_f64(args.sleep));
        }
    }
    println!("stopped after {n} send(s).");
}
