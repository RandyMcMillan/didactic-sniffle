//! Backend abstraction for the pool's in-process mesh nodes (#49 — the
//! plan lives in docs/CIPFS_MIGRATION.md). One trait over the node
//! operations the pool actually uses (surveyed across dashboard.rs,
//! ipfs_node.rs, sidecars.rs), implemented by the kubo Go FFI (the
//! default) and by the cipfs crate (feature `cipfs-backend`).
//!
//! Signatures are Result-normalized here on purpose: the kubo FFI's
//! Option/bool returns and the cipfs crate's Results both map into one
//! shape, so consumers stop caring which stack is underneath.
//! (Named NodeOps, not MeshNode: ipfs_node::MeshNode is the pool's
//! launched-node RECORD — name/ports/peer/handle — and stays.)

use std::time::Duration;

/// A free loopback TCP port, probed by binding :0 and releasing. Used
/// where a backend needs a CONCRETE port in its config — the c-ipfs
/// embedded start segfaults on tcp/0 (open upstream).
pub fn free_loopback_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .map(|a| a.port())
        .expect("probe a free loopback port")
}

/// One pubsub message, backend-agnostic.
#[derive(Debug)]
pub struct MeshMessage {
    /// Sender peer id (empty when the backend cannot attribute it).
    pub from: String,
    pub data: Vec<u8>,
}

/// An active pubsub subscription; dropping it unsubscribes.
pub trait MeshSubscription: Send {
    fn next(&self, timeout: Duration) -> Result<Option<MeshMessage>, String>;
}

/// The node operations the pool uses. Implementations normalize their
/// native error shapes into Err(String).
pub trait NodeOps: Send + Sync {
    fn peer_id(&self) -> Result<String, String>;
    fn connect(&self, addr: &str) -> Result<(), String>;
    fn pubsub_publish(&self, topic: &str, data: &[u8]) -> Result<(), String>;
    fn pubsub_subscribe(
        &self,
        topic: &str,
    ) -> Result<Box<dyn MeshSubscription>, String>;
    fn pubsub_peers(&self, topic: &str) -> Result<Vec<String>, String>;
    /// Add raw bytes to unixfs, returning the CID (the discovery
    /// sidecar publishes the proto id this way). Both backends bottom
    /// out in the same C entry point (ipfs_ffi_unixfs_add_bytes).
    fn unixfs_add(&self, data: &[u8]) -> Result<String, String>;
    fn start_api(&self, multiaddr: &str) -> Result<String, String>;
    fn add_static(&self, prefix: &str, dir: &str) -> Result<(), String>;
    fn stop(&self);
}

// ---------------------------------------------------------------------------
// kubo (default backend)
// ---------------------------------------------------------------------------

/// The kubo Go FFI node behind the trait. Wraps `crate::Node`; the FFI
/// constructor stays where it is (ipfs_node/dashboard start nodes with
/// their own repo configs and hand the handle here).
pub struct KuboNode {
    node: crate::Node,
}

impl KuboNode {
    pub fn new(node: crate::Node) -> Self {
        Self { node }
    }
}

impl MeshSubscription for crate::PubSubSubscription {
    fn next(&self, timeout: Duration) -> Result<Option<MeshMessage>, String> {
        crate::PubSubSubscription::next(self, timeout).map(|opt| {
            opt.map(|m| MeshMessage {
                from: m.from,
                data: m.data,
            })
        })
    }
}

impl NodeOps for KuboNode {
    fn peer_id(&self) -> Result<String, String> {
        self.node
            .peer_id()
            .ok_or_else(|| "peer id unavailable".to_string())
    }

    fn connect(&self, addr: &str) -> Result<(), String> {
        if self.node.connect(addr) {
            Ok(())
        } else {
            Err(format!("connect {addr} failed"))
        }
    }

    fn pubsub_publish(&self, topic: &str, data: &[u8]) -> Result<(), String> {
        self.node.pubsub_publish(topic, data)
    }

    fn pubsub_subscribe(
        &self,
        topic: &str,
    ) -> Result<Box<dyn MeshSubscription>, String> {
        Ok(Box::new(self.node.pubsub_subscribe(topic)?))
    }

    fn pubsub_peers(&self, topic: &str) -> Result<Vec<String>, String> {
        self.node.pubsub_peers(topic)
    }

    fn unixfs_add(&self, data: &[u8]) -> Result<String, String> {
        self.node.unixfs_add_bytes(data)
    }

    fn start_api(&self, multiaddr: &str) -> Result<String, String> {
        self.node
            .start_api(multiaddr)
            .ok_or_else(|| "start_api failed".to_string())
    }

    fn add_static(&self, prefix: &str, dir: &str) -> Result<(), String> {
        if self.node.add_static(prefix, dir) {
            Ok(())
        } else {
            Err(format!("add_static {prefix} failed"))
        }
    }

    fn stop(&self) {
        self.node.stop()
    }
}

// ---------------------------------------------------------------------------
// cipfs (feature cipfs-backend)
// ---------------------------------------------------------------------------

/// The c-ipfs C stack (libipfs.a) behind the trait. `cipfs::Node::stop`
/// consumes the node, so the handle lives in a Mutex<Option<_>> and
/// `stop(&self)` takes it out; every other call borrows it.
#[cfg(feature = "cipfs-backend")]
pub struct CipfsNode {
    node: std::sync::Mutex<Option<cipfs::Node>>,
}

#[cfg(feature = "cipfs-backend")]
impl CipfsNode {
    pub fn new(node: cipfs::Node) -> Self {
        Self {
            node: std::sync::Mutex::new(Some(node)),
        }
    }

    fn with<R>(
        &self,
        f: impl FnOnce(&cipfs::Node) -> Result<R, cipfs::Error>,
    ) -> Result<R, String> {
        let guard = self
            .node
            .lock()
            .map_err(|_| "node lock poisoned".to_string())?;
        let node = guard.as_ref().ok_or_else(|| "node stopped".to_string())?;
        f(node).map_err(|e| e.0)
    }
}

#[cfg(feature = "cipfs-backend")]
struct CipfsSubscription(cipfs::Subscription);

#[cfg(feature = "cipfs-backend")]
impl MeshSubscription for CipfsSubscription {
    fn next(&self, timeout: Duration) -> Result<Option<MeshMessage>, String> {
        self.0
            .next(timeout.as_millis().min(i64::MAX as u128) as i64)
            .map(|opt| {
                opt.map(|m| MeshMessage {
                    from: m.from.unwrap_or_default(),
                    data: m.data,
                })
            })
            .map_err(|e| e.0)
    }
}

#[cfg(feature = "cipfs-backend")]
impl NodeOps for CipfsNode {
    fn peer_id(&self) -> Result<String, String> {
        self.with(|n| n.peer_id())
    }

    fn connect(&self, addr: &str) -> Result<(), String> {
        self.with(|n| n.connect(addr))
    }

    fn pubsub_publish(&self, topic: &str, data: &[u8]) -> Result<(), String> {
        self.with(|n| n.publish(topic, data))
    }

    fn pubsub_subscribe(
        &self,
        topic: &str,
    ) -> Result<Box<dyn MeshSubscription>, String> {
        self.with(|n| n.subscribe(topic)).map(|s| {
            Box::new(CipfsSubscription(s)) as Box<dyn MeshSubscription>
        })
    }

    fn pubsub_peers(&self, topic: &str) -> Result<Vec<String>, String> {
        self.with(|n| n.pubsub_peers(topic)).map(|s| {
            s.lines()
                .filter(|l| !l.is_empty())
                .map(str::to_string)
                .collect()
        })
    }

    fn unixfs_add(&self, data: &[u8]) -> Result<String, String> {
        self.with(|n| n.add_bytes(data))
    }

    fn start_api(&self, multiaddr: &str) -> Result<String, String> {
        self.with(|n| n.start_api(Some(multiaddr)))
    }

    fn add_static(&self, prefix: &str, dir: &str) -> Result<(), String> {
        self.with(|n| n.add_static(prefix, std::path::Path::new(dir)))
    }

    fn stop(&self) {
        if let Ok(mut guard) = self.node.lock() {
            if let Some(n) = guard.take() {
                let _ = n.stop();
            }
        }
    }
}
