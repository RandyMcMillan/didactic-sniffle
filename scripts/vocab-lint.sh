#!/usr/bin/env bash
# vocab-lint.sh — fail on vocabulary that misrepresents the design.
#
# Two rule sets, each with its allowed exceptions encoded (a linter
# that cries wolf gets disabled — the exceptions are the point):
#
#   1. BANNED words — mixer-service vocabulary and the retired binary
#      name. gnostr-pool is a decentralized, non-custodial mining
#      pool; it is not a mixing service (docs/INCENTIVES.md).
#   2. "coordinator" SENSE-CHECK — the word is reserved for the
#      coinjoin central party the design denies (no coordinator key,
#      no coordinator output, coordinator-grade, the known-types
#      comparison). Our local stack runner is the ORCHESTRATOR
#      (src/orchestrator.rs). Any other use fails.
#
# Scope: our prose and comments — docs/, README.md, AGENTS.md, src/,
# scripts/, examples/, dashboard/, pleblottery/src, miner/src, the
# Makefiles. Vendored trees (ipfs/, rbitcoin/, testnet5/, vendor/)
# and binary fixtures are out of scope.
#
# Exit 0 = clean; exit 1 = violations printed as file:line: text.

set -u
cd "$(dirname "$0")/.."

SCOPE=$(git ls-files -- \
  'docs/**' 'README.md' 'AGENTS.md' 'src/**' 'scripts/**' \
  'examples/**' 'dashboard/**' 'pleblottery/src/**' 'miner/src/**' \
  'gnostr-pool/**' 'Makefile' 'Cargo.toml' \
  | grep -v '\.car$' | grep -v '^scripts/vocab-lint\.sh$' || true)

fail=0

say() { printf '%s\n' "$1"; }

# --- rule 1: banned words -------------------------------------------------
# Each entry: ERE pattern || why || suggested replacement.
banned=(
  'mixer|mixing service|mixing pool|coin mixer|tumbler|tumbling|launder'
  'the mix([^a-z]|$)'
  'mix privacy|privacy mixing|mix your|mixing your|mixing coins|mixed coins'
  'anonymize|anonymized|anonymizing|anonymous (payment|transaction|coinjoin)|\banonymity\b(?! set)'
  'gnostr-pool-coordinator'
)
why=(
  'mixer/tumbler vocabulary — gnostr-pool is a non-custodial mining pool, never a mixing service'
  '"the mix" (noun) — say "the batch", "the crowd", or "the anonymity set"'
  'mix-privacy framing — say "unlinkability"; the pool is not a privacy service'
  'anonymity claims — say "unlinkability" or "the anonymity set" (the metric)'
  'the binary is gnostr-pool-orchestrator (renamed; coordinator is the denied central party)'
)
suggest=(
  'non-custodial, self-signed, mining-first'
  'the batch / the crowd / the anonymity set'
  'unlinkability'
  'unlinkability / the anonymity set'
  'gnostr-pool-orchestrator'
)

for i in "${!banned[@]}"; do
  hits=$(printf '%s\n' "$SCOPE" | xargs grep -inE "${banned[$i]}" 2>/dev/null \
    | grep -viE 'anonymity set|not a mix|mixing the|mesh mix|scenario mix|Mixing copies|mix sizes|mix in a single' || true)
  if [ -n "$hits" ]; then
    fail=1
    say "BANNED (${why[$i]}):"
    say "$hits" | sed 's/^/  /'
    say "  -> say: ${suggest[$i]}"
  fi
done

# --- rule 2: "coordinator" sense-check ------------------------------------
# Allowed: the coinjoin central-party sense (denials, the term of art,
# the literature comparison) and the historical filename.
allowed='no [Cc]oordinator|[Cc]oordinator-grade|[Cc]oordinator fee|[Cc]oordinator output|[Cc]oordinator key|[Cc]oordinator take|Coordinator-blindness|blind credentials|the coordinator against|any coordinator|NO coordinator|skim a coordinator|toy_coordinator_v2|liveness without a coordinator|coordinator censorship|centralized coordinator|central-party sense'

hits=$(printf '%s\n' "$SCOPE" | xargs grep -inE '[Cc]oordinator' 2>/dev/null \
  | grep -viE "$allowed" || true)
if [ -n "$hits" ]; then
  fail=1
  say 'SENSE-CHECK ("coordinator" is the denied coinjoin central party; our local stack runner is the ORCHESTRATOR):'
  say "$hits" | sed 's/^/  /'
  say '  -> say: orchestrator (the process) / operator (the person) / assembler (the round role)'
fi

if [ "$fail" -eq 0 ]; then
  say 'vocab-lint: clean'
fi
exit "$fail"
