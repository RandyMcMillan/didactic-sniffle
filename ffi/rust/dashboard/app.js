/* gnostr-pool dashboard — zero-dependency vanilla JS.
 * Talks to the same-origin Kubo CoreAPI (/api/v0) served by the FFI node.
 * All Kubo RPC calls are POST; pubsub/sub is a long-lived NDJSON stream.
 */

"use strict";

const POOL_TOPICS = [
    "gnostr-pool/shares/v1",
    "gnostr-pool/templates/v1",
    "gnostr-pool/blocks/v1",
    "gnostr-pool/control/v1",
];

const TOPIC_COLORS = {
    "gnostr-pool/shares/v1": "#00e676",
    "gnostr-pool/templates/v1": "#00b0ff",
    "gnostr-pool/blocks/v1": "#ffab40",
    "gnostr-pool/control/v1": "#e040fb",
};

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
    peers: [],           // swarm peers
    topicPeers: {},      // topic -> [peer id]
    nodes: {},           // peerId -> {api?, self?, leaf?} (network view)
    edges: {},           // "a|b" -> {a, b, topics: {}} (network view)
    names: {},           // peerId -> node name learned from heartbeats
    miners: {},          // peerId -> {name, shares, nonce, ts, lastSeen} from heartbeats
    protocols: {},       // pool protocol namespace -> heartbeat count
    chains: {},          // bitcoin network (from heartbeats) -> heartbeat count
    messages: [],        // newest-first feed, capped
    bwHistory: [],       // {t, in, out} deltas
};

const MAX_FEED = 60;
const MAX_BW_SAMPLES = 90;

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
    return t.replace(/^gnostr-pool\//, "").replace(/\/v1$/, "");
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

function renderMiners() {
    const tb = el("miner-table-body");
    if (!tb) return; // network view has no miners panel
    const rows = Object.entries(state.miners)
        .map(([peer, m]) => ({ peer, ...m }))
        .sort((a, b) => a.name.localeCompare(b.name, undefined, { numeric: true }));
    el("miner-count").textContent = rows.length;
    tb.innerHTML = "";
    if (!rows.length) {
        tb.innerHTML = "<tr><td colspan='5' class='empty'>Waiting for miner heartbeats&hellip;</td></tr>";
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
        const tr = document.createElement("tr");
        tr.innerHTML =
            "<td>" + m.name + "</td>" +
            "<td class='mono copyable' title='click to copy'>" + m.peer + "</td>" +
            "<td class='mono'>" + window_ + "</td>" +
            "<td class='mono'>" + m.shares + "</td>" +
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
    const seen = Object.keys(state.chains);
    if (seen.length === 1) return seen[0];
    if (seen.length > 1) return "mixed: " + seen.join(", ");
    return null;
}

function renderProtocol() {
    const a = el("local-agent");
    if (!a || !state.self) return;
    const chain = poolChain();
    a.textContent = (state.self.AgentVersion || "—") +
        "  (protocol " + poolProtocol() + (chain ? " · bitcoin " + chain : "") + ")";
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
    plot("in", "#00b0ff");
    plot("out", "#00e676");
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
            li.textContent = t;
            li.style.color = TOPIC_COLORS[t] || "";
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

async function refreshPeers() {
    const res = await apiJson("/swarm/peers");
    state.peers = res.Peers || [];
    el("peer-count").textContent = state.peers.length;
    const tb = el("peer-table");
    tb.innerHTML = "";
    state.peers.forEach((p) => {
        const tr = document.createElement("tr");
        tr.innerHTML =
            "<td class='copyable' title='" + p.Peer + "'>" + p.Peer + "</td>" +
            "<td>" + (p.Addr || "—") + "</td>" +
            "<td>" + (p.Latency || "—") + "</td>";
        tb.appendChild(tr);
    });
}

async function refreshTopicMesh() {
    const box = el("topic-mesh");
    box.innerHTML = "";
    for (const topic of POOL_TOPICS) {
        let peers = [];
        try {
            const res = await apiJson("/pubsub/peers?arg=" + encodeTopic(topic));
            peers = res.Strings || [];
        } catch { /* pubsub disabled or topic unknown */ }
        state.topicPeers[topic] = peers;

        const row = document.createElement("div");
        row.className = "topic-row";
        const color = TOPIC_COLORS[topic] || "#7d8794";
        row.innerHTML =
            "<div class='topic-name' style='color:" + color + "'>" + topic + "</div>" +
            "<div class='topic-peers'>" +
            (peers.length
                ? peers.map((p) => "<span class='p copyable'>" + p + "</span>").join("")
                : "<span class='p'>no peers</span>") +
            "</div>";
        box.appendChild(row);
    }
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
// 5200+n). Starting from our own swarm peers, we query each node's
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
    const t = setTimeout(() => ctrl.abort(), 3000);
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
        const api = apiPortForName(state.names[id]) || apiPortForSwarmAddr(addr);
        if (api && !queuedApi.has(api)) {
            queuedApi.add(api);
            queue.push({ id, api });
        } else if (!api) {
            nodes[id] = { leaf: true };
        }
    };
    state.peers.forEach((p) => {
        if (selfId) edge(selfId, p.Peer);
        enqueue(p.Peer, p.Addr);
    });
    // Our own topic-mesh memberships (dashboard node's view).
    for (const [topic, members] of Object.entries(state.topicPeers)) {
        members.forEach((m) => {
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
                nodes[pid] = { api: n.api };
                const sw = await peerApi(n.api, "/swarm/peers");
                for (const sp of sw.Peers || []) {
                    edge(pid, sp.Peer);
                    enqueue(sp.Peer, sp.Addr);
                }
                for (const topic of POOL_TOPICS) {
                    try {
                        const tp = await peerApi(n.api, "/pubsub/peers?arg=" + encodeTopic(topic));
                        for (const member of tp.Strings || []) {
                            edge(pid, member).topics[topic] = true;
                        }
                    } catch { /* pubsub off on that node */ }
                }
            } catch { /* node unreachable or CORS off; it stays a leaf */ }
        }));
    }

    state.nodes = nodes;
    state.edges = edges;
    drawMesh();
}

function drawMesh() {
    const cv = el("mesh-graph");
    const ctx = cv.getContext("2d");
    const W = cv.width, H = cv.height;
    ctx.clearRect(0, 0, W, H);

    const ids = Object.keys(state.nodes);
    const cx = W / 2, cy = H / 2;
    const R = Math.min(W, H) / 2 - 46;

    // Circle layout; self sits in the circle like any other node.
    const pos = {};
    ids.forEach((id, i) => {
        const angle = (i / Math.max(1, ids.length)) * 2 * Math.PI - Math.PI / 2;
        pos[id] = { x: cx + R * Math.cos(angle), y: cy + R * Math.sin(angle) };
    });

    state.meshSpots = []; // clickable node positions for copy-to-clipboard

    // Edges: gray thin line for a bare swarm connection, one colored curve
    // per shared pubsub topic.
    Object.values(state.edges).forEach((e) => {
        const pa = pos[e.a], pb = pos[e.b];
        if (!pa || !pb) return;
        const topics = Object.keys(e.topics);
        if (!topics.length) {
            ctx.strokeStyle = "#2a3038";
            ctx.lineWidth = 1;
            ctx.beginPath();
            ctx.moveTo(pa.x, pa.y);
            ctx.lineTo(pb.x, pb.y);
            ctx.stroke();
            return;
        }
        let offset = -((topics.length - 1) / 2);
        topics.forEach((t) => {
            ctx.strokeStyle = TOPIC_COLORS[t] || "#2a3038";
            ctx.lineWidth = 1.6;
            ctx.beginPath();
            ctx.moveTo(pa.x, pa.y);
            const mx = (pa.x + pb.x) / 2 + offset * 6;
            const my = (pa.y + pb.y) / 2 + offset * 6;
            ctx.quadraticCurveTo(mx, my, pb.x, pb.y);
            ctx.stroke();
            offset += 1;
        });
    });

    // Nodes on top of edges.
    ids.forEach((id) => {
        const p = pos[id];
        const isSelf = state.self && id === state.self.ID;
        const inMesh = Object.values(state.edges).some(
            (e) => (e.a === id || e.b === id) && Object.keys(e.topics).length
        );
        ctx.fillStyle = isSelf ? "#00331a" : "#161b22";
        ctx.strokeStyle = isSelf ? "#00e676" : inMesh ? "#58a6ff" : "#2a3038";
        ctx.lineWidth = isSelf ? 3 : 2;
        ctx.beginPath();
        ctx.arc(p.x, p.y, isSelf ? 13 : 10, 0, 2 * Math.PI);
        ctx.fill();
        ctx.stroke();

        const label = state.names[id] || (isSelf ? "THIS NODE" : shortPeer(id));
        ctx.fillStyle = isSelf ? "#00e676" : "#c9d4e3";
        ctx.font = (isSelf ? "bold " : "") + "11px ui-monospace, Menlo, monospace";
        ctx.textAlign = "center";
        ctx.fillText(label, p.x, p.y - 16);
        state.meshSpots.push({ id, x: p.x, y: p.y });
    });

    // Legend.
    const legend = el("mesh-legend");
    legend.innerHTML = Object.entries(TOPIC_COLORS)
        .map(([t, c]) => "<span><span class='swatch' style='background:" + c + "'></span>" + shortTopic(t) + "</span>")
        .join("") +
        "<span><span class='swatch' style='background:#2a3038'></span>swarm link</span>";
}

// Click a peer node in the mesh graph to copy its full peer ID.
(function () {
    const cv = el("mesh-graph");
    if (!cv) return;
    const toast = document.createElement("div");
    toast.className = "copy-toast";
    cv.parentElement.style.position = "relative";
    cv.parentElement.appendChild(toast);
    cv.addEventListener("click", (ev) => {
        const r = cv.getBoundingClientRect();
        const x = ((ev.clientX - r.left) / r.width) * cv.width;
        const y = ((ev.clientY - r.top) / r.height) * cv.height;
        const hit = (state.meshSpots || []).find(
            (s) => Math.hypot(s.x - x, s.y - y) <= 16
        );
        if (!hit) return;
        navigator.clipboard.writeText(hit.id).then(() => {
            toast.textContent = "copied " + hit.id;
            toast.classList.add("show");
            setTimeout(() => toast.classList.remove("show"), 1800);
        });
    });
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
        if (obj.proto) {
            const isNew = !(obj.proto in state.protocols);
            state.protocols[obj.proto] = (state.protocols[obj.proto] || 0) + 1;
            if (isNew) renderProtocol();
        }
        if (obj.chain) {
            const isNew = !(obj.chain in state.chains);
            state.chains[obj.chain] = (state.chains[obj.chain] || 0) + 1;
            if (isNew) renderProtocol();
        }
        if (obj.nonce) {
            state.miners[obj.peer] = {
                name: obj.pool,
                shares: obj.shares || 0,
                nonce: obj.nonce || null,
                lastSeen: new Date(),
            };
            renderMiners();
        }
    }

    const from = decodeTopic(msg.from || "?");
    state.messages.unshift({ topic, from, when: new Date(), body: pretty });
    if (state.messages.length > MAX_FEED) state.messages.pop();

    const mc = el("msg-count");
    const feed = el("msg-feed");
    if (!mc || !feed) return; // local view streams heartbeats but has no feed
    mc.textContent = state.messages.length;
    feed.innerHTML = "";
    if (!state.messages.length) {
        feed.innerHTML = "<div class='empty'>Waiting for pool messages…</div>";
        return;
    }
    for (const m of state.messages) {
        const div = document.createElement("div");
        div.className = "msg";
        const color = TOPIC_COLORS[m.topic] || "#7d8794";
        div.innerHTML =
            "<div class='head'>" +
            "<span class='topic-tag' style='color:" + color + "'>" + shortTopic(m.topic) + "</span>" +
            "<span class='copyable'>from " + m.from + "</span>" +
            "<span>" + m.when.toLocaleTimeString() + "</span>" +
            "</div><pre></pre>";
        div.querySelector("pre").textContent = m.body;
        feed.appendChild(div);
    }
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

// Click any .copyable element to copy its full text (peer IDs etc.).
document.addEventListener("click", (ev) => {
    const t = ev.target.closest(".copyable");
    if (t) navigator.clipboard.writeText(t.textContent.trim());
});

// ---------------------------------------------------------------------------
// Boot — each page declares its view via <body data-view="local|network">.
// ---------------------------------------------------------------------------

const VIEW = document.body.dataset.view || "local";

function poll(fn, ms) {
    const tick = async () => {
        try { await fn(); setStatus("online", "node online"); }
        catch { setStatus("offline", "node unreachable"); }
    };
    tick();
    setInterval(tick, ms);
}

if (VIEW === "local") {
    poll(refreshIdentity, 10000);
    poll(refreshRepo, 5000);
    poll(refreshBandwidth, 2000);
    poll(refreshPins, 5000);
    poll(refreshTopics, 5000);
    // Heartbeats on the control topic feed the miners panel.
    streamTopic("gnostr-pool/control/v1");
} else {
    poll(fetchSelf, 30000);
    poll(refreshPeers, 3000);
    poll(refreshTopicMesh, 4000);
    poll(refreshTopology, 5000);
    POOL_TOPICS.forEach(streamTopic);
}
