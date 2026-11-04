#!/bin/sh
# smoke.sh — end-to-end headless smoke test: fresh --clean boot (mesh, pool,
# CPU miner, wallet sidecar, --tx-spam), a short fill_mempool run against the
# sidecar, then teardown with a leftover-process check. Exits nonzero on any
# failed check. Env knobs: SECS_FILL (default 12).
set -eu
cd "$(dirname "$0")/.."

SECS_FILL=${SECS_FILL:-12}

TARGET=$(cargo metadata --no-deps --format-version 1 \
  | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')
BIN="$TARGET/debug/gnostr-pool"
FILL="$TARGET/debug/examples/fill_mempool"
CLI=rbitcoin/third_party/bitcoin/build/bin/bitcoin-cli
[ -x "$CLI" ] || CLI=bitcoin-cli
AUTH="-rpcuser=pleb -rpcpassword=pleb"
chain() { "$CLI" -regtest $AUTH -rpcport=18443 "$@"; }
wallet() { "$CLI" -regtest $AUTH -rpcport=18643 -rpcwallet=miner-hd "$@"; }

echo "== build =="
cargo build --bin gnostr-pool --example fill_mempool

echo "== boot: --clean --miners 1 --tx-spam 2 =="
"$BIN" --clean --miners 1 --tx-spam 2 >smoke-run.log 2>&1 &
RUN=$!
trap 'kill "$RUN" 2>/dev/null || true; wait "$RUN" 2>/dev/null || true' EXIT

# Wait for the boot to finish before probing any port: --clean kills stale
# processes asynchronously, and early RPC probes would otherwise hit the
# dying leftovers from a previous run.
echo "== wait for the boot marker =="
i=0
until grep -q "Pool is live" smoke-run.log 2>/dev/null; do
  i=$((i + 1))
  [ "$i" -gt 120 ] && { echo "FAIL: boot never completed"; tail -30 smoke-run.log; exit 1; }
  sleep 1
done
grep -E "sidecar|descriptors" smoke-run.log || true

echo "== wait for the wallet sidecar (rpc 18643, wallet miner-hd) =="
i=0
until wallet getbalance >/dev/null 2>&1; do
  i=$((i + 1))
  [ "$i" -gt 90 ] && { echo "FAIL: sidecar never came up"; tail -30 smoke-run.log; exit 1; }
  sleep 1
done
echo "  sidecar up after ~${i}s"

echo "== wait for chain height >= 101 =="
i=0
until [ "$(chain getblockcount 2>/dev/null || echo 0)" -ge 101 ]; do
  i=$((i + 1))
  [ "$i" -gt 90 ] && { echo "FAIL: bootstrap never reached 101"; tail -30 smoke-run.log; exit 1; }
  sleep 1
done
echo "  height: $(chain getblockcount)"

echo "== wait for the wallet to see its coinbases =="
i=0
until wallet getbalance 2>/dev/null | grep -qv '^0\.00000000$'; do
  i=$((i + 1))
  [ "$i" -gt 120 ] && { echo "FAIL: miner-hd balance never left 0"; tail -10 smoke-run.log; exit 1; }
  sleep 1
done
echo "  miner-hd balance: $(wallet getbalance)"

echo "== fill_mempool for ${SECS_FILL}s =="
"$FILL" --sleep 0.5 >smoke-fill.log 2>&1 &
FILLPID=$!
sleep "$SECS_FILL"
kill "$FILLPID" 2>/dev/null || true
wait "$FILLPID" 2>/dev/null || true
SENDS=$(grep -c '^#' smoke-fill.log || true)
echo "  fill_mempool sends: $SENDS"
[ "$SENDS" -gt 0 ] || { echo "FAIL: no sends"; cat smoke-fill.log; exit 1; }

echo "== teardown =="
kill "$RUN" 2>/dev/null || true
wait "$RUN" 2>/dev/null || true
sleep 2
if pgrep -f 'rbitcoin-node|examples/pool_server|cpu_miner_sv2|bitcoind.*data-wallet' >/dev/null 2>&1; then
  echo "FAIL: leftover processes:"
  pgrep -fl 'rbitcoin-node|examples/pool_server|cpu_miner_sv2|bitcoind.*data-wallet'
  exit 1
fi
echo "PASS"
