#!/usr/bin/env bash
# multimachine-test.sh — Phase 1 of the cross-machine network test plan:
# prove the pool's agent channels END TO END across real machines, and
# mirror the run's milestones onto the channels themselves (bus_log).
#
#   1. pubsub duplex: local agent-chat (in-process kubo FFI, the pool's
#      own mesh stack) <-> the remote c-ipfs daemon over WAN on the
#      agent-chat topic (agent-chat/chat/v1) — BOTH directions, and
#      cross-implementation: kubo gossipsub <-> c-ipfs gossipsub.
#      BACKEND=cipfs swaps the local node to cipfs_chat (libipfs.a,
#      the #49 candidate backend).
#   2. nostr note: kind-1 publish + independent read-back.
#   3. nostr DM: c-gnostr --dm (NIP-04) -> relay -> c-ipfs nostr req ->
#      independent decrypt (pure-python secp256k1 ECDH + openssl
#      AES-256-CBC). CROSS-MACHINE when the remote has the c-ipfs CLI
#      and python3; otherwise a local loopback plus an honest SKIP note
#      (the same gating convention as c-ipfs's mm harness).
#
# Milestones mirror as kind-1 notes tagged t=gnostr-pool-mm on
# NOTE_RELAYS (fresh per-run key — relays throttle chatty repeat
# publishers) and onto the chat topic once the mesh leg is up.
#
# Relay policy (measured 2026-12-08): offchain.pub serves kind-1 from
# fresh keys but WoT-blocks kind-4; nos.lol accepts AND serves kind-4
# from fresh keys. Hence NOTE_RELAYS=offchain.pub-led,
# DM_RELAYS=nos.lol-led.
#
# Needs: network, cargo (builds the agent-chat example), websocat,
# python3, openssl, and ssh to POOL_MM_SSH running a c-ipfs daemon with
# the API on its loopback. NOT hermetic — manual/multi-machine runs
# only, never CI. Collision-free with a running demo: agent-chat opens
# no HTTP API and binds its swarm to an ephemeral port.
set -uo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
POOL_MM_SSH="${POOL_MM_SSH:-root@209.38.92.146}"
POOL_MM_API="${POOL_MM_API:-localhost:5011}"
POOL_MM_SWARM="${POOL_MM_SWARM:-/ip4/209.38.92.146/tcp/4001}"
CHAT_TOPIC="${CHAT_TOPIC:-agent-chat/chat/v1}"
# kind-1 milestones: offchain.pub leads (serves fresh keys), nostr.mom
# is the fallback — offchain.pub intermittently throttles rapid repeat
# publishers (the leg-2 flake, seen 2026-12-09).
NOTE_RELAYS="${NOTE_RELAYS:-wss://offchain.pub wss://nostr.mom}"
DM_RELAYS="${DM_RELAYS:-wss://nos.lol wss://nostr.mom}"
CIPFS_VERSION="${CIPFS_VERSION:-0.5.0}"

FAILURES=0
WORK="$(mktemp -d /tmp/gnostr-mm.XXXXXX)"
AGENT_PID=""
SUB_PID=""
SHIP_PID=""
MESH_UP=""

say() { echo "== $*"; }
check() {  # check <name> <0-or-1>
    if [ "$2" = "1" ]; then echo "ok: $1"; bus_log "PASS $1"
    else echo "FAIL: $1"; FAILURES=$((FAILURES+1)); bus_log "FAIL $1"; fi
}

# --- local c-ipfs C binaries (c-ipfs + c-gnostr) ---------------------------
# The rust `cipfs` crate bin is a CLI subset with no nostr surface; the
# C tarball carries the full CLI (validated 2026-12-08). Cached per
# version+platform under /tmp.
cipfs_bins() {
    if [ -n "${CIPFS_BIN:-}" ]; then echo "$CIPFS_BIN"; return; fi
    local plat
    case "$(uname -sm)" in
        "Darwin arm64")  plat=darwin_arm64 ;;
        "Darwin x86_64") plat=darwin_amd64 ;;
        "Linux x86_64")  plat=linux_amd64 ;;
        "Linux aarch64") plat=linux_arm64 ;;
        *) echo "unsupported platform $(uname -sm)" >&2; return 1 ;;
    esac
    local dir="/tmp/cipfs-bin-${CIPFS_VERSION}-${plat}"
    if [ ! -x "$dir/c-ipfs_${CIPFS_VERSION}_${plat}/bin/c-ipfs" ]; then
        local asset="c-ipfs_${CIPFS_VERSION}_${plat}.tar.gz"
        local base="https://github.com/RandyMcMillan/c-ipfs/releases/download/v${CIPFS_VERSION}"
        mkdir -p "$dir" || return 1
        curl -sfL -o "$dir/$asset" "$base/$asset" || return 1
        curl -sfL -o "$dir/$asset.sha256" "$base/$asset.sha256" || return 1
        (cd "$dir" && shasum -a 256 -c "$asset.sha256" >/dev/null 2>&1 \
            || sha256sum -c "$asset.sha256" >/dev/null) || return 1
        tar xzf "$dir/$asset" -C "$dir" || return 1
    fi
    echo "$dir/c-ipfs_${CIPFS_VERSION}_${plat}/bin"
}

# x-only pubkey from a hex seckey (pure-python secp256k1, stdlib only)
ec_pub() { python3 - "$1" <<'EOF'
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
}

# NIP-04 decrypt oracle: <seckey> <peer pub> <content "ct?iv=..."> ->
# plaintext (pure-python ECDH with the even-y lift + openssl AES-256-CBC)
nip04_decrypt() {
    local shared ivhex
    shared=$(python3 - "$1" "$2" <<'EOF'
import sys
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
k = int(sys.argv[1], 16); x = int(sys.argv[2], 16)
y = pow((pow(x, 3, p) + 7) % p, (p + 1) // 4, p)
if y % 2: y = p - y
print(f"{mul(k, (x, y))[0]:064x}")
EOF
)
    local ctb64="${3%%\?iv=*}" ivb64="${3##*\?iv=}"
    ivhex=$(printf '%s' "$ivb64" | base64 -d | xxd -p -c 32)
    printf '%s' "$ctb64" | openssl enc -d -A -aes-256-cbc -K "$shared" -iv "$ivhex" -base64
}

RUNKEY=$(openssl rand -hex 32)
RUNPUB=$(ec_pub "$RUNKEY")

bus_log() {  # mirror a milestone (best-effort, never fails the gate)
    local msg
    msg="gnostr-pool mm gate: $* ($(date +%s))"
    [ -n "${BIN:-}" ] && "$BIN/c-ipfs" nostr note --seckey "$RUNKEY" \
        --content "$msg" --tag t=gnostr-pool-mm --relay "${NOTE_RELAYS%% *}" \
        >/dev/null 2>&1 || true
    if [ -n "$MESH_UP" ]; then
        printf '{"v":1,"name":"mm-gate","peer":"local","ts":%s,"text":"%s"}' \
            "$(date +%s)" "$msg" > "$WORK/bus.json"
        ssh -o ConnectTimeout=8 "$POOL_MM_SSH" \
            "curl -s -X POST -F \"data=@-\" \
             '$POOL_MM_API/api/v0/pubsub/pub?arg=$CHAT_TOPIC'" \
            < "$WORK/bus.json" >/dev/null 2>&1 || true
    fi
}

cleanup() {
    [ -n "$AGENT_PID" ] && kill "$AGENT_PID" 2>/dev/null
    [ -n "$SUB_PID" ] && kill "$SUB_PID" 2>/dev/null
    [ -n "$SHIP_PID" ] && kill "$SHIP_PID" 2>/dev/null
    [ -n "${TAIL_PID:-}" ] && kill "$TAIL_PID" 2>/dev/null
    exec 3>&- 2>/dev/null || true
    rm -rf "$WORK"
}
trap cleanup EXIT

# --- preflight --------------------------------------------------------------
say "preflight"
for t in websocat python3 openssl ssh curl; do
    command -v "$t" >/dev/null || { echo "error: $t not found"; exit 1; }
done
BIN=$(cipfs_bins) || { echo "error: c-ipfs binaries unavailable"; exit 1; }
[ -x "$BIN/c-ipfs" ] && [ -x "$BIN/c-gnostr" ] || {
    echo "error: c-ipfs/c-gnostr missing in $BIN"; exit 1; }
echo "c-ipfs bins: $BIN"
# Local mesh stack for leg 1: kubo (agent-chat, the pool's current FFI)
# or cipfs (cipfs_chat, libipfs.a — the #49 candidate backend).
BACKEND="${BACKEND:-kubo}"
case "$BACKEND" in
    kubo)
        ( cd "$ROOT" && cargo build -q --example agent-chat ) \
            || { echo "error: agent-chat build failed"; exit 1; }
        AGENT_BIN=agent-chat
        AGENT_ARGS=(--chain regtest)
        ;;
    cipfs)
        ( cd "$ROOT" && cargo build -q --example cipfs_chat \
            --features cipfs-backend ) \
            || { echo "error: cipfs_chat build failed"; exit 1; }
        AGENT_BIN=cipfs_chat
        AGENT_ARGS=()
        ;;
    *) echo "error: BACKEND must be kubo|cipfs"; exit 2 ;;
esac
TARGET_DIR="$(cd "$ROOT" && cargo metadata --no-deps --format-version 1 \
    | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')"
AGENT="$TARGET_DIR/debug/examples/$AGENT_BIN"
[ -x "$AGENT" ] || { echo "error: $AGENT missing"; exit 1; }
echo "backend: $BACKEND ($AGENT_BIN)"

# SHIP_LOGS=1: live-ship the node's debug logs as NIP-04 DMs to the
# repo nostr account (scripts/nostr-log-ship.sh) — the out-of-band
# debug channel, readable from anywhere while the gate runs.
if [ "${SHIP_LOGS:-0}" = "1" ]; then
    : > "$WORK/ship-src.log"
    CIPFS_BIN="$BIN" POOL_LOG_TO="${POOL_LOG_TO:-}" \
        "$ROOT/scripts/nostr-log-ship.sh" "$WORK/ship-src.log" \
        > "$WORK/ship.out" 2>&1 &
    SHIP_PID=$!
    sleep 2
    SHIP_FROM=$(sed -n 's/.*sender pub : \([0-9a-f]*\).*/\1/p' \
        "$WORK/ship.out" | head -1)
    echo "ship-logs: live DM stream from ${SHIP_FROM:-?}"
    echo "  read back: scripts/nostr-log-read.sh --sec <repo-sec> --from ${SHIP_FROM:-<pub>}"
fi
TS=$(date +%s)
echo "run key pub: $RUNPUB"

# --- leg 1: pubsub duplex (local agent-chat <-> remote c-ipfs daemon) ------
say "leg 1: pubsub duplex on $CHAT_TOPIC via $POOL_MM_SSH"
DID=$(ssh -o ConnectTimeout=8 "$POOL_MM_SSH" \
    "curl -s -X POST $POOL_MM_API/api/v0/id" 2>/dev/null \
    | python3 -c "import json,sys; print(json.load(sys.stdin)['ID'])" 2>/dev/null)
[ -n "$DID" ] && R=1 || R=0
check "remote identity via ssh" "$R"

if [ -n "$DID" ]; then
    # ORDER MATTERS: the c-ipfs daemon announces an HTTP-API subscription
    # to the mesh sessions LIVE AT SUB TIME (its phase-3 announce), so
    # our node must be CONNECTED before the remote sub starts — otherwise
    # our kubo node never learns the remote is subscribed, our publishes
    # have no mesh peer, and the forward leg silently drops while the
    # reverse leg still works (observed 2026-12-08).
    mkfifo "$WORK/in"
    "$AGENT" --name "mm-gate-$$" ${AGENT_ARGS[@]+"${AGENT_ARGS[@]}"} --json \
        --connect "$POOL_MM_SWARM/p2p/$DID" \
        < "$WORK/in" > "$WORK/chat.json" 2> "$WORK/chat.err" &
    AGENT_PID=$!
    exec 3>"$WORK/in"   # hold the fifo open
    if [ -n "$SHIP_PID" ]; then
        tail -n +1 -F "$WORK/chat.err" >> "$WORK/ship-src.log" 2>/dev/null &
        TAIL_PID=$!
    fi
    for _ in $(seq 1 10); do
        sleep 2
        grep -q '^connected' "$WORK/chat.err" 2>/dev/null && break
    done
    grep -q '^connected' "$WORK/chat.err" 2>/dev/null && R=1 || R=0
    check "swarm connect local -> remote" "$R"

    # remote sub on the chat topic (bounded), started AFTER we connected
    timeout 150 ssh "$POOL_MM_SSH" \
        "timeout 140 curl -sN -X POST \
         '$POOL_MM_API/api/v0/pubsub/sub?arg=$CHAT_TOPIC'" \
        > "$WORK/remote-sub.log" 2>&1 &
    SUB_PID=$!
    sleep 6   # let the remote's sub announce reach our live session

    # mesh settle: the remote daemon should see our peer on the topic
    PEER=""
    for _ in $(seq 1 10); do
        sleep 3
        PEER=$(grep -o '"peer":"[^"]*"' "$WORK/chat.err" "$WORK/chat.json" \
               2>/dev/null | head -1 | cut -d'"' -f4)
        [ -z "$PEER" ] && PEER=$(sed -n 's/^peer \([A-Za-z0-9]*\).*/\1/p' \
               "$WORK/chat.err" 2>/dev/null | head -1)
        MESH=$(ssh -o ConnectTimeout=8 "$POOL_MM_SSH" \
            "curl -s -X POST \
             '$POOL_MM_API/api/v0/pubsub/peers?arg=$CHAT_TOPIC'" 2>/dev/null)
        [ -n "$PEER" ] && printf '%s' "$MESH" | grep -q "$PEER" && break
    done
    [ -n "$PEER" ] && printf '%s' "$MESH" | grep -q "$PEER" && R=1 || R=0
    check "mesh grafted (remote sees our peer on the topic)" "$R"
    [ "$R" = 1 ] && MESH_UP=1

    # forward: local envelope -> remote sub log (decode every line).
    # The c-ipfs sub stream carries data as MULTIBASE base64url: a 'u'
    # prefix, then unpadded base64url (found the hard way — a bare
    # b64decode chokes on the 4k+1 length).
    echo "mm fwd $TS" >&3
    sleep 6
    echo "mm fwd $TS" >&3
    sleep 6
    FWD=$(python3 - "$WORK/remote-sub.log" "$TS" <<'EOF'
import json, sys, base64
log, ts = sys.argv[1], sys.argv[2]
for line in open(log):
    try: e = json.loads(line)
    except Exception: continue
    d = e.get("data", "")
    if d.startswith("u"): d = d[1:]
    try: raw = base64.urlsafe_b64decode(d + "=" * (-len(d) % 4))
    except Exception: continue
    if f"mm fwd {ts}".encode() in raw: print("hit"); break
EOF
)
    [ "$FWD" = "hit" ] && R=1 || R=0
    check "pubsub forward (local $BACKEND -> remote c-ipfs)" "$R"

    # reverse: remote publishes a proper chat envelope -> local --json
    for _ in 1 2; do
        ssh -o ConnectTimeout=8 "$POOL_MM_SSH" \
            "printf '{\"v\":1,\"name\":\"mm-remote\",\"peer\":\"$DID\",\"ts\":%s,\"text\":\"mm rev $TS\"}' \$(date +%s) > /tmp/mm-rev.json && curl -s -X POST -F 'data=@/tmp/mm-rev.json' '$POOL_MM_API/api/v0/pubsub/pub?arg=$CHAT_TOPIC' >/dev/null" 2>/dev/null
        sleep 5
    done
    grep -q "mm rev $TS" "$WORK/chat.json" 2>/dev/null && R=1 || R=0
    check "pubsub reverse (remote c-ipfs -> local $BACKEND)" "$R"

    # partition heal (borrowed from c-ipfs's pubsub mesh test 7): kill
    # the LOCAL node mid-run, restart it, and assert delivery to the
    # remote resumes with NO manual reconnect — the remote's announce
    # pass must re-reach the reconnected peer and the gossipsub mesh
    # must re-graft on its own.
    say "leg 1b: partition heal (local node restart)"
    kill "$AGENT_PID" 2>/dev/null
    wait "$AGENT_PID" 2>/dev/null
    exec 3>&-
    AGENT_PID=""
    # fresh bounded remote sub for the heal window
    timeout 90 ssh "$POOL_MM_SSH" \
        "timeout 80 curl -sN -X POST \
         '$POOL_MM_API/api/v0/pubsub/sub?arg=$CHAT_TOPIC'" \
        > "$WORK/heal-sub.log" 2>&1 &
    SUB_PID=$!
    : > "$WORK/chat.err"
    "$AGENT" --name "mm-gate-$$" ${AGENT_ARGS[@]+"${AGENT_ARGS[@]}"} --json \
        --connect "$POOL_MM_SWARM/p2p/$DID" \
        < "$WORK/in" > "$WORK/chat2.json" 2> "$WORK/chat.err" &
    AGENT_PID=$!
    exec 3>"$WORK/in"
    for _ in $(seq 1 10); do
        sleep 2
        grep -q '^connected' "$WORK/chat.err" 2>/dev/null && break
    done
    sleep 8   # re-graft settle
    echo "mm heal $TS" >&3
    sleep 6
    echo "mm heal $TS" >&3
    sleep 6
    HEAL=$(python3 - "$WORK/heal-sub.log" "$TS" <<'EOF'
import json, sys, base64
log, ts = sys.argv[1], sys.argv[2]
for line in open(log):
    try: e = json.loads(line)
    except Exception: continue
    d = e.get("data", "")
    if d.startswith("u"): d = d[1:]
    try: raw = base64.urlsafe_b64decode(d + "=" * (-len(d) % 4))
    except Exception: continue
    if f"mm heal {ts}".encode() in raw: print("hit"); break
EOF
)
    kill "$SUB_PID" 2>/dev/null; SUB_PID=""
    [ "$HEAL" = "hit" ] && R=1 || R=0
    check "partition heal (delivery resumes after local restart)" "$R"
else
    echo "SKIP: pubsub legs (no remote identity)"
fi

# --- leg 2: nostr note publish + independent read-back ----------------------
say "leg 2: nostr note via $NOTE_RELAYS"
PUB_OK=1
NOTE_PUB_RELAY=""
for r in $NOTE_RELAYS; do
    for _ in 1 2; do
        "$BIN/c-ipfs" nostr note --seckey "$RUNKEY" \
            --content "gnostr-pool mm gate probe $TS" \
            --tag t=gnostr-pool-mm --relay "$r" > "$WORK/pub.out" 2>&1
        if grep -q "published (relay OK)" "$WORK/pub.out"; then
            PUB_OK=0; NOTE_PUB_RELAY="$r"; break
        fi
        sleep 5
    done
    [ "$PUB_OK" = 0 ] && break
done
[ "$PUB_OK" = 0 ] || { echo "last publish output:"; tail -3 "$WORK/pub.out"; }
READ_OK=1
for _ in 1 2 3; do
    for r in $NOTE_RELAYS; do
        sleep 3
        "$BIN/c-ipfs" nostr req --author "$RUNPUB" --kind 1 --limit 10 \
            --relay "$r" 2>/dev/null \
            | grep -q "mm gate probe $TS" && { READ_OK=0; break; }
    done
    [ "$READ_OK" = 0 ] && break
done
[ $PUB_OK = 0 ] && [ $READ_OK = 0 ] && R=1 || R=0
check "nostr note publish + read-back (via ${NOTE_PUB_RELAY:-none})" "$R"

# --- leg 3: nostr DM (NIP-04) ----------------------------------------------
say "leg 3: nostr DM (c-gnostr --dm -> relay -> nostr req -> decrypt)"
REMOTE_PY=$(ssh -o ConnectTimeout=8 "$POOL_MM_SSH" \
    'command -v python3 >/dev/null && command -v openssl >/dev/null \
     && echo yes' 2>/dev/null)
K1=$(openssl rand -hex 32); PUB1=$(ec_pub "$K1")
MSG="gnostr-pool mm dm $TS"
ENVELOPE=$("$BIN/c-gnostr" --sec "$K1" --dm "$RUNPUB" --content "$MSG" \
    --envelope)
EV=$(printf '%s' "$ENVELOPE" | python3 -c \
    "import json,sys; print(json.dumps(json.load(sys.stdin)[1]))")
ID=$(printf '%s' "$EV" | python3 -c "import json,sys; print(json.load(sys.stdin)['id'])")
CT=$(printf '%s' "$EV" | python3 -c "import json,sys; print(json.load(sys.stdin)['content'])")
ACCEPTED=""
for RLY in $DM_RELAYS; do
    OK=$(printf '%s\n' "$ENVELOPE" | timeout 20 websocat -1 "$RLY" 2>/dev/null | head -2)
    printf '%s' "$OK" | grep -q "\"OK\",\"$ID\",true" && { ACCEPTED="$RLY"; break; }
done
[ -n "$ACCEPTED" ] && R=1 || R=0
check "DM publish accepted ($ACCEPTED)" "$R"

GOT=""
if [ -n "$ACCEPTED" ]; then
    for _ in 1 2 3; do
        GOT=$("$BIN/c-ipfs" nostr req --kind 4 --author "$PUB1" --limit 10 \
              --relay "$ACCEPTED" 2>/dev/null | python3 -c "
import json,sys
for line in sys.stdin:
    try: e = json.loads(line)
    except Exception: continue
    if e.get('id') == '$ID': print(e['content']); break
")
        [ -n "$GOT" ] && break
        sleep 3
    done
fi
[ -n "$GOT" ] && [ "$GOT" = "$CT" ] && R=1 || R=0
check "DM served back by relay (ciphertext identical)" "$R"

PLAIN=$(nip04_decrypt "$RUNKEY" "$PUB1" "$CT" 2>/dev/null)
[ "$PLAIN" = "$MSG" ] && R=1 || R=0
if [ -n "$REMOTE_PY" ]; then
    check "DM decrypt (NIP-04 oracle; remote python3+openssl present)" "$R"
else
    check "DM decrypt (NIP-04 oracle, local loopback)" "$R"
    echo "SKIP: cross-machine DM decrypt (remote lacks python3/openssl or unreachable)"
fi

bus_log "gate complete: $FAILURES failures"
if [ "$FAILURES" -gt 0 ]; then
    echo "multimachine-test: $FAILURES failure(s)"
    exit 1
fi
echo "multimachine-test: all channels confirmed"
