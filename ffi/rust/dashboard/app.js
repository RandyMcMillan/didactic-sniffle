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

const state = {
    self: null,          // /api/v0/id response
    peers: [],           // swarm peers
    topicPeers: {},      // topic -> [peer id]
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
// Local miner view
// ---------------------------------------------------------------------------

async function refreshIdentity() {
    const id = await apiJson("/id");
    state.self = id;
    el("local-peer-id").textContent = id.ID || "—";
    el("local-agent").textContent = (id.AgentVersion || "—") + "  (protocol " + (id.ProtocolVersion || "?") + ")";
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

function drawMesh() {
    const cv = el("mesh-graph");
    const ctx = cv.getContext("2d");
    const W = cv.width, H = cv.height;
    ctx.clearRect(0, 0, W, H);

    const cx = W / 2, cy = H / 2;
    const R = Math.min(W, H) / 2 - 46;

    // Union of pool peers (from topic meshes and the swarm).
    const poolPeers = new Set();
    const poolPeersAdd = (p) => {
        // state.self may be unknown on this page; only filter when known.
        if (p && (!state.self || p !== state.self.ID)) poolPeers.add(p);
    };
    Object.values(state.topicPeers).forEach((ps) => ps.forEach(poolPeersAdd));
    state.peers.forEach((p) => poolPeersAdd(p.Peer));
    const peers = [...poolPeers];
    state.meshSpots = []; // clickable node positions for copy-to-clipboard

    // Edges: self <-> peer, one per shared topic.
    peers.forEach((p, i) => {
        const angle = (i / Math.max(1, peers.length)) * 2 * Math.PI - Math.PI / 2;
        const x = cx + R * Math.cos(angle);
        const y = cy + R * Math.sin(angle);

        let drew = false;
        let offset = -3;
        for (const [topic, members] of Object.entries(state.topicPeers)) {
            if (!members.includes(p)) continue;
            ctx.strokeStyle = TOPIC_COLORS[topic] || "#2a3038";
            ctx.lineWidth = 2;
            ctx.beginPath();
            ctx.moveTo(cx, cy);
            // slight curve so parallel edges don't overlap
            const mx = (cx + x) / 2 + offset * 6, my = (cy + y) / 2 + offset * 6;
            ctx.quadraticCurveTo(mx, my, x, y);
            ctx.stroke();
            offset++;
            drew = true;
        }
        if (!drew) {
            ctx.strokeStyle = "#2a3038";
            ctx.lineWidth = 1;
            ctx.beginPath();
            ctx.moveTo(cx, cy);
            ctx.lineTo(x, y);
            ctx.stroke();
        }

        ctx.fillStyle = "#161b22";
        ctx.strokeStyle = drew ? "#00e676" : "#2a3038";
        ctx.lineWidth = 2;
        ctx.beginPath();
        ctx.arc(x, y, 10, 0, 2 * Math.PI);
        ctx.fill();
        ctx.stroke();

        ctx.fillStyle = "#c9d4e3";
        ctx.font = "11px ui-monospace, Menlo, monospace";
        ctx.textAlign = "center";
        ctx.fillText(shortPeer(p), x, y - 16);
        state.meshSpots.push({ id: p, x, y });
    });

    // Self node.
    ctx.fillStyle = "#00331a";
    ctx.strokeStyle = "#00e676";
    ctx.lineWidth = 3;
    ctx.beginPath();
    ctx.arc(cx, cy, 16, 0, 2 * Math.PI);
    ctx.fill();
    ctx.stroke();
    ctx.fillStyle = "#00e676";
    ctx.font = "bold 11px ui-monospace, Menlo, monospace";
    ctx.textAlign = "center";
    ctx.fillText("THIS NODE", cx, cy + 32);

    // Legend.
    const legend = el("mesh-legend");
    legend.innerHTML = Object.entries(TOPIC_COLORS)
        .map(([t, c]) => "<span><span class='swatch' style='background:" + c + "'></span>" + shortTopic(t) + "</span>")
        .join("");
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
    try { pretty = JSON.stringify(JSON.parse(text), null, 2); } catch { /* raw bytes */ }

    const from = decodeTopic(msg.from || "?");
    state.messages.unshift({ topic, from, when: new Date(), body: pretty });
    if (state.messages.length > MAX_FEED) state.messages.pop();

    el("msg-count").textContent = state.messages.length;
    const feed = el("msg-feed");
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
} else {
    poll(fetchSelf, 30000);
    poll(refreshPeers, 3000);
    poll(refreshTopicMesh, 4000);
    POOL_TOPICS.forEach(streamTopic);
}
