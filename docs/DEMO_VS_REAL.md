# Demo flow vs real-world flow

The demo economy exists to make the construction *observable*: every
mechanism is deterministic, replayable, and labeled, so the
TEST_MATRIX can point at a block and say "that, right there." None of
the scaffolding is the design. This document draws the line: what the
demo does, what the real world does instead, and what does not
change. The construction itself — SIGHASH_SINGLE legs, index
alignment, no coordinator output, excess-is-fee, the leg cap, the
anchor outside every signature — is identical in both; the Lean
theorems don't care who drives. The incentive half of the argument —
why each actor's honest move is the profitable one — lives in
[docs/INCENTIVES.md](docs/INCENTIVES.md).

## The one-paragraph version

In the demo, the pool plays every role: it funds the parties, draws
the amounts, picks the utxos, drives the wallets' signing, assembles,
submits, and mines every block. In the real world the pool's role
shrinks to three things: **publish the round parameters, accept
signed legs, and mine (or not) like any other miner.** Everything
else moves to the parties and their own wallet software.

## Actors and keys

| | Demo | Real world |
|---|---|---|
| Parties | alice..erin + `miner-N@…` — deterministic test-vector wallets the orchestrator drives over RPC | External parties with their own wallets; the pool never holds a party key |
| Who builds the join | `build_join` in the orchestrator | Anyone — assembly is permissionless (`owners_suffice`); the pool offers `/v1/submit` as one door |
| Who signs | `signrawtransactionwithwallet` on the pool's own sidecar wallets | The party's own wallet, signing only its own input SIGHASH_SINGLE after inspecting the full proposal (the cost-#1 discipline) |
| Who mines | The pool, every block (private chain) | Whoever finds the block — the pool is one miner among many |

## Money flow

| | Demo | Real world |
|---|---|---|
| Party funding | miner-hd faucet: 2.0 BTC stakes at setup, right-sized top-ups (`A + 25_000`) when a party can't match | None. Parties bring utxos from their own activity; a party that can't match splits/consolidates its own coins beforehand — the real top-up is self-service |
| Miner join funding | miner-hd tops up over-cap coinbase wallets from the pool's own pocket (internal transfer; the fee recirculates) | The miner converts its odd-sized split payout into window-sized utxos itself (one tx fee) and pays the capped leg fee to whoever mines — a real cost, buying income privacy (docs/INCENTIVES.md) |
| Round amount `A` | Drawn from a 5-step ladder by `sha256(height)` — replayable | A published round parameter (fixed denomination or small set), announced before the round so parties can pre-split |
| Matching | The pool's `pick_utxo` window `[A + min_fee, A + 50_000]`, smallest-first, over RPC wallets | Each party's wallet matches against the published window; the pool enforces the cap at ACCEPTANCE (reject any leg with excess over cap) instead of at picking |
| The fee | Excess over `A`, capped; recirculates to the pool through the split | Excess over `A`, capped; goes to **whoever mines** — the pool cannot count on capturing it, which is why no-harvest is structural, not etiquette |

## Trust and verification

| | Demo | Real world |
|---|---|---|
| "Inspection" | Deterministic rebuild: every orchestrator constructs the identical tx; tamper = commitment mismatch | The party's wallet inspects before signing: round amount, own index, input set, resulting fee. Wallets sign ALL by default — SINGLE signing with pre-sign review is the integration work (PSBT with the sighash type set) |
| Conflict handling | Deterministic rebuild next block; refusal classification stops futile re-sends | Real mempool: BIP125 replacement rules, fee bumping, competing transactions |
| The memos | Placeholder content `{v, party, height, amount_sats, note}` sealed to pool-resolved pubkeys; the demo pool memo key is public | Content per the designer's spec (payout proofs, join receipts); sealed to the parties' own submitted pubkeys; the pool memo key is a real per-deployment secret |
| Privacy | Pool sees everything (it IS every party); labels everywhere — the point is a public, verifiable economy | Pool sees only the legs submitted to it — still coordinator-grade linkage (it assembles), never the parties' whole wallets. Observer-grade unlinkability is the same equal-output shape. Coordinator-blindness stays a WabiSabi/CoinShuffle layer on top |

## Network and policy

| | Demo | Real world |
|---|---|---|
| Chain | Private signet: 1s blocks, trivial difficulty, zero-fee admission, `-datacarriersize=4096`, the pool's nodes are the only peers | Mainnet: real difficulty, real peers, real fee market (`estimatesmartfee` already wired) |
| The memo anchor (>80B OP_RETURN) | Nonstandard but mined by the pool's own blocks | Same rule, honestly: nonstandard — the pool's own blocks can carry it; general relay will not. An external join that wants a big anchor needs the pool to mine it |
| Determinism | Everything derived from height — a test harness property | Rounds driven by live participation: nondeterministic membership, real timing, real races |

## What does NOT change

- **The construction.** SIGHASH_SINGLE per-leg signing, input *i* ↔
  output *i*, no coordinator output, excess-is-fee, the leg cap, the
  anchor outside every signature. `GnostrCoinjoin`'s theorems
  (consent, theft_impossible, owners_suffice, two_party_join,
  zero_tail_irrelevant, fee_within_cap) are statements about the
  transaction shape, not the driver.
- **The verification tooling.** `scripts/verify-spec.sh`, the
  real-crypto parity tests, and the on-chain checks (sighash bytes,
  memo-section parse, fee ≤ n × cap) run verbatim against real-world
  joins.
- **The helpers** (built reusable for exactly this): the window logic
  of `pick_utxo` (becomes the acceptance policy), the memo codec and
  sealed envelopes, the submission refusal classification, the fee
  estimator, `rpc_verbose` diagnostics.

## The gap list — what must be built for the real flow

1. **Round announcement**: publish `A`, the window, and the round
   deadline (a new topic message or an API route; the demo draws from
   height instead).
2. **Leg registration + assembly API**: parties submit signed legs
   (or register inputs/outputs for a PSBT round); the pool assembles
   and returns the fully-signed tx for anyone to broadcast. The
   `/v1/submit` door already accepts a finished join; leg-level
   collection is the new surface.
3. **Wallet-side SINGLE signing with pre-sign review**: the party's
   software must set SIGHASH_SINGLE per input and show the full
   proposal before signing. This is the real-world form of cost #1 —
   the discipline COINJOIN.md documents, implemented in the wallet,
   not assumed.
4. **Acceptance policy**: reject legs over the cap, reject unexpected
   extra outputs (the documented append-tolerance filter), enforce
   the published window.
5. **The memo content spec** (designer-pending) and per-deployment
   pool memo key management.
6. **Real fee policy**: the estimator is wired; the round parameters
   must carry a competitive target (the excess IS the fee, so the
   window must track the fee market or joins stall).
