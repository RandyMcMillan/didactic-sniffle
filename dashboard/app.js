/* gnostr-pool dashboard — zero-dependency vanilla JS.
 * Talks to the same-origin Kubo CoreAPI (/api/v0) served by the FFI node.
 * All Kubo RPC calls are POST; pubsub/sub is a long-lived NDJSON stream.
 */

"use strict";

// The pool topic bases (unscoped legacy form). The wire topics are
// chain-scoped — gnostr-pool/<kind>/v1/<chain> — and poolTopics() appends
// the chain learned from OUR OWN agent string (the dashboard node stamps
// gnostr/pool/v1/<chain> on /api/v0/id), so the page follows the mesh it
// belongs to even when nothing has heartbeated yet.
const POOL_TOPICS = [
    "gnostr-pool/shares/v1",
    "gnostr-pool/templates/v1",
    "gnostr-pool/blocks/v1",
    "gnostr-pool/control/v1",
    "gnostr-pool/mempool/v1",
    "gnostr-pool/hashrate/v1",
];

// Topic colors keyed by KIND, not the full topic name: the chain suffix
// varies (and the private --protocol namespace replaces v1 with a key),
// so exact-string keys would always miss on a scoped mesh.
const TOPIC_COLORS = {
    "shares": "#00e676",
    "templates": "#00b0ff",
    "blocks": "#ffab40",
    "control": "#e040fb",
    "mempool": "#ffd740",
    "hashrate": "#7c4dff",
    "transactions": "#18ffff",
};

// The chain component of our own agent string
// The chain this dashboard's node is wired for. The orchestrator joined
// the node to the chain-scoped topics at spawn (Dashboard::start), so
// the node's OWN subscription list is the source of truth — NOT the
// agent string: the vendored kubo fork overrides AgentVersion with its
// own version string ("gnostr-pool/0.43.1") and never carries the
// suffix.
let wireChain = "";

async function detectChain() {
    try {
        const ls = await apiJson("/pubsub/ls");
        for (const raw of ls.Strings || []) {
            const t = decodeTopic(raw);
            const m = t.match(/^gnostr-pool\/control\/v1\/(.+)$/);
            if (m) return m[1];
        }
    } catch { /* API not answering yet; the caller retries */ }
    return "";
}

// The wire topics for THIS mesh: the bases plus the chain suffix.
function poolTopics() {
    return POOL_TOPICS.map((t) => (wireChain ? t + "/" + wireChain : t));
}

// The topic kind — "shares" for gnostr-pool/shares/v1, .../v1/regtest and
// the private gnostr-pool/shares/<key> forms alike; the string itself for
// anything unrecognized.
function topicKind(t) {
    const m = t.match(/^gnostr-pool\/(\w+)(?:\/|$)/);
    return m && TOPIC_COLORS[m[1]] ? m[1] : t;
}

function topicColor(t) {
    return TOPIC_COLORS[topicKind(t)] || THEME.dim;
}

// Theme: canvas drawing reads the same CSS custom properties the page uses,
// so the graphs follow the system light/dark scheme (prefers-color-scheme)
// automatically. Cached in THEME; refreshed when the scheme flips, which
// also redraws the mesh (the mempool canvas redraws every frame anyway).
let THEME = {};
function refreshTheme() {
    const cs = getComputedStyle(document.documentElement);
    const v = (n, fb) => cs.getPropertyValue(n).trim() || fb;
    THEME = {
        fg: v("--fg", "#c9d4e3"),
        dim: v("--dim", "#7d8794"),
        panel: v("--panel", "#161b22"),
        border: v("--border", "#2a3038"),
        accent: v("--accent", "#00e676"),
        accent2: v("--accent2", "#00b0ff"),
        onAccent: v("--on-accent", "#04140a"),
        selfFill: v("--node-self-fill", "#00331a"),
        meshPeer: v("--mesh-peer", "#58a6ff"),
        chainForeign: v("--chain-foreign", "#f85149"),
        machineForeign: v("--machine-foreign", "#ff9100"),
        edgeHot: v("--edge-hot", "#8b949e"),
        slew: v("--slew", "#ffd740"),
    };
}
refreshTheme();
window.matchMedia("(prefers-color-scheme: dark)").addEventListener("change", () => {
    refreshTheme();
    drawMesh();
});

// Stale peer detection: every pool node heartbeats every 5s; missing four
// beats (20s) means the node is gone or wedged. Stale peers drop out of the
// mesh graph (refreshTopology skips them) and are logged on the peers page
// with their last known vitals instead. Peers that never heartbeated (random
// IPFS peers in --public mode) are never stale by this measure.
const STALE_MS = 20000;
function isStale(peer) {
    const t = state.lastSeen[peer];
    return !!t && Date.now() - t.getTime() > STALE_MS;
}

// Pool membership test, shared by the peers page filter and the mesh walk:
// a peer counts as a gnostr-pool node if it heartbeats (lastSeen) or shows
// up in a pool topic's pubsub membership. Anything else — DHT, relays,
// random --public swarm connections — is infrastructure noise.
function isPoolPeer(id) {
    if (state.lastSeen[id]) return true;
    return Object.values(state.topicPeers).some((members) => members.includes(id));
}
function fmtAgo(ms) {
    const s = Math.max(0, Math.round(ms / 1000));
    if (s < 90) return s + "s ago";
    const m = Math.round(s / 60);
    if (m < 90) return m + "m ago";
    return Math.round(m / 60) + "h ago";
}

// Default pool protocol namespace, derived from the topic list:
// "gnostr-pool/shares/v1" -> "gnostr-pool/v1". Heartbeats carrying a
// "proto" field override this — the dashboard detects the namespace the
// mesh actually speaks; several distinct values mean a mixed mesh.
const PROTOCOL_DEFAULT = (() => {
    const parts = (POOL_TOPICS[0] || "").split("/");
    return parts.length >= 3 ? parts[0] + "/" + parts[2] : "gnostr-pool/v1";
})();

const state = {
    self: null,          // /api/v0/id response
    buildInfo: null,     // /build/build-info.json (pool cargo version + git)
    peerVersion: {},     // peerId -> build stamp from its heartbeat's "v" field
    peers: [],           // swarm peers
    topicPeers: {},      // topic -> [peer id]
    nodes: {},           // peerId -> {api?, self?, leaf?} (network view)
    edges: {},           // "a|b" -> {a, b, topics: {}} (network view)
    names: {},           // peerId -> node name learned from heartbeats
    lastSeen: {},        // peerId -> Date of the last heartbeat (all pool nodes)
    peerFacts: {},       // peerId -> {latency, agent, addr, when} last known
    peerTopics: {},      // peerId -> [topics] last known memberships
    miners: {},          // peerId -> {name, shares, nonce, ts, lastSeen} from heartbeats
    scores: {},          // miner peerId -> {window, pools: {pool -> attestation}, when}
    clocks: {},          // peerId -> {offset_ms, slew_rate, status, samples} from heartbeats
    protocols: {},       // pool protocol namespace -> heartbeat count
    chains: {},          // bitcoin network (from heartbeats) -> heartbeat count
    nodeChain: {},       // peerId -> chain from its heartbeats
    localChain: null,    // the chain THIS dashboard mines (own heartbeat)
    localIdent: null,    // our own fingerprinted ident (own heartbeat)
    nodeRole: {},        // peerId -> "pool" | "miner" | "dashboard" (v2)
    nodeCluster: {},     // peerId -> deployment cluster id (v2)
    localCluster: null,  // cluster id of THIS deployment (own heartbeat)
    nodeTip: {},         // peerId -> {height, hash, chainwork} (v2)
    nodeScope: {},       // peerId -> mesh scope (v2)
    nodePrivate: {},     // peerId -> bool (--protocol namespace, v2)
    nodeEnforceAnchor: {}, // peerId -> "off" | "warn" | "on" (v2)
    nodeSv2Port: {},     // peerId -> downstream SV2 port (pool nodes, v2)
    meshNeighbors: {},   // "a|b" -> true (direct GossipSub edges from v2)
    foreignPeers: {},    // peerId -> true when heartbeat carries another chain
    showInfra: false,    // show non-pool DHT/relay swarm peers on the graph
    messages: [],        // newest-first feed, capped
    bwHistory: [],       // {t, in, out} deltas
};

const MAX_FEED = 60;
const MAX_BW_SAMPLES = 90;

// ---------------------------------------------------------------------------
// Persisted snapshot. Every panel is built from live pubsub/API events, so a
// fresh page load used to sit empty until the next heartbeat/feed cycle. The
// display state is saved every couple of seconds (and on unload) into one
// shared localStorage key and hydrated at boot, so returning to or reloading
// a page shows the last known mesh immediately; live data replaces it as it
// streams in.
// ---------------------------------------------------------------------------

const STATE_KEY = "gnostr-pool-dash-state-v1";

function saveState() {
    try {
        // Every page saves the same key, but no page populates every field:
        // the mempool page owns the mempool slice, the network page owns the
        // topology, the messages page owns the feed. An empty field must
        // preserve what the previous snapshot holds, or e.g. visiting the
        // local page would wipe the mesh graph the network page saved.
        let prev = {};
        try { prev = JSON.parse(localStorage.getItem(STATE_KEY) || "{}"); } catch { /* ignore */ }
        const keep = (cur, old) => {
            if (cur == null) return old;
            if (Array.isArray(cur)) return cur.length ? cur : old;
            if (typeof cur === "object") return Object.keys(cur).length ? cur : old;
            return cur;
        };
        const iso = (d) => (d instanceof Date ? d.toISOString() : d);
        const miners = {};
        for (const [peer, m] of Object.entries(state.miners)) {
            // Prune ghosts (past runs, dead heartbeats) so the snapshot — and
            // the Pool Miners panel after a reload — reflects live miners.
            if (Date.now() - m.lastSeen.getTime() > STALE_MS) continue;
            miners[peer] = { ...m, lastSeen: iso(m.lastSeen) };
        }
        const lastSeen = {};
        for (const [peer, t] of Object.entries(state.lastSeen)) {
            lastSeen[peer] = iso(t);
        }
        localStorage.setItem(STATE_KEY, JSON.stringify({
            v: 1,
            savedAt: Date.now(),
            names: keep(state.names, prev.names),
            miners, // pruned above; never fall back to prev ghosts
            lastSeen: keep(lastSeen, prev.lastSeen),
            peerFacts: keep(state.peerFacts, prev.peerFacts),
            peerTopics: keep(state.peerTopics, prev.peerTopics),
            clocks: keep(state.clocks, prev.clocks),
            protocols: keep(state.protocols, prev.protocols),
            chains: keep(state.chains, prev.chains),
            messages: keep(
                state.messages.slice(0, MAX_FEED).map((m) => ({ ...m, when: iso(m.when) })),
                prev.messages),
            nodes: keep(state.nodes, prev.nodes),
            edges: keep(state.edges, prev.edges),
            topicPeers: keep(state.topicPeers, prev.topicPeers),
            nodeRole: keep(state.nodeRole, prev.nodeRole),
            nodeCluster: keep(state.nodeCluster, prev.nodeCluster),
            nodeTip: keep(state.nodeTip, prev.nodeTip),
            nodeScope: keep(state.nodeScope, prev.nodeScope),
            nodePrivate: keep(state.nodePrivate, prev.nodePrivate),
            nodeEnforceAnchor: keep(state.nodeEnforceAnchor, prev.nodeEnforceAnchor),
            nodeSv2Port: keep(state.nodeSv2Port, prev.nodeSv2Port),
            meshNeighbors: keep(state.meshNeighbors, prev.meshNeighbors),
            mempool: state.lastMempool || prev.mempool || null,
            mpHistory: mp.history.length ? mp.history.slice(-MP_MAX_HISTORY) : (prev.mpHistory || []),
        }));
    } catch { /* private mode / quota */ }
}

function loadState() {
    let snap = null;
    try { snap = JSON.parse(localStorage.getItem(STATE_KEY) || "null"); } catch { /* ignore */ }
    if (!snap || snap.v !== 1) return;
    state.names = snap.names || {};
    state.clocks = snap.clocks || {};
    state.protocols = snap.protocols || {};
    // The chain heartbeat-count aggregate is NOT restored: after switching
    // the mined network (regtest -> testnet5) a restored tally would keep
    // reporting the old chain as "mixed" until every stale entry timed out.
    // Live heartbeats rebuild it within seconds.
    state.chains = {};
    for (const [peer, m] of Object.entries(snap.miners || {})) {
        state.miners[peer] = { ...m, lastSeen: new Date(m.lastSeen || Date.now()) };
    }
    for (const [peer, t] of Object.entries(snap.lastSeen || {})) {
        state.lastSeen[peer] = new Date(t);
    }
    state.peerFacts = snap.peerFacts || {};
    state.peerTopics = snap.peerTopics || {};
    state.messages = (snap.messages || [])
        .slice(0, MAX_FEED)
        .map((m) => ({ ...m, when: new Date(m.when || Date.now()) }));
    state.nodes = snap.nodes || {};
    state.edges = snap.edges || {};
    state.topicPeers = snap.topicPeers || {};
    state.nodeRole = snap.nodeRole || {};
    state.nodeCluster = snap.nodeCluster || {};
    state.nodeTip = snap.nodeTip || {};
    state.nodeScope = snap.nodeScope || {};
    state.nodePrivate = snap.nodePrivate || {};
    state.nodeEnforceAnchor = snap.nodeEnforceAnchor || {};
    state.nodeSv2Port = snap.nodeSv2Port || {};
    state.meshNeighbors = snap.meshNeighbors || {};
    if (VIEW === "mempool") {
        mp.history = Array.isArray(snap.mpHistory) ? snap.mpHistory.slice(-MP_MAX_HISTORY) : [];
        if (snap.mempool) handleMempool(snap.mempool);
        else if (mp.history.length) drawMpSparkline();
    }
    // Re-render whatever this page displays from the hydrated state; each
    // renderer guards against pages that lack its panel.
    renderMiners();
    renderFeed();
    drawMesh();
}

// ---------------------------------------------------------------------------
// API helpers
// ---------------------------------------------------------------------------

async function api(path, opts) {
    const resp = await fetch("/api/v0" + path, { method: "POST", ...opts });
    if (!resp.ok) throw new Error(path + " -> HTTP " + resp.status);
    return resp;
}

async function apiJson(path) {
    return (await api(path)).json();
}

function setStatus(cls, text) {
    const el = document.getElementById("conn-status");
    el.className = "status " + cls;
    el.textContent = text;
}

// ---------------------------------------------------------------------------
// Formatting
// ---------------------------------------------------------------------------

function humanBytes(n) {
    if (n == null || isNaN(n)) return "—";
    const units = ["B", "KiB", "MiB", "GiB", "TiB"];
    let i = 0;
    while (n >= 1024 && i < units.length - 1) { n /= 1024; i++; }
    return n.toFixed(i === 0 ? 0 : 1) + " " + units[i];
}

function shortPeer(id) {
    if (!id) return "—";
    return id.length > 16 ? id.slice(0, 8) + "…" + id.slice(-6) : id;
}

function shortTopic(t) {
    // "gnostr-pool/shares/v1/testnet5" -> "shares"; the private
    // gnostr-pool/shares/<key> form shortens to "shares/<key>".
    return t.replace(/^gnostr-pool\//, "")
        .replace(/\/v1\/[^/]+$/, "/v1")
        .replace(/\/v1$/, "");
}

// Kubo encodes pubsub topic names and message fields as binary: base64url
// with a multibase "u" prefix (e.g. "uaXBmcy1wb29sL..."). Decode when we see
// that shape.
function decodeTopic(s) {
    if (/^u[A-Za-z0-9\-_]+$/.test(s)) {
        try {
            const b64 = s.slice(1).replace(/-/g, "+").replace(/_/g, "/");
            const pad = b64 + "=".repeat((4 - (b64.length % 4)) % 4);
            return new TextDecoder().decode(
                Uint8Array.from(atob(pad), (c) => c.charCodeAt(0))
            );
        } catch {
            return s;
        }
    }
    return s;
}

// Inverse of decodeTopic: the pubsub HTTP commands require the topic arg in
// multibase base64url form.
function encodeTopic(t) {
    const bytes = new TextEncoder().encode(t);
    let bin = "";
    for (const b of bytes) bin += String.fromCharCode(b);
    return "u" + btoa(bin).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

function el(id) { return document.getElementById(id); }

// ---------------------------------------------------------------------------
// Miners panel (local view): one row per miner heartbeat carrying a nonce
// partition or share count.
// ---------------------------------------------------------------------------

function fmtNonce(n) {
    if (n >= 1e9) return (n / 1e9).toFixed(n % 1e9 ? 2 : 0).replace(/\.?0+$/, "") + "G";
    if (n >= 1e6) return (n / 1e6).toFixed(0) + "M";
    return String(n);
}

// Hash rates need finer steps than nonce counts: 1.44M, not 1M.
function fmtHashrate(h) {
    if (h >= 1e9) return (h / 1e9).toFixed(2) + "G";
    if (h >= 1e6) return (h / 1e6).toFixed(2) + "M";
    if (h >= 1e3) return (h / 1e3).toFixed(1) + "k";
    return String(Math.round(h));
}

// Pool-verified hash rate (sample-hash-rate protocol): the pools attest a
// miner's score after verifying every share's PoW over a BFT-timed window.
// Take the median attestation for the latest window; the spread shows how
// closely the pools agree. Null when no pool has attested this miner.
function verifiedScore(peer) {
    const s = state.scores[peer];
    if (!s) return null;
    const vals = Object.values(s.pools)
        .map((p) => p.hashrate)
        .filter((v) => v > 0)
        .sort((a, b) => a - b);
    if (!vals.length) return null;
    const median = vals.length % 2
        ? vals[(vals.length - 1) / 2]
        : (vals[vals.length / 2 - 1] + vals[vals.length / 2]) / 2;
    const detail = Object.entries(s.pools)
        .map(([pool, a]) => pool + ": " + fmtHashrate(a.hashrate) + " H/s (" + a.shares + " shares, avg " + a.avgBits.toFixed(1) + " bits)")
        .join("\n");
    return { median, count: vals.length, detail };
}

// Role glyphs: droplet = pool node, pickaxe = miner node. Classification
// comes from heartbeat-learned names (pool-N / miner-N).
const ICON_POOL = "<span class='role-icon pool' title='pool node'><svg viewBox='0 0 16 16' width='13' height='13' fill='none' stroke='currentColor' stroke-width='1.6' stroke-linejoin='round'><path d='M8 2 C8 2 3.5 7 3.5 10 a4.5 4.5 0 0 0 9 0 C12.5 7 8 2 8 2 Z'/></svg></span>";
const ICON_MINER = "<span class='role-icon miner' title='miner node'><svg viewBox='0 0 16 16' width='13' height='13' fill='none' stroke='currentColor' stroke-width='1.6' stroke-linecap='round' stroke-linejoin='round'><path d='M3 13 L9 7'/><path d='M6.5 8.5 C7 5 10 2.8 13.5 2.5 C13 6 10.5 8.7 7.2 9.3 Z'/></svg></span>";
function roleIcon(peer) {
    const name = state.names[peer] || "";
    if (name.startsWith("pool-")) return ICON_POOL;
    if (name.startsWith("miner-")) return ICON_MINER;
    return "";
}

// BFT clock status (gnostr-pool/bft_time): offset only, color encodes status.
function clockBadge(peer) {
    const c = state.clocks[peer];
    if (!c) return "<span class='clock-none'>—</span>";
    const cls = { synced: "clock-ok", slewing: "clock-slew", unreliable: "clock-bad" }[c.status] || "clock-none";
    const off = (c.offset_ms >= 0 ? "+" : "") + c.offset_ms + "ms";
    return "<span class='" + cls + "' title='" + c.status + " · slew " + c.slew_rate.toFixed(6) +
        " · " + (c.samples || 0) + " samples'>" + off + "</span>";
}

function renderMiners() {
    const tb = el("miner-table-body");
    if (!tb) return; // network view has no miners panel
    const rows = Object.entries(state.miners)
        .map(([peer, m]) => ({ peer, ...m }))
        // Only live miners: heartbeats stop when a run ends, and --clean
        // changes every peer ID, so anything older than STALE_MS is a ghost
        // from a previous run.
        .filter((m) => Date.now() - m.lastSeen.getTime() <= STALE_MS)
        // And only VERIFIED miners (designer call): a miner without a
        // pool attestation does not appear in this table at all — the
        // POOL MINERS list is the quorum's roster, not an announcement
        // feed. Existence-before-verification stays visible on the
        // peers/network views, where peers are peers.
        .filter((m) => verifiedScore(m.peer))
        .sort((a, b) => a.name.localeCompare(b.name, undefined, { numeric: true }));
    el("miner-count").textContent = rows.length;
    tb.innerHTML = "";
    if (!rows.length) {
        tb.innerHTML = "<tr><td colspan='7' class='empty'>Waiting for verified miners&hellip; (pools attest after each full measurement window)</td></tr>";
        return;
    }
    for (const m of rows) {
        let window_ = "full nonce space";
        if (m.nonce) {
            const parts = ["start " + m.nonce.start, "stride " + m.nonce.stride];
            if (Array.isArray(m.nonce.gaps) && m.nonce.gaps.length) {
                const gaps = m.nonce.gaps.map((g) => fmtNonce(g[0]) + "–" + fmtNonce(g[1])).join(", ");
                const total = m.nonce.gaps.reduce((acc, g) => acc + (g[1] - g[0]), 0);
                parts.push("<span class='gaps'>" + gaps + " (" + fmtNonce(total) + " nonces)</span>");
            }
            window_ = parts.join(" · ");
        }
        const ago = Math.max(0, Math.round((Date.now() - m.lastSeen.getTime()) / 1000));
        const vs = verifiedScore(m.peer);
        const tr = document.createElement("tr");
        tr.innerHTML =
            "<td>" + roleIcon(m.peer) + m.name + "</td>" +
            "<td class='mono copyable' title='click to copy'>" + m.peer + "</td>" +
            "<td class='mono'>" + window_ + "</td>" +
            "<td class='mono'>" + m.shares + "</td>" +
            // Every row passed the verified-only filter above, so the
            // number here is always a pool-verified median.
            "<td class='mono' title='" + vs.detail + "'>" + fmtHashrate(vs.median) + " H/s " +
              "<span class='gaps'>" + vs.count + " pool" + (vs.count > 1 ? "s" : "") + "</span></td>" +
            "<td class='mono'>" + clockBadge(m.peer) + "</td>" +
            "<td>" + ago + "s ago</td>";
        tb.appendChild(tr);
    }
}

// ---------------------------------------------------------------------------
// Local miner view
// ---------------------------------------------------------------------------

async function refreshIdentity() {
    const id = await apiJson("/id");
    state.self = id;
    el("local-peer-id").textContent = id.ID || "—";
    renderProtocol();
    el("local-pubkey").textContent = id.PublicKey || "—";
    el("local-pubkey").title = id.PublicKey || "";
    const ul = el("local-addrs");
    ul.innerHTML = "";
    (id.Addresses || []).forEach((a) => {
        const li = document.createElement("li");
        li.textContent = a;
        ul.appendChild(li);
    });
}

// The pool protocol namespace: detected from heartbeats carrying "proto"
// when seen, otherwise the default derived from our topic list. A mesh
// speaking several namespaces is reported as mixed.
function poolProtocol() {
    const seen = Object.keys(state.protocols);
    if (seen.length === 1) return seen[0];
    if (seen.length > 1) return PROTOCOL_DEFAULT + " (mixed: " + seen.join(", ") + ")";
    return PROTOCOL_DEFAULT;
}

// The bitcoin network the mesh mines on: detected from heartbeats carrying
// "chain" (the run script reads it from bitcoind's getblockchaininfo).
// Returns null until a heartbeat reports one; several distinct values mean
// a mixed mesh.
function poolChain() {
    // The chain this dashboard mines (from our own heartbeat) — a shared
    // protocol mesh can span several chains, but the badge shows the one
    // being mined HERE.
    if (state.localChain) return state.localChain;
    const seen = Object.keys(state.chains);
    if (seen.length === 1) return seen[0];
    if (seen.length > 1) return "mixed: " + seen.join(", ");
    // Fall back to the node's own subscription scope (detectChain): the
    // badge must show the network for EVERY type — regtest, testnet5,
    // signet, signet-<fp8> — even before the first heartbeat lands.
    return wireChain || null;
}

// Foreign-chain guard: chain-scoped topics keep foreign payloads off the
// wire entirely, so a chain mismatch means a misconfigured peer. Never let
// such a payload drive the UI.
function isForeignChain(obj) {
    return !!obj && !!obj.chain && !!state.localChain &&
        obj.chain !== state.localChain;
}

// Display form of the agent string: nodes announce themselves as
// kubo/<ver>[/<commit>]/gnostr/pool/v1[/<chain>] (the kubo prefix stays on
// the wire — kubo tooling keys on it), but in the dashboard the agent is
// the pool: show gnostr-pool/<ver>. Anything unrecognized passes through
// unchanged.
function fmtAgent(a) {
    if (!a) return "—";
    const m = a.match(/^kubo\/([^/]+)(?:\/[^/]+)?\/gnostr\/pool\/v1(?:\/[^/]+)?$/);
    return m ? "gnostr-pool/" + m[1] : a;
}

function renderProtocol() {
    const a = el("local-agent");
    if (!a || !state.self) return;
    const chain = poolChain();
    // The card shows the POOL build (cargo version + build hash, served
    // by the dashboard node at /build/build-info.json) — never the wire
    // AgentVersion, which is the vendored kubo fork's override
    // ("gnostr-pool/0.43.1") and says nothing about the pool build.
    const build = state.buildInfo
        ? "gnostr-pool/" + state.buildInfo.version +
          " (" + state.buildInfo.git + ")"
        : fmtAgent(state.self.AgentVersion);
    a.textContent = build +
        "  (protocol " + poolProtocol() + (chain ? " · bitcoin " + chain : "") + ")";
    renderChainBadge();
}

// Fetch the pool build stamp once; re-render the card and the header
// brand when it lands.
async function loadBuildInfo() {
    try {
        const r = await fetch("/build/build-info.json");
        if (r.ok) {
            state.buildInfo = await r.json();
            renderProtocol();
            renderBrandVersion();
        }
    } catch { /* older dashboard node without /build — card falls back */ }
}

// The build stamp in the header brand, on EVERY page (designer ask):
// "gnostr-pool 0.5.19 (hash)" always visible, so any screenshot or
// glance at any tab identifies the exact build. Idempotent.
function renderBrandVersion() {
    if (!state.buildInfo) return;
    const brand = document.querySelector(".brand");
    if (!brand) return;
    let span = brand.querySelector(".brand-version");
    if (!span) {
        span = document.createElement("span");
        span.className = "brand-version mono";
        brand.appendChild(span);
    }
    span.textContent = state.buildInfo.version +
        " (" + state.buildInfo.git + ")";
}

// Network name in the chrome of every page: a badge next to the brand and
// the browser tab title, both driven by the same heartbeat-derived
// poolChain() the agent line uses. Updates when the first heartbeat (or a
// new chain) arrives; disappears if the mesh goes quiet.
function renderChainBadge() {
    const chain = poolChain();
    document.title = document.title.replace(/ · bitcoin [^·]*$/, "") +
        (chain ? " · bitcoin " + chain : "");
    // The network label sits next to the connection status (designer
    // ask): "node online · signet-<fp8>" — the mesh scope, fingerprint
    // included, beside the liveness it qualifies.
    const status = document.getElementById("conn-status");
    if (!status) return;
    let badge = document.getElementById("chain-badge");
    if (!chain) {
        if (badge) badge.remove();
        return;
    }
    if (!badge) {
        badge = document.createElement("span");
        badge.id = "chain-badge";
        badge.className = "chain-badge";
        badge.title = "bitcoin network this mesh mines on (from heartbeats)";
        status.parentNode.insertBefore(badge, status.nextSibling);
    }
    badge.textContent = chain;
}

async function refreshRepo() {
    const st = await apiJson("/repo/stat");
    el("repo-objects").textContent = st.NumObjects ?? "—";
    el("repo-size").textContent = humanBytes(st.RepoSize);
    el("repo-max").textContent = humanBytes(st.StorageMax);
}

async function refreshBandwidth() {
    const bw = await apiJson("/stats/bw");
    el("bw-rate-in").textContent = humanBytes(bw.RateIn) + "/s";
    el("bw-rate-out").textContent = humanBytes(bw.RateOut) + "/s";
    el("bw-total-in").textContent = humanBytes(bw.TotalIn);
    el("bw-total-out").textContent = humanBytes(bw.TotalOut);

    state.bwHistory.push({ in: bw.RateIn || 0, out: bw.RateOut || 0 });
    if (state.bwHistory.length > MAX_BW_SAMPLES) state.bwHistory.shift();
    drawSparkline();
}

function drawSparkline() {
    const cv = el("bw-spark");
    const ctx = cv.getContext("2d");
    const W = cv.width, H = cv.height;
    ctx.clearRect(0, 0, W, H);
    const hist = state.bwHistory;
    if (hist.length < 2) return;
    const max = Math.max(1, ...hist.map((s) => Math.max(s.in, s.out)));
    const plot = (key, color) => {
        ctx.strokeStyle = color;
        ctx.lineWidth = 1.5;
        ctx.beginPath();
        hist.forEach((s, i) => {
            const x = (i / (MAX_BW_SAMPLES - 1)) * W;
            const y = H - 4 - (s[key] / max) * (H - 8);
            i === 0 ? ctx.moveTo(x, y) : ctx.lineTo(x, y);
        });
        ctx.stroke();
    };
    plot("in", THEME.accent2);
    plot("out", THEME.accent);
}

async function refreshPins() {
    try {
        const res = await apiJson("/pin/ls");
        const keys = Object.keys(res.Keys || {});
        el("pin-count").textContent = keys.length;
        const ul = el("pin-list");
        ul.innerHTML = "";
        keys.slice(0, 100).forEach((k) => {
            const li = document.createElement("li");
            li.textContent = k;
            ul.appendChild(li);
        });
    } catch {
        /* pin ls can be slow on big repos; leave stale data */
    }
}

async function refreshTopics() {
    try {
        const res = await apiJson("/pubsub/ls");
        const topics = (res.Strings || []).map(decodeTopic);
        const ul = el("local-topics");
        ul.innerHTML = "";
        topics.forEach((t) => {
            const li = document.createElement("li");
            const a = document.createElement("a");
            a.href = "topics.html?topic=" + encodeURIComponent(t);
            a.textContent = t;
            a.style.color = topicColor(t) || "";
            a.title = "open in Topic Mesh";
            li.appendChild(a);
            ul.appendChild(li);
        });
    } catch {
        const ul = el("local-topics");
        ul.innerHTML = "<li>pubsub not enabled on this node</li>";
    }
}

// Minimal identity fetch for pages without the local-miner DOM: keeps
// state.self populated so the mesh graph can filter out our own peer ID.
async function fetchSelf() {
    state.self = await apiJson("/id");
}

// ---------------------------------------------------------------------------
// Network view
// ---------------------------------------------------------------------------

// Swarm peers: foldable per-peer cards (same fold pattern as the messages
// page). Open state persists across polls and reloads; peers sort by ID so
// headers never jump as the swarm churns.
let peerFold = {};
try { peerFold = JSON.parse(localStorage.getItem("peerFoldOpen") || "{}"); } catch { /* private mode */ }
// Stale peers fold the same way, default closed, separate storage key.
let staleFold = {};
try { staleFold = JSON.parse(localStorage.getItem("staleFoldOpen") || "{}"); } catch { /* private mode */ }

// Swarm peer sort order, persisted. "xor" is the libp2p kad distance from
// our own peer ID: kbucket keys are sha256 of the peer's multihash bytes
// (go-libp2p kb.ConvertKey / rust-libp2p KeyBytes), distance is the 256-bit
// XOR ordered big-endian — closest first.
let peerSort = "peer";
try { peerSort = localStorage.getItem("peerSort") || "peer"; } catch { /* private mode */ }

// Peers page scope: by default only pool nodes (peers that heartbeat on the
// gnostr-pool topics) are listed — in --public mode the raw swarm is mostly
// DHT/relay noise. The toggle shows the full swarm for debugging. The
// filter is render-time only: refreshPeers keeps state.peers complete for
// the network view's topology walk.
let showAllSwarm = false;
try { showAllSwarm = localStorage.getItem("showAllSwarm") === "1"; } catch { /* private mode */ }

const B58_ALPHABET = "123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";
function b58decode(s) {
    const out = [];
    for (const ch of s) {
        let carry = B58_ALPHABET.indexOf(ch);
        if (carry < 0) return null;
        for (let i = 0; i < out.length; i++) {
            carry += out[i] * 58;
            out[i] = carry & 0xff;
            carry >>= 8;
        }
        while (carry) { out.push(carry & 0xff); carry >>= 8; }
    }
    for (const ch of s) { if (ch === "1") out.push(0); else break; }
    return new Uint8Array(out.reverse());
}

// peerId -> Uint8Array(32) | null, filled on demand (sha256 is async).
const kadKeyCache = {};
async function kadKey(id) {
    if (!(id in kadKeyCache)) {
        const raw = b58decode(id);
        kadKeyCache[id] = raw
            ? new Uint8Array(await crypto.subtle.digest("SHA-256", raw))
            : null;
    }
    return kadKeyCache[id];
}
// Fill the cache for our own ID + all swarm peers before an xor render.
async function ensureKadKeys() {
    const ids = state.peers.map((p) => p.Peer);
    if (state.self && state.self.ID) ids.push(state.self.ID);
    await Promise.all(ids.map(kadKey));
}

// XOR distance to our own peer ID as {hex, cpl} (common prefix length, the
// kad "closeness" measure); null until both kad keys are cached.
function kadDistance(peerId) {
    const self = state.self && state.self.ID;
    const local = self && kadKeyCache[self];
    const remote = kadKeyCache[peerId];
    if (!local || !remote) return null;
    const d = new Uint8Array(32);
    let cpl = 0, seen = false;
    for (let i = 0; i < 32; i++) {
        d[i] = local[i] ^ remote[i];
        for (let b = 7; b >= 0 && !seen; b--) {
            if (d[i] & (1 << b)) seen = true; else cpl++;
        }
    }
    const hex = [...d.subarray(0, 8)]
        .map((x) => x.toString(16).padStart(2, "0"))
        .join("");
    return { hex, cpl };
}

function xorDistanceCmp(a, b) {
    const self = state.self && state.self.ID;
    const local = self && kadKeyCache[self];
    const ka = kadKeyCache[a], kb = kadKeyCache[b];
    if (!local || !ka || !kb) return a.localeCompare(b);
    for (let i = 0; i < 32; i++) {
        const da = local[i] ^ ka[i], db = local[i] ^ kb[i];
        if (da !== db) return da - db;
    }
    return 0;
}

// kubo reports latency strings like "1.23ms"; missing/odd values sort last.
function latencyMs(p) {
    const m = /([\d.]+)\s*(ns|µs|us|ms|s)?/.exec(p.Latency || "");
    if (!m) return Infinity;
    const scale = { ns: 1e-6, "µs": 1e-3, us: 1e-3, ms: 1, s: 1000 }[m[2] || "ms"];
    return parseFloat(m[1]) * scale;
}

async function refreshPeers() {
    // verbose adds the per-connection stream list (protocols in use).
    const res = await apiJson("/swarm/peers?verbose=true");
    state.peers = res.Peers || [];
    // Remember each peer's vitals; when a pool node goes stale its last
    // known latency/agent/address are what the peers page logs.
    const now = Date.now();
    for (const p of state.peers) {
        const f = state.peerFacts[p.Peer] || {};
        if (p.Addr) f.addr = p.Addr;
        if (p.Latency) f.latency = p.Latency;
        if (p.Identify && p.Identify.AgentVersion) f.agent = fmtAgent(p.Identify.AgentVersion);
        f.when = now;
        state.peerFacts[p.Peer] = f;
    }
    if (peerSort === "xor") await ensureKadKeys();
    renderPeers();
}

// Live per-peer detail for open cards on the peers page. Bandwidth, agent
// version and listen addresses come from the peer's own loopback API (same
// port mapping the mesh walk uses); a fresh ping RTT is measured from our
// node (the swarm-reported Latency is just the last measured one). Entries
// older than 3s are refetched, so open cards update with every poll.
const peerDetails = {}; // peerId -> {when, agent?, addrs?, bw?, ping?, error?}

async function fetchPeerDetail(peer, addr) {
    const d = { when: Date.now() };
    peerDetails[peer] = d;
    const jobs = [];
    const api = isLocalDeploymentNode(peer)
        ? (apiPortForName(state.names[peer]) || apiPortForSwarmAddr(addr))
        : null;
    if (api) {
        jobs.push(peerApi(api, "/id").then((id) => {
            if (id.ID && id.ID !== peer) return;
            d.agent = state.peerVersion[peer] || fmtAgent(id.AgentVersion);
            d.addrs = id.Addresses || [];
        }));
        jobs.push(peerApi(api, "/stats/bw").then((bw) => { d.bw = bw; }));
    }
    jobs.push((async () => {
        const resp = await api("/ping?arg=" + encodeURIComponent(peer) + "&count=3");
        const rtts = (await resp.text()).trim().split("\n")
            .map((l) => { try { return JSON.parse(l); } catch { return null; } })
            .filter((o) => o && o.Success && o.Time > 0) // RTT samples, in ns
            .map((o) => o.Time / 1e6);
        if (rtts.length) {
            d.ping = (rtts.reduce((a, b) => a + b, 0) / rtts.length).toFixed(1) + " ms" +
                (rtts.length > 1 ? " (avg of " + rtts.length + ")" : "");
        }
    })());
    await Promise.allSettled(jobs.map((j) => j.catch(() => {})));
    if (!d.agent && !d.bw && !d.ping) d.error = true;
    // Show the fresh details immediately; the 3s freshness guard keeps this
    // from re-triggering a fetch (no render loop).
    renderPeers();
}

// The whole Swarm Peers panel folds away, giving the Pool Mesh graph the
// room. State persists across reloads; mousedown so a re-render can never
// swallow the gesture (same reason as the message groups).
(function () {
    const head = el("peers-head");
    const list = el("peer-list");
    if (!head || !list) return;
    let open = true;
    try { open = localStorage.getItem("swarmPeersOpen") !== "0"; } catch { /* private mode */ }
    const paint = () => {
        head.classList.toggle("closed", !open);
        list.style.display = open ? "" : "none";
    };
    paint();
    head.addEventListener("mousedown", (e) => {
        e.preventDefault();
        open = !open;
        try { localStorage.setItem("swarmPeersOpen", open ? "1" : "0"); } catch { /* ignore */ }
        paint();
    });
})();

// Peer sort select: switching to "xor" lazily hashes the kad keys before
// re-rendering; the mousedown stop keeps the fold gesture from swallowing
// the click.
(function () {
    const sel = el("peer-sort");
    if (!sel) return;
    sel.value = peerSort;
    sel.addEventListener("change", async () => {
        peerSort = sel.value;
        try { localStorage.setItem("peerSort", peerSort); } catch { /* ignore */ }
        if (peerSort === "xor") await ensureKadKeys();
        renderPeers();
    });
    sel.addEventListener("mousedown", (e) => e.stopPropagation());
})();

// Pool-only vs full-swarm scope toggle (peers page), persisted. The filter
// itself lives in renderPeers.
(function () {
    const box = el("peer-all");
    if (!box) return;
    box.checked = showAllSwarm;
    box.addEventListener("change", () => {
        showAllSwarm = box.checked;
        try { localStorage.setItem("showAllSwarm", showAllSwarm ? "1" : "0"); } catch { /* ignore */ }
        renderPeers();
    });
    box.addEventListener("mousedown", (e) => e.stopPropagation());
})();

function renderPeers() {
    const list = el("peer-list");
    if (!list) return; // only the peers view has the panel; the network view
    // still polls refreshPeers because the topology walk starts from
    // state.peers.
    // Delegated mousedown toggle (stream re-renders can't swallow a click).
    if (!list.dataset.foldBound) {
        list.dataset.foldBound = "1";
        list.addEventListener("mousedown", (e) => {
            const head = e.target.closest(".msg-group-head");
            if (!head || !list.contains(head)) return;
            const id = head.parentElement.dataset.peer;
            if (!id) return;
            peerFold[id] = !peerFold[id];
            try { localStorage.setItem("peerFoldOpen", JSON.stringify(peerFold)); } catch { /* ignore */ }
            renderPeers();
        });
    }
    list.innerHTML = "";
    let peers = [...state.peers];
    if (!showAllSwarm) peers = peers.filter((p) => isPoolPeer(p.Peer));
    el("peer-count").textContent = showAllSwarm
        ? peers.length
        : peers.length + " / " + state.peers.length;
    if (peerSort === "xor") peers.sort((a, b) => xorDistanceCmp(a.Peer, b.Peer));
    else if (peerSort === "latency") peers.sort((a, b) => latencyMs(a) - latencyMs(b));
    else if (peerSort === "name") peers.sort((a, b) => (state.names[a.Peer] || "~" + a.Peer).localeCompare(state.names[b.Peer] || "~" + b.Peer));
    else peers.sort((a, b) => a.Peer.localeCompare(b.Peer));
    if (!peers.length) {
        list.innerHTML = "<div class='empty'>" +
            (showAllSwarm ? "No swarm peers" : "No pool peers yet — waiting for heartbeats") +
            "</div>";
        renderStalePeers();
        return;
    }
    // Deep link: peers.html?peer=<id> opens and highlights that peer's card
    // (once — the list re-renders every poll).
    const focusPeer = new URLSearchParams(location.search).get("peer");
    for (const p of peers) {
        const focused = !renderPeers.focusDone && focusPeer === p.Peer;
        const open = !!peerFold[p.Peer] || focused;
        const group = document.createElement("div");
        group.className = "msg-group" + (open ? " open" : "");
        group.dataset.peer = p.Peer;
        const head = document.createElement("div");
        head.className = "msg-group-head";
        head.innerHTML =
            "<span class='fold'></span>" +
            roleIcon(p.Peer) +
            "<span class='mono' title='" + p.Peer + "'>" + p.Peer + "</span>" +
            "<span class='group-latest'>" + (p.Latency || "—") + "</span>";
        group.appendChild(head);
        if (open) {
            const dir = { 1: "inbound", 2: "outbound" }[p.Direction] || (p.Direction !== undefined ? String(p.Direction) : null);
            // Live detail: fetch on open and refresh every poll (3s stale).
            const d = peerDetails[p.Peer];
            if (!d || Date.now() - d.when > 3000) fetchPeerDetail(p.Peer, p.Addr);
            const name = state.names[p.Peer];
            const m = state.miners[p.Peer];
            const topics = Object.entries(state.topicPeers)
                .filter(([, members]) => members.includes(p.Peer))
                .map(([t]) => t);
            const streams = [...new Set((p.Streams || []).map((s) => s.Protocol).filter(Boolean))];
            // The verbose swarm response carries the peer's identify record:
            // agent + supported protocols, no loopback round trip needed.
            const protos = (p.Identify && p.Identify.Protocols) || [];
            const agent = state.peerVersion[p.Peer] ||
                (d && d.agent) ||
                (p.Identify && p.Identify.AgentVersion ? fmtAgent(p.Identify.AgentVersion) : null);
            const bwText = d && d.bw
                ? humanBytes(d.bw.RateIn || 0) + "/s in · " + humanBytes(d.bw.RateOut || 0) + "/s out" +
                  "  (" + humanBytes(d.bw.TotalIn || 0) + " in · " + humanBytes(d.bw.TotalOut || 0) + " out total)"
                : !d ? "fetching…" : d.error ? "peer API unreachable" : "—";
            const kad = kadDistance(p.Peer);
            const body = document.createElement("div");
            body.className = "msgs";
            body.innerHTML = "<dl class='peer-detail'>" +
                "<dt>Peer ID</dt><dd class='copyable' title='click to copy'>" + p.Peer + "</dd>" +
                (name ? "<dt>Name</dt><dd>" + roleIcon(p.Peer) + name + "</dd>" : "") +
                "<dt>Address</dt><dd class='copyable' title='click to copy'>" + (p.Addr || "—") + "</dd>" +
                (kad ? "<dt>Kad distance</dt><dd>" + kad.hex + "… <span class='gaps'>cpl " + kad.cpl + "</span></dd>" : "") +
                (d && d.addrs && d.addrs.length
                    ? "<dt>Listen addrs</dt><dd>" + d.addrs.slice(0, 4).map((a) => "<div class='copyable' title='click to copy'>" + a + "</div>").join("") +
                      (d.addrs.length > 4 ? "<div>+" + (d.addrs.length - 4) + " more</div>" : "") + "</dd>" : "") +
                (dir ? "<dt>Direction</dt><dd>" + dir + "</dd>" : "") +
                "<dt>Ping</dt><dd>" + ((d && d.ping) || "measuring…") + "  <span class='gaps'>last RTT " + (p.Latency || "—") + "</span></dd>" +
                (p.Muxer ? "<dt>Muxer</dt><dd>" + p.Muxer + "</dd>" : "") +
                (streams.length ? "<dt>Streams</dt><dd>" + streams.join(", ") + "</dd>" : "") +
                "<dt>Network I/O</dt><dd>" + bwText + "</dd>" +
                (agent ? "<dt>Agent</dt><dd>" + agent + "</dd>" : "") +
                (protos.length ? "<dt>Protocols</dt><dd>" + protos.slice(0, 8).join(", ") +
                    (protos.length > 8 ? " +" + (protos.length - 8) + " more" : "") + "</dd>" : "") +
                (topics.length
                    ? "<dt>Topics</dt><dd>" + topics.sort().map((t) =>
                        "<span class='topic-tag' style='color:" + (topicColor(t) || THEME.dim) + "'>" + shortTopic(t) + "</span>").join(" ") + "</dd>" : "") +
                (m
                    ? "<dt>Shares</dt><dd>" + m.shares + "</dd>" +

                      (m.nonce ? "<dt>Nonce</dt><dd>start " + m.nonce.start + " · stride " + m.nonce.stride +
                          (Array.isArray(m.nonce.gaps) && m.nonce.gaps.length
                              ? " · gaps " + m.nonce.gaps.map((g) => fmtNonce(g[0]) + "–" + fmtNonce(g[1])).join(", ")
                              : "") + "</dd>" : "") +
                      "<dt>Heartbeat</dt><dd>" + Math.max(0, Math.round((Date.now() - m.lastSeen.getTime()) / 1000)) + "s ago</dd>" : "") +
                (() => {
                    const vs = verifiedScore(p.Peer);
                    return vs
                        ? "<dt>Verified H/s</dt><dd title='" + vs.detail + "'>" + fmtHashrate(vs.median) +
                          " H/s <span class='gaps'>pool-verified · " + vs.count + " pool" + (vs.count > 1 ? "s" : "") + "</span></dd>"
                        : "";
                })() +
                "<dt>Clock</dt><dd>" + clockBadge(p.Peer) + "</dd>" +
                "</dl>";
            group.appendChild(body);
        }
        if (focused) {
            renderPeers.focusDone = true;
            group.classList.add("peer-focus");
            group.scrollIntoView({ block: "center" });
        }
        list.appendChild(group);
    }
    renderStalePeers();
}

// Stale peers log (peers page): pool nodes whose heartbeats went quiet
// (STALE_MS). They are off the mesh graph; here they keep their last known
// latency, bandwidth, agent and topics until the page session ends.
function renderStalePeers() {
    const list = el("stale-list");
    if (!list) return;
    const stale = Object.entries(state.lastSeen)
        .filter(([, t]) => Date.now() - t.getTime() > STALE_MS)
        .sort((a, b) => b[1].getTime() - a[1].getTime());
    const card = el("stale-card");
    if (card) card.hidden = !stale.length;
    el("stale-count").textContent = stale.length;
    // Clear button: forget every stale entry (the localStorage snapshot
    // keeps them across reloads, so an explicit clear is the only way out).
    const clr = el("stale-clear");
    if (clr && !clr.dataset.bound) {
        clr.dataset.bound = "1";
        clr.addEventListener("mousedown", (e) => {
            e.preventDefault();
            const now = Date.now();
            for (const [peer, t] of Object.entries(state.lastSeen)) {
                if (now - t.getTime() > STALE_MS) delete state.lastSeen[peer];
            }
            saveState();
            renderStalePeers();
        });
    }
    // Delegated mousedown toggle (stream re-renders can't swallow a click).
    if (!list.dataset.foldBound) {
        list.dataset.foldBound = "1";
        list.addEventListener("mousedown", (e) => {
            const head = e.target.closest(".msg-group-head");
            if (!head || !list.contains(head)) return;
            const id = head.parentElement.dataset.peer;
            if (!id) return;
            staleFold[id] = !staleFold[id];
            try { localStorage.setItem("staleFoldOpen", JSON.stringify(staleFold)); } catch { /* ignore */ }
            renderStalePeers();
        });
    }
    list.innerHTML = "";
    for (const [peer, seen] of stale) {
        const f = state.peerFacts[peer] || {};
        const d = peerDetails[peer];
        const name = state.names[peer];
        const topics = (state.peerTopics[peer] || []).slice().sort();
        const bwText = d && d.bw
            ? humanBytes(d.bw.RateIn || 0) + "/s in · " + humanBytes(d.bw.RateOut || 0) + "/s out" +
              "  (" + humanBytes(d.bw.TotalIn || 0) + " in · " + humanBytes(d.bw.TotalOut || 0) + " out total)"
            : "—";
        const open = !!staleFold[peer];
        const group = document.createElement("div");
        group.className = "msg-group" + (open ? " open" : "");
        group.dataset.peer = peer;
        const head = document.createElement("div");
        head.className = "msg-group-head";
        head.innerHTML =
            "<span class='fold'></span>" +
            roleIcon(peer) +
            "<span class='mono' title='" + peer + "'>" + (name || shortPeer(peer)) + "</span>" +
            "<span class='group-latest'>last seen " + fmtAgo(Date.now() - seen.getTime()) + "</span>";
        group.appendChild(head);
        if (open) {
            const body = document.createElement("div");
            body.className = "msgs";
            body.innerHTML =
                "<dl class='peer-detail'>" +
                "<dt>Peer ID</dt><dd class='copyable' title='click to copy'>" + peer + "</dd>" +
                (name ? "<dt>Name</dt><dd>" + roleIcon(peer) + name + "</dd>" : "") +
                (f.addr ? "<dt>Address</dt><dd class='copyable' title='click to copy'>" + f.addr + "</dd>" : "") +
                "<dt>Latency</dt><dd>" + (f.latency || "—") + "</dd>" +
                "<dt>Bandwidth</dt><dd>" + bwText + "</dd>" +
                "<dt>Agent</dt><dd>" + (state.peerVersion[peer] || (d && d.agent) || f.agent || "—") + "</dd>" +
                (topics.length
                    ? "<dt>Topics</dt><dd>" + topics.map((t) =>
                        "<span class='topic-tag' style='color:" + (topicColor(t) || THEME.dim) + "'>" + shortTopic(t) + "</span>").join(" ") + "</dd>" : "") +
                "<dt>Heartbeat</dt><dd class='clock-bad'>stale — " + fmtAgo(Date.now() - seen.getTime()) + "</dd>" +
                "</dl>";
            group.appendChild(body);
        }
        list.appendChild(group);
    }
}

async function refreshTopicMesh() {
    const box = el("topic-mesh"); // only topics.html has the rows; the
    // network view still needs state.topicPeers + the drawMesh below.
    // Deep-link target: topics.html?topic=gnostr-pool/blocks/v1 highlights
    // that row and scrolls it into view once.
    const focusTopic = new URLSearchParams(location.search).get("topic");
    let focused = false;
    // Query all topics in parallel — five sequential round trips were the
    // visible first-load delay on the network view.
    const results = await Promise.all(poolTopics().map(async (topic) => {
        try {
            const res = await apiJson("/pubsub/peers?arg=" + encodeTopic(topic));
            return res.Strings || [];
        } catch { return []; }
    }));
    if (box) box.innerHTML = "";
    poolTopics().forEach((topic, i) => {
        const peers = results[i];
        state.topicPeers[topic] = peers;
        // Last-known membership per peer: stale peers keep their topics so
        // the peers page can log what they were part of.
        for (const m of peers) {
            const set = new Set(state.peerTopics[m] || []);
            set.add(topic);
            state.peerTopics[m] = [...set];
        }
        if (!box) return;

        const row = document.createElement("div");
        row.className = "topic-row" + (topic === focusTopic ? " topic-focus" : "");
        row.dataset.topic = topic;
        const color = topicColor(topic);
        row.innerHTML =
            "<div class='topic-name' style='color:" + color + "'>" + topic + "</div>" +
            "<div class='topic-peers'>" +
            (peers.length
                ? peers.map((p) => "<span class='p copyable'>" + roleIcon(p) + p + "</span>").join("")
                : "<span class='p'>no peers</span>") +
            "</div>";
        box.appendChild(row);
        if (topic === focusTopic && !focused) {
            focused = true;
            row.scrollIntoView({ block: "center" });
        }
    });
    drawMesh();
}

// ---------------------------------------------------------------------------
// Mesh topology walk (network view)
// ---------------------------------------------------------------------------
// The dashboard node only sees its own connections, which would reduce the
// graph to a star. Instead we walk the mesh: pool/miner nodes run their API
// on loopback with CORS enabled (the run script sets
// API.HTTPHeaders.Access-Control-Allow-Origin) and follow fixed port
// mappings (pool-<i>: swarm 4100+i -> api 5100+i, miner-<n>: 4200+n ->
// 5200+n). Starting from our own swarm peers — pool nodes only, the same
// isPoolPeer filter the peers page uses — we query each node's
// /swarm/peers and /pubsub/peers and accumulate the real adjacency.
// Node names (pool-3, miner-2, ...) are learned from heartbeat messages.

function apiPortForSwarmAddr(addr) {
    const m = (addr || "").match(/\/ip4\/127\.0\.0\.1\/tcp\/(4[12]\d\d)$/);
    if (!m) return null;
    const p = parseInt(m[1], 10);
    if (p >= 4101 && p <= 4160) return p + 1000;
    if (p >= 4201 && p <= 4299) return p + 1000;
    return null;
}

function apiPortForName(name) {
    let m = (name || "").match(/^pool-(\d+)$/);
    if (m) return 5100 + parseInt(m[1], 10);
    m = (name || "").match(/^miner-(\d+)$/);
    if (m) return 5200 + parseInt(m[1], 10);
    return null;
}

async function peerApi(port, path) {
    const ctrl = new AbortController();
    const t = setTimeout(() => ctrl.abort(), 1200);
    try {
        const resp = await fetch("http://127.0.0.1:" + port + "/api/v0" + path, {
            method: "POST",
            signal: ctrl.signal,
        });
        if (!resp.ok) throw new Error("HTTP " + resp.status);
        return await resp.json();
    } finally {
        clearTimeout(t);
    }
}

// True when a peer belongs to THIS machine's deployment (or predates v2
// cluster IDs), so loopback API port mapping is valid for it.
function isLocalDeploymentNode(id) {
    if (!state.localCluster) return true;
    const c = state.nodeCluster[id];
    return !c || c === state.localCluster;
}

// Chain agreement against our own tip (v2 `tip` heartbeats):
//   "fork"    — same height, different block hash (diverged chains)
//   "behind"  — >2 blocks behind our tip (still syncing)
//   "ahead"   — >2 blocks ahead of our tip (we are behind / possible fork)
//   "synced"  — within 2 blocks of our tip
//   "unknown" — no tip reported yet
function chainStatus(peer) {
    if (state.foreignPeers[peer]) return "foreign";
    const mine = state.self && state.nodeTip[state.self.ID];
    const theirs = state.nodeTip[peer];
    if (!mine || !theirs) return "unknown";
    if (mine.height === theirs.height) {
        return mine.hash === theirs.hash ? "synced" : "fork";
    }
    if (theirs.height < mine.height) {
        return mine.height - theirs.height <= 2 ? "synced" : "behind";
    }
    return theirs.height - mine.height <= 2 ? "synced" : "ahead";
}

async function refreshTopology() {
    const nodes = {};
    const edges = {};
    const selfId = state.self && state.self.ID;
    if (selfId) nodes[selfId] = { self: true };

    // Our own direct connections (outbound dials show the peers' listen
    // addrs, so the API port mapping works here).
    const queue = [];
    const queuedApi = new Set();
    const edge = (a, b) => {
        const key = a < b ? a + "|" + b : b + "|" + a;
        return edges[key] ||
            (edges[key] = { a: key.split("|")[0], b: key.split("|")[1], topics: {} });
    };
    const enqueue = (id, addr) => {
        if (!id || nodes[id]) return;
        // Loopback port mapping (5101+/5201+) only exists on THIS machine;
        // a remote deployment also has pool-1 / miner-1 on those ports.
        const api = isLocalDeploymentNode(id)
            ? (apiPortForName(state.names[id]) || apiPortForSwarmAddr(addr))
            : null;
        if (api && !queuedApi.has(api)) {
            queuedApi.add(api);
            queue.push({ id, api });
        } else if (!api) {
            nodes[id] = { leaf: true };
        }
    };
    state.peers.forEach((p) => {
        if (isStale(p.Peer)) return; // heartbeat went quiet: off the graph
        if (!isPoolPeer(p.Peer)) {
            // DHT/relay infrastructure is hidden unless the operator asks.
            if (state.showInfra) {
                nodes[p.Peer] = { infra: true };
                if (selfId) edge(selfId, p.Peer);
            }
            return;
        }
        if (selfId) edge(selfId, p.Peer);
        enqueue(p.Peer, p.Addr);
    });
    // Our own topic-mesh memberships (dashboard node's view).
    for (const [topic, members] of Object.entries(state.topicPeers)) {
        members.forEach((m) => {
            if (isStale(m)) return;
            if (selfId) edge(selfId, m).topics[topic] = true;
        });
    }

    // Walk: query each discovered node's API, BFS up to 3 rounds.
    let rounds = 0;
    while (queue.length && rounds < 3 && Object.keys(nodes).length < 60) {
        rounds++;
        const batch = queue.splice(0, queue.length);
        await Promise.all(batch.map(async (n) => {
            try {
                const id = await peerApi(n.api, "/id");
                const pid = id.ID;
                // A tunneled 127.0.0.1 port can belong to a different node;
                // never attribute its vitals or edges to the wrong peer.
                if (pid !== n.id) return;
                // Capture vitals during the walk so the detail panel and the
                // stale log have data even for nodes our own daemon never
                // connected to directly.
                const f = state.peerFacts[pid] || (state.peerFacts[pid] = {});
                if (id.AgentVersion) f.agent = fmtAgent(id.AgentVersion);
                f.when = Date.now();
                nodes[pid] = { api: n.api };
                // Peers, bandwidth and all topic memberships in parallel —
                // sequential round trips made a dead node cost ~20s per walk
                // round.
                const [sw, bw, ...topicResults] = await Promise.all([
                    peerApi(n.api, "/swarm/peers"),
                    peerApi(n.api, "/stats/bw").catch(() => null),
                    ...poolTopics().map((t) =>
                        peerApi(n.api, "/pubsub/peers?arg=" + encodeTopic(t)).catch(() => null)),
                ]);
                if (bw) {
                    const d = peerDetails[pid] || (peerDetails[pid] = { when: 0 });
                    if (!d.when || Date.now() - d.when > 3000) {
                        d.bw = bw;
                        d.when = Date.now();
                    }
                }
                for (const sp of sw.Peers || []) {
                    if (isStale(sp.Peer)) continue;
                    if (!isPoolPeer(sp.Peer)) continue;
                    edge(pid, sp.Peer);
                    enqueue(sp.Peer, sp.Addr);
                }
                poolTopics().forEach((topic, i) => {
                    const tp = topicResults[i];
                    for (const member of (tp && tp.Strings) || []) {
                        if (isStale(member)) continue;
                        edge(pid, member).topics[topic] = true;
                        const set = new Set(state.peerTopics[member] || []);
                        set.add(topic);
                        state.peerTopics[member] = [...set];
                    }
                });
            } catch { /* node unreachable or CORS off; it stays a leaf */ }
        }));
    }

    // Merge v2 heartbeat-reported GossipSub neighbors: this is what lets
    // the Pool Mesh draw REMOTE-to-REMOTE edges even though the browser
    // cannot reach another machine's loopback CoreAPI.
    for (const key of Object.keys(state.meshNeighbors)) {
        const [a, b] = key.split("|");
        if (isStale(a) || isStale(b)) continue;
        if (!isPoolPeer(a) || !isPoolPeer(b)) continue;
        edge(a, b).gossip = true;
        if (!nodes[a]) nodes[a] = { leaf: true };
        if (!nodes[b]) nodes[b] = { leaf: true };
    }

    // Merge over the last known graph instead of replacing it: on a fresh
    // page load the first walks run before the peer/topic polls have
    // answered, so the walk sees an empty mesh and would blank the graph
    // that loadState() just restored. Entries the walk didn't re-confirm
    // survive until their heartbeat clock says stale (STALE_MS), so dead
    // nodes still drop off.
    for (const [id, n] of Object.entries(state.nodes)) {
        if (!nodes[id] && !isStale(id)) nodes[id] = n;
    }
    for (const [k, e] of Object.entries(state.edges)) {
        if (!edges[k] && !isStale(e.a) && !isStale(e.b)) edges[k] = e;
    }
    state.nodes = nodes;
    state.edges = edges;
    drawMesh();
}

function meshNodeRole(id) {
    if (state.nodeRole[id]) return state.nodeRole[id];
    const name = state.names[id] || "";
    if (name.startsWith("pool-")) return "pool";
    if (name.startsWith("miner-")) return "miner";
    if (name.startsWith("dashboard")) return "dashboard";
    return state.nodes[id] && state.nodes[id].infra ? "infra" : "other";
}

function shortNodeName(id) {
    const name = (state.names[id] || "").split("@")[0];
    if (name) return name;
    return state.nodes[id] && state.nodes[id].infra ? "dht/relay" : shortPeer(id);
}

function drawMeshLegend() {
    const legend = el("mesh-legend");
    if (!legend) return;
    legend.innerHTML = Object.entries(TOPIC_COLORS)
        .map(([t, c]) => "<span><span class='swatch' style='background:" + c + "'></span>" + shortTopic(t) + "</span>")
        .join("") +
        "<span><span class='swatch' style='background:var(--border)'></span>swarm / gossip link</span>" +
        "<span><span class='swatch ring-swatch' style='border-color:" + THEME.accent2 + "'></span>pool</span>" +
        "<span><span class='swatch ring-swatch' style='border-color:" + THEME.accent + "'></span>miner</span>" +
        "<span><span class='swatch ring-swatch dashed' style='border-color:#ff9100'></span>chain fork</span>" +
        "<span><span class='swatch ring-swatch dashed' style='border-color:" + THEME.chainForeign + "'></span>foreign chain</span>";
}

// Status strip above the graph: mesh scope, public vs --protocol private
// namespace, anchor enforcement, and chain-agreement summary.
function renderMeshStatus() {
    const bar = el("mesh-status");
    if (!bar) return;
    const selfId = state.self && state.self.ID;
    const priv = !!(selfId && state.nodePrivate[selfId]);
    const scope = (selfId && state.nodeScope[selfId]) || wireChain || "detecting…";
    const anchor = (selfId && state.nodeEnforceAnchor[selfId]) || "off";
    const counts = { synced: 0, fork: 0, behind: 0, ahead: 0, foreign: 0 };
    Object.keys(state.nodes).forEach((id) => {
        if (meshNodeRole(id) === "infra") return;
        const s = chainStatus(id);
        if (s in counts) counts[s]++;
    });
    const chainBadge = counts.fork
        ? "<span class='mesh-badge bad'>CHAIN FORK (" + counts.fork + ")</span>"
        : (counts.behind + counts.ahead)
            ? "<span class='mesh-badge warn'>SYNCING (" + (counts.behind + counts.ahead) + " behind/ahead)</span>"
            : counts.synced
                ? "<span class='mesh-badge ok'>CHAIN IN SYNC (" + counts.synced + " nodes)</span>"
                : "<span class='mesh-badge'>awaiting tips…</span>";
    bar.innerHTML =
        "<span class='mesh-badge'>scope <b>" + scope + "</b></span>" +
        (priv
            ? "<span class='mesh-badge private'>PRIVATE MESH (--protocol)</span>"
            : "<span class='mesh-badge'>public namespace</span>") +
        "<span class='mesh-badge'>anchor: <b>" + anchor + "</b></span>" +
        chainBadge +
        (counts.foreign ? "<span class='mesh-badge bad'>" + counts.foreign + " foreign quarantined</span>" : "") +
        "<label class='mesh-infra-toggle'><input type='checkbox' id='mesh-show-infra'" +
        (state.showInfra ? " checked" : "") + "> show DHT / relays</label>";
    const toggle = el("mesh-show-infra");
    if (toggle && !toggle.dataset.bound) {
        toggle.dataset.bound = "1";
        toggle.addEventListener("change", () => {
            state.showInfra = toggle.checked;
            refreshTopology();
        });
    }
}

// Pool Mesh placeholder: the gnostr logo sits in the canvas, dimmed, until
// there is a graph to draw (first-ever load without a snapshot, or a mesh
// walk that found nothing yet).
const meshLogo = new Image();
meshLogo.src = "gnostr.svg";
meshLogo.onload = () => {
    if (Object.keys(state.nodes).length < 2) drawMesh();
};

function drawMesh() {
    const cv = el("mesh-graph");
    if (!cv) return; // pages without the mesh canvas (messages, topics)
    renderMeshStatus();
    // The layout stretches the canvas (network page: fills the viewport
    // above the Swarm Peers card). Keep the buffer matched to the CSS
    // size at the device pixel ratio so the graph stays crisp instead of
    // scaling a fixed buffer; all drawing below uses CSS-pixel
    // coordinates via the transform.
    const dpr = window.devicePixelRatio || 1;
    const W = cv.clientWidth || cv.width;
    const H = cv.clientHeight || cv.height;
    const bw = Math.round(W * dpr), bh = Math.round(H * dpr);
    if (cv.width !== bw || cv.height !== bh) {
        cv.width = bw;
        cv.height = bh;
    }
    const ctx = cv.getContext("2d");
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.clearRect(0, 0, W, H);

    const ids = Object.keys(state.nodes).filter((id) => !isStale(id));
    state.meshSpots = [];

    if (ids.length < 2) {
        if (meshLogo.complete && meshLogo.naturalWidth) {
            const s = Math.min(W, H) * 0.55;
            ctx.globalAlpha = 0.22;
            ctx.drawImage(meshLogo, W / 2 - s / 2, H / 2 - s / 2, s, s);
            ctx.globalAlpha = 1;
        }
        drawMeshLegend();
        return;
    }

    // Stable cluster-grouped layout: one box per deployment (this machine
    // first, then remote clusters alphabetically), nodes ordered by role
    // (dashboard, pools, miners) then numeric name so positions never
    // jump around between 5s refreshes.
    const roleRank = { dashboard: 0, pool: 1, miner: 2, other: 3, infra: 4 };
    const groups = {};
    ids.forEach((id) => {
        const key = state.nodeCluster[id] ||
            (state.nodes[id].infra ? "__infra__" : "__unknown__");
        (groups[key] || (groups[key] = [])).push(id);
    });
    const keys = Object.keys(groups).sort((a, b) => {
        if (a === state.localCluster) return -1;
        if (b === state.localCluster) return 1;
        const rank = (k) => (k === "__unknown__" ? 2 : k === "__infra__" ? 3 : 1);
        return rank(a) - rank(b) || a.localeCompare(b);
    });
    keys.forEach((k) => {
        groups[k].sort((a, b) => {
            const ra = roleRank[meshNodeRole(a)] ?? 3;
            const rb = roleRank[meshNodeRole(b)] ?? 3;
            if (ra !== rb) return ra - rb;
            const na = shortNodeName(a), nb = shortNodeName(b);
            return na.localeCompare(nb, undefined, { numeric: true }) || a.localeCompare(b);
        });
    });

    const CELL_W = 96, CELL_H = 64, PAD = 14, HEADER = 28, GAP = 18;
    const boxes = keys.map((k) => {
        const members = groups[k];
        const cols = Math.min(4, Math.max(1, Math.ceil(Math.sqrt(members.length * 1.5))));
        const rows = Math.ceil(members.length / cols);
        return {
            key: k,
            members,
            cols,
            w: Math.max(150, cols * CELL_W + PAD * 2),
            h: HEADER + rows * CELL_H + PAD,
        };
    });
    // Flow boxes left-to-right across the available width.
    const maxRowW = Math.max(280, W - 24);
    let rowW = 0, rowH = 0, totalH = 12;
    const rowsOfBoxes = [];
    let cur = [];
    boxes.forEach((b) => {
        if (cur.length && rowW + GAP + b.w > maxRowW) {
            rowsOfBoxes.push({ boxes: cur, w: rowW, h: rowH });
            totalH += rowH + GAP;
            cur = []; rowW = 0; rowH = 0;
        }
        cur.push(b);
        rowW += (cur.length > 1 ? GAP : 0) + b.w;
        rowH = Math.max(rowH, b.h);
    });
    if (cur.length) {
        rowsOfBoxes.push({ boxes: cur, w: rowW, h: rowH });
        totalH += rowH;
    }
    const scale = Math.min(1, (H - 12) / Math.max(1, totalH));
    let y = Math.max(6, (H - totalH * scale) / 2);
    const pos = {};
    rowsOfBoxes.forEach((r) => {
        let x = Math.max(8, (W - r.w * scale) / 2);
        r.boxes.forEach((b) => {
            b.x = x; b.y = y;
            b.members.forEach((id, i) => {
                const col = i % b.cols, row = Math.floor(i / b.cols);
                const usedCols = Math.min(b.cols, b.members.length - row * b.cols);
                const rowOffset = ((b.cols - usedCols) * CELL_W) / 2;
                pos[id] = {
                    x: x + (PAD + rowOffset + col * CELL_W + CELL_W / 2) * scale,
                    y: y + (HEADER + row * CELL_H + 24) * scale,
                };
            });
            x += (b.w + GAP) * scale;
        });
        y += (r.h + GAP) * scale;
    });

    // Cluster containers + headers.
    boxes.forEach((b) => {
        const isLocal = b.key === state.localCluster;
        const isSpecial = b.key.startsWith("__");
        const label = isLocal
            ? "this machine · " + b.key
            : isSpecial
                ? (b.key === "__infra__" ? "infrastructure (DHT / relays)" : "pre-v2 nodes (no cluster id)")
                : "cluster " + b.key;
        const statuses = b.members.map(chainStatus);
        const badge = statuses.includes("fork") || statuses.includes("foreign")
            ? { text: statuses.includes("fork") ? "CHAIN FORK" : "FOREIGN CHAIN", color: THEME.chainForeign }
            : statuses.includes("behind") || statuses.includes("ahead")
                ? { text: "SYNCING", color: THEME.slew }
                : statuses.includes("synced")
                    ? { text: "IN SYNC", color: THEME.accent }
                    : null;
        const bx = b.x, by = b.y, bw2 = b.w * scale, bh2 = b.h * scale;
        ctx.save();
        ctx.globalAlpha = 0.5;
        ctx.fillStyle = THEME.panel;
        ctx.strokeStyle = isLocal ? THEME.meshPeer : THEME.border;
        ctx.lineWidth = isLocal ? 1.4 : 1;
        ctx.beginPath();
        if (ctx.roundRect) ctx.roundRect(bx, by, bw2, bh2, 8);
        else ctx.rect(bx, by, bw2, bh2);
        ctx.fill();
        ctx.globalAlpha = 0.9;
        ctx.stroke();
        ctx.globalAlpha = 1;
        ctx.fillStyle = isLocal ? THEME.fg : THEME.dim;
        ctx.font = "600 " + Math.max(9, 11 * scale) + "px ui-monospace, Menlo, monospace";
        ctx.textAlign = "left";
        ctx.textBaseline = "middle";
        ctx.fillText(label, bx + 10 * scale, by + 14 * scale);
        if (badge) {
            ctx.fillStyle = badge.color;
            ctx.font = "700 " + Math.max(8, 10 * scale) + "px ui-monospace, Menlo, monospace";
            ctx.textAlign = "right";
            ctx.fillText(badge.text, bx + bw2 - 10 * scale, by + 14 * scale);
        }
        ctx.restore();
    });

    // Edges: gray thin line for a bare swarm/gossip connection, one colored
    // curve per shared pubsub topic. Hovering a node brightens its edges.
    const hover = state.meshHover || null;
    Object.values(state.edges).forEach((e) => {
        const pa = pos[e.a], pb = pos[e.b];
        if (!pa || !pb) return;
        const hot = hover && (e.a === hover || e.b === hover);
        ctx.globalAlpha = hot ? 1 : 0.25;
        const topics = Object.keys(e.topics);
        if (!topics.length) {
            ctx.strokeStyle = hot ? THEME.edgeHot : THEME.border;
            ctx.lineWidth = (hot ? 1.6 : 1) * scale;
            ctx.beginPath();
            ctx.moveTo(pa.x, pa.y);
            ctx.lineTo(pb.x, pb.y);
            ctx.stroke();
            ctx.globalAlpha = 1;
            return;
        }
        let offset = -((topics.length - 1) / 2);
        topics.forEach((t) => {
            ctx.strokeStyle = topicColor(t) || THEME.border;
            ctx.lineWidth = (hot ? 2.4 : 1.5) * scale;
            ctx.beginPath();
            ctx.moveTo(pa.x, pa.y);
            const mx = (pa.x + pb.x) / 2 + offset * 6 * scale;
            const my = (pa.y + pb.y) / 2 + offset * 6 * scale;
            ctx.quadraticCurveTo(mx, my, pb.x, pb.y);
            ctx.stroke();
            offset += 1;
        });
        ctx.globalAlpha = 1;
    });

    // Nodes on top of edges, with role glyph + readable name label.
    const POOL_PATH = new Path2D("M8 2 C8 2 3.5 7 3.5 10 a4.5 4.5 0 0 0 9 0 C12.5 7 8 2 8 2 Z");
    const MINER_PATH = new Path2D("M3 13 L9 7 M6.5 8.5 C7 5 10 2.8 13.5 2.5 C13 6 10.5 8.7 7.2 9.3 Z");
    ids.forEach((id) => {
        const p = pos[id];
        if (!p) return;
        const isSelf = state.self && id === state.self.ID;
        const role = meshNodeRole(id);
        const status = chainStatus(id);
        const r = (isSelf ? 13 : 11) * scale;
        ctx.fillStyle = isSelf ? THEME.selfFill : THEME.panel;
        ctx.strokeStyle = isSelf ? THEME.accent
            : status === "foreign" ? THEME.chainForeign
            : status === "fork" ? "#ff9100"
            : role === "pool" ? THEME.accent2
            : role === "miner" ? THEME.accent
            : THEME.border;
        ctx.setLineDash(status === "foreign" ? [4, 3] : status === "fork" ? [3, 2] : role === "infra" ? [2, 2] : []);
        ctx.lineWidth = (isSelf ? 3 : 2) * scale;
        ctx.beginPath();
        ctx.arc(p.x, p.y, r, 0, 2 * Math.PI);
        ctx.fill();
        ctx.stroke();
        ctx.setLineDash([]);

        if (state.meshDetailPeer === id) {
            ctx.strokeStyle = "#e040fb";
            ctx.lineWidth = 1.5 * scale;
            ctx.beginPath();
            ctx.arc(p.x, p.y, r + 5 * scale, 0, 2 * Math.PI);
            ctx.stroke();
        }

        const icon = role === "pool" ? POOL_PATH : role === "miner" ? MINER_PATH : null;
        if (icon) {
            const s = (r * 0.95) / 16;
            ctx.save();
            ctx.translate(p.x, p.y);
            ctx.scale(s, s);
            ctx.translate(-8, -8);
            ctx.strokeStyle = role === "pool" ? THEME.accent2 : THEME.accent;
            ctx.lineWidth = 1.7 / s;
            ctx.stroke(icon);
            ctx.restore();
        } else if (role === "dashboard") {
            ctx.fillStyle = THEME.dim;
            ctx.font = "700 " + 9 * scale + "px sans-serif";
            ctx.textAlign = "center";
            ctx.textBaseline = "middle";
            ctx.fillText("UI", p.x, p.y);
        }

        ctx.fillStyle = status === "fork" ? "#ff9100" : status === "foreign" ? THEME.chainForeign : THEME.fg;
        ctx.font = "500 " + Math.max(8, 10.5 * scale) + "px ui-monospace, Menlo, monospace";
        ctx.textAlign = "center";
        ctx.textBaseline = "top";
        ctx.fillText(shortNodeName(id), p.x, p.y + r + 4 * scale);

        state.meshSpots.push({ id, x: p.x, y: p.y });
    });

    drawMeshLegend();
}

// Node detail panel: pressing a mesh circle opens a summary beside the
// graph (which flexes smaller to make room). Latency comes from our own
// swarm list; bandwidth/agent/addresses are fetched live from the node's
// loopback API (the walk already discovered its port). Miner facts (shares,
// nonce window, hashrate, clock) come from heartbeats.
function renderMeshDetailFacts(id) {
    const set = (key, val) => { const e = el(key); if (e) e.textContent = val; };
    const role = meshNodeRole(id);
    set("md-role", role);
    const cluster = state.nodeCluster[id];
    set("md-cluster", cluster
        ? cluster + (cluster === state.localCluster ? " (this machine)" : " (remote deployment)")
        : "pre-v2 node (unreported)");
    const build = state.peerVersion[id];
    if (build) set("md-build", build);
    const scope = state.nodeScope[id] || state.nodeChain[id];
    set("md-scope", scope || "—");
    const tip = state.nodeTip[id];
    const status = chainStatus(id);
    const tipEl = el("md-tip");
    if (tipEl) {
        if (tip) {
            tipEl.textContent = "height " + tip.height + " · " + (status === "fork" ? "FORK · " : status === "synced" ? "in sync · " : status + " · ") + tip.hash;
            tipEl.style.color = status === "fork" ? "#ff9100" : status === "foreign" ? THEME.chainForeign : "";
        } else {
            tipEl.textContent = status === "foreign" ? "foreign chain (quarantined)" : "—";
        }
    }
    set("md-anchor", state.nodeEnforceAnchor[id] || "—");
    const sv2 = state.nodeSv2Port[id];
    set("md-sv2", sv2 ? "0.0.0.0:" + sv2 + " (downstream SV2)" : "—");
}

async function refreshMeshDetail() {
    const id = state.meshDetailPeer;
    if (!id) return;
    renderMeshDetailFacts(id);
    const p = state.peers.find((x) => x.Peer === id);
    const f = state.peerFacts[id] || {};
    const d = peerDetails[id];
    const bwText = (bw) => humanBytes(bw.RateIn || 0) + "/s in · " + humanBytes(bw.RateOut || 0) + "/s out";
    el("md-latency").textContent = (p && p.Latency) || f.latency || "—";
    const api = isLocalDeploymentNode(id) && state.nodes[id] && state.nodes[id].api;
    if (!api) {
        // Remote/leaf node: bandwidth and listen addrs come from the
        // node's own loopback API, which is unreachable cross-machine.
        el("md-bw").textContent = d && d.bw ? bwText(d.bw) : "remote (gossip only)";
        if (!state.peerVersion[id] && f.agent) el("md-build").textContent = f.agent;
        el("md-addrs").innerHTML = f.addr
            ? "<div>" + f.addr + "</div>"
            : "<div>listen addrs available on the node's own host</div>";
        return;
    }
    try {
        const bw = await peerApi(api, "/stats/bw");
        el("md-bw").textContent = bwText(bw);
    } catch {
        el("md-bw").textContent = d && d.bw ? bwText(d.bw) + " (last known)" : "api unreachable";
    }
    try {
        const nid = await peerApi(api, "/id");
        if (nid.ID && nid.ID !== id) return;
        if (!state.peerVersion[id]) el("md-build").textContent = fmtAgent(nid.AgentVersion);
        // Never truncate listen addresses: the operator debugging a dial
        // needs every full multiaddr.
        const addrs = nid.Addresses || [];
        el("md-addrs").innerHTML = addrs.map((a) => "<div>" + a + "</div>").join("");
    } catch {
        if (!state.peerVersion[id] && f.agent) el("md-build").textContent = f.agent + " (last known)";
    }
}

function openMeshDetail(id) {
    const panel = el("mesh-detail");
    if (!panel) return;
    state.meshDetailPeer = id;
    panel.classList.remove("hidden");
    const name = state.names[id];
    el("md-title").innerHTML = roleIcon(id) + " " + (name || shortPeer(id));
    el("md-peer").textContent = id;
    el("md-build").textContent = state.peerVersion[id] || "—";
    el("md-addrs").innerHTML = "";
    const topics = new Set();
    Object.values(state.edges).forEach((e) => {
        if (e.a === id || e.b === id) Object.keys(e.topics).forEach((t) => topics.add(t));
    });
    el("md-topics").innerHTML = [...topics].sort().map((t) =>
        "<span class='topic-tag' style='color:" + (topicColor(t) || THEME.dim) + "'>" +
        shortTopic(t) + "</span>").join(" ") || "—";
    const m = state.miners[id];
    const vs = verifiedScore(id);
    el("md-miner").innerHTML = m
        ? "<dl class='peer-detail'>" +
          "<dt>Shares</dt><dd>" + m.shares + "</dd>" +
          // No self-reported hashrate here — ever (the designer's one
          // rule: pools verify, self-reports are never trusted, and a
          // number on screen reads as trusted no matter the label).
          // The only hashrate this card shows is the pool-verified one.

          (vs ? "<dt>Verified H/s</dt><dd title='" + vs.detail + "'>" + fmtHashrate(vs.median) +
              " H/s <span class='gaps'>pool-verified · " + vs.count + " pool" + (vs.count > 1 ? "s" : "") + "</span></dd>" : "") +
          (m.nonce ? "<dt>Nonce</dt><dd>start " + m.nonce.start + " · stride " + m.nonce.stride +
              (Array.isArray(m.nonce.gaps) && m.nonce.gaps.length
                  ? " · gaps " + m.nonce.gaps.map((g) => fmtNonce(g[0]) + "–" + fmtNonce(g[1])).join(", ")
                  : "") + "</dd>" : "") +
          "<dt>Clock</dt><dd>" + clockBadge(id) + "</dd>" +
          "</dl>"
        : (vs
            ? "<dl class='peer-detail'><dt>Verified H/s</dt><dd title='" + vs.detail + "'>" +
              fmtHashrate(vs.median) + " H/s <span class='gaps'>pool-verified · " + vs.count +
              " pool" + (vs.count > 1 ? "s" : "") + "</span></dd></dl>"
            : "");
    el("md-peers-link").href = "peers.html?peer=" + encodeURIComponent(id);
    refreshMeshDetail();
    if (state.meshDetailTimer) clearInterval(state.meshDetailTimer);
    state.meshDetailTimer = setInterval(refreshMeshDetail, 3000);
    drawMesh(); // canvas flexed smaller; resync buffer and redraw
}

function closeMeshDetail() {
    const panel = el("mesh-detail");
    if (!panel) return;
    state.meshDetailPeer = null;
    panel.classList.add("hidden");
    if (state.meshDetailTimer) {
        clearInterval(state.meshDetailTimer);
        state.meshDetailTimer = null;
    }
    drawMesh();
}

// Click a peer node in the mesh graph to open its detail panel.
(function () {
    const cv = el("mesh-graph");
    if (!cv) return;
    // meshSpots are in CSS pixels (drawMesh transforms by devicePixelRatio).
    const spotAt = (ev) => {
        const r = cv.getBoundingClientRect();
        const x = ev.clientX - r.left;
        const y = ev.clientY - r.top;
        return (state.meshSpots || []).find((s) => Math.hypot(s.x - x, s.y - y) <= 16) || null;
    };
    cv.addEventListener("click", (ev) => {
        const hit = spotAt(ev);
        if (hit) openMeshDetail(hit.id);
    });
    const close = el("md-close");
    if (close) close.addEventListener("click", closeMeshDetail);
    document.addEventListener("keydown", (ev) => {
        if (ev.key === "Escape" && state.meshDetailPeer) closeMeshDetail();
    });
    // Hovering a node brightens its edges (drawMesh reads state.meshHover).
    cv.addEventListener("mousemove", (ev) => {
        const hit = spotAt(ev);
        const id = hit ? hit.id : null;
        if (id !== (state.meshHover || null)) {
            state.meshHover = id;
            cv.style.cursor = id ? "pointer" : "";
            cv.title = id ? shortNodeName(id) + " · " + id : "";
            drawMesh();
        }
    });
    cv.addEventListener("mouseleave", () => {
        if (state.meshHover) {
            state.meshHover = null;
            cv.style.cursor = "";
            drawMesh();
        }
    });
    window.addEventListener("resize", drawMesh);
    // Redraw on ANY canvas box change — window resize, detail panel
    // open/close, flex redistribution — so the buffer always matches the
    // CSS size and the graph always respects the space it actually has.
    if (typeof ResizeObserver !== "undefined") {
        new ResizeObserver(() => drawMesh()).observe(cv);
    }
})();

// ---------------------------------------------------------------------------
// Live message feed (pubsub/sub streams)
// ---------------------------------------------------------------------------

function pushMessage(topic, msg) {
    const text = decodeTopic(msg.data || "");
    let pretty = text;
    let obj = null;
    try {
        obj = JSON.parse(text);
        pretty = JSON.stringify(obj, null, 2);
    } catch { /* raw bytes */ }
    // Heartbeats carry {"pool":"pool-3","peer":"12D3..."}: learn node names
    // so the mesh graph can label and locate nodes. Miner heartbeats also
    // carry the run's nonce partition and share count for the miners panel.
    if (obj && obj.peer && obj.pool) {
        state.names[obj.peer] = obj.pool;
        state.lastSeen[obj.peer] = new Date(); // liveness for stale detection
        if (obj.chain) state.nodeChain[obj.peer] = obj.chain;
        // v2 observability fields (older nodes simply omit them).
        if (obj.role) state.nodeRole[obj.peer] = obj.role;
        if (obj.cluster) state.nodeCluster[obj.peer] = obj.cluster;
        if (obj.tip && typeof obj.tip.height === "number") state.nodeTip[obj.peer] = obj.tip;
        if (obj.scope) state.nodeScope[obj.peer] = obj.scope;
        if (typeof obj.private === "boolean") state.nodePrivate[obj.peer] = obj.private;
        if (obj.enforce_anchor) state.nodeEnforceAnchor[obj.peer] = obj.enforce_anchor;
        if (obj.sv2_port) state.nodeSv2Port[obj.peer] = obj.sv2_port;
        if (Array.isArray(obj.neighbors)) {
            obj.neighbors.forEach((nb) => {
                if (!nb || nb === obj.peer || isStale(nb)) return;
                const key = obj.peer < nb ? obj.peer + "|" + nb : nb + "|" + obj.peer;
                state.meshNeighbors[key] = true;
            });
        }
        // Chain-scoped topics keep foreign payloads off the wire, so a
        // foreign chain here means a misconfigured or unscoped peer:
        // keep it visible on the graph as quarantined, but never let it
        // drive the protocol badge, clock panel, or miner accounting.
        if (isForeignChain(obj)) {
            state.foreignPeers[obj.peer] = true;
            return;
        }
        state.foreignPeers[obj.peer] = false;
        // The REAL build stamp rides the heartbeat ("v": "0.5.19 (hash)")
        // — the wire AgentVersion is the vendored kubo fork's hardcoded
        // override ("gnostr-pool/0.43.1") and identifies nothing.
        if (obj.v) state.peerVersion[obj.peer] = obj.v;
        if (obj.clock) state.clocks[obj.peer] = obj.clock;
        if (obj.proto) {
            const isNew = !(obj.proto in state.protocols);
            state.protocols[obj.proto] = (state.protocols[obj.proto] || 0) + 1;
            if (isNew) renderProtocol();
        }
        if (obj.chain) {
            if (state.self && obj.peer === state.self.ID) {
                // Our own node's heartbeat: this is the chain being mined
                // here — the badge should show THIS one, not the mesh mix.
                state.localChain = obj.chain;
                state.localIdent = obj.pool;
                state.localCluster = obj.cluster || null;
            }
            const isNew = !(obj.chain in state.chains);
            state.chains[obj.chain] = (state.chains[obj.chain] || 0) + 1;
            if (isNew) renderProtocol();
        }
        if (obj.nonce) {
            state.miners[obj.peer] = {
                name: obj.pool,
                shares: obj.shares || 0,
                nonce: obj.nonce || null,
                hashrate: obj.hashrate || null,
                lastSeen: new Date(),
            };
            renderMiners();
        }
        if (state.meshDetailPeer === obj.peer) renderMeshDetailFacts(obj.peer);
    }
    // Pool hashrate attestations (sample-hash-rate protocol): each pool
    // verifies share PoW over the BFT-timed window and gossips the score it
    // computed. Only the latest window per miner is kept; a new window
    // replaces the previous pool set.
    if (obj && obj.type === "hashrate-score" && obj.miner && obj.pool &&
        !isForeignChain(obj)) {
        const entry = state.scores[obj.miner] ||
            (state.scores[obj.miner] = { window: 0, pools: {}, when: null });
        if (obj.window >= entry.window) {
            if (obj.window > entry.window) entry.pools = {};
            entry.window = obj.window;
            entry.pools[obj.pool] = {
                shares: obj.shares || 0,
                avgBits: obj.avg_bits || 0,
                hashrate: obj.hashrate || 0,
            };
            entry.when = new Date();
            renderMiners();
            renderPeers();
        }
    }
    // Mempool feed (gnostr-pool/mempool/v1): the run script's sidecar
    // publishes getmempoolinfo + the newest txs every 2s.
    if (obj && obj.type === "mempool") {
        handleMempool(obj);
    }
    // Template feed (gnostr-pool/templates/v1): the orchestrator publishes
    // the current getblocktemplate every 2s — the block miners are mining.
    if (obj && obj.type === "template") {
        handleTemplate(obj);
    }

    const from = decodeTopic(msg.from || "?");
    state.messages.unshift({ topic, from, when: new Date(), body: pretty });
    if (state.messages.length > MAX_FEED) state.messages.pop();

    renderFeed();
}

// The message feed: grouped by topic, groups fold open on click. Open state
// persists across re-renders and page reloads (localStorage), so a group
// stays open while you scroll and inspect it.
let feedOpen = {};
try { feedOpen = JSON.parse(localStorage.getItem("msgFeedOpen") || "{}"); } catch { /* private mode */ }

// Search/sort controls for the feed, persisted across reloads.
const feedCtl = { q: "", groupSort: "activity", msgOrder: "oldest" };
try { Object.assign(feedCtl, JSON.parse(localStorage.getItem("msgFeedCtl") || "{}")); } catch { /* ignore */ }
function saveFeedCtl() { try { localStorage.setItem("msgFeedCtl", JSON.stringify(feedCtl)); } catch { /* ignore */ } }

function bindFeedControls() {
    const q = el("msg-filter"), mo = el("msg-order");
    if (!q || q.dataset.bound) return;
    q.dataset.bound = "1";
    q.value = feedCtl.q;
    q.addEventListener("input", () => { feedCtl.q = q.value; saveFeedCtl(); renderFeed(); });
    // Chevron-only toggle: up = oldest first, down = newest first. The
    // glyph comes from CSS so the button carries no text.
    const paintOrder = () => mo.classList.toggle("desc", feedCtl.msgOrder === "newest");
    paintOrder();
    mo.addEventListener("mousedown", (e) => {
        e.preventDefault();
        feedCtl.msgOrder = feedCtl.msgOrder === "newest" ? "oldest" : "newest";
        saveFeedCtl(); paintOrder(); renderFeed();
    });
}

function renderFeed() {
    const mc = el("msg-count");
    const feed = el("msg-feed");
    if (!mc || !feed) return; // local view streams heartbeats but has no feed
    bindFeedControls();
    // Delegated toggle, bound once. mousedown (not click) so a re-render
    // triggered by a streaming message can never swap the DOM between
    // press and release and swallow the gesture.
    if (!feed.dataset.foldBound) {
        feed.dataset.foldBound = "1";
        feed.addEventListener("mousedown", (e) => {
            const head = e.target.closest(".msg-group-head");
            if (!head || !feed.contains(head)) return;
            const topic = head.parentElement.dataset.topic;
            if (!topic) return;
            feedOpen[topic] = !feedOpen[topic];
            try { localStorage.setItem("msgFeedOpen", JSON.stringify(feedOpen)); } catch { /* ignore */ }
            renderFeed();
        });
    }
    mc.textContent = state.messages.length;
    feed.innerHTML = "";
    if (!state.messages.length) {
        feed.innerHTML = "<div class='empty'>Waiting for pool messages…</div>";
        return;
    }
    // Filter by search string. Syntax: space separates AND clauses, "+"
    // separates OR terms within a clause, "quoted" segments are exact
    // literals. Example: "samples"+"10" "pool-1" = (samples OR 10) AND
    // pool-1. Terms match topic, sender, or body.
    const clauses = [];
    let clause = [], buf = "", inQ = false, quoted = false;
    const pushTerm = () => {
        const t = (quoted ? buf : buf.trim()).toLowerCase();
        buf = ""; quoted = false;
        if (!t) return;
        // field:value scopes the term: topic: and from: hit message
        // metadata, anything else looks up the key (dot path allowed) in
        // the JSON body, e.g. chain:"regtest".
        const fm = t.match(/^([a-z_][\w.]*):(.*)$/s);
        clause.push(fm ? { f: fm[1], t: fm[2] } : { t });
    };
    const pushClause = () => { pushTerm(); if (clause.length) clauses.push(clause); clause = []; };
    for (const ch of feedCtl.q) {
        if (ch === '"') { inQ = !inQ; if (inQ) quoted = true; continue; }
        if (inQ) { buf += ch; continue; }
        if (ch === "+") { pushTerm(); continue; }
        if (ch === " " || ch === "\t") { pushClause(); continue; }
        buf += ch;
    }
    pushClause();
    const bodyField = (body, path) => {
        try {
            let v = JSON.parse(body);
            for (const k of path.split(".")) {
                if (v === null || typeof v !== "object") return undefined;
                v = v[k];
            }
            return v;
        } catch { return undefined; }
    };
    const termHit = (m, term) => {
        if (!term.f) {
            const hay = (m.topic + " " + m.from + " " + m.body).toLowerCase();
            return hay.includes(term.t);
        }
        if (term.f === "topic") return m.topic.toLowerCase().includes(term.t);
        if (term.f === "from") return m.from.toLowerCase().includes(term.t);
        const v = bodyField(m.body, term.f);
        if (v === undefined) return false;
        const s = (v !== null && typeof v === "object") ? JSON.stringify(v) : String(v);
        return s.toLowerCase().includes(term.t);
    };
    const visible = clauses.length
        ? state.messages.filter((m) => clauses.every((c) => c.some((t) => termHit(m, t))))
        : state.messages;
    if (clauses.length) mc.textContent = visible.length + "/" + state.messages.length;
    if (!visible.length) {
        feed.innerHTML = "<div class='empty'>No messages match “" + feedCtl.q.trim() + "”</div>";
        return;
    }
    const groups = {};
    for (const m of visible) (groups[m.topic] ||= []).push(m);
    // Groups are always alphabetical so the headers never jump around as
    // messages stream in.
    const topics = Object.keys(groups).sort();
    for (const topic of topics) {
        const msgs = groups[topic];
        if (!msgs || !msgs.length) continue;
        const open = !!feedOpen[topic];
        const color = topicColor(topic);
        const group = document.createElement("div");
        group.className = "msg-group" + (open ? " open" : "");
        group.dataset.topic = topic;
        const head = document.createElement("div");
        head.className = "msg-group-head";
        head.innerHTML =
            "<span class='fold'></span>" +
            "<span class='topic-tag' style='color:" + color + "'>" + shortTopic(topic) + "</span>" +
            "<span class='badge'>" + msgs.length + "</span>" +
            "<span class='group-latest'>" + msgs[0].when.toLocaleTimeString() + " latest</span>";
        group.appendChild(head);
        if (open) {
            const body = document.createElement("div");
            body.className = "msgs";
            // msgs is newest-first; "oldest" puts oldest on top, "newest"
            // keeps newest on top.
            const newestOnTop = feedCtl.msgOrder === "newest";
            for (let n = 0; n < msgs.length; n++) {
                const m = msgs[newestOnTop ? n : msgs.length - 1 - n];
                const div = document.createElement("div");
                div.className = "msg";
                div.innerHTML =
                    "<div class='head'>" +
                    "<span class='copyable'>from " + m.from + "</span>" +
                    "<span>" + m.when.toLocaleTimeString() + "</span>" +
                    "</div><pre></pre>";
                div.querySelector("pre").textContent = m.body;
                body.appendChild(div);
            }
            group.appendChild(body);
        }
        feed.appendChild(group);
    }
    // The view stays pinned to the newest message unless the user has
    // scrolled up (feedPinned). While any group is open for inspection,
    // never yank the scroll position.
    if (feedPinned && !Object.values(feedOpen).some(Boolean)) feed.scrollTop = feed.scrollHeight;
}

async function streamTopic(topic) {
    let delay = 1000;
    for (;;) {
        try {
            const resp = await api("/pubsub/sub?arg=" + encodeTopic(topic));
            delay = 1000;
            const reader = resp.body.getReader();
            const decoder = new TextDecoder();
            let buf = "";
            for (;;) {
                const { done, value } = await reader.read();
                if (done) break;
                buf += decoder.decode(value, { stream: true });
                let idx;
                while ((idx = buf.indexOf("\n")) >= 0) {
                    const line = buf.slice(0, idx).trim();
                    buf = buf.slice(idx + 1);
                    if (line) pushMessage(topic, JSON.parse(line));
                }
            }
        } catch {
            /* stream closed or node gone — retry with backoff */
        }
        await new Promise((r) => setTimeout(r, delay));
        delay = Math.min(delay * 2, 15000);
    }
}

// ---------------------------------------------------------------------------
// Mempool view — fed by gnostr-pool/mempool/v1 messages published by the run
// script's bitcoind sidecar: {type:"mempool", height, size, bytes, usage,
// total_fee, min_fee, txs:[{txid,vsize,fee,time}], ts}.
// ---------------------------------------------------------------------------

const mp = {
    bubbles: new Map(),   // txid -> {vsize, fee, time, state, stateAt, x, y, s}
    txFull: {},           // txid -> the full feed object (detail pages)
    history: [],          // mempool tx-count samples for the sparkline
    lastTs: 0,
    animStarted: false,
    layoutDirty: true,    // recompute the block packing on the next frame
};

const MP_MAX_HISTORY = 90;
const MP_NEW_MS = 3000;      // a tx glows "new" for this long
const MP_MINED_MS = 1400;    // mined txs flash, then vanish from the block

function fmtBtc(n) {
    if (n == null || isNaN(n)) return "—";
    return Number(n).toFixed(8).replace(/\.?0+$/, "") + " BTC";
}

// ---------------------------------------------------------------------------
// Template feed — local view "Block Template" card: the block the miners are
// mining right now, from the orchestrator's getblocktemplate poll (every 2s).
// ---------------------------------------------------------------------------

let tplLastTs = 0;

function handleTemplate(t) {
    if (VIEW !== "local") return;
    if (isForeignChain(t)) return;
    if (t.ts && t.ts <= tplLastTs) return; // duplicate/stale feed message
    tplLastTs = t.ts || 0;
    if (!el("tpl-height")) return;
    el("tpl-height").textContent = t.height ?? "—";
    el("tpl-prev").textContent = t.prev_hash || "—";
    el("tpl-prev").title = t.prev_hash || "";
    el("tpl-txs").textContent = t.tx_count ?? "—";
    el("tpl-coinbase").textContent =
        t.coinbase_value != null ? fmtBtc(t.coinbase_value / 1e8) : "—";
    el("tpl-bits").textContent = t.bits || "—";
    el("tpl-target").textContent = t.target || "—";
    el("tpl-target").title = t.target || "";
    el("tpl-time").textContent =
        t.curtime ? new Date(t.curtime * 1000).toLocaleTimeString() : "—";
    el("tpl-age").textContent = t.ts
        ? Math.max(0, Math.round(Date.now() / 1000 - t.ts)) + "s ago"
        : "—";
}

// mempool.space-style transaction kinds, classified server-side by
// sidecars::classify_tx (the feed's "kind" field) and colored here.
const KIND_COLORS = {
    anchor: "#ffd740",
    coinjoin: "#c58af9",
    consolidation: "#00b0ff",
    payment: "#00e676",
    sweep: "#80cbc4",
    opreturn: "#ffab40",
    other: "#90a4ae",
};
const KIND_LABELS = {
    anchor: "anchor",
    coinjoin: "coinjoin",
    consolidation: "consolidation",
    payment: "payment",
    sweep: "sweep",
    opreturn: "OP_RETURN",
    other: "tx",
};
function kindColor(kind) { return KIND_COLORS[kind] || KIND_COLORS.other; }
function kindBadge(kind) {
    const k = KIND_LABELS[kind] ? kind : "other";
    return "<span class='tx-kind' style='color:" + kindColor(k) +
        ";border-color:" + kindColor(k) + "'>" + KIND_LABELS[k] + "</span>";
}

// Decode an OP_RETURN script hex for the detail view: the audit anchor
// (window + scores + split digests), a miner memo (tip hash + text),
// a per-block report (tip hash), or printable ASCII.
function decodeOpReturn(hex) {
    if (!hex || hex.length < 2 || !hex.startsWith("6a")) return null;
    const push = hex.slice(2);
    if (hex.startsWith("6a08") && push.length >= 160) {
        return {
            kind: "anchor",
            window: parseInt(push.slice(0, 16), 16),
            scores: push.slice(16, 80),
            split: push.slice(80, 144),
        };
    }
    if (push.length >= 128) {
        const tip = push.slice(0, 64);
        let memo = "";
        for (let i = 64; i + 1 < push.length; i += 2) {
            const c = parseInt(push.slice(i, i + 2), 16);
            memo += c >= 32 && c < 127 ? String.fromCharCode(c) : "";
        }
        return { kind: memo ? "memo" : "report", tip, memo };
    }
    let text = "";
    for (let i = 0; i + 1 < push.length; i += 2) {
        const c = parseInt(push.slice(i, i + 2), 16);
        text += c >= 32 && c < 127 ? String.fromCharCode(c) : ".";
    }
    return { kind: "data", text };
}

function handleMempool(m) {
    // The tx detail page consumes the same feed (full objects + live
    // status); the stats/bubbles/table DOM below is mempool-view only.
    if (VIEW !== "mempool" && VIEW !== "tx") return;
    if (isForeignChain(m)) return;
    if (m.ts && m.ts <= mp.lastTs) return; // duplicate/stale feed message
    mp.lastTs = m.ts || 0;
    state.lastMempool = m; // kept for the persisted snapshot

    if (VIEW === "mempool") {
        el("mp-txs").textContent = m.size ?? "—";
        el("mp-bytes").textContent = humanBytes(m.bytes);
        el("mp-fees").textContent = fmtBtc(m.total_fee);
        el("mp-minfee").textContent = fmtBtc(m.min_fee) + "/kvB";
        el("mp-height").textContent = m.height ?? "—";

        mp.history.push(m.size || 0);
        if (mp.history.length > MP_MAX_HISTORY) mp.history.shift();
        drawMpSparkline();
    }

    // Diff the tx set: new txids enter the block, vanished txids were mined.
    // Any membership change invalidates the packing layout.
    const now = Date.now();
    const seen = new Set();
    for (const t of m.txs || []) {
        seen.add(t.txid);
        mp.txFull[t.txid] = t; // the detail page renders the full object
        if (!mp.bubbles.has(t.txid)) {
            mp.bubbles.set(t.txid, {
                vsize: t.vsize || 0,
                fee: t.fee || 0,
                time: (t.time || 0) * 1000,
                kind: t.kind || "other",
                state: "new",
                stateAt: now,
            });
            mp.layoutDirty = true;
        }
    }
    if (VIEW === "tx") renderTxPage();
    for (const [txid, b] of mp.bubbles) {
        if (!seen.has(txid) && b.state !== "mined") {
            b.state = "mined";
            b.stateAt = now;
        }
    }
    el("mp-bubble-count").textContent = m.size ?? 0;
    renderTxTable(m.txs || []);
    if (!mp.animStarted) {
        mp.animStarted = true;
        requestAnimationFrame(drawMempool);
    }
}

function renderTxTable(txs) {
    const tb = el("mp-tx-table");
    tb.innerHTML = "";
    if (!txs.length) {
        tb.innerHTML = "<tr><td colspan='6' class='empty'>Mempool is empty</td></tr>";
        el("mp-feed-count").textContent = 0;
        return;
    }
    el("mp-feed-count").textContent = txs.length;
    const now = Date.now();
    for (const t of txs.slice(0, 25)) {
        const age = t.time ? Math.max(0, Math.round(now / 1000 - t.time)) : "—";
        const tr = document.createElement("tr");
        tr.className = "tx-row";
        tr.innerHTML =
            "<td>" + kindBadge(t.kind) + "</td>" +
            "<td><a class='mono tx-link' href='tx.html?txid=" + t.txid +
            "'>" + t.txid + "</a></td>" +
            "<td>" + (t.vin ?? "—") + " &rarr; " + (t.vout ?? "—") + "</td>" +
            "<td>" + (t.vsize ?? "—") + " vB</td>" +
            "<td>" + (t.fee === 0 ? "0 <em>(pool-mined)</em>" : fmtBtc(t.fee)) + "</td>" +
            "<td>" + age + (age === "—" ? "" : "s") + "</td>";
        tr.addEventListener("click", (ev) => {
            // A real anchor owns the txid cell: left-click navigates,
            // middle/Cmd-click opens a tab — the browser's native
            // affordances (designer ask: every tx links to its page).
            // The row itself stays click-to-open as a convenience.
            if (ev.target.closest("a")) return;
            window.location.href = "tx.html?txid=" + t.txid;
        });
        tb.appendChild(tr);
    }
}

// mempool.space-style transaction detail: an in/out flow, the
// outputs with values, and every OP_RETURN decoded — the anchor
// digests, the miner memos, the per-block tip report.
function showTxDetail(t) {
    const d = el("mp-tx-detail");
    if (!d) return;
    d.innerHTML = txDetailHtml(t) +
        "<div class='tx-detail-meta'><a href='tx.html?txid=" + t.txid +
        "'>open the full page &rarr;</a></div>";
    d.classList.add("open");
    el("mp-detail-close").addEventListener("click", () => d.classList.remove("open"));
}

// The detail markup, shared by the inline panel and the tx.html page.
function txDetailHtml(t) {
    const outs = (t.out || []).map((o) => {
        const who = o.addr || o.type || "output";
        return "<li><span class='mono'>" + who + "</span> " +
            fmtBtc(o.value) + " BTC</li>";
    }).join("");
    const more = (t.out || []).length < (t.vout || 0)
        ? "<li class='dim'>… " + ((t.vout || 0) - (t.out || []).length) +
          " more outputs</li>" : "";
    const ops = (t.ops || []).map((h) => {
        const dec = decodeOpReturn(h);
        if (!dec) return "";
        if (dec.kind === "anchor") {
            return "<div class='op'><span class='tx-kind' style='color:" +
                KIND_COLORS.anchor + ";border-color:" + KIND_COLORS.anchor +
                "'>anchor</span> window " + dec.window +
                "<br>scores " + dec.scores + "<br>split " + dec.split + "</div>";
        }
        if (dec.kind === "memo" || dec.kind === "report") {
            return "<div class='op'><span class='tx-kind' style='color:" +
                KIND_COLORS.opreturn + ";border-color:" + KIND_COLORS.opreturn +
                "'>OP_RETURN</span> tip " + dec.tip +
                (dec.memo ? "<br><em>\u201C" + dec.memo + "\u201D</em>" : "") +
                "</div>";
        }
        return "<div class='op'><span class='tx-kind'>OP_RETURN</span> " +
            (dec.text || "") + "</div>";
    }).join("");
    return "<div class='tx-detail-head'>" +
        kindBadge(t.kind) +
        "<span class='mono copyable' title='click to copy'>" + t.txid + "</span>" +
        "</div>" +
        "<div class='tx-detail-meta'>" +
        (t.vsize ?? "—") + " vB &middot; fee " +
        (t.fee === 0 ? "0 BTC (pool-mined — zero-fee privilege)" : fmtBtc(t.fee)) +
        " &middot; " + (t.vin ?? "—") + " inputs &rarr; " + (t.vout ?? "—") +
        " outputs" +
        (t.memos != null
            ? " &middot; " + t.memos + " sealed memo" +
              (t.memos === 1 ? "" : "s") +
              " <span class='dim'>(jobs::memo — count only; content" +
              " sealed to the parties)</span>"
            : "") +
        "</div>" +
        (ops ? "<div class='tx-detail-ops'>" + ops + "</div>" : "") +
        "<ul class='tx-detail-outs mono'>" + outs + more + "</ul>";
}

// The dedicated transaction page (tx.html?txid=...). The chain lookup
// proxy (dashboard::TX_LOOKUP_PORT, 8197 — getrawtransaction via the
// dashboard process; the browser cannot reach the chain RPC itself)
// is authoritative: it resolves mined and foreign txids the feed
// never saw. The feed cache still contributes the pool metadata
// (kind, memos, decoded OP_RETURNs) when the tx is in the snapshot.
function renderTxPage() {
    const d = el("tx-page");
    if (!d) return;
    const txid = new URLSearchParams(window.location.search).get("txid") || "";
    const cached = mp.txFull[txid];
    fetch("http://127.0.0.1:8197/tx/" + txid)
        .then((r) => (r.ok ? r.json() : null))
        .catch(() => null)
        .then((chainTx) => {
            if (!chainTx && !cached) {
                d.innerHTML =
                    "<div class='tx-detail-head'><span class='mono'>" +
                    (txid || "(no txid)") + "</span></div>" +
                    "<div class='tx-detail-meta'>unknown to the chain " +
                    "node and not in the current mempool snapshot. " +
                    "<a href='mempool.html'>back to the mempool</a></div>";
                return;
            }
            let html = cached
                ? txDetailHtml(cached)
                : "<div class='tx-detail-head'><span class='mono " +
                  "copyable' title='click to copy'>" + txid + "</span>" +
                  "</div>";
            if (chainTx) {
                html += chainTxSections(chainTx, !cached);
            } else {
                html += "<div class='tx-detail-meta'>chain lookup " +
                    "unavailable — feed snapshot only</div>";
            }
            html += "<div class='tx-detail-meta'>" +
                "<a href='mempool.html'>back to the mempool</a></div>";
            d.innerHTML = html;
        });
}

// The chain-side sections of the tx page: confirmation status and the
// input list — every input links to ITS transaction's page, so the
// graph is walkable backwards. Outputs render only when the feed view
// (which already lists them) is absent.
function chainTxSections(v, withOutputs) {
    const status = (v.confirmations || 0) > 0
        ? "confirmed in block <span class='mono copyable' title='click " +
          "to copy'>" + v.blockhash + "</span> &middot; " +
          v.confirmations + " confirmation" +
          (v.confirmations === 1 ? "" : "s")
        : "in the node mempool (unconfirmed)";
    const ins = (v.vin || []).map((i) => {
        if (i.coinbase) {
            return "<li><span class='dim'>coinbase (newly minted)</span></li>";
        }
        return "<li><a class='tx-link' href='tx.html?txid=" + i.txid +
            "'>" + i.txid + "</a> :" + i.vout + "</li>";
    }).join("");
    let html =
        "<div class='tx-detail-meta'>" + status + "</div>" +
        "<h3>inputs</h3><ul class='tx-detail-outs mono'>" + ins + "</ul>";
    if (withOutputs) {
        const outs = (v.vout || []).map((o) => {
            const spk = o.scriptPubKey || {};
            const addrs =
                spk.addresses || (spk.address ? [spk.address] : []);
            const who = addrs[0] || spk.type || "output";
            return "<li><span class='mono'>" + who + "</span> " +
                fmtBtc(o.value) + " BTC</li>";
        }).join("");
        html += "<h3>outputs</h3><ul class='tx-detail-outs mono'>" +
            outs + "</ul>";
    }
    return html;
}

function drawMpSparkline() {
    const cv = el("mp-spark");
    const ctx = cv.getContext("2d");
    const W = cv.width, H = cv.height;
    ctx.clearRect(0, 0, W, H);
    const hist = mp.history;
    if (hist.length < 2) return;
    const max = Math.max(1, ...hist);
    ctx.strokeStyle = THEME.slew;
    ctx.lineWidth = 1.5;
    ctx.beginPath();
    hist.forEach((v, i) => {
        const x = (i / (MP_MAX_HISTORY - 1)) * W;
        const y = H - 4 - (v / max) * (H - 8);
        i === 0 ? ctx.moveTo(x, y) : ctx.lineTo(x, y);
    });
    ctx.stroke();
}

// mempool.space-style block display: each tx is a square whose area is
// proportional to its vsize, packed largest-first into shelf rows that fill
// the canvas. The scale is binary-searched so the packing always fits the
// current canvas height — the squares can never escape the view.
function layoutMempool(W, H) {
    const items = [...mp.bubbles.values()];
    if (!items.length) return;
    items.sort((a, b) => (b.vsize || 1) - (a.vsize || 1));
    const gap = 2;
    const totalV = items.reduce((s, b) => s + (b.vsize || 1), 0);
    let lo = 0, hi = Math.sqrt((W * H) / totalV) * 1.5, placed = null;
    for (let iter = 0; iter < 24; iter++) {
        const k = (lo + hi) / 2;
        let x = 0, y = 0, rowH = 0, fits = true;
        const trial = [];
        for (const b of items) {
            const s = Math.max(3, Math.sqrt(b.vsize || 1) * k);
            if (x > 0 && x + s > W) { x = 0; y += rowH + gap; rowH = 0; }
            if (y + s > H) { fits = false; break; }
            trial.push([b, x, y, s]);
            x += s + gap;
            rowH = Math.max(rowH, s);
        }
        if (fits) { placed = trial; lo = k; } else { hi = k; }
    }
    for (const b of items) b.s = null; // unplaced until proven otherwise
    for (const [b, x, y, s] of placed || []) { b.x = x; b.y = y; b.s = s; }
}

// Hit-test a mouse event against the packed tx squares (drawing happens
// in CSS pixels, so the client-rect offset maps 1:1). Returns the txid
// under the cursor or null.
function mpHit(ev) {
    const cv = el("mempool-canvas");
    if (!cv) return null;
    const r = cv.getBoundingClientRect();
    const x = ev.clientX - r.left, y = ev.clientY - r.top;
    for (const [txid, b] of mp.bubbles) {
        if (b.s != null && x >= b.x && x < b.x + b.s &&
            y >= b.y && y < b.y + b.s) {
            return txid;
        }
    }
    return null;
}

function drawMempool() {
    const cv = el("mempool-canvas");
    if (!cv) return; // navigated away
    updateMpMini(); // collapse state tracks the scroll position every frame
    // The CSS height flexes with the viewport (clamped); keep the buffer
    // matched to the CSS box at the device pixel ratio every frame and
    // draw in CSS-pixel coordinates via the transform.
    const dpr = window.devicePixelRatio || 1;
    const W = cv.clientWidth || cv.width;
    const H = cv.clientHeight || cv.height;
    const bw = Math.round(W * dpr), bh = Math.round(H * dpr);
    if (cv.width !== bw || cv.height !== bh) {
        cv.width = bw;
        cv.height = bh;
        mp.layoutDirty = true; // repack for the new box
    }
    const ctx = cv.getContext("2d");
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.clearRect(0, 0, W, H);
    const now = Date.now();

    // Mined txs flash, then leave the block (which triggers a repack).
    for (const [txid, b] of mp.bubbles) {
        if (b.state === "mined" && now - b.stateAt > MP_MINED_MS) {
            mp.bubbles.delete(txid);
            mp.layoutDirty = true;
        }
    }
    if (mp.layoutDirty) {
        mp.layoutDirty = false;
        layoutMempool(W, H);
    }

    for (const [txid, b] of mp.bubbles) {
        if (b.s == null) continue; // not placed (no room)
        // Fill by transaction kind (mempool.space style); the arrival
        // state rides on top — green pulse when new, amber fade as it
        // mines away.
        let color = kindColor(b.kind);
        let alpha = 0.85;
        if (b.state === "new" && now - b.stateAt < MP_NEW_MS) {
            alpha = 0.6 + 0.4 * Math.abs(Math.sin(now / 180)); // pulse
        } else if (b.state === "mined") {
            alpha = Math.max(0, 0.9 * (1 - (now - b.stateAt) / MP_MINED_MS));
        }

        ctx.globalAlpha = alpha;
        ctx.fillStyle = color;
        ctx.fillRect(b.x, b.y, b.s, b.s);
        if (b.s >= 24) {
            ctx.globalAlpha = 1;
            ctx.fillStyle = "#04140a";
            ctx.font = "8px ui-monospace, Menlo, monospace";
            ctx.textAlign = "center";
            ctx.fillText(txid.slice(0, 4), b.x + b.s / 2, b.y + b.s / 2 + 3);
        }
        ctx.globalAlpha = 1;
    }
    requestAnimationFrame(drawMempool);
}

// Mempool mini mode: scroll-driven collapsing bubble view. While the slot
// scrolls under the pinned Live Mempool header, the canvas leaves the flow
// (the slot keeps its space, so nothing jumps) and pins its top edge to the
// header's bottom — it never slides under the header. Its height is the
// slot's still-visible height, shrinking 1:1 with the scroll down to the
// 160px floor (the same minimum the CSS enforces). At the floor the mini
// strip STAYS pinned — the bubble view stays visible for the rest of the
// scroll — the legend disappears, and the Mempool Size History sparkline
// minimizes with it (body.mp-min). Scrolling back up reverses it all 1:1.
// Bubbles stay contained: the physics bounces them off the canvas walls
// and the canvas clips its own drawing.
// updateMpMini is driven every frame by drawMempool (the scroll listener is
// just a fast path) so the collapse stays correct even for scrolls that
// don't fire events.
const MP_MINI_H = 160;
let updateMpMini = () => {};
(function () {
    const cv = el("mempool-canvas");
    if (!cv) return; // not the mempool page
    const slot = cv.parentElement;
    const card = slot.closest(".mempool-live");
    const h2 = card.querySelector("h2");
    const legend = card.querySelector(".legend");
    const main = document.querySelector("main");
    const header = document.querySelector("header");
    const update = () => {
        // Pin line: the bottom edge of the pinned Live Mempool header, but
        // never above the page header — the h2's own sticky range ends when
        // its card scrolls past, and the mini strip must not follow it up
        // over the navigation.
        const pinTop = Math.max(h2.getBoundingClientRect().bottom,
                                header.getBoundingClientRect().bottom);
        const sr = slot.getBoundingClientRect();
        const mini = sr.top < pinTop - 1;
        card.classList.toggle("mp-mini", mini);
        if (!mini) {
            cv.style.top = "";
            cv.style.left = "";
            cv.style.width = "";
            cv.style.height = "";
            legend.classList.remove("hide");
            document.body.classList.remove("mp-min");
            return;
        }
        const atMin = sr.bottom - pinTop <= MP_MINI_H;
        cv.style.top = pinTop + "px";
        cv.style.left = sr.left + "px";
        cv.style.width = sr.width + "px";
        cv.style.height = (atMin ? MP_MINI_H : sr.bottom - pinTop) + "px";
        // At the minimum height the legend disappears and the history
        // sparkline minimizes with the bubble view.
        legend.classList.toggle("hide", atMin);
        document.body.classList.toggle("mp-min", atMin);
    };
    updateMpMini = update;
    main.addEventListener("scroll", update, { passive: true });
    window.addEventListener("resize", update);
    update();
})();

// Click any .copyable element to copy its full text (peer IDs etc.).
document.addEventListener("click", (ev) => {
    const t = ev.target.closest(".copyable");
    if (t) navigator.clipboard.writeText(t.textContent.trim());
});

// ---------------------------------------------------------------------------
// Boot — each page declares its view via
// <body data-view="local|network|mempool|messages">.
// ---------------------------------------------------------------------------

const VIEW = document.body.dataset.view || "local";

// Message feed follow-state: pinned to the newest message (bottom) until the
// user scrolls up; re-pins when they scroll back to the bottom.
let feedPinned = true;
const feedEl = el("msg-feed");
if (feedEl) {
    feedEl.addEventListener("scroll", () => {
        feedPinned = feedEl.scrollTop + feedEl.clientHeight >= feedEl.scrollHeight - 40;
    });
}

function poll(fn, ms) {
    const tick = async () => {
        try { await fn(); setStatus("online", "node online"); }
        catch { setStatus("offline", "node unreachable"); }
    };
    tick();
    setInterval(tick, ms);
}

// Hydrate from the last saved snapshot so panels are not empty while the
// first polls/heartbeats arrive, then keep the snapshot fresh.
loadState();
// Paint the restored mesh immediately: the first live walk finishes
// seconds later and, until its polls feed it, would draw an empty graph
// over the snapshot (refreshTopology merges, so this renders at once).
if (VIEW === "network" && Object.keys(state.nodes).length) drawMesh();
setInterval(saveState, 2000);
window.addEventListener("beforeunload", saveState);

if (VIEW === "local") {
    poll(refreshIdentity, 10000);
    poll(refreshRepo, 5000);
    poll(refreshBandwidth, 2000);
    poll(refreshPins, 5000);
    poll(refreshTopics, 5000);
} else if (VIEW === "mempool") {
    // fetchSelf just drives the connection status light here.
    poll(fetchSelf, 15000);
    // The bubble canvas is a link surface too (designer ask): click a
    // tx square to open its detail page; the cursor says so on hover.
    const mpCv = el("mempool-canvas");
    if (mpCv) {
        mpCv.addEventListener("click", (ev) => {
            const txid = mpHit(ev);
            if (txid) window.location.href = "tx.html?txid=" + txid;
        });
        mpCv.addEventListener("mousemove", (ev) => {
            mpCv.style.cursor = mpHit(ev) ? "pointer" : "default";
        });
    }
} else if (VIEW === "topics") {
    // fetchSelf just drives the connection status light here.
    poll(fetchSelf, 15000);
    poll(refreshTopicMesh, 4000);
} else if (VIEW === "messages") {
    // fetchSelf drives the connection status light.
    poll(fetchSelf, 15000);
} else if (VIEW === "peers") {
    // The foldable peer cards; heartbeats (control topic) supply the node
    // names behind the role icons.
    poll(fetchSelf, 15000);
    poll(refreshPeers, 3000);
} else {
    poll(fetchSelf, 30000);
    poll(refreshPeers, 3000);
    poll(refreshTopicMesh, 4000);
    poll(refreshTopology, 5000);
}

// Open the pubsub/sub streams for this view. The streams must join the
// CHAIN-SCOPED topics (the mesh speaks gnostr-pool/<kind>/v1/<chain>), so
// the chain is learned first — from our own agent string, which the
// orchestrator stamped when it spawned this node; a pubsub/sub on the
// legacy unscoped name would join the node to a topic the mesh never
// uses. fetchSelf resolves before any stream opens.
function startStreams() {
    // null = every pool topic; undefined = this view polls only.
    const byKind = {
        local: ["control", "templates"],
        mempool: ["mempool"],
        tx: ["mempool", "control"],
        messages: null,
        peers: ["control"],
        network: null,
    };
    const kinds = byKind[VIEW];
    if (kinds === undefined) return;
    const all = poolTopics();
    (kinds === null ? all : all.filter((t) => kinds.includes(topicKind(t))))
        .forEach(streamTopic);
}
// Learn the chain from the node's own subscriptions (the API can lag the
// node start; retry briefly), then open the streams — they must join the
// chain-scoped topics, not the legacy unscoped names.
(async () => {
    loadBuildInfo();
    for (let i = 0; i < 10 && !wireChain; i++) {
        wireChain = await detectChain();
        if (!wireChain) {
            await new Promise((r) => setTimeout(r, 1000));
        }
    }
    await fetchSelf().catch(() => {});
    if (VIEW === "tx") renderTxPage(); // empty state until the feed lands
    startStreams();
})();
