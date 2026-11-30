//! Sealed audit payloads (E1 of the encrypted-audit series): a miner's
//! (or sub-pool's) audit record, encrypted so ONLY the holder of the
//! matching secret key can read it. The pool sees ciphertext; the
//! miner decrypts their complete payout proof; nobody else learns
//! amounts or addresses.
//!
//! Scheme: an ephemeral secp256k1 keypair per seal; ECDH(ephemeral,
//! recipient_pubkey) -> HKDF(salt = window || recipient-fingerprint)
//! -> AES-256-GCM. The window binds the ciphertext to its measurement
//! epoch: decrypting under the wrong epoch fails GCM authentication.
//!
//! Autonomy note: any mesh participant can run this over its own
//! records — a miner seals its share log, a sub-pool (SV2
//! group_channel cohort) seals its channel accounting — and gossip the
//! envelope; aggregation does not require reading the payloads.

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use hkdf::Hkdf;
use secp256k1::ecdh::SharedSecret;
use secp256k1::{PublicKey, Secp256k1, SecretKey};
use sha2::Sha256;

/// One sealed record. `ciphertext` carries the GCM tag inline (13-byte
/// overhead included in its length).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SealedEnvelope {
    pub window: u64,
    /// Compressed ephemeral pubkey — the decryption half of the ECDH.
    pub ephemeral_pubkey: [u8; 33],
    /// 96-bit GCM nonce.
    pub iv: [u8; 12],
    pub ciphertext: Vec<u8>,
}

/// Seal `plaintext` to `recipient`. `window` is authenticated as GCM
/// associated data, so a ciphertext cannot be replayed into another
/// measurement epoch.
pub fn seal(
    recipient: &PublicKey,
    window: u64,
    plaintext: &[u8],
) -> Result<SealedEnvelope, String> {
    let secp = Secp256k1::new();
    let ephemeral = SecretKey::new(&mut rand::rngs::OsRng);
    let ephemeral_pub = PublicKey::from_secret_key(&secp, &ephemeral);
    let shared = SharedSecret::new(recipient, &ephemeral).secret_bytes();
    let key = derive_key(&shared, recipient, window);
    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&key));
    let iv: [u8; 12] = rand::Rng::gen(&mut rand::rngs::OsRng);
    let aad = window.to_be_bytes();
    let ciphertext = cipher
        .encrypt(
            Nonce::from_slice(&iv),
            Payload {
                msg: plaintext,
                aad: &aad,
            },
        )
        .map_err(|e| format!("seal: {e}"))?;
    Ok(SealedEnvelope {
        window,
        ephemeral_pubkey: ephemeral_pub.serialize(),
        iv,
        ciphertext,
    })
}

/// Open a sealed envelope with the recipient's secret key. Fails on
/// wrong key, wrong window, or any ciphertext tampering.
pub fn open(
    recipient_secret: &SecretKey,
    recipient: &PublicKey,
    env: &SealedEnvelope,
) -> Result<Vec<u8>, String> {
    let ephemeral_pub = PublicKey::from_slice(&env.ephemeral_pubkey)
        .map_err(|e| format!("bad ephemeral pubkey: {e}"))?;
    let shared =
        SharedSecret::new(&ephemeral_pub, recipient_secret).secret_bytes();
    let key = derive_key(&shared, recipient, env.window);
    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&key));
    let aad = env.window.to_be_bytes();
    cipher
        .decrypt(
            Nonce::from_slice(&env.iv),
            Payload {
                msg: env.ciphertext.as_slice(),
                aad: &aad,
            },
        )
        .map_err(|e| format!("open: {e}"))
}

/// HKDF over the ECDH shared point, salted with the window and the
/// recipient fingerprint — domain-separated per epoch per miner.
fn derive_key(
    shared: &[u8; 32],
    recipient: &PublicKey,
    window: u64,
) -> [u8; 32] {
    let mut salt = Vec::with_capacity(8 + 33);
    salt.extend_from_slice(&window.to_be_bytes());
    salt.extend_from_slice(&recipient.serialize());
    let hk = Hkdf::<Sha256>::new(Some(&salt), shared);
    let mut out = [0u8; 32];
    let _ = hk.expand(b"gnostr-pool sealed audit v1", &mut out);
    out
}

/// DETERMINISTIC seal for the coinjoin memo anchors (docs/COINJOIN.md):
/// every orchestrator rebuilds the identical join transaction per
/// height, so the ciphertext must reproduce byte-for-byte — `seal`'s
/// OsRng ephemeral would fork the economy into one transaction per
/// orchestrator. The ephemeral secret and IV are HKDF-derived over the
/// pool memo key, the tip, the recipient, and the PLAINTEXT HASH:
/// identical inputs reproduce identical ciphertext (same
/// key+nonce+plaintext — safe), and a distinct plaintext yields a
/// distinct nonce via its hash (no GCM nonce reuse under one key).
///
/// Confidentiality: recomputing the ephemeral needs the pool memo key
/// AND the plaintext hash, so the envelope alone opens only for the
/// recipient. With a SECRET pool memo key that is real secrecy (the
/// pool authored the memo, so pool-side knowledge is no loss); the
/// demo key is public (same status as the `pleb` RPC credentials),
/// which makes low-entropy memos dictionary-attackable — demo
/// networks only. The key is a parameter exactly so deployments
/// inject a secret.
pub fn seal_deterministic(
    pool_memo_key: &[u8; 32],
    recipient: &PublicKey,
    window: u64,
    tip: &[u8; 32],
    plaintext: &[u8],
) -> Result<SealedEnvelope, String> {
    let secp = Secp256k1::new();
    let pt_hash = super::crypto::sha256(plaintext);
    let ikm = memo_ikm(recipient, window, tip, &pt_hash);
    let ephemeral = derive_ephemeral(pool_memo_key, &ikm)?;
    let ephemeral_pub = PublicKey::from_secret_key(&secp, &ephemeral);
    let shared = SharedSecret::new(recipient, &ephemeral).secret_bytes();
    let key = derive_memo_key(&shared, recipient, window, tip);
    let iv = derive_memo_iv(pool_memo_key, &ikm);
    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&key));
    let mut aad = Vec::with_capacity(8 + 32);
    aad.extend_from_slice(&window.to_be_bytes());
    aad.extend_from_slice(tip);
    let ciphertext = cipher
        .encrypt(
            Nonce::from_slice(&iv),
            Payload {
                msg: plaintext,
                aad: &aad,
            },
        )
        .map_err(|e| format!("seal_deterministic: {e}"))?;
    Ok(SealedEnvelope {
        window,
        ephemeral_pubkey: ephemeral_pub.serialize(),
        iv,
        ciphertext,
    })
}

/// Open a deterministic memo envelope. The tip is required: it rides
/// the key salt and the AAD, so a memo lifted under a different
/// parent block fails authentication. The pool memo key is NOT
/// needed — the recipient's secret is the whole authority.
pub fn open_memo(
    recipient_secret: &SecretKey,
    recipient: &PublicKey,
    env: &SealedEnvelope,
    tip: &[u8; 32],
) -> Result<Vec<u8>, String> {
    let ephemeral_pub = PublicKey::from_slice(&env.ephemeral_pubkey)
        .map_err(|e| format!("bad ephemeral pubkey: {e}"))?;
    let shared =
        SharedSecret::new(&ephemeral_pub, recipient_secret).secret_bytes();
    let key = derive_memo_key(&shared, recipient, env.window, tip);
    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&key));
    let mut aad = Vec::with_capacity(8 + 32);
    aad.extend_from_slice(&env.window.to_be_bytes());
    aad.extend_from_slice(tip);
    cipher
        .decrypt(
            Nonce::from_slice(&env.iv),
            Payload {
                msg: env.ciphertext.as_slice(),
                aad: &aad,
            },
        )
        .map_err(|e| format!("open_memo: {e}"))
}

/// The shared input to the ephemeral/IV derivations: tip, recipient,
/// plaintext hash, window — everything the ciphertext commits to.
fn memo_ikm(
    recipient: &PublicKey,
    window: u64,
    tip: &[u8; 32],
    pt_hash: &[u8; 32],
) -> Vec<u8> {
    let mut ikm = Vec::with_capacity(32 + 33 + 32 + 8);
    ikm.extend_from_slice(tip);
    ikm.extend_from_slice(&recipient.serialize());
    ikm.extend_from_slice(pt_hash);
    ikm.extend_from_slice(&window.to_be_bytes());
    ikm
}

/// HKDF(pool memo key, ikm) -> a valid secp256k1 secret. The counter
/// loop is total: an out-of-range draw (probability ~2^-128) re-derives
/// with the next counter, deterministically.
fn derive_ephemeral(
    pool_memo_key: &[u8; 32],
    ikm: &[u8],
) -> Result<SecretKey, String> {
    let hk = Hkdf::<Sha256>::new(Some(pool_memo_key), ikm);
    for counter in 0u8..=u8::MAX {
        let mut info = b"gnostr-pool memo ephemeral v1".to_vec();
        info.push(counter);
        let mut out = [0u8; 32];
        let _ = hk.expand(&info, &mut out);
        if let Ok(sk) = SecretKey::from_slice(&out) {
            return Ok(sk);
        }
    }
    Err("memo ephemeral derivation failed".into())
}

/// The IV half of the deterministic derivation — same ikm, distinct
/// domain, so key material and nonce never share an HKDF output.
fn derive_memo_iv(pool_memo_key: &[u8; 32], ikm: &[u8]) -> [u8; 12] {
    let hk = Hkdf::<Sha256>::new(Some(pool_memo_key), ikm);
    let mut out = [0u8; 12];
    let _ = hk.expand(b"gnostr-pool memo iv v1", &mut out);
    out
}

/// HKDF over the memo ECDH shared point, salted with window,
/// recipient, and tip — domain-separated from the audit envelopes.
fn derive_memo_key(
    shared: &[u8; 32],
    recipient: &PublicKey,
    window: u64,
    tip: &[u8; 32],
) -> [u8; 32] {
    let mut salt = Vec::with_capacity(8 + 33 + 32);
    salt.extend_from_slice(&window.to_be_bytes());
    salt.extend_from_slice(&recipient.serialize());
    salt.extend_from_slice(tip);
    let hk = Hkdf::<Sha256>::new(Some(&salt), shared);
    let mut out = [0u8; 32];
    let _ = hk.expand(b"gnostr-pool coinjoin memo v1", &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use secp256k1::rand;

    fn keypair() -> (SecretKey, PublicKey) {
        let secp = Secp256k1::new();
        let sk = SecretKey::new(&mut rand::rngs::OsRng);
        let pk = PublicKey::from_secret_key(&secp, &sk);
        (sk, pk)
    }

    fn fixture_leg() -> String {
        "{\"miner\":\"miner-1\",\"address\":\"tb1qz754rp9kk9vdewx4wm7pstvm0u2rwlgycr8h77\",\
         \"amount_sats\":140000,\"window\":1794930536}"
            .to_string()
    }

    #[test]
    fn seal_open_roundtrip() {
        let (sk, pk) = keypair();
        let env = seal(&pk, 1794930536, fixture_leg().as_bytes()).unwrap();
        let plain = open(&sk, &pk, &env).unwrap();
        assert_eq!(plain, fixture_leg().as_bytes());
    }

    #[test]
    fn wrong_key_fails() {
        let (_, pk) = keypair();
        let (other_sk, other_pk) = keypair();
        let env = seal(&pk, 7, b"secret").unwrap();
        assert!(open(&other_sk, &other_pk, &env).is_err());
    }

    #[test]
    fn wrong_window_fails_gcm_auth() {
        let (sk, pk) = keypair();
        let mut env = seal(&pk, 7, b"secret").unwrap();
        env.window = 8; // replay into the next epoch
        assert!(open(&sk, &pk, &env).is_err());
    }

    #[test]
    fn tampered_ciphertext_fails() {
        let (sk, pk) = keypair();
        let mut env = seal(&pk, 7, b"secret").unwrap();
        let mid = env.ciphertext.len() / 2;
        env.ciphertext[mid] ^= 0x01;
        assert!(open(&sk, &pk, &env).is_err());
    }

    #[test]
    fn envelopes_are_unique_per_seal_even_for_same_plaintext() {
        let (_, pk) = keypair();
        let a = seal(&pk, 7, b"same").unwrap();
        let b = seal(&pk, 7, b"same").unwrap();
        assert_ne!(a.ephemeral_pubkey, b.ephemeral_pubkey);
        assert_ne!(a.ciphertext, b.ciphertext);
    }

    /// Visual proof: the sealed form of one leg — run with
    /// `cargo test -- --nocapture`.
    #[test]
    fn sealed_visual_proof() {
        let (sk, pk) = keypair();
        let env = seal(&pk, 1794930536, fixture_leg().as_bytes()).unwrap();
        let eph: String = env
            .ephemeral_pubkey
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let ct: String =
            env.ciphertext.iter().map(|b| format!("{b:02x}")).collect();
        println!("\n=== sealed audit envelope (window {}) ===", env.window);
        println!("plaintext leg : {}", fixture_leg());
        println!("ephemeral key : {eph}");
        println!(
            "iv            : {}",
            env.iv
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        );
        println!("ciphertext    : {ct}");
        println!(
            "envelope size : {} bytes (fits one non-standard OP_RETURN)",
            33 + 12 + env.ciphertext.len()
        );
        let round = open(&sk, &pk, &env).unwrap();
        println!("open OK       : {}", String::from_utf8_lossy(&round));
        assert_eq!(round, fixture_leg().as_bytes(), "the envelope round-trips");
        let (other_sk, other_pk) = keypair();
        assert!(
            open(&other_sk, &other_pk, &env).is_err(),
            "a non-owner key must NOT open the envelope"
        );
    }

    const MEMO_KEY: [u8; 32] = [7u8; 32];
    const TIP: [u8; 32] = [42u8; 32];

    #[test]
    fn deterministic_seal_reproduces_byte_identical_envelopes() {
        let (_, pk) = keypair();
        let a = seal_deterministic(&MEMO_KEY, &pk, 9, &TIP, b"memo").unwrap();
        let b = seal_deterministic(&MEMO_KEY, &pk, 9, &TIP, b"memo").unwrap();
        assert_eq!(a, b, "every orchestrator must rebuild the same bytes");
    }

    #[test]
    fn memo_roundtrip_opens_with_recipient_secret_only() {
        let (sk, pk) = keypair();
        let env =
            seal_deterministic(&MEMO_KEY, &pk, 9, &TIP, b"for you").unwrap();
        let plain = open_memo(&sk, &pk, &env, &TIP).unwrap();
        assert_eq!(plain, b"for you");
    }

    #[test]
    fn memo_wrong_key_fails() {
        let (_, pk) = keypair();
        let (other_sk, other_pk) = keypair();
        let env =
            seal_deterministic(&MEMO_KEY, &pk, 9, &TIP, b"for you").unwrap();
        assert!(open_memo(&other_sk, &other_pk, &env, &TIP).is_err());
    }

    #[test]
    fn memo_wrong_tip_fails() {
        let (sk, pk) = keypair();
        let env =
            seal_deterministic(&MEMO_KEY, &pk, 9, &TIP, b"for you").unwrap();
        let other_tip = [43u8; 32];
        assert!(
            open_memo(&sk, &pk, &env, &other_tip).is_err(),
            "a memo replayed under another parent block must fail"
        );
    }

    #[test]
    fn memo_wrong_window_fails() {
        let (sk, pk) = keypair();
        let mut env =
            seal_deterministic(&MEMO_KEY, &pk, 9, &TIP, b"for you").unwrap();
        env.window = 10;
        assert!(open_memo(&sk, &pk, &env, &TIP).is_err());
    }

    #[test]
    fn memo_tampered_ciphertext_fails() {
        let (sk, pk) = keypair();
        let mut env =
            seal_deterministic(&MEMO_KEY, &pk, 9, &TIP, b"for you").unwrap();
        let mid = env.ciphertext.len() / 2;
        env.ciphertext[mid] ^= 0x01;
        assert!(open_memo(&sk, &pk, &env, &TIP).is_err());
    }

    #[test]
    fn distinct_plaintext_distinct_nonce_and_ciphertext() {
        let (_, pk) = keypair();
        let a = seal_deterministic(&MEMO_KEY, &pk, 9, &TIP, b"one").unwrap();
        let b = seal_deterministic(&MEMO_KEY, &pk, 9, &TIP, b"two").unwrap();
        assert_ne!(a.iv, b.iv, "no GCM nonce reuse under one derived key");
        assert_ne!(a.ciphertext, b.ciphertext);
    }

    #[test]
    fn distinct_recipient_distinct_ciphertext() {
        let (_, pk1) = keypair();
        let (_, pk2) = keypair();
        let a = seal_deterministic(&MEMO_KEY, &pk1, 9, &TIP, b"same").unwrap();
        let b = seal_deterministic(&MEMO_KEY, &pk2, 9, &TIP, b"same").unwrap();
        assert_ne!(a.ephemeral_pubkey, b.ephemeral_pubkey);
        assert_ne!(a.ciphertext, b.ciphertext);
    }
}
