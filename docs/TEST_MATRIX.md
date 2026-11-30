# Test matrix: jobs pipeline × network

Every feature of the audit/payout pipeline (`src/jobs/`), the command
that proves it, and the networks where it is demonstrated live. Unit
tests are network-agnostic by fixture; the live column records where
the real chain ran it end to end.

Legend: **cmd** = the exact command to inspect the proof
(`-- --nocapture` on the visual proofs), **live** = demonstrated
against a running chain.

## Payout legs (`src/jobs/payout.rs`)

Byte-identical CoinJoin-style legs; input *i* binds output *i* by a
real SIGHASH_SINGLE signature.

- cmd:

  cargo test --lib jobs::payout

  cargo test --lib jobs::payout::tests::payout_set_visual_proof -- --nocapture

- live: regtest + signet + testnet5 (every orchestrator computes the
  same legs from the same split).

## Audit anchor (`src/jobs/audit.rs`)

`OP_RETURN <window:8> <scores:32> <split:32>`, 76 bytes — inside
Core's 80-byte envelope; canonical JSONL record; cross-machine
commitment.

- cmd:

  cargo test --lib jobs::audit

  cargo test --lib jobs::audit::tests::anchor_visual_proof -- --nocapture

- live: regtest + signet (the anchor is what the pool mines).

## Audit trail driver (`src/jobs/trail.rs`)

Deterministic artifact set for one verified window; canonical account
ordering; chain and tip committed.

- cmd:

  cargo test --lib jobs::trail

  cargo test --lib jobs::trail::tests::audit_trail_visual_proof -- --nocapture

- live: regtest + signet + testnet5.

## Sealed envelopes — E1 (`src/jobs/sealed.rs`)

ECDH + AES-256-GCM to the recipient's pubkey; window-bound (GCM AAD);
wrong key / wrong window / tampering all fail.

- cmd:

  cargo test --lib jobs::sealed

  cargo test --lib jobs::sealed::tests::sealed_visual_proof -- --nocapture

- live: every sealed payload on every chain (regtest anchors carried
  them first).

## Entity records — E3 (`src/jobs/entity.rs`)

Per-entity self-audit records; canonical digests; the window root
references hashes, never payloads; owner-only reopen.

- cmd:

  cargo test --lib jobs::entity

  cargo test --lib jobs::entity::tests::entities_visual_proof -- --nocapture

- live: regtest + signet (one sealed OP_RETURN data output per entity
  rides the anchor transaction).

## Watcher wiring (`src/jobs/wiring.rs`)

Split scaling, JSONL round-trips, submit throttling, RPC body typing,
zero-fee anchor outputs.

- cmd:

  cargo test --lib jobs::wiring

- live: regtest (`scripts/audit-trail.sh` below), signet (the running
  stack's `payout-audit.jsonl`).

## Zero-fee admission (`src/chain.rs` argv)

Every launched node admits fee 0 — `--min-relay-tx-fee 0` on
rbitcoin-node, `-minrelaytxfee=0` on the Core-shaped wallet/Qt nodes.

- cmd:

  cargo test --lib chain::tests::zero_fee_admission_is_in_every_node_argv

- live: regtest (`scripts/audit-trail.sh` — the anchor's change equals
  its input), signet (anchors past coinbase maturity).

## End to end

The pool mines its own audit anchors: watcher → JSONL record →
zero-fee anchor tx → mined → txid read back with getrawtransaction.

- cmd:

  scripts/audit-trail.sh

- live: **regtest — PASS** (anchor txid
  7ca6c21fd5bb1743ecd41395fa7d63714fc986826ca0d81dbf15c61a08609666 on
  the first green run). signet — the live stack grows the trail
  (`data/signet/<challenge-fingerprint>/payout-audit.jsonl`); anchors
  begin once coinbases mature (~block 101 on the private signet).

## Economy scenarios (--coinjoin-spam)

Per-block, deterministic in the height (every orchestrator replays the
same story). Columns: **public** = verifiable by anyone with chain
access; **private** = verifiable only by the pool/entities.

- cmd:

  cargo run --bin gnostr-pool-orchestrator -- --chain signet --signetchallenge 51 --signet-block-time 30 --miners 5 --dashboard --tx-spam 1 --coinjoin-spam --gui

| # | Scenario | Public proof | Private proof |
|---|----------|--------------|---------------|
| S1 | User CoinJoin — 2–5 of alice..erin, varying amounts | A tx in the block: N inputs, N equal outputs in input order (input *i*'s SIGHASH_SINGLE signature binds output *i*), OP_RETURN (the memo section: tip hash + one sealed memo per party) last; the excess over the equal outputs is the fee, paid to the block producer | GnostrCoinjoin Lean theorems + `coinjoin_spec` real-crypto parity; each party's sealed memo opens with its own key (jobs::memo tests); each party's sealed entity record opens with its own key (jobs::entity tests); the entities root is in the window commitment |
| S2 | Miner↔miner CoinJoin — `miner-N@…` wallets join each other | Same shape, inputs spend reward-wallet utxos; labels name the miners | The split that funded them: `reward-accounts.json` + the pools' `.scores` files; payout legs' SIGHASH_SINGLE signatures (jobs::payout tests) |
| S3 | Mixed join — users and miners in one CoinJoin | Both input classes in one tx | Both private columns above, one tx |
| S4 | Ordinary peer payments | Small 1-in/2-out spends between named wallets, labeled | — (fully public by design) |
| S5 | UTXO consolidations | A party sweeps up to 6 small utxos into one output | — (fully public) |

- inspect any of them on the running stack:

  bitcoin-cli -rpcport=18443 -rpcuser=pleb -rpcpassword=pleb getblock <hash> 2

  bitcoin-cli -rpcport=18443 -rpcuser=pleb -rpcpassword=pleb getrawtransaction <txid> true

- the unit proofs behind the private column:

  cargo test --lib coinjoin_spec

  cargo test --lib jobs

## Adversarial / Byzantine scenarios

Who detects what when a participant lies. The pool tolerates
`f = (pools − 1) / 3` Byzantine pools (the 2f+1 hashrate quorum);
everything below is what a single Byzantine actor cannot get away
with. Unit proofs in the left column; live-only behaviors on the
right.

| # | Attack | Detection (unit-tested) | Live behavior |
|---|--------|-------------------------|---------------|
| A1 | Reorder the payout outputs | Every SIGHASH_SINGLE signature fails against the reordered sighash — input *i* binds output *i* (`byzantine_reorder_breaks_every_leg_signature`) | Cross-orchestrator commitment mismatch: the split is not verified and mining holds |
| A2 | Tamper one payout amount | Exactly that leg's signature fails; the other legs still verify — the binding is per-output (`byzantine_amount_tamper_breaks_only_that_leg`) | Same commitment-mismatch path |
| A3 | Forge / bit-flip a leg signature | `verify_der` fails (`byzantine_signature_tamper_fails`) | The CoinJoin tx is invalid; the pool's mempool rejects it loud |
| A4 | Replay a sealed record into the next window | GCM authentication fails — the window is authenticated data (`sealed_record_replay_into_next_window_fails`, `wrong_window_fails_gcm_auth`) | The entity's owner sees the tamper on open, not silently stale data |
| A5 | Inflate a pool's `.scores` file | The scores digest changes → the window commitment diverges from honest orchestrators | The 2f+1 quorum excludes the lie; the split does not verify |
| A6 | Double-spend a CoinJoin input between signing and mining | — | rbitcoin rejects the tx; the join never lands; honest parties re-spend next block |
| A7 | Withhold a CoinJoin signature | — | The tx stays incomplete and is never submitted; the join aborts |
| A8 | Redirect one party's output in an economy join after signing | That leg's SIGHASH_SINGLE signature fails while every other leg still verifies — the binding is per-leg (`coinjoin_spec`: `tampering_with_one_leg_leaves_the_other_signatures_valid`, `redirecting_an_output_invalidates_the_join`) | The join is invalid; the mempool rejects it; the block never carries it |

- the unit column, all at once:

  cargo test --lib jobs

- known adversarial gap (documented, not yet closed): the JSONL trail
  is de-duplicated by commitment but not CHAINED — each record
  commits to its own window, not to the previous record, so a
  orchestrator rewriting history between two honest checkpoints is not
  yet detectable from the trail alone. Chaining (each record carries
  the previous commitment) is the tracked fix.

## Known gaps

- **signet sidecar sync**: the wallet/Qt Core nodes connect to
  rbitcoin-node (`-connect=`, bf8a90e28) but the version handshake
  never completes — `getpeerinfo` shows `version: 0`,
  `synced_headers: -1`, and the sidecar stays at 0 blocks while the
  pool chain advances. regtest does not show this (the audit demo's
  wallet utxos prove regtest sidecar sync works), so it is
  signet-specific. Consequence: the deterministic wallet rescans an
  empty chain and `select_utxo` finds no anchor funding until this is
  fixed. Hypothesis to check in rbitcoin-net: the inbound accept path
  on the custom signet ("no outbound peers; serving only") stalls
  before the version exchange; see peer.rs `accept_received_from_peer`
  and the peers table `version: u32 /* 0 on the connecting
  placeholder */`. Pragmatic fallback if the fix is long: bridge
  blocks rbitcoin → sidecar with `submitblock` and rescan once.
