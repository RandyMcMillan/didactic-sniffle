#!/bin/bash
# Node settings hardcoded (no conf file) — same values as the gnostr-pool
# orchestrator (src/main.rs).
mkdir -p "$(pwd)/data"
bitcoind -regtest -listen=1 -server=1 -datadir="$(pwd)/data" \
    -rpcuser=pleb -rpcpassword=pleb -fallbackfee=0.00001 \
    -port=18444 -rpcport=18443 -daemon
