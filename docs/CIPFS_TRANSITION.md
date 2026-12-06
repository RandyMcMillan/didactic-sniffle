# Transition plan: kubo Go FFI → c-ipfs

Status: PROPOSED (2026-12-06; updated same day for the v0.2.0 era).
The c-ipfs side of the replacement gate (#49, all six phases) is
complete and independently consumer-verified; this document is the
pool-side path for adopting it. The full evidence thread lives in the
git notes on commit `92f604101b`.

## Context

The pool links a 54-symbol `kubo_*` FFI contract (`src/lib.rs`, the
`extern "C"` block) against a Go c-archive built from the vendored
`ipfs/ffi` tree by `build.rs`. c-ipfs (`RandyMcMillan/c-ipfs`, v0.2.0)
now covers the entire live surface:

- Wire-verified pubsub between FFI in-process nodes (v2-first dial,
  per-node seen-caches/hub/snapshots, announce-kick on session-up,
  self-healing re-dial).
- Kubo-compatible `next()` semantics, node-scoped `swarm_peers`,
  `node_add_static` + `get_logs` exports, `run_command_on_node` in the
  pool's argv shape, `start_api` / `start_gateway` on FFI node handles.
- The phase-6 differential harness (`test_pool_differential.sh` in
  c-ipfs) links the pool's own binding list against `libipfs.a` and the
  kubo Go FFI control and diffs behavior transcripts: 31/54 symbols
  present, 0 CORE missing, the 23 absent ones are call-graph-verified
  dead weight (dag/pin/watch/git/nostr-relay/set_auth_token/
  add_crate_redirect/run_command_line/swarm-key helpers).
- Mesh hardening landed since the gate closed (v0.2.0 era, all
  consumer-re-verified green): yamux keepalive at go-yamux's 30s
  parity with failed-ping → GO_AWAY → the self-healing re-dial,
  corpse eviction from the session registries (keeps `swarm_peers`
  honest over long uptimes), GO_AWAY-all on daemon shutdown (peers
  see a clean close, not a TCP reset — directly relevant to the
  orchestrator's SIGINT child-reaping checks), and a real
  `/api/v0/shutdown` (was a stub).

Payoff of the swap: the Go toolchain prerequisite disappears, builds
simplify, the Go-side process-global `last_error` race class goes away,
and the vendored `ipfs/` tree (~2.7 GB) becomes removable.

## Decision points (recommendations; reversible until Phase 4)

- **D1 — how `libipfs.a` reaches the build.** c-ipfs releases (through
  v0.2.0) ship executables + dylib, not the static archive. (a) c-ipfs
  adds `libipfs.a` + `.sha256` to release assets; `build.rs` fetches
  and verifies the pinned archive (same pattern as the landed
  `scripts/install-c-ipfs.sh`, commit `1c8535ad1`). (b) A pinned
  recursive clone of the c-ipfs tag at build time (no permanent
  submodule entry; needs the C build chain + network on first build —
  a plain tag tarball is NOT buildable because their submodules
  (c-libp2p, boringssl, lws, lmdb, nostril) carry the heavy deps).
  (c) A permanent `c-ipfs` git submodule built via `make libipfs.a`
  (house style — matches rbitcoin/testnet5 — but vendors their whole
  submodule tree). Recommendation: (a); fallback (b) over (c) — (c)
  only if build-time network fetch is unacceptable. The asset ask goes
  through the owner's c-ipfs session; two releases (v0.1.57, v0.2.0)
  have shipped without it, so the ask should be explicit, not assumed.
- **D2 — symbol naming.** The pool declares `kubo_*`; c-ipfs exports
  `ipfs_ffi_*`. Recommendation: a generated C alias object
  (`kubo_x` → `ipfs_ffi_x`) emitted by `build.rs` — zero `src/lib.rs`
  churn, the backend choice stays inside `build.rs`, and removal later
  is one delete. (The signatures are machine-parseable from `lib.rs`;
  c-ipfs's `gen_pool_differential.py` already does it.)
- **D3 — the dead 23.** `#[cfg]`-gate the 23 dead externs and their
  wrapper methods out of the c-ipfs backend (`build.rs` emits
  `--cfg kubo_backend` when applicable) so no undefined symbols are
  referenced at link time and no stub lies are told.
- **D4 — backend switch.** `GNOSTR_FFI_BACKEND=kubo|c-ipfs` at build
  time. Default `kubo` through Phase 2, default `c-ipfs` in Phase 3,
  kubo leg deleted in Phase 4. While both exist, both must pass the
  same gates on every commit.

## Phases

**Phase 0 — asset plumbing (½ day, blocked on D1).** c-ipfs release
workflow gains the `libipfs.a` + `.sha256` assets per platform (the
ask is pending with the owner's session), or the D1-b fetch lands.
Pool `build.rs` learns to fetch the pinned archive into `target/`
(`scripts/install-c-ipfs.sh` is the fetch/verify reference; it grows a
`--lib` mode or a sibling helper). No behavior change.

**Phase 1 — dual-backend scaffolding (1 day).** `build.rs` backend
switch + alias-shim generation + cfg emission; `src/lib.rs` cfg-gates
the dead 23. Default stays kubo; builds and tests must be
behavior-identical. New CI leg builds the c-ipfs backend (link + unit
tests) to catch drift from day one. Needs nothing external — can
start before Phase 0 unblocks by pointing at a locally built
`libipfs.a`.

**Phase 2 — c-ipfs backend proving (1–2 days).** Dev builds flip to
the c-ipfs backend and climb the pool's proof ladder, fixing fallouts
in order:

1. `cargo test --workspace`
2. `cargo test --test ffi_mesh -- --ignored` (real in-process nodes —
   residual mesh-semantics deltas surface here)
3. `scripts/smoke.sh regtest`, then the per-network matrix
4. The canonical live command (signet-51, 2 pools / 10 miners,
   dashboard + Qt; pass signals per the git note on `24021a7f1`)
5. Multi-machine: M1 join + the documented tunnel recipe; hashrate
   quorum, BFT-time convergence, and remote share acceptance are the
   three invariants that must hold

Known-cosmetic deltas to document, not fix: agent-version string
(nothing may parse it — existing policy), peer-id key type (RSA vs
ed25519), daemon log shapes (check the sidecar `get_logs` drain
parsing). The v0.2.0 GO_AWAY-on-shutdown work should make the
SIGINT-reaping verification cleaner (peers drop sessions on a clean
close); confirm during step 4 teardown.

**Phase 3 — default flip + soak (owner-paced).** Default backend
becomes c-ipfs; kubo stays buildable as the escape hatch. Soak = one
full smoke matrix + one multi-machine run during normal cadence.
Version bump as its own commit.

**Phase 4 — removal (½ day).** Delete the kubo backend leg, the Go
build in `build.rs` (Go prerequisite leaves README/AGENTS.md), and the
vendored `ipfs/` tree. Optionally rename the externs to `ipfs_ffi_*`
and drop the alias shim in one mechanical commit. Minor version bump.

## Verification and rollback

Every phase gates on: zero-warning `cargo build --bins --examples`,
`cargo test --workspace`, `scripts/vocab-lint.sh`, plus the
phase-specific ladder above. The c-ipfs-side differential harness is
re-run from the consumer sandbox after every adopted c-ipfs release
bump and every verified-surface commit (the hourly cron watch
automates detection; last full green battery: `8ec6553` — differential
PASS, FFI gate 0, mesh gate 8/8, consumer probe 0). Rollback through
Phase 3 is a rebuild with the kubo backend — no code reverts.

## Risks

- c-ipfs release cadence vs pool needs — mitigated by sha256-pinned
  assets (D1-a) and the reciprocal session channel (every consumer
  finding to date landed within hours).
- Rarely-exercised FFI edges (log drains under load, long-lived API
  sessions) — Phase 2's ladder surfaces them on regtest before any
  default flip.
- Backend drift during the dual window — mitigated by the CI leg;
  keep the window short.

## Out of scope

Wire identity, topics, chain-scoping, and pool protocol behavior do
not change. The swap is backend-only by construction; anything that
would alter the wire is a bug, not a migration step.
