#!/usr/bin/env bash
# fill-mempool.sh [sleep-seconds]
#
# Fire random-amount self-sends from the regtest miner-hd wallet into fresh
# addresses until Ctrl+C or the spendable balance runs out. Each send pays a
# fee out of the sent amount (subtractfeefromamount), so the loop never dies
# on a fee shortfall — it just shrinks the outputs as the balance drains.
#
#   ./fill-mempool.sh        # as fast as the wallet can sign
#   ./fill-mempool.sh 0.2    # one send every 0.2s (a visible backlog, since
#                            # the pool mines several regtest blocks per second)
#
# Env overrides: WALLET (default miner-hd), MAX_AMT (default 0.005 BTC),
# MIN_AMT (default 0.00001 BTC).
set -uo pipefail

ROOT="$(cd "$(dirname "$0")" && pwd)"
DATADIR="$ROOT/data"
WALLET="${WALLET:-miner-hd}"
SLEEP="${1:-0}"
MIN_AMT="${MIN_AMT:-0.00001}"
MAX_AMT="${MAX_AMT:-0.005}"

# Node RPC settings hardcoded (no conf file) — same values as
# run-bitcoin-miner.sh so every tool speaks to the node identically.
CLI=(bitcoin-cli -regtest -datadir="$DATADIR" -rpcuser=pleb -rpcpassword=pleb -rpcport=18443 -rpcwallet="$WALLET")
NODE=(bitcoin-cli -regtest -datadir="$DATADIR" -rpcuser=pleb -rpcpassword=pleb -rpcport=18443)

trap 'echo; echo "stopped by Ctrl+C after $n send(s)."; exit 0' INT

"${CLI[@]}" getbalance >/dev/null 2>&1 || {
    echo "error: wallet '$WALLET' not available on $DATADIR (is the node up?)" >&2
    exit 1
}

echo "filling mempool from wallet '$WALLET' (random $MIN_AMT..$MAX_AMT BTC per send)"
echo "Ctrl+C to stop."
n=0
while true; do
    BAL="$("${CLI[@]}" getbalance 2>/dev/null)"
    # Stop when the balance cannot cover even a minimum send + fee.
    if [[ -z "$BAL" ]] || awk -v b="$BAL" -v m="$MIN_AMT" 'BEGIN{exit !(b <= m * 2)}'; then
        echo "balance ${BAL:-?} BTC exhausted after $n send(s)."
        exit 0
    fi
    ADDR="$("${CLI[@]}" getnewaddress 2>/dev/null)" || { sleep 1; continue; }
    # Uniform random amount in [MIN_AMT, MAX_AMT], capped at half the balance.
    AMT="$(awk -v bal="$BAL" -v lo="$MIN_AMT" -v hi="$MAX_AMT" -v r="$RANDOM" 'BEGIN{
        a = lo + (r/32767) * (hi - lo)
        cap = bal / 2
        if (a > cap) a = cap
        printf "%.8f", a
    }')"
    OUT="$("${CLI[@]}" -named sendtoaddress address="$ADDR" amount="$AMT" \
        subtractfeefromamount=true 2>&1)"
    if [[ ! "$OUT" =~ ^[0-9a-f]{64}$ ]]; then
        echo "send failed: $OUT"
        echo "stopping after $n send(s)."
        exit 1
    fi
    n=$((n + 1))
    MP="$("${NODE[@]}" getmempoolinfo 2>/dev/null | sed -n 's/.*"size": *\([0-9]*\).*/\1/p')"
    printf '#%-5d %s BTC -> %s  txid %s…  mempool %s\n' \
        "$n" "$AMT" "$ADDR" "${OUT:0:12}" "${MP:-?}"
    [[ "$SLEEP" != "0" ]] && sleep "$SLEEP"
done
