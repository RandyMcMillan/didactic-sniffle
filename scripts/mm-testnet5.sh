#!/bin/sh
# mm-testnet5.sh — multi-machine / multi-region gnostr-pool on testnet5
# (the MM battery's first executable leg; docs/CIPFS_MIGRATION.md).
#
# Drives: a REMOTE machine joins a RUNNING local testnet5 cluster as a
# pool miner (the orchestrator's --connect mode boots the remote's own
# chain node — syncing from the public seed via the 2026-12-10 fix —
# plus its miner node, hashrate sidecar and heartbeat, all on the
# chain-scoped topics). Then the script PROVES, never assumes:
#
#   1. connectedness — the remote's peer id appears in the local pool
#      node's swarm peers;
#   2. verified mining — the local verifier scores the REMOTE peer
#      (pool-1.hashrate.log "score for <remote-peer>"), i.e. the
#      remote's shares crossed the mesh and recomputed clean.
#
# Usage:
#   scripts/mm-testnet5.sh [user@host ...]     (default: git@192.168.1.75)
#
# Env:
#   MM_REMOTE_DIR   remote checkout path     (default: probe below)
#   MM_CHAIN        chain scope              (default: testnet5)
#   MM_BOOT=1       boot a local cluster first (default: attach to a
#                   running one — refuses when no local RPC answers)
#   MM_TIMEOUT      seconds to wait per assertion (default: 240; the
#                   remote syncs testnet5 before its miner starts)
#
# The M1 trap (c-ipfs AGENTS.md): its .bashrc banner breaks scp on
# non-interactive ssh — files stream via 'ssh cat >', never scp.
set -u
cd "$(dirname "$0")/.."

CHAIN="${MM_CHAIN:-testnet5}"
TIMEOUT="${MM_TIMEOUT:-240}"
REMOTES="$*"
[ -z "$REMOTES" ] && REMOTES="git@192.168.1.75"

say() { echo "mm: $*"; }
fail() { echo "mm: FAIL: $*" >&2; exit 1; }

# rpc <port> <method> — chain-node JSON-RPC (demo creds, loopback).
rpc() {
  curl -s -m 5 -u pleb:pleb -X POST "http://127.0.0.1:$1" \
    -H 'content-type: application/json' \
    -d "{\"method\":\"$2\",\"params\":[]}" \
  | sed -n 's/.*"result":\([^,}]*\).*/\1/p' | tr -d '"'
}

# --- phase 0: local cluster -------------------------------------------------
if [ "${MM_BOOT:-0}" = "1" ]; then
  pgrep -f gnostr-pool-orchestrator >/dev/null \
    && fail "a cluster is already running; MM_BOOT=1 wants a free slate"
  say "booting local cluster (--chain $CHAIN --pools 2 --miners 1 --dashboard)"
  ./target/debug/gnostr-pool-orchestrator \
    --chain "$CHAIN" --pools 2 --miners 1 --dashboard \
    > mm-local.log 2>&1 &
  LOCAL_PID=$!
  trap '[ -n "${LOCAL_PID:-}" ] && kill -INT "$LOCAL_PID" 2>/dev/null' EXIT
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
say "local chain height: $LOCAL_HEIGHT ($CHAIN)"

# The join address: the pool-1 node's LAN multiaddr (never loopback —
# the remote dials across the network).
PEER_ID=$(curl -s -m 5 -X POST http://127.0.0.1:5101/api/v0/id \
  | sed -n 's/.*"ID":"\([^"]*\)".*/\1/p')
[ -z "$PEER_ID" ] && fail "pool-1 API (5101) did not answer /id"
LAN_ADDR=$(curl -s -m 5 -X POST http://127.0.0.1:5101/api/v0/swarm/addrs \
  | python3 -c '
import json, sys
addrs = json.load(sys.stdin).get("Strings", [])
lan = [a for a in addrs if "/ip4/127." not in a and "/ip4/" in a
       and "/tcp/" in a]
print(lan[0] if lan else "")')
[ -z "$LAN_ADDR" ] && fail "pool-1 has no non-loopback listen address"
JOIN="$LAN_ADDR/p2p/$PEER_ID"
say "join address: $JOIN"

# --- per-remote phases -------------------------------------------------------
for REMOTE in $REMOTES; do
  say "--- $REMOTE ---"
  ssh -T -o ConnectTimeout=8 "$REMOTE" true 2>/dev/null \
    || fail "$REMOTE unreachable over ssh"

  # Checkout: MM_REMOTE_DIR wins; else probe the common homes.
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

  # Sync the remote to OUR HEAD (same commit under test) and build.
  # The sidecars are pre-built like smoke.sh does: their launchers
  # would otherwise compile them at RUNTIME and the first-boot
  # assertions would race cold cargo.
  HEAD_SHA=$(git rev-parse HEAD)
  say "syncing $REMOTE to $HEAD_SHA and building (this is the slow leg)"
  ssh -T "$REMOTE" "cd '$RDIR' \
    && git fetch origin master --quiet \
    && git checkout --quiet '$HEAD_SHA' \
    && git submodule update --init rbitcoin --quiet \
    && cargo build --bin gnostr-pool-orchestrator 2>&1 | tail -1 \
    && cargo build -q --bin gnostr-hashrate 2>&1 | tail -1 \
    && cargo build -q --bin gnostr-time-sync 2>&1 | tail -1 \
    && cargo build -q --bin cpu_miner_sv2 --manifest-path miner/Cargo.toml \
       2>&1 | tail -1" \
    || fail "remote build failed (toolchain? needs rust + Go >= 1.21 \
for the FFI; clone with --recursive or let the submodule line above \
fetch rbitcoin)"

  # Join: connect mode boots the remote's chain node (public-seed
  # sync) + miner node on the chain-scoped topics. stdin held open so
  # the remote process survives the ssh session ending.
  # Decentralized by default: the remote boots WITHOUT --connect and
  # the meshes merge over mDNS (every pool node sets
  # Discovery.MDNS.Enabled). MM_DIAL=1 uses the explicit dial — the
  # WAN/relay fallback, not the design.
  if [ "${MM_DIAL:-0}" = "1" ]; then
    say "joining by explicit dial (MM_DIAL=1): $JOIN"
    JOIN_ARG="--connect '$JOIN'"
  else
    say "joining by mesh-native discovery (mDNS, --join)"
    JOIN_ARG="--join"
  fi
  ssh -T "$REMOTE" "cd '$RDIR' \
    && pkill -f gnostr-pool-orchestrator 2>/dev/null; sleep 1; \
    nohup ./target/debug/gnostr-pool-orchestrator \
      $JOIN_ARG --chain $CHAIN \
      > mm-remote.log 2>&1 < /dev/null & echo started" >/dev/null

  # Assertion 1 — connectedness: the remote's peer id shows up in the
  # LOCAL pool node's swarm peers.
  say "waiting for the remote peer in the local swarm (budget ${TIMEOUT}s)"
  i=0; FOUND=""
  while [ "$i" -lt "$TIMEOUT" ]; do
    REMOTE_PEER=$(ssh -T "$REMOTE" \
      'curl -s -m 3 -X POST http://127.0.0.1:5101/api/v0/id' 2>/dev/null \
      | sed -n 's/.*"ID":"\([^"]*\)".*/\1/p' | tail -1)
    if [ -n "$REMOTE_PEER" ]; then
      FOUND=$(curl -s -m 5 -X POST \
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

  # Assertion 2 — verified mining: the local verifier scores the
  # remote peer (its shares crossed the mesh and recomputed clean).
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
    'pkill -INT -f gnostr-pool-orchestrator 2>/dev/null; true' >/dev/null
  say "--- $REMOTE PASS ---"
done

say "PASS — MM/MR $CHAIN run complete"
