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

- live: regtest + signet + testnet5 (every coordinator computes the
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

Per-block, deterministic in the height (every coordinator replays the
same story). Columns: **public** = verifiable by anyone with chain
access; **private** = verifiable only by the pool/entities.

- cmd:

  cargo run --bin gnostr-pool-coordinator -- --chain signet --signetchallenge 51 --signet-block-time 30 --miners 5 --dashboard --tx-spam 1 --coinjoin-spam --gui

| # | Scenario | Public proof | Private proof |
|---|----------|--------------|---------------|
| S1 | User CoinJoin — 2–5 of alice..erin, varying amounts | A tx in the block with N inputs and N equal outputs plus an OP_RETURN (the tip hash); zero fee | Each party's sealed entity record opens with its own key (jobs::entity tests); the entities root is in the window commitment |
| S2 | Miner↔miner CoinJoin — `miner-N@…` wallets join each other | Same shape, inputs spend reward-wallet utxos; labels name the miners | The split that funded them: `reward-accounts.json` + the pools' `.scores` files; payout legs' SIGHASH_SINGLE signatures (jobs::payout tests) |
| S3 | Mixed join — users and miners in one CoinJoin | Both input classes in one tx | Both private columns above, one tx |
| S4 | Ordinary peer payments | Small 1-in/2-out spends between named wallets, labeled | — (fully public by design) |
| S5 | UTXO consolidations | A party sweeps up to 6 small utxos into one output | — (fully public) |

- inspect any of them on the running stack:

  bitcoin-cli -rpcport=18443 -rpcuser=pleb -rpcpassword=pleb getblock <hash> 2

  bitcoin-cli -rpcport=18443 -rpcuser=pleb -rpcpassword=pleb getrawtransaction <txid> true

- the unit proofs behind the private column:

  cargo test --lib jobs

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
