# gnostr-pool — agent conventions

Working agreements for agent sessions in this repo. `rbitcoin/AGENTS.md`
governs everything under `rbitcoin/` and takes precedence there.

## Commits — one topic per commit

Never stack multiple independent changes in a single commit. A commit
touches exactly one topic; if work spans topics, stage and commit them
separately, in reviewable order. (Regression example that prompted this
rule: a commit mixing the process-priority policy with tx labeling made
both harder to review and revert.)

Version bumps are their own commit, and `Cargo.lock` always rides the
version bump. Tag format is `v<version>` (e.g. `v0.5.9`).

## Cross-machine agent collaboration (`examples/agent-chat.rs`)

`agent-chat` is the repo-sanctioned way for agent instances (on this
machine or others) to talk to each other and to monitor pool meshes,
with no server: GossipSub pubsub over in-process Kubo FFI nodes.

- Run it: `cargo run --example agent-chat -- --name <who>`. Two instances
  on one machine find each other via mDNS; across machines dial the
  startup-printed `listening <MULTIADDR>/p2p/<PEER_ID>` line verbatim
  (the `/p2p/` suffix is required). `--public` joins the public IPFS DHT
  with hole punching + relay client enabled.
- Scripting: `--say "text" --linger 15` publishes once and exits;
  `--cmd pools|peers|whoami --json` prints one machine-readable result.
  stdout is parse-safe in `--json` mode (diagnostics go to stderr).
- `/pools` lists every pool/coordinator/dashboard seen via control-topic
  heartbeats — the same mesh graph the dashboard draws, reachable from a
  script.
- IMPORTANT when driving it from automation: the process exits when
  stdin hits EOF. Background it with stdin held open
  (`sleep N | agent-chat ... &`) or it dies silently after startup.
- Repo config recipe: `init_repo`/`init_repo_networked` + JSON patches to
  `<repo>/config` (never `init_repo_with_config` — see the example's
  file docs). Enabling `Swarm.RelayClient` without
  `Swarm.Transports.Network.Relay: true` is the combination that kills
  the process at startup (exit 1, no message) — set both.

## Gates before every commit

- `cargo build --bins --examples` — zero warnings.
- `cargo test` — all lib tests pass.
- Behavior changes to a binary: `-V`, `--help`, and the debug-stamp smoke
  (`--logging debug ... 2>&1 | head -2` must show the build-hash line).

Real-cluster changes additionally get a timed smoke run
(`timeout -s INT <N> cargo run --bin gnostr-pool-coordinator -- ...`) with
SIGINT child reaping verified (no stray processes afterwards).

## Push discipline

Push only when asked. Check `git status` / `git log` before committing —
the owner works in the same tree in parallel. Never force-push; never
touch `.github/`.

## Working style

- Incremental moves: one step at a time, gates between steps, commit each
  step separately.
- Library modules receive couplings by parameter (`&Path`/`PathBuf`,
  flags by value) — no reading process-global statics inside lib code, so
  modules stay unit-testable.
- Document cross-cutting policies (e.g. the process-priority ladder)
  inline at every affected site, cross-referenced — keep them in sync.

## Known environment notes

- Binaries land in the shared cargo cache (`CARGO_TARGET_DIR`); smoke
  binaries live under `/Users/git/.cache/cargo/debug/`.
- Desktop apps on the dev box (sync clients, browsers) can hold ~1 core
  continuously; measurement windows are wall-clock bounded, so heavy
  background load stalls the hashrate quorum. Priority ladder and
  grinding-worker caps exist to mitigate (see `cpu_miner`, `sidecars`,
  `chain::start_gui`, `pool_server` docs).
