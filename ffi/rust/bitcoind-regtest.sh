#!/bin/bash
mkdir -p "$(pwd)/data"
bitcoind -conf="$(pwd)/bitcoin.conf" -datadir="$(pwd)/data" -daemon
