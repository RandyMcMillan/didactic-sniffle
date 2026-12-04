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

## Housekeeping

- Droplets bill by the hour — `destroy` is part of every run.
- One local stack at a time: the fixed localhost ports (AGENTS.md,
  "Running the demo") collide with any second cluster, local or
  tunneled.
- Kill stale daemons on BOTH machines before a multi-node run.
