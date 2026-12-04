#!/usr/bin/env bash
# Emit the Lean 4 verification modules under spec/lean/ and machine-check
# them when a Lean toolchain is installed (elan: https://elan.lean-lang.org;
# the toolchain is pinned by spec/lean/lean-toolchain).
#
# The .lean files are CHECKED IN: regeneration must produce a
# byte-identical file, so spec drift shows up as a diff here and in
# review. Exit status:
#   0 — modules regenerated (or already current) and, if lean is present,
#       all proofs checked
#   1 — emit failed, or lean rejected a proof
set -euo pipefail
cd "$(dirname "$0")/.."

# module-name:package:bin — one line per lean_spec! emit bin.
MODULES="GnostrCoinbase:pleblottery:gnostr-spec-emit
GnostrDelegation:pleblottery:gnostr-delegation-spec-emit
GnostrHashrate:gnostr-pool-ffi:gnostr-hashrate-spec-emit
GnostrChain:gnostr-pool-ffi:gnostr-chain-spec-emit
GnostrBftTime:gnostr-pool-ffi:gnostr-bft-time-spec-emit
GnostrVerifyShare:gnostr-pool-ffi:gnostr-verify-share-spec-emit
GnostrAnchor:gnostr-pool-ffi:gnostr-anchor-spec-emit
GnostrTopics:gnostr-pool-ffi:gnostr-topics-spec-emit
GnostrSubmit:gnostr-pool-ffi:gnostr-submit-spec-emit
GnostrWeeble:gnostr-pool-ffi:gnostr-weeble-spec-emit
GnostrClassify:gnostr-pool-ffi:gnostr-classify-spec-emit
GnostrAddress:gnostr-pool-ffi:gnostr-address-spec-emit
GnostrCoinjoin:gnostr-pool-ffi:gnostr-coinjoin-spec-emit"

STATUS=0

for entry in $MODULES; do
  IFS=: read -r module package bin <<<"$entry"
  out="spec/lean/$module.lean"
  tmp="$out.tmp"
  if ! cargo run -q -p "$package" --bin "$bin" >"$tmp"; then
    echo "verify-spec: FAILED to emit $out" >&2
    rm -f "$tmp"
    exit 1
  fi
  if diff -q "$out" "$tmp" >/dev/null 2>&1; then
    echo "verify-spec: $out is current"
    rm -f "$tmp"
  else
    mv "$tmp" "$out"
    echo "verify-spec: $out regenerated (spec drift — review the diff)"
  fi
done

if command -v lean >/dev/null 2>&1; then
  for entry in $MODULES; do
    IFS=: read -r module _package _bin <<<"$entry"
    echo "verify-spec: lean checking spec/lean/$module.lean ..."
    # Run inside spec/lean so elan picks up the pinned lean-toolchain.
    if ! (cd spec/lean && lean "$module.lean"); then
      STATUS=1
    fi
  done
  [ "$STATUS" -eq 0 ] && echo "verify-spec: all proofs checked OK"
else
  echo "verify-spec: no lean toolchain found — modules emitted but UNCHECKED"
  echo "verify-spec: install elan (https://elan.lean-lang.org) to check proofs"
fi
exit "$STATUS"
