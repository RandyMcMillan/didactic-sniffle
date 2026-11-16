Added

- **Testnet5 enforces the BIP54 header rules.** At the first block of a
  difficulty period, testnet5 applies the consensus-cleanup timewarp grace
  of 2 hours (`MAX_TIMEWARP_BIP54`) instead of BIP94's 10 minutes; at the
  last block of a period, a block earlier than the period's first block is
  invalid (`time-negative-interval`, the Murch-Zawy fix). Tip, IBD, and
  off-tip header paths all supply the period's first header; a cleanup
  chain at that height without it errors instead of skipping the rule.
