#!/bin/sh
# mm-signet.sh — multi-machine / multi-region gnostr-pool on a CUSTOM
# signet (challenge 51 by default): the MM battery's canonical leg
# (docs/CIPFS_MIGRATION.md) — the verified-quorum mint proven across
# machines.
#
# Unlike testnet5 (public seed), a custom signet is SEED-ISOLATED by
# design: the remote's chain node must peer with the LOCAL cluster's
# chain node. Two wires make that work:
#   local:  GNOSTR_CHAIN_LISTEN=0.0.0.0 opens the chain node's p2p
#           port to the LAN (rbitcoin binds loopback otherwise) —
#           MM_BOOT=1 sets it; attach mode VERIFIES it.
#   remote: GNOSTR_CHAIN_ADDNODE=<local-lan-ip>:<p2p-port> dials the
#           local chain node (the env is honored on every chain).
#
# Proofs, never assumptions:
#   1. connectedness — the remote peer id appears in the local swarm;
#   2. chain sync — the remote's height reaches the local height
#      (its chain node synced from OURS, not a public network);
#   3. verified mining — the local verifier scores the REMOTE peer.
#
# Usage:
#   scripts/mm-signet.sh [user@host ...]      (default: git@192.168.1.75)
#
# Env: MM_REMOTE_DIR, MM_TIMEOUT (default 300), MM_BOOT=1,
#      MM_LAN_ADDR (skip swarm/addrs autodetect), MM_DIAL=1,
#      SIGNET_CHALLENGE (default 51), SIGNET_BLOCK_TIME (default 1).
# The M1 trap: .bashrc noise breaks scp — files stream via ssh only.
set -u
cd "$(dirname "$0")/.."

CHALLENGE="${SIGNET_CHALLENGE:-51}"
BLOCK_TIME="${SIGNET_BLOCK_TIME:-1}"
TIMEOUT="${MM_TIMEOUT:-300}"
REMOTES="$*"
[ -z "$REMOTES" ] && REMOTES="git@192.168.1.75"

say() { echo "mm-signet: $*"; }
fail() { echo "mm-signet: FAIL: $*" >&2; exit 1; }

# Remote launchers ride backgrounded ssh sessions that must stay ALIVE
# for the whole leg (see the launch comment below); reap them on any
# exit path alongside the MM_BOOT cluster.
LAUNCH_SSH_PIDS=""
cleanup() {
  [ -n "${LOCAL_PID:-}" ] && kill -INT "$LOCAL_PID" 2>/dev/null
  for p in $LAUNCH_SSH_PIDS; do kill "$p" 2>/dev/null; done
  return 0
}
trap cleanup EXIT

rpc() {
  curl -q -s -m 5 -u pleb:pleb -X POST "http://127.0.0.1:$1" \
    -H 'content-type: application/json' \
    -d "{\"method\":\"$2\",\"params\":[]}" \
  | sed -n 's/.*"result":\([^,}]*\).*/\1/p' | tr -d '"'
}

# --- phase 0: local cluster -------------------------------------------------
if [ "${MM_BOOT:-0}" = "1" ]; then
  pgrep -f 'debug/gnostr-pool-orchestrator' >/dev/null \
    && fail "a cluster is already running; MM_BOOT=1 wants a free slate"
  say "booting local custom-signet cluster (challenge $CHALLENGE, \
${BLOCK_TIME}s blocks, LAN-listen on)"
  GNOSTR_CHAIN_LISTEN=0.0.0.0 \
  ./target/debug/gnostr-pool-orchestrator \
    --chain signet --signetchallenge "$CHALLENGE" \
    --signet-block-time "$BLOCK_TIME" \
    --pools 2 --miners 1 --dashboard \
    > mm-local.log 2>&1 &
  LOCAL_PID=$!
  i=0
  until grep -q "Pool is live" mm-local.log 2>/dev/null; do
    i=$((i + 1)); [ "$i" -gt 180 ] && fail "local boot never completed"
    sleep 1
  done
else
  [ "$(rpc 18443 getblockcount)" = "" ] \
    && fail "no local cluster (rpc 18443 silent) — start one or MM_BOOT=1"
  say "attaching to the running local cluster"
fi
LOCAL_HEIGHT=$(rpc 18443 getblockcount)
say "local chain height: $LOCAL_HEIGHT (custom signet $CHALLENGE)"

# Pool-1 identity + the LAN join address (never loopback). The kubo
# fork's swarm/addrs answers {"Addrs": {peer: [multiaddr...]}} — our
# own entry is keyed by PEER_ID. Wildcard binds expand to every
# interface (LAN, VPN tunnels, ...), so prefer the RFC1918 flavor a
# LAN peer can actually dial: 192.168 > 10 > 172 > anything else;
# MM_LAN_ADDR overrides for exotic topologies.
PEER_ID=$(curl -q -s -m 5 -X POST http://127.0.0.1:5101/api/v0/id \
  | sed -n 's/.*"ID":"\([^"]*\)".*/\1/p')
[ -z "$PEER_ID" ] && fail "pool-1 API (5101) did not answer /id"
LAN_ADDR="${MM_LAN_ADDR:-}"
if [ -z "$LAN_ADDR" ]; then
  LAN_ADDR=$(curl -q -s -m 5 -X POST \
    http://127.0.0.1:5101/api/v0/swarm/addrs \
  | python3 -c '
import json, sys
addrs = json.load(sys.stdin).get("Addrs", {}).get(sys.argv[1], [])
def rank(a):
    for i, p in enumerate(("/ip4/192.168.", "/ip4/10.", "/ip4/172.")):
        if p in a:
            return i
    return 3
lan = [a for a in addrs if "/ip4/127." not in a and "/ip4/" in a
       and "/tcp/" in a]
lan.sort(key=rank)
print(lan[0] if lan else "")' "$PEER_ID")
fi
[ -z "$LAN_ADDR" ] && fail "pool-1 has no non-loopback listen address"
JOIN="$LAN_ADDR/p2p/$PEER_ID"
LAN_IP=$(echo "$LAN_ADDR" | sed -n 's|.*/ip4/\([0-9.]*\)/.*|\1|p')
say "join address: $JOIN"

# The chain node's p2p port must answer on the LAN IP or the remote's
# seed-isolated chain node can never sync (attach mode: the operator
# must have set GNOSTR_CHAIN_LISTEN when the cluster booted).
if ! nc -z -G 3 "$LAN_IP" 38333 2>/dev/null; then
  fail "chain p2p 38333 not reachable on $LAN_IP — restart the cluster \
with GNOSTR_CHAIN_LISTEN=0.0.0.0 (or use MM_BOOT=1)"
fi
say "chain p2p reachable at $LAN_IP:38333"

# --- per-remote phases -------------------------------------------------------
for REMOTE in $REMOTES; do
  say "--- $REMOTE ---"
  ssh -T -o ConnectTimeout=8 "$REMOTE" true 2>/dev/null \
    || fail "$REMOTE unreachable over ssh"
  RDIR="${MM_REMOTE_DIR:-}"
  if [ -z "$RDIR" ]; then
    RDIR=$(ssh -T "$REMOTE" \
      'for d in ~/github/gnostr-pool ~/gnostr-pool ~/src/gnostr-pool; do
         [ -d "$d/.git" ] && { echo "$d"; break; }
       done' 2>/dev/null | tail -1)
  fi
  [ -z "$RDIR" ] && fail \
    "no gnostr-pool checkout on $REMOTE — clone one or set MM_REMOTE_DIR"
  say "remote checkout: $RDIR"

  HEAD_SHA=$(git rev-parse HEAD)
  say "syncing $REMOTE to $HEAD_SHA and building (slow leg)"
  # Unpushed local HEAD is not on origin: stream a thin bundle over ssh
  # (M1's .bashrc noise breaks scp; git fetch - is rejected by newer git,
  # so unpack stdin with git bundle unbundle -).
  ssh -T "$REMOTE" "cd '$RDIR' && git fetch origin master --quiet" \
    || fail "could not fetch origin master on $REMOTE"
  if ! ssh -T "$REMOTE" "cd '$RDIR' && git cat-file -e '$HEAD_SHA^{commit}'" \
      >/dev/null 2>&1; then
    say "HEAD $HEAD_SHA not on origin — streaming git bundle to $REMOTE"
    # Stage via a remote temp file: shell rc noise on some remotes reads
    # or corrupts stdin before `git bundle unbundle -` sees the header.
    BUNDLE_LOCAL=$(mktemp "${TMPDIR:-/tmp}/gnostr-mm-bundle.XXXXXX")
    BUNDLE_REMOTE="/tmp/gnostr-mm-sync-$$.bundle"
    git bundle create "$BUNDLE_LOCAL" HEAD --not origin/master \
      || { rm -f "$BUNDLE_LOCAL"; fail "could not create git bundle"; }
    ssh -T "$REMOTE" "cat > '$BUNDLE_REMOTE'" < "$BUNDLE_LOCAL" \
      && ssh -T "$REMOTE" "cd '$RDIR' && git bundle unbundle '$BUNDLE_REMOTE' >/dev/null; rc=\$?; rm -f '$BUNDLE_REMOTE'; exit \$rc"
    rc=$?
    rm -f "$BUNDLE_LOCAL"
    [ "$rc" -eq 0 ] || fail "git bundle transfer to $REMOTE failed"
  fi
  # The build logs to mm-build.log on the remote and its tail is
  # replayed here on failure — a `| tail` pipeline would mask cargo's
  # exit status (POSIX sh has no pipefail) and a dead build would only
  # surface 300s later as "remote peer never appeared".
  ssh -T "$REMOTE" "cd '$RDIR' \
    && git checkout --quiet '$HEAD_SHA' \
    && git submodule update --init --quiet rbitcoin \
    && { cargo build --bin gnostr-pool-orchestrator \
         && cargo build --bin gnostr-hashrate \
         && cargo build --bin gnostr-time-sync \
         && cargo build --bin cpu_miner_sv2 \
              --manifest-path miner/Cargo.toml; } \
        > mm-build.log 2>&1 \
    || { tail -12 mm-build.log; exit 1; }" \
    || fail "remote build failed (needs rust + Go >= 1.21 and disk \
space for the FFI; log: $RDIR/mm-build.log)"

  # Mesh discovery is decentralized by default (mDNS merges the
  # meshes — no --connect). The CHAIN layer is separate: a private
  # signet is seed-isolated, so the remote's chain node still needs
  # the source address (GNOSTR_CHAIN_ADDNODE); carrying chain addrs
  # in the mesh heartbeats is the decentralized follow-up.
  # --pool-endpoint points the remote's miner at OUR pool server and
  # anchor HTTP (both listen on all interfaces) — without it the
  # joiner's miner dials its own 127.0.0.1:3333, where nothing
  # listens, and the verified-mining proof can never fire.
  if [ "${MM_DIAL:-0}" = "1" ]; then
    say "joining by explicit dial (MM_DIAL=1): $JOIN"
    JOIN_ARG="--connect '$JOIN'"
  else
    say "joining by mesh-native discovery (mDNS, --join)"
    JOIN_ARG="--join"
  fi
  # LAUNCH PATTERN (hard-won, 2026-12-12): the orchestrator must NOT
  # be orphaned. A `nohup ... &` launch whose ssh session exits
  # immediately leaves a process tree whose outbound LAN dials all
  # fail EHOSTUNREACH — on macOS 15.5 AND 27.0, while the identical
  # binary under a LIVE ssh session dials fine (A/B reproduced on
  # both remotes; our pool never even saw the orphaned miner's SYNs).
  # So the launcher ssh stays CONNECTED for the whole leg, holding the
  # orchestrator in its remote foreground; the proof phases probe over
  # separate short-lived connections, and teardown pkills over one
  # more — the launcher then exits by itself.
  # --signet-block-time 0 on the remote: the local cluster is the SOLE
  # minter on the shared custom signet; a minting joiner forks the chain.
  ssh -T "$REMOTE" "cd '$RDIR' \
    && pkill -f 'debug/gnostr-pool-orchestrator' 2>/dev/null; sleep 1; \
    GNOSTR_CHAIN_ADDNODE='$LAN_IP:38333' \
    ./target/debug/gnostr-pool-orchestrator \
      $JOIN_ARG --chain signet \
      --signetchallenge $CHALLENGE \
      --signet-block-time 0 \
      --pool-endpoint '$LAN_IP' \
      > mm-remote.log 2>&1" < /dev/null &
  LAUNCH_SSH_PIDS="$LAUNCH_SSH_PIDS $!"

  # 1 — connectedness. The remote's kubo API is 5201 for a --join
  # node (single mesh node), 5101 when the remote boots a full
  # cluster — probe both.
  say "waiting for the remote peer in the local swarm (budget ${TIMEOUT}s)"
  i=0; FOUND=0; REMOTE_PEER=""
  while [ "$i" -lt "$TIMEOUT" ]; do
    REMOTE_PEER=$(ssh -T "$REMOTE" \
      'for p in 5201 5101; do
         r=$(curl -q -s -m 3 -X POST http://127.0.0.1:$p/api/v0/id)
         [ -n "$r" ] && { echo "$r"; break; }
       done' 2>/dev/null \
      | sed -n 's/.*"ID":"\([^"]*\)".*/\1/p' | tail -1)
    if [ -n "$REMOTE_PEER" ]; then
      FOUND=$(curl -q -s -m 5 -X POST \
        http://127.0.0.1:5101/api/v0/swarm/peers 2>/dev/null \
        | grep -c "$REMOTE_PEER")
      [ "$FOUND" -gt 0 ] && break
    fi
    i=$((i + 5)); sleep 5
  done
  [ -z "$REMOTE_PEER" ] && fail "remote node never came up (no /id)"
  [ "$FOUND" = "0" ] && fail \
    "remote peer $REMOTE_PEER never appeared in the local swarm"
  say "CONNECTED: remote peer $REMOTE_PEER in the local swarm"

  # 2 — chain sync from OUR node.
  say "waiting for the remote chain to reach height $LOCAL_HEIGHT"
  i=0
  while [ "$i" -lt "$TIMEOUT" ]; do
    RH=$(ssh -T "$REMOTE" \
      'curl -q -s -m 3 -u pleb:pleb -X POST http://127.0.0.1:18443 \
       -H "content-type: application/json" \
       -d "{\"method\":\"getblockcount\",\"params\":[]}"' 2>/dev/null \
      | sed -n 's/.*"result":\([0-9]*\).*/\1/p' | tail -1)
    [ -n "$RH" ] && [ "$RH" -ge "$LOCAL_HEIGHT" ] && break
    i=$((i + 5)); sleep 5
  done
  [ -z "$RH" ] || [ "$RH" -lt "$LOCAL_HEIGHT" ] && fail \
    "remote chain stuck at ${RH:-0} — the seed-isolated sync never ran"
  # Height alone can pass while the two nodes sit on FORKS (rbitcoin's
  # >288-block hopeless-fork drop deadlocks catch-up). Prove both nodes
  # agree on the block hash at a common height (full hash, never elided).
  COMMON_H=$LOCAL_HEIGHT
  LH_HASH=$(curl -q -s -m 5 -u pleb:pleb -X POST http://127.0.0.1:18443 \
    -H 'content-type: application/json' \
    -d "{\"method\":\"getblockhash\",\"params\":[$COMMON_H]}" \
    | sed -n 's/.*"result":\([^,}]*\).*/\1/p' | tr -d '"')
  RH_HASH=$(ssh -T "$REMOTE" "curl -q -s -m 5 -u pleb:pleb -X POST http://127.0.0.1:18443 \
    -H 'content-type: application/json' \
    -d '{\"method\":\"getblockhash\",\"params\":[$COMMON_H]}'" 2>/dev/null \
    | sed -n 's/.*"result":\([^,}]*\).*/\1/p' | tr -d '"' | tail -1)
  if [ -z "$LH_HASH" ] || [ "$LH_HASH" != "$RH_HASH" ]; then
    fail "CHAIN FORK at height $COMMON_H: local ${LH_HASH:-none} != remote ${RH_HASH:-none} (stale joiner signet state?)"
  fi
  say "CHAIN SYNCED: remote height $RH >= $LOCAL_HEIGHT, block $COMMON_H = $LH_HASH on both"

  # 3 — verified mining across the mesh.
  say "waiting for the verifier to score the remote (budget ${TIMEOUT}s)"
  i=0
  until grep -q "score for $REMOTE_PEER" \
      .gnostr/pool/.ipfs/pool-1.hashrate.log 2>/dev/null; do
    i=$((i + 5)); [ "$i" -ge "$TIMEOUT" ] && fail \
      "verifier never scored $REMOTE_PEER — shares did not cross"
    sleep 5
  done
  SCORE=$(grep "score for $REMOTE_PEER" \
    .gnostr/pool/.ipfs/pool-1.hashrate.log | tail -1)
  say "MINING VERIFIED: $SCORE"

  say "teardown: stopping the remote orchestrator"
  ssh -T "$REMOTE" \
    'pkill -INT -f "debug/gnostr-pool-orchestrator" 2>/dev/null; true' >/dev/null
  say "--- $REMOTE PASS ---"
done

say "PASS — MM/MR custom-signet run complete"
