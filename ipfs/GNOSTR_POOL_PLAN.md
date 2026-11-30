# Plan: gnostr-pool — IPFS-Enhanced Decentralized Bitcoin Mining Pool

## 1. Goal

Evolve the existing Stratum V2 (Sv2) mining stack in this repository (kubo FFI,
`sv2-cpu-miner`, `pleblottery`) into a decentralized, IPFS-backed mining pool
where shares, block templates, and payout accounting are content-addressed,
gossiped over libp2p/IPFS PubSub, and verifiable without trusting a single
orchestrator.

## 2. Current Assets in Repo

- `ffi/rust/` — `kubo-ffi`: safe Rust bindings to Kubo's C FFI; builds `libkubo_ffi.a`.
- `ffi/rust/sv2-cpu-miner/` — Sv2 CPU miner (Standard + Extended channels, CPU throttle).
- `ffi/rust/pleblottery/` — Sv2 pool server (template provider, payout logic, web UI).
- `ffi/rust/src/main.rs` — regtest orchestration: bitcoind + pool_server + miner.
- kubo itself provides the IPFS node, HTTP RPC, libp2p host, PubSub, Bitswap, DAG store.

## 3. Architecture (Target)

```
              +------------------+
              |   Bitcoin Core   |  (regtest / mainnet)
              +--------+---------+
                       |
              +--------v---------+
              |  pleblottery     |  <-- Sv2 Template Provider + Pool Orchestrator
              |  (pool_server)   |
              |  + IPFS node     |  (kubo FFI / embedded)
              +--------+---------+
                       |  PubSub CIDs + Bitswap
        +--------------+--------------+
        |              |              |
  +-----v-----+  +-----v-----+  +-----v-----+
  | sv2-cpu   |  | sv2-cpu   |  | sv2-cpu   |   miners
  | miner #1  |  | miner #2  |  | miner #N  |
  | + IPFS    |  | + IPFS    |  | + IPFS    |
  +-----------+  +-----------+  +-----------+
```

Transport: libp2p (encrypted, multiplexed, NAT-resilient) via kubo.
Share propagation: lightweight CIDs over GossipSub.
Data availability: content-addressed Bitswap retrieval + pinning.
Block template storage: immutable Merkle DAGs pinned across nodes.

## 4. Core Components to Build

### 4.1 IPFS Node Lifecycle (Rust FFI bridge)
- Expose kubo start/stop/config via `kubo-ffi` (Go side) + Rust wrappers.
- Each pool participant (orchestrator + miners) runs an IPFS node (or connects to a shared one).
- Config: bootstrap peers, PubSub topics, pinning policy.

### 4.2 Content-Addressed Sharechain
- Serialize each share (Sv2 `SubmitShares*` / `Share`) to DAG-CBOR.
- Put to IPFS -> CID. Gossip CID on topic `gnostr-pool/shares/v1`.
- Peers fetch full share via Bitswap on demand; verify hash == CID.
- Append-only DAG: each share block points to previous share CID (git-like chain).
- PPLNS window = traversal of last N shares from tip.

### 4.3 Block Template Distribution
- Orchestrator builds block template (via Bitcoin Core `getblocktemplate`).
- Batch transactions into Merkle DAG chunks; pin across pool nodes.
- Broadcast lightweight message: `{template_cid, merkle_root, prev_hash, ...}` on topic `gnostr-pool/templates/v1`.
- Miners fetch transaction chunks via Bitswap using CID; construct coinbase (Stratum V2 job negotiation).
- Reduces orchestrator bandwidth; tamper-proof via content addressing.

### 4.4 Decentralized Payout Accounting (PPLNS)
- Maintain share DAG in IPFS; payout = proportional to shares in window.
- Proof of inclusion = Merkle path against IPFS-stored share DAG.
- Orchestrator (or any peer) can recompute payouts from CID tip; no trusted DB.

### 4.5 Censorship-Resistant Block Publishing
- On valid block found, flood block payload + signature over PubSub mesh.
- Multiple independent participants push winning block to their local bitcoind and
  separate network peers simultaneously (eclipse resistance).

## 5. PubSub Topics & Message Schemas

| Topic | Payload | Frequency |
|-------|---------|-----------|
| `gnostr-pool/shares/v1` | `{cid, share_difficulty, timestamp, miner_id}` | per share |
| `gnostr-pool/templates/v1` | `{template_cid, merkle_root, prev_hash, height}` | per new template |
| `gnostr-pool/blocks/v1` | `{block_cid, signature, submitter}` | on block found |
| `gnostr-pool/control/v1` | `{type, ...}` | config/health |

The control topic doubles as the time-agreement plane: every heartbeat carries
a `ts`, and each node's time-sync sidecar turns peer `ts` values into BFT
clock estimates (Phase 1.5). Clock alerts (`{"type":"clock-alert", ...}`) ride
the same topic — no separate time topic is needed.

All payloads are small; heavy data fetched by CID via Bitswap.

## 6. Phased Implementation Plan

### Phase 0 — Foundations (1-2 weeks)
- [x] Add IPFS node startup to the `gnostr-pool` orchestrator binary (`ffi/rust/src/main.rs`) (separate IPFS_PATH per node).
- [x] Extend `kubo-ffi` with PubSub publish/subscribe + DAG put/get APIs.
- [x] Rust async bridge: tokio tasks for IPFS operations alongside Sv2 channels (`ffi/rust/gnostr-pool`).

### Phase 1 — Share Gossip via CIDs (2-3 weeks)
- [ ] In `sv2-cpu-miner`: after computing a share, serialize to DAG-CBOR, `ipfs add`, publish CID to `shares/v1`.
- [ ] In `pleblottery`: subscribe to `shares/v1`, fetch share by CID, validate, append to share DAG.
- [ ] Tests: regtest multi-miner share propagation; verify CID integrity.

### Phase 1.5 — Mesh Time Agreement (BFT) (prerequisite for Phase 2)

Share and template ordering (and therefore PPLNS windows) is meaningless if
nodes disagree on time. Before content-addressed templates ship, every mesh
node runs a Byzantine fault-tolerant logical clock.

Reference: `ffi/rust/docs/BFT_TIME.md` (algorithm from gnostr-p2p's
`src/time.rs`). Note: the reference doc's §3.2 window-index expressions swap
the lower/upper bound roles — evaluated literally the consensus window is
empty for any agreeing quorum with nonzero accuracy bounds. The
implementation uses the Marzullo selection the surrounding text describes
(window covered by at least `n - f` estimate intervals).

- [x] `gnostr_pool::bft_time`: dependency-free `SyncState` — monotonic
      logical UTC clock, `2f + 1` quorum, Marzullo consensus window, clamped
      slew correction (±0.5%), disk checkpoint, `Init/Synced/Slewing/
      Unreliable` status. Unit tests mirror the reference doc's five
      properties plus window collapse and checkpoint roundtrip.
- [x] `examples/bft_time_sync.rs` sidecar: samples peer heartbeat `ts` values
      over `gnostr-pool/control/v1`, builds `(d, a)` estimates from sample
      staleness, syncs every 5s, writes `<node>.clock` state, gossips
      `clock-alert` on consensus loss.
- [x] Orchestrators (the `gnostr-pool` binary, `ffi/rust/src/main.rs`)
      launch one sidecar per node; heartbeats embed the clock state.
- [x] Dashboard: clock badge per miner row, status dot per mesh node.
- [ ] Use the agreed logical time (not wall-clock `ts`) in share and template
      messages once Phase 1/2 payloads carry timestamps.

### Phase 2 — Content-Addressed Block Templates (2-3 weeks)
- [ ] Orchestrator: `getblocktemplate` -> chunk transactions -> Merkle DAG -> pin -> publish template CID.
- [ ] Miners: fetch template by CID, construct job (Stratum V2 `NewMiningJob`).
- [ ] Bandwidth benchmark vs raw template push.

### Phase 3 — PPLNS on IPFS Share DAG (2-3 weeks)
- [ ] Implement append-only share DAG with prev-CID links.
- [ ] Payout computation from tip CID; proof-of-inclusion paths.
- [ ] Replace local share DB with IPFS-backed store in `pleblottery`.

### Phase 4 — Block Publishing & Censorship Resistance (1-2 weeks)
- [ ] On block found, publish block CID + signature to `blocks/v1`.
- [ ] Subscribers push to local bitcoind; optional relay to multiple peers.
- [ ] Test eclipse resistance (disconnect orchestrator, miners still submit).

### Phase 5 — Hardening & Conformance (ongoing)
- [ ] NAT traversal testing (UPnP/NAT-PMP per AGENTS.md AutoTLS notes).
- [ ] Rate limiting / anti-spam on PubSub topics.
- [ ] Security review: CID verification, signature checks, replay protection.
- [ ] Documentation in `docs/config.md` for new IPFS pool options (per repo policy).

## 7. Integration Points (Files to Touch)

- `ffi/rust/kubo-ffi` (Go + Rust): add IPFS PubSub/DAG APIs.
- `ffi/rust/sv2-cpu-miner/src/`: share serialization + IPFS publish.
- `ffi/rust/pleblottery/src/`: template DAG, share DAG, payout logic.
- `ffi/rust/src/main.rs` (the `gnostr-pool` binary): multi-node IPFS orchestration.
- `docs/config.md`: document IPFS pool settings (required by repo policy).
- New tests under `test/cli/` or Rust integration tests in `sv2-cpu-miner/tests/`.

## 8. Open Questions / Risks

- Latency: IPFS fetch on every share may add latency vs direct TCP; mitigate with Bitswap caching + local pinning.
- Consensus on share tip: need deterministic ordering (timestamp + CID tiebreak) to avoid PPLNS disputes.
- Storage growth: pinning policy + GC for ephemeral shares.
- Stratum V2 compatibility: keep wire protocol intact; IPFS layer is additive (data plane), not control plane.
- Whether IPFS node runs in-process (libp2p) vs sidecar kubo daemon — decide in Phase 0.

## 9. Success Criteria

- Multi-miner regtest run where shares propagate only via CIDs/PubSub.
- Block template fetch by CID reduces orchestrator bandwidth measurably.
- Payouts recomputable from IPFS share DAG tip by any peer.
- Winning block published over PubSub and accepted by independent nodes.
- All new config options documented in `docs/config.md`.
