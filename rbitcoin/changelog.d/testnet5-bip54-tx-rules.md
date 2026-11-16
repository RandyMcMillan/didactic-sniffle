Added

- **Testnet5 enforces the BIP54 transaction rules.** A transaction whose
  witness-stripped size is exactly 64 bytes is consensus-invalid
  (`bad-txns-size`, the CVE-2017-12842 fix), and the coinbase must set
  `nLockTime` to the previous block's height with locktime enabled
  (`bad-cb-locktime`, `bad-cb-sequence`). Both run in the contextual
  per-transaction loop; other chains are untouched.
