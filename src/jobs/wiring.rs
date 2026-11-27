//! Audit trail wiring (P4 slice 3b): watches the verified split and
//! turns each new one into the full artifact set — gossiping the legs
//! and anchor on the control topic and appending the canonical record
//! to `<ipfs_home>/payout-audit.jsonl`. The per-window work is
//! `super::trail::run_audit_once` (pure, tested); this module is the
//! thin, environment-coupled watcher around it.
//!
//! Determinism notes (the cross-machine contract):
//! * `window` is the newest attestation window across the pools'
//!   `.scores` files — both coordinators read the same attestations.
//! * amounts are each entry's integer weight share of
//!   `PAYOUT_SUBSIDY_SATS`, floored via u128 — the audit basis, not the
//!   pool server's fee-inclusive coinbase. Same proportioning as the
//!   coinbase itself (machine-checked: spec/lean/GnostrCoinbase.lean),
//!   so the legs mirror the split's ratios on every coordinator.
//! * `tip` is whatever the chain node answers; if a block lands
//!   between two coordinators' polls, their records differ for that
//!   window — steady-state tips agree, which is when the trail is
//!   meaningful.

use std::path::{Path, PathBuf};
use std::time::Duration;

use super::trail::{leg_json, run_audit_once, AuditInput};
use super::MAX_OP_RETURN_PAYLOAD;

/// The audit-basis subsidy: weights from the split file scale to this.
/// The pool server's real coinbase adds fees; the trail commits to the
/// deterministic part both coordinators can recompute.
pub const PAYOUT_SUBSIDY_SATS: u64 = 5_000_000_000;

/// The provisional pool-input locking script every coordinator shares;
/// part of the sighash, so it must never vary run to run.
fn prevout_script() -> bitcoin::script::ScriptBuf {
    use bitcoin::script::{Builder, PushBytes};
    let tag: &PushBytes =
        b"gnostr-pool payout".as_slice().try_into().expect("tag");
    Builder::new().push_int(1).push_slice(tag).into_script()
}

pub struct TrailConfig {
    pub home: PathBuf,
    /// kubo API port of a pool node — the gossip publish path.
    pub api: u16,
    pub control_topic: String,
    pub chain: String,
}

/// Spawn the watcher thread. Runs for the process lifetime.
pub fn start(cfg: TrailConfig) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let jsonl = cfg.home.join("payout-audit.jsonl");
        // GNOSTR_ANCHOR_SUBMIT=1 opts into the on-chain form: the pool
        // MINES its anchors as zero-fee transactions (a miner's
        // privilege — zero-fee txs do not relay, so only the
        // block-finder ever includes them). One anchor per found
        // block: submit only when the tip moved since the last one.
        let submit_enabled =
            std::env::var("GNOSTR_ANCHOR_SUBMIT").as_deref() == Ok("1");
        let mut last_submitted_tip: Option<String> = None;
        loop {
            std::thread::sleep(Duration::from_secs(10));
            // The tip is independent of the reward split: anchor
            // submission rides the tip alone so a split that flaps
            // after its first record cannot stall the on-chain trail.
            let tip = crate::chain::btc(&["getbestblockhash"])
                .map(|t| t.trim().to_string())
                .filter(|t| t.len() == 64);
            if let Some(run) = collect_run(&cfg) {
                // De-dupe: the JSONL's last commitment decides. Same
                // commitment -> same window+state already recorded.
                let fresh = last_commitment(&jsonl).as_deref()
                    != Some(run.commitment_hex.as_str());
                if fresh {
                    for leg in &run.output.set.legs {
                        crate::pubsub::publish(
                            cfg.api,
                            &cfg.control_topic,
                            &leg_json(leg),
                        );
                    }
                    crate::pubsub::publish(
                        cfg.api,
                        &cfg.control_topic,
                        &run.output.record,
                    );
                    if let Ok(mut f) = std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(&jsonl)
                    {
                        use std::io::Write;
                        let line = record_line(&run);
                        let _ = f.write_all(line.as_bytes());
                        let _ = f.write_all(b"\n");
                        println!(
                            "audit trail: window {} anchored (commitment {}, {} sealed entity records)",
                            run.output.anchor.window,
                            run.commitment_hex,
                            run.sealed.len(),
                        );
                    }
                }
            }
            if submit_enabled {
                if let (Some(tip), Some(anchor)) = (tip, last_anchor(&jsonl)) {
                    if should_submit_tip(&last_submitted_tip, &tip) {
                        match submit_anchor(&anchor) {
                            Ok(detail) => {
                                last_submitted_tip = Some(tip);
                                println!(
                                    "audit trail: anchor submitted — {detail}"
                                );
                            }
                            Err(e) => eprintln!(
                                "audit trail: anchor submit failed: {e}"
                            ),
                        }
                    }
                }
            }
        }
    })
}

/// The per-found-block throttle: submit only when the tip advanced
/// past the last submitted anchor.
fn should_submit_tip(last: &Option<String>, tip: &str) -> bool {
    last.as_deref() != Some(tip)
}

/// One sealed OP_RETURN payload per entity: the entity's self-audit
/// record (ALL its legs, canonically serialized — jobs::entity),
/// ECDH-sealed to the entity's own pubkey (jobs::sealed) so only the
/// entity reads its complete payout proof. Wire layout per output:
/// ephemeral_pubkey(33) | iv(12) | ciphertext(+16-byte GCM tag). These
/// `data` outputs exceed Core's 80-byte standardness envelope —
/// admissible only because the pool mines its own blocks (regtest
/// accepts them; a signet refusal fails loudly and the plaintext anchor
/// still carries the commitment). Entities whose pubkey the resolver
/// cannot provide are skipped (trace-visible), never a failure.
pub struct SealedEntity {
    pub entity: String,
    pub ephemeral_pubkey: String,
    pub payload_hex: String,
}

pub fn seal_entities(
    entities: &[super::entity::EntityRecord],
    pubkey_for: &dyn Fn(&str, &str) -> Option<secp256k1::PublicKey>,
) -> Vec<SealedEntity> {
    entities
        .iter()
        .filter_map(|record| {
            // The wallet is named after the entity; any of its reward
            // addresses resolves the owning wallet's pubkey.
            let addr = record.legs.first()?.address.clone();
            let pk = pubkey_for(&record.entity, &addr)?;
            let env = super::entity::seal_record(record, &pk).ok()?;
            let mut payload = env.ephemeral_pubkey.to_vec();
            payload.extend_from_slice(&env.iv);
            payload.extend_from_slice(&env.ciphertext);
            Some(SealedEntity {
                entity: record.entity.clone(),
                ephemeral_pubkey: payload[..33]
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect(),
                payload_hex: payload
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect(),
            })
        })
        .collect()
}

/// Wallet-name matching: `candidate` claims `miner` when it IS the
/// name or is the session-suffixed form the pool creates
/// ("miner-N@<hash>"). Pure for testing.
fn wallet_match(candidate: &str, miner: &str) -> bool {
    candidate == miner
        || candidate
            .strip_prefix(miner)
            .is_some_and(|rest| rest.starts_with('@'))
}

/// The loaded wallet that belongs to `miner` (see wallet_match), on
/// whichever wallet node answers. None when no loaded wallet claims
/// the name — that miner is simply not sealed.
fn wallet_for(miner: &str) -> Option<String> {
    let resp = wallet_rpc(None, &["listwallets"])?;
    let v: serde_json::Value = serde_json::from_str(&resp).ok()?;
    v["result"]
        .as_array()?
        .iter()
        .filter_map(|w| w.as_str().map(String::from))
        .find(|w| wallet_match(w, miner))
}

fn miner_pubkey(miner: &str, address: &str) -> Option<secp256k1::PublicKey> {
    let wallet = wallet_for(miner)?;
    let resp = wallet_rpc(Some(&wallet), &["getaddressinfo", address])?;
    let v: serde_json::Value = serde_json::from_str(&resp).ok()?;
    let hex = v["result"]["pubkey"].as_str()?;
    let bytes = decode32(hex)?;
    secp256k1::PublicKey::from_slice(&bytes).ok()
}

/// The unsigned anchor transaction, assembled in Rust. Core's
/// `createrawtransaction` takes "data" as ONE string (its RPCArg is
/// STR_HEX — live-verified: the array form dies with "Data must be
/// hexadecimal string (not '')"), so a transaction with multiple
/// OP_RETURN outputs cannot come from that RPC. One input, the anchor
/// script, one OP_RETURN per sealed entity payload, and change
/// returning the ENTIRE input — the fee is ZERO, inclusion is the
/// pool's own mining privilege (every launched node admits fee=0).
fn build_anchor_tx_hex(
    txid: &str,
    vout: u32,
    input_sats: u64,
    anchor_script: &bitcoin::script::Script,
    sealed_payloads: &[String],
    change_addr: &str,
) -> Result<String, String> {
    use bitcoin::opcodes::all::OP_RETURN;
    use bitcoin::script::Builder;
    use bitcoin::{Amount, OutPoint, Sequence, TxIn, TxOut};
    let txid: bitcoin::Txid = txid.parse().map_err(|e| format!("txid: {e}"))?;
    let mut outputs = vec![TxOut {
        value: Amount::ZERO,
        script_pubkey: anchor_script.into(),
    }];
    for payload in sealed_payloads {
        let bytes = decode_hex(payload)
            .ok_or_else(|| format!("sealed payload not hex: {payload}"))?;
        let push: &bitcoin::script::PushBytes = bytes
            .as_slice()
            .try_into()
            .map_err(|_| "sealed payload overflows pushdata".to_string())?;
        outputs.push(TxOut {
            value: Amount::ZERO,
            script_pubkey: Builder::new()
                .push_opcode(OP_RETURN)
                .push_slice(push)
                .into_script(),
        });
    }
    outputs.push(TxOut {
        value: Amount::from_sat(input_sats),
        script_pubkey: change_spk(change_addr)?,
    });
    let tx = bitcoin::Transaction {
        version: bitcoin::transaction::Version::TWO,
        lock_time: bitcoin::locktime::absolute::LockTime::ZERO,
        input: vec![TxIn {
            previous_output: OutPoint { txid, vout },
            script_sig: bitcoin::script::ScriptBuf::new(),
            sequence: Sequence::MAX,
            witness: bitcoin::Witness::default(),
        }],
        output: outputs,
    };
    Ok(bitcoin::consensus::encode::serialize(&tx)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

/// The change output's locking script: any test-network address (the
/// demo never pays mainnet — same rule as jobs::payout).
fn change_spk(addr: &str) -> Result<bitcoin::script::ScriptBuf, String> {
    use bitcoin::address::NetworkUnchecked;
    use bitcoin::{Address, Network};
    let parsed: Address<NetworkUnchecked> = addr
        .parse()
        .map_err(|_| format!("not a valid address: {addr}"))?;
    for net in [Network::Regtest, Network::Signet, Network::Testnet] {
        if parsed.is_valid_for_network(net) {
            return Ok(parsed.assume_checked().script_pubkey());
        }
    }
    Err(format!("not a test-network address: {addr}"))
}

fn decode_hex(hex: &str) -> Option<Vec<u8>> {
    if !hex.len().is_multiple_of(2) {
        return None;
    }
    (0..hex.len() / 2)
        .map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).ok())
        .collect()
}

/// Build and submit the zero-fee anchor transaction. The anchor output
/// is the watcher's OP_RETURN script (76 bytes, inside the 80-byte
/// envelope); the input comes from the demo wallet on whichever node
/// answers (Qt first, sidecar fallback — both track this chain), the
/// change returns to the same wallet, and the fee is ZERO — inclusion
/// is the pool's own mining privilege, not a purchase.
fn submit_anchor(anchor: &super::audit::Anchor) -> Result<String, String> {
    let script = super::audit::anchor_script(anchor)?;
    let input = select_utxo()?;
    let change_addr = wallet_rpc(Some("miner-hd"), &["getnewaddress"])
        .and_then(|r| serde_json::from_str::<serde_json::Value>(&r).ok())
        .and_then(|v| v["result"].as_str().map(String::from))
        .ok_or("no wallet node answered getnewaddress")?;
    // Sealed per-entity records recorded alongside this anchor ride
    // into the same transaction: one extra OP_RETURN output each.
    let sealed_json: Vec<String> = std::fs::read_to_string(
        &crate::paths::ipfs_home().join("payout-audit.jsonl"),
    )
    .ok()
    .and_then(|text| {
        text.lines()
            .filter(|l| !l.trim().is_empty())
            .last()
            .and_then(|l| serde_json::from_str::<serde_json::Value>(l).ok())
    })
    .map(|v| {
        v["sealed"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|s| s["payload"].as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default()
    })
    .unwrap_or_default();
    let raw = build_anchor_tx_hex(
        &input.0,
        input.1,
        input.2,
        &script,
        &sealed_json,
        &change_addr,
    )?;
    let signed =
        wallet_rpc(Some("miner-hd"), &["signrawtransactionwithwallet", &raw])
            .and_then(|r| serde_json::from_str::<serde_json::Value>(&r).ok())
            .and_then(|v| v["result"]["hex"].as_str().map(String::from))
            .ok_or("signrawtransactionwithwallet failed")?;
    let out = super::submit::submit_with_retry(
        &[super::submit::Endpoint::Rpc {
            port: crate::chain::RPC_PORT,
        }],
        &signed,
        2,
        Duration::from_secs(3),
    );
    if out.accepted {
        // The txid is the proof: getrawtransaction resolves it from
        // the mempool OR a block, whichever the chain reached.
        Ok(out.txid.map(|t| format!("txid {t}")).unwrap_or(out.detail))
    } else {
        Err(out.detail)
    }
}

/// A confirmed wallet UTXO big enough to matter, from whichever demo
/// wallet node answers: (txid, vout, amount_sats).
fn select_utxo() -> Result<(String, u32, u64), String> {
    let text = wallet_rpc(Some("miner-hd"), &["listunspent", "1"])
        .ok_or("no wallet node answered listunspent")?;
    let v: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| format!("listunspent: {e}"))?;
    // wallet_rpc returns the RAW JSON-RPC envelope ({"result": [...]})
    // — chain::rpc unwraps .result for its callers, this path must do
    // it itself.
    let picked = v["result"].as_array().and_then(|arr| {
        arr.iter()
            .filter_map(|u| {
                Some((
                    u["txid"].as_str()?.to_string(),
                    u["vout"].as_u64()? as u32,
                    (u["amount"].as_f64()? * 1e8).round() as u64,
                ))
            })
            .filter(|(_, _, sats)| *sats >= 1_000)
            .max_by_key(|(_, _, sats)| *sats)
    });
    if picked.is_none() {
        // Debug visibility: the demo showed this branch firing with a
        // live sidecar answering probes — record what the wallet
        // actually said and the chain height at that moment.
        let height =
            crate::chain::btc(&["getblockcount"]).unwrap_or_else(|| "?".into());
        eprintln!(
            "trail debug: select_utxo empty — listunspent={} height={height}",
            &text[..text.len().min(200)]
        );
    }
    picked.ok_or_else(|| "no spendable utxo in the demo wallets".into())
}

/// Build the JSON-RPC body for `args`, parsing each param as JSON when
/// possible (chain::rpc's contract). Pure — unit-tested because Core
/// strictly types params and a mis-typed array arrives as a bare
/// "string where array expected" 500.
fn wallet_rpc_body(args: &[&str]) -> String {
    let params: Vec<serde_json::Value> = args[1..]
        .iter()
        .map(|a| {
            serde_json::from_str(a)
                .unwrap_or_else(|_| serde_json::Value::String(a.to_string()))
        })
        .collect();
    serde_json::json!({
        "jsonrpc": "1.0",
        "id": "trail",
        "method": args[0],
        "params": params,
    })
    .to_string()
}

/// RPC against the demo wallet nodes: Qt GUI node first (it holds the
/// miner reward accounts), wallet sidecar fallback. Both run the demo
/// pleb/pleb pair on fixed ports with explicit Basic auth (the cookie
/// path is the main node's). Wallet calls POST to /wallet/<name> —
/// Core serves wallet RPCs only there, which is exactly why a root-path
/// listunspent answered "no wallet node" in the demo runs.
fn wallet_rpc(wallet: Option<&str>, args: &[&str]) -> Option<String> {
    const QT: u16 = 18543;
    const SIDECAR: u16 = 18643;
    // Params follow chain::rpc's contract: parse as JSON when possible
    // ("1" -> number, "[{...}]" -> array) so typed RPC params get
    // their real types — Core strictly rejects string-typed values.
    let body = wallet_rpc_body(args);
    log::trace!("wallet_rpc body: {body}");
    for port in [QT, SIDECAR] {
        let path = match wallet {
            Some(w) => format!("/wallet/{w}"),
            None => String::new(),
        };
        // No -f: Core answers application errors as HTTP 500 WITH a
        // JSON-RPC error body — curl -f would discard the body (the
        // actual message) and leave only exit 22.
        match crate::util::run_diagnosed(
            "curl",
            &[
                "--disable",
                "-s",
                "-m",
                "5",
                "-X",
                "POST",
                "--user",
                &format!(
                    "{}:{}",
                    crate::chain::RPC_USER,
                    crate::chain::RPC_PASSWORD
                ),
                "--data-binary",
                &body,
                "-H",
                "content-type: application/json",
                &format!("http://127.0.0.1:{port}{path}"),
            ],
        ) {
            Ok(out) => return Some(out),
            Err(e) => log::trace!("wallet_rpc :{port}{path} {args:?}: {e}"),
        }
    }
    None
}

struct CollectedRun {
    output: super::trail::AuditOutput,
    commitment_hex: String,
    sealed: Vec<SealedEntity>,
}

/// Gather one auditable run from the current files; None when the
/// state is incomplete (no split yet, no scores, no tip). Every skip
/// is trace-logged — a silent watcher is the hardest thing to debug.
fn collect_run(cfg: &TrailConfig) -> Option<CollectedRun> {
    let split_text =
        std::fs::read_to_string(crate::chain::coinbase_outputs_path(&cfg.home))
            .map_err(|e| {
                log::trace!("trail: no split file yet ({e})");
                e
            })
            .ok()?;
    let split: serde_json::Value = serde_json::from_str(&split_text)
        .map_err(|e| {
            log::trace!("trail: split file unreadable ({e})");
            e
        })
        .ok()?;
    let accounts = split_accounts(&split).inspect(|_| {
        log::trace!("trail: split file has no usable outputs");
    })?;

    let (scores_material, window) = canonical_scores(&cfg.home)
        .inspect(|_| log::trace!("trail: no pool .scores files yet"))?;
    let tip = crate::chain::btc(&["getbestblockhash"])
        .inspect(|_| log::trace!("trail: chain node not answering tip"))?;
    let tip = tip.trim().to_string();
    if tip.len() != 64 {
        log::trace!("trail: tip answer malformed ({tip})");
        return None;
    }

    let input = AuditInput {
        chain: cfg.chain.clone(),
        window,
        tip,
        accounts,
        scores_material,
    };
    let key_for = |miner: &str| {
        super::crypto::JobKey::from_seed(&format!("{miner}:w{window}"))
    };
    let output = run_audit_once(&input, &key_for, prevout_script()).ok()?;
    let commitment_hex: String = output
        .commitment
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    // Seal every entity record to its entity's pubkey NOW (the
    // resolver needs live wallets); the payloads persist in the JSONL
    // line and ride into the on-chain anchor transaction at submit
    // time. Each payload carries the entity's COMPLETE record — all
    // its legs — so one sealed output per entity replaces E2's one
    // per leg.
    let sealed = seal_entities(&output.entities, &miner_pubkey);
    Some(CollectedRun {
        output,
        commitment_hex,
        sealed,
    })
}

/// The persisted JSONL line: the committed record (its fields back the
/// cross-machine commitment) plus the sealed per-entity records OUTSIDE
/// the commitment — they are private delivery, not consensus data.
fn record_line(run: &CollectedRun) -> String {
    let mut v: serde_json::Value =
        serde_json::from_str(&run.output.record).unwrap_or_default();
    v["sealed"] = serde_json::json!(run
        .sealed
        .iter()
        .map(|s| {
            serde_json::json!({
                "entity": s.entity,
                "ephemeral": s.ephemeral_pubkey,
                "payload": s.payload_hex,
            })
        })
        .collect::<Vec<_>>());
    serde_json::to_string(&v).unwrap_or_else(|_| run.output.record.clone())
}

/// Split file (`coinbase_outputs.json`) -> (miner, address, sats).
/// The wire weights are integers (milli-H/s from the coordinator); each
/// entry's audit amount is its exact integer share of
/// PAYOUT_SUBSIDY_SATS — floor(weight * subsidy / total_weight) via a
/// u128 intermediate, the same proportioning the coinbase itself uses
/// (machine-checked: spec/lean/GnostrCoinbase.lean), so the audit legs
/// mirror the split's ratios deterministically on every coordinator.
/// Zero weights and zero-flooring entries drop out (as in the coinbase);
/// unlike the coinbase there is no remainder rule — the legs are
/// evidence, not money.
fn split_accounts(
    split: &serde_json::Value,
) -> Option<Vec<(String, String, u64)>> {
    let mut entries = Vec::new();
    for entry in split["outputs"].as_array()? {
        let miner = entry["miner"].as_str()?.to_string();
        let address = entry["address"].as_str()?.to_string();
        let weight = entry["weight"].as_u64()?;
        if weight == 0 {
            continue;
        }
        entries.push((miner, address, weight));
    }
    let total: u64 = entries.iter().map(|(_, _, w)| w).sum();
    if total == 0 {
        return None;
    }
    let out: Vec<(String, String, u64)> = entries
        .into_iter()
        .map(|(miner, address, w)| {
            let sats = ((w as u128 * PAYOUT_SUBSIDY_SATS as u128)
                / total as u128) as u64;
            (miner, address, sats)
        })
        .filter(|(_, _, sats)| *sats > 0)
        .collect();
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

/// Canonical scores material + the newest window across the pools'
/// `.scores` files. Material = file contents concatenated in sorted
/// filename order (deterministic); window = max attestation window.
fn canonical_scores(home: &Path) -> Option<(String, u64)> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(home)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.starts_with("pool-") && n.ends_with(".scores"))
                .unwrap_or(false)
        })
        .collect();
    if files.is_empty() {
        return None;
    }
    files.sort();
    let mut material = String::new();
    let mut window = 0u64;
    for f in &files {
        let text = std::fs::read_to_string(f).ok()?;
        let v: serde_json::Value = serde_json::from_str(&text).ok()?;
        if let Some(map) = v.as_object() {
            for entry in map.values() {
                if let Some(w) = entry["window"].as_f64() {
                    window = window.max(w as u64);
                }
            }
        }
        material.push_str(&text);
        material.push('\n');
    }
    if window == 0 {
        None
    } else {
        Some((material, window))
    }
}

/// The commitment recorded in the JSONL's last line, if parseable.
fn last_commitment(jsonl: &Path) -> Option<String> {
    let text = std::fs::read_to_string(jsonl).ok()?;
    let last = text.lines().filter(|l| !l.trim().is_empty()).last()?;
    let v: serde_json::Value = serde_json::from_str(last).ok()?;
    // The record does not carry the commitment itself; recompute it
    // from the record's own fields (cheaper than re-running).
    let anchor = super::audit::Anchor {
        window: v["window"].as_u64()?,
        scores_digest: decode32(v["scores_digest"].as_str()?)?,
        split_digest: decode32(v["split_digest"].as_str()?)?,
        entities_digest: decode32(v["entities_digest"].as_str()?)?,
    };
    let c = super::audit::anchor_commitment(
        &anchor,
        v["chain"].as_str()?,
        v["tip"].as_str()?,
    );
    Some(c.iter().map(|b| format!("{b:02x}")).collect())
}

/// The anchor (window + digests) from the JSONL's last line — the
/// payload the on-chain form commits to. The anchor script carries no
/// tip, so a recorded anchor stays valid to mine for later blocks.
fn last_anchor(jsonl: &Path) -> Option<super::audit::Anchor> {
    let text = std::fs::read_to_string(jsonl).ok()?;
    let last = text.lines().filter(|l| !l.trim().is_empty()).last()?;
    let v: serde_json::Value = serde_json::from_str(last).ok()?;
    Some(super::audit::Anchor {
        window: v["window"].as_u64()?,
        scores_digest: decode32(v["scores_digest"].as_str()?)?,
        split_digest: decode32(v["split_digest"].as_str()?)?,
        entities_digest: decode32(v["entities_digest"].as_str()?)?,
    })
}

fn decode32(hex: &str) -> Option<[u8; 32]> {
    if hex.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, chunk) in hex.as_bytes().chunks(2).enumerate() {
        let s = std::str::from_utf8(chunk).ok()?;
        out[i] = u8::from_str_radix(s, 16).ok()?;
    }
    Some(out)
}

// The 80-byte gate is part of the anchor path; reference it so a
// future envelope change recompiles this module.
const _: usize = MAX_OP_RETURN_PAYLOAD;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_accounts_scales_weights_to_the_subsidy() {
        // Integer wire weights, any scale: the amounts are the exact
        // integer shares of the audit subsidy, so the RATIOS mirror the
        // split. 3:2 divides the 50 BTC subsidy exactly.
        let split = serde_json::json!({
            "outputs": [
                {"miner": "miner-1", "address": "tb1q…", "weight": 3},
                {"miner": "miner-2", "address": "bcrt1q…", "weight": 2},
            ]
        });
        let accounts = split_accounts(&split).unwrap();
        assert_eq!(accounts.len(), 2);
        assert_eq!(accounts[0].2, 3_000_000_000);
        assert_eq!(accounts[1].2, 2_000_000_000);
    }

    #[test]
    fn split_accounts_milli_hps_weights_keep_the_ratio() {
        // Regression: the coordinator writes milli-H/s integer weights
        // (e.g. 225_000_000), not normalized ratios — the amounts must
        // still be proportional shares of the subsidy, never
        // weight * subsidy.
        let split = serde_json::json!({
            "outputs": [
                {"miner": "miner-1", "address": "tb1q…",
                 "weight": 225_000_000u64},
                {"miner": "miner-2", "address": "bcrt1q…",
                 "weight": 150_000_000u64},
            ]
        });
        let accounts = split_accounts(&split).unwrap();
        assert_eq!(accounts[0].2, 3_000_000_000, "3:2 of 50 BTC");
        assert_eq!(accounts[1].2, 2_000_000_000);
        // Indivisible splits floor per entry: the total never exceeds
        // the subsidy and drifts by less than one sat per entry.
        let thirds = serde_json::json!({
            "outputs": [
                {"miner": "a", "address": "tb1q…", "weight": 1},
                {"miner": "b", "address": "tb1q…", "weight": 1},
                {"miner": "c", "address": "tb1q…", "weight": 1},
            ]
        });
        let accounts = split_accounts(&thirds).unwrap();
        let total: u64 = accounts.iter().map(|(_, _, s)| s).sum();
        assert!(total <= PAYOUT_SUBSIDY_SATS);
        assert!(
            PAYOUT_SUBSIDY_SATS - total < 3,
            "floor drift is under one sat per entry, got {total}"
        );
    }

    #[test]
    fn split_accounts_rejects_empty_and_shapeless() {
        assert!(split_accounts(&serde_json::json!({"outputs": []})).is_none());
        assert!(split_accounts(
            &serde_json::json!({"outputs": [{"miner": 1}]})
        )
        .is_none());
        // Fractional weights are not the wire format (same policy as
        // the pool server's parse_split); zero weights drop out.
        assert!(split_accounts(&serde_json::json!({
            "outputs": [{"miner": "m", "address": "a", "weight": 0.5}]
        }))
        .is_none());
        assert!(split_accounts(&serde_json::json!({
            "outputs": [{"miner": "m", "address": "a", "weight": 0}]
        }))
        .is_none());
    }

    #[test]
    fn decode32_roundtrips() {
        let hex = "ab".repeat(32);
        let d = decode32(&hex).unwrap();
        assert_eq!(d[0], 0xab);
        assert_eq!(d[31], 0xab);
        assert!(decode32("abcd").is_none());
        assert!(decode32(&"zz".repeat(32)).is_none());
    }

    /// The per-found-block throttle: submit on a new tip, never twice
    /// for the same one.
    #[test]
    fn anchor_submit_throttles_to_new_tips() {
        let tip = "ab".repeat(32);
        assert!(should_submit_tip(&None, &tip));
        let last = Some(tip.clone());
        assert!(!should_submit_tip(&last, &tip));
        let next = "cd".repeat(32);
        assert!(should_submit_tip(&last, &next));
    }

    /// The last recorded anchor round-trips from the JSONL: the on-
    /// chain form can reuse it for later blocks (the anchor script
    /// carries window+digests, no tip).
    #[test]
    fn last_anchor_recovers_the_recorded_anchor() {
        let dir = std::env::temp_dir()
            .join(format!("trail-anchor-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let jsonl = dir.join("payout-audit.jsonl");

        assert!(last_anchor(&jsonl).is_none(), "empty file");

        let anchor = super::super::audit::Anchor {
            window: 42,
            scores_digest: super::super::crypto::sha256(b"scores"),
            split_digest: super::super::crypto::sha256(b"split"),
            entities_digest: super::super::crypto::sha256(b"entities"),
        };
        let record = super::super::audit::anchor_record(
            &anchor,
            "regtest",
            "ab".repeat(32).as_str(),
        );
        std::fs::write(&jsonl, format!("{record}\n")).unwrap();

        let recovered = last_anchor(&jsonl).expect("recovered");
        assert_eq!(recovered, anchor);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Wallet-name matching for the sealing resolver: the pool names
    /// reward wallets "miner-N@<session>" (and plain "miner-N"
    /// elsewhere) — both forms claim the miner; a mere prefix does not.
    #[test]
    fn wallet_match_accepts_plain_and_session_suffixed() {
        assert!(wallet_match("miner-1", "miner-1"));
        assert!(wallet_match("miner-1@97e2f288", "miner-1"));
        assert!(
            !wallet_match("miner-11@97e2f288", "miner-1"),
            "prefix is not a match"
        );
        assert!(!wallet_match("miner-2@97e2f288", "miner-1"));
        assert!(!wallet_match("miner-hd", "miner-1"));
    }

    /// The anchor transaction is assembled in Rust (Core's
    /// createrawtransaction takes "data" as a single string — no
    /// array form — so the multi-OP_RETURN form must be built here):
    /// one input, the anchor script, one OP_RETURN per sealed payload,
    /// and change returning the ENTIRE input (zero fee).
    #[test]
    fn build_anchor_tx_structures_outputs_and_change() {
        let anchor = super::super::audit::Anchor {
            window: 42,
            scores_digest: super::super::crypto::sha256(b"scores"),
            split_digest: super::super::crypto::sha256(b"split"),
            entities_digest: super::super::crypto::sha256(b"entities"),
        };
        let script = super::super::audit::anchor_script(&anchor).unwrap();
        let sealed = vec!["deadbeef".to_string(), "cafe01".to_string()];
        let txid = "ab".repeat(32);
        let hex = super::build_anchor_tx_hex(
            &txid,
            1,
            5_000_000_000,
            &script,
            &sealed,
            "bcrt1qz754rp9kk9vdewx4wm7pstvm0u2rwlgy6276fh",
        )
        .unwrap();
        let bytes: Vec<u8> = (0..hex.len() / 2)
            .map(|j| u8::from_str_radix(&hex[2 * j..2 * j + 2], 16).unwrap())
            .collect();
        let tx: bitcoin::Transaction =
            bitcoin::consensus::encode::deserialize(&bytes).unwrap();
        assert_eq!(tx.input.len(), 1);
        assert_eq!(tx.input[0].previous_output.txid.to_string(), txid);
        assert_eq!(tx.input[0].previous_output.vout, 1);
        assert_eq!(tx.output.len(), 2 + sealed.len());
        assert_eq!(tx.output[0].script_pubkey, script);
        assert!(tx.output[0].script_pubkey.is_op_return());
        for (i, _) in sealed.iter().enumerate() {
            assert!(
                tx.output[1 + i].script_pubkey.is_op_return(),
                "sealed payload {i} rides its own OP_RETURN"
            );
            assert_eq!(tx.output[1 + i].value.to_sat(), 0);
        }
        let last = tx.output.last().unwrap();
        assert_eq!(
            last.value.to_sat(),
            5_000_000_000,
            "zero fee: change returns the entire input"
        );
        assert!(
            !last.script_pubkey.is_op_return(),
            "change is a real address output"
        );
    }

    /// The RPC body types every createrawtransaction param correctly:
    /// inputs as a real array, outputs as a real object, amounts as
    /// numbers — Core rejects string-typed params with a bare 500.
    #[test]
    fn wallet_rpc_body_types_createrawtransaction_params() {
        let inputs =
            format!("[{{\"txid\":\"{}\",\"vout\":{}}}]", "ab".repeat(32), 0);
        let outputs = format!(
            "{{\"data\":\"{}\",\"{}\":{:.8}}}",
            "6a08".to_string() + &"00".repeat(36),
            "bcrt1qz754rp9kk9vdewx4wm7pstvm0u2rwlgy6276fh",
            5_000_000_000u64 as f64 / 1e8
        );
        let body = super::wallet_rpc_body(&[
            "createrawtransaction",
            &inputs,
            &outputs,
        ]);
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["method"], "createrawtransaction");
        let params = v["params"].as_array().unwrap();
        assert!(
            params[0].is_array(),
            "inputs must be an array, got {}",
            params[0]
        );
        assert!(
            params[1].is_object(),
            "outputs must be an object, got {}",
            params[1]
        );
        assert_eq!(
            params[1]["bcrt1qz754rp9kk9vdewx4wm7pstvm0u2rwlgy6276fh"],
            50.0
        );
    }

    /// seal_entities: one sealed output per entity (the whole entity
    /// record, all its legs), unique ephemeral keys, and the payload
    /// opens only with the entity's secret.
    #[test]
    fn seal_entities_roundtrips_and_skips_unresolvable() {
        use secp256k1::{PublicKey, Secp256k1, SecretKey};
        let secp = Secp256k1::new();
        let mut secrets: std::collections::HashMap<String, SecretKey> =
            std::collections::HashMap::new();
        for m in ["miner-1", "miner-2"] {
            secrets.insert(
                m.to_string(),
                SecretKey::new(&mut secp256k1::rand::rngs::OsRng),
            );
        }
        let legs: Vec<super::super::payout::PayoutLeg> =
            ["miner-1", "miner-1", "miner-2", "miner-3-nokey"]
                .iter()
                .map(|m| super::super::payout::PayoutLeg {
                    miner: m.to_string(),
                    address: "tb1qz754rp9kk9vdewx4wm7pstvm0u2rwlgycr8h77"
                        .into(),
                    amount_sats: 1000,
                    pubkey: String::new(),
                    sighash_all: "ab".repeat(32),
                    sighash_single: "cd".repeat(32),
                    signature_single: "ef".repeat(70),
                })
                .collect();
        let by_miner = |l: &super::super::payout::PayoutLeg| l.miner.clone();
        let entities = super::super::entity::group_legs(&legs, 7, &by_miner);
        assert_eq!(entities.len(), 3, "one record per miner entity");

        let resolver = |miner: &str, _addr: &str| -> Option<PublicKey> {
            secrets
                .get(miner)
                .map(|sk| PublicKey::from_secret_key(&secp, sk))
        };
        let sealed = super::seal_entities(&entities, &resolver);
        assert_eq!(sealed.len(), 2, "the nokey miner is skipped");
        assert_eq!(sealed[0].entity, "miner-1");

        // Distinct ephemeral keys per seal.
        let mut eph = std::collections::BTreeSet::new();
        for s in &sealed {
            assert!(eph.insert(s.ephemeral_pubkey.clone()));
            // 33 + 12 + ciphertext(>= record length) + 16 tag.
            assert!(s.payload_hex.len() >= (33 + 12 + 16) * 2, "{}", s.entity);
        }

        // Only the entity's secret opens its payload; the opened
        // plaintext is the COMPLETE entity record (every leg).
        for (i, s) in sealed.iter().enumerate() {
            let bytes: Vec<u8> = (0..s.payload_hex.len() / 2)
                .map(|j| {
                    u8::from_str_radix(&s.payload_hex[2 * j..2 * j + 2], 16)
                        .unwrap()
                })
                .collect();
            let env = super::super::sealed::SealedEnvelope {
                window: 7,
                ephemeral_pubkey: bytes[..33].try_into().unwrap(),
                iv: bytes[33..45].try_into().unwrap(),
                ciphertext: bytes[45..].to_vec(),
            };
            let sk = &secrets[&s.entity];
            let pk = PublicKey::from_secret_key(&secp, sk);
            let opened = super::super::entity::open_record(sk, &pk, &env)
                .expect("owner opens");
            assert_eq!(opened.entity, s.entity);
            assert_eq!(
                opened.legs.len(),
                entities
                    .iter()
                    .find(|e| e.entity == s.entity)
                    .unwrap()
                    .legs
                    .len(),
                "every leg of the entity's record survives the seal"
            );
        }
    }
}
