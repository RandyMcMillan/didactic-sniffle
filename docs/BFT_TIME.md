# Byzantine Fault-Tolerant Time Synchronization in a libp2p-Based Peer-to-Peer System

## Abstract

We present a lightweight Byzantine fault-tolerant (BFT) time synchronization mechanism for a peer-to-peer system built on libp2p. The design combines monotonic logical time, checkpointed slew correction, gossip-based health alerts, and request-response clock sampling. A consensus window derived from peer estimates is used to reject outliers and update the local clock state only when sufficient agreement exists. The implementation emphasizes persistence, monotonicity, and operational simplicity, while remaining compatible with distributed chat and relay workloads.

## 1. Introduction

Time synchronization is a foundational requirement in distributed systems. In peer-to-peer environments, however, no single trusted clock source can be assumed, and peers may be delayed, partitioned, or malicious. This motivates a clock model that can advance monotonically, degrade safely under disagreement, and tolerate a bounded number of faulty participants.

This work describes a BFT time module implemented in Rust for a libp2p-based peer network. The module maintains a logical UTC clock, exchanges time samples with peers, and updates its local state only when the sample set satisfies a Byzantine consensus bound.

## 2. System Model

Let each peer produce an estimate `e_i = (d_i, a_i)`, where `d_i` is the estimated clock difference and `a_i` is the associated accuracy bound. The system tolerates up to `f` Byzantine peers and therefore requires at least `2f + 1` estimates before attempting synchronization.

The local state tracks:

* a base UTC reference,
* a monotonic reference instant,
* a slew rate,
* the last emitted timestamp,
* the last successful synchronization time,
* a persistence checkpoint,
* and the current health status.

If synchronization fails or becomes stale, the clock transitions to an unreliable state and may broadcast a health alert.

## 3. Method

### 3.1 Logical Time Advancement

The clock is advanced from a stored base UTC using elapsed monotonic time:

`current = base_utc + elapsed * slew_rate`

To preserve monotonicity, each returned timestamp is forced to be strictly greater than the last emitted timestamp.

### 3.2 Byzantine Consensus Window

Given peer estimates `e_i = (d_i, a_i)`, the algorithm computes:

`d_over_i = d_i + a_i`

`d_under_i = d_i - a_i`

After sorting these values, the consensus window is defined as:

`m_min = sorted(d_over)[f]`

`m_max = sorted(d_under)[n - 1 - f]`

Synchronization proceeds only if `m_min <= m_max`. The chosen offset is the midpoint of the window:

`offset = (m_min + m_max) / 2`

The slew rate is then adjusted conservatively and clamped to a small correction range.

### 3.3 Failure Handling

If too few estimates are available, or if the consensus window collapses, the module marks the clock as unreliable and records a pending alert. If no successful synchronization occurs for a prolonged interval, the clock also transitions into an unreliable state to surface possible partition or liveness failures.

## 4. Implementation

The implementation is organized around the following components:

* `Clock` - a trait exposing time, status, and metrics.
* `ClockStatus` - a state machine with `Init`, `Synced`, `Slewing`, and `Unreliable`.
* `ClockMetrics` - operational telemetry, including offset and slew rate.
* `SyncState` - the core state machine with persistence and monotonicity guarantees.
* `P2PClock` - a thread-safe wrapper around `SyncState`.
* `TimeSyncBehaviour` - a libp2p `NetworkBehaviour` combining request-response and gossipsub.

The network path uses request-response exchanges to collect samples and gossipsub to publish alerts. The current implementation stores checkpoints on disk so the clock can resume with prior adjustment state after restart.

## 5. Evaluation

The implementation is validated by unit tests that demonstrate the intended properties:

1. initialization with the expected fault-tolerance parameter,
2. monotonic timestamp generation,
3. rejection of synchronization attempts with insufficient peers,
4. successful state update with a valid peer set,
5. and consensus under a multi-peer scenario containing an outlier.

The multi-peer consensus test prints peer samples and the resulting consensus window, making the outlier rejection behavior observable under `--nocapture`.

### 5.1 Machine-Checked Invariants

The safety claim of §3.2 is also stated and proved in Lean 4
(`src/bft_time_spec.rs`, checked artifact `spec/lean/GnostrBftTime.lean`,
regenerated and verified by `scripts/verify-spec.sh`). Over the
order-theoretic selection that any sorted-index rule satisfies: if at
least `n − f` intervals contain the true offset `t` (every honest
interval brackets the truth), then the (f+1)-th largest lower bound is
≤ t and the (f+1)-th smallest upper bound is ≥ t — **the consensus
window contains t no matter what the Byzantine f claim** — and the
chosen midpoint stays inside the window. Property tests demonstrate the
theorems on the production index rule and show the bound is tight: one
honest interval short of `n − f`, the Byzantine side can push the
window off the truth.

The §3.1 monotonicity claim is machine-checked in the same module, as a
state machine over candidate-time traces: every emission is strictly
above the last (the forced 1 µs step makes this unconditional — clock
jumps backward, frozen base, or lying sync cannot regress the emitted
timestamps), and a non-empty trace always advances the recorded last. A
parity test drives the production clock down the forced path and
matches the model's step exactly.

## 6. Relationship to Bitcoin Network Time

A natural question: Bitcoin's network time is famously *fuzzy* — does a
strictly monotonic BFT clock conflict with it? No, because the two
mechanisms answer different questions at different layers, and
philosophically they are the same idea at different granularities. This
section spells out both models, the separation invariant that keeps
them from ever having to agree, and the sharp edges worth knowing.

### 6.1 Bitcoin's fuzzy time, precisely

Bitcoin never trusts any clock. It manufactures *ordering* out of
adversarial miner timestamps with three deliberately loose mechanisms
(constant names refer to Bitcoin Core):

1. **Median time past (MTP).** A block's timestamp must be strictly
   greater than the median of the previous 11 blocks' timestamps
   (`GetMedianTimePast`, enforced in contextual block validation).
   Individual timestamps may jitter and even move backward; only the
   *median* is monotone non-decreasing. Time-based lock mechanisms
   (`nLockTime` with the threshold bit, BIP65 CLTV, BIP68/112 CSV)
   evaluate against MTP, not wall time.
2. **The future bound.** A block is accepted only if its timestamp is
   at most `MAX_FUTURE_BLOCK_TIME` (2 hours) ahead of the validating
   node's *network-adjusted time*. Two hours is a tolerance, not a
   precision claim.
3. **Network-adjusted time.** Each node maintains an offset from its
   own system clock computed as the median of peer-reported times
   (from `VERSION` messages), used for the future bound and the UI.
   The adjustment is clamped: beyond
   `DEFAULT_MAX_TIME_ADJUSTMENT` (70 minutes) the node warns and
   distrusts the adjustment. This mechanism is **local and advisory —
   never consensus**.

Difficulty retargeting completes the picture: the timespan between
first and last block of a 2016-block period is computed from miner-
controlled timestamps and merely clamped to a factor of 4 either way —
the design absorbs timestamp manipulation as a matter of course.

The philosophy: time is *adversarial input*, filtered through medians
and wide tolerances. Consensus needs nothing more than coarse ordering
at **block granularity** (~10-minute cadence, miner-influenced).

### 6.2 What the BFT clock provides instead

The mining pool needs ordering at a granularity Bitcoin *cannot*
provide: measurement windows of a few seconds, share arrival bounds,
attestation staleness — dozens of accounting-relevant events *between*
blocks. One miner-controlled timestamp per block is useless as an
accounting clock, so the mesh builds its own reference (§3):

* **Marzullo consensus window** (§3.2) — the pool-side analog of
  median-of-11: with at least `n − f` honest intervals bracketing the
  true offset, the window contains the truth regardless of the
  Byzantine `f` (machine-checked, §5.1). Both mechanisms distill a
  robust reference from untrusted samples by quorum filtering.
* **Clamped slew, never a step** (§3.1, `MAX_SLEW_DEVIATION` ±0.5%) —
  the same discipline as Core's clamped time adjustment: local time
  must never jump discontinuously, only bend.
* **Strictly increasing emission** (§3.1, the forced 1 µs step) — a
  total ordering of local emissions, machine-checked
  (`run_strictly_increasing`): no candidate-time sequence, however
  adversarial, can regress an emitted timestamp.

### 6.3 Fuzziness and monotonicity are different axes

The apparent conflict dissolves on inspection: Bitcoin's fuzziness is
about **accuracy** (nobody agrees what time it is, and consensus is
designed not to care), while the BFT clock's monotonicity is about
**ordering** (the sequence of locally emitted timestamps never
regresses). The BFT clock can be *wrong* in absolute terms — it slews,
it drifts, it is only bounded by the honest peers' accuracy — and still
be strictly increasing. Bitcoin itself already separates the axes the
same way: MTP is a monotone construct distilled from fuzzy data. The
BFT clock is that idea at millisecond granularity with Marzullo instead
of a median.

### 6.4 The separation invariant

What actually makes the two clocks safe together is that they never
mix in a single validation rule:

* **Shares, windows, scores, attestations → BFT time only.** Share
  arrival bounds and window edges are evaluated on the verifier's own
  consensus clock (`hashrate::verify_share`); block timestamps are
  never consulted on this path.
* **Templates, block validity, the coinbase → node time only.**
  `curtime` comes from `getblocktemplate`; MTP and the 2-hour rule are
  the chain node's business. BFT time is never consulted on this path.
* The audit anchor's OP_RETURN carries the window **id** as opaque
  data; no consensus rule interprets it as a time.
* **The meeting point is fail-closed.** If BFT consensus degrades
  (collapsed window or stale sync → `Unreliable`), attestations stop,
  the verified quorum dissolves, and the pool holds all jobs
  (`quorum_unverified` in `pleblottery::coinbase`) — mining halts
  rather than paying from a bad clock. This is Bitcoin's conservative
  instinct applied one layer up.

Because neither path consults the other's clock, neither clock's
guarantees weaken the other's.

### 6.5 Sharp edges (none are conflicts)

1. **The ratchet masks overshoots — by design.** The forced 1 µs step
   means the logical clock can never step *back* to correct an
   overshoot; correction happens only by slewing (down to −0.5%). The
   arithmetic favors the slew overwhelmingly: forced steps add 1 µs per
   emission call (µs per second at any realistic call rate), while the
   slew corrects up to 5 ms per second — roughly a 500× advantage at
   one call per second. The ratchet is a floor, not a driver. This is
   standard NTP-style discipline (never step, always slew, to preserve
   local event ordering), and Bitcoin tolerates the same error class
   with its 2-hour rule.
2. **Pace divergence is tolerated by design.** If BFT time drifts from
   wall or chain time, measurement windows drift with it — but every
   pool evaluates windows on the *same* consensus clock, so scores stay
   fair; only the cadence of attestations relative to blocks wobbles.
   Fairness lives in the shared reference, not in absolute accuracy.
3. **A Byzantine *majority* could set a bad consensus time.** That is
   outside the `f` budget by construction — exactly as a miner majority
   can bend MTP within its tolerances. The coverage theorem proves the
   minority case; the honest-majority assumption is stated, identical
   in shape to Bitcoin's.
4. **Why not just use MTP?** Granularity. MTP advances about once per
   block (~10 minutes on a real chain, one kick block on regtest); a
   4-second measurement window needs a clock that advances between
   blocks. The BFT clock exists precisely because Bitcoin time is too
   coarse for sub-block accounting.

One sentence: Bitcoin's fuzzy time orders *blocks* under adversarial
miners; the BFT clock orders *shares between blocks* under Byzantine
pools — and the separation invariant keeps them from ever having to
agree, which is why neither's guarantees weaken the other's.

## 7. Discussion

This design favors clarity and bounded correction over aggressive clock convergence. It is therefore suitable for collaborative distributed applications where relative ordering and operational stability matter more than sub-millisecond precision.

The current network loop applies synchronization after collecting a small peer sample set and uses a conservative slew-rate adjustment. That approach is robust for moderate drift, but it is not a substitute for a fully hardened production time service.

The approach is also informed by earlier work on optimal clock synchronization under different delay assumptions, which motivates bounded-correction designs that remain stable when peer timing uncertainty changes.

It also relates to Byzantine quorum systems, which study how consensus-style quorums can tolerate faults while preserving availability and safety.

## 8. Conclusion

We described a BFT time synchronization module for a libp2p peer-to-peer system. The design combines monotonic logical time, bounded correction, persistence, and consensus-based sample filtering to tolerate Byzantine outliers while maintaining a usable local clock. The resulting mechanism is small, inspectable, and suitable for integration into distributed chat and relay workflows.

## References

1. Castro, M. and Liskov, B. "Practical Byzantine Fault Tolerance."
2. Attiya, H., Herzberg, A., and Rajsbaum, S. "Optimal Clock Synchronization Under Different Delay Assumptions." Proceedings of the twelfth annual ACM symposium on Principles of Distributed Computing, 1993.
3. Barak, B., Halevi, S., Herzberg, A., and Naor, D. "Clock Synchronization with Faults and Recoveries." Proceedings of the nineteenth annual ACM symposium on Principles of Distributed Computing, 2000.
4. Malkhi, D., and Reiter, M. K. "Byzantine Quorum Systems." Proceedings of the twenty-ninth annual ACM symposium on Theory of Computing, 1997.
5. libp2p project documentation.
6. Distributed systems literature on logical clocks and time synchronization.
7. Bitcoin Core implementation for the mechanisms cited in §6.1: `GetMedianTimePast`, `MAX_FUTURE_BLOCK_TIME`, `DEFAULT_MAX_TIME_ADJUSTMENT`, `CalculateNextWorkRequired`.
