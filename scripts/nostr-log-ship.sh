#!/usr/bin/env bash
# nostr-log-ship.sh — pipe debug logs to the repo nostr account as
# NIP-04 DMs: encrypted (never public kind-1), readable from any client
# holding the repo seckey, and works across NATs with no mesh at all —
# the out-of-band channel for debugging mesh failures.
#
#   scripts/nostr-log-ship.sh <logfile> [more logs...]
#
# Tails each file, batches lines (flush every SHIP_INTERVAL secs or
# SHIP_MAX_CHARS chars, whichever first), and publishes each batch as
# one kind-4 DM to POOL_LOG_TO (default: the repo CI identity, whose
# seckey lives in the NOSTR_SECKEY repo secret). A fresh throwaway
# sender key is generated per run and printed — the reader filters by
# it. The first DM announces the run (id, host, files).
#
# Secret hygiene: lines matching the filter below are DROPPED (counted,
# and the count is reported in-band) — demo RPC creds and key material
# never leave the machine. Demo networks only, like everything here.
#
# Relay policy (measured 2026-12-08): kind-4 needs a relay that accepts
# AND serves fresh pubkeys — nos.lol leads; offchain.pub WoT-blocks
# fresh kind-4. Delivery is best-effort (relays are delivery, not
# storage): batches are small, paced, and retried across DM_RELAYS.
#
# Env: POOL_LOG_TO (receiver pubkey hex), DM_RELAYS (space-separated),
# SHIP_INTERVAL (default 10), SHIP_MAX_CHARS (default 1500),
# CIPFS_BIN (c-ipfs bin dir; default: the multimachine-test cache).
set -uo pipefail

POOL_LOG_TO="${POOL_LOG_TO:-43e7619df18728c937bff52c914173683fc26dd639c3114af415cb36b9b1cec5}"
DM_RELAYS="${DM_RELAYS:-wss://nos.lol wss://nostr.mom}"
SHIP_INTERVAL="${SHIP_INTERVAL:-10}"
SHIP_MAX_CHARS="${SHIP_MAX_CHARS:-1500}"
CIPFS_VERSION="${CIPFS_VERSION:-0.5.0}"
SECRET_FILTER='cookie|token|seckey|password|rpcauth|-----BEGIN'

[ $# -ge 1 ] || { echo "usage: $0 <logfile> [more logs...]" >&2; exit 2; }
for f in "$@"; do
    [ -f "$f" ] || { echo "error: $f not found" >&2; exit 2; }
done
command -v websocat >/dev/null || { echo "error: websocat not found" >&2; exit 1; }
command -v python3 >/dev/null || { echo "error: python3 not found" >&2; exit 1; }

# c-ipfs C binaries (c-gnostr does the DM encryption; the rust cipfs
# bin has no nostr surface). Same cache as multimachine-test.sh.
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
[ -x "$BIN/c-gnostr" ] || {
    echo "error: c-gnostr not in $BIN (run scripts/multimachine-test.sh once to cache the tarball, or set CIPFS_BIN)" >&2
    exit 1
}

RUNKEY=$(openssl rand -hex 32)
RUNPUB=$(python3 - "$RUNKEY" <<'EOF'
import sys
p = 0xFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFEFFFFFC2F
G = (0x79BE667EF9DCBBAC55A06295CE870B07029BFCDB2DCE28D959F2815B16F81798,
     0x483ADA7726A3C4655DA4FBFC0E1108A8FD17B448A68554199C47D08FFB10D4B8)
def add(A, B):
    if A is None: return B
    if B is None: return A
    (x1, y1), (x2, y2) = A, B
    if x1 == x2 and (y1 + y2) % p == 0: return None
    m = ((3 * x1 * x1) * pow(2 * y1, p - 2, p) if A == B
         else (y2 - y1) * pow(x2 - x1, p - 2, p)) % p
    x3 = (m * m - x1 - x2) % p
    return (x3, (m * (x1 - x3) - y1) % p)
def mul(k, P=G):
    R = None
    while k:
        if k & 1: R = P if R is None else add(R, P)
        P = add(P, P); k >>= 1
    return R
print(f"{mul(int(sys.argv[1], 16))[0]:064x}")
EOF
)
RUNID="$(hostname -s 2>/dev/null || echo host)-$(date +%s)"

echo "nostr-log-ship: run $RUNID"
echo "  sender pub : $RUNPUB   (filter the reader by this)"
echo "  receiver   : $POOL_LOG_TO"
echo "  relays     : $DM_RELAYS"
echo "  shipping   : $*"

send_dm() {  # send_dm <text> — best-effort: retry per relay, log rejects
    local envelope ok r
    envelope=$("$BIN/c-gnostr" --sec "$RUNKEY" --dm "$POOL_LOG_TO" \
        --content "$1" --envelope 2>/dev/null) || return 1
    for r in $DM_RELAYS; do
        # Public relays intermittently drop a valid EVENT with no OK
        # frame at all (observed 2026-12-09: same envelope NO-REPLY
        # three times, then accepted twice) — one retry absorbs most
        # of it; the reject line keeps the relay's reason visible.
        for _ in 1 2; do
            ok=$(printf '%s\n' "$envelope" | timeout 20 websocat -1 "$r" 2>/dev/null | head -2)
            printf '%s' "$ok" | grep -q ',true' && return 0
            sleep 2
        done
        echo "nostr-log-ship: $r no-accept: ${ok:-<silence>}" >&2
    done
    return 1
}

send_dm "nostr-log-ship run $RUNID start: $(uname -sm), files: $* (secret-filter active)" \
    || echo "warn: run-start DM not accepted by any relay" >&2

DROPPED=0
BATCH=""
flush() {
    [ -n "$BATCH" ] || return 0
    local note=""
    [ "$DROPPED" -gt 0 ] && note=" (dropped $DROPPED secret-ish lines)"
    send_dm "[${RUNID} $(date -u +%H:%M:%S)]$note
$BATCH" || echo "warn: batch DM not accepted" >&2
    DROPPED=0
    BATCH=""
}

# Tail all files, batch lines, flush on size OR on the read timeout
# (so a quiet log still ships its last lines on schedule).
tail -n 0 -F "$@" 2>/dev/null | while true; do
    IFS= read -r -t "$SHIP_INTERVAL" line
    rc=$?
    if [ "$rc" -gt 128 ]; then
        flush
        continue
    fi
    [ "$rc" -ne 0 ] && { flush; break; }   # EOF: tail died
    case "$line" in
        *"==> "*" <=="*) continue ;;   # tail's multi-file headers
    esac
    if printf '%s' "$line" | grep -qiE "$SECRET_FILTER"; then
        DROPPED=$((DROPPED + 1))
        continue
    fi
    BATCH="${BATCH:+$BATCH
}$line"
    [ "${#BATCH}" -ge "$SHIP_MAX_CHARS" ] && flush
done
