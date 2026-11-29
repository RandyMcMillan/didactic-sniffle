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
}
