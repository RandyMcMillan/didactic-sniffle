#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")" && pwd)"
cd "$ROOT"

CONF="$ROOT/bitcoin.conf"
DATADIR="$ROOT/data"
LOG="$ROOT/pool_server.log"

cleanup() {
    if [[ -n "${POOL_PID:-}" ]] && kill -0 "$POOL_PID" 2>/dev/null; then
        kill "$POOL_PID" 2>/dev/null || true
        wait "$POOL_PID" 2>/dev/null || true
    fi
}
trap cleanup EXIT INT TERM

if ! bitcoin-cli -conf="$CONF" -datadir="$DATADIR" getblockchaininfo >/dev/null 2>&1; then
    mkdir -p "$DATADIR"
    bitcoind -conf="$CONF" -datadir="$DATADIR" -daemon
    for _ in $(seq 1 30); do
        if bitcoin-cli -conf="$CONF" -datadir="$DATADIR" getblockchaininfo >/dev/null 2>&1; then
            break
        fi
        sleep 1
    done
fi

bitcoin-cli -conf="$CONF" -datadir="$DATADIR" createwallet "miner" >/dev/null 2>&1 || true
ADDR="$(bitcoin-cli -conf="$CONF" -datadir="$DATADIR" getnewaddress)"
HEIGHT="$(bitcoin-cli -conf="$CONF" -datadir="$DATADIR" getblockcount)"
if [[ "$HEIGHT" -lt 101 ]]; then
    bitcoin-cli -conf="$CONF" -datadir="$DATADIR" generatetoaddress "$((101 - HEIGHT))" "$ADDR" >/dev/null
fi

: > "$LOG"
cd "$ROOT/pleblottery"
cargo run --example pool_server >"$LOG" 2>&1 &
POOL_PID=$!
cd "$ROOT"

for _ in $(seq 1 300); do
    if grep -q "Downstream miners can connect" "$LOG"; then
        break
    fi
    if ! kill -0 "$POOL_PID" 2>/dev/null; then
        echo "pool_server exited unexpectedly:" >&2
        cat "$LOG" >&2
        exit 1
    fi
    sleep 1
done

if ! grep -q "Downstream miners can connect" "$LOG"; then
    echo "Timed out waiting for pool_server:" >&2
    cat "$LOG" >&2
    exit 1
fi

echo "Pool is live. Starting miner (Ctrl-C to stop)..."
cd "$ROOT/sv2-cpu-miner"
# Use one channel and a low CPU cap to reduce regtest's stale-share spam.
CPU_MINER__N_STANDARD_CHANNELS=1 \
CPU_MINER__CPU_USAGE_PERCENT=1 \
cargo run -- -c config.toml
