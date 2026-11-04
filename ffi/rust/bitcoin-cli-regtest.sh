#!/bin/bash
# Node settings hardcoded (no conf file) — same values as run-bitcoin-miner.sh.
DATADIR="$(pwd)/data"
CLI=(bitcoin-cli -regtest -datadir="$DATADIR" -rpcuser=pleb -rpcpassword=pleb -rpcport=18443)

"${CLI[@]}" createwallet "miner"
# Generate 101 blocks so coins are mature and we have a solid prev_hash tip
ADDR=$("${CLI[@]}" -rpcwallet=miner getnewaddress)
"${CLI[@]}" generatetoaddress 101 "$ADDR"
