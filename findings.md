# SIGHASH_SINGLE review findings

Review of the SIGHASH_SINGLE coinjoin construction across
`src/chain.rs`, `src/coinjoin_spec.rs`, `src/jobs/{crypto,memo,payout}.rs`,
`spec/lean/GnostrCoinjoin.lean`, and `docs/COINJOIN.md`.

Review date: 2026-12-08. Reviewer: Kimi Code CLI (agent session).

## Verification evidence

- `cargo test --lib` — 210 passed, 0 failed (includes every
  `coinjoin_spec` parity test and the jobs byzantine-tamper tests).
- `scripts/verify-spec.sh` — `spec/lean/GnostrCoinjoin.lean` regenerates
  byte-identical (no spec drift). The Lean proof check skipped on this
  machine (no elan toolchain); the "no sorry" claim rests on CI for the
  checked-in modules, not on a local machine-check.

## Findings

### 1. Two different "SIGHASH_SINGLE" algorithms coexist — keep the boundary loud

The coinjoin (`src/chain.rs` `build_join`, `src/coinjoin_spec.rs`) signs
with **BIP143**: `signrawtransactionwithwallet ... "SINGLE"` against
real P2WPKH prevouts, mirrored in tests by
`SighashCache::p2wpkh_signature_hash(.., EcdsaSighashType::Single)`.
Those signatures are genuinely spendable.

The jobs payout pipeline (`src/jobs/crypto.rs` `payout_sighash`) uses the
**legacy** sighash (`legacy_signature_hash`) over a synthetic skeleton
whose inputs are `OutPoint::null()` placeholders (`payout_tx`,
`src/jobs/crypto.rs:124-138`). Those signatures bind no real outpoint and
no real value — they are deterministic cross-check artifacts that could
never be broadcast.

Not a vulnerability for the stated purpose (two orchestrators recomputing
byte-identical legs), but `src/jobs/payout.rs:32-33` describes the result
as "the CoinJoin per-output binding the toy sketched, for real" — it is
not. Recommendation: restate the comment as a determinism MAC over a
consensus-stable skeleton, and keep the legacy-vs-BIP143 distinction in
the module doc so a future reader never treats a payout signature as a
spend authorization.

### 2. `PayoutLeg.sighash_all` doc contradicts its own test

`src/jobs/payout.rs:27-28` documents the SIGHASH_ALL whole-set digest as
"identical on every leg of one payout set". The test at
`src/jobs/payout.rs:159-166` asserts the opposite — every pair of legs
has a DIFFERENT `sighash_all` — and the test is correct: the legacy
sighash embeds the scriptCode at the signing input's position, so each
input's digest is its own copy of the whole-set commitment.
`src/jobs/trail.rs:97-100` repeats the "whole-set digest" framing.

Impact: a consumer that builds a cross-check around one shared
All-digest-per-set (for example, comparing `sighash_all` across legs
expecting equality) would be misled. The real invariant is per-leg
agreement across orchestrators. Recommendation: fix the field doc and
the `trail.rs` comment to say per-leg, input-indexed copies.

### 3. `payout_sighash` exposes the legacy hash-1 quirk at the API boundary

With `SighashFlag::Single` and `input_index >= outputs.len()`, the legacy
sighash returns the uint256 constant 1 (locked in by
`sighash_single_quirk_index_beyond_outputs_is_one`,
`src/jobs/crypto.rs:230-249`). `build_payout_set` cannot reach it today
(`enumerate` guarantees `i < n`), but nothing in the function enforces
the bound. Recommendation: add
`assert!(input_index < num_inputs)` and, for `Single`,
`assert!(input_index < outputs.len())` so the quirk stays unreachable by
construction rather than by call-site discipline.

### 4. Money serialized through f64 JSON in `build_join`

`src/chain.rs:2796` emits each leg amount as
`amount as f64 / 1e8` into the `createrawtransaction` JSON. serde_json's
shortest-round-trip keeps this safe at these magnitudes, but the top-up
call at `src/chain.rs:2677-2680` already uses `"{:.8}"` formatting.
Recommendation: format the join outputs the same way to remove the
rounding class entirely.

### 5. Doc typo inside the machine-checked spec

"the digest signer i signs commits" — grammatical slip in
`src/coinjoin_spec.rs:84-87`, propagated verbatim into
`spec/lean/GnostrCoinjoin.lean:29-32`. Cosmetic, but it lives in the
checked module's doc strings. Fix in the emitter and regenerate with
`scripts/verify-spec.sh` (never hand-edit the `.lean`).

## Verified solid (affirmed, not just claimed)

- The legacy hash-1 bug is doubly excluded for real joins: BIP143-only
  path, and `ins ≤ outs` structurally (N inputs, N+1 outputs) plus in the
  model's `Valid` predicate.
- Per-leg isolation, output redirect, output reorder, and zero-tail
  append are parity-tested with real `SighashCache` digests and real
  ECDSA sign/verify — all pass.
- The wallet sighash byte is `0x03` (SIGHASH_SINGLE, no ANYONECANPAY);
  `docs/COINJOIN.md`'s "every witness signature ends in 03" is correct.
  Sequential per-wallet signing with signature preservation is sound.
- Outputs reach `createrawtransaction` as a JSON **array** of one-key
  objects, so index order is preserved (a JSON map would be a critical
  bug for the index alignment).
- The honest-costs list in `docs/COINJOIN.md` is complete: the fee is
  not individually pinned (signers must inspect the full tx; the demo
  gets inspection via deterministic rebuild), zero-value tail outputs
  are tolerated (pre-confirmation txid malleability; the policy-filter
  suggestion is stated), and a nonzero tail cannot smuggle value
  (`Valid`'s balance clause, and consensus rejects `out > in`).
- `src/jobs/memo.rs`: strict parser (truncation/trailing-garbage are
  errors), canonical key-id sort for cross-orchestrator byte identity,
  AAD-bound sealed entries, tip-replay rejection. Clean.
- The Lean model's abstraction boundary is documented: `legDigest`
  abstracts the sighash as a function of (inputs, one output); the real
  BIP143 digest additionally commits to outpoints and sequences — a
  sequence-flip attack is outside the model but covered by the real-digest
  parity layer and listed in `docs/COINJOIN.md`'s attack table.
