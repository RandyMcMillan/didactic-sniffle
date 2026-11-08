#!/bin/sh
# realworld-test.sh — acceptance probe for a DEPLOYED gnostr-pool cluster.
# Unlike smoke.sh (boots and tears down its own cluster), this assumes the
# stack is already running — the machine you just deployed to, or the local
# dev cluster — and answers one question: is it actually mining and paying?
#
# Exits nonzero when any check fails. Remote target:
#   REALWORLD_BASE=http://poolhost:8199 REALWORLD_CHAIN=poolhost:18443 \
#     REALWORLD_WALLET=poolhost:18643 ./scripts/realworld-test.sh
set -eu
cd "$(dirname "$0")/.."

echo "== build probe =="
cargo build --example realworld

echo "== probe =="
exec "$(cargo metadata --no-deps --format-version 1 \
  | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')/debug/examples/realworld"
