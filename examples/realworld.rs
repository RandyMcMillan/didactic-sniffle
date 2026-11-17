//! Real-world cluster probe: checks a DEPLOYED gnostr-pool cluster over its
//! public surfaces (dashboard HTTP, Kubo CoreAPI, chain/wallet JSON-RPC) and
//! exits nonzero when any check fails. Unlike scripts/smoke.sh (which boots
//! and tears down its own cluster), this assumes the stack is already
//! running — on this machine or a remote one — so it is the pre-flight /
//! acceptance check for "is the deployment actually mining and paying".
//!
//! Env knobs (all optional):
//!   REALWORLD_BASE     dashboard origin,          default http://127.0.0.1:8199
//!   REALWORLD_CHAIN    chain node RPC host:port,  default 127.0.0.1:18443
//!   REALWORLD_WALLET   wallet sidecar RPC,        default 127.0.0.1:18643
//!   REALWORLD_MIN_PEERS  minimum swarm peers,     default 2
//!   REALWORLD_GROW_SECS  window for the liveness check that the chain
//!                      height must advance within, default 90
//!   REALWORLD_SPLIT    when "1" (default), the newest block's coinbase must
//!                      pay at least two distinct addresses (the verified
//!                      split is live); "0" skips for single-payout setups.

use std::process::Command;

fn curl(args: &[&str]) -> Option<(String, u32)> {
    // -w appends the HTTP status (000 on transport failure) so callers can
    // distinguish "server answered" from "nothing there".
    let out = Command::new("curl")
        .arg("--disable")
        .args(["-sf", "-m", "10"])
        .args(args)
        .args(["-w", "%{http_code}"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let (body, code) = text.rsplit_once('\n')?;
    Some((body.to_string(), code.parse().ok()?))
}

/// POST to the dashboard's same-origin CoreAPI (see dashboard/app.js).
fn api(base: &str, path: &str) -> Option<serde_json::Value> {
    let (body, code) = curl(&["-X", "POST", &format!("{base}/api/v0{path}")])?;
    (code == 200).then(|| serde_json::from_str(&body).ok())?
}

fn rpc_url(host: &str, port: u16, wallet: Option<&str>) -> String {
    match wallet {
        Some(w) => format!("http://{host}:{port}/wallet/{w}"),
        None => format!("http://{host}:{port}/"),
    }
}

fn rpc(
    host: &str,
    port: u16,
    method: &str,
    params: &str,
) -> Option<serde_json::Value> {
    rpc_at(&rpc_url(host, port, None), method, params)
}

fn rpc_at(url: &str, method: &str, params: &str) -> Option<serde_json::Value> {
    let body = format!(
        "{{\"jsonrpc\":\"1.0\",\"id\":\"realworld\",\"method\":\"{method}\",\"params\":{params}}}"
    );
    let (text, code) = curl(&[
        "-u",
        "pleb:pleb",
        "-H",
        "Content-Type: application/json",
        "-d",
        &body,
        url,
    ])?;
    if code != 200 {
        return None;
    }
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    v.get("error")
        .filter(|e| !e.is_null())
        .map_or_else(|| v.get("result").cloned(), |_| None)
}

struct Check {
    name: &'static str,
    ok: bool,
    detail: String,
}

impl Check {
    fn run(
        name: &'static str,
        f: impl FnOnce() -> Result<String, String>,
    ) -> Self {
        match f() {
            Ok(detail) => Self {
                name,
                ok: true,
                detail,
            },
            Err(detail) => Self {
                name,
                ok: false,
                detail,
            },
        }
    }
}

/// Decode one kubo pubsub topic entry. Kubo returns topic names as multibase
/// base64url (`u` prefix, no padding) whenever they are not already bare
/// UTF-8 — decode so comparisons happen on the real topic string.
fn decode_topic(entry: &str) -> String {
    let b64 = entry.strip_prefix('u').unwrap_or(entry);
    // base64url alphabet, padding optional.
    fn val(c: u8) -> Option<u32> {
        match c {
            b'A'..=b'Z' => Some((c - b'A') as u32),
            b'a'..=b'z' => Some((c - b'a' + 26) as u32),
            b'0'..=b'9' => Some((c - b'0' + 52) as u32),
            b'-' => Some(62),
            b'_' => Some(63),
            _ => None,
        }
    }
    let bytes: Vec<u8> = b64.bytes().filter(|b| *b != b'=').collect();
    let mut out = Vec::with_capacity(bytes.len() * 3 / 4);
    for chunk in bytes.chunks(4) {
        let v: Vec<Option<u32>> = chunk.iter().map(|b| val(*b)).collect();
        let n = match chunk.len() {
            4 => match (v[0], v[1], v[2], v[3]) {
                (Some(a), Some(b), Some(c), Some(d)) => {
                    (a << 18) | (b << 12) | (c << 6) | d
                }
                _ => break,
            },
            3 => match (v[0], v[1], v[2]) {
                (Some(a), Some(b), Some(c)) => (a << 18) | (b << 12) | (c << 6),
                _ => break,
            },
            2 => match (v[0], v[1]) {
                (Some(a), Some(b)) => (a << 18) | (b << 12),
                _ => break,
            },
            _ => break,
        };
        out.push((n >> 16) as u8);
        if chunk.len() >= 3 {
            out.push((n >> 8) as u8);
        }
        if chunk.len() >= 4 {
            out.push(n as u8);
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| entry.to_string())
}

/// The split-live invariant on a decoded coinbase transaction: at least two
/// distinct spendable payees, every spendable output positive. Pure so the
/// shape policy is unit-testable against fixtures.
///
/// Provably-unspendable outputs (the mandatory BIP141 witness commitment is
/// an OP_RETURN with value 0) are excluded: they carry no payment and every
/// segwit coinbase has one.
fn coinbase_split_shape(coinbase: &serde_json::Value) -> Result<usize, String> {
    let vout = coinbase["vout"]
        .as_array()
        .ok_or("coinbase has no vout array")?;
    let mut distinct = std::collections::HashSet::new();
    let mut spendable = 0usize;
    for o in vout {
        let spk = &o["scriptPubKey"];
        let unspendable = spk["type"].as_str() == Some("nulldata")
            || spk["asm"]
                .as_str()
                .map(|a| a.starts_with("OP_RETURN"))
                .unwrap_or(false);
        if unspendable {
            continue;
        }
        spendable += 1;
        let value = o["value"].as_f64().ok_or("output missing value")?;
        if value <= 0.0 {
            return Err("zero-value spendable coinbase output".into());
        }
        // rbitcoin (verbosity 2) and Core both decode addresses into
        // scriptPubKey.address; fall back to the raw script hex so a
        // parser difference does not false-negative the distinctness count.
        let key = spk["address"]
            .as_str()
            .map(str::to_string)
            .or_else(|| spk["hex"].as_str().map(str::to_string))
            .ok_or("output missing address/script")?;
        distinct.insert(key);
    }
    if spendable < 2 {
        return Err(format!(
            "single-output coinbase ({spendable} spendable) — verified split not live"
        ));
    }
    if distinct.len() < 2 {
        return Err(format!(
            "coinbase pays only {} distinct script — split not live",
            distinct.len()
        ));
    }
    Ok(distinct.len())
}

fn main() {
    if std::env::args()
        .skip(1)
        .any(|a| a == "-V" || a == "--version")
    {
        println!(
            "{} {} ({})",
            env!("CARGO_PKG_NAME"),
            env!("CARGO_PKG_VERSION"),
            env!("BUILD_GIT_HASH")
        );
        return;
    }
    let env = |k: &str, d: &str| std::env::var(k).unwrap_or_else(|_| d.into());
    let base = env("REALWORLD_BASE", "http://127.0.0.1:8199");
    let chain = env("REALWORLD_CHAIN", "127.0.0.1:18443");
    let wallet = env("REALWORLD_WALLET", "127.0.0.1:18643");
    let min_peers: usize = env("REALWORLD_MIN_PEERS", "2").parse().unwrap_or(2);
    let grow_secs: u64 = env("REALWORLD_GROW_SECS", "90").parse().unwrap_or(90);
    let expect_split = env("REALWORLD_SPLIT", "1") != "0";
    let (chain_host, chain_port) =
        chain.split_once(':').unwrap_or((&chain, "18443"));
    let chain_port: u16 = chain_port.parse().unwrap_or(18443);
    let (wallet_host, wallet_port) =
        wallet.split_once(':').unwrap_or((&wallet, "18643"));
    let wallet_port: u16 = wallet_port.parse().unwrap_or(18643);

    println!("real-world probe: base {base}, chain {chain}, wallet {wallet}");

    let mut checks = Vec::new();

    checks.push(Check::run("dashboard serves", || {
        let (_, code) =
            curl(&[&format!("{base}/dashboard/")]).ok_or("no HTTP answer")?;
        (code == 200)
            .then(|| format!("HTTP {code}"))
            .ok_or_else(|| format!("HTTP {code}, expected 200"))
    }));

    checks.push(Check::run("node identity", || {
        let id = api(&base, "/id").ok_or("CoreAPI /id unanswered")?;
        let peer = id["ID"].as_str().ok_or("/id: no ID field")?;
        Ok(format!("peer {peer}"))
    }));

    checks.push(Check::run("pool topics subscribed", || {
        let ls =
            api(&base, "/pubsub/ls").ok_or("CoreAPI /pubsub/ls unanswered")?;
        // Kubo encodes topic names as multibase base64url (`u…` entries).
        let topics: Vec<String> = ls["Strings"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|t| t.as_str())
                    .map(decode_topic)
                    .collect()
            })
            .unwrap_or_default();
        let want = ["gnostr-pool/control/v1", "gnostr-pool/shares/v1"];
        let missing: Vec<_> = want
            .iter()
            .filter(|w| !topics.iter().any(|t| t == *w))
            .copied()
            .collect();
        missing
            .is_empty()
            .then(|| {
                format!("{} topics incl. control + hashrate", topics.len())
            })
            .ok_or_else(|| format!("missing topics: {}", missing.join(", ")))
    }));

    checks.push(Check::run("mesh peers", || {
        let peers = api(&base, "/swarm/peers")
            .ok_or("CoreAPI /swarm/peers unanswered")?;
        let n = peers["Peers"].as_array().map(Vec::len).unwrap_or(0);
        (n >= min_peers)
            .then(|| format!("{n} swarm peers (min {min_peers})"))
            .ok_or_else(|| format!("{n} swarm peers, want >= {min_peers}"))
    }));

    let h0 = rpc(chain_host, chain_port, "getblockcount", "[]")
        .and_then(|v| v.as_i64())
        .unwrap_or(-1);
    checks.push(Check::run("chain RPC answers", || {
        (h0 >= 0)
            .then(|| format!("height {h0}"))
            .ok_or_else(|| "chain RPC not answering".into())
    }));

    checks.push(Check::run("mempool answers", || {
        let info = rpc(chain_host, chain_port, "getmempoolinfo", "[]")
            .ok_or("getmempoolinfo failed")?;
        let size = info["size"].as_i64().unwrap_or(-1);
        Ok(format!("{size} txs"))
    }));

    checks.push(Check::run("wallet sidecar answers", || {
        let info = rpc_at(
            &rpc_url(wallet_host, wallet_port, Some("miner-hd")),
            "getwalletinfo",
            "[]",
        )
        .ok_or("wallet RPC not answering (miner-hd loaded?)")?;
        let balance = info["balance"].as_f64().unwrap_or(0.0);
        (balance > 0.0)
            .then(|| format!("miner-hd balance {balance}"))
            .ok_or_else(|| format!("miner-hd balance {balance} (never paid?)"))
    }));

    checks.push(Check::run("chain advances (mining live)", || {
        if h0 < 0 {
            return Err("chain RPC down".into());
        }
        std::thread::sleep(std::time::Duration::from_secs(grow_secs));
        let h1 = rpc(chain_host, chain_port, "getblockcount", "[]")
            .and_then(|v| v.as_i64())
            .ok_or("getblockcount failed in growth window")?;
        (h1 > h0)
            .then(|| format!("height {h0} -> {h1} in {grow_secs}s"))
            .ok_or_else(|| format!("height stuck at {h0} for {grow_secs}s"))
    }));

    if expect_split {
        checks.push(Check::run("coinbase pays the verified split", || {
            let tip = rpc(chain_host, chain_port, "getbestblockhash", "[]")
                .and_then(|v| v.as_str().map(str::to_string))
                .ok_or("getbestblockhash failed")?;
            let block = rpc(
                chain_host,
                chain_port,
                "getblock",
                &format!("[\"{tip}\", 2]"),
            )
            .ok_or("getblock verbosity 2 failed")?;
            let coinbase = block["tx"]
                .as_array()
                .and_then(|txs| txs.first())
                .ok_or("block has no coinbase")?;
            let n = coinbase_split_shape(coinbase)?;
            Ok(format!("tip {tip:.12}… pays {n} distinct scripts"))
        }));
    }

    let mut failed = 0;
    for c in &checks {
        println!(
            "  {} {} — {}",
            if c.ok { "PASS" } else { "FAIL" },
            c.name,
            c.detail
        );
        if !c.ok {
            failed += 1;
        }
    }
    if failed > 0 {
        println!("real-world probe: {failed}/{} checks FAILED", checks.len());
        std::process::exit(1);
    }
    println!("real-world probe: all {} checks passed", checks.len());
}

#[cfg(test)]
mod tests {
    use super::{coinbase_split_shape, decode_topic};

    fn out(value: f64, address: Option<&str>, hex: &str) -> serde_json::Value {
        serde_json::json!({
            "value": value,
            "scriptPubKey": {
                "address": address,
                "hex": hex,
            }
        })
    }

    fn op_return() -> serde_json::Value {
        // The mandatory BIP141 witness commitment: OP_RETURN, value 0.
        serde_json::json!({
            "value": 0.0,
            "scriptPubKey": {
                "asm": "OP_RETURN aa21a9ed…",
                "hex": "6a24aa21a9ed",
                "type": "nulldata",
            }
        })
    }

    #[test]
    fn split_coinbase_passes() {
        let cb = serde_json::json!({"vout": [
            out(25.0, Some("bcrt1qaaa"), "0014aaaa"),
            out(25.0, Some("bcrt1qbbb"), "0014bbbb"),
            op_return(),
        ]});
        assert_eq!(coinbase_split_shape(&cb).unwrap(), 2);
    }

    #[test]
    fn single_output_fails() {
        let cb = serde_json::json!({"vout": [out(50.0, Some("bcrt1qaaa"), "0014aaaa")]});
        assert!(coinbase_split_shape(&cb).is_err());
    }

    #[test]
    fn same_address_twice_is_not_a_split() {
        let cb = serde_json::json!({"vout": [
            out(25.0, Some("bcrt1qaaa"), "0014aaaa"),
            out(25.0, Some("bcrt1qaaa"), "0014aaaa"),
        ]});
        assert!(coinbase_split_shape(&cb).is_err());
    }

    #[test]
    fn zero_value_spendable_output_fails() {
        // Zero value on a SPENDABLE output is dust and must fail; the
        // valueless witness commitment (OP_RETURN) must not.
        let cb = serde_json::json!({"vout": [
            out(50.0, Some("bcrt1qaaa"), "0014aaaa"),
            out(0.0, Some("bcrt1qbbb"), "0014bbbb"),
        ]});
        assert!(coinbase_split_shape(&cb).is_err());
        let cb = serde_json::json!({"vout": [
            out(50.0, Some("bcrt1qaaa"), "0014aaaa"),
            op_return(),
        ]});
        assert!(coinbase_split_shape(&cb).is_err()); // only one payee
    }

    #[test]
    fn missing_address_falls_back_to_script_hex() {
        // A bare scriptPubKey without a decoded address still counts.
        let cb = serde_json::json!({"vout": [
            out(25.0, None, "0014aaaa"),
            out(25.0, None, "0014bbbb"),
        ]});
        assert_eq!(coinbase_split_shape(&cb).unwrap(), 2);
        // ...but identical scripts collapse to one payee.
        let cb = serde_json::json!({"vout": [
            out(25.0, None, "0014aaaa"),
            out(25.0, None, "0014aaaa"),
        ]});
        assert!(coinbase_split_shape(&cb).is_err());
    }

    #[test]
    fn malformed_vout_fails() {
        assert!(coinbase_split_shape(&serde_json::json!({})).is_err());
        assert!(coinbase_split_shape(&serde_json::json!({"vout": []})).is_err());
    }

    #[test]
    fn topic_multibase_roundtrip() {
        // Kubo's own encoding of the pool topics (captured live).
        assert_eq!(
            decode_topic("uZ25vc3RyLXBvb2wvY29udHJvbC92MQ"),
            "gnostr-pool/control/v1"
        );
        assert_eq!(
            decode_topic("uZ25vc3RyLXBvb2wvc2hhcmVzL3Yx"),
            "gnostr-pool/shares/v1"
        );
        // Bare topic names pass through untouched.
        assert_eq!(decode_topic("plain-topic"), "plain-topic");
    }
}
