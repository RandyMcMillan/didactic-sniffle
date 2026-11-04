# Plan: replace external Bitcoin Core (bitcoind / bitcoin-cli / bitcoin-qt) with in-tree rbitcoin

## Goal

The gnostr-pool regtest demo stack (`ffi/rust/src/main.rs` — the
`gnostr-pool` orchestrator binary,
`pleblottery`, `sv2-cpu-miner`, `fill_mempool`, the shell wrappers) currently
depends on three external/vendored Bitcoin Core artifacts:

1. an external `bitcoind` + `bitcoin-cli` on PATH (main chain node),
2. an external `bitcoin-qt` (optional `--gui` payout-watch node),
3. a **vendored** `bitcoind` binary inside
   `pleblottery/template-provider/bitcoin-sv2-tp-0.1.15/bin/` (SRI TP fork)
   that `start_template_provider()` spawns as a second, private chain node.

Replace all three with the in-tree **rbitcoin** node (`ffi/rust/rbitcoin`),
which already ships everything the demo needs: a regtest full node with a
Core-class JSON-RPC subset, `rbitcoin-cli`, `generatetoaddress` (regtest),
and an **in-process SV2 Template Provider** (`--sv2-tp-listen`, Q-64 plans
A–C landed). One rbitcoin process replaces both bitcoinds and removes the
`peer_tp_bitcoind` peering hack: pool, TP, and chain share one node, one
chain, one mempool.

## Current dependency map (what Core provides today)

| Consumer | Core surface used | rbitcoin equivalent |
|----------|-------------------|---------------------|
| `src/main.rs` `ensure_bitcoind` (gnostr-pool binary) | `bitcoind -regtest -daemon` | `rbitcoin-node --network regtest --rpc-listen 127.0.0.1:18443` |
| `btc()` wrapper | `bitcoin-cli` getblockchaininfo, getblockcount, addnode, stop, getmempoolinfo, getrawmempool (verbose) | same method names via `rbitcoin-cli` or direct JSON-RPC |
| maturity bootstrap | `createwallet`, `loadwallet`, `getnewaddress`, `generatetoaddress 101` | `generatetoaddress` to a fixed regtest address (no wallet — see Gap 1) |
| `--tx-spam`, `fill_mempool.rs` | wallet `sendtoaddress` self-sends | **done via the Core wallet sidecar** (supersedes Step 4 — see below) |
| pleblottery `pool_server` | `start_template_provider()` → vendored bitcoin-sv2-tp bitcoind | rbitcoin `--sv2-tp-listen 127.0.0.1:8442` (TDP push, no polling) |
| `peer_tp_bitcoind` | cookie RPC `addnode` to sync the TP's private chain | **deleted** — TP is in-process on the same node |
| `--gui` (start_gui) | bitcoin-qt second node + wallet payout address | second `rbitcoin-node --sh-index` + Esplora REST (Step 5), or drop the flag |
| `pool_server` GBT bridge | polls `getblocktemplate` every 2 s (logging only) | optional; rbitcoin GBT supports `longpollid`, or delete (Step 3) |

## Constraints

- rbitcoin has **no wallet RPC and never will** (permanent gap in
  `ffi/rust/rbitcoin/docs/rpc.md`): no `createwallet` / `getnewaddress` /
  `sendtoaddress`. Anything needing signatures is new in-tree code or a
  fixture.
- rbitcoin TCP RPC auth is **Bearer token** (`{datadir}/rpc.token`) or an
  operator-written Core-format cookie (`--rpc-cookie-file`); there is no
  `rpcuser/rpcpassword` server-side. Clients that send HTTP Basic
  (`pool_server`'s bridge) need a cookie file or a switch to Bearer.
- rbitcoin's `getblocktemplate` requires `rules: ["segwit"]` (pool_server
  already sends exactly that) and refuses during IBD; on regtest a fresh
  node mines its way out via `generatetoaddress`.
- Kubo repo rule: demo daemons use non-default ports (already true:
  P2P 18444, RPC 18443, TDP 8442).
- Changes land in `ffi/rust/` (kubo side). rbitcoin itself needs **no**
  changes; do not modify `ffi/rust/rbitcoin/` except docs if a flag turns
  out to be missing. rbitcoin's own AGENTS.md rules (Red→Green, no mainnet
  datadir) apply if it ever is touched.
- `bitcoin-qt` has no Rust GUI equivalent: the `--gui` role (visual payout
  watch) is replaced by Esplora REST + the existing dashboard, not by a GUI.

## Out of scope

- Running the demo on anything but regtest (rbitcoin mainnet is 0.8.x
  early-production; the demo stays regtest).
- Wallet functionality beyond what Step 4's regtest signer covers.
- Replacing kubo/IPFS parts of the mesh (unchanged).
- SV2 protocol changes in pleblottery (it already speaks TDP as a client).

## Steps

### Step 0 — Spike: verify rbitcoin serves the demo's exact RPC calls

**DONE (2026-11-04).** Findings below; no demo-blocking mismatch found.
Build: `cargo build -p rbitcoin-node -p rbitcoin-cli` in `ffi/rust/rbitcoin`
(binaries land in the shared silo `/Users/git/.cache/cargo/debug/`, not
`./target`). Node under test: `rbitcoin-node --network regtest --datadir
/tmp/rbtc-spike --rpc-listen 127.0.0.1:18443 [--rpc-cookie-file ...]
--sv2-tp-listen 127.0.0.1:8442 --sv2-tp-authority-sec-file ...`.

- `getblockchaininfo` → `chain: "regtest"` ✔ (chain guard in `--clean` works)
- `getblockcount` ✔; survives a restart (height 101 preserved) ✔
- `generatetoaddress 101 <bcrt1…>` ✔ (no wallet needed — Step 2 model works)
- `getblocktemplate` with `rules:["segwit"]` ✔ at height 0 and after 101
  blocks; all fields `pool_server` parses are present:
  `previousblockhash`, `height`, `bits`, `curtime`, `target`,
  `coinbasevalue`, plus `longpollid` and `default_witness_commitment`
- `getmempoolinfo` → `size` / `bytes` / `usage` / `total_fee` /
  `mempoolminfee` all present ✔
- `getrawmempool true` → per-tx `vsize`, `time`, `fees.base` confirmed in
  source (`crates/rbitcoin-rpc/src/methods/mempool.rs`); empty pool returns
  `{}`. Live-shape check with a nonempty pool waits on Step 4's signer
- `addnode 127.0.0.1:18444 onetry` → `null` ✔
- `stop` ✔ ("rbitcoin stopping"; clean exit, no leftover process)
- `rbitcoin-cli --datadir … getblockcount` over the unix socket ✔ — the
  `bitcoin-cli` replacement for `btc()`
- **Auth:** Bearer via `{datadir}/rpc.token` ✔; `--rpc-cookie-file
  rpc.cookie` (`pleb:pleb`, mode 0600) accepts the exact HTTP Basic shape
  `btc()` and `pool_server`'s bridge already send ✔, wrong password → 401 ✔
  (Step 1 can keep every existing client unchanged)
- **SV2 TP:** listens on 8442 and logs the authority pubkey in SRI
  key-utils form (`sv2 TP on 127.0.0.1:8442 (authority pubkey 9cNY…G9c)`),
  ready to be plumbed into pleblottery's `auth_pk` in Step 3 ✔

Plan deltas from the spike: none. Step 1 keeps cookie-Basic auth (verified)
instead of migrating clients to Bearer; Step 4's Red now doubles as the
live verbose-mempool shape check.

### Step 1 — Main chain node: rbitcoin-node + Bearer/cookie auth

**DONE (2026-11-04).** `ensure_chain_node()` spawns
`rbitcoin-node --network regtest --datadir <abs ./data>
--rpc-listen 127.0.0.1:18443 --rpc-cookie-file <datadir>/rpc.cookie
--sv2-tp-listen 127.0.0.1:8442 --sv2-tp-authority-sec-file <datadir>/sv2-authority.key`
when the RPC does not answer; the cookie (`pleb:pleb`, 0600) and the SV2
authority key (32B hex, 0600) are written into the datadir, never argv.
`btc()` was rewritten as a direct curl JSON-RPC client (HTTP Basic against
the cookie, params parsed as JSON bitcoin-cli-style, returns the unwrapped
`result`); `bitcoind-regtest.sh`, `bitcoin-cli-regtest.sh` and
`bitcoin.toml` are deleted. Live boot verified: chain reports regtest, no
`bitcoind`/`bitcoin-cli` processes involved, pool_server's GBT bridge works
unmodified against the cookie auth. Datadir stayed `./data` (rbitcoin keeps
regtest state in the datadir root, no `regtest/` split); `--clean` wipes
the whole datadir and kills the node by canonical-path pgrep.

- **Contract:** `ensure_bitcoind()` becomes `ensure_chain_node()`: if the
  RPC at 127.0.0.1:18443 does not answer, spawn
  `rbitcoin-node --network regtest --datadir ./data-rbitcoin
  --rpc-listen 127.0.0.1:18443 --rpc-cookie-file ./data/rpc.cookie
  --sv2-tp-listen 127.0.0.1:8442 --sv2-tp-authority-sec-file <generated>`
  (authority key generated once with `openssl rand -hex 32`, kept out of
  argv and logs). `btc()` keeps working unchanged by pointing the cookie
  file at it (Core Basic auth), so the mempool feed and `--clean` chain
  guard need no edits. `bitcoind-regtest.sh` / `bitcoin-cli-regtest.sh` /
  `bitcoin.toml` are deleted in the same change (no dual path).
- **Red/verify:** run the orchestrator on a PATH **without**
  `bitcoind`/`bitcoin-cli`: boot succeeds, `ps` shows no Core process.
- **Note:** `QT_RPC_PORT`/`QT_P2P_PORT` consts go with Step 5, not here.

### Step 2 — Wallet-free bootstrap and payout address

**DONE (2026-11-04).** No wallet RPC is issued anywhere in the orchestrator.
Bootstrap mines `generatetoaddress (101 - height)` to
`REGTEST_PAYOUT_ADDR = bcrt1qz754rp9kk9vdewx4wm7pstvm0u2rwlgy6276fh`
(P2WPKH of pleblottery's `FIRST_RECEIVE_PUBKEY` 035a6f28…, derived from the
BIP39 "abandon … art" test vector at m/44'/1'/0'/0/0 — computed via BIP173,
**not** the committed config.toml address). The pool pays that same address
unless `--gui` overrides. Live boot verified end-to-end: fresh `--clean`
boot reached height 101+, pool coinbases flow, CPU miner shares advance the
chain. `--tx-spam` and `fill_mempool` sign through the Core wallet sidecar
(Step 4 superseded below).

- **Contract:** drop `createwallet`/`loadwallet`/`getnewaddress` from
  `ensure_chain_node`. Maturity bootstrap mines
  `generatetoaddress (101 - height) <ADDR>` where ADDR is the deterministic
  pleblottery regtest test-vector address (BIP39 "abandon … art",
  m/44'/1'/0'/0/0 — the fallback already implemented in
  `pleblottery/src/regtest.rs`). The pool payout default is that same
  address; `config.toml`'s committed `coinbase_output_address` already
  matches this model, so the generated-config patching in
  `start_pool_server` becomes unnecessary unless `--gui` (Step 5) supplies
  a different one.
- **Verify:** fresh `--clean` boot reaches height ≥ 101 with no wallet
  RPC issued; pool coinbases pay the test-vector address.

### Step 3 — pleblottery on rbitcoin's in-process TDP; delete the vendored TP bitcoind

- **Contract:** `pool_server` no longer calls `start_template_provider`.
  `template_distribution_config.server_addr` stays `127.0.0.1:8442` (the
  committed default) and `auth_pk` is set to the authority pubkey rbitcoin
  logs at startup (`sv2 TP on ADDR (authority pubkey KEY)`, key-utils
  base58check form) — plumbed through the generated config. The orchestrator
  deletes: `peer_tp_bitcoind()` and its cookie/`addnode` dance, the
  `.bitcoin-<port>` cleanup in `clean_regtest_state`, and
  `pleblottery/template-provider/bitcoin-sv2-tp-0.1.15/` (the vendored
  bitcoind binary). pleblottery's Cargo dep on `integration_tests_sv2`'s TP
  starter is removed from the production example (vendored test-only uses
  under `vendor/sv2-services` are upstream's, left alone).
- **Delete the dual path (same change):** the `BitcoindTemplateProvider`
  2-second GBT polling bridge. Its only effects are log lines and chain
  detection; chain detection moves to a one-shot `getblockchaininfo`
  against rbitcoin at startup. TDP push (NewTemplate/SetNewPrevHash) is
  strictly better than the poll it replaced.
- **Red/verify:** `cargo test -p pleblottery` (existing suite) plus a live
  boot: miner connects, receives jobs, submitted share that meets target
  advances `getblockcount` (SubmitSolution → rbitcoin `accept_block`).

### Step 4 — Regtest mempool filler without a wallet (`--tx-spam`, `fill_mempool`)

**Superseded (2026-11-04):** the user decided to keep the Bitcoin Core
dependency for wallet duties, so no in-tree signer is being built. Instead
the orchestrator runs a **Core wallet sidecar**: the in-tree `bitcoind`
built from `rbitcoin/third_party/bitcoin` (`make core`, pinned v32.1) on
`./data-wallet`, RPC 18643, P2P 18646, peered to rbitcoin via
`addnode 127.0.0.1:18444`. The orchestrator creates/loads a `miner-hd`
descriptor wallet on it and imports the test-vector BIP44 receive/change
chains (pkh + wpkh, `timestamp: 0`), so one rescan assigns it every
bootstrap and pool coinbase. `fill_mempool` (now `--rpcport 18643`,
`--datadir ./data-wallet`, preferring the in-tree `bitcoin-cli`) and
`--tx-spam` both sign through it, headless or with `--gui`. The original
signer contract below is kept for reference should the Core dependency ever
be dropped. Live-verified end-to-end by `scripts/smoke.sh`.

Two v32 gotchas this surfaced: `getdescriptorinfo` strips private keys from
its returned `descriptor` field (take the `checksum` field, keep your tprv
body), and pleblottery's `BIP32_ROOT_XPRV` does **not** derive its
`BIP44_ACCOUNT_XPRV` — import descriptors from the account key
(`tprv8g1n…`) with relative `/0/*` `/1/*` paths; the account key is pinned
by `FIRST_RECEIVE_PUBKEY` / `FIRST_LEGACY_ADDRESS`.

- **Contract:** a small in-tree regtest-only signer replaces wallet
  `sendtoaddress`: derive the test-vector wallet key (same BIP39 seed as
  Step 2), spend matured coinbase outputs (found via Esplora on the
  `--sh-index` node or `gettxout`), build P2WPKH self-sends, sign with
  secp256k1, submit via `sendrawtransaction`. Home: new module in
  `ffi/rust/gnostr-pool` (or a `regtest-wallet` example) using
  `rust-bitcoin`; shared by `start_tx_spam` and `fill_mempool.rs` (which
  drops its `bitcoin-cli` shell-outs).
- **Red:** regtest integration check: after Step 2 bootstrap, one signer
  self-send lands in `getrawmempool` and confirms into the next pool block.
- **Note:** this is the only genuinely new protocol code in the plan;
  keep it regtest-gated (refuse non-regtest chain from
  `getblockchaininfo`).

### Step 5 — `--gui` replacement: payout watch without bitcoin-qt

- **Contract:** `--gui` no longer looks for `bitcoin-qt`. Instead it starts
  a **second** `rbitcoin-node --network regtest --sh-index` on the old Qt
  ports (P2P 18445, RPC 18543) peered to the main node (`addnode`), and the
  payout address moves to a second deterministic test-vector derivation so
  "the other node's wallet" stays visually distinct. Payout visibility is
  served by that node's Esplora REST (`GET /address/<addr>`,
  `/address/<addr>/txs`) and linked from the existing pool dashboard
  instead of a Qt window. `BITCOIN_QT_BIN`/`BITCOIN_QT_DATADIR` env knobs
  and `qt_datadir()`/`start_gui()`/`qt-node.log` handling are deleted in
  the same change.
- **Alternative (cheaper):** drop `--gui` entirely; the single node's
  Esplora answers payout queries. Decide at implementation time; the
  two-node form preserves today's "GUI sees the pool's blocks" demo value.
- **Verify:** `--gui` boot with no `bitcoin-qt` on PATH; Esplora shows the
  coinbase payouts arriving after each pool block.

### Step 6 — Docs and plan bookkeeping

- Update `GNOSTR_POOL_PLAN.md` §2 (Current Assets: bitcoind → rbitcoin)
  and the Phase 0 wording that assumed Core.
- `ffi/rust` README / comments that say "bitcoind" now name rbitcoin.
- The "Bitcoin Core (regtest / mainnet)" box in the architecture diagram
  becomes "rbitcoin (regtest)".
- Delete `fill_mempool.log`/`run-fresh.log`-era instructions referencing
  `bitcoin-cli` in docs under `ffi/rust/docs/` if any.

## Test budget

- One live orchestrated boot per step (headless `--pools 1 --miners 1`),
  asserting the step's contract; reuse the same boot for Step 3's share →
  block assertion.
- No new long-running suites; rbitcoin's own coverage stays untouched.
- `ps`-level assertion (no `bitcoind`, `bitcoin-cli`, `bitcoin-qt`
  processes; no Core binaries on PATH) runs in Steps 1, 3, 5.

## Risks / follow-ups

- **Spike may find RPC gaps** (field shapes, verbose mempool fields). Each
  becomes either a demo-side parse fix or — only if truly missing — an
  rbitcoin feature request under its own planning rules; do not patch
  rbitcoin ad hoc inside this plan.
- **Auth drift:** cookie-file Basic auth keeps `btc()` unchanged but is a
  Core-compat surface; the cleaner end state is Bearer from
  `{datadir}/rpc.token` everywhere. Can be folded into Step 1 if cheap.
- **GBT longpoll:** once the polling bridge is gone, nothing polls GBT; if
  a future consumer needs it, rbitcoin already supports `longpollid`.
- **Signer scope creep (Step 4):** keep it to regtest self-sends; anything
  more is a wallet, which rbitcoin deliberately does not have.
- rbitcoin is 0.8.99 (pre-0.9.0); Darwin arm64 is a supported dev snapshot
  platform — fine for a regtest demo, worth noting in the demo README.
- Success criterion for the whole plan: `grep -ri "bitcoin-qt\|bitcoind\|
  bitcoin-cli" ffi/rust --include="*.rs" --include="*.sh"` returns no live
  code paths (docs/history excepted), and a full demo boot mines blocks
  end-to-end with rbitcoin as the only chain node.
