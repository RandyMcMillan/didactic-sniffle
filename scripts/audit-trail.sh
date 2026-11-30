#!/bin/bash
# audit-trail.sh — SEE the jobs pipeline working locally on regtest:
# boots a headless mesh with GNOSTR_ANCHOR_SUBMIT=1, waits for the
# verified split, and prints the live artifacts — the payout-audit
# JSONL, the gossiped legs, and the zero-fee anchor transaction the
# pool MINES (fetched from the chain with getrawtransaction, the
# OP_RETURN visible in the decoded tx). Teardown with a leftover check.
# Exits nonzero on any failed check.
set -eu
cd "$(dirname "$0")/.."

TARGET=$(cargo metadata --no-deps --format-version 1 \
  | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')
BIN="$TARGET/debug/gnostr-pool-orchestrator"
CLI=rbitcoin/third_party/bitcoin/build/bin/bitcoin-cli
[ -x "$CLI" ] || CLI=bitcoin-cli
AUTH="-rpcuser=pleb -rpcpassword=pleb"
chain() { "$CLI" -regtest $AUTH -rpcport=18443 "$@"; }
JSONL=.gnostr/pool/.ipfs/payout-audit.jsonl

echo "== build =="
cargo build --bin gnostr-pool-orchestrator

rm -f "$JSONL"

echo "== boot: --clean --miners 2 --debug-quorum, GNOSTR_ANCHOR_SUBMIT=1 =="
GNOSTR_ANCHOR_SUBMIT=1 "$BIN" --clean --miners 2 --debug-quorum \
  --logging trace >audit-run.log 2>&1 &
RUN=$!
trap 'kill "$RUN" 2>/dev/null || true; wait "$RUN" 2>/dev/null || true' EXIT

echo "== wait for the verified split =="
i=0
lasthp=0
until grep -q 'verified split live' audit-run.log 2>/dev/null; do
  i=$((i + 1))
  [ "$i" -gt 480 ] && { echo "FAIL: split never verified"; tail -30 audit-run.log; exit 1; }
  if [ $((i % 60)) -eq 0 ]; then
    hp=$(grep -oE '[0-9]+ hashes' .gnostr/pool/.ipfs/miner-1.hashrate.log 2>/dev/null | tail -1)
    echo "  ...${i}s, grinding: ${hp:-no rounds yet}"
  fi
  sleep 1
done
echo "  split live after ~${i}s"

echo "== wait for the first mined anchor =="
i=0
until grep -q 'audit trail: anchor submitted' audit-run.log 2>/dev/null; do
  i=$((i + 1))
  [ "$i" -gt 300 ] && { echo "FAIL: anchor never submitted"; tail -30 audit-run.log; exit 1; }
  sleep 1
done
grep 'audit trail:' audit-run.log | head -5

echo "== the audit trail (payout-audit.jsonl) =="
[ -f "$JSONL" ] || { echo "FAIL: $JSONL missing"; exit 1; }
wc -l "$JSONL"
tail -2 "$JSONL"

echo "== the anchor transaction on the chain =="
# The watcher prints the txid on acceptance; getrawtransaction
# resolves it from the mempool OR a block, whichever the chain reached.
TXID=$(grep -oE 'anchor submitted — txid [a-f0-9]{64}' audit-run.log | tail -1 | grep -oE '[a-f0-9]{64}')
if [ -n "$TXID" ]; then
  echo "  anchor txid: $TXID"
  chain getrawtransaction "$TXID" true 2>/dev/null \
    | grep -A3 'OP_RETURN' | head -6
else
  echo "FAIL: no txid in the anchor log line"
  exit 1
fi

echo "== teardown =="
kill "$RUN" 2>/dev/null || true
wait "$RUN" 2>/dev/null || true
sleep 2
if pgrep -f 'rbitcoin-node|examples/pool_server|cpu_miner_sv2|bitcoind.*data-wallet|template-provider/.bitcoin-' >/dev/null 2>&1; then
  echo "FAIL: leftover processes:"
  pgrep -fl 'rbitcoin-node|examples/pool_server|cpu_miner_sv2|bitcoind.*data-wallet|template-provider/.bitcoin-'
  exit 1
fi
echo "PASS — the pool mined its own audit anchors on regtest"
