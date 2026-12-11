#!/bin/sh
# smoke.sh — end-to-end smoke test, one per supported network type:
#
#   scripts/smoke.sh regtest          (default) local regtest: boot, height
#                                     >= 101, miner-hd balance, teardown.
#   scripts/smoke.sh signet-custom    private signet (challenge 51): boot,
#                                     the minter drives height >= 101 at 1s
#                                     blocks, balance, teardown.
#   scripts/smoke.sh signet-global    public signet: boot, PEERS connect,
#                                     HEADERS advance during IBD (no height
#                                     or balance target; full sync is out of
#                                     scope for a smoke).
#   scripts/smoke.sh testnet5         the BIP95 draft chain: boot, height
#                                     ADVANCES (the mining pipeline works).
#                                     SKIPS (loudly) when the testnet5 build
#                                     is missing (make testnet5).
#
# RPC probes are curl+JSON-RPC against the fixed ports (18443 chain,
# 18643 wallet) — no bitcoin-cli dependency, no chain-arg guessing.
# Every path ends with teardown + a leftover-process check. Exits nonzero
# on any failed check; a SKIP exits 0 but prints SKIP loudly.
set -eu
cd "$(dirname "$0")/.."

NET="${1:-regtest}"
TARGET=$(cargo metadata --no-deps --format-version 1 \
  | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')
BIN="$TARGET/debug/gnostr-pool-orchestrator"
# GUI=true boots the Qt wallet mirror (--gui). Conditions per network:
# regtest/signet-custom/signet-global need bin/bitcoin-qt (make
# install-gui; BITCOIN_QT_BIN or a PATH bitcoin-qt also satisfy);
# testnet5 hard-requires its own build's bitcoin-gui (make testnet5).
# Default false — headless boxes (CI) have no display.
GUI="${GUI:-false}"

# rpc <port> <method> [params-json] — the result field, unquoted.
rpc() {
  curl -s -m 10 -u pleb:pleb -X POST "http://127.0.0.1:$1" \
    -H 'content-type: application/json' \
    -d "{\"method\":\"$2\",\"params\":${3:-[]}}" \
  | sed -n 's/.*"result":\([^,}]*\).*/\1/p' | tr -d '"'
}
chain_height()  { rpc 18443 getblockcount; }
chain_peers()   { rpc 18443 getconnectioncount; }
chain_headers() { rpc 18443 getblockchaininfo | sed -n 's/.*"headers":\([0-9]*\).*/\1/p'; }
wallet_balance() {
  curl -s -m 10 -u pleb:pleb -X POST "http://127.0.0.1:18643/wallet/miner-hd" \
    -H 'content-type: application/json' \
    -d '{"method":"getbalance","params":[]}' \
  | sed -n 's/.*"result":\([0-9.]*\).*/\1/p'
}
# a bare number or 0 (the until-loops compare with -ge/-gt)
num() { case "${1:-}" in ''|*[!0-9.]*) echo 0 ;; *) echo "$1" ;; esac; }

# --- per-network config ----------------------------------------------------
case "$NET" in
  regtest)
    BOOT="--clean --miners 1 --tx-spam 2"
    CHECK="height_balance"
    ;;
  signet-custom)
    BOOT="--clean --miners 1 --chain signet --signetchallenge ${SIGNET_CHALLENGE:-51} --signet-block-time 1 --tx-spam 2"
    CHECK="height_balance"
    ;;
  signet-global)
    BOOT="--clean --miners 1 --chain signet"
    CHECK="ibd"
    ;;
  testnet5)
    BOOT="--clean --miners 1 --chain testnet5"
    CHECK="advancing"
    if [ ! -x "testnet5/build/bin/bitcoind" ]; then
      echo "SKIP: testnet5 build missing (testnet5/build/bin/bitcoind) — run: make testnet5"
      exit 0
    fi
    ;;
  *)
    echo "usage: $0 [regtest|signet-custom|signet-global|testnet5]"
    exit 2
    ;;
esac

echo "== smoke: $NET =="
if [ "$GUI" = "true" ]; then
  case "$NET" in
    testnet5) GUIBIN="testnet5/build/bin/bitcoin-gui" ;;
    *)        GUIBIN="bin/bitcoin-qt" ;;
  esac
  if [ ! -x "$GUIBIN" ] && [ -z "${BITCOIN_QT_BIN:-}" ] && ! command -v bitcoin-qt >/dev/null 2>&1; then
    echo "FAIL: GUI=true but no Qt binary ($GUIBIN missing; make install-gui, or BITCOIN_QT_BIN, or a PATH bitcoin-qt)"
    exit 1
  fi
  BOOT="$BOOT --gui"
  echo "== GUI: $GUIBIN =="
fi
if pgrep -f 'gnostr-pool-orchestrator|rbitcoin-node' >/dev/null 2>&1; then
  echo "FAIL: a cluster is already running (fixed ports) — stop it first:"
  pgrep -fl 'gnostr-pool-orchestrator|rbitcoin-node'
  echo "  (scripts/clean.sh stops leftover demo processes)"
  exit 1
fi
echo "== build =="
# GNOSTR_POOL_BACKEND=cipfs soaks the c-ipfs stack (#49): the build
# must carry the feature — a feature-less rebuild would boot a binary
# whose selector panics on env=cipfs (ipfs_node::backend guards).
FEATURE_ARGS=""
if [ "${GNOSTR_POOL_BACKEND:-}" = "cipfs" ]; then
  FEATURE_ARGS="--features cipfs-backend"
  echo "== backend: cipfs (feature build) =="
fi
cargo build --bin gnostr-pool-orchestrator $FEATURE_ARGS
# Pre-build the sidecar binaries the launchers would otherwise compile
# at RUNTIME (pool_server.rs and the cpu-miner launcher shell out to
# cargo build): on a cold cache (CI runners) those builds are still in
# flight at teardown and the leftover check fails on the orphaned
# cargo. Warm here, the launchers' builds become no-ops.
cargo build -q --bin gnostr-pool-server --manifest-path pleblottery/Cargo.toml
cargo build -q --bin cpu_miner_sv2 --manifest-path miner/Cargo.toml

echo "== boot: $BOOT =="
"$BIN" $BOOT >smoke-run.log 2>&1 &
RUN=$!
# SIGINT (not SIGTERM): the orchestrator's child reaper runs on INT and
# takes the whole cluster down with it; a TERM'd orchestrator can
# survive holding the fixed ports and poison the NEXT smoke's --clean.
# The sweep lives in the EXIT trap so FAIL paths clean up too — the old
# success-only sweep leaked rbitcoin-node on failure (twice on
# 2026-12-10) and the NEXT leg's already-running check refused to boot.
LEFT='gnostr-pool-orchestrator|rbitcoin-node|examples/pool_server|cpu_miner_sv2|bitcoind.*data-wallet|bitcoin-qt|bitcoin-gui|template-provider/.bitcoin-'
sweep() {
  # Pre-boot exits (usage, already-running refusal, build failure)
  # own no cluster — and must not "sweep" somebody else's.
  if [ -z "${RUN:-}" ]; then return 0; fi
  kill -INT "$RUN" 2>/dev/null || true
  wait "$RUN" 2>/dev/null || true
  # The child reaper SIGTERMs the cluster and escalates on a grace
  # timeout; a slow runner (cold caches, few cores) needs more than a
  # fixed 2 s — poll up to 60 s before declaring leftovers.
  for _ in $(seq 1 30); do
    pgrep -f "$LEFT" >/dev/null 2>&1 || return 0
    sleep 2
  done
  echo "FAIL: leftover processes:"
  pgrep -fl "$LEFT" || true
  return 1
}
trap 'sweep || exit 1' EXIT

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

echo "== wait for the wallet sidecar (rpc 18643, wallet miner-hd) =="
i=0
until [ -n "$(wallet_balance)" ]; do
  i=$((i + 1))
  [ "$i" -gt 90 ] && { echo "FAIL: sidecar never came up"; tail -30 smoke-run.log; exit 1; }
  sleep 1
done
echo "  sidecar up after ~${i}s"

case "$CHECK" in
  height_balance)
    # The custom signet mints through the verified-quorum gate: on a
    # small shared runner (4-core CI, debug build) blocks crawl at
    # ~40 s each while the quorum pipeline warms, so 200 s is a dev-box
    # budget, not a CI one (observed: height 5 at the 200 s cutoff,
    # smoke matrix 2026-12-09). Signet gets 900 s; override with
    # SMOKE_HEIGHT_WAIT.
    HEIGHT_WAIT="${SMOKE_HEIGHT_WAIT:-200}"
    [ "$NET" = "signet-custom" ] && [ -z "${SMOKE_HEIGHT_WAIT:-}" ] \
      && HEIGHT_WAIT=900
    echo "== wait for chain height >= 101 (budget ${HEIGHT_WAIT}s) =="
    i=0
    until [ "$(num "$(chain_height)")" -ge 101 ]; do
      i=$((i + 1))
      [ "$i" -gt "$HEIGHT_WAIT" ] && { echo "FAIL: height never reached 101 (at $(num "$(chain_height)"))"; tail -30 smoke-run.log; exit 1; }
      sleep 1
    done
    echo "  height: $(chain_height)"
    # Bootstrap mints ~102 blocks BEFORE the quorum gate opens, so
    # height >= 101 and a matured balance prove nothing about quorum
    # mining (the 2026-12-10 multipart regression passed this smoke
    # while the cipfs quorum was starved). The discriminating signal
    # is the per-block "verified split live" line, printed only once
    # the pool-verified quorum is attesting.
    echo "== wait for the verified-quorum mint (post-bootstrap proof) =="
    i=0
    until grep -q "verified split live" smoke-run.log 2>/dev/null; do
      i=$((i + 1))
      [ "$i" -gt 200 ] && { echo "FAIL: quorum never verified (bootstrap-only height)"; tail -30 smoke-run.log; exit 1; }
      sleep 1
    done
    echo "  $(grep -m1 'verified split live' smoke-run.log | cut -c1-120)"
    echo "== wait for the wallet to see its coinbases =="
    i=0
    until [ "$(num "$(wallet_balance)")" != "0" ] && [ "$(num "$(wallet_balance)")" != "0.00000000" ]; do
      i=$((i + 1))
      [ "$i" -gt 200 ] && { echo "FAIL: miner-hd balance never left 0"; tail -10 smoke-run.log; exit 1; }
      sleep 1
    done
    echo "  miner-hd balance: $(wallet_balance)"
    ;;
  ibd)
    echo "== wait for public peers =="
    i=0
    until [ "$(num "$(chain_peers)")" -ge 1 ]; do
      i=$((i + 1))
      [ "$i" -gt 90 ] && { echo "FAIL: no public signet peers"; tail -30 smoke-run.log; exit 1; }
      sleep 1
    done
    echo "  peers: $(chain_peers)"
    echo "== wait for IBD to start (headers > 0) =="
    i=0
    until [ "$(num "$(chain_headers)")" -ge 1 ]; do
      i=$((i + 1))
      [ "$i" -gt 150 ] && { echo "FAIL: IBD never started (headers still 0)"; tail -30 smoke-run.log; exit 1; }
      sleep 1
    done
    h1=$(num "$(chain_headers)")
    sleep 15
    h2=$(num "$(chain_headers)")
    echo "  headers: $h1 -> $h2"
    [ "$h2" -gt "$h1" ] || { echo "FAIL: headers did not advance during IBD"; exit 1; }
    ;;
  advancing)
    echo "== wait for the chain to advance (the mining pipeline) =="
    i=0
    h1=$(num "$(chain_height)")
    until [ "$(num "$(chain_height)")" -gt "$h1" ]; do
      i=$((i + 1))
      [ "$i" -gt 200 ] && { echo "FAIL: the chain never advanced past $h1"; tail -30 smoke-run.log; exit 1; }
      sleep 1
    done
    echo "  height: $h1 -> $(chain_height)"
    ;;
esac

echo "== teardown =="
# set -e aborts before PASS when the sweep finds leftovers; the EXIT
# trap re-runs it harmlessly (and is the only sweep on FAIL paths).
sweep
echo "PASS ($NET)"
