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
