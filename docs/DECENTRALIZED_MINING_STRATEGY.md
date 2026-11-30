# gnostr-pool Decentralized Mining Strategy

## The one rule

**A miner's hash rate is never taken from the miner.** No log-line parsing,
no self-reported "nominal hashrate", no `share_difficulty` field in a gossiped
announcement. Any number a miner emits about its own work is advisory at best
and is never used for reward accounting. (Parsing miner stdout for a
"reported H/s" dashboard metric has been tried and rejected for exactly this
reason — do not reintroduce it.)

## Why the score exists

The protocol demonstrated in `examples/sample-hash-rate.rs` exists for one
purpose: **to determine each miner's share of the block reward.** It is not a
monitoring metric and not a dashboard number. It is the accounting basis for
splitting the coinbase, and it must be unfakeable because money follows it.

## How a miner is measured

Every miner MUST negotiate with the pools exactly as `sample-hash-rate.rs`
does:

1. **BFT time first.** Pools heartbeat their logical clocks on the control
   topic and each runs the Marzullo consensus from `gnostr_pool_ffi::bft_time`.
   The miner syncs its own logical clock to the pools' heartbeats. Nobody
   trusts anyone's system clock.
2. **Window announcement.** The miner announces a measurement window
   `{"type":"hashrate-window","start":…,"end":…}` in *consensus* time on the
   control topic. Each pool validates it against its own consensus clock —
   not in the past, not too far ahead, sane duration — and rejects clock
   games.
3. **Mining inside the window.** The miner mines double-SHA256 shares whose
   hashes show at least the target leading-zero bits, publishing each as
   found, but only while its consensus clock is inside the window.
4. **Independent verification.** Every pool verifies every share itself:
   recompute the PoW, check the window bounds, dedupe. No pool trusts another
   pool's verdict and no pool trusts the miner's claim.
5. **Score.** The headline score is *sum of work per consensus second*:

   `score = accepted_shares × 2^target_bits / window_secs`

   Not a bare average of achieved difficulties. A bare average can be inflated
   by withholding low-difficulty shares — and crediting achieved bits
   (`2^lz`) is luck-dominated, since `E[2^lz]` diverges conditioned on meeting
   the target. Total expected work per consensus second cannot be inflated.
6. **Attestation.** After a short propagation grace, each pool publishes
   `{"type":"hashrate-score",…}` on the control topic. Honest pools compute
   identical scores from the same feed; a divergent pool stands out
   immediately.

## Why the score cannot be faked

- **No work, no share.** Verification is a hash recomputation; a share cannot
  be claimed without having done the work.
- **No stretched window.** Window bounds live in BFT consensus time, so a
  miner with a skewed or lying system clock gains nothing — shares outside the
  window are rejected by honest pools.
- **No selective reporting.** Scoring counts accepted shares at target
  difficulty over the consensus window, so withholding shares only lowers the
  miner's own score.

## Paying out: the split is in the block itself

This is the point of the whole design, and the part that must never be lost:

**The block reward is split in the coinbase of the block the mesh mines.**
The pools reach consensus on the verified `hashrate-score`s, and the coinbase
transaction pays each miner's address its proportional share of the reward
*in the block itself*.

Consequences:

- There is **no centralized pool operator**. No operator wallet that collects
  the coinbase and redistributes it later, no payout run, no accounting
  backend, no trusted intermediary who could withhold, delay, or miscount.
- The reward split is as durable and as verifiable as the block: any full
  node can recompute each miner's share from the coinbase outputs and the
  consensus attestations behind them.
- Pool software serves templates and verifies shares — it never custody
  funds.

## Auditing the split: the anchor trail

Every verified split also becomes a **deterministic audit artifact**
(`src/jobs/`): the split's (miner, address, weight) entries are scaled to
the audit subsidy and signed into per-miner CoinJoin-style legs (input *i*
binds output *i* by a real SIGHASH_SINGLE signature), and the window's
scores and split are committed into an OP_RETURN anchor —
`OP_RETURN <window:8> <scores:32> <split:32>`, 76 bytes, inside Core's
80-byte standardness envelope. Same state, same bytes, on every
orchestrator: the SHA-256 commitment over the canonical record lets one
machine prove to another that it computed the same split from the same
attestations. Records append to `payout-audit.jsonl` (de-duplicated by
commitment) and gossip on the control topic.

The on-chain form is deliberate and cheap for a miner: a zero-fee
anchor transaction can only be included by the pool that FINDS the
block — zero-fee transactions do not relay, so block inclusion is
exactly the miner's privilege. The pool exercises that privilege
end to end: every node the orchestrator launches admits fee 0
(rbitcoin-node with `--min-relay-tx-fee 0`, the Core-shaped wallet
and Qt nodes with `-minrelaytxfee=0`), and with `GNOSTR_ANCHOR_SUBMIT=1`
the watcher submits one anchor per found block to the pool node's own
mempool, paying zero fee — the change output returns the entire
input. The end-to-end proof on regtest is `scripts/audit-trail.sh`:
the anchor's txid is read back with `getrawtransaction`.

Two privacy layers ride the same transaction. Each miner's (or SV2
cohort's) complete record — every leg, canonically serialized — is
ECDH-sealed to the entity's own pubkey and carried as an extra
OP_RETURN `data` output (Core's `{"data":[...]}` array form): the
pool transports ciphertext; only the entity reads its proof. The
aggregation itself references hashes, never payloads: the window
commitment covers the root of the sorted per-entity record digests,
so two orchestrators prove they sealed the same records without
revealing them. The on-chain script stays 76 bytes regardless — the
entity root lives in the JSONL record and the cross-machine
commitment, not in the OP_RETURN.

## Topology and fault budget

Spin-up mirrors the example: `--pools 3 --miners 5`, etc. Every miner runs the
negotiation above against the pool set. With 3 pools, `f = 1`: one Byzantine
pool is tolerated, and the 2f+1 quorum holds because every pool sees every
other pool's heartbeats and attestations. Scaling miners does not change the
fault model; adding pools raises `f` as `(pools − 1) / 2`.

## Current state

- `examples/sample-hash-rate.rs` — standalone proof of concept of the
  negotiation, verification, and scoring protocol.
- `docs/BFT_TIME.md` — the BFT clock consensus the windows are anchored to.
- **Live**: `gnostr-hashrate` (`--role miner|verifier`) runs the protocol
  against the real mesh. The orchestrator starts the miner role on every miner node
  and a verifier on every pool node; measurement shares travel on
  `gnostr-pool/hashrate/v1`, and pools gossip `hashrate-score` attestations
  on the control topic, which the dashboard renders as pool-verified H/s.
  The live verifier is stricter than the PoC: shares must meet the protocol
  target bits (not the claimed bits) and must arrive within the window plus
  grace on the verifier's own consensus clock (no backdated timestamps).
- **Live payout**: the orchestrator aggregates the pools' attested scores
  (median per miner across pools) and writes
  `.gnostr/pool/.ipfs/coinbase-outputs.json` as INTEGER milli-H/s
  weights; the pool server re-reads that file on every template and pays
  each miner's `reward-accounts.json` address its exact integer ratio of
  `coinbase_tx_value_remaining` (rounding remainder to the largest
  weight — exact to the satoshi, machine-checked; see
  `pleblottery::coinbase_spec`). Quorum rule: while split mode is
  configured but no verified weights exist yet, the pool hands out no
  work at all — channels open, no jobs are distributed, no blocks are
  produced, and no coinbase pays anyone until the mining quorum is
  verified. Only a pool started without the split env var pays its single
  configured address. Verified end to end on regtest: mined blocks pay
  miner-1 and miner-2 their attested ratios, and each miner's wallet sees
  its coinbase.

## Test boundary

The money-handling and score-handling paths are pure functions under
test (see AGENTS.md gates — `cargo test` must stay green):

- `pleblottery::coinbase::parse_split` / `distribute` — split-file parsing
  policy (bad-entry skip, wrong-network rejection, output cap) and the
  exact-sum invariant with remainder-to-largest; zero-value outputs are
  filtered (0-sat TxOuts are consensus-invalid dust).
- `pleblottery::coinbase_spec` — the split algorithm stated as an exact
  integer model and **machine-checked in Lean 4** (`spec/lean/
  GnostrCoinbase.lean`, regenerated and verified by
  `scripts/verify-spec.sh`): per-output floors never exceed the template
  value, floors never over-assign (so the remainder never saturates), the
  remainder rule keeps the coinbase sum exact to the satoshi, and the
  remainder recipient's output is never dust. Production runs the SAME
  exact arithmetic (integer weights on the wire, floors via a u128
  intermediate — exact for every conceivable coinbase value and weight),
  so the invariants hold of the coinbase builder itself; the parity test
  is unconditional.
- `gnostr_pool_ffi::chain::aggregate_rates` — median-across-pools,
  staleness window, no-account-no-pay, malformed-input isolation.
- `gnostr_pool_ffi::chain_spec` — the fault budget **machine-checked in
  Lean 4** (`spec/lean/GnostrChain.lean`): over the order-theoretic
  median, a strict majority of attestations for v makes v a median;
  under a strict majority ANY median equals v (a Byzantine minority
  cannot move the payout — with n = 2f+1 pools, f+1 honest attestations
  outvote any f Byzantine values); and any two medians coincide, so the
  odd-count index rule and the even-count average agree. Property tests
  demonstrate the theorems on the production index rule and show the
  bound is tight (a bare minority of honest attestations CAN be
  outvoted).
- `gnostr_pool_ffi::hashrate::{verify_share, window_score}` — the
  anti-fake core: verifier-clock arrival bound (late shares rejected
  without consuming their nonce), nonce dedupe, exact PoW recompute
  against the protocol target, and the expected-work score
  (`accepted × 2^bits / secs`).
- `gnostr_pool_ffi::hashrate_spec` — the score's "cannot be faked"
  claims **machine-checked in Lean 4** (`spec/lean/GnostrHashrate.lean`):
  the work numerator grows with accepted shares (withholding can only
  lower a miner's score), grows with target bits, is zero without
  shares, and the per-second division preserves the order. A
  model-parity test pins production's f64 score to the integer model in
  the f64-exact range, and a sweep demonstrates the monotonicity.
- `gnostr_pool_ffi::verify_share_spec` — the verifier's acceptance
  POLICY **machine-checked in Lean 4** as a state machine over arrival
  traces (`spec/lean/GnostrVerifyShare.lean`): the tallies conserve
  (every in-window share gets exactly one verdict), no accept happens
  without an in-window, in-bound, PoW-valid share, a replay never
  double-accepts (a double-accept would be direct score inflation), and
  an out-of-bound rejection leaves the dedupe set untouched — so a
  timely retry is accepted and the early-replay griefing attack fails.
  A trace-parity test drives the real `verify_share` and the executable
  model through the same scripted arrivals, comparing verdicts, tallies,
  and the dedupe set after every event.
- `gnostr_pool_ffi::jobs::anchor_spec` — the audit trail's determinism
  contract **machine-checked in Lean 4** (`spec/lean/GnostrAnchor.lean`):
  sorting canonicalizes (any gossip arrival order of the per-entity
  lines yields the same root), the newline-joined material determines
  the lines, and the canonical anchor-commitment encoding is injective
  on well-formed records — so equal commitments imply equal
  (chain, window, scores, split, entities, tip) up to SHA-256
  collision resistance. The WF preconditions state exactly why the
  controlled-value discipline (quote-free chain names, 64-hex fields)
  matters. Parity tests pin the verified encoder to
  `audit::anchor_commitment` and the verified material to
  `entity::entities_root` byte for byte.

## Next phases

1. **Consensus-clock slew fix.** `hashrate::ConsensusClock::now`
   extrapolates the last file read at *wall* rate, ignoring the
   sidecar's `slew_rate`. In-cluster clock files show `slewing` at
   0.995 with consensus lagging wall by tens of seconds, so verifier
   arrival bounds and miner window edges drift from true consensus time.
   Standalone repro (live clock file, even 30 s behind + slewing) grinds
   at full speed, so the grinding collapse is environmental, not the
   clock read — but the slew blind spot remains a correctness bug.
2. **Grinding-stall diagnosis.** In-cluster `--debug-quorum` runs
   sometimes produce 2–5 hashes per 4 s window instead of ~900 K with
   identical commands. Standalone runs at `--workers 2` sustain ~225
   KH/s; the next probe is `sample <pid>` thread stacks during a live
   stall to locate the block (open-wait, close-wait, or worker join).
3. **Larger network simulation.** `tests/ffi_mesh.rs` (ignored: spawns
   real kubo nodes) propagates state across meshes; exercised to n=120
   locally. Extend to multi-pool topologies with Byzantine clock
   injectors before raising pool counts on real machines.
