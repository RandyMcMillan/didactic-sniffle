//! # gnostr-pool
//!
//! Async (tokio) bridge between the Stratum V2 mining stack and `kubo-ffi`.
//! Implements Phase 0 of `GNOSTR_POOL_PLAN.md`: IPFS node
//! lifecycle, PubSub publish/subscribe, and DAG put/get as non-blocking tokio
//! operations that can run alongside Sv2 channel tasks.
//!
//! Heavy data (shares, block templates) is stored via [`PoolNode::dag_put`]
//! and only lightweight CIDs flow over PubSub topics.

use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::sync::mpsc;

// ---------------------------------------------------------------------------
// Stratum V2 protocol re-export
// ---------------------------------------------------------------------------

/// The full Stratum V2 protocol surface: subprotocol message types
/// (`sv2::mining_sv2`, `sv2::template_distribution_sv2`,
/// `sv2::common_messages_sv2`, `sv2::job_declaration_sv2`), wire codec
/// (`sv2::codec_sv2`, `sv2::framing_sv2`, `sv2::binary_sv2`), Noise handshake
/// (`sv2::noise_sv2`), and channel abstractions (`sv2::channels_sv2`).
///
/// Note: message types derive the Sv2 *binary* codec traits
/// (`sv2::binary_sv2::Serialize`/`Deserialize`), not serde. DAG storage
/// should carry the canonical binary encoding (compact, decodable by any
/// Sv2 implementation); JSON pubsub announcements use the mirror schemas
/// below ([`ShareAnnouncement`] etc.).
pub use stratum_core as sv2;

// ---------------------------------------------------------------------------
// Pool configuration
// ---------------------------------------------------------------------------

/// Default pubsub topic namespace prefix for the pool.
pub const DEFAULT_TOPIC_PREFIX: &str = "gnostr-pool";
/// Default topic version suffix.
pub const DEFAULT_PROTOCOL_VERSION: &str = "v1";

/// AgentVersion suffix identifying pool nodes on /api/v0/id and the libp2p
/// identify protocol: kubo/0.43.1[/<commit>]/gnostr/pool/v1. This uses
/// kubo's supported `Version.AgentSuffix` config knob — the "kubo/" prefix
/// stays because the transport still is kubo (and kubo tooling keys on
/// that prefix). Literal like the TOPIC_* consts: concat!() cannot compose
/// consts on stable Rust; tests pin the version to DEFAULT_PROTOCOL_VERSION.
pub const AGENT_SUFFIX: &str = "gnostr/pool/v1";

/// The four pubsub topic families (plan §5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TopicKind {
    Shares,
    Templates,
    Blocks,
    Control,
}

impl TopicKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            TopicKind::Shares => "shares",
            TopicKind::Templates => "templates",
            TopicKind::Blocks => "blocks",
            TopicKind::Control => "control",
        }
    }
}

/// Serialization format for pool payloads on pubsub topics and in the DAG.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WireFormat {
    /// JSON text frames (Phase 0 default; what the dashboard parses today).
    Json,
    /// DAG-CBOR blocks (Phase 1 share storage; needs a dag-cbor serde
    /// encoder, CIDs computed by the Kubo `dag put` path).
    DagCbor,
}

/// Tunables for a pool participant node. Defaults match the Phase 0
/// hardcoded values (and the dashboard's expectations).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PoolConfig {
    /// PubSub topic namespace prefix.
    pub topic_prefix: String,
    /// Topic version suffix.
    pub protocol_version: String,
    /// Optional extra namespace segment appended after the version, e.g. a
    /// pool ID or network tag: `<prefix>/<kind>/<version>/<protocol_string>`.
    /// Slashes are trimmed. Unset by default, which yields the bare
    /// `gnostr-pool/<kind>/v1` topics.
    pub protocol_string: Option<String>,
    /// Health heartbeat cadence on the control topic.
    pub heartbeat_interval_secs: u64,
    /// Payload serialization format.
    pub wire_format: WireFormat,
}

impl Default for PoolConfig {
    fn default() -> Self {
        Self {
            topic_prefix: DEFAULT_TOPIC_PREFIX.into(),
            protocol_version: DEFAULT_PROTOCOL_VERSION.into(),
            protocol_string: None,
            heartbeat_interval_secs: 5,
            wire_format: WireFormat::Json,
        }
    }
}

impl PoolConfig {
    /// Full pubsub topic name for a topic family, e.g.
    /// `gnostr-pool/shares/v1`, or `gnostr-pool/shares/v1/<protocol_string>`
    /// when a custom protocol string is set.
    pub fn topic(&self, kind: TopicKind) -> String {
        self.named_topic(kind.as_str())
    }

    /// Topic name for an arbitrary kind string (custom protocol
    /// extensions): `<prefix>/<name>/<version>[/<protocol_string>]`.
    pub fn named_topic(&self, name: &str) -> String {
        let base = format!("{}/{}/{}", self.topic_prefix, name, self.protocol_version);
        match &self.protocol_string {
            Some(s) if !s.trim_matches('/').is_empty() => {
                format!("{}/{}", base, s.trim_matches('/'))
            }
            _ => base,
        }
    }

    /// All four topic names, in the dashboard's display order.
    pub fn topics(&self) -> [String; 4] {
        [
            self.topic(TopicKind::Shares),
            self.topic(TopicKind::Templates),
            self.topic(TopicKind::Blocks),
            self.topic(TopicKind::Control),
        ]
    }
}


// ---------------------------------------------------------------------------
// Default pubsub topic names (plan §5). Kept as consts for static contexts;
// configurable runs derive them from PoolConfig instead.
// ---------------------------------------------------------------------------

// concat!() cannot compose consts on stable Rust, so these stay literal;
// tests::default_config_matches_topic_consts pins them to
// DEFAULT_TOPIC_PREFIX / DEFAULT_PROTOCOL_VERSION.

/// Share CID announcements: one message per submitted share.
pub const TOPIC_SHARES: &str = "gnostr-pool/shares/v1";
/// Block template announcements from the coordinator.
pub const TOPIC_TEMPLATES: &str = "gnostr-pool/templates/v1";
/// Winning block announcements.
pub const TOPIC_BLOCKS: &str = "gnostr-pool/blocks/v1";
/// Pool config / health messages.
pub const TOPIC_CONTROL: &str = "gnostr-pool/control/v1";

// ---------------------------------------------------------------------------
// Message schemas (plan §5). Payloads stay small; heavy data is fetched by
// CID via Bitswap.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ShareAnnouncement {
    pub cid: String,
    pub share_difficulty: f64,
    pub timestamp: u64,
    pub miner_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TemplateAnnouncement {
    pub template_cid: String,
    pub merkle_root: String,
    pub prev_hash: String,
    pub height: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BlockAnnouncement {
    pub block_cid: String,
    pub signature: String,
    pub submitter: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ControlMessage {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(flatten)]
    pub extra: serde_json::Value,
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

#[derive(Debug, Error)]
pub enum Error {
    #[error("kubo-ffi: {0}")]
    Ffi(String),
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
    #[error("task join: {0}")]
    Join(String),
}

impl From<String> for Error {
    fn from(s: String) -> Self {
        Error::Ffi(s)
    }
}

pub type Result<T> = std::result::Result<T, Error>;

// ---------------------------------------------------------------------------
// PoolNode
// ---------------------------------------------------------------------------

/// Default Kubo repo config for a pool participant: PubSub (GossipSub) on,
/// no public bootstrap, loopback swarm on an ephemeral port, no routing
/// (peers are connected explicitly). NAT traversal / public reachability is
/// Phase 5 territory.
pub fn pool_repo_config_json() -> serde_json::Value {
    serde_json::json!({
        "Pubsub": { "Enabled": true, "Router": "gossipsub" },
        "Bootstrap": [],
        "Addresses": {
            "Swarm": ["/ip4/127.0.0.1/tcp/0"],
            "API": [],
            "Gateway": null,
            "Announce": [],
            "AppendAnnounce": [],
            "NoAnnounce": []
        },
        "Routing": { "Type": "none" },
        "Discovery": { "MDNS": { "Enabled": true } },
        // Identify pool nodes: AgentVersion becomes
        // kubo/<ver>[/<commit>]/gnostr/pool/v1.
        "Version": { "AgentSuffix": AGENT_SUFFIX },
        "Swarm": {
            "DisableNatPortMap": true,
            "Transports": {
                "Network": {
                    "QUIC": false,
                    "Relay": false,
                    "WebTransport": false,
                    "WebRTCDirect": false,
                    "Websocket": false
                }
            }
        },
        "AutoTLS": { "Enabled": false }
    })
}

/// A running IPFS node owned by a pool participant, with async accessors
/// suitable for use inside tokio tasks.
#[derive(Clone)]
pub struct PoolNode {
    node: Arc<kubo_ffi::Node>,
}

impl PoolNode {
    /// Initializes a repo at `repo_path` with pool defaults (idempotent) and
    /// starts an online node.
    pub async fn start(repo_path: &str) -> Result<Self> {
        let repo_path = repo_path.to_string();
        tokio::task::spawn_blocking(move || {
            if !std::path::Path::new(&repo_path).join("config").exists() {
                kubo_ffi::init_repo_with_config(
                    &repo_path,
                    &pool_repo_config_json().to_string(),
                )?;
            }
            let node = kubo_ffi::Node::start(&repo_path, true)?;
            Ok::<_, Error>(PoolNode {
                node: Arc::new(node),
            })
        })
        .await
        .map_err(|e| Error::Join(e.to_string()))?
    }

    /// Wraps an existing node handle.
    pub fn from_node(node: kubo_ffi::Node) -> Self {
        PoolNode {
            node: Arc::new(node),
        }
    }

    pub fn peer_id(&self) -> Option<String> {
        self.node.peer_id()
    }

    /// Swarm multiaddrs this node is listening on (without `/p2p/` suffix).
    pub fn listening_addrs(&self) -> Vec<String> {
        self.node
            .listening_addrs()
            .map(|s| {
                s.lines()
                    .filter(|l| !l.is_empty())
                    .map(|l| l.to_string())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Connects to a pool peer by multiaddr (e.g.
    /// `/ip4/127.0.0.1/tcp/4101/p2p/<peer-id>`).
    pub async fn connect(&self, addr: &str) -> Result<()> {
        let node = self.node.clone();
        let addr = addr.to_string();
        tokio::task::spawn_blocking(move || {
            if node.connect(&addr) {
                Ok(())
            } else {
                Err(Error::Ffi(
                    kubo_ffi::last_error().unwrap_or_else(|| format!("connect to {addr} failed")),
                ))
            }
        })
        .await
        .map_err(|e| Error::Join(e.to_string()))?
    }

    /// Stores a codec-tagged block (default use: DAG-CBOR share/template
    /// entries) and returns its CID.
    pub async fn dag_put(&self, codec: &str, data: &[u8], pin: bool) -> Result<String> {
        let node = self.node.clone();
        let codec = codec.to_string();
        let data = data.to_vec();
        tokio::task::spawn_blocking(move || node.dag_put(&codec, &data, pin).map_err(Error::from))
            .await
            .map_err(|e| Error::Join(e.to_string()))?
    }

    /// Fetches the raw block bytes for a CID (Bitswap fetch if not local).
    pub async fn dag_get(&self, cid: &str) -> Result<Vec<u8>> {
        let node = self.node.clone();
        let cid = cid.to_string();
        tokio::task::spawn_blocking(move || node.dag_get(&cid).map_err(Error::from))
            .await
            .map_err(|e| Error::Join(e.to_string()))?
    }

    pub async fn pin_add(&self, cid: &str) -> Result<()> {
        let node = self.node.clone();
        let cid = cid.to_string();
        tokio::task::spawn_blocking(move || node.pin_add(&cid).map_err(Error::from))
            .await
            .map_err(|e| Error::Join(e.to_string()))?
    }

    pub async fn pin_rm(&self, cid: &str) -> Result<()> {
        let node = self.node.clone();
        let cid = cid.to_string();
        tokio::task::spawn_blocking(move || node.pin_rm(&cid).map_err(Error::from))
            .await
            .map_err(|e| Error::Join(e.to_string()))?
    }

    /// Pinned root CIDs.
    pub async fn pin_ls(&self) -> Result<Vec<String>> {
        let node = self.node.clone();
        tokio::task::spawn_blocking(move || node.pin_ls().map_err(Error::from))
            .await
            .map_err(|e| Error::Join(e.to_string()))?
    }

    /// Publishes a JSON-serializable pool message on a PubSub topic.
    pub async fn publish<T: Serialize + Send + 'static>(&self, topic: &str, msg: &T) -> Result<()> {
        let data = serde_json::to_vec(msg)?;
        self.publish_raw(topic, data).await
    }

    /// Publishes raw bytes on a PubSub topic.
    pub async fn publish_raw(&self, topic: &str, data: Vec<u8>) -> Result<()> {
        let node = self.node.clone();
        let topic = topic.to_string();
        tokio::task::spawn_blocking(move || {
            node.pubsub_publish(&topic, &data).map_err(Error::from)
        })
        .await
        .map_err(|e| Error::Join(e.to_string()))?
    }

    /// Subscribes to a PubSub topic. Messages arrive as JSON-deserialized
    /// values on the returned channel; malformed payloads are skipped (a
    /// malicious peer can send garbage — never fail the pump on it).
    pub async fn subscribe<T>(&self, topic: &str, buf: usize) -> Result<mpsc::Receiver<T>>
    where
        T: for<'de> Deserialize<'de> + Send + 'static,
    {
        let rx_raw = self.subscribe_raw(topic, buf).await?;
        let (tx, rx) = mpsc::channel(buf);
        tokio::spawn(async move {
            let mut rx_raw = rx_raw;
            while let Some(msg) = rx_raw.recv().await {
                if let Ok(v) = serde_json::from_slice::<T>(&msg) {
                    if tx.send(v).await.is_err() {
                        break;
                    }
                }
            }
        });
        Ok(rx)
    }

    /// Subscribes to a PubSub topic with raw byte payloads.
    pub async fn subscribe_raw(
        &self,
        topic: &str,
        buf: usize,
    ) -> Result<mpsc::Receiver<Vec<u8>>> {
        let node = self.node.clone();
        let topic = topic.to_string();
        let sub = tokio::task::spawn_blocking(move || node.pubsub_subscribe(&topic))
            .await
            .map_err(|e| Error::Join(e.to_string()))??;

        let (tx, rx) = mpsc::channel(buf);
        // The FFI poll is blocking; run it on a dedicated OS thread so it
        // cannot stall the tokio executor's blocking pool.
        std::thread::spawn(move || loop {
            match sub.next(Duration::from_millis(250)) {
                Ok(Some(msg)) => {
                    if tx.blocking_send(msg.data).is_err() {
                        return; // receiver dropped
                    }
                }
                Ok(None) => {} // poll timeout, loop again
                Err(_) => return, // subscription closed
            }
        });
        Ok(rx)
    }
}

impl std::fmt::Debug for PoolNode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PoolNode")
            .field("peer_id", &self.node.peer_id())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_matches_topic_consts() {
        let cfg = PoolConfig::default();
        assert_eq!(cfg.topic(TopicKind::Shares), TOPIC_SHARES);
        assert_eq!(cfg.topic(TopicKind::Templates), TOPIC_TEMPLATES);
        assert_eq!(cfg.topic(TopicKind::Blocks), TOPIC_BLOCKS);
        assert_eq!(cfg.topic(TopicKind::Control), TOPIC_CONTROL);
    }

    #[test]
    fn agent_suffix_tracks_protocol_version() {
        // AGENT_SUFFIX is a literal (concat! can't compose consts); pin it.
        assert!(AGENT_SUFFIX.ends_with(DEFAULT_PROTOCOL_VERSION));
        assert!(AGENT_SUFFIX.starts_with("gnostr/pool/"));
        let cfg = pool_repo_config_json();
        assert_eq!(
            cfg["Version"]["AgentSuffix"].as_str(),
            Some(AGENT_SUFFIX),
            "pool repo config must carry the agent suffix"
        );
    }

    #[test]
    fn custom_protocol_string_appends() {
        let cfg = PoolConfig {
            protocol_string: Some("pool-42".into()),
            ..Default::default()
        };
        assert_eq!(cfg.topic(TopicKind::Shares), "gnostr-pool/shares/v1/pool-42");
        assert_eq!(cfg.named_topic("nonce1"), "gnostr-pool/nonce1/v1/pool-42");

        // Slashes are trimmed; empty string behaves like unset.
        let cfg = PoolConfig {
            protocol_string: Some("/pool-42/".into()),
            ..Default::default()
        };
        assert_eq!(cfg.topic(TopicKind::Control), "gnostr-pool/control/v1/pool-42");
        let cfg = PoolConfig {
            protocol_string: Some("".into()),
            ..Default::default()
        };
        assert_eq!(cfg.topic(TopicKind::Control), TOPIC_CONTROL);

        // A fully custom namespace, e.g. /gnostr/pool/1.0.0 style.
        let cfg = PoolConfig {
            topic_prefix: "gnostr/pool".into(),
            protocol_version: "1.0.0".into(),
            protocol_string: Some("custom".into()),
            ..Default::default()
        };
        assert_eq!(cfg.topic(TopicKind::Shares), "gnostr/pool/shares/1.0.0/custom");
    }

    #[test]
    fn sv2_messages_are_binary_serializable() {
        // Protocol messages implement the Sv2 binary wire codec, so shares
        // can be stored on the DAG in their canonical wire encoding.
        fn assert_ser<T: sv2::binary_sv2::Serialize>() {}
        assert_ser::<sv2::mining_sv2::SubmitSharesStandard>();
        assert_ser::<sv2::mining_sv2::SubmitSharesExtended<'_>>();
        assert_ser::<sv2::mining_sv2::SubmitSharesSuccess>();
    }
}
