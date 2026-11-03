#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")" && pwd)"
cd "$ROOT"

CONF="$ROOT/bitcoin.conf"
DATADIR="$ROOT/data"
LOG="$ROOT/pool_server.log"

# Main node network/ports — passed to bitcoind explicitly on the command
# line (a conf could be edited; the CLI wins and is visible in ps). The conf
# may still override via port=/rpcport=.
BTC_P2P_PORT="$(sed -n 's/^port=\([0-9]*\).*/\1/p' "$CONF" | head -1)"
BTC_P2P_PORT="${BTC_P2P_PORT:-18444}"
BTC_RPC_PORT="$(sed -n 's/^rpcport=\([0-9]*\).*/\1/p' "$CONF" | head -1)"
BTC_RPC_PORT="${BTC_RPC_PORT:-18443}"

# --- args ------------------------------------------------------------------

POOLS=1
POOLS_GIVEN=0
CONNECT_TO=""
GAPS_SPEC=""
MINERS_TOTAL=1
NONCE_START=0
NO_MINE=0
TX_SPAM=0
GUI=0
PUBLIC=0
CLEAN=0
DASHBOARD=0
CPU_PERCENT=1
DELAY=""
MIXED=0
while [[ $# -gt 0 ]]; do
    case "$1" in
        --chain)
            CHAIN="${2:?--chain requires chain type main, regtest,signet,testnet4 etc}"
            shift 2
            ;;
        --pools)
            POOLS="${2:?--pools requires an integer}"
            POOLS_GIVEN=1
            shift 2
            ;;
        --connect)
            CONNECT_TO="${2:?--connect requires a peer multiaddr or peer ID}"
            shift 2
            ;;
        --gaps)
            GAPS_SPEC="${2:?--gaps requires 'example' or start-end,start-end,...}"
            shift 2
            ;;
        --miners)
            MINERS_TOTAL="${2:?--miners requires an integer}"
            shift 2
            ;;
        --tx-spam)
            TX_SPAM="${2:?--tx-spam requires seconds between transactions}"
            shift 2
            ;;
        --delay)
            DELAY="${2:?--delay requires a value like 250, 250ms or 2s}"
            shift 2
            ;;
        --mixed)
            MIXED=1
            shift
            ;;
        --gui)
            GUI=1
            shift
            ;;
        --public)
            PUBLIC=1
            shift
            ;;
        --clean)
            CLEAN=1
            shift
            ;;
        --dashboard)
            DASHBOARD=1
            shift
            ;;
        --cpu-percent)
            CPU_PERCENT="${2:?--cpu-percent requires an integer between 1 and 100}"
            shift 2
            ;;
        --no-mine)
            NO_MINE=1
            shift
            ;;
        --nonce-start)
            NONCE_START="${2:?--nonce-start requires an integer}"
            NONCE_START_GIVEN=1
            shift 2
            ;;
        *)
            echo "usage: $0 [--pools N] [--connect <peer multiaddr | peer ID>] [--gaps <example|start-end,...>] [--miners N] [--mixed] [--nonce-start K] [--tx-spam SECS] [--delay <ms|Ns>] [--cpu-percent 1-100] [--gui] [--public] [--clean] [--dashboard] [--no-mine]" >&2
            exit 1
            ;;
    esac
done
if ! [[ "$POOLS" =~ ^[0-9]+$ ]] || [[ "$POOLS" -lt 1 ]] || [[ "$POOLS" -gt 20 ]]; then
    echo "--pools must be an integer between 1 and 20" >&2
    exit 1
fi
if ! [[ "$MINERS_TOTAL" =~ ^[0-9]+$ ]] || [[ "$MINERS_TOTAL" -lt 1 ]]; then
    echo "--miners must be a positive integer" >&2
    exit 1
fi
if ! [[ "$CPU_PERCENT" =~ ^[0-9]+$ ]] || [[ "$CPU_PERCENT" -lt 1 ]] || [[ "$CPU_PERCENT" -gt 100 ]]; then
    echo "--cpu-percent must be an integer between 1 and 100" >&2
    exit 1
fi
if [[ "${NONCE_START_GIVEN:-0}" == "1" ]] &&
    { ! [[ "$NONCE_START" =~ ^[0-9]+$ ]] || [[ "$NONCE_START" -ge 4294967296 ]]; }; then
    echo "--nonce-start must be an integer between 0 and 2^32-1" >&2
    exit 1
fi
# Decimal seconds allowed (e.g. 0.2) — on regtest the pool mines several
# blocks per second, so sub-second intervals are what actually builds a
# visible mempool backlog. 0 (the default) disables the filler.
if [[ "$TX_SPAM" != "0" ]] && ! [[ "$TX_SPAM" =~ ^[0-9]+(\.[0-9]+)?$ ]]; then
    echo "--tx-spam must be a positive number of seconds" >&2
    exit 1
fi

# --connect with a full multiaddr (/ip4/<host>/tcp/<port>/p2p/<peer id>) is
# also persisted as the node's bootstrap list + static relay BEFORE any
# daemon starts, so the remote pool is re-dialed automatically on every
# restart and NATed members can hold a circuit-relay reservation on it.
# A bare peer ID keeps the old behavior: resolved on loopback after start.
P2P_BOOTSTRAP="[]"
if [[ -n "$CONNECT_TO" ]]; then
    if [[ "$CONNECT_TO" == /* ]]; then
        P2P_BOOTSTRAP="[\"$CONNECT_TO\"]"
    elif [[ "$CONNECT_TO" == *"/p2p/"* ]]; then
        P2P_BOOTSTRAP="[\"/$CONNECT_TO\"]"
    fi
fi

# --delay accepts a bare millisecond count, a 250ms form, or (fractional)
# seconds; normalize to milliseconds for CPU_MINER__HASH_DELAY_MS.
DELAY_MS=""
if [[ -n "$DELAY" ]]; then
    if [[ "$DELAY" =~ ^([0-9]+)(ms)?$ ]]; then
        DELAY_MS="${BASH_REMATCH[1]}"
    elif [[ "$DELAY" =~ ^([0-9]+(\.[0-9]+)?)s$ ]]; then
        DELAY_MS="$(awk -v s="${BASH_REMATCH[1]}" 'BEGIN{printf "%d", s*1000}')"
    else
        echo "error: invalid --delay '$DELAY' (want e.g. 250, 250ms or 2s)" >&2
        exit 1
    fi
fi

# --mixed (cluster mode) splits the run's miners into two classes: even
# positions hash the full 32-bit nonce range, odd positions hash only the
# --gaps ranges (defaulting to the 'example' preset when --gaps is absent).
if [[ "$MIXED" == "1" ]]; then
    if [[ "$MINERS_TOTAL" -lt 2 ]]; then
        echo "--mixed requires --miners 2 or more" >&2
        exit 1
    fi
    [[ -z "$GAPS_SPEC" ]] && GAPS_SPEC="example"
fi

# gaps_to_toml <spec>: echo the TOML array for nonce_gaps. The spec is either
# the preset name 'example' or comma-separated half-open start-end ranges.
gaps_to_toml() {
    local spec="$1" pair s e out=""
    if [[ "$spec" == example ]]; then
        spec="1500000000-2000000000,2500000000-3000000000,3500000000-4000000000"
    fi
    IFS=',' read -ra pairs <<< "$spec"
    for pair in "${pairs[@]}"; do
        s="${pair%-*}"; e="${pair#*-}"
        if ! [[ "$s" =~ ^[0-9]+$ && "$e" =~ ^[0-9]+$ ]] || (( s >= e || e > 4294967295 )); then
            echo "error: invalid --gaps range '$pair' (want start-end, start < end <= 2^32-1)" >&2
            exit 1
        fi
        out+="[$s, $e], "
    done
    echo "[${out%, }]"
}

# Fail fast on a malformed --gaps before booting anything.
GAPS_TOML=""
if [[ -n "$GAPS_SPEC" ]]; then
    GAPS_TOML="$(gaps_to_toml "$GAPS_SPEC")"
fi

# IPFS pool orchestration (Phase 0 of GNOSTR_POOL_PLAN.md).
#
# Modes:
#   --pools N              boot a cluster of N pool nodes + --miners N miner
#                          nodes (default 1), full-mesh connected. Headless by
#                          default (terminal logging only); --dashboard also
#                          serves the pool dashboard on port 8199.
#   --connect <peer>       boot a single miner node that joins a running
#                          mesh through that peer only, then mines on the
#                          pool with its own nonce partition (--no-mine to
#                          skip mining). Accepts a bare peer ID (loopback
#                          meshes) or a full multiaddr for a REMOTE pool:
#                            --connect /ip4/<pool-host>/tcp/4101/p2p/<peer-id>
#                          A multiaddr is also persisted as the bootstrap +
#                          static-relay peer, so the mesh is re-joined on
#                          every restart and libp2p hole punching (DCUtR,
#                          with the pool node as circuit relay) can upgrade
#                          relayed links to direct ones through NATs.
#
# Cross-machine peering: all nodes listen on 0.0.0.0 (TCP + QUIC) with hole
# punching and circuit-relay v2 enabled; API/Gateway stay on loopback. The
# pool side needs its swarm port reachable (port-forward or public IP) — a
# fully NATed pool host still requires a relay both sides can reach.
#   --pools N --connect P  boot a cluster of N pools + N miners and branch
#                          it onto a running mesh through peer P.
#
# Nonce-space flags (wherever a CPU miner runs):
#   --gaps <example|start-end,start-end,...>
#                          limit this run's CPU miner(s) to the given half-open
#                          nonce ranges, e.g. --gaps 0-1000000000,2000000000-3000000000
#                          (--gaps example picks three 0.5G demo windows).
#   --miners N             cluster mode: start N miner nodes + N CPU miners;
#                          the miner at position j gets nonce_start = j and
#                          nonce_stride = N, so they partition the (possibly
#                          gap-limited) nonce space instead of duplicating
#                          each other's hashes. --connect mode: declare N
#                          cooperating miners in the mesh; this run's miner
#                          takes slot <its claimed miner index> - 1.
#   --mixed                (cluster mode, needs --miners >= 2) run a mixed
#                          fleet: even-positioned miners hash the full nonce
#                          range, odd-positioned miners hash only the --gaps
#                          ranges (default: the 'example' preset). Each class
#                          partitions its own space by class position/size.
#   --nonce-start K        base of the derived nonce starts: a miner at
#                          (class) position p uses K + p.
#
# Demo traffic:
#   --tx-spam SECS         (regtest only) self-send 0.001 BTC from the miner
#                          wallet to a fresh address every SECS seconds, so
#                          pool templates carry real transactions. Sub-second
#                          values (e.g. 0.2) build a visible mempool backlog.
#   --delay <ms|Ns>        fixed delay between hash attempts (bare number or
#                          250ms = milliseconds, 2s = seconds). On regtest
#                          roughly every other hash is a valid block, so
#                          e.g. --delay 1s keeps the chain under the height-4950
#                          subsidy cliff instead of burning through it.
#   --cpu-percent 1-100    CPU usage cap (duty cycle) for each CPU miner
#                          (default 1 — keeps regtest runs light; raise it to
#                          actually burn CPU).
#   --gui                  the regtest node itself runs as the Bitcoin Qt GUI
#                          (bitcoin-gui-qml build by default; override with
#                          BITCOIN_QT_BIN) instead of headless bitcoind, on
#                          this repo's datadir (ffi/rust/data) — the GUI shows
#                          the same chain, mempool and "miner" wallet the pool
#                          mines into, and pool rewards land in that wallet.
#                          If a headless bitcoind already holds the datadir,
#                          the script stops it and relaunches it as the GUI.
#                          Part of the run: it shuts down when this script
#                          exits, like the dashboard.
#   --public               join the broader IPFS network: default bootstrap
#                          peers + public DHT, and every node runs a discovery
#                          sidecar that re-provides the pool's rendezvous CID
#                          (the CID of the bare protocol string, e.g.
#                          "gnostr-pool/v1") every 5 minutes and connects out
#                          to the other providers — gnostr-pool nodes anywhere
#                          on the public network find each other without mDNS
#                          or a shared bootstrap list. Without --public the
#                          mesh stays private (LAN mDNS / explicit --connect).
#   --clean                (regtest only) full reset before boot: stop the
#                          chain node, pool server, miners and IPFS daemons,
#                          then wipe the regtest chain + wallets, the mesh
#                          repos (peer IDs change!), the TP chains and the
#                          logs. Refuses to touch a non-regtest node.
#   --dashboard            serve the pool dashboard on http://127.0.0.1:8199
#                          (off by default — runs are headless, terminal
#                          logging only). POOL_DASHBOARD=0 forces it off even
#                          with the flag.
#
# Concurrent runs coexist: indices (and therefore ports and node names) are
# claimed dynamically — a new run takes the lowest free pool-<i>/miner-<n>
# indices instead of colliding with a running mesh. Orphaned daemons from
# dead runs are reaped via pidfiles; daemons owned by a live run are never
# touched.
#
# Every node publishes a health heartbeat on gnostr-pool/control/v1 so the
# mesh is observable on the dashboard.
# Set IPFS_POOL=0 to disable the IPFS layer entirely.
IPFS_POOL="${IPFS_POOL:-1}"
IPFS_BIN="$ROOT/../../cmd/ipfs/ipfs"
IPFS_HOME="$ROOT/ipfs"

# Port layout (non-default per AGENTS.md):
#   pool-<i>:  swarm 4100+i, API 5100+i, gateway 8180+i   (i = 1..60)
#   miner-<n>: swarm 4200+n, API 5200+n, gateway 8280+n   (n = 1..99)
#   dashboard: API 8199
POOL_SWARM_BASE=4100
POOL_API_BASE=5100
POOL_GW_BASE=8180
MINER_SWARM_BASE=4200
MINER_API_BASE=5200
MINER_GW_BASE=8280
POOL_MAX_INDEX=60
MINER_MAX_INDEX=99
DASHBOARD_PORT=8199
KUBO_ORIGIN="http://127.0.0.1:$DASHBOARD_PORT"

# Pool wire identity — generated from the gnostr-pool crate's Cargo build
# metadata. The crate's build.rs compiles the same two Cargo.toml keys into
# the Rust side (topic prefix = package name, agent suffix = name with
# '-' -> '/' + protocol version), so shell and Rust can never drift:
#   gnostr-pool/Cargo.toml  [package] name = "gnostr-pool"
#                           [package.metadata.pool] protocol = "v1"
POOL_TOML="$ROOT/gnostr-pool/Cargo.toml"
GNOSTR_PKG_NAME="$(sed -n 's/^name = "\([^"]*\)"$/\1/p' "$POOL_TOML" 2>/dev/null | head -1)"
POOL_PROTOCOL="$(sed -n '/^\[package\.metadata\.pool\]/,/^\[/ s/^protocol = "\([^"]*\)"$/\1/p' "$POOL_TOML" 2>/dev/null | head -1)"
GNOSTR_PKG_NAME="${GNOSTR_PKG_NAME:-gnostr-pool}"
POOL_PROTOCOL="${POOL_PROTOCOL:-v1}"

# Default pool protocol namespace (<prefix>/<version>), reported in every
# heartbeat so the dashboard can detect which protocol the mesh speaks.
PROTO_ID="$GNOSTR_PKG_NAME/$POOL_PROTOCOL"

# AgentVersion suffix identifying pool nodes: they announce themselves as
# kubo/<ver>[/<commit>]/gnostr/pool/v1 on /api/v0/id and libp2p identify.
# Uses kubo's supported Version.AgentSuffix knob — the "kubo/" prefix stays
# because the transport still is kubo (kubo tooling keys on that prefix).
AGENT_SUFFIX="${GNOSTR_PKG_NAME//-//}/$POOL_PROTOCOL"

PIDS=()
PIDFILES=()
CLAIMED_LOCKS=()
GENERATED_CONFS=()
MINER_NAMES=()
MINER_APIS=()

port_in_use() {
    netstat -an -p tcp 2>/dev/null | grep -qE "127\.0\.0\.1\.$1 .*LISTEN"
}

# claim_index <pool|miner>: echo the lowest index whose swarm and API ports
# are both free and which is not in CLAIM_SKIP (indices that already failed
# to start in this run, e.g. a repo lock held by a still-booting daemon).
# Reusing an existing repo dir is fine (and keeps peer IDs stable across
# restarts); only the ports must be free.
CLAIM_SKIP=""
claim_index() {
    local kind="$1" i max swarm api
    if [[ "$kind" == pool ]]; then max=$POOL_MAX_INDEX; else max=$MINER_MAX_INDEX; fi
    for ((i = 1; i <= max; i++)); do
        case " $CLAIM_SKIP " in
            *" $kind-$i "*) continue ;;
        esac
        if [[ "$kind" == pool ]]; then
            swarm=$((POOL_SWARM_BASE + i)); api=$((POOL_API_BASE + i))
        else
            swarm=$((MINER_SWARM_BASE + i)); api=$((MINER_API_BASE + i))
        fi
        if ! port_in_use "$swarm" && ! port_in_use "$api"; then
            echo "$i"
            return 0
        fi
    done
    return 1
}

# Reap daemons from dead runs. Every daemon this script starts records
# $IPFS_HOME/<name>.pid (line 1: daemon pid, line 2: owning script pid).
# A live owner means another run is actively using that node — never
# touched. A dead owner means the daemon is an orphan — kill it.
reap_orphans() {
    local f dpid opid
    for f in "$IPFS_HOME"/*.pid; do
        [[ -e "$f" ]] || continue
        dpid=""; opid=""
        { read -r dpid; read -r opid; } < "$f" || true
        if [[ -n "$opid" ]] && kill -0 "$opid" 2>/dev/null; then
            continue
        fi
        if [[ -n "$dpid" ]] && kill -0 "$dpid" 2>/dev/null; then
            kill "$dpid" 2>/dev/null || true
        fi
        rm -f "$f"
    done
}

cleanup() {
    if [[ -n "${POOL_PID:-}" ]] && kill -0 "$POOL_PID" 2>/dev/null; then
        kill "$POOL_PID" 2>/dev/null || true
        wait "$POOL_PID" 2>/dev/null || true
    fi
    # Shut down only the processes we started (IPFS daemons, heartbeats,
    # subscriptions, dashboard).
    for pid in "${PIDS[@]:-}"; do
        if [[ -n "$pid" ]] && kill -0 "$pid" 2>/dev/null; then
            kill "$pid" 2>/dev/null || true
            wait "$pid" 2>/dev/null || true
        fi
    done
    for f in "${PIDFILES[@]:-}"; do
        [[ -n "$f" ]] && rm -f "$f"
    done
    for c in "${CLAIMED_LOCKS[@]:-}"; do
        [[ -n "$c" ]] && rm -rf "$IPFS_HOME/.claims/$c"
    done
    for f in "${GENERATED_CONFS[@]:-}"; do
        [[ -n "$f" ]] && rm -f "$f"
    done
    [[ -n "${POOL_GENERATED_CONF:-}" ]] && rm -f "$POOL_GENERATED_CONF"
    [[ -n "${TP_ADDR_FILE:-}" ]] && rm -f "$TP_ADDR_FILE"
}
trap cleanup EXIT INT TERM

# The chain node: headless bitcoind, or bitcoin-qt when --gui is given. Both
# serve the same RPC on $BTC_RPC_PORT, so everything below (wallet bootstrap,
# tx-spam, mempool feed, pool) is identical either way. Network, datadir and
# ports are always explicit on the command line (CLI wins over the conf) so
# the node can never boot onto the wrong chain/ports/datadir.
QT_BIN="${BITCOIN_QT_BIN:-$(command -v bitcoin-qt || true)}"
if [[ "$GUI" == "1" && ( -z "$QT_BIN" || ! -x "$QT_BIN" ) ]]; then
    echo "warning: bitcoin-qt not found${BITCOIN_QT_BIN:+ at $BITCOIN_QT_BIN}" >&2
    echo "         set BITCOIN_QT_BIN to your build's bitcoin-qt path; running headless." >&2
    GUI=0
fi

launch_node() {
    if [[ "$GUI" == "1" ]]; then
        "$QT_BIN" -datadir="$DATADIR" -conf="$CONF" \
            -port="$BTC_P2P_PORT" -rpcport="$BTC_RPC_PORT" \
            >"$ROOT/qt-node.log" 2>&1 &
        QT_PID=$!
        PIDS+=("$QT_PID")
        echo "bitcoin-qt launching: -datadir=$DATADIR -port=$BTC_P2P_PORT -rpcport=$BTC_RPC_PORT"
    else
        bitcoind -regtest -datadir="$DATADIR" -conf="$CONF" \
            -port="$BTC_P2P_PORT" -rpcport="$BTC_RPC_PORT" -daemon
        echo "bitcoind launching: -regtest -datadir=$DATADIR -port=$BTC_P2P_PORT -rpcport=$BTC_RPC_PORT"
    fi
}

node_rpc_up() {
    bitcoin-cli -conf="$CONF" -datadir="$DATADIR" getblockchaininfo >/dev/null 2>&1
}

wait_for_node() {
    for _ in $(seq 1 90); do
        node_rpc_up && return 0
        if [[ "$GUI" == "1" ]] &&
            { ! kill -0 "${QT_PID:-0}" 2>/dev/null ||
              grep -q '^Error:' "$ROOT/qt-node.log" 2>/dev/null; }; then
            return 1
        fi
        sleep 1
    done
    return 1
}

launch_node_with_fallback() {
    launch_node
    if wait_for_node; then
        return 0
    fi
    if [[ "$GUI" == "1" ]]; then
        echo "warning: bitcoin-qt failed to start; falling back to headless bitcoind." >&2
        echo "         Qt output: $ROOT/qt-node.log" >&2
        kill "$QT_PID" 2>/dev/null || true
        wait "$QT_PID" 2>/dev/null || true
        GUI=0
        launch_node
        wait_for_node
        return
    fi
    return 1
}

# Is the running node our GUI (bitcoin-qt on this datadir) or a headless
# bitcoind? Match on the datadir arg so a GUI on some other datadir doesn't
# count.
gui_owns_datadir() {
    pgrep -f "bitcoin-qt.*-datadir=$DATADIR" >/dev/null 2>&1
}

# --- --clean: full regtest reset --------------------------------------------
# Wipe everything this script family creates so the boot that follows is a
# fresh slate: the regtest chain + wallets, the IPFS mesh repos (peer IDs
# change!), the TP side chains, leftover pool/miner processes and the logs.
# Regtest only — refuse to touch a node running any other chain.
if [[ "$CLEAN" == "1" ]]; then
    echo "--clean: resetting chain, mesh state and logs..."
    # Stop sibling runs of this script first — they own the miners, pool
    # server and daemons we are about to kill, and a live owner would keep
    # racing the reset. (Match the script name, exclude ourselves.)
    for spid in $(pgrep -f 'run-bitcoin-miner\.sh' 2>/dev/null || true); do
        [[ "$spid" == "$$" ]] && continue
        echo "--clean: stopping sibling run-bitcoin-miner.sh pid $spid"
        kill "$spid" 2>/dev/null || true
    done
    # Leftover pool processes and IPFS daemons from previous runs. The
    # pidfile daemons are ours by definition; --clean kills them regardless
    # of whether their owning script is still alive.
    pkill -f 'examples/pool_server' 2>/dev/null || true
    pkill -f 'cpu_miner_sv2' 2>/dev/null || true
    pkill -f 'template-provider/.bitcoin-' 2>/dev/null || true
    if [[ -d "$IPFS_HOME" ]]; then
        for f in "$IPFS_HOME"/*.pid; do
            [[ -e "$f" ]] || continue
            dpid=""
            read -r dpid < "$f" || true
            [[ -n "$dpid" ]] && kill "$dpid" 2>/dev/null || true
        done
        sleep 1
    fi
    # Stop the chain node (RPC stop works for bitcoind and bitcoin-qt
    # alike), but only once we know it mines regtest — never wipe a real
    # chain's datadir. Waits are bounded: if the node will not stop
    # politely, escalate to SIGTERM, then SIGKILL.
    if node_rpc_up; then
        CLEAN_CHAIN="$(bitcoin-cli -conf="$CONF" -datadir="$DATADIR" getblockchaininfo 2>/dev/null | \
            sed -n 's/.*"chain": *"\([^"]*\)".*/\1/p')"
        if [[ "$CLEAN_CHAIN" != "regtest" ]]; then
            echo "error: --clean refused: the running node is on chain '${CLEAN_CHAIN:-unknown}'." >&2
            exit 1
        fi
        echo "--clean: stopping the chain node..."
        bitcoin-cli -conf="$CONF" -datadir="$DATADIR" stop >/dev/null 2>&1 || true
        for _ in $(seq 1 60); do node_rpc_up || break; sleep 1; done
    fi
    node_gone() {
        ! pgrep -f "bitcoind.*-datadir=$DATADIR" >/dev/null 2>&1 && ! gui_owns_datadir
    }
    for _ in $(seq 1 30); do node_gone && break; sleep 1; done
    if ! node_gone; then
        echo "--clean: node still running; sending SIGTERM..."
        pkill -f "bitcoind.*-datadir=$DATADIR" 2>/dev/null || true
        pkill -f "bitcoin-qt.*-datadir=$DATADIR" 2>/dev/null || true
        for _ in $(seq 1 15); do node_gone && break; sleep 1; done
    fi
    if ! node_gone; then
        echo "--clean: node ignored SIGTERM; sending SIGKILL..."
        pkill -9 -f "bitcoind.*-datadir=$DATADIR" 2>/dev/null || true
        pkill -9 -f "bitcoin-qt.*-datadir=$DATADIR" 2>/dev/null || true
        for _ in $(seq 1 10); do node_gone && break; sleep 1; done
    fi
    rm -rf "$DATADIR/regtest" "$IPFS_HOME" "$ROOT"/pleblottery/template-provider/.bitcoin-*
    rm -f "$LOG" "$ROOT/qt-node.log" "$ROOT"/.tp-address.*
    echo "--clean: wiped $DATADIR/regtest, $IPFS_HOME, TP chains and logs."
fi

if ! node_rpc_up; then
    mkdir -p "$DATADIR"
    launch_node_with_fallback ||
        echo "warning: node RPC did not come up in 90s" >&2
elif [[ "$GUI" == "1" ]] && ! gui_owns_datadir; then
    # A headless bitcoind holds the datadir; swap it for the GUI so the GUI
    # shows the pool's chain and wallet (two processes can never share one
    # datadir, and the user asked for the GUI on ffi/rust/data).
    echo "headless bitcoind is running on $DATADIR — restarting it as the GUI node..."
    bitcoin-cli -conf="$CONF" -datadir="$DATADIR" stop >/dev/null 2>&1 || true
    for _ in $(seq 1 60); do node_rpc_up || break; sleep 1; done
    while pgrep -f "bitcoind.*-datadir=$DATADIR" >/dev/null 2>&1; do sleep 1; done
    launch_node_with_fallback ||
        echo "warning: node RPC did not come up in 90s" >&2
fi

# Detect the network from the node itself (main, test, testnet4, signet,
# regtest) instead of assuming regtest. Reported in every heartbeat so the
# dashboard shows which chain the pool mines on.
CHAIN="$(bitcoin-cli -conf="$CONF" -datadir="$DATADIR" getblockchaininfo | \
    sed -n 's/.*"chain": *"\([^"]*\)".*/\1/p')"
CHAIN="${CHAIN:-unknown}"
echo "Bitcoin node chain: $CHAIN"

# The block bootstrap (deterministic HD wallet + generatetoaddress to mature
# coinbases) only makes sense on regtest — on any other chain there is
# nothing to generate, so leave the node's wallet alone.
#
# The wallet is deterministic: the well-known BIP39 test mnemonic
#   abandon abandon abandon abandon abandon abandon abandon abandon
#   abandon abandon abandon abandon abandon abandon abandon abandon
#   abandon abandon abandon abandon abandon abandon abandon art
# BIP32 root key below, BIP44 account m/44'/1'/0'. Hardcoded so every run on
# every machine pays the same keys — demo/test only, never real funds.
HD_WALLET="miner-hd"
HD_ROOT_XPRV="tprv8hJX9z3mbffPbh5VZC3GpSP7sDdY7c7NDP4UbPVzph1wbPMMzPxaDbqGF8WxszWdyJFGGamtL4ZFJmcNcw9BiKz7igFuDzh2RM41u5prwUq"

# hd_desc <body>: resolve the descriptor checksum through the node.
hd_desc() {
    bitcoin-cli -conf="$CONF" -datadir="$DATADIR" getdescriptorinfo "$1" 2>/dev/null | \
        sed -n 's/.*"descriptor": *"\([^"]*\)".*/\1/p'
}

if [[ "$CHAIN" == "regtest" ]]; then
    # Create the descriptor wallet the first time, load it on later runs.
    # If neither works, skip the bootstrap instead of dying — mining still
    # works, just without fresh blocks.
    if bitcoin-cli -conf="$CONF" -datadir="$DATADIR" \
        createwallet "$HD_WALLET" false false "" false true true >/dev/null 2>&1; then
        # Fresh wallet: import the BIP44 receive/change chains as active
        # descriptors, legacy pkh (the m/n… test-vector addresses) and
        # bech32 wpkh (the bcrt1… pool payout addresses). timestamp 0
        # rescans the chain so existing coinbases to these keys are found.
        D1="$(hd_desc "pkh($HD_ROOT_XPRV/44h/1h/0h/0/*)")"
        D2="$(hd_desc "pkh($HD_ROOT_XPRV/44h/1h/0h/1/*)")"
        D3="$(hd_desc "wpkh($HD_ROOT_XPRV/44h/1h/0h/0/*)")"
        D4="$(hd_desc "wpkh($HD_ROOT_XPRV/44h/1h/0h/1/*)")"
        if [[ -n "$D1" && -n "$D2" && -n "$D3" && -n "$D4" ]]; then
            bitcoin-cli -conf="$CONF" -datadir="$DATADIR" -rpcwallet="$HD_WALLET" \
                importdescriptors '[
                  {"desc":"'"$D1"'","timestamp":0,"active":true,"internal":false,"range":[0,999]},
                  {"desc":"'"$D2"'","timestamp":0,"active":true,"internal":true,"range":[0,999]},
                  {"desc":"'"$D3"'","timestamp":0,"active":true,"internal":false,"range":[0,999]},
                  {"desc":"'"$D4"'","timestamp":0,"active":true,"internal":true,"range":[0,999]}
                ]' >/dev/null 2>&1 || true
            echo "deterministic HD wallet '$HD_WALLET' created from hardcoded BIP39 test mnemonic"
        else
            echo "warning: getdescriptorinfo failed; HD descriptors not imported" >&2
        fi
    else
        bitcoin-cli -conf="$CONF" -datadir="$DATADIR" loadwallet "$HD_WALLET" >/dev/null 2>&1 || true
    fi
    ADDR="$(bitcoin-cli -conf="$CONF" -datadir="$DATADIR" -rpcwallet="$HD_WALLET" \
        getnewaddress "" bech32 2>/dev/null || true)"
    HEIGHT="$(bitcoin-cli -conf="$CONF" -datadir="$DATADIR" getblockcount)"
    if [[ -n "$ADDR" ]] && [[ "$HEIGHT" -lt 101 ]]; then
        bitcoin-cli -conf="$CONF" -datadir="$DATADIR" generatetoaddress "$((101 - HEIGHT))" "$ADDR" >/dev/null
    elif [[ -z "$ADDR" ]]; then
        echo "warning: no regtest wallet available; skipping block bootstrap" >&2
    fi
    # Regtest halves every 150 blocks, and the 50 BTC subsidy shifts to zero
    # at halving 33 (height 4950) — a long-lived demo chain then pays 0 BTC
    # coinbases. Warn instead of silently mining worthless blocks.
    if [[ "$HEIGHT" -ge 4950 ]]; then
        echo "warning: regtest chain is at height $HEIGHT — the block subsidy has" >&2
        echo "         halved to 0 BTC (halving every 150 blocks), so pool coinbases" >&2
        echo "         pay nothing. For visible rewards, reset the chain:" >&2
        echo "           stop this script and bitcoind, then remove" >&2
        echo "           $DATADIR/regtest/{blocks,chainstate}" >&2
    fi
fi

# Optional mempool filler (--tx-spam N): self-send 0.001 BTC to a fresh
# wallet address every N seconds so pool templates carry real transactions
# and fee revenue. Regtest-only; self-sends keep the wallet funded (only
# fees are burned). Note the pool mines several regtest blocks per second,
# so the mempool drains almost instantly unless N is sub-second.
if [[ "$TX_SPAM" != "0" && "$CHAIN" == "regtest" ]]; then
    (
        while true; do
            A="$(bitcoin-cli -conf="$CONF" -datadir="$DATADIR" -rpcwallet="$HD_WALLET" \
                getnewaddress 2>/dev/null)" && \
                bitcoin-cli -conf="$CONF" -datadir="$DATADIR" -rpcwallet="$HD_WALLET" \
                    sendtoaddress "$A" 0.001 >/dev/null 2>&1 || true
            sleep "$TX_SPAM"
        done
    ) &
    PIDS+=($!)
    echo "mempool filler: self-sending 0.001 BTC every ${TX_SPAM}s"
fi

# --- IPFS nodes ------------------------------------------------------------

ipfs_node_init() {
    local path="$1" swarm_port="$2" api_port="$3" gw_port="$4"
    if [[ ! -d "$path" ]]; then
        IPFS_PATH="$path" "$IPFS_BIN" init >/dev/null
    fi
    # Self-repair: an interrupted init/write can leave blocks/ without the
    # flatfs SHARDING marker, which makes every subsequent command fail with
    # "directory missing SHARDING file".
    if [[ -d "$path/blocks" && ! -f "$path/blocks/SHARDING" ]]; then
        printf '/repo/flatfs/shard/v1/next-to-last/2\n' > "$path/blocks/SHARDING"
    fi
    IPFS_PATH="$path" "$IPFS_BIN" config --json Pubsub.Enabled true
    if [[ "$PUBLIC" == "1" ]]; then
        # Join the broader IPFS network: default bootstrap peers + the
        # public DHT. The pool rendezvous CID (discovery_sidecar) is only
        # resolvable while these nodes route on the public DHT.
        # ('default' is positional in this fork — no --default flag.)
        IPFS_PATH="$path" "$IPFS_BIN" bootstrap add default >/dev/null
        IPFS_PATH="$path" "$IPFS_BIN" config Routing.Type dht
        if [[ -n "${P2P_BOOTSTRAP:-}" && "$P2P_BOOTSTRAP" != "[]" ]]; then
            # A remote --connect target joins the bootstrap list too.
            local baddr
            baddr="$(printf '%s' "$P2P_BOOTSTRAP" | sed -n 's/^\["\(.*\)"\]$/\1/p')"
            [[ -n "$baddr" ]] && IPFS_PATH="$path" "$IPFS_BIN" bootstrap add "$baddr" >/dev/null || true
        fi
    else
        # Bootstrap defaults to empty (pure LAN mode via mDNS); a remote
        # --connect target is persisted here so the mesh survives restarts.
        IPFS_PATH="$path" "$IPFS_BIN" config --json Bootstrap "${P2P_BOOTSTRAP:-[]}"
        IPFS_PATH="$path" "$IPFS_BIN" config --json Routing.Type '"none"'
    fi
    IPFS_PATH="$path" "$IPFS_BIN" config --json Discovery.MDNS.Enabled true
    # Hole punching stack (libp2p DCUtR): every pool node doubles as a
    # circuit-relay-v2 service so NATed members can hold a reservation on
    # it, and every node runs the relay client + AutoNAT so a relayed
    # connection upgrades to a direct one. The bootstrap peers double as
    # the static relays.
    IPFS_PATH="$path" "$IPFS_BIN" config --json Swarm.EnableHolePunching true
    IPFS_PATH="$path" "$IPFS_BIN" config --json Swarm.RelayClient.Enabled true
    IPFS_PATH="$path" "$IPFS_BIN" config --json Swarm.RelayService.Enabled true
    if [[ -n "${P2P_BOOTSTRAP:-}" && "$P2P_BOOTSTRAP" != "[]" ]]; then
        IPFS_PATH="$path" "$IPFS_BIN" config --json \
            Swarm.RelayClient.StaticRelays "$P2P_BOOTSTRAP"
    fi
    # Identify as a pool node on /api/v0/id and libp2p identify.
    IPFS_PATH="$path" "$IPFS_BIN" config Version.AgentSuffix "$AGENT_SUFFIX"
    # Allow the dashboard page (origin http://127.0.0.1:8199) to query this
    # node's API cross-origin, so the network view can walk the mesh and
    # draw the real peer-to-peer topology.
    IPFS_PATH="$path" "$IPFS_BIN" config --json \
        API.HTTPHeaders.Access-Control-Allow-Origin '["*"]'
    # Listen on all interfaces, TCP + QUIC: loopback-only swarm addresses
    # made cross-machine peering impossible — a remote pool could never be
    # dialed, and hole punching needs a non-loopback listener to upgrade
    # to. API and Gateway stay on loopback.
    IPFS_PATH="$path" "$IPFS_BIN" config --json Addresses.Swarm \
        "[\"/ip4/0.0.0.0/tcp/$swarm_port\", \"/ip4/0.0.0.0/udp/$swarm_port/quic-v1\"]"
    IPFS_PATH="$path" "$IPFS_BIN" config Addresses.API "/ip4/127.0.0.1/tcp/$api_port"
    IPFS_PATH="$path" "$IPFS_BIN" config Addresses.Gateway "/ip4/127.0.0.1/tcp/$gw_port"
}

ipfs_node_wait() {
    local api_port="$1"
    for _ in $(seq 1 30); do
        if curl -sf -X POST -H "Origin: $KUBO_ORIGIN" \
            "http://127.0.0.1:$api_port/api/v0/id" >/dev/null 2>&1; then
            return 0
        fi
        sleep 1
    done
    return 1
}

# start_node <name> <swarm> <api> <gw>: init the repo (unless present),
# launch the daemon, and record its pidfile for orphan reaping.
start_node() {
    local name="$1" path="$IPFS_HOME/$1" swarm="$2" api="$3" gw="$4" dpid
    ipfs_node_init "$path" "$swarm" "$api" "$gw"
    IPFS_PATH="$path" "$IPFS_BIN" daemon >"$path.log" 2>&1 &
    dpid=$!
    PIDS+=("$dpid")
    printf '%s\n%s\n' "$dpid" "$$" > "$IPFS_HOME/$name.pid"
    PIDFILES+=("$IPFS_HOME/$name.pid")
}

# claim_lock <name>: atomic cross-run lock via mkdir; steals the lock when
# its owner pid is dead. Held for the run's lifetime so a concurrent run
# can't claim an index whose daemon has not bound its ports yet.
claim_lock() {
    local d="$IPFS_HOME/.claims/$1" opid=""
    mkdir -p "$IPFS_HOME/.claims"
    if mkdir "$d" 2>/dev/null; then
        echo $$ > "$d/owner"
        return 0
    fi
    [[ -f "$d/owner" ]] && read -r opid < "$d/owner"
    if [[ -n "$opid" ]] && ! kill -0 "$opid" 2>/dev/null; then
        rm -rf "$d"
        if mkdir "$d" 2>/dev/null; then
            echo $$ > "$d/owner"
            return 0
        fi
    fi
    return 1
}

# claim_and_start <pool|miner>: claim the next workable index and start the
# node, retrying past indices whose daemons fail to come up (a repo lock can
# be held by a still-booting daemon from another run whose ports are not
# bound yet). Echoes "<name> <api> <swarm>" on success.
claim_and_start() {
    local kind="$1" base_swarm base_api base_gw i name api
    if [[ "$kind" == pool ]]; then
        base_swarm=$POOL_SWARM_BASE; base_api=$POOL_API_BASE; base_gw=$POOL_GW_BASE
    else
        base_swarm=$MINER_SWARM_BASE; base_api=$MINER_API_BASE; base_gw=$MINER_GW_BASE
    fi
    for _ in $(seq 1 10); do
        i="$(claim_index "$kind")" || return 1
        CLAIM_SKIP="$CLAIM_SKIP $kind-$i"
        name="$kind-$i"
        claim_lock "$name" || continue
        api=$((base_api + i))
        start_node "$name" "$((base_swarm + i))" "$api" "$((base_gw + i))"
        if ipfs_node_wait "$api"; then
            CLAIMED_LOCKS+=("$name")
            echo "$name $api $((base_swarm + i))"
            return 0
        fi
        rm -rf "$IPFS_HOME/.claims/$name"
        echo "$name failed to start (repo lock or port race); trying next index" >&2
    done
    return 1
}

# Health heartbeat on gnostr-pool/control/v1 (multibase base64url topic arg).
# Miner nodes additionally publish their nonce partition and share count,
# which the script sidecars maintain:
#   $IPFS_HOME/<name>.nonce  — JSON fragment: ,"nonce":{"start":K,...}
#   $IPFS_HOME/<name>.shares — integer, incremented per submitted share
#   $IPFS_HOME/<name>.hashrate — JSON fragment: ,"hashrate":N (H/s, measured)
#   $IPFS_HOME/<name>.clock  — JSON object from the BFT time-sync sidecar
CONTROL_TOPIC_ENC="u$(printf '%s' "$GNOSTR_PKG_NAME/control/$POOL_PROTOCOL" | base64 | tr '+/' '-_' | tr -d '=')"
heartbeat() {
    local pool_id="$1" api_port="$2" peer_id="$3"
    local nonce_file="$IPFS_HOME/$pool_id.nonce"
    local share_file="$IPFS_HOME/$pool_id.shares"
    local clock_file="$IPFS_HOME/$pool_id.clock"
    local hr_file="$IPFS_HOME/$pool_id.hashrate"
    local extra shares clock
    while true; do
        extra=""
        [[ -f "$nonce_file" ]] && extra="$(cat "$nonce_file")"
        [[ -f "$hr_file" ]] && extra="$extra$(cat "$hr_file")"
        if [[ -f "$share_file" ]]; then
            shares="$(cat "$share_file" 2>/dev/null)"
            [[ "$shares" =~ ^[0-9]+$ ]] || shares=0
            extra="$extra,\"shares\":$shares"
        fi
        if [[ -f "$clock_file" ]]; then
            clock="$(cat "$clock_file" 2>/dev/null)"
            [[ -n "$clock" ]] && extra="$extra,\"clock\":$clock"
        fi
        printf '{"type":"health","pool":"%s","peer":"%s","proto":"%s","chain":"%s","ts":%s%s}' \
            "$pool_id" "$peer_id" "$PROTO_ID" "$CHAIN" "$(date +%s)" "$extra" | \
            curl -sf -X POST -H "Origin: $KUBO_ORIGIN" -F file=@- \
                "http://127.0.0.1:$api_port/api/v0/pubsub/pub?arg=$CONTROL_TOPIC_ENC" \
                >/dev/null 2>&1 || true
        sleep 5
    done
}

# BFT time sync (docs/BFT_TIME.md): the bft_time_sync example subscribes to
# the control topic through this node's API, turns peer heartbeats into clock
# estimates, runs the Marzullo consensus (f=1, quorum 2f+1), and writes the
# clock state to $IPFS_HOME/<name>.clock for the heartbeat to embed.
TIME_SYNC_BIN=""
start_time_sync() {
    local pool_id="$1" api_port="$2" peer_id="$3"
    if [[ -z "$TIME_SYNC_BIN" ]]; then
        (cd "$ROOT" && cargo build --example bft_time_sync >/dev/null 2>&1)
        local target_dir
        target_dir="$(cd "$ROOT" && cargo metadata --no-deps --format-version 1 2>/dev/null | \
            sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')"
        TIME_SYNC_BIN="${target_dir:-$ROOT/target}/debug/examples/bft_time_sync"
        if [[ ! -x "$TIME_SYNC_BIN" ]]; then
            echo "warning: bft_time_sync not built; nodes run on system time." >&2
            TIME_SYNC_BIN="unavailable"
            return 0
        fi
    fi
    [[ "$TIME_SYNC_BIN" == "unavailable" ]] && return 0
    "$TIME_SYNC_BIN" --api "$api_port" --name "$pool_id" --peer "$peer_id" \
        --clock-file "$IPFS_HOME/$pool_id.clock" \
        >"$IPFS_HOME/$pool_id.clock.log" 2>&1 &
    PIDS+=($!)
}

# Mempool feed on gnostr-pool/mempool/v1 for the dashboard's mempool tab:
# every 2s publish getmempoolinfo stats plus the 40 newest mempool txs
# (txid, vsize, fee, time) so the tab can animate arrivals and block drains.
# Requires jq; publishes through the given node's API. Works on any chain.
MEMPOOL_TOPIC_ENC="u$(printf '%s' "$GNOSTR_PKG_NAME/mempool/$POOL_PROTOCOL" | base64 | tr '+/' '-_' | tr -d '=')"
start_mempool_feed() {
    local api_port="$1"
    if ! command -v jq >/dev/null 2>&1; then
        echo "warning: jq not found; mempool feed disabled (dashboard mempool tab stays empty)." >&2
        return 0
    fi
    (
        while true; do
            INFO="$(bitcoin-cli -conf="$CONF" -datadir="$DATADIR" getmempoolinfo 2>/dev/null)" || {
                sleep 5; continue;
            }
            TXS="$(bitcoin-cli -conf="$CONF" -datadir="$DATADIR" getrawmempool true 2>/dev/null | \
                jq -c '[to_entries | sort_by(.value.time) | reverse | .[0:40][] |
                        {txid: .key, vsize: .value.vsize, fee: .value.fees.base, time: .value.time}]' \
                2>/dev/null)" || TXS="[]"
            HEIGHT_NOW="$(bitcoin-cli -conf="$CONF" -datadir="$DATADIR" getblockcount 2>/dev/null)" \
                || HEIGHT_NOW=0
            jq -cn --argjson info "$INFO" --argjson txs "${TXS:-[]}" \
                --argjson height "${HEIGHT_NOW:-0}" --argjson ts "$(date +%s)" \
                '{type:"mempool", height:$height, size:$info.size, bytes:$info.bytes,
                  usage:$info.usage, total_fee:$info.total_fee, min_fee:$info.mempoolminfee,
                  txs:$txs, ts:$ts}' | \
                curl -sf -X POST -H "Origin: $KUBO_ORIGIN" -F file=@- \
                    "http://127.0.0.1:$api_port/api/v0/pubsub/pub?arg=$MEMPOOL_TOPIC_ENC" \
                    >/dev/null 2>&1 || true
            sleep 2
        done
    ) &
    PIDS+=($!)
    echo "mempool feed: publishing $GNOSTR_PKG_NAME/mempool/$POOL_PROTOCOL every 2s"
}

subscribe_pool_topics() {
    local api_port="$1"
    local t te
    for t in shares templates blocks control mempool; do
        te="u$(printf '%s' "$GNOSTR_PKG_NAME/$t/$POOL_PROTOCOL" | base64 | tr '+/' '-_' | tr -d '=')"
        curl -sf -N -X POST -H "Origin: $KUBO_ORIGIN" \
            "http://127.0.0.1:$api_port/api/v0/pubsub/sub?arg=$te" \
            >/dev/null 2>&1 &
        PIDS+=($!)
    done
}

# discovery_sidecar <repo_path> <api_port>: (--public mode) make the pool
# discoverable on the broader IPFS network. PubSub topics are not announced
# in the DHT, so the well-known anchor is a rendezvous CID — the CID of the
# bare protocol string ("gnostr-pool/v1", derived from the crate's Cargo
# metadata). Every node re-provides that CID every 5 minutes and connects
# out to the other providers it finds; gossipsub takes it from there.
discovery_sidecar() {
    local path="$1" api_port="$2" cid peer
    cid="$(printf '%s' "$PROTO_ID" | IPFS_PATH="$path" "$IPFS_BIN" add -q --only-hash 2>/dev/null)" || true
    if [[ -z "${cid:-}" ]]; then
        echo "warning: could not compute the rendezvous CID; public discovery off" >&2
        return 0
    fi
    echo "public discovery: rendezvous $cid ($PROTO_ID) on $path"
    while true; do
        curl -sf -X POST -H "Origin: $KUBO_ORIGIN" \
            "http://127.0.0.1:$api_port/api/v0/routing/provide?arg=$cid" >/dev/null 2>&1 || true
        curl -sf -X POST -H "Origin: $KUBO_ORIGIN" \
            "http://127.0.0.1:$api_port/api/v0/routing/findprovs?arg=$cid&num-providers=20" 2>/dev/null | \
            grep -o '"ID":"[^"]*"' | cut -d'"' -f4 | \
            while read -r peer; do
                curl -sf -X POST -H "Origin: $KUBO_ORIGIN" \
                    "http://127.0.0.1:$api_port/api/v0/swarm/connect?arg=/p2p/$peer" \
                    >/dev/null 2>&1 || true
            done
        sleep 300
    done
}

# connect_node <api_port> <multiaddr>: swarm/connect with retries.
connect_node() {
    local api="$1" addr="$2"
    for _ in 1 2 3; do
        if curl -sf -X POST -H "Origin: $KUBO_ORIGIN" \
            "http://127.0.0.1:$api/api/v0/swarm/connect?arg=$addr" \
            >/dev/null 2>&1; then
            return 0
        fi
        sleep 2
    done
    return 1
}

# resolve_target <api_port> <peer arg>: echo a dialable multiaddr for the
# peer. Accepts a full multiaddr (/ip4/127.0.0.1/tcp/4101/p2p/<peer-id>), a
# bare multiaddr without the leading slash, or a bare peer ID (probes the
# loopback pool/miner swarm ports, which also connects the probing node).
resolve_target() {
    local api="$1" target="$2" p cand
    if [[ "$target" == /* ]]; then
        echo "$target"
        return 0
    fi
    if [[ "$target" == *"/p2p/"* ]]; then
        echo "/$target"
        return 0
    fi
    echo "resolving peer ID $target on loopback ports..." >&2
    for p in $(seq $((POOL_SWARM_BASE + 1)) $((POOL_SWARM_BASE + POOL_MAX_INDEX))) \
             $(seq $((MINER_SWARM_BASE + 1)) $((MINER_SWARM_BASE + MINER_MAX_INDEX))); do
        cand="/ip4/127.0.0.1/tcp/$p/p2p/$target"
        if curl -sf -X POST -H "Origin: $KUBO_ORIGIN" \
            "http://127.0.0.1:$api/api/v0/swarm/connect?arg=$cand" \
            >/dev/null 2>&1; then
            echo "$cand"
            return 0
        fi
    done
    return 1
}

# The pleblottery pool's sv2 endpoint, from the miner example config.
POOL_ADDR="$(sed -n 's/^server_addr = "\([^"]*\)".*/\1/p' \
    "$ROOT/sv2-cpu-miner/config.toml" | head -1)"
POOL_ADDR="${POOL_ADDR:-127.0.0.1:3333}"
POOL_HOST="${POOL_ADDR%:*}"
POOL_PORT="${POOL_ADDR##*:}"

# wait_for_pool: block until the pool accepts sv2 connections (it is started
# by a cluster-mode run, which may still be compiling it).
wait_for_pool() {
    local i
    for i in $(seq 1 90); do
        if (exec 3<>"/dev/tcp/$POOL_HOST/$POOL_PORT") 2>/dev/null; then
            exec 3>&- 3<&-
            return 0
        fi
        sleep 1
    done
    return 1
}

# start_cpu_miner <node-name> <api-port> <nonce-start> <nonce-stride> <gaps-toml|"">:
# run the sv2 CPU miner with the given nonce partition (gaps via a generated
# config file, since nonce_gaps has no env override). Publishes the partition
# and a live share count via the heartbeat sidecar files, so the dashboard
# can show each miner's nonce window; api-port points the share gossip at
# this node's Kubo RPC. Log lines are prefixed with the miner name so
# concurrent miners stay readable in one output stream.
start_cpu_miner() {
    local m_name="$1" m_api="$2" m_start="$3" m_stride="$4" m_gaps="$5"
    cd "$ROOT/sv2-cpu-miner"
    # One channel per miner; the CPU cap comes from --cpu-percent (default 1)
    # to reduce regtest's stale-share spam.
    local miner_env=(
        CPU_MINER__N_STANDARD_CHANNELS=1
        CPU_MINER__CPU_USAGE_PERCENT="$CPU_PERCENT"
        CPU_MINER__NONCE_START="$m_start"
        CPU_MINER__NONCE_STRIDE="$m_stride"
        CPU_MINER__IPFS_API="127.0.0.1:$m_api"
        CPU_MINER__MINER_ID="$m_name"
    )
    [[ -n "$DELAY_MS" ]] && miner_env+=("CPU_MINER__HASH_DELAY_MS=$DELAY_MS")
    local conf="$ROOT/sv2-cpu-miner/config.toml"
    if [[ -n "$m_gaps" ]]; then
        local gconf="$ROOT/sv2-cpu-miner/.generated-config.$$.$m_name.toml"
        GENERATED_CONFS+=("$gconf")
        cp "$conf" "$gconf"
        printf '\nnonce_gaps = %s\n' "$m_gaps" >> "$gconf"
        conf="$gconf"
    fi
    # Heartbeat sidecars (gaps TOML like [[a, b], ...] is also valid JSON).
    local nonce_file="$IPFS_HOME/$m_name.nonce"
    local share_file="$IPFS_HOME/$m_name.shares"
    local hr_file="$IPFS_HOME/$m_name.hashrate"
    printf ',"nonce":{"start":%s,"stride":%s,"gaps":%s}' \
        "$m_start" "$m_stride" "${m_gaps:-null}" > "$nonce_file"
    : > "$share_file"
    rm -f "$hr_file"
    echo "[$m_name] CPU miner nonce partition: start $m_start stride $m_stride${m_gaps:+ gaps $m_gaps}"
    env "${miner_env[@]}" cargo run -- -c "$conf" 2>&1 | while IFS= read -r line; do
        printf '[%s] %s\n' "$m_name" "$line"
        case "$line" in
            *"Submitting share"*)
                n=$(cat "$share_file" 2>/dev/null)
                [[ "$n" =~ ^[0-9]+$ ]] || n=0
                echo $((n + 1)) > "$share_file"
                ;;
            # The miner measures its CPU hashrate at startup; publish it in
            # the heartbeat so the dashboard can show it.
            *"total available CPU hashrate: "*)
                hr="${line##*CPU hashrate: }"
                hr="${hr% H/s*}"
                hr="${hr//_/}"
                [[ "$hr" =~ ^[0-9]+$ ]] && printf ',"hashrate":%s' "$hr" > "$hr_file"
                ;;
        esac
    done
}

# --- --connect-only mode ----------------------------------------------------
# Spin up a single mining node (miner-N, lowest free index) that joins an
# existing pool mesh via one peer, then mine on the pool with this node's
# nonce partition (start = N-1, stride = --miners). --no-mine keeps the old
# behavior: mesh node only.
if [[ -n "$CONNECT_TO" && "$POOLS_GIVEN" == "0" ]]; then
    if [[ ! -x "$IPFS_BIN" ]]; then
        echo "error: $IPFS_BIN not found (run 'make build' at the repo root)" >&2
        exit 1
    fi
    mkdir -p "$IPFS_HOME"
    reap_orphans

    info="$(claim_and_start miner)" || { echo "error: no free miner indices" >&2; exit 1; }
    read -r M_NAME M_API M_SWARM <<< "$info"
    CLAIMED_LOCKS+=("$M_NAME")
    M_PATH="$IPFS_HOME/$M_NAME"
    # Drop heartbeat sidecars from a dead run that used this node name.
    rm -f "$IPFS_HOME/$M_NAME.nonce" "$IPFS_HOME/$M_NAME.shares" "$IPFS_HOME/$M_NAME.hashrate"
    MINER_NODE_NAME="$M_NAME"
    MINER_API_PORT="$M_API"
    M_PEER="$(curl -sf -X POST -H "Origin: $KUBO_ORIGIN" \
        "http://127.0.0.1:$M_API/api/v0/id" | \
        sed -n 's/.*"ID":"\([^"]*\)".*/\1/p')"

    TARGET="$(resolve_target "$M_API" "$CONNECT_TO")" || {
        echo "error: could not reach peer $CONNECT_TO" >&2
        exit 1
    }
    # The bare-peer-ID probe already connected us; for multiaddr arguments
    # connect explicitly. Either way this is idempotent.
    if connect_node "$M_API" "$TARGET"; then
        echo "connected via $TARGET"
    fi

    subscribe_pool_topics "$M_API"
    start_time_sync "$M_NAME" "$M_API" "$M_PEER"
    heartbeat "$M_NAME" "$M_API" "$M_PEER" &
    PIDS+=($!)
    if [[ "$PUBLIC" == "1" ]]; then
        discovery_sidecar "$IPFS_HOME/$M_NAME" "$M_API" &
        PIDS+=($!)
    fi
    start_mempool_feed "$M_API"

    echo "$M_NAME up: peer $M_PEER"
    echo "  swarm /ip4/127.0.0.1/tcp/$M_SWARM  api http://127.0.0.1:$M_API"
    echo "  joined mesh via the given peer only; Ctrl-C to stop."

    if [[ "$NO_MINE" == "1" ]]; then
        echo "  --no-mine: mesh node only."
        wait
        exit 0
    fi

    # This node's claimed index is its nonce partition (start = index-1,
    # stride = --miners), so several --connect miners share the pool's
    # channels without duplicating hashes. --nonce-start overrides the start.
    if [[ "${NONCE_START_GIVEN:-0}" != "1" ]]; then
        NONCE_START=$(( ${M_NAME#miner-} - 1 ))
    fi
    if wait_for_pool; then
        start_cpu_miner "$MINER_NODE_NAME" "$MINER_API_PORT" "$NONCE_START" "$MINERS_TOTAL" "$GAPS_TOML"
    else
        echo "warning: pool not reachable at $POOL_ADDR after 90s;" >&2
        echo "         idling as mesh node only (Ctrl-C to stop)." >&2
        wait
    fi
    exit 0
fi

# --- cluster mode (--pools N, optionally branching via --connect) -----------

if [[ "$IPFS_POOL" == "1" ]]; then
    if [[ ! -x "$IPFS_BIN" ]]; then
        echo "warning: $IPFS_BIN not found (run 'make build' at the repo root);" >&2
        echo "         continuing without IPFS pool nodes." >&2
    else
        mkdir -p "$IPFS_HOME"
        reap_orphans

        NODE_IDS=()    # pool-<i> .. , miner-<n>
        NODE_PORTS=()  # API port per node, same order
        NODE_SWARM=()  # swarm port per node, same order
        PEER_IDS=()

        for ((k = 1; k <= POOLS; k++)); do
            info="$(claim_and_start pool)" || { echo "error: could not start a pool node" >&2; exit 1; }
            read -r name api swarm <<< "$info"
            CLAIMED_LOCKS+=("$name")
            NODE_IDS+=("$name")
            NODE_PORTS+=("$api")
            NODE_SWARM+=("$swarm")
        done

        for ((m = 1; m <= MINERS_TOTAL; m++)); do
            info="$(claim_and_start miner)" || { echo "error: could not start miner node $m" >&2; exit 1; }
            read -r name api swarm <<< "$info"
            rm -f "$IPFS_HOME/$name.nonce" "$IPFS_HOME/$name.shares" "$IPFS_HOME/$name.hashrate"
            MINER_NAMES+=("$name")
            MINER_APIS+=("$api")
            NODE_IDS+=("$name")
            NODE_PORTS+=("$api")
            NODE_SWARM+=("$swarm")
        done

        for idx in "${!NODE_IDS[@]}"; do
            PEER_IDS+=("$(curl -sf -X POST -H "Origin: $KUBO_ORIGIN" \
                "http://127.0.0.1:${NODE_PORTS[$idx]}/api/v0/id" | \
                sed -n 's/.*"ID":"\([^"]*\)".*/\1/p')")
        done

        # Full-mesh connect within the new cluster: every node dials every
        # other node.
        for idx in "${!NODE_IDS[@]}"; do
            for jdx in "${!NODE_IDS[@]}"; do
                [[ "$idx" == "$jdx" ]] && continue
                connect_node "${NODE_PORTS[$idx]}" \
                    "/ip4/127.0.0.1/tcp/${NODE_SWARM[$jdx]}/p2p/${PEER_IDS[$jdx]}" \
                    >/dev/null 2>&1 || true
            done
        done

        # Branch onto a running mesh through the given peer. GossipSub
        # federates the two clusters through that link.
        if [[ -n "$CONNECT_TO" ]]; then
            TARGET="$(resolve_target "${NODE_PORTS[0]}" "$CONNECT_TO")" || {
                echo "error: could not reach peer $CONNECT_TO" >&2
                exit 1
            }
            for port in "${NODE_PORTS[@]}"; do
                connect_node "$port" "$TARGET" || true
            done
            echo "branched onto mesh via $TARGET"
        fi

        # Subscribe every node to all five pool topics. Without this the
        # nodes only publish heartbeats and never join the GossipSub mesh, so
        # pubsub peers (and the dashboard mesh graph) would stay empty.
        for port in "${NODE_PORTS[@]}"; do
            subscribe_pool_topics "$port"
        done

        # Health heartbeats make the mesh observable on the dashboard; the
        # time-sync sidecar feeds each node's BFT clock into its heartbeat.
        for idx in "${!NODE_IDS[@]}"; do
            start_time_sync "${NODE_IDS[$idx]}" "${NODE_PORTS[$idx]}" "${PEER_IDS[$idx]}"
            heartbeat "${NODE_IDS[$idx]}" "${NODE_PORTS[$idx]}" "${PEER_IDS[$idx]}" &
            PIDS+=($!)
            if [[ "$PUBLIC" == "1" ]]; then
                discovery_sidecar "$IPFS_HOME/${NODE_IDS[$idx]}" "${NODE_PORTS[$idx]}" &
                PIDS+=($!)
            fi
        done
        start_mempool_feed "${NODE_PORTS[0]}"

        echo "IPFS pool cluster up (${#NODE_IDS[@]} nodes):"
        for idx in "${!NODE_IDS[@]}"; do
            echo "  ${NODE_IDS[$idx]}: peer ${PEER_IDS[$idx]} api http://127.0.0.1:${NODE_PORTS[$idx]}"
        done

        # Pool dashboard (local miner + network views). Off by default —
        # runs are headless with terminal logging only; --dashboard (and not
        # POOL_DASHBOARD=0) serves it. Only one dashboard can hold the port;
        # if another run already serves it, just point at it.
        if [[ "$DASHBOARD" == "1" && "${POOL_DASHBOARD:-1}" == "1" ]]; then
            if curl -sf -X POST -H "Origin: $KUBO_ORIGIN" \
                "http://127.0.0.1:$DASHBOARD_PORT/api/v0/id" \
                >/dev/null 2>&1; then
                echo "Pool dashboard already running: http://127.0.0.1:$DASHBOARD_PORT/dashboard/"
                # Still join this cluster to the dashboard node, or the new
                # nodes never show up on the mesh graph.
                for jdx in "${!NODE_IDS[@]}"; do
                    connect_node "$DASHBOARD_PORT" \
                        "/ip4/127.0.0.1/tcp/${NODE_SWARM[$jdx]}/p2p/${PEER_IDS[$jdx]}" \
                        || true
                done
            else
                # Build first, then exec the binary directly: with cargo run
                # the process we track is cargo, and killing it orphans the
                # actual node holding the repo lock.
                DASHBOARD_BUILD_LOG="$IPFS_HOME/dashboard-build.log"
                if ! cargo build --example pool_dashboard >"$DASHBOARD_BUILD_LOG" 2>&1; then
                    echo "warning: dashboard build failed; pool nodes will keep running." >&2
                    echo "         build output: $DASHBOARD_BUILD_LOG" >&2
                else
                    if ! TARGET_DIR="$(cargo metadata --no-deps --format-version 1 | \
                        sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')" ||
                        [[ -z "$TARGET_DIR" ]]; then
                        echo "warning: could not locate the Cargo target directory;" >&2
                        echo "         pool nodes will keep running." >&2
                    elif [[ ! -x "$TARGET_DIR/debug/examples/pool_dashboard" ]]; then
                        DASH_BIN="$TARGET_DIR/debug/examples/pool_dashboard"
                        echo "warning: dashboard build succeeded but binary was not found at $DASH_BIN" >&2
                    else
                        DASH_BIN="$TARGET_DIR/debug/examples/pool_dashboard"
                        # Existing dashboard repos predate the suffix baked into
                        # the example's init config; set it here when present.
                        if [[ -f "$IPFS_HOME/dashboard/config" ]]; then
                            IPFS_PATH="$IPFS_HOME/dashboard" "$IPFS_BIN" \
                                config Version.AgentSuffix "$AGENT_SUFFIX" 2>/dev/null || true
                        fi
                        POOL_DASHBOARD_REPO="$IPFS_HOME/dashboard" \
                        POOL_DASHBOARD_PORT="$DASHBOARD_PORT" \
                        "$DASH_BIN" >"$IPFS_HOME/dashboard.log" 2>&1 &
                        dpid=$!
                        PIDS+=("$dpid")
                        printf '%s\n%s\n' "$dpid" "$$" > "$IPFS_HOME/dashboard.pid"
                        PIDFILES+=("$IPFS_HOME/dashboard.pid")
                        # Join the mesh via the dashboard node's own API, with
                        # retries (more reliable than a one-shot connect at boot).
                        # Connect to every node in this cluster so the mesh graph
                        # shows the full pool, not just the first hop.
                        if ipfs_node_wait "$DASHBOARD_PORT"; then
                            for jdx in "${!NODE_IDS[@]}"; do
                                connect_node "$DASHBOARD_PORT" \
                                    "/ip4/127.0.0.1/tcp/${NODE_SWARM[$jdx]}/p2p/${PEER_IDS[$jdx]}" \
                                    || true
                            done
                            # Branching run: also reach the wider mesh.
                            if [[ -n "${TARGET:-}" ]]; then
                                connect_node "$DASHBOARD_PORT" "$TARGET" || true
                            fi
                            echo "Pool dashboard: http://127.0.0.1:$DASHBOARD_PORT/dashboard/"
                        else
                            echo "warning: dashboard did not start on port $DASHBOARD_PORT;" >&2
                            echo "         runtime output: $IPFS_HOME/dashboard.log" >&2
                        fi
                    fi
                fi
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
# The pool binds a fixed sv2 port and every run truncates the same log; a
# second pool_server races the first for the port (the loser spawns a stray
# TP bitcoind mining a private chain) and clobbers the log the peering step
# below depends on. Refuse to start a duplicate.
if netstat -an -p tcp 2>/dev/null | grep LISTEN | grep -qE "[.*]\\.${POOL_PORT}\\s"; then
    echo "error: a pool_server is already listening on $POOL_ADDR." >&2
    echo "       stop it first: pkill -f 'examples/pool_server'" >&2
    exit 1
fi
TP_ADDR_FILE="$ROOT/.tp-address.$$"
rm -f "$TP_ADDR_FILE"
cd "$ROOT/pleblottery"
# The pool collects gossiped shares into the share DAG through the first
# pool node's Kubo RPC (Phase 1 of GNOSTR_POOL_PLAN.md).
pool_env=("PLEBLOTTERY_TP_ADDR_FILE=$TP_ADDR_FILE")
if [[ "${IPFS_POOL}" == "1" && -n "${NODE_PORTS[0]:-}" ]]; then
    pool_env+=("PLEBLOTTERY_IPFS_API=127.0.0.1:${NODE_PORTS[0]}")
fi
# On regtest the pool pays block rewards to the "miner" wallet of the chain
# node started above (ADDR was generated at boot) — with --gui that node IS
# the bitcoin-qt window, so rewards show up in the GUI's miner wallet.
# Injected via a generated copy of the config so the committed config.toml
# stays untouched. On other networks ADDR is empty and the pool uses
# config.toml as-is.
POOL_CONF="$ROOT/pleblottery/config.toml"
PAYOUT_ADDR="${ADDR:-}"
if [[ -n "$PAYOUT_ADDR" ]]; then
    POOL_GENERATED_CONF="$ROOT/pleblottery/.generated-pool-config.$$.toml"
    sed "s|^coinbase_output_address = \".*\"|coinbase_output_address = \"$PAYOUT_ADDR\"|" \
        "$POOL_CONF" > "$POOL_GENERATED_CONF"
    pool_env+=("PLEBLOTTERY_CONFIG=$POOL_GENERATED_CONF")
    echo "Pool pays regtest miner wallet: $PAYOUT_ADDR"
fi
env ${pool_env[@]+"${pool_env[@]}"} cargo run --example pool_server >"$LOG" 2>&1 &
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

# Peer the Template Provider's bitcoind with the main node so blocks the
# pool finds land on the chain the miner wallet actually watches. The SV2
# TP spawns its own bitcoind (datadir .bitcoin-<sv2port>, RPC sv2port+1)
# on a fresh chain; connecting it right after boot — before it has any
# work of its own — syncs it onto the main chain, and pool-found blocks
# (SubmitSolution -> TP -> its bitcoind) then propagate to the main node.
# The TP address comes from a file written by pool_server (grepping the
# shared, truncated log raced with overlapping runs). On regtest an
# unpeered TP means the pool mines a void private fork — fatal, not a
# warning. BTC_P2P_PORT was resolved at the top of the script.
TP_SV2_PORT=""
for _ in $(seq 1 60); do [[ -s "$TP_ADDR_FILE" ]] && break; sleep 1; done
TP_SV2_PORT="$(sed -n 's/.*:\([0-9]*\)$/\1/p' "$TP_ADDR_FILE" 2>/dev/null)"
if [[ -z "$TP_SV2_PORT" ]]; then
    echo "error: pool_server did not report its Template Provider address." >&2
    exit 1
fi
TP_DIR="$ROOT/pleblottery/template-provider/.bitcoin-$TP_SV2_PORT"
TP_DEBUG_LOG="$TP_DIR/regtest/debug.log"
TP_RPC_PORT=""
for _ in $(seq 1 30); do
    if [[ -f "$TP_DIR/regtest/.cookie" && -f "$TP_DEBUG_LOG" ]]; then
        TP_RPC_PORT="$(sed -n 's/.*Command-line arg: rpcport="\([0-9]*\)".*/\1/p' \
            "$TP_DEBUG_LOG" | tail -1)"
        [[ "$TP_RPC_PORT" =~ ^[0-9]+$ ]] && break
    fi
    sleep 1
done
TP_PEERED=0
TP_PEER_ERROR=""
if [[ "$TP_RPC_PORT" =~ ^[0-9]+$ ]] && \
    TP_PEER_ERROR="$(bitcoin-cli -datadir="$TP_DIR" -regtest -rpcport="$TP_RPC_PORT" \
        addnode "127.0.0.1:$BTC_P2P_PORT" add 2>&1)"; then
    echo "TP bitcoind peered with main node — pool blocks land on the main chain."
    # Wait until the TP has synced the main chain so the miner starts
    # on the real tip instead of a stale private chain.
    TARGET="$(bitcoin-cli -conf="$CONF" -datadir="$DATADIR" getblockcount 2>/dev/null || echo 0)"
    for _ in $(seq 1 120); do
        H="$(bitcoin-cli -datadir="$TP_DIR" -regtest -rpcport="$TP_RPC_PORT" \
            getblockcount 2>/dev/null || echo 0)"
        [[ "$H" =~ ^[0-9]+$ ]] && [[ "$H" -ge "${TARGET:-0}" ]] && break
        sleep 1
    done
    if [[ "${H:-0}" -ge "${TARGET:-0}" ]]; then
        TP_PEERED=1
        # Mempool txs created before the peering never relay on their own
        # (Bitcoin does not sync mempools on connect); replay them into the
        # TP node so pool templates include them and mining drains them.
        REPLAYED=0
        for TXID in $(bitcoin-cli -conf="$CONF" -datadir="$DATADIR" getrawmempool 2>/dev/null | \
            sed -n 's/.*"\([0-9a-f]\{64\}\)".*/\1/p'); do
            RAW="$(bitcoin-cli -conf="$CONF" -datadir="$DATADIR" \
                getrawtransaction "$TXID" 2>/dev/null)" && \
                bitcoin-cli -datadir="$TP_DIR" -regtest -rpcport="$TP_RPC_PORT" \
                    sendrawtransaction "$RAW" >/dev/null 2>&1 && REPLAYED=$((REPLAYED + 1)) || true
        done
        [[ "$REPLAYED" -gt 0 ]] && \
            echo "replayed $REPLAYED pre-existing mempool tx(s) into the TP node."
    fi
fi
if [[ "$TP_PEERED" != "1" && "$CHAIN" == "regtest" ]]; then
    echo "error: could not peer/sync TP bitcoind with the main node —" >&2
    if [[ -z "$TP_RPC_PORT" ]]; then
        echo "       TP RPC port was not reported in $TP_DEBUG_LOG." >&2
    elif [[ -n "$TP_PEER_ERROR" ]]; then
        echo "       bitcoin-cli: $TP_PEER_ERROR" >&2
    fi
    echo "       pool-mined blocks would land on a private fork. Aborting." >&2
    exit 1
fi

# Miner nonce partitions. Without --mixed the miner at position j hashes
# start = NONCE_START + j, stride = MINERS_TOTAL over the full (or --gaps)
# space. With --mixed, even positions run the full range and odd positions
# the gap ranges; each class partitions its own space (class position as
# start, class size as stride).
miner_partition() {
    local j="$1" f g
    if [[ "$MIXED" == "1" ]]; then
        f=$(( (MINERS_TOTAL + 1) / 2 ))   # full-range class size
        g=$(( MINERS_TOTAL / 2 ))         # gap-limited class size
        if (( j % 2 == 0 )); then
            echo "$(( NONCE_START + j / 2 )) $f"
        else
            echo "$(( NONCE_START + j / 2 )) $g gaps"
        fi
    else
        echo "$(( NONCE_START + j )) $MINERS_TOTAL ${GAPS_TOML:+gaps}"
    fi
}

echo "Pool is live. Starting ${#MINER_NAMES[@]} miner(s) (Ctrl-C to stop)..."
if [[ "${#MINER_NAMES[@]}" -eq 0 ]]; then
    # IPFS_POOL=0: no mesh nodes, but the pool still needs a miner.
    MINER_NAMES=("miner")
    MINER_APIS=("")
fi
for idx in "${!MINER_NAMES[@]}"; do
    read -r m_start m_stride m_kind <<< "$(miner_partition "$idx")"
    m_gaps=""
    [[ "${m_kind:-}" == "gaps" ]] && m_gaps="$GAPS_TOML"
    start_cpu_miner "${MINER_NAMES[$idx]}" "${MINER_APIS[$idx]}" \
        "$m_start" "$m_stride" "$m_gaps" &
    PIDS+=($!)
done
wait
