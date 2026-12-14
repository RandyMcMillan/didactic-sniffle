# Remote testing: second machine (M1) and DigitalOcean droplets

The pool is a GossipSub mesh of in-process nodes; one machine can only
prove so much. This doc collects the two remote test resources the
project has, how to reach them, and what each is good for. The
machinery referenced here lives in the sibling `c-ipfs` checkout
(the candidate replacement for the vendored kubo FFI — see the #49
gap analysis in `c-ipfs/PROTOCOL_GAPS.md`); the pool stack itself
still binds the vendored kubo FFI.

## M1 — second LAN machine (DeepSpaceM1)

A second Mac on the same LAN, reachable over SSH with the default
key. Use it for multi-machine mesh tests, kubo↔c-ipfs interop runs,
and the helia relay triangle without contending for this machine's
fixed ports.

Run a command non-interactively:

```
ssh -o BatchMode=yes git@192.168.1.75 '<command>' < /dev/null
```

Quirks:

- The remote shell rc files print junk lines (`Makefile`,
  `GNUmakefile`) on stdout before your command's output — grep them
  out or key your parsing on a known marker line.
- The M1's `~/.curlrc` disguises curl as IE9 (`user-agent =
  "Mozilla/5.0 (compatible; MSIE 9.0; ...)"`). Kubo's RPC rejects
  browser-agent POSTs that carry no Origin/Referer with a bare
  `403 - Forbidden` (go-ipfs-cmds `allowUserAgent`), so plain curl
  against a node's `/api/v0` 403s on the M1 while identical calls
  work elsewhere. Override per call:

```
curl -A "reqwest/0.12.28" ...
```
- Interactive use:

```
ssh -t git@192.168.1.75 "cd /Users/Shared/randymcmillan/github/c-ipfs/ && exec \$SHELL -l"
```

Layout on the M1:

- c-ipfs checkout: `/Users/Shared/randymcmillan/github/c-ipfs/`
- kubo: `/opt/homebrew/bin/ipfs` (0.43.x — the interop reference)
- c-ipfs binary after `make all`: `main/ipfs`; after
  `make install PREFIX="$HOME/.local"`: `$HOME/.local/bin/c-ipfs`

Cross-machine mesh notes:

- Two `agent-chat` instances on the same LAN find each other via
  mDNS with no configuration (see AGENTS.md, "Cross-machine agent
  collaboration").
- Across machines, dial the startup-printed
  `listening <MULTIADDR>/p2p/<PEER_ID>` line verbatim — the `/p2p/`
  suffix is required.
- Before any multi-node run on either machine, kill stale daemons —
  a leftover `ipfs daemon` poisons CLI delegation and port probes:

```
pkill -f 'ipfs daemon'
```

## DigitalOcean — public droplets

Real-NAT and public-internet testing. The API token lives in the
macOS keychain on the dev machine; pass it as `TOKEN`:

```
export TOKEN=$(security find-generic-password -s digital-ocean-shared-api-key -w)
```

Droplets are created with the SSH key already registered on the DO
account (key id 61345287 — the same key as this machine's default
SSH key), so `ssh root@<ip>` works as soon as the droplet is up.

Reference implementations (in `c-ipfs/scripts/`, reusable as-is or
as templates for pool-specific droplet runs):

- `scripts/do-public-node.sh` — the persistent public node
  (subcommands `create` / `provision` / `verify` / `ssh` /
  `destroy`; state in `/tmp/do-public-node.env`; s-1vcpu-2gb in
  syd1, ~$12/mo). The deployed instance is `node.gnostr.org`
  (209.38.92.146), peer id
  `QmYzn3xqNJgZAD4EfZDZnBb9Zor5Be3n71WkyzHtCoqcC8`: swarm on 4001
  (serves circuit-relay hop, DCUtR, and identify to anyone),
  gateway on 8080, NIP-01 nostr relay on 7777, and a cron that
  pulls master, rebuilds, and restarts every 15 minutes. It is the
  fixed target for nightly real-NAT CI, release seeding, and DHT
  presence.
- `scripts/do-nat-test.sh` — ephemeral two-droplet real-NAT
  topology (subcommands `create` / `provision` / `run` / `destroy`,
  plus `dialtest <CIRCUIT_ADDR>`; state in `/tmp/do-nat-test.env`;
  ~$0.01/hr per droplet). Topology: helia circuit relay on a public
  droplet, kubo dialer on a second public droplet, and the home
  machine as the NAT client — the kubo dial punches INTO the home
  NAT, which is the real hole-punch test a LAN can never produce.
  ALWAYS run `destroy` when done.

CI: the c-ipfs repo has `DO_API_TOKEN` and `DO_SSH_PRIVATE_KEY`
secrets configured; `.github/workflows/nat-dcutr.yml` runs the
nightly real-NAT job against the public node.

DNS: `gnostr.org` is at Gandi. The classic 24-character API key in
the keychain works with the LiveDNS API:

```
security find-generic-password -s gandi-api-key -w
```

(The 40-character PATs in the keychain do not carry DNS scope.)

## What each resource proves for the pool

- M1 (same LAN): mesh formation across machines, mDNS discovery,
  kubo↔c-ipfs pubsub interop, helia relay triangle — no NAT in the
  path, so hole punching is not exercised.
- Public droplet as relay + home machine as client: autorelay
  RESERVE across the home NAT, circuit-relay v2 data path, DCUtR
  hole-punch upgrade with a real NAT on one side.
- Two public droplets: clean kubo↔c-ipfs differential runs with no
  home-network variables; also the right place for multi-node
  BFT-time validation with genuine network delay between voters.

## Split-role mining runbook: pool on one machine, miner on another

The cleanest two-machine test runs a **custom OP_TRUE signet**
(`--chain signet --signetchallenge 51`): the pool machine mints blocks
on a schedule (no public signet signers or faucets needed), the mesh
scopes itself to the challenge's full SHA-256 fingerprint so global
signet and regtest meshes never cross-talk, and the second machine
joins as a remote miner whose shares the pool verifies on its own.

Topology on the LAN:

- **Pool machine**: `rbitcoin-node` (block minter + SV2 Template
  Provider on `127.0.0.1:8442`), Core wallet sidecar (`miner-hd`
  signs the coinbase split), `gnostr-pool-server` (SV2 on
  `0.0.0.0:3333`, delegation HTTP on `0.0.0.0:1337`), kubo `pool-1`
  (swarm on `0.0.0.0:4101`, loopback API on `127.0.0.1:5101`),
  optional local CPU miner(s), and the dashboard on
  `http://127.0.0.1:8199/dashboard/`.
- **Miner machine**: one kubo miner node (`miner-1`, swarm
  `0.0.0.0:4201`, loopback API `127.0.0.1:5201`), BFT time-sync and
  pool-verified hashrate sidecars, and `cpu_miner_sv2` dialing the
  pool machine. Its orchestrator also boots a local non-minting
  `rbitcoin-node` + wallet sidecar (`run()` starts the chain node
  before entering connect mode), peered to the pool machine's chain
  node so both machines follow one tip.

Set the pool machine's LAN IP on both machines (find it on the pool
machine with `ipconfig getifaddr en0`):

```
POOL_IP=192.168.1.74
```

### 1. Pool machine (chain + minter + verifier)

```
GNOSTR_CHAIN_LISTEN=0.0.0.0 cargo run --bin gnostr-pool-orchestrator -- --logging info --pools 2 --miners 1 --chain signet --signetchallenge 51 --signet-block-time 10 --debug-quorum --dashboard
```

Read `pool-1`'s dialable multiaddr from its loopback API on the pool
machine (`-A` avoids the M1 `~/.curlrc` 403 noted above; the writable
API stays on loopback and is never exposed to the LAN):

```
curl -s -A "reqwest/0.12.28" -X POST http://127.0.0.1:5101/api/v0/id
```

Copy the full `/ip4/$POOL_IP/tcp/4101/p2p/<peer-id>` entry from
`Addresses` (the `/p2p/` suffix is required), or pull the full peer
ID from the miner machine over SSH:

```
POOL_PEER=$(ssh -o BatchMode=yes git@$POOL_IP "curl -s -A 'reqwest/0.12.28' -X POST http://127.0.0.1:5101/api/v0/id" | python3 -c 'import json,sys; print(json.load(sys.stdin)["ID"])')
```

### 2. Miner machine (remote miner, no minting)

```
GNOSTR_CHAIN_ADDNODE=$POOL_IP cargo run --bin gnostr-pool-orchestrator -- --logging info --connect /ip4/$POOL_IP/tcp/4101/p2p/$POOL_PEER --pool-endpoint $POOL_IP --chain signet --signetchallenge 51 --debug-quorum
```

On a LAN where mDNS multicast passes, `--join` discovers the pool
mesh without copying the peer ID:

```
GNOSTR_CHAIN_ADDNODE=$POOL_IP cargo run --bin gnostr-pool-orchestrator -- --logging info --join --pool-endpoint $POOL_IP --chain signet --signetchallenge 51 --debug-quorum
```

Watch the pool terminal for `mining: height ... verified split live`
and the dashboard's quorum table for the remote miner, keyed by its
own peer fingerprint (`miner-1@<peer-fingerprint>`), not its
machine-local name.

### Rules and gotchas (verified in code)

- **Mint on ONE machine only.** Only the pool machine passes
  `--signet-block-time`. If the miner machine also mints on
  `signetchallenge=51`, the two chain nodes fork the custom signet.
- **Peer the chain nodes.** By default `rbitcoin-node` binds p2p to
  loopback (signet: `127.0.0.1:38333`). `GNOSTR_CHAIN_LISTEN=0.0.0.0`
  on the pool machine binds `0.0.0.0:38333`; `GNOSTR_CHAIN_ADDNODE`
  on the miner machine adds `--connect=$POOL_IP:38333` (a bare IP
  gets the chain's p2p port automatically). A shared tip keeps the
  weeble anchor's same-chain freshness checks and the
  mempool/template feeds in agreement.
- **Match quorum settings on BOTH machines.** Pass `--debug-quorum`
  (and any `GNOSTR_SHARE_BITS` override) on both: the miner sets its
  share target from it and the pool rejects shares at the wrong
  difficulty (`src/sidecars.rs`).
- **`--pool-endpoint` is mandatory on a remote miner.** It rewrites
  both the SV2 upstream (`$POOL_IP:3333`) and the delegation fetch
  (`http://$POOL_IP:1337/api/delegation`), which otherwise default to
  `127.0.0.1` and strand the miner even after the mesh join succeeds
  (`src/cpu_miner.rs`).
- **`--public` is NOT required on a LAN.** Both LAN and `--public`
  modes bind the swarm on `0.0.0.0/tcp/<swarm>` and enable mDNS
  (`src/ipfs_node.rs`); `--public` only adds QUIC listeners, the
  public IPFS DHT/bootstrap, and the rendezvous discovery sidecar.
  Use `--public` for WAN/DHT runs, not LAN ones.
- **Same private mesh string, if used.** If the pool passes
  `--protocol <STRING>`, the miner must pass the exact same string
  (plus `--pool-endpoint`); otherwise it derives disjoint pubsub
  topics and never receives templates or shares.
- **Nonce partitioning.** Cluster mode always starts at least one
  local CPU miner (`--no-mine` only applies in `--connect` mode).
  Local miners take `nonce_start = 0..N-1` with stride `N`; pass
  `--nonce-start <K>` on the remote miner to offset its start.
  Anchor mode re-roots the coinbase every 500 hashes per miner, and
  every share and payout leg is accounted under that miner's own
  peer fingerprint, so the two machines' accounting never merges.
- **Slow the cadence to avoid stale remote shares.** At
  `--signet-block-time 1` with `--debug-quorum`, a job lives only
  ~300–700 ms, so remote shares often arrive after the tip moved
  and are rejected as stale — the accounting working as intended.
  `--signet-block-time 10` or `30` gives clean remote share
  acceptance; keep the remote CPU otherwise idle.
- **Host firewall and ports.** Allow incoming connections if macOS
  Firewall prompts (`gnostr-pool-orchestrator`, `rbitcoin-node`).
  Each machine needs its own fixed localhost ports free
  (`18443`, `18643`, `4101+`, `4201+`, `5101+`, `5201+`, `3333`,
  `1337`); kill stale pool or `ipfs daemon` processes on BOTH
  machines before starting.

### Across NAT (reverse tunnels)

When the miner is on a droplet or another network and cannot dial
the pool machine directly, reverse-tunnel the swarm and both pool
upstreams from the pool machine to the miner host (`MINER_HOST`):

```
ssh -N -R 4101:127.0.0.1:4101 -R 3333:127.0.0.1:3333 -R 1337:127.0.0.1:1337 $MINER_HOST
```

On the miner machine, dial loopback through the tunnel (with
`--public` on both ends if you also want the DHT):

```
cargo run --bin gnostr-pool-orchestrator -- --logging info --connect /ip4/127.0.0.1/tcp/4101/p2p/$POOL_PEER --pool-endpoint 127.0.0.1 --chain signet --signetchallenge 51 --debug-quorum
```

Chain peering over a tunnel: forward the pool's p2p port to a
NON-colliding local port on the remote (its own chain node already
holds `38333`; a same-port `-R` silently self-connects with
"connected to self, disconnecting"), then addnode it from the
remote:

```
ssh -N -R 38334:127.0.0.1:38333 $MINER_HOST
```

```
rbitcoin-cli --datadir <dd> --rpc-url 127.0.0.1:18443 --rpc-token-file <dd>/rpc.token addnode "127.0.0.1:38334" add
```

Verified 2026-12-05: tip-for-tip sync at 1 s cadence (249=249),
after which the weeble anchor's FOREIGN CHAIN flags stop firing —
the multi-machine anchor story on one shared chain.

Observing a remote machine through the mesh itself: run agent-chat
there with a fifo stdin and pipe filtered log lines into it
(`tail -f miner.log | grep --line-buffered -E 'ERROR|WARN' > fifo`);
a local `agent-chat --json` observer receives them live. Across NAT
the remote agent-chat needs `--connect` (mDNS does not cross
tunnels).

## Housekeeping

- Droplets bill by the hour — `destroy` is part of every run.
- One local stack at a time: the fixed localhost ports (AGENTS.md,
  "Running the demo") collide with any second cluster, local or
  tunneled.
- Kill stale daemons on BOTH machines before a multi-node run.
