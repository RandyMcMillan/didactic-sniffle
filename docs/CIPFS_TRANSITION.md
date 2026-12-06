# Transition plan: kubo Go FFI → c-ipfs

Status: PROPOSED (2026-12-06; updated twice same day — now the v0.2.2
era). The c-ipfs side of the replacement gate (#49, all six phases) is
complete and independently consumer-verified; this document is the
pool-side path for adopting it. The full evidence thread lives in the
git notes on commit `92f604101b`.

## Context

The pool links a 54-symbol `kubo_*` FFI contract (`src/lib.rs`, the
`extern "C"` block) against a Go c-archive built from the vendored
`ipfs/ffi` tree by `build.rs`. c-ipfs (`RandyMcMillan/c-ipfs`, v0.2.2)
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
- Mesh hardening landed since the gate closed (consumer-re-verified
  green on `8ec6553`): yamux keepalive at go-yamux's 30s parity with
  failed-ping → GO_AWAY → self-healing re-dial, corpse eviction from
  the session registries, GO_AWAY-all on daemon shutdown (directly
  relevant to the orchestrator's SIGINT child-reaping checks), and a
  real `/api/v0/shutdown` (was a stub).
- Distribution hardening: every release archive is cosign-signed
  keyless (c-ipfs `6c92177`), releases broadcast NIP-34 nostr
  announcements, and a darwin-amd64 leg joined darwin-arm64 and
  linux-amd64 (`d7dac7b`).

Payoff of the swap: the Go toolchain prerequisite disappears, builds
simplify, the Go-side process-global `last_error` race class goes away,
and the vendored `ipfs/` tree (~2.7 GB) becomes removable.

## Decision points (recommendations; reversible until Phase 4)

- **D1 — how `libipfs.a` reaches the build: IMPLEMENTED their side,
  publish pending.** c-ipfs `c62902e` publishes a
  `libipfs_<version>_<os>_<arch>.tar.gz` embed package on every tag
  (archive + `include/` + `docs/EMBEDDING.md` + `.sha256`, CI-gated by
  an extract → compile → link → run consumer check, cosign-signed).
  The first attempt (v0.2.2, run 47692789577) failed on all three legs
  before publishing — darwin: GNU libtool shadowing Apple's in the new
  step (`unrecognised option '-static'`); ubuntu: the embed-verify
  consumer link missing system libs; macos-15-intel: an x86_64-darwin
  link failure in c-libp2p's own test binary (details in the note
  thread). Phase 0 waits only on their CI fix + a green re-tag.
  **Interim path (works today):** `make libipfs.a` from a pinned source
  checkout — exactly what the consumer differential battery has always
  run against. Fallbacks if the asset story ever sours: (b) pinned
  recursive clone at build time; (c) permanent submodule (heaviest).
- **D2 — symbol naming and binding layer: two viable shapes.**
  (i) **The `cipfs` Rust crate** (c-ipfs `docs/PLAN_BINDINGS.md` §1):
  `cipfs-sys` generated from the pool's own 54-symbol contract plus a
  safe wrapper; its `build.rs` resolves the archive via `CIPFS_LIB_DIR`
  → local `make libipfs.a` → pinned release download + sha256. The pool
  is the named first consumer; the swap becomes "replace the `lib.rs`
  extern block with a `cipfs` dependency." Cleanest end-state — one
  contract, one generator, maintained on their side, versioned with
  the release. Not yet written.
  (ii) **Pool-side generated alias shim** (`kubo_x` → `ipfs_ffi_x`
  emitted by `build.rs`): zero `lib.rs` churn, works today against a
  locally built archive.
  Recommendation: start Phase 1 with (ii) NOW (no new waits), adopt (i)
  at its first tag — both live behind the same `build.rs` seam, so the
  switch is mechanical.
- **D3 — the dead 23.** `#[cfg]`-gate the 23 dead externs and their
  wrapper methods out of the c-ipfs backend (`build.rs` emits
  `--cfg kubo_backend` when applicable) so no undefined symbols are
  referenced at link time and no stub lies are told. Still needed under
  D2-(i) until the crate's own surface settles.
- **D4 — backend switch.** `GNOSTR_FFI_BACKEND=kubo|c-ipfs` at build
  time. Default `kubo` through Phase 2, default `c-ipfs` in Phase 3,
  kubo leg deleted in Phase 4. While both exist, both must pass the
  same gates on every commit.

## Phases

**Phase 0 — asset plumbing (½ day; their half implemented, CI fix
pending).** Remaining: c-ipfs re-tags green (their session has the
failure details via the note thread), then pool `build.rs` fetches the
pinned embed package into `target/` (fetch/verify reference:
`scripts/install-c-ipfs.sh`, commit `1c8535ad1`; it grows a `--lib`
mode or a sibling helper; cosign verify as an optional hardening step).
Until then, Phase 1 points at a locally built `libipfs.a`.

**Phase 1 — dual-backend scaffolding (1 day; startable today).**
`build.rs` backend switch + alias-shim generation + cfg emission;
`src/lib.rs` cfg-gates the dead 23. Default stays kubo; builds and
tests must be behavior-identical. New CI leg builds the c-ipfs backend
(link + unit tests) to catch drift from day one.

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
parsing). The v0.2.x GO_AWAY-on-shutdown work should make the
SIGINT-reaping verification cleaner (peers drop sessions on a clean
close); confirm during step 4 teardown.

**Phase 3 — default flip + soak (owner-paced).** Default backend
becomes c-ipfs; kubo stays buildable as the escape hatch. Soak = one
full smoke matrix + one multi-machine run during normal cadence.
Version bump as its own commit.

**Phase 4 — removal (½ day).** Delete the kubo backend leg, the Go
build in `build.rs` (Go prerequisite leaves README/AGENTS.md), and the
vendored `ipfs/` tree. If the `cipfs` crate (D2-i) has landed by now,
this phase also retires the alias shim in one mechanical commit.
Minor version bump.

## Verification and rollback

Every phase gates on: zero-warning `cargo build --bins --examples`,
`cargo test --workspace`, `scripts/vocab-lint.sh`, plus the
phase-specific ladder above. The c-ipfs-side differential harness is
re-run from the consumer sandbox after every adopted c-ipfs release
bump and every verified-surface commit (the hourly cron watch
automates detection; last full green battery: `8ec6553` — differential
PASS, FFI gate 0, mesh gate 8/8, consumer probe 0). When a green
embed-package release lands, the differential additionally runs against
the SHIPPED archive, not only a locally built one. Rollback through
Phase 3 is a rebuild with the kubo backend — no code reverts.

## Risks

- c-ipfs release cadence vs pool needs — mitigated by the local-build
  interim path (Phase 1 is never blocked) and the reciprocal session
  channel (every consumer finding to date landed within hours; the D1
  asset ask itself was answered the same day).
- Rarely-exercised FFI edges (log drains under load, long-lived API
  sessions) — Phase 2's ladder surfaces them on regtest before any
  default flip.
- Backend drift during the dual window — mitigated by the CI leg;
  keep the window short.

## Out of scope

Wire identity, topics, chain-scoping, and pool protocol behavior do
not change. The swap is backend-only by construction; anything that
would alter the wire is a bug, not a migration step.
