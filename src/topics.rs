//! Kubo pubsub topic codec: multibase base64url ("u"-prefixed, unpadded) —
//! the wire form of pubsub topic names and message `data` fields.
//!
//! Extracted from the `gnostr-time-sync` and `gnostr-hashrate` binaries so
//! both sides of the mesh speak one codec. Pure functions, no I/O.

/// base64url-encode without padding + multibase "u" prefix (kubo pubsub
/// topic form).
pub fn encode_topic(t: &str) -> String {
    const TBL: &[u8] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::from("u");
    for chunk in t.as_bytes().chunks(3) {
        let n = chunk.iter().fold(0u32, |acc, &c| (acc << 8) | c as u32)
            << (8 * (3 - chunk.len()));
        let chars = match chunk.len() {
            3 => 4,
            2 => 3,
            _ => 2,
        };
        for i in 0..chars {
            out.push(TBL[((n >> (18 - 6 * i)) & 63) as usize] as char);
        }
    }
    out
}

/// Decode a multibase base64url ("u"-prefixed, unpadded) string. Tolerates a
/// missing "u" prefix; returns `None` on invalid characters.
pub fn decode_base64url(s: &str) -> Option<Vec<u8>> {
    let s = s.strip_prefix('u').unwrap_or(s);
    let val = |c: u8| -> Option<u32> {
        match c {
            b'A'..=b'Z' => Some((c - b'A') as u32),
            b'a'..=b'z' => Some((c - b'a' + 26) as u32),
            b'0'..=b'9' => Some((c - b'0' + 52) as u32),
            b'-' => Some(62),
            b'_' => Some(63),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let mut acc = 0u32;
    let mut bits = 0u32;
    for &c in s.as_bytes() {
        acc = (acc << 6) | val(c)?;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// --protocol segregation: the same string derives the same topics on
    /// every node; a different string yields a disjoint namespace; and the
    /// raw string never appears in any wire value.
    #[test]
    fn protocol_string_derives_private_segregated_topics() {
        let a1 = MeshTopics::derive(Some("satoshi"), "regtest");
        let a2 = MeshTopics::derive(Some("  satoshi  "), "regtest");
        let b = MeshTopics::derive(Some("nakamoto"), "regtest");

        assert_eq!(a1.proto_id, a2.proto_id, "whitespace-insensitive");
        assert_eq!(a1.control, a2.control);
        assert_ne!(a1.control, b.control, "different string, different mesh");
        assert_eq!(a1.key, a2.key);
        assert!(a1.key.is_some());

        // Every wire value is the derived key form; the raw string is absent.
        for t in a1.all().iter().map(|s| *s).chain([a1.proto_id.as_str()]) {
            assert!(t.contains(&a1.key.clone().unwrap()), "{t}");
            assert!(!t.contains("satoshi"), "raw protocol string leaked: {t}");
        }

        // Chain scoping: same protocol, different chain — disjoint meshes.
        let t5 = MeshTopics::derive(Some("satoshi"), "testnet5");
        assert_ne!(
            a1.control, t5.control,
            "same protocol, different chain: no shared topic"
        );
        assert_ne!(a1.proto_id, t5.proto_id);
        assert!(
            a1.control.ends_with("/regtest")
                && t5.control.ends_with("/testnet5")
        );

        // No flag: the build-time default namespace, chain appended.
        let d = MeshTopics::derive(None, "regtest");
        assert!(d.key.is_none());
        assert_eq!(
            d.proto_id,
            format!("{}/regtest", env!("GNOSTR_POOL_PROTO_ID"))
        );
        assert_eq!(
            d.control,
            format!("{}/regtest", env!("GNOSTR_POOL_TOPIC_CONTROL"))
        );

        // Empty chain: the unscoped legacy form (backwards compatible).
        let legacy = MeshTopics::derive(None, "");
        assert_eq!(legacy.proto_id, env!("GNOSTR_POOL_PROTO_ID"));
        assert_eq!(legacy.control, env!("GNOSTR_POOL_TOPIC_CONTROL"));

        // The child-process form (key only) reproduces the same topics,
        // including the private transaction channel.
        let from_key =
            MeshTopics::from_key(&a1.key.clone().unwrap(), "regtest");
        assert_eq!(from_key.control, a1.control);
        assert_eq!(from_key.proto_id, a1.proto_id);
        assert_eq!(
            from_key.transactions.as_deref(),
            Some(
                format!(
                    "gnostr-pool/transactions/{}/regtest",
                    a1.key.clone().unwrap()
                )
                .as_str()
            )
        );
        assert!(d.transactions.is_none(), "no public transaction topic");
    }

    /// Chain segregation on the default namespace: two chains never share
    /// a topic, and the chain suffix lands on every topic + the proto id.
    #[test]
    fn chain_scopes_every_default_topic() {
        let r = MeshTopics::derive(None, "regtest");
        let t = MeshTopics::derive(None, "testnet5");
        for (a, b) in r.all().iter().zip(t.all().iter()) {
            assert_ne!(a, b);
        }
        assert!(r.transactions.is_none() && t.transactions.is_none());
        assert_eq!(
            r.shares,
            format!("{}/regtest", env!("GNOSTR_POOL_TOPIC_SHARES"))
        );
        assert_eq!(
            r.hashrate,
            format!("{}/regtest", env!("GNOSTR_POOL_TOPIC_HASHRATE"))
        );
        assert_eq!(
            r.proto_id,
            format!("{}/regtest", env!("GNOSTR_POOL_PROTO_ID"))
        );
    }

    #[test]
    fn roundtrip_various_lengths() {
        for s in [
            "",
            "g",
            "gn",
            "gno",
            "gnos",
            "gnostr",
            "gnostr-pool/shares/v1",
            "gnostr-pool/control/v1",
        ] {
            assert_eq!(
                decode_base64url(&encode_topic(s)).unwrap(),
                s.as_bytes()
            );
        }
    }

    #[test]
    fn known_vector() {
        // "gnostr" -> base64url "Z25vc3Ry" -> multibase "uZ25vc3Ry".
        assert_eq!(encode_topic("gnostr"), "uZ25vc3Ry");
        assert_eq!(decode_base64url("uZ25vc3Ry").unwrap(), b"gnostr");
    }

    #[test]
    fn decode_tolerates_missing_prefix() {
        assert_eq!(decode_base64url("Z25vc3Ry").unwrap(), b"gnostr");
    }

    #[test]
    fn decode_rejects_invalid_chars() {
        assert!(decode_base64url("uZ25vc3Ry!").is_none());
        assert!(decode_base64url("uZ2=5vc3Ry").is_none());
    }
}

/// Runtime mesh topics. `None` is the build-time namespace (from
/// `[pool] protocol` in Cargo.toml — backwards compatible). `Some(s)`
/// derives a segregated namespace from the SHA-256 of the string: the raw
/// value is private and never appears on the wire, in logs, or in
/// heartbeats — only the 16-hex-char key does.
///
/// Every topic and the protocol id carry a chain component (e.g.
/// `regtest`, `testnet5`) so meshes on different bitcoin networks can
/// coexist on one LAN without exchanging a single message: a regtest
/// node joins `gnostr-pool/shares/v1/regtest`, a testnet5 node joins
/// `gnostr-pool/shares/v1/testnet5`. An empty chain keeps the unscoped
/// legacy form (`gnostr-pool/shares/v1`) — used by tools that predate
/// the scoping.
#[derive(Clone, Debug)]
pub struct MeshTopics {
    /// The derived 16-hex key when a custom protocol is in use (`None`
    /// for the default public topics). Passed to child processes instead
    /// of the private string.
    pub key: Option<String>,
    pub proto_id: String,
    /// Private transaction channel (`Some` only with a custom protocol):
    /// raw-tx payloads a wallet publishes; the orchestrator's tx bridge
    /// forwards them into rbitcoin. No default public form — the default
    /// mesh has no transaction topic.
    pub transactions: Option<String>,
    pub shares: String,
    pub templates: String,
    pub blocks: String,
    pub control: String,
    pub mempool: String,
    pub hashrate: String,
}

/// Append the chain component to a topic or protocol id: `.../v1`
/// becomes `.../v1/regtest`. An empty or whitespace-only chain leaves
/// the value unchanged (the unscoped legacy form).
fn scoped(base: String, chain: &str) -> String {
    let chain = chain.trim();
    if chain.is_empty() {
        base
    } else {
        format!("{base}/{chain}")
    }
}

impl MeshTopics {
    pub fn derive(custom: Option<&str>, chain: &str) -> Self {
        let default = || Self {
            key: None,
            proto_id: scoped(env!("GNOSTR_POOL_PROTO_ID").into(), chain),
            transactions: None,
            shares: scoped(env!("GNOSTR_POOL_TOPIC_SHARES").into(), chain),
            templates: scoped(
                env!("GNOSTR_POOL_TOPIC_TEMPLATES").into(),
                chain,
            ),
            blocks: scoped(env!("GNOSTR_POOL_TOPIC_BLOCKS").into(), chain),
            control: scoped(env!("GNOSTR_POOL_TOPIC_CONTROL").into(), chain),
            mempool: scoped(env!("GNOSTR_POOL_TOPIC_MEMPOOL").into(), chain),
            hashrate: scoped(env!("GNOSTR_POOL_TOPIC_HASHRATE").into(), chain),
        };
        let Some(s) = custom.map(str::trim).filter(|s| !s.is_empty()) else {
            return default();
        };
        use sha2::{Digest, Sha256};
        let key: String =
            Sha256::digest(format!("gnostr-pool:protocol:{s}").as_bytes())
                .iter()
                .take(8)
                .map(|b| format!("{b:02x}"))
                .collect();
        Self::from_key(&key, chain)
    }

    /// Rebuild the custom-protocol topics from a derived key (the form
    /// passed to child processes on the command line — never the raw
    /// protocol string).
    pub fn from_key(key: &str, chain: &str) -> Self {
        let topic =
            |kind: &str| scoped(format!("gnostr-pool/{kind}/{key}"), chain);
        Self {
            key: Some(key.to_string()),
            proto_id: scoped(format!("gnostr-pool/{key}"), chain),
            transactions: Some(scoped(
                format!("gnostr-pool/transactions/{key}"),
                chain,
            )),
            shares: topic("shares"),
            templates: topic("templates"),
            blocks: topic("blocks"),
            control: topic("control"),
            mempool: topic("mempool"),
            hashrate: topic("hashrate"),
        }
    }

    /// Every topic a mesh node joins, control included.
    pub fn all(&self) -> [&str; 6] {
        [
            &self.shares,
            &self.templates,
            &self.blocks,
            &self.control,
            &self.mempool,
            &self.hashrate,
        ]
    }
}
