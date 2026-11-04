#!/bin/sh
# logs.sh — tail every demo log side by side (missing files are skipped).
set -u
cd "$(dirname "$0")/.."
tail -f rbitcoin-node.log wallet-node.log qt-node.log pool_server.log \
  .gnostr/pool/.ipfs/ipfs-nodes.log smoke-run.log 2>/dev/null
