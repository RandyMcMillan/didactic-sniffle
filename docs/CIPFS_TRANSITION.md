# Transition plan: kubo Go FFI → c-ipfs

Status: PROPOSED (2026-12-06). The c-ipfs side of the replacement gate
(#49, all six phases) is complete and independently consumer-verified;
this document is the pool-side path for adopting it. The full evidence
thread lives in the git notes on commit `92f604101b`.

## Context

The pool links a 54-symbol `kubo_*` FFI contract (`src/lib.rs`, the
`extern "C"` block) against a Go c-archive built from the vendored
`ipfs/ffi` tree by `build.rs`. c-ipfs (`RandyMcMillan/c-ipfs`, v0.1.57)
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

Payoff of the swap: the Go toolchain prerequisite disappears, builds
simplify, the Go-side process-global `last_error` race class goes away,
and the vendored `ipfs/` tree (~2.7 GB) becomes removable.

## Decision points (recommendations; reversible until Phase 4)

- **D1 — how `libipfs.a` reaches the build.** c-ipfs releases ship
  executables + dylib, not the static archive. (a) c-ipfs adds
  `libipfs.a` + `.sha256` to release assets; `build.rs` fetches and
  verifies the pinned archive (same pattern as
  `scripts/install-c-ipfs.sh`). (b) A `c-ipfs` git submodule built via
  `make libipfs.a` (house style, but pulls their whole submodule tree).
  Recommendation: (a); fallback (b). The asset ask goes through the
  owner's c-ipfs session.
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

**Phase 0 — asset plumbing (½ day, blocked on D1-a).** c-ipfs release
workflow gains the `libipfs.a` + `.sha256` assets per platform. Pool
`build.rs` learns to fetch the pinned archive into `target/`. No
behavior change.

**Phase 1 — dual-backend scaffolding (1 day).** `build.rs` backend
switch + alias-shim generation + cfg emission; `src/lib.rs` cfg-gates
the dead 23. Default stays kubo; builds and tests must be
behavior-identical. New CI leg builds the c-ipfs backend (link + unit
tests) to catch drift from day one.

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
parsing).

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
bump (the hourly cron watch automates detection). Rollback through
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
