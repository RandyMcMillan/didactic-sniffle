# stratum_asic plan

Real ASIC mining against the pool, keeping the SV2 cpu miner as the
default development path. The user cannot test against hardware right
now, so every phase lands compile-checked and config-driven, with the
integration points documented — nothing requires an ASIC until the
final smoke.

## A0 — pin survey (this document)

What is already in the tree versus what the feature adds.

Pinned stratum landscape (Cargo.lock, all resolved today):

- `stratum-apps` / `integration_tests_sv2` from
  `stratum-mining/sv2-apps` rev
  `2792cf3d0aa1a109125d5230bec962a3ad41becc` — the cpu miner and pool
  server roles our stack runs.
- `stratum-core` patched to
  `plebhash/stratum` branch
  `2026-09-16-standard-and-extended-channel-type` (commit
  `e4db109420a802443a70e645e8c50ef0a684a899`) for
  `SupportedChannelTypes::StandardAndExtended`
  (stratum-mining/stratum#2393 — not yet on stratum main).
- `translator_sv2` resolves TWICE: 7.0.0 from the plebhash branch and
  1.0.0 from `gnostr-org/stratum` branch `v1.4.0` (commit
  `0b083ab9411a8a4c74421e90134b77410759b6df`), the latter via the
  sv2-apps integration tests. The tProxy crate is therefore already a
  locked dependency at a channel-type-compatible rev — no new upstream
  pin is needed to stand up a translator.

Current mining path: cpu miners speak SV2 to the in-tree pool server,
which negotiates templates with rbitcoin's SV2 template provider
(127.0.0.1:8442). ASICs speak SV1 (stratum v1: `mining.subscribe`,
`mining.authorize`, `mining.submit`) and cannot join that path
directly.

The bridge is the stratum project's **translator proxy (tProxy)**:
downstream SV1 listener for the ASIC, upstream SV2 client to our pool
server. `translator_sv2` is the crate; in the stratum repo it ships as
the `tproxy` role binary.

## Phases

- **A1 — config and launch**: `--stratum-asic[=PORT]` (default off)
  on the orchestrator; launch tProxy as a sidecar with chain-scoped
  ports (SV1 listen + SV2 upstream to the pool server), same pattern
  as the hashrate/time-sync sidecars. Pure builder argv + test, the
  established shape. No ASIC needed to land it.
- **A2 — share accounting**: SV1 workers map to SV2 authorized
  identities at tProxy; the pool's existing share log and audit trail
  must attribute ASIC shares to the configured miner identity —
  check the extranonce prefix the pool server assigns downstream so
  entity sealing (E3) keeps working when an ASIC is attached.
- **A3 — dashboard + smoke**: surface the SV1 listener and connected
  workers on the dashboard; the first real smoke needs one physical
  ASIC pointed at the port (user-run; nothing in CI can fake it).

## Gaps A0 surfaced

- Two `translator_sv2` versions in the lock (7.0.0 and 1.0.0). A1
  must pin the sidecar to ONE (the plebhash-branch 7.0.0, matching
  our channel-types patch) and record why; do not let the binary
  silently resolve to the gnostr-org v1.4.0 copy.
- The channel-types patch (stratum#2393) is unmerged upstream; the
  pool server already needs it, tProxy inherits the requirement.
  Upstreaming that diagnosis is tracked separately.
- ASIC testing is manual-only. Until A3's smoke, the feature is
  compile-checked plus config-reviewed; the cpu miner stays the
  default (`--miners` path untouched).
