# Decentralized-pool compatibility: test scenario matrix

The plan for proving the pool works — across stacks, miners, and
topologies — as a matrix of async scenarios rather than one-off tests.
Companion to `docs/TEST_MATRIX.md` (which maps the jobs/payout
pipeline's per-feature proofs); this one covers the MESH. Born from
the 2026-12-04 multi-machine campaign, whose ad-hoc runs caught the
seqno-validator wedge, the ident collision, and the co-location traps
that no unit gate saw.

## Three compatibility questions

- **(a) Stack** — the kubo-FFI mesh vs c-ipfs (the #49 swap gate):
  differential, same scenarios against both, kubo as control.
- **(b) Miner** — our cpu_miner vs external SV2 miners against the
  pool server (stratum-core conformance).
- **(c) Topology/flags** — the mesh under permutations of network
  shape, chain, cadence, and the operational flags.

## Scenario dimensions

| Axis | Values |
|---|---|
| Topology | 1-machine cluster · LAN 2-machine · WAN tunneled · divergent-chain bridge · mixed kubo/c-ipfs (post-#49) |
| Chain | regtest · custom signet · global signet · testnet5 |
| Cadence | debug-quorum (4 s windows, 8-bit shares) · normal quorum · 1 s blocks · realistic ≥10 s |
| Flags | `--public` ± · `--enforce-anchor` off/warn/on · `--pool-endpoint` ± · `--protocol` namespaces |
| Load | idle box · contended (parallel session, the 2026-12-04 condition) |

Not every cross-product is a cell: the divergent-chain bridge ×
`--enforce-anchor` cells are where the anchor checks earn their keep;
WAN × realistic-cadence is the remote-mining acceptance cell (demo
cadence makes remote shares stale by physics — recorded in the
2026-12-04 benchmarks).

## Fault injection (the async scenarios)

- Miner restart mid-window (the reconnect loop's home turf).
- Pool-server respawn under its supervisor.
- Mesh partition + heal (kill/restore the tunnel or a node's dial).
- **Replayed `hashrate-window` injection** — covered by
  `stale_anchor_claim_dropped_by_enforcing_verifier` in
  `tests/ffi_mesh.rs` (T1); extend to warn-mode log assertions.
- Byzantine clock injectors (`byzantine_clock_injectors` exists —
  extend with anchor interaction: skewed clocks must trip STALE, not
  corrupt accounting).
- Invalid-PoW share flood (rejection counting, no score inflation).

## Invariants asserted per cell

1. The quorum assembles and STAYS verified (no wedge — the
   2026-12-04 regression class).
2. Attested accounting equals accepted-share sums; zero false accepts
   (the one rule, `docs/DECENTRALIZED_MINING_STRATEGY.md`).
3. Anchor verdicts match the scenario's ground truth (fresh passes,
   replay/foreign flagged or dropped per mode).
4. Blocks mint; the payout audit trail is consistent.
5. BFT clock convergence within the measured bounds (LAN sub-second;
   WAN slew-by-design).
6. Multi-machine idents unique (own-peer fingerprints).

## Tiers

- **T1 — in-process CI** (`tests/ffi_mesh.rs`, ignored tests run by
  the 6-hourly macOS periodic): topologies and faults that need no
  real network. Add scenarios here first.
- **T2 — local live** (`scripts/smoke.sh`, nightly macOS workflow):
  full-stack boot per network type.
- **T3 — remote** (M1 / droplets, `docs/REMOTE_TESTING.md`): the
  runbook's recipes as a scripted tier; the 2026-12-04 probe scripts
  (mesh RTT, log-pipe) promoted into `scripts/` so the tier is
  repeatable.

## Build order

1. Replay-injection T1 test — DONE (`stale_anchor_claim_dropped_…`).
2. Scenario-runner skeleton in `ffi_mesh` (node-pool helpers exist;
   add config-permutation cells).
3. Promote the probe scripts to `scripts/`.
4. T3 tier as `scripts/matrix-remote.sh` driving the runbook.
5. The c-ipfs differential cells activate when #49 phase 3 declares
   (consumer-side probe preserved for the harness shape).
