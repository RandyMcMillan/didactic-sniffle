//! gnostr-pool — the demo mesh orchestrator (this crate's binary).
//!
//! Boots a local gnostr-pool demo mesh: a regtest rbitcoin node, N pool
//! IPFS nodes + miner nodes (in-process kubo nodes through this crate's FFI
//! lib — no ipfs binary is spawned), the pleblottery SV2 pool, the sv2 CPU
//! miner, the pool dashboard, and optionally a Bitcoin Qt GUI node and a
//! mempool filler. Heartbeats go to gnostr-pool/control/v1, mempool
//! snapshots to gnostr-pool/mempool/v1, both over FFI pubsub.
//!
//! Modes:
//!   --pools N              cluster of N pool nodes + 1 miner, headless
//!   --pools N --dashboard  the same, plus the dashboard on port 8199
//!   --connect <peer>       single miner node joining a running mesh
//!   --pools N --connect P  cluster branched onto a running mesh via P
//!   --public               join the broader IPFS network: default bootstrap
//!                          + public DHT + rendezvous-CID discovery sidecars
//!   --clean                (regtest only) wipe chain, mesh repos and logs
//!                          before booting
//!
//! Run from anywhere: paths resolve relative to this crate
//! (CARGO_MANIFEST_DIR).
//! Build: cargo build   (binary: gnostr-pool)
//!
//! The binary is a thin shell over [`gnostr_pool_ffi::orchestrator::run`] —
//! everything it does lives in the library so it can be tested and reused.

fn main() {
    gnostr_pool_ffi::orchestrator::run();
}
