# cipfs backend migration (#49)

The plan for replacing the kubo Go FFI with the c-ipfs C stack (via the
`cipfs` crate) as the pool mesh's in-process node backend — refreshed
2026-12-09 against `cipfs 0.4.9`.

## Why

The kubo Go FFI's build model pulls the entire Go module graph into
every build: a Go ≥ 1.21 toolchain prereq, the heaviest and flakiest
part of CI, and the source of the 59 Go dependabot alerts on this repo.
The cipfs path is **two Rust crates with zero transitive dependencies**
plus one sha256-verified, cosign-signed prebuilt `libipfs.a` per
platform — and the C stack's CVE surface is tracked on the c-ipfs repo,
not ours.

## What is proven

- `examples/cipfs_probe.rs` — a cipfs node and a kubo-FFI node in ONE
  process, gossipsub-grafted over loopback, exchanging pubsub in both
  directions.
- `examples/cipfs_chat.rs` — the crate as a standalone WAN node
  speaking the agent-chat wire (same topic, envelope, CLI shape).
- `BACKEND=cipfs scripts/multimachine-test.sh` — the full 10-check
  cross-machine gate against the droplet's c-ipfs daemon, green.
- Dependency graph: `cipfs → cipfs-sys → ∅`; build.rs downloads the
  pinned per-platform archive with a hard sha256 assert.
- API parity with `src/lib.rs` is near 1:1 (`Node::start`,
  connect/peers, publish/subscribe+next, `start_api`/`start_gateway`/
  `add_static`, `init_repo_with_config`, block/add/cat, run_command).

## Version

Floor `cipfs = "0.4.9"` (config key-order fix c-ipfs `34c3baa` — the
plain serde_json config patch works; verified by the probe). The
`tcp/0` embedded-start segfault is **still open upstream**, so the
examples keep probed-concrete ports; delete that workaround when the
fix ships.

## Remaining phases

1. **Backend abstraction in `src/` — LANDED** (Phase 1):
   `src/node_ops.rs` defines `NodeOps` (the surveyed node operations,
   Result-normalized) with `KuboNode` (default) and `CipfsNode`
   (feature `cipfs-backend`) implementations; `dashboard.rs`,
   `ipfs_node.rs` (the `MeshNode` record's handle), `sidecars.rs` and
   `orchestrator.rs` all run on `Arc<dyn NodeOps>`. The selector is
   `GNOSTR_POOL_BACKEND=cipfs` (hard error when the binary lacks the
   feature). Backend asymmetries found and encoded: the c-ipfs online
   start binds Addresses.API itself (kubo needs the explicit
   start_api — double-binding fails "in use" against its own
   listener), and its swarm/API ports must be concrete (tcp/0
   segfault, still open upstream). Validation vehicle:
   `tests/backend_mesh.rs` — two nodes claimed through the REAL
   `claim_and_start` path, mesh-grafted, pubsub round-tripped, green
   on BOTH backends.
2. **Soak** — the proof ladder before any default flip.
   DONE: `tests/backend_mesh.rs` duplex + N-node linear chains green
   on both backends; full cluster (regtest, pools 2, miners 1) mined
   ~830 blocks in 240 s with the verified quorum live; share-volume
   stress (custom signet, 1 s blocks, pools 2, miners 10, tx-spam)
   held 31 verified splits at quorum ~2.3 MH/s for 360 s with zero
   panics and clean teardown (v0.45.1, trail in the git note on
   12a7b6d95). The 60-node linear chain is green on BOTH backends —
   and cipfs is 2.2x FASTER (98.6 s vs kubo's 218.5 s for 60-node
   boot + settle + end-to-end propagation). The testnet5 smoke is
   green on BOTH backends too (2026-12-10, after the public-seed
   fix: kubo 356→519, cipfs 205→419 — the first cipfs×testnet5
   run ever). The OVERNIGHT soak is DONE (2026-12-11): 9 h 34 m
   of continuous verified mining on cipfs, height 102 → 83308,
   zero panics, quorum live to the last block (~542 KH/s), 76,944
   hashrate-topic messages with zero wire garbage after the
   encode-split fix (c0afd44da) — which the soak's first hour
   CAUGHT (the multipart revert had silently starved the cipfs
   quorum; see the commit's probe trail). REMAINING: nothing at
   this rung. (The recurring-leg half LANDED 2026-12-10 as the
   6-hourly cipfs-mesh CI job — see criterion 3.)
3. **Default flip criteria** (readiness audit 2026-12-10:
   capability-complete, flip PENDING EVIDENCE):
   - a week of green recurring soaks — VEHICLE LIVE as of 2026-12-10:
     the `cipfs-mesh` job in gnostr-pool-periodic.yml runs the whole
     backend_mesh suite on the cipfs stack (roundtrip, linear chain,
     mixed kubo-cipfs-kubo) plus a zero-warning feature build every
     6 hours; the week clock starts at its first green run. A LOCAL
     full-cluster variant stays one env var away
     (`GNOSTR_POOL_BACKEND=cipfs scripts/smoke.sh regtest` — smoke.sh
     adds the feature to its build); a daily full-cluster CI leg
     (needs the nested Core submodule + `make core`) is deferred;
   - MIXED-BACKEND interop — MET at mesh level (2026-12-10):
     `mixed_backends_chain` in `tests/backend_mesh.rs` boots a
     kubo→cipfs→kubo chain in one process (the selector is read per
     `claim_and_start`, so the test flips `GNOSTR_POOL_BACKEND`
     between claims) and both seams carry gossipsub traffic. The
     full two-orchestrator WAN version of this criterion rides the
     Phase-2 hardware (the 1GB droplet cannot host a pool side);
   - stock-kubo peer interop (the droplet daemon) — MET (the
     multimachine gate, both directions, repeatedly);
   - tcp/0 upstream fix — MET (fixed in c-ipfs v0.4.17, verified live
     on our 0.5.0 pin; the demotion question is moot).
   kubo stays available behind the inverse flag for one release
   cycle after the flip.

## Multi-machine battery (tooling LANDED 2026-12-11; first run 2026-12-12)

Status: `scripts/mm-testnet5.sh` and `scripts/mm-signet.sh` are the
first two executable legs — they drive a remote into a running local
cluster and PROVE connectedness (remote peer in the local swarm),
chain sync (signet: the remote syncs from OUR node over the
GNOSTR_CHAIN_LISTEN/GNOSTR_CHAIN_ADDNODE wires, v0.51.0), and
verified mining (the local verifier scores the REMOTE peer). Joins
are DECENTRALIZED by default: the `--join` mode (v0.52.0) enters
miner-only with no dial target — the meshes merge over mDNS;
MM_DIAL=1 keeps the explicit dial for the WAN leg.

FIRST RUN (2026-12-12, M1 = git@192.168.1.75, custom signet 51):
M1 provisioned (clone at ~/github/gnostr-pool; its disk was 100%
full — freed 17Gi of pure caches, sccache the whale; Docker's 59G VM
image and CoreSimulator's 40G remain untouched). Cold remote build
~15 min. Script bugs fixed on the spot: the kubo fork's
swarm/addrs answers {"Addrs": {peer: [...]}} not "Strings" (the LAN
join address always parsed empty; now peer-keyed with RFC1918
preference + MM_LAN_ADDR override), `git submodule update --init
rbitcoin --quiet` is a pathspec error (flags precede the path), and
the build leg's `cargo ... | tail -1` masked cargo's exit status
(POSIX sh has no pipefail — a dead build surfaced 300s later as "no
peer"; now logs to mm-build.log and replays its tail on failure).
CHAIN WIRE LIVE-PROVEN BOTH WAYS: the remote's rbitcoin synced 104
blocks from ours over GNOSTR_CHAIN_ADDNODE before its minter started,
and its kick block then propagated BACK into our chain (getblock-
verified) — rbitcoin↔rbitcoin v2 works, unlike the Core-inbound gate
below. Two design gaps found: (1) --join on a minable chain still
runs kick_bootstrap_block AND the signet minter — a fork race when
the kick beats the addnode sync (this run: sync won, kick extended
our tip, co-minting followed); joining an existing mesh should
suppress both. (2) --pool-endpoint is REQUIRED for the joiner's
miner — join topology runs no local pool server, so the default
127.0.0.1:3333 refuses forever (the pool's 3333/1337 already listen
on all interfaces; the script now passes --pool-endpoint $LAN_IP).
Proof-1 probe nuance: a --join node's kubo API is 5201, not 5101 —
the script probes both.

FULL PASS same day (attempt 10, 175s for both legs, MM_BOOT=1,
remotes git@DeepSpaceM1.local + git@DeepSpaceX86.local — the x86_64
leg makes it cross-ARCH). M1: CONNECTED (peer in the local swarm via
mDNS) → CHAIN SYNCED (799 >= snapshot 794, from OUR node) → MINING
VERIFIED (verifier scored the remote peer: 1 share, 0 rejected, 23.0
bits avg). X86: same three, 4 shares at 19.2 bits. Two last poisons
found and fixed to get there: (a) THE ORPHAN-LAUNCH GHOST — a remote
orchestrator launched by `nohup ... &` over an ssh session that
exits immediately gets a process tree whose outbound LAN dials ALL
fail EHOSTUNREACH (macOS 15.5 AND 27.0; identical binary+env under a
live ssh session dials fine; our pool never saw the orphaned miner's
SYNs). The launcher ssh now stays connected for the whole leg,
holding the orchestrator in its remote foreground; proofs probe over
separate connections. (b) PROBE POISON — M1's ~/.curlrc sets a fake
IE9 user-agent + auto Referer, and kubo's API 403s the Referer's
origin: every remote curl probe read empty even with the mesh merged
(attempt 9 had ALREADY merged — visible from our side). All curl
calls in the script now start with -q (--disable). Also hardened:
the pgrep/pkill patterns anchor on 'debug/gnostr-pool-orchestrator'
so the script's own ssh wrappers (whose command lines name the
binary) no longer trip the cluster-running check or get pkilled.

BOX REGRESSION (2026-12-12 ~21:30, AFTER the pass — the pass stands):
DeepSpaceMBPro's LOCAL kubo meshing broke — swarm/connect reports
success yet the connection is gone at +0s on both sides; a plain
2-pool cluster boots healthy but never meshes. Bisected away from
code: identical failure on cipfs 0.6.5 / 0.5.1 / 0.5.0, on a plain
no-feature clean-rebuilt binary. Prime suspect: ProtonVPN on the box
(WireGuard sysext, Connected; the nodes' observed addrs gained a
100.64.56.19 CGNAT entry that afternoon) — a kill-switch/LAN-setting
flip fits the window; needs the owner's toggle to confirm. This
blocks backend_mesh verification of the cipfs 0.6.5 floor bump
(builds clean, 219 lib tests green — evaluation parked in
Cargo.toml's cipfs comment) and any local mesh work until cleared.
Same evening, GitHub Actions went billing-blocked org-wide ("recent
account payments have failed" — jobs never start), pausing the soak
week-clock at day 4 until Billing & plans is fixed. BYPASS (owner
order, same night): master+tags pushed to the personal remote
(RandyMcMillan/didactic-sniffle) and the periodic dispatched there —
build+test green (14m55s cold), cipfs-mesh green on rerun (2m50s).
The first cipfs-mesh attempt flaked on the cold runner with cipfs
"[v2_listen] Security negotiation failed on inbound stream" on every
inbound dial — same commit and same Dec-10 libipfs.a archive as the
morning's org green, green on rerun: a cold-start flake data point
for upstream (their unreleased HEAD already carries yamux/FIN wire
fixes), not a regression. Soak day 4 banked via the bypass run.

Backend parity, source-verified 2026-12-11: BOTH of c-ipfs's
embedded start variants (core/ipfs_node.c) configure AND start
libp2p discovery from Discovery.MDNS.Enabled — the key our shared
pool_patches already sets — so mDNS discovery is wired end-to-end
on both backends. Companion fix landed the same day: LAN mode's
swarm listener bound LOOPBACK, making every mDNS-announced address
undialable from another machine — it now binds 0.0.0.0 (API/Gateway
stay loopback). REMAINING unknowns for the first M1 run: the live
cross-machine proof itself, and one nuance — the discovery identity
announces the swarm HEAD verbatim (0.0.0.0 after the bind fix);
whether c-ipfs's mdns dial substitutes the observed source IP for
0.0.0.0 (kubo's behavior) is the thing to watch. Remaining centralized wire, by consensus design: private-
signet chain peering (heartbeat-carried chain addrs = the follow-up
that decentralizes even that).

KNOWN GATE (2026-12-11, found by the docker alignment test): no Core
node can sync FROM an rbitcoin chain node inbound — Core 29
(v2transport=1) establishes TCP to rbitcoin's --listen port but the
BIP324 v2 handshake never completes (getpeerinfo: transport
'detecting', version 0, start_height -1; no inbound-handshake lines
in rbitcoin's log even at --logging debug). Mirror of the testnet5
finding (v1 inbound is correctly REJECTED; v2 inbound does not
COMPLETE). This gates the private-signet MM chain leg (the remote's
seed-isolated chain node peers with the source's rbitcoin) and the
docker/ signet image's sync. Repro: Core 29 addnode -> rbitcoin
--listen on a custom signet. Fix belongs in rbitcoin (its own
test-first rules).

Original plan (designer todo 2026-12-10), legs 1-2 now executable:

A full multimachine (MM), multi-region (MR) battery modeled on
c-ipfs's mm-* gates (`make mm-comms` / `mm-git` / `mm-watch` /
`mm-matrix`; machines DeepSpaceMBPro ↔ M1 `git@192.168.1.75` ↔ the
syd1 droplet `209.38.92.146`). The battery chain is the CUSTOM
SIGNET (challenge 51, `--signet-block-time 1`) — the pool's canonical
proving ground: regtest bootstrap-mints (transport-insensitive, see
the 2026-12-10 raw-body postmortem in the git note on 3c2b258fd) and
global signet is public-network noise; only the custom signet
exercises the verified-quorum mint end to end. Legs:

1. **LAN pair** — orchestrator here plus a second orchestrator (or
   join-miner) on M1: one mesh over LAN (mDNS + explicit `/p2p/`
   dial).
2. **Two-orchestrator MIXED-backend run** — kubo orchestrator on one
   machine, cipfs on the other: the full form of the mixed-backend
   criterion (its mesh-level half is already MET). syd1 (1GB RAM) can
   never host a pool side — it rides as relay/daemon only.
3. **WAN graft** — the syd1 daemon as a remote mesh peer carrying
   pool topics cross-region (extends the stock-daemon interop gate
   from probe level to topic level).
4. **Connectedness assertions** (designer todo) — every leg PROVES
   the mesh, never assumes it: per-node swarm peer counts at the
   expected N-1, pubsub mesh membership on every pool topic
   (`/api/v0/pubsub/ls` + peers per topic), cross-machine control-
   topic heartbeats seen on every orchestrator, and chain-level
   peering (each machine's rbitcoin-node peers with the others and
   the tip hash matches everywhere — printed IN FULL per the
   no-elision rule).
5. **Verified mining over MM/MR infrastructure** (designer todo) —
   remote miners' shares recomputed and attested by the pool-verified
   hash-rate path (never self-reported), the quorum split including
   the REMOTE miners' verified rates, and the negative leg: a
   stale-anchor remote claim dropped under `--enforce-anchor=on`.
   NAMED PROTOCOL RISK: the anchor freshness windows (weeble/wobble
   grace, `grace_secs`) were tuned on localhost; WAN RTT + jitter
   (syd1 is ~200 ms+) is exactly what this leg exists to prove or
   break — if grace must widen for WAN, that is a protocol finding,
   not a test tweak.
6. **Observability** — mirror leg milestones to the repo nostr
   account (c-ipfs's `bus_log` pattern from
   `test/scripts/test_multimachine_comms.sh`) and ship debug logs by
   DM (`scripts/nostr-log-read.sh` is the reader).

Harness: extend `scripts/realworld-test.sh` (the `REALWORLD_BASE`
remote-target pattern) or add `scripts/mm-battery.sh` with
per-machine preflight (ssh reachability, binary freshness) and
per-machine teardown + leftover checks. Mind the M1 trap (c-ipfs
AGENTS.md): its `.bashrc` banner breaks `scp` on non-interactive
ssh — stream files over ssh instead. Cadence: manual
`make mm-battery` first; a scheduled leg only after the battery
proves stable.

## Open upstream items (c-ipfs)

- ~~`tcp/0` embedded-start segfault~~ FIXED upstream (c-ipfs 2439230,
  shipped v0.4.17; regression test encodes our exact usage shape,
  2263024). Verified live on 0.5.0; the probed-port workaround is
  retired from both examples.
- `nostr decrypt` CLI verb (lets `scripts/nostr-log-read.sh` drop its
  python/openssl oracle) — partially addressed: 0.4.9's rust CLI
  gained `dm send/recv` (`d3a173a`); evaluate switching the
  ship/read scripts to it.
- Gift-wrap DMs (their phase 2b) for the log-shipping channel.
- API parity: `/api/v0/pubsub/peers` returns an empty list even with
  a live, traffic-carrying mesh (observed on the 2026-12-11 overnight
  soak: 0 peers on every topic while attestations/scores flowed and
  the quorum mined) — mesh health checks must use traffic or
  `pubsub/ls`, not peers, until this lands.
- The reqwest-multipart envelope bug (their parser accepts
  curl-shaped parts but publishes reqwest's multipart() shape as the
  raw envelope — in-situ probe 2026-12-10, our encode-split commit
  c0afd44da has the repro shapes): worth an upstream issue with the
  byte capture.
- Droplet daemon currency: the syd1 daemon should track releases so
  the multimachine gate exercises current wire behavior (note the
  0.4.5 gossipsub verifier change rejecting pre-0.4.5 senders).

Consumption model (designer call, 2026-12-10): crates.io crate +
sha256-verified release tarballs only — NO c-ipfs submodule for now.
Revisit when pre-release validation against their master or a
source-built libipfs.a (CIPFS_LIB_DIR) is actually needed; the
adoption shape is on-demand init, tag-pinned to the crate floor,
never edited in-tree (the rbitcoin pattern).

Landed from our ask list already: linux/aarch64 + sha256sum fallback
in `cipfs-sys/build.rs` (`1267e00`), relay behavior matrix +
relay-silence failure mode docs (`520d37e`), the config key-order fix
(`34c3baa`), rust CLI dm send/recv (`d3a173a`).
