# The anchor nonce — gaps miners re-rooting via the coinjoin anchor

Status: mechanism PROVEN on-chain (E1), the field shipped (E2), the
delegation design below (E3). Designer-approved exploration.

## Live verification (E3.6) — status and the template-source blocker

The delegation pipeline is code-complete and verified up to the
template boundary. What is proven:

- The reconstruction math is locked across the two crates:
  `pleblottery::delegation` and `cpu_miner_sv2::anchor` assert the
  SAME hardcoded block root for the same fixture (anchor nonce 42 →
  `a26abbde2f7d42760c12aae1920f5f341746876f5f2cf173edb3e1fed480301f`),
  so the miner and the pool cannot drift.
- `GET /api/delegation` is served by the production pool binary and
  answers 200 (null with no anchor in the template). Found and fixed
  in E3.6: `src/bin/gnostr-pool-server.rs` never started the web
  server (the axum API lived only in the unused `src/main.rs`).
- The detection runs on every template
  (`template_distribution_client_handler`): "no FLAG_NONCE anchor in
  this template's tx set" until a join arrives.

The template-source blocker is RESOLVED (option 1). The pool now uses
rbitcoin-node's TP as its template source, so its jobs carry the demo's
joins and the delegation fires live (`anchor delegation: tx index N
nonce offset M (K template txs)`). Getting there took three interop
fixes, each committed:

- **TDP handshake flags** (`db1e284ca`): the pool sent
  `setup_connection_flags = 0b0101` (mining flags) in the TDP
  SetupConnection. rbitcoin's spec-compliant TP rejects any TDP flags →
  `FailedToInitiateConnection`, service exit. Fixed to 0; the handshake
  now completes and templates flow with real tx sets.
- **Extended-channel prefix** (`ff7bbb292`): `handle_open_extended`
  used `next_prefix_standard()` (the full 32-byte extranonce → 0
  rollable bytes → `min-extranonce-size-too-large` for any request > 0,
  latent while miners asked for 0). Now `next_prefix_extended`, with the
  prefix counter shrunk 8→4 bytes so range_2 has the 8 rollable bytes
  the carve needs. Extended channels now open.
- **Delegation re-fetch** (`ebb901440`): the delegation lands just after
  the job, so the job-start fetch saw the previous template's delegation
  (merkle mismatch) forever; the miner now re-fetches on a 1s timer.

The REMAINING blocker — a pool↔miner SV2 schema mismatch on
`OpenExtendedMiningChannelSuccess`. The miner's stratum-core (the
plebhash `2026-09-16-standard-and-extended-channel-type` fork, pinned
workspace-wide for `SupportedChannelTypes::StandardAndExtended`) added
a `group_channel_id: u32` field to that message; the pool's
sv2-services (gnostr-org/stratum v1.4.0) does not have it. The pool
sends 67 bytes, the miner expects 71 and fails to parse
(`parser error: Binary error: ReadError(67, 71)`), so the extended
channel opens pool-side but the miner drops the success and never mines.
Neither gnostr-org/stratum v1.4.0 rev has the field, so it is not a
rev bump. The fix is to add `group_channel_id: u32` (after
`extranonce_prefix`, encoded last — matching the miner's schema) to
`OpenExtendedMiningChannelSuccess` in the pool's stratum
(gnostr-org/stratum) and set it (0 for extended-only channels) in
`handle_open_extended`; or align the two stratum forks. This is a
dependency-level change on the fork the designer owns.

Once that field is added, the full path is in place: rbitcoin TP →
template with a FLAG_NONCE join → delegation → `/api/delegation` →
miner anchor mode → re-root → pool reconstruct-verify → mutated block.

## The mechanism

![The anchor nonce — a gaps miner re-roots without asking anyone](assets/anchor-nonce.svg)

A gaps-only miner (`--gaps`, `nonce_gaps` in
`miner/src/lib/config.rs`) grinds assigned windows of the 2^32
header-nonce space. The windows are a per-merkle-root notion: vary
anything a transaction commits to and the whole space resets. The
coinjoin memo anchor is the one transaction in the block whose bytes
can vary WITHOUT invalidating anything:

- `GnostrCoinjoin.zero_tail_irrelevant` — the anchor sits past every
  leg, outside every SIGHASH_SINGLE signature and outside the
  balance. Mutating it changes the txid (and the block's merkle
  root) and no leg signature fails. A SIGHASH_ALL join could never
  serve.
- **E1 (live proof, private signet, block 284)**: a mempool join
  (`2f3447357f1840256a87aed43e7ead48bf5d0fdddd997dbd600228135b4a6e5d`)
  was mutated in the anchor (one byte →
  `8887c41fb7bf9b2676c1dbc30d346a0eb44432fcd6e31fd3523bccbe22ca953b`),
  hand-built into a block
  (`00000326a2d3686fea3d0b3f75746d1f52032022c16a23c9c679edd5d1633dcf`),
  and accepted onto the ACTIVE chain. The original was evicted from
  the mempool (its inputs spent by the confirmed mutated form).
  Consensus itself validated the mutated join's leg signatures.
  Earlier attempts are visible in `getchaintips` as valid-headers
  side blocks; the one invalid entry is the endianness bug in the
  first grind script, correctly rejected `high-hash`.
  The chain is a throwaway private signet — these hashes are the lab
  record of the run, not a permanent reference. The result is
  reproducible: any private signet, any mempool join, the same
  probe.

## The field (E2, shipped)

`jobs::memo` layout gains `FLAG_NONCE (4)` and an 8-byte
little-endian slot right after the flags byte — little-endian so a
miner increments it naturally. The pool's builder writes `Some(0)`
(`chain.rs::build_join`), so every join anchor carries the slot.
Codec: strict parse (truncated nonce fails loudly), roundtrip and
placement tests.

## Why delegation is required (the stratum-core reality)

In standard SV2 channels the miner never sees the transaction set:
`validate_share` (stratum-core
`protocols/v2/roles-logic-sv2/src/channels/server/standard.rs:333`)
takes the merkle root from the POOL's job
(`job.get_merkle_root()`, precomputed at job creation) and builds
the header from `(share.version, prev_hash, job.merkle_root,
share.ntime, nbits, share.nonce)`. The share carries only
`(job_id, nonce, ntime, version)` — the miner's only degrees of
freedom are the header nonce, ntime, and version. It cannot touch
the anchor because it does not have it.

So the pool must DELEGATE: hand the gaps miner the anchor's data and
accept the anchor nonce back with each share.

## The delegation design

**Job creation (pleblottery).** The template-distribution feed
already delivers the full tx set. When a template contains a join
whose anchor parses as a memo section with FLAG_NONCE, the pool
records: the anchor tx index, its raw bytes, its merkle path
(sibling hashes up to the root), and the nonce offset inside the
serialized tx (fixed by the layout: the memo section starts after
the PUSHDATA2 header; the nonce is at section offset 33).

**The wire.** Extended channels are the natural carrier:
`SubmitSharesExtended` already has an extranonce field, and the
pool defines the extranonce layout — carve it:
`[coinbase extranonce | anchor nonce (8 LE)]`. The miner increments
the anchor half; the coinbase half stays as issued. (Alternative: a
custom SV2 message type for anchor-shares. The extranonce carve
needs no protocol extension and is the recommended path.)

**Miner side (cpu_miner_sv2, --gaps).** On a template with a
delegated anchor: grind header nonce in the gap ranges; when the
ranges exhaust (or on a schedule), increment the anchor nonce,
recompute the anchor txid and the merkle root via the path, and
resume. Each share reports the anchor nonce it used in the
extranonce.

**Design B — the witness commitment is recomputed per bump.** The
plan above under-specified one consensus fact: the anchor is a
segwit (P2WPKH) join, so bumping its nonce changes BOTH its txid
and its wtxid. The coinbase's BIP141 witness commitment covers the
wtxid tree — a stale commitment makes the block consensus-invalid,
so "shares validate but blocks don't" (theatre) is the failure mode
of the naive design. The resolution, implemented on BOTH the pool
(`pleblottery/src/delegation.rs::anchor_share_root`) and the miner
(`miner/src/lib/anchor.rs`, a line-for-line mirror locked to the
pool by a cross-crate test vector): per bump, recompute the anchor
wtxid, fold the witness merkle root over `[0x00..00, ...wtxids
with the mutated anchor]`, recompute the witness commitment
(sha256d of root ‖ 32 zero bytes), rewrite it in the rebuilt
coinbase, THEN derive the coinbase txid and fold the block tree.
The two implementations assert the identical hardcoded root for the
identical fixture — a drift on either side fails a unit test.

**The wire, as implemented (E3.5).** The pool serves the delegation
at `GET /api/delegation` on its web port (JSON, byte fields
base64): template_id, the template's coinbase merkle path, the
anchor's tx index / bytes / nonce offset, and the full witness-
encoded tx set (the miner runs the same full-tree fold as the pool,
not a path shortcut — one algorithm, two crates, zero divergence).
The miner correlates by merkle path: stratum-core's job factory
clones the template's path into every extended job unchanged, so
the delegation applies to a job iff the job's path equals the
delegation's. The extranonce carve is `[coinbase part | anchor
nonce (8 LE)]` within the channel's existing rollable extranonce
(the miner requests 8 rollable bytes); no protocol extension.

**Pool verification — by reconstruction, self-enforcing.** On a
share: split the extranonce; rebuild the anchor tx from the ISSUED
bytes with the share's anchor nonce; recompute the txid and the
merkle root via the stored path; build the header
`(share.version, prev_hash, recomputed_root, share.ntime, nbits,
share.nonce)`; check PoW against the channel target; apply the same
job-id/staleness rules as `validate_share`. For a block-found
share, reconstruct the full block with the share's anchor nonce and
submit it to the node — consensus is the final validator (E1 walked
this exact path by hand).

**Why the miner cannot cheat.** The pool never trusts the share's
root: it recomputes everything from the ISSUED job data plus the
share's anchor nonce. Grinding any other byte (the anchor's other
fields, another tx, the coinbase) puts the miner's header on a root
the pool's reconstruction does not reproduce — the share simply
fails. The delegated field is the only degree of freedom, by
construction. Foreign transactions are impossible: the tx set is
the issued job's.

**Accounting.** Shares are PoW-verified per share (the pool's
verified-hashrate rule recomputes every share); the anchor nonce
changes nothing about difficulty accounting or the split.

## Phased plan

1. ~~E1: on-chain mechanism proof~~ (done — block 284).
2. ~~E2: FLAG_NONCE field + codec + pool writes 0~~ (done —
   `0c2283423`).
3. ~~pleblottery: detect a delegated anchor at job creation; store
   index/bytes/path/offset~~ (done — E3.3/E3.4a, the full tx set is
   stored; the path is the miner's correlation key).
4. ~~pleblottery: anchor-aware share verification by reconstruction
   (wraps stratum-core's `validate_share` for anchor-shares)~~ (done —
   E3.4b design B; a found block is assembled pool-side and submitted
   via `submitblock`, since the TP's SubmitSolution can't carry a
   mutated anchor).
5. ~~cpu_miner_sv2: anchor grinding in --gaps mode + anchor nonce in
   the share extranonce~~ (done — E3.5, extended channels; the
   delegation arrives via `GET /api/delegation`, correlated by merkle
   path; the root math is a cross-crate-locked mirror of the pool's).
6. Live verify: a gaps miner re-roots via the anchor and its shares
   verify; the found block carries the miner's anchor nonce.

## Open questions

- ~~Standard vs extended channels for the demo miners~~ — resolved
  (E3.5): extended. The carve wants the extranonce field, the demo
  miners now open one extended channel each, and the 8-byte rollable
  extranonce carries the anchor nonce.
- ~~Whether the miner needs the full anchor tx or just
  `(txid_template, path, nonce offset)`~~ — resolved (E3.5): the full
  witness-encoded tx SET. Design B's witness-commitment recomputation
  needs every wtxid, and sending the set lets the miner run the exact
  fold the pool runs — one algorithm, no path shortcut to diverge on.
- Multiple joins per template: delegate at most one anchor (the
  first FLAG_NONCE join); more adds nothing.
- Race worth knowing: the delegation is detected from the TP's
  transaction data, which lands just after the template. A miner that
  starts the new job before its delegation is served mines that job
  without the anchor and its shares are rejected until the next job
  (the pool's reconstruction never trusts, so the failure is loud and
  self-correcting). On 1-second signet blocks the window is ~ms.
