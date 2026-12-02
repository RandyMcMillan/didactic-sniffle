# The anchor nonce — gaps miners re-rooting via the coinjoin anchor

Status: mechanism PROVEN on-chain (E1), the field shipped (E2), the
delegation design below (E3). Designer-approved exploration.

## Live verification (E3.6) — VERIFIED on the private signet

The anchor-nonce delegation works end-to-end live. On the private signet
(`--chain signet --signetchallenge 51 --signet-block-time 10
--coinjoin-spam --gaps`, pool on rbitcoin-node's TP), one run showed:

- the pool detects the delegation from the TP's tx data (7 templates),
- the miner fetches it and correlates it with its job by merkle path,
  entering anchor mode (24×: "anchor delegation matched job N (template
  M) — grinding the anchor nonce"),
- the miner **re-roots**: increments the anchor nonce 1,2,…13+ (147
  re-roots), recomputing the block root via design B each time,
- the pool **verifies the anchor-carved shares** (2752 valid, 4 stale-job
  rejects — not anchor failures).

The reconstruction math is locked across the two crates:
`pleblottery::delegation` and `cpu_miner_sv2::anchor` assert the SAME
hardcoded block root for the same fixture (anchor nonce 42 →
`5c3d2adde7e0c9e3c4a460a91df6ee0250c50b2621cf2ededee7d326197c3323`), so
the miner and the pool cannot drift.

Getting there took a cascade of interop fixes (each committed): the pool
binary never started the web server; the TDP handshake sent mining flags
(`setup_connection_flags`); `handle_open_extended` used
`next_prefix_standard` (0 rollable bytes); the pool's stratum
(gnostr-org/stratum v1.4.0) predated sv2-spec PR 162 and lacked
`group_channel_id` on `OpenExtendedMiningChannelSuccess` (backported to
the fork); the pool validated coinbase-split addresses against a stale
config network instead of the detected chain; the delegation re-fetch
raced the job; and — the last one — `anchor_share_root` carved the
anchor nonce out of the coinbase's extranonce, rebuilding a coinbase 8
bytes short of its scriptSig length (unparseable), which panicked the
miner's mining task the instant it entered anchor mode. The fix: the
coinbase commits the FULL extranonce (well-formed); the anchor nonce sits
in it AND mutates the anchor tx, and design B recomputes both.

Note: `--debug-quorum` (tiny 4s hashrate windows) makes the hashrate-BFT
quorum flicker, which holds mining jobs and sticks the miner's job on a
stale template so the merkle never matches — use the default (larger)
windows for a stable quorum when verifying the anchor.

Since the E3.6 arc the orchestrator wires this itself: it always launches
the pool server with `PLEBLOTTERY_TP_ADDR` pointing at rbitcoin-node's TP
(`src/pool_server.rs`), so the pool mines the orchestrator's chain on
every network and SubmitSolution lands pool-found blocks on it. The
pool's embedded bitcoind provider remains only for standalone pool
development. On minable chains (regtest, OP_TRUE custom signet) the
orchestrator also mines ONE bootstrap block at boot
(`chain::kick_bootstrap_block`): rbitcoin's TP holds templates until a
fresh tip connects (its IBD/mempool gates), and a fresh private chain
has no other block source — without the kick the pool waits forever.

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
