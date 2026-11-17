//! Deterministic regtest wallet constants, hardcoded so every demo run on
//! every machine pays the same keys. These are the well-known BIP39 test
//! vectors — the keys are public, so this is for regtest/demo use only and
//! must never be given real funds.
//!
//! The gnostr-pool orchestrator (`src/main.rs`) creates a `miner-hd`
//! descriptor wallet on the regtest node from the same root key (pkh + wpkh,
//! receive + change), so pool payouts to [`default_payout_address`] show up
//! in that wallet and in the GUI.

use bitcoin::address::KnownHrp;
#[cfg(test)]
use bitcoin::Network;
use bitcoin::{Address, CompressedPublicKey};
use std::str::FromStr;

/// BIP39 test mnemonic: "abandon" x23 + "art".
pub const BIP39_MNEMONIC: &str = "abandon abandon abandon abandon abandon abandon \
     abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon \
     abandon abandon abandon abandon abandon abandon abandon art";

/// BIP32 root extended private key derived from the mnemonic.
pub const BIP32_ROOT_XPRV: &str = "tprv8hJX9z3mbffPbh5VZC3GpSP7sDdY7c7NDP4UbPVzph1wbPMMzPxaDbqGF8WxszWdyJFGGamtL4ZFJmcNcw9BiKz7igFuDzh2RM41u5prwUq";

/// BIP44 account derivation path (coin type 1 = all testnets/regtest).
pub const BIP44_ACCOUNT_PATH: &str = "m/44'/1'/0'";

/// BIP44 account extended keys at `m/44'/1'/0'`.
pub const BIP44_ACCOUNT_XPRV: &str = "tprv8g1nJcBzrQy3NKfYUhU23uQ1fGptLiiTzrpnVCmz88NEMsjoVxFyBK6fwC89TQFrXGK18YAJKgKSdippujScJUNBZgtJR1T7Xh9grNZa8F2";
pub const BIP44_ACCOUNT_XPUB: &str = "tpubDChpT2EEzneiFnhLNM8cTK48EJLpW3uNaARZmipHYQAdCMza8M5ZMoiY7MKv9iRC4dTTGdfZXM4dvj92XDQNKuJLXFzSWStmKo1MAYoZEE6";

/// First legacy (P2PKH) receive address, `m/44'/1'/0'/0/0`.
pub const FIRST_LEGACY_ADDRESS: &str = "mhg4fv8wumcnGm2Ba2Vqx76GEkeT6mYrqk";

/// Compressed public key at `m/44'/1'/0'/0/0` — the bech32 (P2WPKH) payout
/// address is derived from the same key.
pub const FIRST_RECEIVE_PUBKEY: &str =
    "035a6f28253f35e2ff1ab0b086b8c87f731159661157e5be2ca98188369625dc32";

/// Default pool payout address on regtest: P2WPKH of the first receive key,
/// a `bcrt1q…` address spendable by the `miner-hd` wallet.
pub fn default_payout_address() -> Address {
    let pubkey = CompressedPublicKey::from_str(FIRST_RECEIVE_PUBKEY)
        .expect("valid test-vector pubkey");
    Address::p2wpkh(&pubkey, KnownHrp::Regtest)
}

/// Default pool payout address on the BIP95 testnet5 draft: the SAME
/// test-vector receive key with the testnet bech32 hrp (`tb1q…`). The coins
/// are never lost: the committed account xprv (`BIP44_ACCOUNT_XPRV`) spends
/// them on any testnet-hrp network.
pub fn default_payout_address_testnet5() -> Address {
    let pubkey = CompressedPublicKey::from_str(FIRST_RECEIVE_PUBKEY)
        .expect("valid test-vector pubkey");
    Address::p2wpkh(&pubkey, KnownHrp::Testnets)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_payout_address_is_regtest_bech32() {
        let addr = default_payout_address();
        assert!(addr.to_string().starts_with("bcrt1q"));
        let roundtrip = Address::from_str(&addr.to_string())
            .unwrap()
            .require_network(Network::Regtest)
            .unwrap();
        assert_eq!(roundtrip, addr);
    }

    #[test]
    fn default_payout_address_testnet5_is_testnet_bech32_same_key() {
        let addr = default_payout_address_testnet5();
        // Same test-vector key as the regtest payout, testnet hrp: the
        // committed account xprv spends both.
        assert_eq!(
            addr.to_string(),
            "tb1qz754rp9kk9vdewx4wm7pstvm0u2rwlgycr8h77"
        );
        let roundtrip = Address::from_str(&addr.to_string())
            .unwrap()
            .require_network(Network::Testnet)
            .unwrap();
        assert_eq!(roundtrip, addr);
    }

    #[test]
    fn legacy_test_vector_address_parses() {
        // Legacy regtest addresses carry testnet version bytes, so they
        // parse as Network::Testnet (Core accepts them on regtest too).
        Address::from_str(FIRST_LEGACY_ADDRESS)
            .unwrap()
            .require_network(Network::Testnet)
            .unwrap();
    }
}
