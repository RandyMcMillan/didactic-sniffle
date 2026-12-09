#!/usr/bin/env bash
# nostr-log-read.sh — read back what nostr-log-ship.sh shipped: fetch
# the kind-4 DMs a shipper sent to you, decrypt each (NIP-04: pure-
# python secp256k1 ECDH with the even-y lift + openssl AES-256-CBC —
# the c-ipfs CLI has no decrypt verb yet), print them oldest-first.
#
#   scripts/nostr-log-read.sh --sec <hex> [--from <shipper-pub>]
#                             [--since <unix-ts>] [--relay <wss>...]
#
# --sec is YOUR seckey (the receiver the shipper DMed — e.g. the repo
# CI identity whose seckey lives in NOSTR_SECKEY). --from filters to
# one shipper's printed sender pub. Without --relay, the DM relay set
# leads with nos.lol (offchain.pub WoT-blocks fresh kind-4).
set -uo pipefail

SEC=""
FROM=""
SINCE=$(( $(date +%s) - 86400 ))
RELAYS="wss://nos.lol wss://nostr.mom"
while [ $# -gt 0 ]; do
    case "$1" in
        --sec) SEC="$2"; shift 2 ;;
        --from) FROM="$2"; shift 2 ;;
        --since) SINCE="$2"; shift 2 ;;
        --relay) RELAYS="$2"; shift 2 ;;
        *) echo "usage: $0 --sec <hex> [--from <pub>] [--since <ts>] [--relay <wss>]" >&2; exit 2 ;;
    esac
done
[ -n "$SEC" ] || { echo "error: --sec is required" >&2; exit 2; }
command -v python3 >/dev/null || { echo "error: python3 not found" >&2; exit 1; }

# c-ipfs binary for `nostr req` (same cache as the shipper)
CIPFS_VERSION="${CIPFS_VERSION:-0.4.2}"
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
[ -x "$BIN/c-ipfs" ] || { echo "error: c-ipfs not in $BIN" >&2; exit 1; }

# your pubkey (to address the REQ) — pure-python secp256k1
MYPUB=$(python3 - "$SEC" <<'EOF'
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

# REQ filters: kind 4 to me; the c-ipfs req verb filters author/kind/
# since — the #p-tag filter is applied locally after fetch.
ARGS=(nostr req --kind 4 --since "$SINCE")
[ -n "$FROM" ] && ARGS+=(--author "$FROM")
for r in $RELAYS; do ARGS+=(--relay "$r"); done

PYWORK=$(mktemp /tmp/nostr-log-read.XXXXXX.py)
trap 'rm -f "$PYWORK"' EXIT
cat > "$PYWORK" <<'EOF'
import json, subprocess, sys
sec, mypub = sys.argv[1], sys.argv[2]
p = 0xFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFEFFFFFC2F
def add(A, B):
    if A is None: return B
    if B is None: return A
    (x1, y1), (x2, y2) = A, B
    if x1 == x2 and (y1 + y2) % p == 0: return None
    m = ((3 * x1 * x1) * pow(2 * y1, p - 2, p) if A == B
         else (y2 - y1) * pow(x2 - x1, p - 2, p)) % p
    x3 = (m * m - x1 - x2) % p
    return (x3, (m * (x1 - x3) - y1) % p)
def mul(k, P):
    R = None
    while k:
        if k & 1: R = P if R is None else add(R, P)
        P = add(P, P); k >>= 1
    return R
k = int(sec, 16)
events = []
for line in sys.stdin:
    try: e = json.loads(line)
    except Exception: continue
    if e.get("kind") != 4: continue
    if not any(t[:2] == ["p", mypub] for t in e.get("tags", [])): continue
    events.append(e)
events.sort(key=lambda e: e.get("created_at", 0))
import base64
for e in events:
    try:
        x = int(e["pubkey"], 16)
        y = pow((pow(x, 3, p) + 7) % p, (p + 1) // 4, p)
        if y % 2: y = p - y
        shared = f"{mul(k, (x, y))[0]:064x}"
        ct, iv = e["content"].split("?iv=")
        out = subprocess.run(
            ["openssl", "enc", "-d", "-A", "-base64", "-aes-256-cbc",
             "-K", shared, "-iv",
             base64.b64decode(iv).hex()],
            input=ct.encode(), capture_output=True)
        body = out.stdout.decode(errors="replace")
        ts = e.get("created_at", 0)
        print(f"--- {e['pubkey'][:12]} @ {ts} ---")
        print(body)
    except Exception as ex:
        print(f"--- {e.get('pubkey','?')[:12]} undecryptable: {ex} ---")
EOF

echo "nostr-log-read: my pub $MYPUB, since $SINCE, relays: $RELAYS" >&2
"$BIN/c-ipfs" "${ARGS[@]}" 2>/dev/null | python3 "$PYWORK" "$SEC" "$MYPUB"
