Added

- **The SV2 template provider advertises BIP54-compliant coinbases.** On
  consensus-cleanup chains the template's `coinbase_tx_locktime` is the new
  block's height minus one and `coinbase_tx_input_sequence` is non-final
  (`0xfffffffe`), so a miner that follows `NewTemplate` produces a coinbase
  that passes `check_coinbase_timelock`. Legacy chains keep locktime 0 with
  `SEQUENCE_FINAL`. The field pair has one owner,
  `coinbase_timelock_fields`, shared by the consensus rule and the builder.
