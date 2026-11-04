#!/bin/sh
# clean.sh — stop leftover demo processes. Only matches this checkout's
# binaries and datadirs. Does NOT wipe chain/wallet/mesh state; for a full
# reset use `cargo run -- --clean`.
set -u
cd "$(dirname "$0")/.."
ROOT=$(pwd)

kill_pat() {
  pids=$(pgrep -f "$1" 2>/dev/null || true)
  [ -z "$pids" ] && return 0
  echo "stopping: $1 (pids: $(echo "$pids" | tr '\n' ' '))"
  echo "$pids" | xargs kill 2>/dev/null || true
}

kill_pat 'gnostr-pool'
kill_pat 'examples/pool_server'
kill_pat 'cpu_miner_sv2'
kill_pat "rbitcoin-node.*--datadir $ROOT/data"
kill_pat "bitcoind.*-datadir=$ROOT/data-wallet"
kill_pat 'bitcoin-qt.*-datadir=.*data-qt'

sleep 1
if pgrep -f 'rbitcoin-node|examples/pool_server|cpu_miner_sv2' >/dev/null 2>&1; then
  echo "note: some processes are still alive — check scripts/status.sh"
else
  echo "all demo processes stopped."
fi
