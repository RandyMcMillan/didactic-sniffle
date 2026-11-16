Added

- **The node recognizes the BIP95 testnet5 draft chain.** `--network testnet5`
  (or a `testnet5=1` conf key) selects Core's `CTestNet5Params`: hand-built
  genesis matching Core's asserted hash and merkle root, the raised pow limit
  (compact `0x1a0fffff`), no min-difficulty exception, no BIP94, the BIP54
  consensus-cleanup rules active from genesis, `FIVE` P2P magic, and Core's
  ports (p2p 18353, rpc 18352). The chain ships no seeds and no minimum chain
  work yet, exactly like the draft.
