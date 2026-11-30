# Signet modes: global and custom

`--chain signet` supports two first-class modes, selected by the
challenge — no new flag:

- **Global** — the official `SigNetParams` challenge (the default): the
  demo joins the real public signet. The Core sidecar and the Qt node
  peer with the public signet seeds, the chain syncs and advances on
  the public signers' blocks, and the pool runs the full economy —
  shares, quorum, split, audit — against real templates at real network
  rhythm. The pool cannot sign official-challenge blocks, so it never
  produces them; when a share meets the network target the block is
  submitted anyway and the expected rejection is logged at **debug**
  (designer decision: attempt-and-log, debug level — the event is
  expected and recurring, diagnostic rather than operational).
- **Custom** — any other challenge (`--signetchallenge 51` = OP_TRUE is
  the mintable preset): the private signet as it exists today.
  Isolated by design (`-connect=` peering only — the public chain would
  out-work the private chain and strand wallets on wrong blocks), and
  the pool's `--signet-block-time` minter produces the blocks itself,
  so the full payout economy realizes on-chain.

## Mode derivation

One derivation point: the challenge fingerprint
(`chain::signet_challenge_fingerprint`) equal to the official
challenge's fingerprint ⇒ Global, anything else ⇒ Custom. Everything
below keys off the mode, never off the chain name alone.

## Peering (per mode)

`chain::core_node_argv` (shared by the wallet sidecar and the Qt node)
becomes mode-aware:

- Custom: `-connect=127.0.0.1:<rbitcoin-p2p>` — restricted peering,
  exactly today's behavior and rationale.
- Global: no `-connect=`; Core's built-in signet DNS seeds peer
  publicly; `-addnode=127.0.0.1:<rbitcoin-p2p>` keeps the local link.
- Chain node ← sidecar, the fast path (added 2026-11-29): rbitcoin
  only syncs from OUTBOUND peers, and the sidecar's `-addnode` dials
  IN — so rbitcoin's IBD crawled public seeds at ~970 blocks/hour
  while a fully-synced Core sat peered beside it. The Global
  rbitcoin argv now carries `--connect=127.0.0.1:<sidecar-p2p>`:
  measured on a scratch pair, 500 blocks in ~5s (~100 blk/s,
  validation-bound) — the full signet lands in under an hour. The
  RPC bridge and header walk below predate this and stay as the
  fallback/observability path until the retirement call is made on
  live evidence; on Custom nothing changes (rbitcoin is the source
  there, so no reverse connect).
  rbitcoin-node syncs from the sidecar over the RPC block bridge
  running in its Global direction (`BridgeWay::ToChainNode`:
  `start_signet_block_bridge` polls the sidecar for new tips and
  `submitblock`s each block to rbitcoin, which speaks Core's result
  shape). rbitcoin has no seed support and does not sync from the
  inbound sidecar peer — observed live: it answers the sidecar's
  getheaders but never requests — so the bridge is its only sync
  path, and no rbitcoin seed support is required. The Custom direction
  (`BridgeWay::ToSidecar`, the pre-split behavior) is unchanged.
- Header walk (Global): before the body walk each pass, the bridge
  carries HEADERS sidecar→chain-node over batched JSON-RPC (Core
  answers `getblockhash`/`getblockheader` in bulk; rbitcoin's
  `submitheader` takes batches — 2000 headers per round trip per
  stage). Measured rate: ~2k headers per 15-25s — the submit stage
  dominates (rbitcoin's per-header MTP check) — so a cold 300k+
  header gap lands in ~an hour, ~40x the native p2p header pace,
  while warm gaps land in seconds; progress prints per chunk and the
  status line's "B of H headers" climbs meanwhile. (The first live
  run was stopped at 4 minutes with the walk healthy at ~28k headers
  — read as "not correct" because the docs promised minutes. They
  now say an hour.) Sequential from the chain node's header tip
  (submitheader requires the parent), idempotent, restart-safe.
- Mining during IBD: rbitcoin stamps SV2 templates on the CONNECTED
  tip today — `prepare_stamp` takes `prev` from
  `mempool().template_prev()` (rbitcoin-sv2/src/template.rs), which
  moves only on block connect (rbitcoin-net/src/chain.rs,
  `note_template_prev` in the strip path). Headers alone therefore do
  NOT move the template; until the rbitcoin update stamps on the
  header tip, miners follow the body walk. Once it does, the header
  walk above delivers empty-block templates at the real tip within
  minutes of boot (an empty template needs only prev hash + nBits +
  MTP time — no UTXO set), and tip-following becomes seconds-fast
  forever. The body walk still validates underneath, and on Global
  every submitted block is rejected regardless (no signer keys) —
  shares are accounting, per the economics section.

Gotcha (found in the first live Global run): the Global sidecar must
NOT be passed `-signetchallenge`, not even with the default value
spelled out. Core's `SigNetParams` only populates `vSeeds`/`vFixedSeeds`
in the no-override branch (`if (!options.challenge)` in
`src/kernel/chainparams.cpp`), so an explicit
`-signetchallenge=<default>` boots a peerless node: the DNS-seed thread
runs with an empty seed list ("0 addresses found from DNS seeds") and
"Added 0 fixed seeds from reachable networks". Omitting the flag IS
the global signet. `core_node_argv` therefore emits the flag only for
custom signets, and the test asserts the omission.

## Mesh namespace

Global keeps `gnostr-pool/*/signet`. Custom scopes by the challenge
fingerprint: `gnostr-pool/*/signet-<fp8>` — a global and a custom demo
on one LAN can never cross-talk. (Designer decision: the suffix goes on
Custom; Global keeps the clean name.) The scoped string flows through
the existing chain-scoping machinery (`MeshTopics::derive`,
`ipfs_node::agent_suffix`); the *chain* the nodes run stays `signet` —
only the mesh scope changes.

## Global-mode economics, stated honestly

- No premine and no tx-spam: the tx-demo gate is mode-aware (the
  `tx_demo_chains` comment already promises "the official signet is
  never spammed"; the code checks the mode, not the chain name).
- No minter: `--signet-block-time` is ignored on Global with a boot
  note — the pool holds no official-signet signer keys, so driving
  rbitcoin's RPC miner would only produce blocks that cannot
  validate. Block production stays with the public signers; the chain
  arrives over the reverse bridge.
- Reward accounts are watch-only until faucet-funded; the boot prints
  the payout address and the public signet faucet URL
  (designer decision: print both).
- Share accounting, the quorum, the split file, and the audit trail all
  run unchanged — shares are pool-internal work at the pool's own
  target, far below network difficulty.

## Custom-mode economics

Unchanged from today: OP_TRUE preset, pool-minter blocks on
`--signet-block-time`, full payout loop on-chain.

## Testing

- Unit: mode derivation; per-mode `core_node_argv` shapes (the
  existing `-connect=` test extends to assert both modes); the
  fingerprint-scoped topic derivation; the mode-aware tx-demo gate.
- Regression: the custom-signet live run must behave bit-identically
  to today.
- Acceptance (Global): a live run against the real public signet —
  headers syncing from public peers, the tip advancing, templates
  rotating, a submitted block's rejection visible at `--logging debug`,
  zero panics. Evidence goes in the commit's git note.

## History

Planned 2026-11-28 after the public-signet debug session (the
wallet-ownership chain-hardcoding fix and the `--chain` help-text fix)
surfaced that the demo's "signet" was an isolated instance of the
official params — neither joined the public network nor (on the
official challenge) could produce blocks. Designer decisions recorded
above: fingerprint suffix on Custom, attempt-and-log at debug, faucet
address + URL printed at boot.

## rbitcoin v0.9.2 alignment (2026-11-28)

rbitcoin became a submodule at v0.9.2 (the old in-tree fork state
lives in rbitcoin's `stash@{0}`/`stash@{1}` — reference only; nothing
needs re-applying: every flag the orchestrator passes is accepted and
every RPC the stack uses exists). Facts established against the
running node and source:

- Native networking landed: DNS seeds including Core's two signet
  seeds, outbound IBD, peer persistence (`{datadir}/peers`),
  `--seed-node`/`--no-seeds`/`--listen`. Observed live on the
  designer's box: native header sync ~2000 headers/min; native body
  IBD ~970 blocks/h with public-peer connect timeouts. The bridge
  (~2.7 blocks/s from the local sidecar) and the header walk (2000
  headers per batched round trip) remain the fast paths by one to two
  orders of magnitude — both stay.
- Templates still stamp the CONNECTED tip (`prepare_stamp` →
  `mempool().template_prev()`, unchanged in v0.9.2) — the header-tip
  stamping remains the open rbitcoin item that unlocks empty-block
  mining at the real tip during IBD (see "Mining during IBD" above).
- Operational: the RPC cookie file must be mode 0600
  (`--rpc-cookie-perms`); `{datadir}/network` records the network on
  first start — a pre-0.9.2 signet datadir must be started ONCE with
  its original `--signet-challenge` or it keeps whatever it first
  sees (rbitcoin CHANGELOG upgrade note); `rbitcoin-cli` still exists
  (`make rbitcoin` builds it) but is not in the default build set.
- JSON-RPC batching verified live against v0.9.2: id-echoed
  envelopes, per-call error isolation — the header walk's transport.
- The mining status line prints "B of H headers" while the connected
  and header tips differ (19ec58aae — the "mining height isn't
  correct" report: it printed the connected tip alone); the header
  walk logs every failure point at debug (0e5c34f42 — it once sat
  out a whole run silently).
