//! Mempool filler for the gnostr-pool regtest demo: draw a fresh address
//! from the miner's HD wallet, send it a random amount, repeat until Ctrl+C
//! or the spendable balance runs out. Fees come out of the sent amount
//! (subtractfeefromamount), so the loop never dies on a fee shortfall — the
//! outputs just shrink as the balance drains.
//!
//! Talks to the node through `bitcoin-cli` (no extra dependencies); expects
//! the node/wallet layout created by the gnostr-pool orchestrator
//! (`src/main.rs` in this crate).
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
    /// Node datadir (created if missing).
    #[arg(long, default_value = "./data")]
    datadir: String,
}

/// Node RPC settings — hardcoded defaults (no conf file) so every checkout on
/// every machine speaks to the node identically. `./bitcoin.toml` (or
/// <crate>/bitcoin.toml) overrides individual values.
const RPC_USER: &str = "pleb";
const RPC_PASSWORD: &str = "pleb";
const RPC_PORT: u16 = 18443;

/// Effective RPC settings: the const defaults with any bitcoin.toml overrides.
fn rpc_args() -> Vec<String> {
    let mut user = RPC_USER.to_string();
    let mut pass = RPC_PASSWORD.to_string();
    let mut port = RPC_PORT;
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    for path in [
        std::path::PathBuf::from("./bitcoin.toml"),
        root.join("bitcoin.toml"),
    ] {
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        for line in text.lines() {
            let line = line.split('#').next().unwrap_or("").trim();
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let v = v.trim().trim_matches('"');
            match k.trim() {
                "rpcuser" => user = v.to_string(),
                "rpcpassword" => pass = v.to_string(),
                "rpcport" => port = v.parse().unwrap_or(port),
                _ => {}
            }
        }
        break;
    }
    vec![
        "-regtest".to_string(),
        format!("-rpcuser={user}"),
        format!("-rpcpassword={pass}"),
        format!("-rpcport={port}"),
    ]
}

struct Cli {
    base: Vec<String>,
    wallet_args: Vec<String>,
}

impl Cli {
    fn new(datadir: &str, wallet: &str) -> Self {
        let mut base = vec!["bitcoin-cli".to_string()];
        base.extend(rpc_args());
        base.push(format!("-datadir={datadir}"));
        let mut wallet_args = base.clone();
        wallet_args.push(format!("-rpcwallet={wallet}"));
        Cli { base, wallet_args }
    }

    fn run(&self, wallet: bool, args: &[&str]) -> Result<String, String> {
        let argv = if wallet {
            &self.wallet_args
        } else {
            &self.base
        };
        Self::exec(argv, args)
    }

    /// Run against a different wallet than the one this Cli was built for
    /// (e.g. the bootstrap 'miner' wallet acting as a funding donor).
    fn run_wallet(
        &self,
        wallet: &str,
        args: &[&str],
    ) -> Result<String, String> {
        let mut argv = self.base.clone();
        argv.push(format!("-rpcwallet={wallet}"));
        Self::exec(&argv, args)
    }

    fn exec(argv: &[String], args: &[&str]) -> Result<String, String> {
        let out = Command::new(&argv[0])
            .args(&argv[1..])
            .args(args)
            .output()
            .map_err(|e| format!("bitcoin-cli spawn failed: {e}"))?;
        if !out.status.success() {
            return Err(String::from_utf8_lossy(&out.stderr)
                .trim()
                .to_string());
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

// The deterministic demo wallet the orchestrator bootstraps (well-known
// BIP39 test mnemonic, BIP44 account m/44'/1'/0'). Demo/test only — never
// real funds. Kept identical to the gnostr-pool orchestrator (src/main.rs)
// so every run on every machine pays the same keys.
const HD_ROOT_XPRV: &str = "tprv8hJX9z3mbffPbh5VZC3GpSP7sDdY7c7NDP4UbPVzph1wbPMMzPxaDbqGF8WxszWdyJFGGamtL4ZFJmcNcw9BiKz7igFuDzh2RM41u5prwUq";

/// Resolve a descriptor's checksum through the node.
fn hd_desc(cli: &Cli, body: &str) -> Option<String> {
    let out = cli.run(false, &["getdescriptorinfo", body]).ok()?;
    serde_json::from_str::<serde_json::Value>(&out).ok()?["descriptor"]
        .as_str()
        .map(String::from)
}

/// Make sure the spend wallet exists, is loaded and funded — after a --clean
/// wipe the wallet is gone, and a standalone fill_mempool run must not depend
/// on the orchestrator having run first. Funding, in order: the first 101
/// blocks on a fresh chain, a stake from the bootstrap 'miner' wallet, or
/// self-mined blocks when no donor has coins.
fn ensure_wallet(cli: &Cli, wallet: &str) -> Result<(), String> {
    if cli.balance().is_err()
        && (cli.run(false, &["loadwallet", wallet]).is_err()
            || cli.balance().is_err())
    {
        let info = cli.run(false, &["getblockchaininfo"])?;
        let chain = serde_json::from_str::<serde_json::Value>(&info)
            .ok()
            .and_then(|v| v["chain"].as_str().map(String::from))
            .unwrap_or_else(|| "unknown".into());
        if chain != "regtest" {
            return Err(format!(
                "wallet '{wallet}' not available and the chain is '{chain}' — wallets are auto-created on regtest only"
            ));
        }
        // Fresh regtest wallet: create with descriptors, import the BIP44
        // receive/change chains (legacy pkh + bech32 wpkh), rescanning from 0.
        cli.run(
            false,
            &[
                "createwallet",
                wallet,
                "false",
                "false",
                "",
                "false",
                "true",
                "true",
            ],
        )
        .map_err(|e| format!("createwallet: {e}"))?;
        let bodies = [
            format!("pkh({HD_ROOT_XPRV}/44h/1h/0h/0/*)"),
            format!("pkh({HD_ROOT_XPRV}/44h/1h/0h/1/*)"),
            format!("wpkh({HD_ROOT_XPRV}/44h/1h/0h/0/*)"),
            format!("wpkh({HD_ROOT_XPRV}/44h/1h/0h/1/*)"),
        ];
        let mut descs = Vec::new();
        for (i, body) in bodies.iter().enumerate() {
            let d = hd_desc(cli, body).ok_or("getdescriptorinfo failed")?;
            descs.push(serde_json::json!({
                "desc": d, "timestamp": 0, "active": true,
                "internal": i % 2 == 1, "range": [0, 999],
            }));
        }
        let payload =
            serde_json::to_string(&descs).map_err(|e| e.to_string())?;
        cli.run(true, &["importdescriptors", &payload])
            .map_err(|e| format!("importdescriptors: {e}"))?;
    }
    // Fund the wallet when the chain is fresh (coinbases need 100 blocks to
    // mature, so 101 blocks minimum).
    let height: u64 = cli
        .run(false, &["getblockcount"])
        .ok()
        .and_then(|h| h.parse().ok())
        .unwrap_or(0);
    if height < 101 {
        let addr = cli
            .run(true, &["getnewaddress", "", "bech32"])
            .map_err(|e| format!("getnewaddress: {e}"))?;
        cli.run(
            false,
            &["generatetoaddress", &(101 - height).to_string(), &addr],
        )
        .map_err(|e| format!("generatetoaddress: {e}"))?;
        println!("bootstrapped regtest chain to height 101 (wallet funded)");
    }
    if cli.balance().map(|b| b < 0.01).unwrap_or(false) {
        match fund_from_donor(cli, wallet) {
            Ok(()) => {}
            Err(e) => {
                // No donor funds — on regtest the filler can fund itself by
                // mining, as long as the subsidy has not halved away.
                eprintln!("note: {e}");
                eprintln!("mining blocks to '{wallet}' instead...");
                let addr = cli
                    .run(true, &["getnewaddress", "", "bech32"])
                    .map_err(|e| format!("getnewaddress: {e}"))?;
                // 201 blocks: the first 101 coinbases mature immediately.
                cli.run(false, &["generatetoaddress", "201", &addr])
                    .map_err(|e| format!("generatetoaddress: {e}"))?;
            }
        }
    }
    let bal = cli.balance()?;
    if bal < 0.01 {
        return Err(format!(
            "wallet '{wallet}' has only {bal:.8} BTC — this regtest chain is at height {height}, near the height-4950 subsidy cliff; reset with --clean"
        ));
    }
    Ok(())
}

/// Old chain, empty wallet: pull a stake from the bootstrap 'miner' wallet
/// and confirm it with one block so the outputs are spendable.
fn fund_from_donor(cli: &Cli, wallet: &str) -> Result<(), String> {
    const DONOR: &str = "miner";
    if wallet == DONOR {
        return Err(format!(
            "wallet '{wallet}' is empty and it IS the donor wallet — mine some blocks first"
        ));
    }
    if cli.run_wallet(DONOR, &["getbalance"]).is_err() {
        let _ = cli.run(false, &["loadwallet", DONOR]);
    }
    let donor_bal: f64 = cli
        .run_wallet(DONOR, &["getbalance"])
        .map_err(|e| format!("donor wallet '{DONOR}' unavailable: {e}"))?
        .parse()
        .map_err(|e| format!("bad donor getbalance output: {e}"))?;
    if donor_bal < 1.0 {
        return Err(format!(
            "wallet '{wallet}' is empty and donor '{DONOR}' has only {donor_bal:.8} BTC — mine some blocks first"
        ));
    }
    let amt = (donor_bal / 2.0).min(50.0);
    let addr = cli
        .run(true, &["getnewaddress", "", "bech32"])
        .map_err(|e| format!("getnewaddress: {e}"))?;
    cli.run_wallet(DONOR, &["sendtoaddress", &addr, &fmt_btc(amt)])
        .map_err(|e| format!("donor sendtoaddress: {e}"))?;
    // Confirm the funding tx so the received outputs are spendable.
    cli.run(false, &["generatetoaddress", "1", &addr])
        .map_err(|e| format!("generatetoaddress: {e}"))?;
    println!("funded '{wallet}' with {} BTC from '{DONOR}'", fmt_btc(amt));
    Ok(())
}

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
    let _ = std::fs::create_dir_all(&args.datadir);
    let cli = Cli::new(&args.datadir, &args.wallet);

    let running = Arc::new(AtomicBool::new(true));
    let r = running.clone();
    ctrlc::set_handler(move || r.store(false, Ordering::SeqCst))
        .expect("failed to install Ctrl+C handler");

    if let Err(e) = ensure_wallet(&cli, &args.wallet) {
        eprintln!(
            "error: wallet '{}' not available on {} (is the node up?): {e}",
            args.wallet, args.datadir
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
        let amt =
            (args.min + rng.next_f64() * (args.max - args.min)).min(bal / 2.0);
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
            Ok(t)
                if t.len() == 64
                    && t.chars().all(|c| c.is_ascii_hexdigit()) =>
            {
                n += 1;
                let mp = cli
                    .mempool_size()
                    .map(|s| s.to_string())
                    .unwrap_or("?".into());
                println!(
                    "#{n:<5} {amt_str} BTC -> {addr}  txid {}…  mempool {mp}",
                    &t[..12]
                );
            }
            other => {
                let msg = other.unwrap_or_else(|e| e);
                // -6 "chain of transactions" is the 25-unconfirmed-descendant
                // limit, not a real failure — the pool mines several blocks a
                // second, so wait for a confirmation and keep going.
                if msg.contains("code: -6")
                    || msg.contains("chain of transactions")
                {
                    std::thread::sleep(Duration::from_secs(2));
                    continue;
                }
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
