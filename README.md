# gnostr-pool

gnostr-pool is a decentralized, non-custodial mining pool: a mesh of
in-process IPFS (Kubo) nodes carries Stratum V2 mining traffic over
GossipSub pubsub — templates, shares, heartbeats, mempool snapshots —
with **no central server**. A pool-verified hash-rate measurement
(every share's PoW is recomputed; nothing self-reported) is the
accounting basis for the consensus-driven coinbase split, a BFT
clock-sync protocol keeps the mesh on one logical time, and the demo
economy pays its miners through machine-checked SIGHASH_SINGLE
collaborative transactions. The pool never holds anyone's coins —
every leg is self-signed.

## The three proofs

**1. Verified hashrate.** The split requires current-run
attestations from a 2f+1 quorum; the pool recomputes every share's
proof of work. No self-reported numbers, no restart holes, and the
dashboard renders only pool-verified figures. The trust model:
[docs/DECENTRALIZED_MINING_STRATEGY.md](docs/DECENTRALIZED_MINING_STRATEGY.md).

**2. Self-signed payouts you can check.** Each party signs exactly one
leg — its own input paired with its own equal output at the same index
(SIGHASH_SINGLE); the pool only assembles and mines. No coordinator
key, no coordinator output, no change: the excess is the fee, capped
per leg so a far-above utxo is a mistake, never a join. Non-custodial
by construction — the pool never holds funds, so this is not a mixing
service; the equal-output shape gives the batch unlinkability as a
property. The contract is machine-checked in Lean 4 (11 spec modules,
no `sorry`) with real-cryptography parity tests, and compared against
every known public construction:
[docs/COINJOIN.md](docs/COINJOIN.md).

![One join, N parties — SIGHASH_SINGLE index alignment](docs/assets/coinjoin-single.svg)

**3. The anchor is free.** The join's OP_RETURN memo anchor sits past
every leg — outside every signature (`zero_tail_irrelevant`). It
carries sealed per-party memos (deterministic sealing, so the mesh
rebuilds identical transactions) and an 8-byte grind field: a gaps
miner can re-root the merkle tree without invalidating a single
signature. Proven by experiment on a private signet — a mutated-anchor
join mined on the active chain and the mempool original was evicted;
the probe reproduces it:
[docs/ANCHOR_NONCE.md](docs/ANCHOR_NONCE.md).

![The anchor nonce — a gaps miner re-roots without asking anyone](docs/assets/anchor-nonce.svg)

## Network topology

![Network topology — one orchestrator boots the mesh in-process](docs/assets/mesh-topology.svg)

One orchestrator process boots the whole mesh in-process — no `ipfs`
binary is ever spawned. In the demo every node below runs on one
machine as a simulation; in the real flow the pool nodes are
**independent operators scattered across the world**, peering over
the same topics — there is no central server, which is exactly why
the 2f+1 quorum and the BFT clock exist:

- the chain node (`rbitcoin-node`; chain RPC 18443, SV2 template
  provider 8442)
- the wallet sidecar (in-tree Core `bitcoind`, wallet RPC 18643) and
  optionally a Qt GUI node (18543)
- N pool nodes — each an in-process Kubo host (C FFI) with its
  `gnostr-hashrate` (share recompute + attestations) and
  `gnostr-time-sync` (BFT clock) sidecars
- the SV2 pool server (`gnostr-pool-server`, miners connect on 3333)
  and the CPU miners
- the dashboard (8199) — technically a peer: it subscribes to the
  same topics the pools publish, and the browser talks to the
  same-origin Kubo CoreAPI (loopback only)

Peering: mDNS on a LAN; `--connect <multiaddr>` joins a running mesh
from elsewhere; `--public` joins the public IPFS DHT with hole
punching. Ports are fixed localhost, so only one cluster runs at a
time.

## Protocol messaging

Everything mesh-wide rides six chain-scoped GossipSub topics — the
bitcoin network is part of every name, so a regtest mesh and a
signet mesh on one LAN join disjoint topic sets and cannot exchange
data:

| Topic | Carries |
|---|---|
| `gnostr-pool/templates/v1/<chain>` | block templates |
| `gnostr-pool/shares/v1/<chain>` | miner shares — the pool recomputes every PoW |
| `gnostr-pool/blocks/v1/<chain>` | found blocks |
| `gnostr-pool/control/v1/<chain>` | heartbeats, payout legs, audit anchors, the BFT clock |
| `gnostr-pool/mempool/v1/<chain>` | the classified mempool feed, every 2s |
| `gnostr-pool/hashrate/v1/<chain>` | BFT-timed hashrate attestations — the quorum's input |

The wire identity (topics, protocol id, agent suffix) is generated
at build time from `gnostr-pool/Cargo.toml` — never hand-edited.
`--protocol <STRING>` derives a private, segregated namespace from
the string's SHA-256; the string itself never appears on the wire.
Payloads are chain-tagged (`"chain":"regtest"`) so consumers drop
foreign-chain messages defensively.

Mining itself is Stratum V2: `cpu_miner_sv2` → `gnostr-pool-server`
(3333) → the SV2 template provider (8442) on the chain node. The
CoinJoin API (8200) is the public submission door for externally
built joins ([docs/COINJOIN_API.md](docs/COINJOIN_API.md)).

## Quick start

Prereqs: Rust (edition 2021), Go ≥ 1.21 (builds the Kubo FFI
archive). For the GUI/testnet5 targets: cmake, Ninja, Qt6
(`brew install qt`).

Build the workspace:

```
cargo build
```

Run the headless demo mesh (regtest):

```
cargo run --bin gnostr-pool-orchestrator -- --pools 5
```

Plus the dashboard on http://127.0.0.1:8199/dashboard/:

```
cargo run --bin gnostr-pool-orchestrator -- --pools 5 --dashboard --debug-quorum
```

The full economy on a private signet (CoinJoins with sealed memos,
tx spam, dashboard):

```
cargo run -- --logging debug --pools 2 --miners 10 --chain signet --signetchallenge 51 --signet-block-time 1 --tx-spam 1 --coinjoin-spam --dashboard
```

## Documentation

| Doc | What it proves / specifies |
|---|---|
| [docs/COINJOIN.md](docs/COINJOIN.md) | the SIGHASH_SINGLE construction, the known-types comparison, the no-harvest policy |
| [docs/DEMO_VS_REAL.md](docs/DEMO_VS_REAL.md) | the demo flow vs the real-world flow — what changes, what does not, the gap list |
| [docs/INCENTIVES.md](docs/INCENTIVES.md) | why the real flow works — every actor's honest move is the profitable one |
| [docs/ANCHOR_NONCE.md](docs/ANCHOR_NONCE.md) | the anchor as the block's delegated grind field — mechanism, field, delegation design |
| [docs/BFT_TIME.md](docs/BFT_TIME.md) | the BFT clock-sync protocol |
| [docs/DECENTRALIZED_MINING_STRATEGY.md](docs/DECENTRALIZED_MINING_STRATEGY.md) | the hash-rate trust model (read its "one rule" first) |
| [docs/TEST_MATRIX.md](docs/TEST_MATRIX.md) | every feature, its proving command, its live network |
| [docs/POOL_COMPAT_MATRIX.md](docs/POOL_COMPAT_MATRIX.md) | the mesh compatibility scenario matrix — topologies, faults, invariants, tiers |
| [docs/REMOTE_TESTING.md](docs/REMOTE_TESTING.md) | second-machine (M1) + droplet testing, and the split-role mining runbook (pool on one machine, miner on another) |
| [docs/COINJOIN_API.md](docs/COINJOIN_API.md) | the REST/pubsub surface for external joins |
| [docs/STRATUM_ASIC_PLAN.md](docs/STRATUM_ASIC_PLAN.md) | the Stratum V2 / ASIC roadmap |
| [RBITCOIN_PLAN.md](RBITCOIN_PLAN.md) | the in-tree chain node roadmap |

Infographics live in [docs/assets/](docs/assets/) (hand-authored SVG,
no build step).

## Testing

All lib unit tests (~200):

```
cargo test
```

The Lean specs (11 modules, machine-checked):

```
scripts/verify-spec.sh
```

End-to-end headless smoke (fresh boot, balance/height checks,
teardown):

```
scripts/smoke.sh
```

Integration tests booting real in-process Kubo nodes:

```
cargo test --test ffi_mesh -- --ignored
```

## Repository layout

- `src/` — the orchestrator library (one module per concern) and the
  `gnostr-pool-orchestrator` binary
- `gnostr-pool/`, `miner/`, `pleblottery/` — the SV2 bridge, CPU
  miner, and pool server
- `rbitcoin/` — the in-tree Rust Bitcoin chain node (own workspace)
- `ipfs/` — vendored Kubo with the C FFI layer this crate binds
- `spec/lean/` — the machine-checked Lean 4 specs
- `dashboard/` — plain HTML/JS, no build step
- `docs/` — the design specs and infographics
- `AGENTS.md` — the working agreements for agent sessions

## Security

Demo chains only: regtest, testnet5, and private/global signet.
**Never mainnet** — the demo RPC credentials (`pleb`/`pleb`) are not
secrets, and the writable Kubo CoreAPI binds loopback only. Do not
open a mainnet datadir here.

## Status

v0.5.21 — the SIGHASH_SINGLE coinjoin release: the construction
locked in the spec, sealed per-address memos in the anchor, the
leg-excess fee cap, and the anchor-nonce mechanism proven on-chain.
