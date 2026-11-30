# The anchor nonce — gaps miners re-rooting via the coinjoin anchor

Status: mechanism PROVEN on-chain (E1), the field shipped (E2), the
delegation design below (E3). Designer-approved exploration.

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
3. pleblottery: detect a delegated anchor at job creation; store
   index/bytes/path/offset; carve the extended-channel extranonce.
4. pleblottery: anchor-aware share verification by reconstruction
   (wraps stratum-core's `validate_share` for anchor-shares).
5. cpu_miner_sv2: anchor grinding in --gaps mode + anchor nonce in
   the share extranonce.
6. Live verify: a gaps miner re-roots via the anchor and its shares
   verify; the found block carries the miner's anchor nonce.

## Open questions

- Standard vs extended channels for the demo miners (the carve
  wants extended; the demo's cpu_miner_sv2 speaks standard today —
  check what the extended upgrade costs).
- Whether the miner needs the full anchor tx or just
  `(txid_template, path, nonce offset)` — the full tx lets it
  recompute the txid itself; the alternative (pool sends the
  template anchor txid and the miner sends back only the nonce)
  saves bytes but the pool must still recompute the txid, so the
  full tx is the honest choice.
- Multiple joins per template: delegate at most one anchor (the
  first FLAG_NONCE join); more adds nothing.
