#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")" && pwd)"
cd "$ROOT"

CONF="$ROOT/bitcoin.conf"
DATADIR="$ROOT/data"
LOG="$ROOT/pool_server.log"

# IPFS pool orchestration (Phase 0 of IPFS_DECENTRALIZED_MINING_POOL_PLAN.md).
# Two kubo daemons with separate repos: one for the pool coordinator, one for
# the miner. Non-default ports per AGENTS.md so a real node on the host is
# never disturbed. Set IPFS_POOL=0 to disable.
IPFS_POOL="${IPFS_POOL:-1}"
IPFS_BIN="$ROOT/../../cmd/ipfs/ipfs"
IPFS_HOME="$ROOT/ipfs"
POOL_IPFS_PATH="$IPFS_HOME/pool"
MINER_IPFS_PATH="$IPFS_HOME/miner"
# swarm / API / gateway ports (non-default)
POOL_SWARM_PORT=4101
MINER_SWARM_PORT=4102
POOL_API_PORT=5101
MINER_API_PORT=5102
POOL_GW_PORT=8181
MINER_GW_PORT=8182

cleanup() {
    if [[ -n "${POOL_PID:-}" ]] && kill -0 "$POOL_PID" 2>/dev/null; then
        kill "$POOL_PID" 2>/dev/null || true
        wait "$POOL_PID" 2>/dev/null || true
    fi
    # Shut down only the IPFS daemons we started.
    for pid in "${IPFS_POOL_PID:-}" "${IPFS_MINER_PID:-}" "${DASH_PID:-}"; do
        if [[ -n "$pid" ]] && kill -0 "$pid" 2>/dev/null; then
            kill "$pid" 2>/dev/null || true
            wait "$pid" 2>/dev/null || true
        fi
    done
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

# --- IPFS nodes (coordinator + miner) -------------------------------------

ipfs_node_init() {
    local path="$1" swarm_port="$2" api_port="$3" gw_port="$4"
    if [[ ! -d "$path" ]]; then
        IPFS_PATH="$path" "$IPFS_BIN" init >/dev/null
    fi
    IPFS_PATH="$path" "$IPFS_BIN" config --json Pubsub.Enabled true
    IPFS_PATH="$path" "$IPFS_BIN" config --json Bootstrap '[]'
    IPFS_PATH="$path" "$IPFS_BIN" config --json Routing.Type '"none"'
    IPFS_PATH="$path" "$IPFS_BIN" config --json Discovery.MDNS.Enabled true
    IPFS_PATH="$path" "$IPFS_BIN" config --json Addresses.Swarm \
        "[\"/ip4/127.0.0.1/tcp/$swarm_port\"]"
    IPFS_PATH="$path" "$IPFS_BIN" config Addresses.API "/ip4/127.0.0.1/tcp/$api_port"
    IPFS_PATH="$path" "$IPFS_BIN" config Addresses.Gateway "/ip4/127.0.0.1/tcp/$gw_port"
}

ipfs_node_wait() {
    local api_port="$1"
    for _ in $(seq 1 30); do
        if curl -sf -X POST "http://127.0.0.1:$api_port/api/v0/id" >/dev/null 2>&1; then
            return 0
        fi
        sleep 1
    done
    return 1
}

if [[ "$IPFS_POOL" == "1" ]]; then
    if [[ ! -x "$IPFS_BIN" ]]; then
        echo "warning: $IPFS_BIN not found (run 'make build' at the repo root);" >&2
        echo "         continuing without IPFS pool nodes." >&2
    else
        mkdir -p "$IPFS_HOME"
        ipfs_node_init "$POOL_IPFS_PATH" "$POOL_SWARM_PORT" "$POOL_API_PORT" "$POOL_GW_PORT"
        ipfs_node_init "$MINER_IPFS_PATH" "$MINER_SWARM_PORT" "$MINER_API_PORT" "$MINER_GW_PORT"

        IPFS_PATH="$POOL_IPFS_PATH" "$IPFS_BIN" daemon >"$POOL_IPFS_PATH.log" 2>&1 &
        IPFS_POOL_PID=$!
        IPFS_PATH="$MINER_IPFS_PATH" "$IPFS_BIN" daemon >"$MINER_IPFS_PATH.log" 2>&1 &
        IPFS_MINER_PID=$!

        if ! ipfs_node_wait "$POOL_API_PORT" || ! ipfs_node_wait "$MINER_API_PORT"; then
            echo "IPFS daemon failed to start; see $IPFS_HOME/*.log" >&2
            exit 1
        fi

        # Connect miner -> coordinator (mDNS also works, this is deterministic).
        POOL_PEER_ID="$(IPFS_PATH="$POOL_IPFS_PATH" "$IPFS_BIN" id -f='<id>')"
        IPFS_PATH="$MINER_IPFS_PATH" "$IPFS_BIN" swarm connect \
            "/ip4/127.0.0.1/tcp/$POOL_SWARM_PORT/p2p/$POOL_PEER_ID" >/dev/null

        echo "IPFS pool node:  peer $POOL_PEER_ID api http://127.0.0.1:$POOL_API_PORT"
        echo "IPFS miner node: api http://127.0.0.1:$MINER_API_PORT"

        # Pool dashboard (local miner + network views) on port 8199.
        # Set POOL_DASHBOARD=0 to skip.
        if [[ "${POOL_DASHBOARD:-1}" == "1" ]]; then
            POOL_DASHBOARD_REPO="$IPFS_HOME/dashboard" \
            POOL_COORDINATOR="/ip4/127.0.0.1/tcp/$POOL_SWARM_PORT/p2p/$POOL_PEER_ID" \
            cargo run --example pool_dashboard >"$IPFS_HOME/dashboard.log" 2>&1 &
            DASH_PID=$!
            echo "Pool dashboard: http://127.0.0.1:8199/dashboard/"
        fi
    fi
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
