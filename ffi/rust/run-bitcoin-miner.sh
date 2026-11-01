#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")" && pwd)"
cd "$ROOT"

CONF="$ROOT/bitcoin.conf"
DATADIR="$ROOT/data"
LOG="$ROOT/pool_server.log"

# --- args ------------------------------------------------------------------

POOLS=1
while [[ $# -gt 0 ]]; do
    case "$1" in
        --pools)
            POOLS="${2:?--pools requires an integer}"
            shift 2
            ;;
        *)
            echo "usage: $0 [--pools N]" >&2
            exit 1
            ;;
    esac
done
if ! [[ "$POOLS" =~ ^[0-9]+$ ]] || [[ "$POOLS" -lt 1 ]] || [[ "$POOLS" -gt 20 ]]; then
    echo "--pools must be an integer between 1 and 20" >&2
    exit 1
fi

# IPFS pool orchestration (Phase 0 of IPFS_DECENTRALIZED_MINING_POOL_PLAN.md).
# With --pools N, boots N independent kubo daemons (pool-1..pool-N) plus one
# miner node (miner-1), each with its own repo and non-default ports, all
# mesh-connected. Every pool node publishes a health heartbeat on
# ipfs-pool/control/v1 so the mesh is observable on the dashboard.
# Set IPFS_POOL=0 to disable the IPFS layer entirely.
IPFS_POOL="${IPFS_POOL:-1}"
IPFS_BIN="$ROOT/../../cmd/ipfs/ipfs"
IPFS_HOME="$ROOT/ipfs"

# Port layout (non-default per AGENTS.md):
#   pool-<i>:  swarm 4100+i, API 5100+i, gateway 8180+i
#   miner-1:   swarm 4201,   API 5201,   gateway 8281
#   dashboard: API 8199
POOL_SWARM_BASE=4100
POOL_API_BASE=5100
POOL_GW_BASE=8180
MINER_SWARM_PORT=4201
MINER_API_PORT=5201
MINER_GW_PORT=8281
DASHBOARD_PORT=8199

PIDS=()

cleanup() {
    if [[ -n "${POOL_PID:-}" ]] && kill -0 "$POOL_PID" 2>/dev/null; then
        kill "$POOL_PID" 2>/dev/null || true
        wait "$POOL_PID" 2>/dev/null || true
    fi
    # Shut down only the processes we started (IPFS daemons, heartbeats,
    # dashboard).
    for pid in "${PIDS[@]:-}"; do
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

# --- IPFS nodes ------------------------------------------------------------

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

# Health heartbeat on ipfs-pool/control/v1 (multibase base64url topic arg).
CONTROL_TOPIC_ENC="u$(printf 'ipfs-pool/control/v1' | base64 | tr '+/' '-_' | tr -d '=')"
heartbeat() {
    local pool_id="$1" api_port="$2" peer_id="$3"
    while true; do
        printf '{"type":"health","pool":"%s","peer":"%s","ts":%s}' \
            "$pool_id" "$peer_id" "$(date +%s)" | \
            curl -sf -X POST -F file=@- \
                "http://127.0.0.1:$api_port/api/v0/pubsub/pub?arg=$CONTROL_TOPIC_ENC" \
                >/dev/null 2>&1 || true
        sleep 5
    done
}

if [[ "$IPFS_POOL" == "1" ]]; then
    if [[ ! -x "$IPFS_BIN" ]]; then
        echo "warning: $IPFS_BIN not found (run 'make build' at the repo root);" >&2
        echo "         continuing without IPFS pool nodes." >&2
    else
        mkdir -p "$IPFS_HOME"

        NODE_IDS=()   # pool-1 .. pool-N, miner-1
        NODE_PORTS=() # API port per node, same order
        PEER_IDS=()

        for i in $(seq 1 "$POOLS"); do
            local_path="$IPFS_HOME/pool-$i"
            ipfs_node_init "$local_path" \
                "$((POOL_SWARM_BASE + i))" "$((POOL_API_BASE + i))" "$((POOL_GW_BASE + i))"
            IPFS_PATH="$local_path" "$IPFS_BIN" daemon >"$local_path.log" 2>&1 &
            PIDS+=($!)
            NODE_IDS+=("pool-$i")
            NODE_PORTS+=("$((POOL_API_BASE + i))")
        done

        miner_path="$IPFS_HOME/miner-1"
        ipfs_node_init "$miner_path" "$MINER_SWARM_PORT" "$MINER_API_PORT" "$MINER_GW_PORT"
        IPFS_PATH="$miner_path" "$IPFS_BIN" daemon >"$miner_path.log" 2>&1 &
        PIDS+=($!)
        NODE_IDS+=("miner-1")
        NODE_PORTS+=("$MINER_API_PORT")

        for port in "${NODE_PORTS[@]}"; do
            if ! ipfs_node_wait "$port"; then
                echo "IPFS daemon on port $port failed to start; see $IPFS_HOME/*.log" >&2
                exit 1
            fi
        done

        for idx in "${!NODE_IDS[@]}"; do
            PEER_IDS+=("$(curl -sf -X POST "http://127.0.0.1:${NODE_PORTS[$idx]}/api/v0/id" | \
                sed -n 's/.*"ID":"\([^"]*\)".*/\1/p')")
        done

        # Full-mesh connect: every node dials every other node.
        for idx in "${!NODE_IDS[@]}"; do
            for jdx in "${!NODE_IDS[@]}"; do
                [[ "$idx" == "$jdx" ]] && continue
                if [[ "${NODE_IDS[$jdx]}" == miner-1 ]]; then
                    target_port="$MINER_SWARM_PORT"
                else
                    target_port="$((POOL_SWARM_BASE + ${NODE_IDS[$jdx]#pool-}))"
                fi
                curl -sf -X POST "http://127.0.0.1:${NODE_PORTS[$idx]}/api/v0/swarm/connect?arg=/ip4/127.0.0.1/tcp/$target_port/p2p/${PEER_IDS[$jdx]}" \
                    >/dev/null 2>&1 || true
            done
        done

        # Subscribe every pool node to all four pool topics. Without this the
        # nodes only publish heartbeats and never join the GossipSub mesh, so
        # pubsub peers (and the dashboard mesh graph) would stay empty.
        TOPICS_ENC=()
        for t in shares templates blocks control; do
            TOPICS_ENC+=("u$(printf "ipfs-pool/%s/v1" "$t" | base64 | tr '+/' '-_' | tr -d '=')")
        done
        for port in "${NODE_PORTS[@]}"; do
            for te in "${TOPICS_ENC[@]}"; do
                curl -sf -N -X POST "http://127.0.0.1:$port/api/v0/pubsub/sub?arg=$te" \
                    >/dev/null 2>&1 &
                PIDS+=($!)
            done
        done

        # Health heartbeats make the mesh observable on the dashboard.
        for idx in "${!NODE_IDS[@]}"; do
            heartbeat "${NODE_IDS[$idx]}" "${NODE_PORTS[$idx]}" "${PEER_IDS[$idx]}" &
            PIDS+=($!)
        done

        echo "IPFS pool mesh up ($((POOLS + 1)) nodes):"
        for idx in "${!NODE_IDS[@]}"; do
            echo "  ${NODE_IDS[$idx]}: peer ${PEER_IDS[$idx]} api http://127.0.0.1:${NODE_PORTS[$idx]}"
        done

        # Pool dashboard (local miner + network views).
        # Set POOL_DASHBOARD=0 to skip.
        if [[ "${POOL_DASHBOARD:-1}" == "1" ]]; then
            # Build first, then exec the binary directly: with cargo run the
            # process we track is cargo, and killing it orphans the actual
            # node holding the repo lock.
            cargo build --example pool_dashboard >/dev/null 2>&1
            TARGET_DIR="$(cargo metadata --no-deps --format-version 1 | \
                sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')"
            DASH_BIN="$TARGET_DIR/debug/examples/pool_dashboard"
            if [[ ! -x "$DASH_BIN" ]]; then
                echo "warning: dashboard binary not built; skipping dashboard." >&2
            else
                POOL_DASHBOARD_REPO="$IPFS_HOME/dashboard" \
                POOL_DASHBOARD_PORT="$DASHBOARD_PORT" \
                "$DASH_BIN" >"$IPFS_HOME/dashboard.log" 2>&1 &
                PIDS+=($!)
                # Join the mesh via the dashboard node's own API, with
                # retries (more reliable than a one-shot connect at boot).
                # Connect to every pool node so the mesh graph shows the
                # full pool, not just the first hop.
                if ipfs_node_wait "$DASHBOARD_PORT"; then
                    for jdx in "${!NODE_IDS[@]}"; do
                        if [[ "${NODE_IDS[$jdx]}" == miner-1 ]]; then
                            target_port="$MINER_SWARM_PORT"
                        else
                            target_port="$((POOL_SWARM_BASE + ${NODE_IDS[$jdx]#pool-}))"
                        fi
                        for _ in 1 2 3; do
                            if curl -sf -X POST "http://127.0.0.1:$DASHBOARD_PORT/api/v0/swarm/connect?arg=/ip4/127.0.0.1/tcp/$target_port/p2p/${PEER_IDS[$jdx]}" \
                                >/dev/null 2>&1; then
                                break
                            fi
                            sleep 2
                        done
                    done
                fi
                echo "Pool dashboard: http://127.0.0.1:$DASHBOARD_PORT/dashboard/"
            fi
        fi
    fi
fi

# IPFS_MESH_ONLY=1 brings up only the IPFS mesh (+ dashboard) and idles —
# useful for demoing the pool mesh without bitcoind/mining.
if [[ "${IPFS_MESH_ONLY:-0}" == "1" ]]; then
    echo "IPFS_MESH_ONLY=1: mesh running, mining stack not started. Ctrl-C to stop."
    wait
    exit 0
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
