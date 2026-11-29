# Network support: the full matrix and the plan

rbitcoin v0.9.2+ validates six networks (`--network
mainnet|testnet|testnet4|testnet5|signet|regtest`). The pool stack
today boots three of them (`ChainNet::{Regtest, Testnet5, Signet}`).
This is the plan for the rest — and the direction has changed
(designer note, 2026-11-29): **the stack is working toward MAINNET
MINING.** Mainnet is the destination, not a forbidden case. What
stands from the old rule is the safety, not the prohibition:

- The dev/demo box never points at mainnet by accident: no mainnet
  default anywhere, and a mainnet boot requires explicit operator
  opt-in (a `--chain mainnet` plus an operator-supplied payout
  address — never a committed key: the test-vector key is PUBLIC, so
  real coins to it are spendable by anyone).
- Helpers are written chain-generic so mainnet is configuration, not
  a rewrite. The address layer is already machine-checked for it:
  the GnostrAddress spec models `Chain.mainnet` (`bc` hrp) with
  separation theorems (`mainnet_separate`, `mainnet_regtest_separate`)
  — a mainnet coinbase address can never collide with any
  test-network address — and `ChainNet::validated_payout_addr` is the
  override seam that will hold an operator's bc1… address to the same
  network-match rule. The bridge, header walk, batch RPC, `--connect`
  fast sync, `--no-seeds` isolation, and the sync heartbeat are all
  chain-generic today.

## Target matrix

| Network | rbitcoin | Core sidecar/Qt | hrp | Mesh scope | Sync model |
|---|---|---|---|---|---|
| regtest | ✓ today | ✓ | `bcrt` | `regtest` | local, premine + tx demos |
| testnet5 (BIP95) | ✓ today | testnet5 build | `tb` | `testnet5` | isolated `-connect=` (today's design, unchanged) |
| signet (Global) | ✓ today | ✓ | `tb` | `signet` | public seeds + bridge + header walk |
| signet (Custom) | ✓ today | ✓ | `tb` | `signet-<fp8>` | isolated, pool-minted |
| **testnet3** | planned | stock Core v32 | `tb` | `testnet` | like Global signet |
| **testnet4** | planned | stock Core v32 | `tb` | `testnet4` | like Global signet |
| **mainnet** | the destination | stock Core v32 | `bc` | `mainnet` | like Global signet; operator-supplied payout (opt-in only, never a default) |

## What a new public network needs (the Global-signet shape, reused)

Everything the Global signet built is chain-generic already or one
generalization away:

1. **`ChainNet::{Testnet3, Testnet4}`** — `as_str` = rbitcoin's
   `testnet`/`testnet4`; Core's `-chain` takes the same names.
   `p2p_port()`: Core defaults 18333 / 48333 (rbitcoin listens on the
   network default, like signet's 38333). `parse` accepts the usual
   aliases (`testnet`, `testnet3`, `testnet4`).
2. **Payout address**: both testnets share the `tb` hrp — the SAME
   committed test-vector address as testnet5/signet
   (`TESTNET_PAYOUT_ADDR = TESTNET5_PAYOUT_ADDR`). The account xprv
   spends it; never real funds. The GnostrAddress spec (below) pins
   this.
3. **Mode/generalization**: today's Global-only gates
   (`is_global_signet`) become `is_public()` = Global signet ∨
   testnet3 ∨ testnet4: sidecar/Qt peer publicly (`-addnode=` the
   chain node, no `-connect=`, no `-signetchallenge`), the RPC block
   bridge runs `BridgeWay::ToChainNode`, the header walk runs, the
   tx demos and the minter stay off, boot prints the watch-only
   payout address + a public faucet URL.
4. **Mesh scoping**: the chain name scopes the topics
   (`gnostr-pool/*/testnet4`) via the existing `MeshTopics::derive` —
   no fingerprint suffix (no custom challenges on these networks).
5. **Core binaries**: stock Core v32 supports both — the pinned
   `make core` build serves; no special build (unlike testnet5).
6. **Datadirs**: `data/testnet{,4}`, `data-wallet/testnet{,4}`,
   `data-qt/testnet{,4}` — Core's per-network namespacing; the
   regtest `--clean` scoping fix (6512d394e) already protects them.

## Lean spec extension (GnostrAddress)

The `Chain` inductive gains `testnet3` and `testnet4`; `hrp` maps
both to `tb`. New theorems, same style as the existing two:

- `testnets_share_address`: for every program, all four test-hrp
  networks (testnet3, testnet4, testnet5, signet) pay the identical
  address string — one key, one address, four networks.
- `regtest_separate` already covers the only `bcrt` network; it
  extends by case to the new constructors (the proof is by hrp
  prefix, unchanged).
- Rust parity: `model_payout_address` per `ChainNet` ==
  `ChainNet::payout_addr()` for the new variants; the bitcoin-crate
  render for `KnownHrp::Testnets` is already the shared anchor.

A second candidate if wanted: a tiny `GnostrNetworks` spec pinning
the port/scope derivation (each network's p2p port is distinct; the
mesh scope is injective over networks — no two networks share a
gossip namespace). Small, honest, and exactly the kind of table that
drifts silently.

## Phases

- **A — plumbing** (one commit): the two `ChainNet` variants, ports,
  parse aliases, `TESTNET_PAYOUT_ADDR`, `is_public()` generalization
  of the bridge/header-walk/peering gates, `--chain` help text, boot
  prints, unit tests (argv shapes per network, scope derivation).
- **B — spec** (one commit): the GnostrAddress extension above;
  optionally `GnostrNetworks`.
- **C — live acceptance** (designer's terminal): `--chain testnet4`
  first (the healthier network): headers advancing, peers > 1, the
  bridge/header-walk lines, zero panics; then `--chain testnet3`.
  Evidence in git notes, as with signet.

## Honest notes

- testnet3's public infrastructure is old and flaky; sync may crawl.
  testnet4 is the recommended public testnet target.
- Both are real public networks: blocks can never be pool-minted
  (PoW, not a signet challenge — but the same "shares are accounting,
  submissions are attempt-and-log" economics as Global signet apply,
  minus the guaranteed rejection: a lucky CPU block on testnet3/4
  WOULD be valid. At pool hashrates that is a lottery, not a plan.)
- One cluster at a time still holds (fixed localhost RPC ports).
