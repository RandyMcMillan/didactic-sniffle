#!/bin/sh
# status.sh — one-screen health snapshot of the gnostr-pool demo stack:
# processes, chain tip (rbitcoin, rpc 18443), wallet sidecar balance
# (Core bitcoind, rpc 18643) and mempool size.
set -u
cd "$(dirname "$0")/.."

CLI=rbitcoin/third_party/bitcoin/build/bin/bitcoin-cli
[ -x "$CLI" ] || CLI=bitcoin-cli
AUTH="-rpcuser=pleb -rpcpassword=pleb"
field() { sed -n "s/.*\"$2\":\($3\).*/\1/p" "$1" | head -1; }

echo "== processes =="
pgrep -fl 'rbitcoin-node|gnostr-pool|pool_server|cpu_miner_sv2|bitcoin-qt.*data-qt|bitcoind.*data-wallet' \
  2>/dev/null || echo "  (none)"

echo "== chain node (rbitcoin, rpc 18443) =="
if "$CLI" -regtest $AUTH -rpcport=18443 getblockchaininfo >/tmp/gp-status-chain.json 2>/dev/null; then
  echo "  chain:   $(field /tmp/gp-status-chain.json '\(chain\|blocks\|headers\)' '[a-z0-9]*' | paste -sd' ' -)"
else
  echo "  DOWN"
fi

echo "== wallet sidecar (Core bitcoind, rpc 18643) =="
if "$CLI" -regtest $AUTH -rpcport=18643 -rpcwallet=miner-hd getwalletinfo >/tmp/gp-status-wallet.json 2>/dev/null; then
  echo "  balance: $(field /tmp/gp-status-wallet.json balance '[0-9.]*') BTC (miner-hd)"
else
  echo "  DOWN (or wallet miner-hd not loaded)"
fi

echo "== mempool (chain node) =="
if "$CLI" -regtest $AUTH -rpcport=18443 getmempoolinfo >/tmp/gp-status-mempool.json 2>/dev/null; then
  echo "  txs: $(field /tmp/gp-status-mempool.json size '[0-9]*')  bytes: $(field /tmp/gp-status-mempool.json bytes '[0-9]*')"
else
  echo "  DOWN"
fi
