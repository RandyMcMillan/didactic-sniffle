//! # ipfs-pool
//!
//! Async (tokio) bridge between the Stratum V2 mining stack and `kubo-ffi`.
//! Implements Phase 0 of `IPFS_DECENTRALIZED_MINING_POOL_PLAN.md`: IPFS node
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
// PubSub topics (plan §5)
// ---------------------------------------------------------------------------

/// Share CID announcements: one message per submitted share.
pub const TOPIC_SHARES: &str = "ipfs-pool/shares/v1";
/// Block template announcements from the coordinator.
pub const TOPIC_TEMPLATES: &str = "ipfs-pool/templates/v1";
/// Winning block announcements.
pub const TOPIC_BLOCKS: &str = "ipfs-pool/blocks/v1";
/// Pool config / health messages.
pub const TOPIC_CONTROL: &str = "ipfs-pool/control/v1";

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
