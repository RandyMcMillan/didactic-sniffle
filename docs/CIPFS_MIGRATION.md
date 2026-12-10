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
2. **Soak** — the proof ladder before any default flip:
   `cargo test --test ffi_mesh -- --ignored` topologies on the cipfs
   backend (incl. `GNOSTR_TEST_MESH_N=60` linear), then a full
   canonical-command cluster with the backend flag, then a
   share-volume soak (the 12-bit share target's publish rate is the
   historical stressor), with `SHIP_LOGS=1` on for the out-of-band
   record.
3. **Default flip criteria** — soak green for a week of nightlies,
   interop with stock kubo peers (the droplet daemon) clean, and the
   tcp/0 fix shipped upstream. kubo stays available behind the
   inverse flag for one release cycle after the flip.

## Open upstream items (c-ipfs)

- `tcp/0` embedded-start segfault (blocker for dropping the port
  workaround; harmless in production configs, which use real ports).
- `nostr decrypt` CLI verb (lets `scripts/nostr-log-read.sh` drop its
  python/openssl oracle) — partially addressed: 0.4.9's rust CLI
  gained `dm send/recv` (`d3a173a`); evaluate switching the
  ship/read scripts to it.
- Gift-wrap DMs (their phase 2b) for the log-shipping channel.
- Droplet daemon currency: the syd1 daemon should track releases so
  the multimachine gate exercises current wire behavior (note the
  0.4.5 gossipsub verifier change rejecting pre-0.4.5 senders).

Landed from our ask list already: linux/aarch64 + sha256sum fallback
in `cipfs-sys/build.rs` (`1267e00`), relay behavior matrix +
relay-silence failure mode docs (`520d37e`), the config key-order fix
(`34c3baa`), rust CLI dm send/recv (`d3a173a`).
