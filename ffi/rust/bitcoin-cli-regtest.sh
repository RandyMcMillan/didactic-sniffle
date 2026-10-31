#!/bin/bash
CONF="$(pwd)/ffi/rust/bitcoin.conf"
DATADIR="$(pwd)/ffi/rust/data"

bitcoin-cli -conf="$CONF" -datadir="$DATADIR" createwallet "miner"
# Generate 101 blocks so coins are mature and we have a solid prev_hash tip
ADDR=$(bitcoin-cli -conf="$CONF" -datadir="$DATADIR" getnewaddress)
bitcoin-cli -conf="$CONF" -datadir="$DATADIR" generatetoaddress 101 "$ADDR"
