# Cross-machine network testing

How gnostr-pool tests its agent/mesh channels across real machines:
the Phase-1 gate that exists today, the wire facts it encodes, the
debug channels that ride alongside, and the phases still ahead.

Everything here is manual/multi-machine — never CI, never mainnet.

## Topology

```
  this machine                        syd1 droplet (209.38.92.146)
  ┌─────────────────────┐  WAN   ┌──────────────────────────────┐
  │ agent-chat (kubo    │◄──────►│ c-ipfs daemon (systemd,      │
  │  FFI)  or           │ gossip │  API on loopback:5011 only,  │
  │ cipfs_chat (libipfs)│  sub   │  swarm :4001)                │
  └──────┬──────────────┘        └──────────────▲───────────────┘
         │ kind-1 notes / kind-4 DMs            │ driven via
         ▼                                      │ ssh + curl on the
   nostr relays (offchain.pub,                  │ remote loopback
   nos.lol) — fresh keys per run                │
```

The remote node's writable API never leaves its loopback; every remote
action is `ssh $POOL_MM_SSH "curl -s -X POST localhost:5011/api/v0/..."`.

**Shared infrastructure:** the droplet and the relays are c-ipfs's too —
its own multimachine comms gate (`c-ipfs/test/scripts/
test_multimachine_comms.sh`) runs against the same daemon, and the box
also hosts the c-ipfs public node service and the syd1 relay. This gate
is built to coexist: it never restarts or reconfigures the daemon, its
remote subs are timeout-bounded, it publishes only on
`agent-chat/chat/v1` (c-ipfs's gate uses `cipfs-ops`), and its nostr
traffic uses fresh throwaway keys per run. Keep it that way — a gate
that disturbs the shared node breaks both projects' tests.

## Running the gate

```
scripts/multimachine-test.sh
```

Nine checks plus the heal leg, in three legs:

1. **pubsub duplex** on `agent-chat/chat/v1`: remote identity via ssh,
   swarm connect, mesh graft, forward (local → remote), reverse
   (remote → local). Local stack is kubo-FFI `agent-chat` by default;
   `BACKEND=cipfs` swaps in `cipfs_chat` (libipfs.a).
   **Leg 1b — partition heal** (borrowed from c-ipfs's pubsub mesh
   test 7): the local node is killed and restarted mid-run; delivery
   to the remote must resume with no manual reconnect.
2. **nostr note**: kind-1 publish + independent `nostr req` read-back.
3. **NIP-04 DM round trip**: `c-gnostr --dm` → relay accept →
   `nostr req` serve-back (byte-identical ciphertext) → independent
   decrypt (pure-python secp256k1 ECDH + openssl AES-256-CBC).

Milestones mirror to `t=gnostr-pool-mm` on the note relay and onto the
chat topic once the mesh is up (the bus_log convention — watchable from
any nostr client or mesh peer).

Env knobs:

| Var | Default | Meaning |
|---|---|---|
| `POOL_MM_SSH` | `root@209.38.92.146` | remote host (c-ipfs daemon) |
| `POOL_MM_API` | `localhost:5011` | remote API, as seen FROM the remote |
| `POOL_MM_SWARM` | `/ip4/209.38.92.146/tcp/4001` | remote swarm prefix |
| `BACKEND` | `kubo` | local stack: `kubo` or `cipfs` |
| `NOTE_RELAYS` | `wss://offchain.pub wss://nostr.mom` | kind-1 milestones (publish to first accepting, read back from any) |
| `DM_RELAYS` | `wss://nos.lol wss://nostr.mom` | kind-4 DM path |
| `CIPFS_VERSION` / `CIPFS_BIN` | `0.4.2` / cache | c-ipfs C binaries |

## Wire facts (learned by running it — do not re-learn)

- **Connect BEFORE the remote sub starts.** The c-ipfs daemon announces
  an HTTP-API subscription to the mesh sessions live at sub time; a
  later-connecting publisher has no mesh peer and the forward leg
  silently drops while reverse still works.
- **The c-ipfs sub stream's `data` field is multibase base64url** — a
  `u` prefix, then unpadded base64url. A bare `b64decode` chokes on the
  4k+1 length.
- **Relay policy for fresh pubkeys (measured 2026-12-08):**
  offchain.pub serves kind-1 but web-of-trust-blocks kind-4; nos.lol
  accepts AND serves kind-4. Hence NOTE_RELAY vs DM_RELAYS.
- **Relays are delivery, not storage** — read-back legs retry and
  tolerate gaps; offchain.pub intermittently throttles rapid repeat
  publishers (fresh per-run keys mitigate, not eliminate).
- **c-ipfs embedded-start constraints** (the #49 spike; AGENTS.md has
  the full list): no `tcp/0` ports (segfault), config key ORDER must be
  preserved when patching, pubsub needs `Pubsub.Enabled` +
  `Router: gossipsub`.

## Debug channels

- `scripts/nostr-log-ship.sh <log...>` tails logs and ships batches as
  NIP-04 DMs to the repo nostr account (default receiver: the CI
  identity behind `NOSTR_SECKEY`); secret-ish lines are dropped and
  counted. Out-of-band, NAT-proof, works when the mesh itself is down.
  `SHIP_LOGS=1 scripts/multimachine-test.sh` wires it into the gate:
  the local node's live diagnostics stream to the account while the
  gate runs (the gate prints the shipper's sender pub for `--from`).
- `scripts/nostr-log-read.sh --sec <hex> [--from <pub>]` reads them
  back, decrypted, oldest-first.

## Beyond Phase 1

- **Phase 2 — split-role mining mesh**: the canonical live command on
  one machine, `--connect` (or LAN `--join`) miners on another over a
  custom signet — runbook in
  [REMOTE_TESTING.md](REMOTE_TESTING.md#split-role-mining-runbook-pool-on-one-machine-miner-on-another);
  verify remote shares in the verified quorum and byte-identical
  payout legs across machines. Needs a pool-side-capable second
  machine (the 1 vCPU/1 GB droplet is not one; the nightly Ubuntu
  smoke proves Linux runs the full stack).
- **Phase 3 — borrowed shapes**: partition/heal (kill the remote
  mid-run, assert re-dial and delivery resume), latency/loss shaping.
- The c-ipfs comms gate (`c-ipfs/test/scripts/test_multimachine_comms.sh`)
  is the sibling harness this one is modeled on; its relay caveats and
  the `bus_log` pattern originate there.
