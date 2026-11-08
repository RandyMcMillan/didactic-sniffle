#!/usr/bin/env bash
# nonce-bench.sh — A/B benchmark: full-nonce miners vs limited-nonce (gaps) miners.
#
# For each scenario in --scenarios, the script boots a fresh cluster
# (gnostr-pool-coordinator --clean), samples chain height and wallet balances
# every --sample-interval seconds, then shuts the cluster down with SIGINT
# and reports:
#
#   time-to-first-block      wall clock from process start to height > baseline
#   block-rate               blocks per minute over the sampled window
#   time-to-first-income     first wallet balance change (immature or trusted)
#   time-to-maturity         first *trusted* (spendable) balance, regtest
#                            coinbase maturity is 100 confirmations
#   final balances           mine.trusted / mine.immature per wallet
#
# Scenarios:
#   full   every miner hashes the entire 32-bit nonce range
#   gaps   every miner hashes only the --gaps ranges (default: the coordinator
#          'example' preset, ~1.5e9 nonces ≈ 35% of the space)
#   mixed  even miners full range, odd miners gaps (the coordinator's --mixed)
#
# Only one bench can run at a time: the cluster uses fixed localhost ports
# (chain 18443, Qt 18543, wallet sidecar 18643). A stale coordinator from an
# earlier run makes every RPC lie, so we refuse to start if one is alive.
#
# Usage:
#   scripts/nonce-bench.sh [--miners N] [--pools N] [--seconds S]
#       [--scenarios "full gaps mixed"] [--gaps SPEC] [--cpu-percent P]
#       [--delay SPEC] [--no-gui] [--no-debug-quorum] [--sample-interval S]
#       [--datadir DIR] [--csv FILE] [--keep] [--skip-build] [--help]
#
# Exit status is 0 when every scenario completed its run window (individual
# metrics may still be "n/a" — e.g. maturity not reached within --seconds).
set -u
cd "$(dirname "$0")/.."

# ---------------------------------------------------------------------------
# defaults
# ---------------------------------------------------------------------------
MINERS=4
POOLS=2
SECONDS_RUN=180
SCENARIOS="full gaps mixed"
GAPS_SPEC=""            # empty = coordinator default ('example' preset)
CPU_PERCENT=25
DELAY_SPEC=""           # optional --delay passed through
GUI=1
DEBUG_QUORUM=1
SAMPLE_INTERVAL=3
DATADIR_ROOT="./target/nonce-bench"
CSV=""
KEEP=0
SKIP_BUILD=0

usage() {
    sed -n '2,40p' "$0"
    exit "${1:-0}"
}

# ---------------------------------------------------------------------------
# arg parsing
# ---------------------------------------------------------------------------
while [ $# -gt 0 ]; do
    case "$1" in
        --miners) MINERS="$2"; shift 2 ;;
        --pools) POOLS="$2"; shift 2 ;;
        --seconds) SECONDS_RUN="$2"; shift 2 ;;
        --scenarios) shift
            SCENARIOS=""
            while [ $# -gt 0 ] && ! printf '%s' "$1" | grep -q '^--'; do
                SCENARIOS="$SCENARIOS $1"; shift
            done
            SCENARIOS="${SCENARIOS# }" ;;
        --gaps) GAPS_SPEC="$2"; shift 2 ;;
        --cpu-percent) CPU_PERCENT="$2"; shift 2 ;;
        --delay) DELAY_SPEC="$2"; shift 2 ;;
        --no-gui) GUI=0; shift ;;
        --no-debug-quorum) DEBUG_QUORUM=0; shift ;;
        --sample-interval) SAMPLE_INTERVAL="$2"; shift 2 ;;
        --datadir) DATADIR_ROOT="$2"; shift 2 ;;
        --csv) CSV="$2"; shift 2 ;;
        --keep) KEEP=1; shift ;;
        --skip-build) SKIP_BUILD=1; shift ;;
        --help|-h) usage 0 ;;
        *) echo "unknown option: $1" >&2; usage 1 ;;
    esac
done

case "$MINERS" in ''|*[!0-9]*) echo "--miners must be a positive integer" >&2; exit 1 ;; esac
case "$SECONDS_RUN" in ''|*[!0-9]*) echo "--seconds must be a positive integer" >&2; exit 1 ;; esac

# ---------------------------------------------------------------------------
# preflight
# ---------------------------------------------------------------------------
if pgrep -f gnostr-pool-coordinator >/dev/null 2>&1; then
    echo "error: a gnostr-pool-coordinator is already running — ports 18443/18543/18643" >&2
    echo "are cluster-wide constants; stop it before benchmarking." >&2
    exit 1
fi
# The cluster's RPC ports are fixed constants (src/chain.rs), and a stale
# sidecar whose RPC is wedged makes the coordinator's bitcoin-cli attach
# calls block forever — refuse to start unless all three are free.
for p in 18443 18543 18643; do
    if lsof -nP -iTCP:"$p" -sTCP:LISTEN 2>/dev/null | grep -q LISTEN; then
        echo "error: port $p is already bound (stale sidecar?). Free it first:" >&2
        lsof -nP -iTCP:"$p" -sTCP:LISTEN >&2
        exit 1
    fi
done

if [ "$SKIP_BUILD" -eq 0 ]; then
    echo "== build =="
    cargo build --bin gnostr-pool-coordinator || exit 1
fi
BIN="$(cargo metadata --no-deps --format-version 1 \
    | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')/debug/gnostr-pool-coordinator"
[ -x "$BIN" ] || { echo "coordinator binary missing: $BIN" >&2; exit 1; }

# curl is the only RPC client we need (same plumbing as examples/realworld.rs).
curl -s --version >/dev/null 2>&1 || { echo "curl is required" >&2; exit 1; }

# ---------------------------------------------------------------------------
# rpc helper: json-rpc via curl, basic auth pleb:pleb (see src/chain.rs).
# Prints the raw result field on success, nothing on failure.
# ---------------------------------------------------------------------------
rpc() { # rpc <port> <method> [params-json] [wallet-name]
    local port="$1" method="$2" params="${3:-[]}" wallet="${4:-}"
    local url="http://127.0.0.1:${port}"
    [ -n "$wallet" ] && url="$url/wallet/${wallet// /%20}"
    curl -s -m 5 -u pleb:pleb -H 'Content-Type: application/json' \
        -d "{\"jsonrpc\":\"1.0\",\"id\":\"nonce-bench\",\"method\":\"$method\",\"params\":$params}" \
        "$url" | python3 -c '
import json,sys
try:
    v = json.load(sys.stdin)
except Exception:
    sys.exit(0)
e = v.get("error")
if e:
    sys.exit(0)
r = v.get("result")
print(json.dumps(r) if isinstance(r, (dict, list)) else r)
'
}

# json field extraction without jq: python one-liner.
jfield() { # jfield <json> <dotted.path>
    python3 -c '
import json,sys
v = json.loads(sys.argv[1])
for k in sys.argv[2].split("."):
    if not isinstance(v, dict) or k not in v:
        print("")
        sys.exit(0)
    v = v[k]
print(v if not isinstance(v, (dict, list)) else json.dumps(v))
' "$1" "$2" 2>/dev/null
}

now_ms() { python3 -c 'import time; print(int(time.time()*1000))'; }

# ---------------------------------------------------------------------------
# scenario runner
# ---------------------------------------------------------------------------
run_scenario() {
    local scenario="$1"
    local run_dir="$DATADIR_ROOT/$scenario"
    local log="$run_dir/bench.log"
    local samples="$run_dir/samples.csv"
    mkdir -p "$run_dir"

    local args=(--pools "$POOLS" --miners "$MINERS" --cpu-percent "$CPU_PERCENT"
                --datadir "$run_dir/data" --clean --logging info)
    [ "$GUI" -eq 1 ] && args+=(--gui)
    [ "$DEBUG_QUORUM" -eq 1 ] && args+=(--debug-quorum)
    [ -n "$DELAY_SPEC" ] && args+=(--delay "$DELAY_SPEC")
    case "$scenario" in
        full) ;;
        gaps)
            args+=(--gaps)
            args+=("${GAPS_SPEC:-example}") ;;
        mixed) args+=(--mixed)
            if [ -n "$GAPS_SPEC" ]; then args+=(--gaps "$GAPS_SPEC"); fi ;;
        *) echo "unknown scenario: $scenario" >&2; return 1 ;;
    esac

    echo "== scenario: $scenario =="
    echo "   $BIN ${args[*]}"

    # Per-run Qt + wallet sidecar datadirs: the defaults (./data-qt,
    # ./data-wallet) are repo-global, so a crashed run would leak state into
    # the next scenario's --clean. The coordinator honors both env overrides.
    export BITCOIN_QT_DATADIR="$run_dir/data-qt"
    export BITCOIN_WALLET_DATADIR="$run_dir/data-wallet"

    "$BIN" "${args[@]}" >"$log" 2>&1 &
    local coord_pid=$!

    # Wait for the chain node, then for the coordinator's "Pool is live"
    # marker: the bootstrap funding pre-mine (101 blocks to miner-hd) happens
    # BEFORE that line, so anchoring the window there excludes setup noise.
    h0=""
    for _ in $(seq 1 90); do
        h=$(rpc 18443 getblockcount) || true
        if [ -n "$h" ]; then h0="$h"; break; fi
        sleep 2
        kill -0 "$coord_pid" 2>/dev/null || { echo "coordinator died; see $log" >&2; tail -20 "$log" >&2; return 1; }
    done
    [ -n "$h0" ] || { echo "chain node never answered; see $log" >&2; kill -INT "$coord_pid" 2>/dev/null; return 1; }

    local live=0
    for _ in $(seq 1 120); do
        if grep -q 'Pool is live' "$log" 2>/dev/null; then live=1; break; fi
        kill -0 "$coord_pid" 2>/dev/null || { echo "coordinator exited before 'Pool is live'; see $log" >&2; tail -20 "$log" >&2; return 1; }
        sleep 2
    done
    [ "$live" -eq 1 ] || { echo "timed out waiting for 'Pool is live' (240s); see $log" >&2; kill -INT "$coord_pid" 2>/dev/null; return 1; }

    # Baselines at mining start: height and both wallets' balances.
    h0=$(rpc 18443 getblockcount); h0="${h0:-0}"
    local b0
    b0=$(rpc 18543 getbalances); qt_t=$(jfield "$b0" mine.trusted); qt_t="${qt_t:-0}"
    qt_i=$(jfield "$b0" mine.immature); qt_i="${qt_i:-0}"
    b0=$(rpc 18643 getbalances '' miner-hd); hd_t=$(jfield "$b0" mine.trusted); hd_t="${hd_t:-0}"
    hd_i=$(jfield "$b0" mine.immature); hd_i="${hd_i:-0}"
    local BASE_SUM BASE_TRUSTED
    BASE_SUM=$(python3 -c "print($qt_t+$qt_i+$hd_t+$hd_i)")
    BASE_TRUSTED=$(python3 -c "print($qt_t+$hd_t)")

    t0=$(now_ms)
    echo "   pool live at height $h0 (qt $qt_t/$qt_i, hd $hd_t/$hd_i); sampling ${SECONDS_RUN}s every ${SAMPLE_INTERVAL}s"
    echo "elapsed_s,height,qt_trusted,qt_immature,hd_trusted,hd_immature" >"$samples"

    local elapsed=0 first_block_ms="" first_income_ms="" mature_ms=""
    local h="$h0" last_h="$h0"
    while [ "$elapsed" -lt "$SECONDS_RUN" ]; do
        sleep "$SAMPLE_INTERVAL"
        kill -0 "$coord_pid" 2>/dev/null || { echo "   (coordinator exited early at ${elapsed}s)"; break; }
        elapsed=$((elapsed + SAMPLE_INTERVAL))

        h=$(rpc 18443 getblockcount)
        [ -n "$h" ] && last_h="$h"
        h="${h:-$last_h}"
        local qt_b hd_b
        qt_b=$(rpc 18543 getbalances)
        hd_b=$(rpc 18643 getbalances '' miner-hd)
        qt_t=$(jfield "$qt_b" mine.trusted); qt_t="${qt_t:-0}"
        qt_i=$(jfield "$qt_b" mine.immature); qt_i="${qt_i:-0}"
        hd_t=$(jfield "$hd_b" mine.trusted); hd_t="${hd_t:-0}"
        hd_i=$(jfield "$hd_b" mine.immature); hd_i="${hd_i:-0}"

        echo "$elapsed,$h,$qt_t,$qt_i,$hd_t,$hd_i" >>"$samples"

        if [ -z "$first_block_ms" ] && [ "$h" -gt "$h0" ] 2>/dev/null; then
            first_block_ms=$(($(now_ms) - t0))
            echo "   first pool block at $((first_block_ms / 1000))s (height $h)"
        fi
        # income/maturity are deltas over the baseline: the funding pre-mine
        # already paid the wallets before the window opened.
        if [ -z "$first_income_ms" ] && \
           { python3 -c "exit(0 if $qt_t+$qt_i+$hd_t+$hd_i > ${BASE_SUM:-0} else 1)"; }; then
            first_income_ms=$(($(now_ms) - t0))
            echo "   first income at $((first_income_ms / 1000))s (qt $qt_t/$qt_i, hd $hd_t/$hd_i)"
        fi
        # "maturity" = trusted (spendable) balance grew, i.e. a pool coinbase
        # passed regtest's 100-confirmation rule.
        if [ -z "$mature_ms" ] && \
           { python3 -c "exit(0 if $qt_t+$hd_t > ${BASE_TRUSTED:-0} else 1)"; }; then
            mature_ms=$(($(now_ms) - t0))
            echo "   first matured (trusted) funds at $((mature_ms / 1000))s"
        fi
    done

    kill -INT "$coord_pid" 2>/dev/null
    for _ in $(seq 1 30); do kill -0 "$coord_pid" 2>/dev/null || break; sleep 2; done
    kill -0 "$coord_pid" 2>/dev/null && { kill "$coord_pid" 2>/dev/null; sleep 2; }
    unset BITCOIN_QT_DATADIR BITCOIN_WALLET_DATADIR

    # Straggler sweep: any sidecar still holding this run's datadir after
    # SIGINT is orphaned (the coordinator normally reaps its children).
    # Killing by datadir keeps user-owned bitcoin processes untouched.
    pkill -f "datadir=$run_dir" 2>/dev/null
    for _ in $(seq 1 10); do
        lsof -nP -iTCP:18443 -sTCP:LISTEN 2>/dev/null | grep -q LISTEN || break
        sleep 1
    done

    # blocks/rate from the last good height sample (the RPC is usually dead
    # by the time we get here); wall clock from "Pool is live" to SIGINT.
    local blocks=$((last_h - h0))
    local t_end; t_end=$(now_ms)
    local wall_min
    wall_min=$(python3 -c "print(($t_end - $t0) / 60000.0)")

    # metric columns
    local tfb tbi tm
    tfb="n/a"; [ -n "$first_block_ms" ] && tfb="$((first_block_ms / 1000))s"
    tbi="n/a"; [ -n "$first_income_ms" ] && tbi="$((first_income_ms / 1000))s"
    tm="n/a";  [ -n "$mature_ms" ] && tm="$((mature_ms / 1000))s"

    # stash results as "scenario|tfb|tbi|tm|blocks|wall_min|qt_t|qt_i|hd_t|hd_i"
    RESULTS+=("$scenario|$tfb|$tbi|$tm|$blocks|$wall_min|$qt_t|$qt_i|$hd_t|$hd_i")
    [ "$KEEP" -eq 1 ] || rm -rf "$run_dir"
    return 0
}

# ---------------------------------------------------------------------------
# main
# ---------------------------------------------------------------------------
RESULTS=()
mkdir -p "$DATADIR_ROOT"
echo "nonce-bench: miners=$MINERS pools=$POOLS window=${SECONDS_RUN}s cpu=$CPU_PERCENT% gui=$GUI debug_quorum=$DEBUG_QUORUM"
echo "scenarios: $SCENARIOS"

for scenario in $SCENARIOS; do
    run_scenario "$scenario" || echo "scenario $scenario FAILED (continuing)"
    # make sure nothing lingers before the next --clean boot
    pkill -f gnostr-pool-coordinator 2>/dev/null
    sleep 3
done

# ---------------------------------------------------------------------------
# report
# ---------------------------------------------------------------------------
echo
echo "================ nonce-bench results ================"
printf "%-8s %10s %10s %12s %8s %9s %14s %14s\n" scenario ttfb ttinc mature blocks blk/min qt_t/qt_i hd_t/hd_i
for r in "${RESULTS[@]}"; do
    IFS='|' read -r s tfb tbi tm blocks wall qt_t qt_i hd_t hd_i <<<"$r"
    rate=$(python3 -c "print(f'{$blocks / $wall:.1f}' if $wall > 0 else 'n/a')")
    printf "%-8s %10s %10s %12s %8s %9s %14s %14s\n" \
        "$s" "$tfb" "$tbi" "$tm" "$blocks" "$rate" "$qt_t/$qt_i" "$hd_t/$hd_i"
done
echo "(ttfb = time to first block, ttinc = time to first wallet income;"
echo " balances are BTC trusted/immature at final sample; 'n/a' = not reached"
echo " within the run window — try a longer --seconds or --no-gui off)"
echo "per-sample series kept under $DATADIR_ROOT/<scenario>/samples.csv (--keep)"

if [ -n "$CSV" ]; then
    {
        echo "scenario,miners,pools,cpu_percent,seconds,time_to_first_block_s,time_to_income_s,time_to_maturity_s,blocks,blocks_per_min,qt_trusted,qt_immature,hd_trusted,hd_immature"
        for r in "${RESULTS[@]}"; do
            IFS='|' read -r s tfb tbi tm blocks wall qt_t qt_i hd_t hd_i <<<"$r"
            rate=$(python3 -c "print(f'{$blocks / $wall:.2f}' if $wall > 0 else '')")
            echo "$s,$MINERS,$POOLS,$CPU_PERCENT,$SECONDS_RUN,${tfb%s},${tbi%s},${tm%s},$blocks,$rate,$qt_t,$qt_i,$hd_t,$hd_i"
        done
    } >"$CSV"
    echo "csv written: $CSV"
fi
