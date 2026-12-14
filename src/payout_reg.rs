//! Signed payout-address registration over the control topic.
//!
//! Today `chain::ensure_reward_accounts` only writes a machine-local
//! `reward-accounts.json` through a local Core `bitcoind`, so a remote
//! miner without `bitcoind` is verified on the dashboard but never paid.
//! Here the miner derives a deterministic test-vector P2WPKH address
//! in-process (no `bitcoind` required), signs a `payout-register` claim
//! with a persistent per-node secp256k1 payout key, and binds that key
//! to its libp2p peer ID via the v2 `health` heartbeat (`payout_pubkey`).
//! Pool nodes verify the heartbeat binding, domain-separated ECDSA
//! signature, freshness, and chain network before merging the address
//! into `reward-accounts.json` — the file `start_reward_split` already
//! reads every tick.

use secp256k1::{Message, PublicKey, Secp256k1, SecretKey};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::Duration;

use crate::chain::ChainNet;
use crate::heartbeat::HeartbeatSpec;
use crate::jobs::crypto::JobKey;
use crate::topics::MeshTopics;

const DOMAIN: &[u8] = b"gnostr-pool:payout-register:v1:";
/// Registration freshness window (seconds); miners re-publish every 15s.
pub const MAX_AGE_SECS: u64 = 600;
/// Miner re-publish interval (seconds).
pub const PUBLISH_INTERVAL_SECS: u64 = 15;

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

fn hex_decode(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect()
}

/// Child index under `m/44'/1'/0'/0/<index>` for a peer: 100..=999,
/// clear of the local cluster's sequential 0..N-1 reward indices.
pub fn peer_reward_index(peer: &str) -> u32 {
    let digest = Sha256::digest(peer.as_bytes());
    let n = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]);
    100 + (n % 900)
}

/// Derive a peer's deterministic test-vector P2WPKH address in-process
/// (`wpkh(<HD_ACCOUNT_XPRV>/0/<peer_reward_index(peer)>)`), so a miner
/// without Core `bitcoind` still has a recoverable payout address.
pub fn derive_peer_reward_address(peer: &str, net: ChainNet) -> Option<String> {
    use bitcoin::bip32::{ChildNumber, Xpriv};
    use bitcoin::key::CompressedPublicKey;
    use bitcoin::secp256k1::Secp256k1 as BtcSecp256k1;
    use bitcoin::{Address, KnownHrp, PublicKey as BtcPublicKey};

    let secp = BtcSecp256k1::new();
    let account = Xpriv::from_str(crate::chain::HD_ACCOUNT_XPRV).ok()?;
    let child = account
        .derive_priv(
            &secp,
            &[
                ChildNumber::Normal { index: 0 },
                ChildNumber::Normal {
                    index: peer_reward_index(peer),
                },
            ],
        )
        .ok()?;
    let full = BtcPublicKey::from_private_key(&secp, &child.to_priv());
    let compressed = CompressedPublicKey::try_from(full).ok()?;
    let hrp = match net {
        ChainNet::Regtest => KnownHrp::Regtest,
        ChainNet::Testnet5 | ChainNet::Signet => KnownHrp::Testnets,
    };
    Some(Address::p2wpkh(&compressed, hrp).to_string())
}

/// Load (or create, mode 0600) this node's persistent payout signing key.
pub fn load_or_create_payout_key(
    home: &Path,
    node_name: &str,
) -> Option<JobKey> {
    let path = home.join(format!("{node_name}.payout-key"));
    if let Ok(text) = std::fs::read_to_string(&path) {
        let bytes = hex_decode(text.trim())?;
        let secret = SecretKey::from_slice(&bytes).ok()?;
        return Some(JobKey::from_secret(secret));
    }
    let secret = SecretKey::new(&mut rand::thread_rng());
    let _ = std::fs::create_dir_all(home);
    if crate::chain::write_secret(&path, &hex_encode(&secret.secret_bytes()))
        .is_err()
    {
        return None;
    }
    Some(JobKey::from_secret(secret))
}

/// Compressed SEC pubkey of a payout key as lowercase hex (for heartbeats).
pub fn public_key_hex(key: &JobKey) -> String {
    hex_encode(&key.public_key_compressed())
}

/// Domain-separated digest binding peer, ident, chain, address, and ts.
pub fn registration_digest(
    peer: &str,
    ident: &str,
    chain: &str,
    address: &str,
    ts: u64,
) -> [u8; 32] {
    let msg = format!("{peer}:{ident}:{chain}:{address}:{ts}");
    let mut hasher = Sha256::new();
    hasher.update(DOMAIN);
    hasher.update(msg.as_bytes());
    hasher.finalize().into()
}

/// Build a signed `payout-register` control message.
pub fn build_registration(
    key: &JobKey,
    peer: &str,
    ident: &str,
    chain: &str,
    address: &str,
    ts: u64,
) -> Value {
    let digest = registration_digest(peer, ident, chain, address, ts);
    json!({
        "type": "payout-register",
        "peer": peer,
        "pool": ident,
        "chain": chain,
        "address": address,
        "pubkey": hex_encode(&key.public_key_compressed()),
        "ts": ts,
        "sig": hex_encode(&key.sign_der(&digest)),
    })
}

/// Verify a `payout-register` payload against the pool's network and the
/// pubkey the sender bound to `msg.from` in its v2 health heartbeat.
/// Returns `(ident, address)` on acceptance.
pub fn verify_registration(
    v: &Value,
    sender_peer: &str,
    net: ChainNet,
    known_pubkey: Option<&str>,
    now: u64,
) -> Result<(String, String), String> {
    if v.get("type").and_then(Value::as_str) != Some("payout-register") {
        return Err("not a payout-register message".into());
    }
    let peer = v.get("peer").and_then(Value::as_str).unwrap_or("");
    let ident = v.get("pool").and_then(Value::as_str).unwrap_or("");
    let chain = v.get("chain").and_then(Value::as_str).unwrap_or("");
    let address = v.get("address").and_then(Value::as_str).unwrap_or("");
    let pubkey = v.get("pubkey").and_then(Value::as_str).unwrap_or("");
    let sig_hex = v.get("sig").and_then(Value::as_str).unwrap_or("");
    let ts = v.get("ts").and_then(Value::as_u64).unwrap_or(0);

    if peer.is_empty() || peer != sender_peer {
        return Err(
            "registration peer does not match authenticated sender".into()
        );
    }
    if ident.is_empty() || !ident.contains('@') {
        return Err("registration ident missing peer fingerprint".into());
    }
    if chain != net.as_str() {
        return Err(format!(
            "registration chain '{chain}' != '{}'",
            net.as_str()
        ));
    }
    let expected =
        known_pubkey.ok_or("no v2 heartbeat pubkey binding for peer")?;
    if pubkey != expected {
        return Err(
            "registration pubkey does not match heartbeat binding".into()
        );
    }
    if now.abs_diff(ts) > MAX_AGE_SECS {
        return Err("stale payout registration".into());
    }
    let address = ChainNet::validated_payout_addr(address, net)?;
    let pk_bytes = hex_decode(pubkey).ok_or("bad pubkey hex")?;
    let public = PublicKey::from_slice(&pk_bytes).map_err(|e| e.to_string())?;
    let der = hex_decode(sig_hex).ok_or("bad signature hex")?;
    let sig = secp256k1::ecdsa::Signature::from_der(&der)
        .map_err(|e| format!("bad DER signature: {e}"))?;
    let digest = registration_digest(peer, ident, chain, &address, ts);
    Secp256k1::new()
        .verify_ecdsa(&Message::from_digest(digest), &sig, &public)
        .map_err(|_| "payout signature verification failed".to_string())?;
    Ok((ident.to_string(), address))
}

/// Merge one verified `ident -> address` entry into `reward-accounts.json`
/// (atomic tmp+rename so `start_reward_split` never reads a torn write).
pub fn merge_reward_account(
    ipfs_home: &Path,
    ident: &str,
    address: &str,
) -> std::io::Result<bool> {
    let path = ipfs_home.join("reward-accounts.json");
    let mut map: HashMap<String, String> = std::fs::read_to_string(&path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    if map.get(ident).map(String::as_str) == Some(address) {
        return Ok(false);
    }
    map.insert(ident.to_string(), address.to_string());
    let tmp =
        ipfs_home.join(format!(".reward-accounts.{}.tmp", std::process::id()));
    let body = serde_json::to_string_pretty(&map)?;
    std::fs::write(&tmp, body)?;
    std::fs::rename(&tmp, &path)?;
    Ok(true)
}

/// Miner side: publish a signed payout registration every 15s on the
/// control topic. Uses the persistent HTTP client (no curl churn).
pub fn start_miner_payout_publisher(
    api: u16,
    spec: HeartbeatSpec,
    address: String,
    key: JobKey,
    topics: &MeshTopics,
) {
    let control = topics.control.clone();
    std::thread::spawn(move || loop {
        let msg = build_registration(
            &key,
            &spec.peer,
            &spec.ident,
            &spec.chain,
            &address,
            now_secs(),
        );
        crate::pubsub::publish(api, &control, &msg.to_string());
        std::thread::sleep(Duration::from_secs(PUBLISH_INTERVAL_SECS));
    });
}

/// Pool side (first pool node): subscribe to the control topic, bind each
/// peer's `payout_pubkey` from its v2 health heartbeats, verify signed
/// `payout-register` claims, and merge them into `reward-accounts.json`.
pub fn start_pool_payout_registry(
    api: u16,
    ipfs_home: PathBuf,
    net: ChainNet,
    topics: &MeshTopics,
) {
    let control = topics.control.clone();
    std::thread::spawn(move || {
        let (mut sub, rx) = crate::pubsub::spawn_subscription(api, &control);
        let _guard = &mut sub;
        let mut peer_keys: HashMap<String, String> = HashMap::new();
        let mut seen_ts: HashMap<String, u64> = HashMap::new();
        println!("payout registry: verifying signed payout-register claims on {control}");
        for text in rx {
            let Ok(v) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            let Some(peer) = v.get("peer").and_then(Value::as_str) else {
                continue;
            };
            match v.get("type").and_then(Value::as_str) {
                Some("health") => {
                    if let Some(pk) =
                        v.get("payout_pubkey").and_then(Value::as_str)
                    {
                        peer_keys.insert(peer.to_string(), pk.to_string());
                    }
                }
                Some("payout-register") => {
                    let now = now_secs();
                    match verify_registration(
                        &v,
                        peer,
                        net,
                        peer_keys.get(peer).map(String::as_str),
                        now,
                    ) {
                        Ok((ident, address)) => {
                            if seen_ts.get(&ident).is_some_and(|&t| t > now) {
                                continue;
                            }
                            match merge_reward_account(&ipfs_home, &ident, &address) {
                                Ok(true) => {
                                    seen_ts.insert(ident.clone(), now);
                                    println!(
                                        "payout registered: {ident} -> {address} (signature verified)"
                                    );
                                }
                                Ok(false) => {}
                                Err(e) => eprintln!(
                                    "payout registry: could not write reward-accounts.json: {e}"
                                ),
                            }
                        }
                        Err(e) => log::warn!(
                            "payout registry: rejected claim from {peer}: {e}"
                        ),
                    }
                }
                _ => {}
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn in_process_index0_matches_core_payout_consts() {
        use bitcoin::bip32::{ChildNumber, Xpriv};
        use bitcoin::key::CompressedPublicKey;
        use bitcoin::secp256k1::Secp256k1 as BtcSecp256k1;
        use bitcoin::{Address, KnownHrp, PublicKey as BtcPublicKey};
        let secp = BtcSecp256k1::new();
        let account = Xpriv::from_str(crate::chain::HD_ACCOUNT_XPRV).unwrap();
        let child = account
            .derive_priv(
                &secp,
                &[
                    ChildNumber::Normal { index: 0 },
                    ChildNumber::Normal { index: 0 },
                ],
            )
            .unwrap();
        let full = BtcPublicKey::from_private_key(&secp, &child.to_priv());
        let compressed = CompressedPublicKey::try_from(full).unwrap();
        assert_eq!(
            Address::p2wpkh(&compressed, KnownHrp::Testnets).to_string(),
            crate::chain::TESTNET5_PAYOUT_ADDR
        );
        assert_eq!(
            Address::p2wpkh(&compressed, KnownHrp::Regtest).to_string(),
            crate::chain::REGTEST_PAYOUT_ADDR
        );
    }

    #[test]
    fn signed_registration_roundtrip_and_rejections() {
        let key = JobKey::from_seed("payout-test-miner");
        let peer = "12D3KooWTestMinerPeer";
        let ident = "miner-1@3d438682";
        let addr = derive_peer_reward_address(peer, ChainNet::Signet).unwrap();
        assert_ne!(
            addr,
            derive_peer_reward_address("12D3KooWOtherPeer", ChainNet::Signet)
                .unwrap()
        );
        assert_eq!(
            addr,
            derive_peer_reward_address(peer, ChainNet::Signet).unwrap()
        );
        let now = 1_797_280_000u64;
        let msg = build_registration(&key, peer, ident, "signet", &addr, now);
        let pk_hex = hex_encode(&key.public_key_compressed());

        let (got_ident, got_addr) = verify_registration(
            &msg,
            peer,
            ChainNet::Signet,
            Some(&pk_hex),
            now + 5,
        )
        .expect("valid registration verifies");
        assert_eq!(got_ident, ident);
        assert_eq!(got_addr, addr);

        assert!(verify_registration(
            &msg,
            peer,
            ChainNet::Regtest,
            Some(&pk_hex),
            now
        )
        .is_err());
        assert!(verify_registration(
            &msg,
            "12D3KooWSpoof",
            ChainNet::Signet,
            Some(&pk_hex),
            now
        )
        .is_err());
        assert!(verify_registration(&msg, peer, ChainNet::Signet, None, now)
            .is_err());
        let other_pk =
            hex_encode(&JobKey::from_seed("attacker").public_key_compressed());
        assert!(verify_registration(
            &msg,
            peer,
            ChainNet::Signet,
            Some(&other_pk),
            now
        )
        .is_err());
        assert!(verify_registration(
            &msg,
            peer,
            ChainNet::Signet,
            Some(&pk_hex),
            now + MAX_AGE_SECS + 1
        )
        .is_err());

        let mut tampered = msg.clone();
        tampered["address"] = json!(derive_peer_reward_address(
            "12D3KooWAttacker",
            ChainNet::Signet
        )
        .unwrap());
        assert!(verify_registration(
            &tampered,
            peer,
            ChainNet::Signet,
            Some(&pk_hex),
            now
        )
        .is_err());
    }

    #[test]
    fn merge_reward_account_preserves_existing_entries() {
        let dir = std::env::temp_dir()
            .join(format!("gnostr-payout-reg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("reward-accounts.json"),
            r#"{"miner-1@local":"tb1qexisting"}"#,
        )
        .unwrap();
        assert!(
            merge_reward_account(&dir, "miner-1@remote", "tb1qremote").unwrap()
        );
        assert!(!merge_reward_account(&dir, "miner-1@remote", "tb1qremote")
            .unwrap());
        let map: HashMap<String, String> = serde_json::from_str(
            &std::fs::read_to_string(dir.join("reward-accounts.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(map.len(), 2);
        assert_eq!(
            map.get("miner-1@local").map(String::as_str),
            Some("tb1qexisting")
        );
        assert_eq!(
            map.get("miner-1@remote").map(String::as_str),
            Some("tb1qremote")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
