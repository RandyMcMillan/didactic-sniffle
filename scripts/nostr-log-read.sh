#!/usr/bin/env bash
# nostr-log-read.sh — read back what nostr-log-ship.sh shipped, now by
# DOGFOODING the c-ipfs rust CLI: `cipfs nostr dm recv` queries the
# relays, gates on the p-tag client-side, decrypts NIP-04 (kind 4) and
# unwraps gift-wrap (kind 1059), and prints one "<sender> <kind> <text>"
# line per event (newlines flattened). This replaced the hand-rolled
# oracle (pure-python secp256k1 ECDH + openssl AES-256-CBC) when cipfs
# 0.5.0 shipped the verbs — the tarball's rust binary carries them.
#
#   scripts/nostr-log-read.sh --sec <hex> [--from <pub>]
#                             [--limit <n>] [--relay <wss>...]
#
# --sec is YOUR seckey (the receiver the shipper DMed — e.g. the repo
# CI identity whose seckey lives in NOSTR_SECKEY). --from filters to
# one shipper's printed sender pub. Default relays lead with nos.lol
# (offchain.pub WoT-blocks fresh kind-4; measured 2026-12-08).
set -uo pipefail

SEC=""
FROM=""
LIMIT=100
RELAYS="wss://nos.lol wss://nostr.mom"
while [ $# -gt 0 ]; do
    case "$1" in
        --sec) SEC="$2"; shift 2 ;;
        --from) FROM="$2"; shift 2 ;;
        --limit) LIMIT="$2"; shift 2 ;;
        --relay) RELAYS="$2"; shift 2 ;;
        *) echo "usage: $0 --sec <hex> [--from <pub>] [--limit <n>] [--relay <wss>]" >&2; exit 2 ;;
    esac
done
[ -n "$SEC" ] || { echo "error: --sec is required" >&2; exit 2; }

# The rust `cipfs` binary from the release tarball (same cache as the
# shipper; 0.5.0+ carries the dm verbs).
CIPFS_VERSION="${CIPFS_VERSION:-0.5.0}"
if [ -n "${CIPFS_BIN:-}" ]; then
    BIN="$CIPFS_BIN"
else
    plat=""
    case "$(uname -sm)" in
        "Darwin arm64")  plat=darwin_arm64 ;;
        "Darwin x86_64") plat=darwin_amd64 ;;
        "Linux x86_64")  plat=linux_amd64 ;;
        "Linux aarch64") plat=linux_arm64 ;;
        *) echo "error: unsupported platform $(uname -sm)" >&2; exit 1 ;;
    esac
    BIN="/tmp/cipfs-bin-${CIPFS_VERSION}-${plat}/c-ipfs_${CIPFS_VERSION}_${plat}/bin"
fi
[ -x "$BIN/cipfs" ] || { echo "error: rust cipfs CLI not in $BIN (need the 0.5.0+ tarball)" >&2; exit 1; }

ARGS=(nostr dm recv --seckey "$SEC" --limit "$LIMIT")
[ -n "$FROM" ] && ARGS+=(--with "$FROM")
for r in $RELAYS; do ARGS+=(--relay "$r"); done

echo "nostr-log-read: relays: $RELAYS${FROM:+ from: $FROM}" >&2
"$BIN/cipfs" "${ARGS[@]}"
