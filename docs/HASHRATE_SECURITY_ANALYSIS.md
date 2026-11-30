# Verified-hashrate security analysis — the manipulation surface

The verified H/s metric is the pool's money: it sets the coinbase
split (`coinbase-outputs.json` → integer weights →
`pleblottery::coinbase_spec`, machine-checked). This document is the
adversarial review the designer ordered (2026-11-29): **assume
attackers will try to game it.** Every vector below was checked
against the CODE, not the docs. Verdicts: **MITIGATED** (structural,
with the enforcing code/proof named), **BOUNDED** (real but limited,
with the bound named), **OPEN** (needs work — ranked).

The one rule (docs/DECENTRALIZED_MINING_STRATEGY.md): no self-reported
numbers — every share's PoW is recomputed by the pools. Everything
follows from where that rule is enforced and where it is not.

## The pipeline under review

miner grinds `sha256d(window_start ‖ miner ‖ nonce)` shares → pools
re-verify each share (PoW recompute, protocol target, arrival bound
on the pool's BFT clock, per-window nonce dedupe —
`hashrate.rs::verify_share`) → each pool attests
`hashrate-score` per closed window AND writes a LOCAL
`<pool>.scores` file → the orchestrator's `start_reward_split`
(chain.rs:3056) reads ONLY its own pools' local files, medians per
miner (`aggregate_rates`), and writes integer milli-H/s weights →
the pool server pays the split.

## Forgery and replay — MITIGATED

- **Claiming work never done (self-report).** The share preimage is
  hashed by the pool; leading zeros cannot be claimed, only found.
  Score credits `2^protocol_target` per accepted share — never the
  achieved bits (luck-dominated) and never the claimed bits
  (farmable). Machine-checked: `GnostrHashrate` anti-fake
  monotonicity; `GnostrVerifyShare` acceptance policy.
- **Replaying old shares into a new window.** `window_start` is in
  the preimage; an old share does not hash for the new window.
- **Replaying own shares.** Per-window nonce dedupe
  (`ws.seen.insert(nonce)`), acceptance-trace machine-checked.
- **Replaying another miner's shares.** The miner identity is in the
  preimage: replaying victim shares credits the VICTIM. Grinding
  shares under a victim's name costs real work and also credits the
  victim. No theft, no denial without work.
- **Sybil miner identities.** Weights are work-proportional; splitting
  one machine's hashpower across N identities sums to the same
  weight. No gain.

## Timing — BOUNDED, one OPEN dependency

- **Late shares.** Arrival-bounded on the POOL's clock
  (`receipt ∈ [start, end+grace]`); the miner's claimed timestamp is
  never consulted. Verified acceptance trace in `GnostrVerifyShare`.
- **Pre-mining / burst-dumping.** Window starts are deterministic
  (`(now/5).ceil()*5 + lead`), so shares for future windows CAN be
  ground in advance. This shifts WHEN work is presented, never HOW
  MUCH exists: total work per window stays bounded by real hashpower
  integrated over time, and the payout is work-proportional, so there
  is no long-run gain. Short-run: an honest pool attests EVERY closed
  window (score 0 for an idle miner), so a spike decays to the real
  rate within one window (~20s). The 180s `stale_after` only shields
  a miner's last score when POOLS stop attesting — i.e. it is
  DoS-gated, not miner-gated. Verdict: BOUNDED to ~1–2 windows of lag
  by honest attestation; note the DoS coupling.
- **Clock manipulation — OPEN (F1 below).** The arrival bound and the
  window schedule both derive from the BFT clock; the clock's sample
  intake is the one place an unauthenticated stranger reaches the
  metric.

## F1 — OPEN: BFT clock sample sybil (rank 1)

`time_sync.rs` keeps one sample per PEER ID from ANY `health`
heartbeat on the control topic and feeds Marzullo with a fault budget
of f=2 (needs ≥2f+1 fresh samples). On a PUBLIC mesh (Global signet)
anyone can join and heartbeat arbitrary `ts` values from arbitrarily
many peer IDs: the sample set is sybil-floodable and the f-model
(≤f faulty samples) silently breaks. Impacts, honestly bounded:

- Shifting EVERY node's clock equally is self-consistent (windows and
  arrival bounds move together) — drift, not theft.
- The exploitable shape is ASYMMETRIC: eclipse one pool's sample set
  so its arrival bounds diverge from the miners' schedules — honest
  shares get rejected (griefing), or a colluding miner's late shares
  get accepted by the shifted pool. That pool's attestation then
  diverges from the orchestrator's other pools and the per-miner
  MEDIAN rejects it — **provided the orchestrator runs ≥3 pools**
  (median of 2 is a mean: one shifted pool moves the money — F4).
- Single-orchestrator topology (today's demo, pools in-process on one
  machine) blunts this: all pools share the same heartbeat view and
  shift together. The attack has teeth exactly in the multi-operator
  federation the project is heading toward.

Mitigations, in order of leverage:
1. Weight/limit clock samples to heartbeats from KNOWN pool/miner
   identities (the orchestrator knows its own nodes' peer IDs; a
   federation publishes its member set), or cap samples per /16 and
   scale f with the sample count. Spec-able in Lean (the Marzullo
   coverage theorem already exists — extend it to weighted samples).
2. Sign clock samples (pool keys), so samples are attributable and
   slashable-by-exclusion.
3. Monitor: alert when the sample spread exceeds a threshold (the
   clock file already carries `samples` and `status`).

## F2 — BOUNDED: aggregation freshness and burst lag

`start_reward_split` refreshes every 10s; entries expire after
`stale_after` (180s; 60s in debug). A miner cannot extend its own
staleness (pools keep attesting zeros — see Timing), but a
pool-outage window lets the last honest score linger up to 180s.
Acceptable for the demo; a federation should carry attestation
timestamps INTO the split file and let the pool server refuse weights
older than K windows (spec-able: freshness is arithmetic).

## F3 — BY DESIGN, but do not extend it silently: the trust root

The split's inputs are the orchestrator's OWN pools' local files —
NOT gossip. Gossiped `hashrate-score` attestations are UNSIGNED and
taken at face value by the DASHBOARD (display only). This is correct
today: forging gossip can deface the dashboard but cannot move the
coinbase. The rule going forward: **any future code path that lets
REMOTE attestations influence the split MUST add attester
authentication first** (pool keys + signatures + membership), or the
sybil attestation flood becomes a money attack. This sentence is the
load-bearing warning of this document.

## F4 — MINOR: quorum width

The per-miner median runs over the orchestrator's pools. Median of 2
is a mean: one faulty/shifted pool moves the result. Run ≥3 pools for
1-fault tolerance, ≥2f+1 for f (the demo defaults of 2–3 pools are
fine for a demo; a federation needs the arithmetic in its config
review). Machine-checkable trivially (median fault bounds).

## What is already machine-checked

- `GnostrHashrate` — anti-fake monotonicity of the score function.
- `GnostrVerifyShare` — the acceptance policy (arrival bound, dedupe,
  PoW recompute) against its event-trace model.
- `GnostrBftTime` — Marzullo window coverage under the f-model (F1 is
  about the model's PREMISE on public meshes, not the theorem).
- `pleblottery::coinbase_spec` / `GnostrCoinbase` — the split
  arithmetic (integer weights, exact sums, remainder policy).
- `GnostrCoinjoin` — decentralization of the join (consent, theft,
  no-authority, liveness).

## Recommended work, ranked

1. **F1 clock hardening** (identity-weighted samples or signed
   samples) BEFORE any multi-operator federation ships. Lean-extend
   the Marzullo spec to the weighted model.
2. **F3 guardrail as code**: a type-level or review-level rule that
   `start_reward_split` consumes only local, authenticated inputs —
   plus a comment at every future remote-attestation seam pointing
   here.
3. **F4 config check**: warn at boot when `--pools < 3` outside debug
   modes ("median of 2 is a mean").
4. **F2 freshness in the split file** (attestation window timestamps
   carried through; pool server refuses stale weights) when
   federation work begins.

Analysis by code inspection at commit 198e3a8fd; every claim above
names the enforcing site so future drift is greppable.
