# Transition plan: kubo Go FFI → c-ipfs

Status: PROPOSED (2026-12-06; updated 2026-12-07 for the post-crate,
ed25519 era). The c-ipfs side of the replacement gate (#49, all six
phases) is complete and independently consumer-verified; the `cipfs`
Rust crate is landed and version-aligned with c-ipfs releases. One
upstream regression (daemon-model pubsub delivery) is open and gates
the start of Phase 1. The full evidence thread lives in the git notes
on commit `92f604101b`.

## Context

The pool links a 54-symbol `kubo_*` FFI contract (`src/lib.rs`, the
`extern "C"` block) against a Go c-archive built from the vendored
`ipfs/ffi` tree by `build.rs`. c-ipfs (`RandyMcMillan/c-ipfs`, v0.3.7)
covers the entire live surface, and the packaging story is done:

- **The `cipfs` crate (D2's vehicle, LANDED):** `cipfs-sys` (raw
  bindings over the pool's 54-symbol contract) + `cipfs` (safe
  wrapper: `Node` start/connect/peers/add/cat/block ops/publish,
  `init_repo_with_config`, nostr key/event functions, `get_logs`),
  6/6 integration tests green, CI runs `cargo test` against the
  RELEASED embed asset, version-aligned with releases (0.3.4+),
  crates.io publish staged. The pool is their named first consumer;
  their PLAN_V1 §3 gates THEIR v1 on "gnostr-pool swap executed."
- **Shipped-asset verification:** six consecutive green shipped-asset
  differentials (v0.2.4, v0.3.0, v0.3.1, v0.3.3, v0.3.4 + its musl
  re-publish) — download, sha256, link the pool's binding contract,
  full behavior sequence. Consumer-link fact: Darwin links need
  `-lc++` (BoringSSL C++ objects in the merged archive); against
  BoringSSL-merged archives `-lssl -lcrypto` are unnecessary (a
  superset link still works).
- **Distribution hardening:** cosign keyless signatures on every
  archive, NIP-34 nostr release announcements, darwin-amd64 and
  linux-musl-amd64 legs (static musl binaries matter for droplet
  deploys — `scripts/install-c-ipfs.sh` installs any of them), and
  `docs/EMBEDDING.md` codifying consumer realities (stdout pollution,
  same-host port collisions, a wanted-bindings channel).

Payoff of the swap: the Go toolchain prerequisite disappears, builds
simplify, the Go-side process-global `last_error` race class goes away,
and the vendored `ipfs/` tree (~2.7 GB) becomes removable.

## OPEN UPSTREAM REGRESSION (gates Phase 1)

The ed25519-by-default identity change (`7e183f7`, kubo parity —
the right direction) broke wire pubsub delivery in the batch window
`d195e32..64e0708`. State as of v0.3.7:

- FFI in-process model: **FIXED** by `32acedc` (c-libp2p base58
  decode left-align) — consumer probe 50/50 delivered, exactly-once,
  exit 0 on ed25519 identities.
- Daemon model (HTTP API daemons): **STILL RED** — a clean
  `hub: forwarded` on the publisher followed by `DROPPED message ...
  signature invalid` on the receiver; mesh gate 7/8. Repro recipe and
  the parse-vs-verify discriminator are in the note thread. Two
  secondary bugs from the same batch are also recorded there
  (unconditional `private_key.rsa` into legacy subsystems; a
  key-export hunk missing its `else`).
- Their differential gate is known to FALSE-GREEN on silent
  no-delivery (mesh-wait TIMEOUT and `payload=?` slip its greps) —
  recorded for their session to harden. **Cleared-state rule for the
  pool: mesh gate 8/8 AND consumer probe exit 0; the differential
  gate alone is not sufficient evidence.**

## Decision points (recommendations; reversible until Phase 4)

- **D1 — how `libipfs.a` reaches the build: CLOSED.** c-ipfs publishes
  `libipfs_<version>_<os>_<arch>.tar.gz` embed packages per tag
  (archive + `include/` + `EMBEDDING.md` + `.sha256` + cosign sigs,
  CI-gated by extract → compile → link → run). Local `make libipfs.a`
  remains the offline path.
- **D2 — binding layer: THE CRATE, not the shim.** Original
  recommendation was a pool-side generated `kubo_x` → `ipfs_ffi_x`
  alias shim. The `cipfs` crate now exists and is the maintained
  contract wrapper (generated from the same 54-symbol list the pool's
  `lib.rs` declares; its build.rs resolves the archive via
  `CIPFS_LIB_DIR` → local build → pinned release download). Pool
  Phase 1 consumes the crate as a git-tag dependency; the pool-side
  shim is demoted to fallback. The dead-23 cfg-gating (D3) still
  applies on the pool side until the crate's surface settles (the
  crate wraps the 31 live symbols; the pool's `lib.rs` keeps the dead
  externs behind cfg).
- **D3 — the dead 23.** `#[cfg]`-gate the 23 dead externs and their
  wrapper methods out of the c-ipfs backend (`build.rs` emits
  `--cfg kubo_backend` when applicable) so no undefined symbols are
  referenced at link time and no stub lies are told.
- **D4 — backend switch.** `GNOSTR_FFI_BACKEND=kubo|c-ipfs` at build
  time. Default `kubo` through Phase 2, default `c-ipfs` in Phase 3,
  kubo leg deleted in Phase 4. While both exist, both must pass the
  same gates on every commit.
- **D5 (new) — upstream health precondition.** Phase 1 must not
  start while the daemon-model regression is open; entering Phase 2
  additionally requires one shipped-asset differential green on a
  release that carries the fix.

## Phases

**Phase 0 — asset plumbing (½ day; external half DONE, v0.2.4+).**
Remaining is pool-side only: `build.rs` fetches the pinned embed
package into `target/` (fetch/verify reference:
`scripts/install-c-ipfs.sh`, commit `1c8535ad1`; it grows a `--lib`
mode or a sibling helper; cosign verify as an optional hardening
step; link line per the D1 `-lc++` note). Blocked on D5 only in that
adopting a pinned version should pin a FIXED release, not v0.3.7.

**Phase 1 — dual-backend scaffolding (1 day; startable the day the
regression clears).** `build.rs` backend switch + cfg emission;
`src/lib.rs` cfg-gates the dead 23 and takes a git-tag dependency on
`cipfs`/`cipfs-sys` behind the same seam. Default stays kubo; builds
and tests must be behavior-identical. New CI leg builds the c-ipfs
backend (link + unit tests) to catch drift from day one.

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
(nothing may parse it — existing policy), daemon log shapes (check
the sidecar `get_logs` drain parsing — c-ipfs INFO logs print to
stdout, per EMBEDDING.md). The peer-id key-type delta is GONE
(ed25519-by-default is now kubo parity).

**Phase 3 — default flip + soak (owner-paced).** Default backend
becomes c-ipfs; kubo stays buildable as the escape hatch. Soak = one
full smoke matrix + one multi-machine run during normal cadence.
Version bump as its own commit.

**Phase 4 — removal (½ day).** Delete the kubo backend leg, the Go
build in `build.rs` (Go prerequisite leaves README/AGENTS.md), and the
vendored `ipfs/` tree. Minor version bump.

## Verification and rollback

Every phase gates on: zero-warning `cargo build --bins --examples`,
`cargo test --workspace`, `scripts/vocab-lint.sh`, plus the
phase-specific ladder above. The consumer sandbox (`/tmp/cipfs-review3`)
re-runs the c-ipfs battery (differential + mesh gate + probe) after
every verified-surface commit and every shipped release once the
regression clears (hourly cron automates detection; cleared-state
rule: mesh 8/8 AND probe 0). Rollback through Phase 3 is a rebuild
with the kubo backend — no code reverts.

## Risks

- Upstream regression persistence — mitigated by the D5 precondition
  and the reciprocal session channel (every finding to date was
  acknowledged or fixed within hours).
- Rarely-exercised FFI edges (log drains under load, long-lived API
  sessions) — Phase 2's ladder surfaces them on regtest before any
  default flip.
- Backend drift during the dual window — mitigated by the CI leg;
  keep the window short.

## Out of scope

Wire identity, topics, chain-scoping, and pool protocol behavior do
not change. The swap is backend-only by construction; anything that
would alter the wire is a bug, not a migration step.
