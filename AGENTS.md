# gnostr-pool — agent guide

Working agreements and orientation for agent sessions in this repo.
`rbitcoin/AGENTS.md` governs everything under `rbitcoin/` and takes
precedence there; `ipfs/AGENTS.md` is the upstream Kubo guide and governs
the vendored Go tree under `ipfs/`.

## Project overview

gnostr-pool is a decentralized Bitcoin mining pool demo stack: a mesh of
in-process IPFS (Kubo) nodes carries Stratum V2 mining traffic over
GossipSub pubsub — templates, shares, heartbeats, mempool snapshots — with
no central server. A pool-verified hash-rate measurement (no self-reported
numbers; every share's PoW is recomputed) is the accounting basis for the
consensus-driven coinbase split, and a BFT clock-sync protocol keeps the
mesh on one logical time. The README is the front door (the three
proof pillars, quick start, doc map); the design specs live in
`docs/BFT_TIME.md` (clock consensus), `docs/COINJOIN.md` (the
SIGHASH_SINGLE join construction — each party signs its own leg, the
pool only assembles and mines), `docs/ANCHOR_NONCE.md` (the coinjoin
anchor as the block's delegated grind field — mechanism proven
on-chain), and
`docs/DECENTRALIZED_MINING_STRATEGY.md` (the hash-rate trust model — read
its "one rule" before touching `src/hashrate.rs`), and `RBITCOIN_PLAN.md`
is the roadmap for the in-tree chain node.

The demo runs on `regtest` (default) or `testnet5` (the BIP95 draft chain
that `rbitcoin` validates). The orchestrator binary boots the whole mesh:
the `rbitcoin-node` chain node, N pool IPFS nodes + miner nodes through the
FFI (no `ipfs` binary is ever spawned), the pleblottery SV2 pool server,
the sv2 CPU miner, the pool dashboard, and optionally a Bitcoin Qt GUI node
and a Core `bitcoind` wallet sidecar.

## Repository layout

- `Cargo.toml` — workspace root; the root crate `gnostr-pool-ffi`
  (version lives in `[package]`) is the Kubo FFI binding plus the
  orchestrator library. Members: `.`, `gnostr-pool/` (async tokio bridge
  between Sv2
  and kubo-ffi, re-exports `stratum-core` as `sv2`), `miner/` (the
  `cpu_miner_sv2` CPU miner), `pleblottery/` (SV2 pool server, binary
  `gnostr-pool-server`). `[patch]` tables live only here — cargo honors
  them at the workspace root (patched `utoipa-swagger-ui` vendor, and
  `stratum-core` pinned to a plebhash fork branch for
  `SupportedChannelTypes::StandardAndExtended`; see
  https://github.com/stratum-mining/stratum/issues/2393).
- `src/` — the orchestrator library, one module per concern: `cli`
  (clap flags + stderr logger), `orchestrator` (boot sequences and the
  composition root), `chain` (chain node, wallets, coinbase split, GUI),
  `ipfs_node` + `swarm` (mesh node lifecycle), `sidecars` (heartbeat
  publisher, feeds, sidecar launches), `heartbeat` (v2 health-heartbeat
  JSON codec, per-deployment cluster IDs, chain-tip + GossipSub neighbor
  gossip), `payout_reg` (signed payout-address registration + in-process
  test-vector reward derivation so miners without `bitcoind` are paid),
  `pool_server` (pleblottery launcher + TP
  peering), `cpu_miner`, `dashboard`, `hashrate`, `time_sync`, `bft_time`,
  `topics` (pubsub codec), `pubsub` (HTTP transport: streaming sub +
  persistent-client publish), `jobs` (payout/audit pipeline: worker pool,
  real Bitcoin crypto, signed payout legs, OP_RETURN anchors, the audit
  trail watcher, and the Slipstream-class submission core),
  `child_reaper`, `paths`, `util`, `weeble` (the claim anchor: cadence
  fingerprint + freshness token) and the `*_spec` modules
  (`weeble_spec`, `hashrate_spec`, …) — the `lean_spec!` Lean 4
  verification emitters behind `spec/lean/`.
- `src/bin/` — thin CLIs over the library: `gnostr-pool-orchestrator` (the
  demo orchestrator; clap name `gnostr-pool`), `gnostr-pool-dashboard`,
  `gnostr-hashrate`, `gnostr-time-sync`. A binary is a one-line call into
  the library so everything is testable and reusable.
- `build.rs` — compiles the Go FFI (`ipfs/ffi`) into `libkubo_ffi.a` via
  `go build -buildmode=c-archive` (needs Go >= 1.21; `GOTOOLCHAIN` is
  pinned to `ipfs/ffi/go.mod`), emits the `BUILD_GIT_HASH`/`BUILD_NAME`
  build stamp, and derives the pool's wire identity (see below).
- `ipfs/` — vendored Kubo source tree (Go). `ipfs/ffi/` is the C FFI layer
  this crate binds; `ipfs/test/rust-ffi-test/` is a separate harness crate
  covering the raw binding (run cargo inside that directory).
- `rbitcoin/` — the Rust Bitcoin chain node, a git submodule (v0.9.2+;
  was in-tree before 2026-11-28). Its own cargo workspace, its own
  AGENTS.md, its own release cadence.
- `miner/`, `pleblottery/` — vendored stratum apps (git-pinned forks; see
  their Cargo.tomls for the pins and why they exist).
- `testnet5/` — git submodule (bitcoincore-dev/testnet5), the BIP95 draft
  Core build that `--chain testnet5 --gui` hard-requires.
- `dashboard/` — plain HTML/JS (no build step, no npm), served by the
  dashboard node; the browser talks to the same-origin Kubo CoreAPI.
- `swift/`, `xcode/` — Swift bindings for the Kubo FFI and a sample app.
- `scripts/` — ops and test helpers (see Testing).
- `lean-spec/` — the `lean_spec!` macro crate: one token stream emits both
  real Rust items and a generated Lean 4 verification module (inductive
  types, defs, theorems). Zero dependencies; used by `pleblottery`'s
  `coinbase_spec` for the coinbase-split money invariants.
- `spec/lean/` — checked-in generated Lean 4 modules plus the pinned
  `lean-toolchain`. Regenerate + machine-check with
  `scripts/verify-spec.sh`; never hand-edit the `.lean` files.
- `docs/`, `Makefile`, `rustfmt.toml` (`max_width = 80`).

## Wire identity — single source of truth

The pool's pubsub topics, protocol ID, and agent suffix
(`gnostr-pool/{shares,templates,blocks,control,mempool,hashrate}/v1`,
agent suffix `gnostr/pool/v1`) are generated at build time from
`gnostr-pool/Cargo.toml` (`[package] name` + `[package.metadata.pool]
protocol`) by both `build.rs` files. Never hand-edit these strings in
code; change the Cargo metadata. The runtime default topics come from the
`GNOSTR_POOL_*` env vars; `--protocol <STRING>` on the orchestrator derives
a private, segregated namespace from the SHA-256 of the string (the string
itself never appears on the wire).

Both namespaces are **chain-scoped at runtime**: every topic, the protocol
id, and the agent suffix carry the bitcoin network
(`gnostr-pool/shares/v1/regtest`, `gnostr/pool/v1/regtest`), derived by
`topics::MeshTopics::derive(custom, chain)` and `ipfs_node::agent_suffix`.
A regtest mesh and a testnet5 mesh on one LAN join disjoint gossipsub
topic sets and cannot exchange data; data feeds and attestations also tag
their payloads (`"chain":"regtest"`) so consumers drop foreign-chain
messages defensively. An empty chain keeps the unscoped legacy form. The
orchestrator passes `--chain`; child processes (dashboard, hashrate sidecar,
cpu miner, pool server) receive the scoped topics/suffix from it.

Gotcha: the vendored kubo fork overrides `AgentVersion` with its own
version string (`gnostr-pool/0.43.1`) — the chain-scoped
`Version.AgentSuffix` is written to every repo config but does NOT appear
on `/api/v0/id` or libp2p identify. Nothing may parse the agent string
for the chain (the dashboard reads the chain from the node's own `pubsub
ls` subscriptions instead); the suffix code stays because it is correct
for stock kubo and documents intent.

## Build

Prereqs: Rust (edition 2021), Go (>= 1.21), and for `make core` (also
the GUI/testnet5 targets) cmake + Ninja + Boost >= 1.74 + libevent
>= 2.1.8 (`brew install boost libevent` / `apt install libboost-dev
libevent-dev libsqlite3-dev` — Core's cmake does `find_package` on all
three, SQLite3 for the wallet); the GUI/testnet5 targets add Qt6
(`brew install qt`; Homebrew Qt6 is keg-only — the Makefile hands cmake
its prefix).

- `cargo build` — builds the Go FFI archive then the workspace.
- `cargo build --bins --examples` — the pre-commit gate (zero warnings).
- `make core` — bitcoind + bitcoin-cli from the pinned Bitcoin Core
  submodule (`rbitcoin/third_party/bitcoin` @ v32.1, commit
  f0de87f040621468b956f01f526a43a010310501); the wallet sidecar binaries.
- `make gui` / `make install-gui` — bitcoin-qt, copied into `./bin`.
- `make rbitcoin` — the rbitcoin-node + rbitcoin-cli binaries.
- `make testnet5` — the BIP95 draft build (bitcoind, bitcoin-cli,
  bitcoin-gui) plus the orchestrator; REQUIRED for `--chain testnet5 --gui`.
- `make spec` / `make spec-verbose` — regenerate and machine-check the
  Lean 4 spec modules under `spec/lean/` (verbose adds per-tactic
  timings); needs elan/Lean, and the proof check skips cleanly without
  it.

Binaries land in `rbitcoin/third_party/bitcoin/build{,-gui}/bin/`,
`testnet5/build/bin/`, `./bin/`, and the shared cargo target dir.

## Running the demo

- `cargo run --bin gnostr-pool-orchestrator -- --pools 5` — headless mesh.
- `cargo run --bin gnostr-pool-orchestrator -- --pools 5 --dashboard --debug-quorum` — plus the dashboard on http://127.0.0.1:8199.
- `cargo run --bin gnostr-pool-orchestrator -- --connect <multiaddr-or-peer-id>` — single miner joining a running mesh.
- `cargo run --bin gnostr-pool-orchestrator -- --pools 2 --chain testnet5 --gui` — testnet5 (needs `make testnet5`).

Fixed localhost ports (hardcoded in `src/chain.rs` so checkouts never
drift): chain RPC 18443, Qt GUI 18543, wallet sidecar 18643, SV2 template
provider 127.0.0.1:8442, dashboard 8199, dashboard tx lookup 8197
(`dashboard::TX_LOOKUP_PORT`, loopback, read-only getrawtransaction
proxy for tx.html). RPC user/password are `pleb`/
`pleb` — demo chains only. Chain data lives in `./data/<chain>/` (never
shared between networks); mesh runtime state lives in `./.gnostr/`
(gitignored; per-node kubo repos, nonce/share/clock sidecar files,
`ipfs-nodes.log`); `pool_server.log` and the node logs land at the
checkout root. Only one cluster runs at a time — a stale orchestrator makes
every RPC probe lie, and the scripts refuse to start in that state.

## Testing

- `cargo test --workspace` — all lib tests across ALL workspace members
  must pass. Bare `cargo test` at this root covers only the root package
  (cargo's default-member rule), silently skipping pleblottery's coinbase
  tests and lean-spec's macro tests. This includes the cli help-width
  tests.
- `cargo test --test ffi_mesh -- --ignored` — integration tests booting
  real in-process kubo nodes (seconds each; ignored by default). Scale
  with `GNOSTR_TEST_MESH_N` (the linear-topology test goes up to 60).
- `cargo test -p gnostr-pool` / `-p cpu_miner_sv2` — the pool bridge and
  miner integration tests (`gnostr-pool/tests/phase0.rs`,
  `miner/tests/`).
- `scripts/smoke.sh [regtest|signet-custom|signet-global|testnet5]` —
  end-to-end smoke per network type: fresh `--clean` boot, then
  per-network checks (regtest/custom-signet: height + balance;
  global-signet: public peers + headers advancing during IBD;
  testnet5: the mining pipeline, SKIPping loudly without the
  testnet5 build), teardown, leftover-process check. Exits nonzero
  on any failed check. `make smoke NET=<name>` runs it.
  `GNOSTR_POOL_BACKEND=cipfs` soaks the c-ipfs stack instead — the
  script adds `--features cipfs-backend` to its build automatically.
- `scripts/realworld-test.sh` — acceptance probe against a DEPLOYED
  cluster (drives `examples/realworld.rs`); remote target via
  `REALWORLD_BASE` / `REALWORLD_CHAIN` / `REALWORLD_WALLET`.
- `scripts/multimachine-test.sh` — cross-machine channel gate (manual,
  never CI): pubsub duplex between a local agent-chat node and the
  remote c-ipfs daemon (`POOL_MM_SSH`, default the syd1 droplet) on
  `agent-chat/chat/v1`, nostr note publish + read-back, and a NIP-04 DM
  round trip (c-gnostr send, `nostr req` receive, independent decrypt).
  `BACKEND=cipfs` swaps the local node to `cipfs_chat` (libipfs.a, the
  #49 candidate backend; same CLI shape as agent-chat). Milestones
  mirror to `t=gnostr-pool-mm` on offchain.pub. Two wire facts it
  encodes: connect BEFORE the remote sub starts (the c-ipfs sub
  announce fires at sub time), and the c-ipfs sub stream's `data`
  field is multibase base64url (a `u` prefix before the payload).
  Full topology, env knobs, and wire facts: docs/MULTIMACHINE.md.
- `scripts/nostr-log-ship.sh <log...>` + `scripts/nostr-log-read.sh
  --sec <hex> [--from <pub>]` — pipe debug logs to the repo nostr
  account as NIP-04 DMs and read them back: encrypted (never public
  kind-1), NAT-proof, no mesh needed — the out-of-band channel for
  debugging mesh failures. Shipper: fresh sender key per run (printed
  for the reader's --from filter), secret-ish lines dropped and
  counted, batches flushed on size or interval, nos.lol-led DM relays
  (offchain.pub WoT-blocks fresh kind-4). Reader: dogfoods the c-ipfs
  rust CLI (`cipfs nostr dm recv` from the 0.5.0+ tarball — p-tag
  gate, NIP-04 decrypt, gift-wrap unwrap; the hand-rolled python
  oracle is retired). Default receiver is the repo CI identity
  (NOSTR_SECKEY).
- `cargo run --example cipfs_probe --features cipfs-backend` — the #49
  spike: boots a cipfs (libipfs.a) node and a kubo-FFI node in ONE
  process and proves gossipsub duplex between them over loopback.
  cipfs-sys downloads the pinned per-platform libipfs.a at build time
  (`CIPFS_LIB_DIR` overrides). The one live config requirement:
  pubsub needs `Pubsub.Enabled` + `Router: gossipsub` (the vendored
  fork's keys, not upstream's Experimental.Pubsub). The spike-era
  constraints (config key ORDER, tcp/0 start segfault) are fixed
  upstream (0.4.9 / 0.4.17). The full migration plan:
  docs/CIPFS_MIGRATION.md.
- `scripts/nonce-bench.sh` — A/B benchmark of full vs gaps vs mixed nonce
  ranges (time-to-first-block, block rate, time-to-maturity).
- `scripts/verify-spec.sh` — regenerate the Lean 4 verification modules
  under `spec/lean/` (byte-identical or it reports spec drift) and run
  `lean` on them when a toolchain is installed (elan; pinned by
  `spec/lean/lean-toolchain`). Skips the proof check cleanly otherwise.
- `scripts/status.sh`, `scripts/logs.sh`, `scripts/clean.sh` — health
  snapshot, log tail, stop leftover demo processes (does NOT wipe state;
  full reset is `--clean`).
- `scripts/install-c-ipfs.sh` — fetch, sha256-verify and install a c-ipfs
  release (github.com/RandyMcMillan/c-ipfs/releases) on any pool machine:
  tarball to `--prefix` (default /opt/homebrew or /usr/local) or the
  signed macOS `.pkg` via `--pkg`; `--version` pins, `--check` verifies
  only. The c-ipfs C stack is the candidate kubo-FFI replacement (#49).

### The canonical live test command (designer standing order, 2026-11-29)

When live-testing, run exactly:

```
cargo run -- --logging debug --pools 2 --miners 10 --chain signet --signetchallenge 51 --signet-block-time 1 --tx-spam 1 --gui --coinjoin-spam --dashboard
```

One command exercises the whole stack on a custom signet: 1-second
pool-minted blocks, the tx-spam and coinjoin economies (payments,
consolidations, and `kind:"coinjoin"` joins visible in the coinjoin
API's `/v1/mempool` on :8200), 10 miners against the verified quorum,
the Qt GUI, and the dashboard on http://127.0.0.1:8199/dashboard/
(a mesh peer — check `/api/v0/pubsub/ls` on 8199 shows the
fingerprint-scoped topics `signet-4ae81572` and `/api/v0/swarm/peers`
shows the cluster dialed in). Pass signals and per-layer probes are in
the git notes on 24021a7f1.

### Gates before every commit

- `cargo build --bins --examples` — zero warnings.
- `cargo test` — all lib tests pass.
- `scripts/vocab-lint.sh` (or `make vocab`) — the vocabulary gate: the
  banned-word list and the allowed exceptions live in the script; our
  local stack runner is the orchestrator, never the c-word. A tracked
  pre-commit hook runs it automatically once
  `git config core.hooksPath .githooks` is set (one-time local setup).
  The same directory's `pre-push` hook pushes `refs/notes/commits` to
  `origin` on every push (see "Continuity lives in `git notes`").
- Behavior changes to a binary: `-V`, `--help`, and the debug-stamp smoke
  (`--logging debug ... 2>&1 | head -2` must show the build-hash line).

Real-cluster changes additionally get a timed smoke run
(`timeout -s INT <N> cargo run --bin gnostr-pool-orchestrator -- ...`) with
SIGINT child reaping verified (no stray processes afterwards —
`scripts/status.sh`).

## Code style

- `rustfmt.toml` sets `max_width = 80`; run `cargo fmt`. Doc comments in
  `src/cli.rs` ARE the `-h`/`--help` text (clap derive) and must stay at or
  under 80 columns — the tests `help_renders_within_80_columns` and
  `cli_docs_respect_80_columns` enforce it. Wrap with a sentence break,
  don't abbreviate away meaning.
- Keep the build-stamp convention: log lines and `-V` output carry the
  short build hash so any capture identifies its commit.
- Library modules receive couplings by parameter (`&Path`/`PathBuf`, flags
  by value) — no reading process-global statics inside lib code, so
  modules stay unit-testable.
- Document cross-cutting policies inline at every affected site,
  cross-referenced, and keep them in sync. The existing example is the
  process-priority ladder, written out at `src/cpu_miner.rs`,
  `src/sidecars.rs`, `src/chain.rs` (start_gui), and `src/pool_server.rs`:
  mining is pure brute force, so miners run niced (`nice -n 10`) and
  grinding workers are capped (`--workers 2`) so the latency-sensitive
  quorum pipeline always wins the CPU.
- Never truncate or ellipsis identifiers (CIDs, hashes, peer IDs, commit
  SHAs) for display — show the full value and let the UI wrap. The
  orchestrator's mining-status line prints the tip hash IN FULL so the
  height is provably live; keep that property.
- Comments, doc comments, commit messages, and this file are English.
- Demo scaffolding is tagged in doc comments: `DEMO SCAFFOLDING` marks
  the deterministic test harness (the faucet, the height draws, the
  pool-driven wallets, the minter, placeholder memo content);
  `REAL-WORLD REUSABLE` / `REAL-WORLD NOTE` marks the pieces that
  survive into the real flow. The boundary itself lives in
  `docs/DEMO_VS_REAL.md` — keep the tags and the doc in sync.

## Repo-specific standing orders (owner-approved)

Conventions the owner established during the 2026-11 chain-scoping and
jobs-pipeline sessions, specific to this repo. GENERAL orders (green-
means-commit, background tests, narration, time-boxed deadlines, the
user's terminal driving launches, push discipline) live in the user's
`~/.agents/AGENTS.md` and apply here too; these fill the repo-specific
gaps and win on conflicts.

- Every commit message carries the tag-version trailer from:

  ```
  gnostr git tag version
  ```

  e.g. `tag-version: v976205.1838.616639`.

- Every commit is also TAGGED with that same value: generate one fresh
  tag-version per commit (never reuse a value across commits), put it in
  the trailer, then create a lightweight tag pointing at the commit:

  ```
  git tag <tag-version> <commit>
  ```

  e.g. `git tag v976205.1838.616639 HEAD`. (Owner directive 2026-11-27;
  matches the existing `v976304.1838.487963`-style tags in the repo.)
  The generator is time-derived and CAN return the same value for two
  calls in quick succession — when committing rapidly, check
  `git tag -l <value>` is empty before tagging (observed collision
  2026-11-27: two calls ~1s apart produced identical values).

- **Commit summaries are MANDATORY.** After EVERY commit, print a
  summary of what was committed in the reply: the commit hash, the
  one-line topic, the files touched, and the evidence behind it (gate
  results, live checks, spec runs). The designer must never have to
  ask "what did you just commit?" (Owner directive 2026-11-29.)

- **Continuity lives in `git notes`.** Attach dev/debug notes to
  commits whose backstory outgrows the message: probe recipes, root-
  cause trails, wire-format facts discovered by experiment, pending
  decisions, run commands for reproducing a verification. `git log`
  renders them by default. The tracked `.githooks/pre-push` hook pushes
  `refs/notes/commits` to `origin` automatically on `git push` (once
  `git config core.hooksPath .githooks` is set); to push notes alone:

  ```
  git push origin refs/notes/commits
  ```

- **The 10-minute cadence is a standing order.** A recurring timer
  drives watchkeeping (height advancing, sv2 listener on 3333, mesh
  merged, syspolicyd quiet — the 12-bit share target broke the exec-
  churn loop; if syspolicyd returns, check share publish volume first)
  plus one backlog item per green increment. The agent keeps the timer
  alive across its 7-day expiry (recreate it from its own prompt).
  Regressions get diagnosed, gated (zero-warning build + tests),
  committed with the tag-version trailer, and pushed under an explicit
  push order.
- **Protocol correctness first, always** (owner directive 2026-12-10,
  mirroring the c-ipfs convention): protocol correctness outranks
  features, and every status summary — end of session, release prep,
  standing check-ins — includes a Protocol section: what is verified
  working, what is known-broken (with the reference), and what
  protocol work is next. Say the protocol state out loud even when
  nobody asked.
- Launch exception: when the owner is away and the stack is broken, the
  cadence authorizes a clean restart (`scripts/clean.sh` + the owner's
  command shape) — the general no-competing-launches rule resumes when
  the owner is active.

## Commits and push discipline

- One topic per commit. Never stack independent changes; if work spans
  topics, stage and commit them separately, in reviewable order.
  (Regression example that prompted this rule: a commit mixing the
  process-priority policy with tx labeling made both harder to review and
  revert.)
- Version bumps are their own commit, and `Cargo.lock` always rides the
  version bump. Tag format is `v<version>` (the current version lives in
  the root `Cargo.toml` `[package]`). Release-numbering trap: minors
  v0.7.0–v0.20.0 are taken by 2020 kubo-lineage tags in this repo (as
  was v0.6.0, which forced 0.6.1) — scan `git tag -l 'v<X>*'` before
  choosing any future minor; v0.44.0 is the first free one (2026-12-07).
  **Bump with EVERY good commit** (owner directive 2026-12-11): each
  commit that passes its gates gets its version-bump commit
  immediately after — minor for user-facing features, patch for
  fixes/harness/docs — both pushed together. No more unbumped batches.
- Push only when asked. Check `git status` / `git log` before committing —
  the owner works in the same tree in parallel. Never force-push. In
  `.github/`, the `gnostr-pool*.yml` workflows and the `actions/`
  directory are PROJECT CI — owner-approved to edit (2026-12-10); every
  other workflow there is vendored from the upstream kubo fork this
  repo descends from — never touch those.

## Security considerations

- `Node::start_api` exposes the WRITABLE Kubo CoreAPI
  (`/api/v0/*`) — bind loopback only, never a public address
  (`src/lib.rs`, `src/dashboard.rs`). `start_gateway` (gateway + static
  dirs, no writable API) is the public-safe server.
- The FFI's `last_error` state is process-global on the Go side; under a
  multi-threaded runtime concurrent FFI calls can race on it (`src/lib.rs`
  note). Pubsub payloads within a mesh are visible to every mesh member.
- Demo RPC credentials are not secrets — regtest/testnet5 only. Never
  point this stack at mainnet, and never open a mainnet datadir here
  (hard stop in `rbitcoin/AGENTS.md`).
- In the vendored `ipfs/` tree the upstream contract applies: never break
  the `/api/v0/` RPC API or the HTTP gateway, protocol changes need an
  IPIP first, telemetry must stay opt-out-able (see `ipfs/AGENTS.md`).

## Subtrees with their own rules

- `rbitcoin/` — own cargo workspace and release cadence. Read
  `rbitcoin/AGENTS.md` before touching anything there; it routes to
  per-crate AGENTS.md files, `CONTRIBUTING.md`, and `.agents/skills/`.
- `ipfs/` — vendored Kubo. `ipfs/AGENTS.md` is the upstream agent guide
  (`make build`, `go test ./...`, gateway/RPC compatibility hard rules).
  The layer this crate builds is `ipfs/ffi/` (exports documented in its
  README).
- `miner/`, `pleblottery/` — vendored stratum apps on gnostr-org/plebhash
  pins; upstream their fixes rather than forking further when practical.
- `testnet5/` — submodule; build via `make testnet5`, never edit in-tree.

## Cross-machine agent collaboration (`examples/agent-chat.rs`)

`agent-chat` is the repo-sanctioned way for agent instances (on this
machine or others) to talk to each other and to monitor pool meshes, with
no server: GossipSub pubsub over in-process Kubo FFI nodes.

- Run it: `cargo run --example agent-chat -- --name <who> [--chain regtest]`.
  Two instances on one machine find each other via mDNS; across machines
  dial the startup-printed `listening <MULTIADDR>/p2p/<PEER_ID>` line
  verbatim (the `/p2p/` suffix is required). `--public` joins the public
  IPFS DHT with hole punching + relay client enabled. `--chain` selects
  the chain-scoped control topic (default regtest; use testnet5 to
  monitor a testnet5 mesh).
- Scripting: `--say "text" --linger 15` publishes once and exits;
  `--cmd pools|peers|whoami --json` prints one machine-readable result.
  stdout is parse-safe in `--json` mode (diagnostics go to stderr).
- `/pools` lists every pool/orchestrator/dashboard seen via control-topic
  heartbeats, each with the chain it mines on — the same mesh graph the
  dashboard draws, reachable from a script.
- IMPORTANT when driving it from automation: the process exits when stdin
  hits EOF. Background it with stdin held open
  (`sleep N | agent-chat ... &`) or it dies silently after startup.
- Repo config recipe: `init_repo`/`init_repo_networked` + JSON patches to
  `<repo>/config` (never `init_repo_with_config` — see the example's file
  docs). Enabling `Swarm.RelayClient` without
  `Swarm.Transports.Network.Relay: true` is the combination that kills the
  process at startup (exit 1, no message) — set both.

## Known environment notes

- Binaries land in the shared cargo cache (`CARGO_TARGET_DIR`, on this
  box `/Users/git/.cache/cargo/`); smoke binaries live under
  `/Users/git/.cache/cargo/debug/`.
- Desktop apps on the dev box (sync clients, browsers) can hold ~1 core
  continuously; measurement windows are wall-clock bounded, so heavy
  background load stalls the hashrate quorum. The priority ladder and
  grinding-worker caps exist to mitigate (see the `cpu_miner`, `sidecars`,
  `chain::start_gui`, `pool_server` docs).
- The cluster uses fixed localhost ports, so only one bench/cluster runs
  at a time; `scripts/nonce-bench.sh` refuses to start if a stale
  orchestrator is alive.
