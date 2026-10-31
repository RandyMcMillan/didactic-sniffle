#!/bin/bash
bitcoin-cli -regtest -rpcuser=pleb -rpcpassword=pleb createwallet "miner"
# Generate 101 blocks so coins are mature and we have a solid prev_hash tip
ADDR=$(bitcoin-cli -regtest -rpcuser=pleb -rpcpassword=pleb getnewaddress)
bitcoin-cli -regtest -rpcuser=pleb -rpcpassword=pleb generatetoaddress 101 $ADDR
