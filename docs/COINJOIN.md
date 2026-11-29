# The gnostr-pool CoinJoin construction

The pool's CoinJoin is **SIGHASH_SINGLE end to end**: every party
signs exactly one leg — its own input paired with its own equal
output at the same index — and the pool's only role is assembly and
mining. There is no coordinator key, no coordinator output, and no
change output. This document is the design contract; the enforcement
is machine-checked (see *Verification* below).

Authoritative sources:

- `src/chain.rs` — `build_join` (the economy's builder)
- `src/coinjoin_spec.rs` — the Lean spec + real-crypto parity tests
- `spec/lean/GnostrCoinjoin.lean` — the checked theorems
- `docs/COINJOIN_API.md` — the REST/pubsub submission surface
- `docs/TEST_MATRIX.md` — scenarios S1–S3, adversarial rows A6–A8

## The contract

1. Each party contributes ONE utxo of at least the round amount `A`.
2. The transaction pays `A` to each party **at the output index equal
   to that party's input index**. The last output is a zero-value
   OP_RETURN carrying the tip hash (the pool's anchor memo).
3. Each party signs ONLY its own input, with SIGHASH_SINGLE: the
   signature commits to the shared input set and to the output at
   the signer's own index — nothing else.
4. The excess `Σinputs − N×A` is the transaction fee, collected by
   the block producer through the coinbase. No output exists for it.
5. The pool assembles the signed legs in index order and mines the
   transaction in its own block. Assembly is keyless: it grants the
   assembler nothing.

## Transaction shape

```
                one join, N parties, round amount A
 ┌────────────────────────────┐   ┌───────────────────────────────┐
 │ inputs                     │   │ outputs                       │
 │  0: utxo of P1  (v1 ≥ A)   │──▶│  0: A → P1      ◀── sig of P1 │
 │  1: utxo of P2  (v2 ≥ A)   │──▶│  1: A → P2      ◀── sig of P2 │
 │  2: utxo of P3  (v3 ≥ A)   │──▶│  2: A → P3      ◀── sig of P3 │
 │      …                     │   │      …                        │
 │  n-1: utxo of Pn (vn ≥ A)  │──▶│  n-1: A → Pn    ◀── sig of Pn │
 └────────────────────────────┘   │  n:   OP_RETURN(tip hash), 0  │
                                  └───────────────────────────────┘
 signature i (SIGHASH_SINGLE) binds: ALL inputs + output i ONLY
 fee = (v1 + … + vn) − N×A → the block producer (no coordinator
 output, no change — value has nowhere else to go)
```

## Transaction flow

```
 deterministic draw at height h      pool (builder)          chain node
        │                                 │                      │
 P1..Pn │ each party lists its own utxos  │                      │
        │ ──────── utxo_i ≥ A ───────────▶│                      │
        │                                 │ createrawtransaction │
        │                                 │ (keyless — no keys   │
        │                                 │  exist at the pool)  │
        │ ◀──────── unsigned hex ─────────│                      │
        │ party i's wallet signs input i  │                      │
        │ ONLY, SIGHASH_SINGLE; the hex   │                      │
        │ collects one signature per pass │                      │
        │ ──────── fully-signed hex ─────▶│                      │
        │                                 │ sendrawtransaction   │
        │                                 │ via the sidecar ────▶ │ mempool:
        │                                 │                      │ re-validates
        │                                 │                      │ every signature
        │                                 │ the next block the   │
        │                                 │ pool mines carries it│
```

In the demo economy the parties are deterministic wallets (alice…
erin, the `miner-N@…` reward wallets) driven over RPC; the signing
passes run wallet-by-wallet and Core preserves the signatures already
present. An EXTERNAL party follows the identical construction and
submits the finished hex through `POST /v1/submit` (see
`docs/COINJOIN_API.md`) — the pool coordinates nothing it does not
mine.

## What a signature commits to

SIGHASH_SINGLE (BIP143) digest for input `i` covers: every input's
outpoint, sequence, and value (the shared input set) plus THE output
at index `i`. It does NOT cover any other output. Consequences, all
machine-checked:

- Redirect output `i` → signature `i` fails; every other signature
  still verifies. The join is invalid, the thief gains nothing.
- Reorder the outputs after signing → every signature now pairs with
  the wrong output; all fail.
- Add or remove an input → every digest changes; all fail.
- The builder cannot skim: there is no coordinator output to inflate,
  and the fee is whatever the inputs exceed the equal outputs by —
  visible to every signer before they sign.

## Security properties and their proofs

| Property | Statement | Evidence |
|---|---|---|
| consent | every input's owner signed its own leg | `GnostrCoinjoin.consent` |
| theft impossible | redirect / reorder / input-swap fails the affected party's signature | `GnostrCoinjoin.theft_impossible`; `coinjoin_spec::redirecting_an_output_invalidates_the_join` |
| per-leg isolation | tampering leg *j* leaves every sig *i≠j* valid | `coinjoin_spec::tampering_with_one_leg_leaves_the_other_signatures_valid` |
| no authority key | a third key cannot stand in for an owner | `coinjoin_spec::no_third_key_can_stand_in` |
| owners suffice | owner signatures + index alignment + balanced sums are ALL validity needs; anyone may assemble | `GnostrCoinjoin.owners_suffice` |
| liveness | any two funded owners can join with no coordinator | `GnostrCoinjoin.two_party_join` |
| value conservation | Σin = Σout + fee | `Valid`'s balance clause; `coinjoin_spec::model_balanced` |

## What the pool CAN and CANNOT do

The pool CAN refuse to assemble or mine a join — censorship, not
theft. It is not a privileged refusal: assembly is permissionless
(`owners_suffice`), and any fully-signed join lands through
`POST /v1/submit` regardless of who built it.

The pool CANNOT redirect any party's output, change any amount, add
or remove inputs or outputs, forge consent, or skim a coordinator
fee — no such output exists in the construction.

Privacy is NOT claimed: equal amounts plus the OP_RETURN anchor make
a pool join recognizable on purpose — the demo's point is a public,
verifiable economy, not mix privacy.

## The fee, honestly

The excess goes to the block producer. In the demo economy that is
the pool itself, so the fee recirculates to the parties through the
verified-hashrate coinbase split — a closed loop. On a public
network, parties would select utxos close to `A` so the excess is a
normal miner fee; the construction is unchanged.

## Verification

The theorems (no `sorry`, all 11 spec modules):

```
scripts/verify-spec.sh
```

The real-crypto parity tests (deterministic keys, SighashCache,
ECDSA — including per-leg isolation):

```
cargo test --lib coinjoin_spec
```

First appearance of the construction in the tree:

```
git log -S "SINGLE" --oneline -- src/chain.rs
```

A mined join's signatures, live — every witness signature ends in
`03` (SIGHASH_SINGLE), equal outputs in input order, OP_RETURN last:

```
bitcoin-cli -rpcport=18443 -rpcuser=pleb -rpcpassword=pleb getrawtransaction <txid> true
```
