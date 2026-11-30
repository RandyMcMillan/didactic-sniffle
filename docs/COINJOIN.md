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
- `docs/DEMO_VS_REAL.md` — the demo flow vs the real-world flow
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

![One join, N parties — SIGHASH_SINGLE index alignment](assets/coinjoin-single.svg)

```
                one join, N parties, round amount A
 ┌────────────────────────────┐   ┌───────────────────────────────┐
 │ inputs                     │   │ outputs                       │
 │  0: utxo of P1  (v1 ≥ A)   │──▶│  0: A → P1      ◀── sig of P1 │
 │  1: utxo of P2  (v2 ≥ A)   │──▶│  1: A → P2      ◀── sig of P2 │
 │  2: utxo of P3  (v3 ≥ A)   │──▶│  2: A → P3      ◀── sig of P3 │
 │      …                     │   │      …                        │
 │  n-1: utxo of Pn (vn ≥ A)  │──▶│  n-1: A → Pn    ◀── sig of Pn │
 └────────────────────────────┘   │  n:   OP_RETURN(memos), 0     │
                                  └───────────────────────────────┘
 signature i (SIGHASH_SINGLE) binds: ALL inputs + output i ONLY
 fee = (v1 + … + vn) − N×A → the block producer (no coordinator
 output, no change — value has nowhere else to go)
```

## Transaction flow

![The join flow — draw, build keyless, sign per leg, mine](assets/coinjoin-flow.svg)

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
| anchor independence | appending the zero-value memo anchor preserves validity — memo bytes touch no signature and no sum | `GnostrCoinjoin.zero_tail_irrelevant`; `coinjoin_spec::appending_the_zero_value_anchor_preserves_every_signature` |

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
verifiable economy, not a privacy service.

## The fee, honestly

The excess goes to the block producer. In the demo economy that is
the pool itself, so the fee recirculates to the parties through the
verified-hashrate coinbase split — a closed loop. On a public
network, parties would select utxos close to `A` so the excess is a
normal miner fee; the construction is unchanged.

Because there is no change output, a leg whose input sits FAR above
the round amount burns the difference — in the real world that is a
catastrophic-fee mistake, not a join. The pool therefore refuses
far-above legs: a party joins only with a utxo within
`LEG_EXCESS_CAP_SATS` of the amount (chain.rs), and the economy's
top-up right-sizes parties that lack one. `GnostrCoinjoin.
fee_within_cap` proves the guarantee: per-leg cap ⇒ total fee
≤ n × cap.

**The pool does not harvest excess — by policy and by construction.**
The assembler picks the legs, so a pool that profited from excess
would be engineering the mistake, not capitalizing on it; and on a
public network the excess goes to whoever mines the block, so
"keeping" it mostly subsidizes competitors. The legitimate fee is
explicit, small, and bounded: payment for the block space the join
consumes — in the demo it recirculates through the verified split.
The industry norm is the same: mistake-fees get returned (F2Pool
returned Paxos's 20.5 BTC, 2023), coordinator fees are disclosed
(Wasabi, JoinMarket), and pools that skimmed (Deepbit's era) are
remembered for it.

## The memo anchor

![The memo anchor — one OP_RETURN, outside every signature](assets/memo-anchor.svg)

The OP_RETURN's payload is the memo section (`src/jobs/memo.rs`):
the tip hash, an optional plaintext slot (the scenario-1 miner memo
rides there, unchanged), and one SEALED memo per party, openable
only by that party:

```
[tip hash 32][flags 1]
  flags & 1 PLAINTEXT: [len 1][plaintext bytes]     (the miner memo)
  flags & 2 SEALED:    [count 1] then per entry:
      [key-id 20][ephemeral 33][iv 12][len 2 BE][ciphertext+tag]
```

- **key-id** is hash160 of the party's pubkey (resolved from its own
  join address via getaddressinfo), so a party spots its entries
  without trial decryption.
- **Sealing** is ECDH(ephemeral, party pubkey) → HKDF → AES-256-GCM
  (`jobs::sealed::seal_deterministic`). The entry opens with the
  party's secret key alone (`open_memo`); the pool memo key never
  decrypts. The tip hash rides the key salt and the AAD, so a memo
  lifted into another join fails authentication.
- **Determinism**: the ephemeral secret and IV are HKDF-derived over
  the pool memo key, the tip, the recipient, and the plaintext hash —
  identical inputs reproduce identical ciphertext, so every
  orchestrator rebuilds the same transaction and the mesh replays ONE
  economy. A distinct plaintext yields a distinct nonce (no GCM
  nonce reuse). The pool memo key is a parameter; the demo default
  is documented non-secret (same status as `pleb`/`pleb`), which
  makes low-entropy memos dictionary-attackable — demo networks only.
- **Safety by construction**: the section is the zero-value output at
  index n, past every leg — outside every SIGHASH_SINGLE signature
  and outside the balance. `GnostrCoinjoin.zero_tail_irrelevant`
  proves appending it preserves validity; a nonzero append breaks
  the balance (`coinjoin_spec` parity test).
- **Spare nonce space**: the same theorem makes the anchor grindable
  — mutating its bytes changes the txid and therefore the merkle
  root, WITHOUT invalidating a single leg signature. If the coinbase
  is ever frozen end-to-end by the split commitment, the anchor is
  the block's fallback search space (a SIGHASH_ALL join could never
  serve: every signature covers its anchor). Not currently needed —
  the coinbase scriptSig extranonce is ample — but proven available.
- **Policy**: the section exceeds Core's 83-byte default datacarrier,
  so the Core-shaped nodes launch with `-datacarriersize=4096`;
  admissible because the pool mines its own blocks.
- **Content** is the deterministic placeholder
  `{v, party, height, amount_sats, note}` pending the designer's
  memo spec.

## Against the known public types

The construction is not new — it is the classic **SIGHASH_SINGLE
CoinJoin**, one of the two signing disciplines the public literature
describes (the other being SIGHASH_ALL). The
[sighash types reference](https://www.spark.money/tools/bitcoin-sighash-types-reference)
describes the type verbatim: "each participant signs their own
input-output pair." What this repo adds is the pool integration
(assembly, mining, the anchor) and the machine-checked contract.

| Type | Signer commits to | Assembler | Theft-safe by | Coordinator take |
|---|---|---|---|---|
| **gnostr-pool (this)** | own leg (SINGLE) | the pool — which also mines | per-leg signatures; no coordinator output exists | none — excess to the block producer |
| Classic coordinated ([Bitcoin wiki](https://en.bitcoin.it/wiki/CoinJoin)) | whole tx (ALL) | any coordinator | every signer verifies the full tx | none / explicit |
| JoinMarket | whole tx (ALL) | the taker | same full-tx discipline | maker fees in the outputs |
| Wasabi / WabiSabi | whole tx (ALL) | coordinator + blind credentials | full-tx signatures; credentials hide linkage from the coordinator | output-based coordinator fee |
| Whirlpool | whole tx (ALL) | coordinator, fixed-size rounds | full-tx signatures | coordinator fee |
| CoinShuffle / CoinShuffle++ | whole tx (ALL) | NO coordinator — output lists shuffled under encryption | full-tx signatures | none |
| JoinStr / ALL\|ANYONECANPAY PSBT-combine ([bitcoin-dev, 2023](https://gnusha.org/pi/bitcoindev/EWAXAmgFlZ8XQJOYO8VTH7Zj0tTAftwy-ylaGvf3Giealz1FFb97CbcxjP0q-Zu85XoAzOG0ivdYIKa_kG77ooHqBvCP7YOZOkb6yHmX75s=@protonmail.com/), [JoinStr](https://www.nobsbitcoin.com/joinstr-decentralized-coinjoin-implementation-using-nostr/)) | whole tx, inputs addable | permissionless combine | full-tx signatures | none |
| PayJoin / P2EP (BIP78) | whole tx (ALL) | the receiver | n/a — 2-party payment, not a mix | n/a |

What SINGLE buys over the ALL types:

- **Per-leg fault isolation.** Tamper with one leg and only that
  party's signature fails; every other signature stays valid, so a
  broken round is repaired by re-signing ONE leg. With ALL, every
  signature covers the whole transaction — any change, even a
  repair, forces everyone to re-sign.
- **No consent over other parties' outputs.** A party signs without
  depending on what anyone else's output is; the input set and its
  own leg are the whole commitment.

What SINGLE costs — the honest list:

- **The fee is not individually pinned.** Signer i's signature covers
  its leg and the input set; the fee is determined by everyone else's
  outputs. The SET of all signatures plus the balance clause pins it
  (`theft_impossible`), but each signer must still inspect the full
  proposed transaction — amount, fee, own index — BEFORE signing. The
  demo economy gets this by deterministic rebuild: every orchestrator
  constructs the identical tx, and any tamper shows as a commitment
  mismatch.
- **Appended zero-value outputs are tolerated.** Outputs beyond the
  input count sit outside every signature — that is exactly where the
  OP_RETURN anchor lives. They carry no value and cannot redirect
  funds (moving value breaks the balance clause), but a strict policy
  filter should reject joins carrying unexpected extra outputs.
- **Linkage privacy is coordinator-grade, not CoinShuffle-grade.**
  The pool sees every leg it assembles. The on-chain unlinkability (equal
  outputs) matches every equal-output type; hiding the mapping from
  the ASSEMBLER would take a CoinShuffle or WabiSabi credential layer
  this construction does not claim.

Known SIGHASH_SINGLE attacks, checked one by one:

| Attack | Status here |
|---|---|
| Legacy hash-1 bug — input index ≥ outputs returns digest 1, anyone-can-spend ([Peter Todd, 2014](https://gnusha.org/pi/bitcoindev/545C0617.7020300@riseup.net/T/), [joncave](https://joncave.co.uk/2014/08/bitcoin-sighash-single/), exploited against [Copay](https://www.coinspect.com/blog/capture-coins-challenge-1-sighashsingle/)) | impossible twice over: P2WPKH/BIP143 only (the bug lives in legacy script sighash), and `Valid` requires `ins ≤ outs` |
| Wallet signing an out-of-bounds SINGLE input ([bitcoin#1688](https://github.com/bitcoin/bitcoin/issues/1688)) | excluded by the same `ins ≤ outs` clause; Core's wallet refuses since #1688 |
| Input-set mutation (add / remove / swap inputs) | every digest covers ALL inputs in order — all signatures fail |
| Output reorder | the zip pairing breaks — every signature fails (A1) |
| Redirect one output | that leg's signature fails; the rest hold (A8, parity-tested) |
| Fee manipulation after signing | requires changing an output — that leg's signature fails |
| RBF / sequence flip after signing | sequences are inside every digest |
| Cross-chain replay | ECDSA sighash carries no chain id (true of every Bitcoin transaction); replay is prevented by outpoint uniqueness — a utxo exists on one chain only |
| Signature withholding / DoS | same as every coordinated type (A7); the deterministic economy re-draws next block — Wasabi answers with bans, JoinMarket with fidelity bonds |

Further sources: [WabiSabi protocol](https://github.com/WalletWasabi/WabiSabi/blob/master/protocol.md)
("users don't need to trust other users or the coordinator against
theft" — the same theft-freedom claim, made there for SIGHASH_ALL),
[CoinJoin wiki](https://en.bitcoin.it/wiki/CoinJoin).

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
