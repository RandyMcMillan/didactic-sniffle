#!/bin/bash
mkdir -p "$(pwd)/ffi/rust/data"
bitcoind -conf="$(pwd)/ffi/rust/bitcoin.conf" -datadir="$(pwd)/ffi/rust/data" -daemon
