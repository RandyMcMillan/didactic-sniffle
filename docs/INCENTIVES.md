# Why this works: the incentive analysis

The cryptography makes cheating *fail*; the incentives must make
honesty *pay*. This document is the second half of
[docs/DEMO_VS_REAL.md](docs/DEMO_VS_REAL.md): not what the real flow
looks like, but why each actor's best move is the honest one. The
test applied throughout: for every actor, what does cheating buy,
what does it cost, and who can verify?

## The miners (the pool's parties)

**What they want:** to be paid exactly their proven share of the
work, promptly, without trusting the pool's accounting.

**Why the design pays it:**

- **Every share's PoW is recomputed** by the pool's sidecars — a
  miner's work is a fact the mesh verifies, not a number the pool
  reports. The split follows the 2f+1 attestation quorum; the
  coinbase pays the split addresses directly. The pool operator never
  holds the funds, so there is nothing to shave, delay, or
  confiscate.
- **The payout leg is self-signed.** In the coinjoin construction
  each miner's payout is a leg THEY sign (SIGHASH_SINGLE) — the pool
  cannot redirect it (`theft_impossible`, machine-checked). A
  traditional pool's balance is a database entry the operator can
  freeze; here the payout pays the miner's own address under the
  miner's own signature.
- **Each miner gets a private proof.** The sealed entity records open
  only for their owner: the complete payout accounting, verifiable
  against the public window commitments. Trust is replaced by a
  receipt.

**What cheating buys a miner:** nothing durable. Inflate a share →
recomputed, rejected. Withhold a found block → the pool's template
pays the SPLIT, not the finder, so a withheld block pays the withholder
nothing extra and costs them their split share of it — block
withholding is self-punishing, and the blocks topic makes a missing
block visible. Sign a payout leg and double-spend the input → the tx
never confirms; their own signature locked their own coin.

## The miner's top-up flow

The miner's version of the funding problem is the mirror image of the
users': their income arrives as **coinbase outputs** — identifiable
(coinbase position, pool-linked) and huge (their split percentage of
the subsidy, orders of magnitude over the join window's cap). Every
coinbase is born over-cap, so a miner has no join-sized utxo until it
makes one. The top-up is how that happens — and who pays for it is
where the incentives live.

**Demo (the faucet):** when a drawn miner has nothing in the window,
miner-hd sends it `A + 25_000` sats — an internal transfer between
the pool's own wallets, because the pool IS the miners and the batch is
the product being demonstrated. The loop closes on itself: coinbase →
miner-hd → top-up → the miner's join leg → the leg fee back to the
block producer (miner-hd's chain). In the demo, batching is nearly
free for the miner — by design, because it is the showroom.

**Real world (two costs, one purchase):** the faucet is gone, and the
miner pays two real costs to unlink its income:

1. **The split cost.** The payout arrives as an *unequal* split leg
   (the hashrate percentage — an odd amount); a join needs an
   *equal-A* input. Converting between the shapes is a normal
   transaction the miner makes for itself against the published
   window — the self-service top-up. Cost: one ordinary tx fee.
2. **The leg fee.** The capped join excess, collected by the block
   producer — on mainnet, *whoever that is*: the pool wins only its
   hashrate share of blocks, and even when it wins, the fee dissolves
   into the coinbase split for every miner rather than returning to
   the leg that paid it. Contrast the demo, where the pool mines every
   block and the excess loops back to miner-hd's own wallets — batching
   looks free because, internally, it is. On mainnet the cost is real,
   final, and external: bounded and visible before signing, but never
   recirculated.

What the miner buys with those costs is **income unlinkability**. Mining
payouts are the most watched stream on-chain — labeled, tracked, and
clustered by every chain-analysis firm; an unmixed payout history
links a miner's entire income to their identity. One join converts an
identifiable coinbase-descended utxo into an equal-output `A`,
indistinguishable from every other party's. A bounded, known fee to
break the link between the coinbase and the spendable coins.

**Why the pool keeps it cheap:** the batch's value is the crowd. Every
miner who joins deepens the anonymity set for every other party, so
the pool is incentivized to publish windows and amounts that make the
miner's conversion cheap — a sane amount ladder and a fee-tracking
margin. A pool whose miners can't afford to join has no anonymity set to sell.
And the pool cannot tax the flow: no coordinator output exists, the
leg fee is capped in public, and the split that funds the miners is
recomputed and quorum-attested — the miner verifies the income it is
about to unlink before spending a satoshi on the unlinking.

## The pool (the mesh of operators)

**"The pool" is not a company or a datacenter.** It is the mesh
itself: independent pool nodes run by independent operators scattered
across the world, gossiping over GossipSub with no central server —
the demo's `--pools N` simulates them on one machine; the real flow
is N operators on N machines. This dispersion is why the BFT layer
exists at all: a 2f+1 quorum and a BFT clock are Byzantine-fault-
tolerance primitives, and you only need those among mutually
distrusting strangers. It is also why no single entity can censor,
skim, or see everything: assembly is permissionless (any node can
build a join), mining is independent (any node plus its miners can
find the block), and the linkage knowledge is as dispersed as the
assembly — the node that assembled a join sees its legs; no one sees
them all.

**What it wants:** fee revenue and longevity — miners who stay
because the accounting is provably fair.

**Why honesty is its best move:**

- **It cannot steal.** No coordinator output exists; every leg is
  pinned by its owner's signature; the cap bounds the fee
  (`fee_within_cap`). The construction removed the profitable
  crimes, not just the incentive to commit them.
- **It cannot fake hashrate.** Self-reported numbers are discarded;
  the split requires current-run attestations from a 2f+1 quorum of
  pools that each recompute the shares themselves.
- **Its revenue is aligned.** The coinbase split (its own mining) plus
  the capped excess on joins it wins. It cannot inflate the fee (the
  cap is public, in the round parameters) and there is no coordinator
  fee to skim — none exists.
- **Censorship is its only remaining power, and it is visible and
  escapable.** The pool can refuse to assemble or mine a join — but
  assembly is permissionless (`owners_suffice`), anyone can build the
  identical transaction, `/v1/submit` is open, and a pool that never
  includes joins loses parties to pools that do. Refusal is a public
  act with a public cost.

## The parties (external joiners, when the batch opens)

**What they want:** the equal-output unlinkability at a bounded, known cost —
without being robbed by the assembler.

**Why the design pays it:**

- The cost is the leg excess, **capped and visible before signing** —
  never a surprise, never a percentage the assembler invented.
- The worst the assembler can do is refuse — the party's utxo never
  moves without their signature, so a failed round costs them nothing
  but time.
- The batch itself is the standard equal-output shape every observer
  already cannot unlink.

**The honest caveat — cost #1 is theirs to carry.** A party that
signs without inspecting can be shown a bad leg and consent to it;
the construction cannot protect the blind. The defense is wallet
discipline (gap-list item 3: pre-sign review showing amount, index,
input set, fee). The cap bounds the pool's own picker, not a party's
own signature — that is the one risk that lives with the user, and
the docs say so at the signing site.

## The block producers (the pool among miners)

**Why joins get mined:** the capped excess is a real, competitive fee
— the estimator-driven margin exists precisely so a join is worth a
miner's while. On mainnet the pool cannot count on mining its own
joins; the fee must stand on its own in the market. That dependency
is explicit in the round parameters (gap-list item 6): if the excess
falls below the competitive fee, rounds stall until the window tracks
the market. The design chooses stalling over underpaying — a stalled
round costs time; an underpriced join costs the parties' trust.

## The mesh itself (the BFT layer)

**Why the quorum stays honest:** the split pays only what the
attestations prove, and every pool recomputes the shares
independently — a lying pool's numbers diverge from every honest
pool's, and the divergence is the detection (the commitment
mismatch). Colluding to inflate requires f+1 pools recomputing
falsely AND every honest pool being absent; the tolerated bound is
f = (pools − 1) / 3, stated, not hidden. Honest attestation is the
only path to getting paid, because the split IS the attestation
output.

## The cold start

Why does anyone join a new pool? The pool's own miners are the first
parties — the payout legs ARE joins from block one, so the batch has
participants before any external user arrives, and the mining side
needs no bootstrap subsidy: the coinbase is the incentive. Privacy
deepens with participation, but correctness never depends on it.

## The residual risks, stated

1. **Blind signing** (cost #1) — lives with the party's wallet; the
   docs and the gap list carry it, the construction cannot.
2. **Fee-market dependency** — joins compete on a real fee; the round
   parameters must track it or rounds stall by design.
3. **Coordinator-grade privacy** — the pool sees the legs it
   assembles; parties who need assembler-blindness wait for the
   WabiSabi/CoinShuffle layer. Never claimed otherwise.
4. **Honest-majority mesh** — the 2f+1 quorum tolerates f Byzantine
   pools, not a majority; the assumption is stated in the trust model
   and the divergence-detection is the tripwire, not a prevention.

**The one-line answer to "why will this work":** every point where
value moves is either self-signed by its owner, recomputed by the
mesh, or capped in public — so the honest path is the only
profitable one, and the remaining powers (censorship, blindness) are
visible, bounded, and escapable.
