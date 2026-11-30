# The gnostr-pool CoinJoin API

The pool's public/private surface for decentralized CoinJoins: a
small REST server next to the orchestrator, plus the chain-scoped
pubsub topics as the live streaming channel. Same contract
discipline as [rbitcoin.space](https://rbitcoin.space)'s API
(allow-listed routes, honest 404/405/400, JSON everywhere) — see
`docs/API.md` and `docs/WS.md` there for the inspiration.

## Base

```
http://127.0.0.1:8200
```

One API per orchestrator (it reads the orchestrator's own mempool
feed cache and submits through the pool's own node). Loopback only.

## Streaming: the pubsub topics (the WebSocket-class channel)

Streaming is deliberately NOT a bespoke WebSocket: every kubo API
port already speaks the live channel. Subscribe a client (or a
browser via `/api/v0/pubsub/sub`) to the chain-scoped topics:

| Topic | Carries |
|---|---|
| `gnostr-pool/mempool/v1/<chain>` | the classified mempool feed, every 2s (the shape below) |
| `gnostr-pool/control/v1/<chain>` | pool/miner heartbeats, legs, audit anchors |
| `gnostr-pool/blocks/v1/<chain>` | found blocks |
| `gnostr-pool/hashrate/v1/<chain>` | BFT-timed hashrate attestations |

Example:

```
curl -s -X POST "http://127.0.0.1:8199/api/v0/pubsub/sub?arg=gnostr-pool/mempool/v1/signet"
```

`<chain>` is `regtest`, `testnet5`, or `signet` — topics are
chain-scoped, so data from other networks never crosses the wire.

## Public routes

### `GET /v1/mempool`

The newest feed snapshot — the same payload the dashboard renders:

```
{
  "type": "mempool",
  "chain": "signet",
  "height": 421,
  "size": 23,
  "bytes": 12034,
  "usage": 2345678,
  "total_fee": 0.0,
  "min_fee": 0.0,
  "txs": [
    {
      "txid": "54db516340110bd5493cae85787827566b45cdb37f55f6efd0b98267e9952182",
      "vsize": 402,
      "fee": 0.0,
      "time": 1794960516,
      "kind": "coinjoin",
      "vin": 3,
      "vout": 5,
      "ops": ["6a4c4a…"],
      "out": [{"value": 0.001, "type": "witness_v0_keyhash", "addr": "tb1q…"}]
    }
  ],
  "ts": 1794960600
}
```

`kind` is classified server-side by `sidecars::classify_tx`:
`anchor` (the 76-byte audit OP_RETURN), `coinjoin` (several inputs,
equal-valued outputs), `consolidation` (many-in/one-out), `payment`,
`sweep`, `opreturn`, `other`. `ops` lists every OP_RETURN script
hex; `out` carries the first 12 outputs.

### `GET /v1/tx/<txid>`

One transaction from the current snapshot, or `404`.

### `GET /v1/economy`

The deterministic demo participants — name, test-vector branch,
activity weight — the same table the economy draws from.

### `POST /v1/submit`

The decentralized-CoinJoin door. Body:

```
{"hex": "<raw transaction hex>"}
```

The tx is validated (even-length hex) and broadcast through the
pool's own submission path — same as the pool's anchors and the
economy's joins: the pool's node admits it (zero-fee included,
`--min-relay-tx-fee 0`) and the next block the pool mines carries
it. Responses:

```
200 {"accepted": true, "txid": "…"}
400 {"error": "hex must be even-length hex"}
422 {"error": "<the node's refusal reason>"}
```

A CoinJoin built by ANY peer lands in the pool's mempool this way —
no registration, no API key for the public surface. Sign every
input yourself (the pool coordinates nothing; it mines what it
admits).

## Private routes

Header `X-Pool-Token` on every private call. The demo default is
`pleb` (GNOSTR_POOL_TOKEN overrides it); this is a testnet pool,
never real funds.

### `GET /v1/audit`

The pool's own audit trail: the last 20 lines of
`payout-audit.jsonl` — the per-window commitments with their
entities digests and the sealed per-entity records (encrypted; the
entities open them locally with `jobs::entity::open_record`, never
the server).

## The full picture (for screenshots)

```
peer wallets ──signed CoinJoin hex──▶ POST /v1/submit ──▶ pool node mempool
                                                      (zero-fee admitted)
                                                        │
dashboard ◀─pubsub mempool topic (classified feed)──────┤
bitcoin-qt ◀─settxlabel labels (miner memos, flows)     │
TUI        ◀─pubsub mempool topic (same truth)          ▼
                                          next pool block mines it
```

- cmd:

  curl -s http://127.0.0.1:8200/v1/mempool | jq '.txs[0] | {txid, kind, vin, vout}'

  curl -s -X POST -H 'content-type: application/json' -d '{"hex":"0200…"}' http://127.0.0.1:8200/v1/submit

  curl -s -H 'X-Pool-Token: pleb' http://127.0.0.1:8200/v1/audit | jq '.trail[0].commitment'
