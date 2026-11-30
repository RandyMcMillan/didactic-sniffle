use bitcoin::blockdata::locktime::absolute::LockTime;
use bitcoin::transaction::Version;
use bitcoin::{
    Address, Amount, Network, OutPoint, ScriptBuf, Sequence, Transaction, TxIn,
    TxOut, Witness,
};
use serde::{Deserialize, Deserializer};
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::str::FromStr;
use sv2_services::client::service::config::Sv2ClientServiceConfig;
use sv2_services::client::service::config::Sv2ClientServiceTemplateDistributionConfig;
use sv2_services::key_utils::Secp256k1PublicKey;
use sv2_services::key_utils::Secp256k1SecretKey;
use sv2_services::server::service::config::Sv2ServerServiceConfig;
use sv2_services::server::service::config::Sv2ServerServiceMiningConfig;
use sv2_services::server::service::config::Sv2ServerTcpConfig;

// =====================
// PleblotteryConfig
// =====================
#[derive(Clone, Deserialize, Debug)]
pub struct PleblotteryConfig {
    pub mining_server_config: PlebLotteryMiningServerConfig,
    pub template_distribution_config:
        PlebLotteryTemplateDistributionClientConfig,
    pub web_config: PlebLotteryWebConfig,
    /// Kubo RPC address (host:port) used to collect gossiped shares into the
    /// share DAG (Phase 1 of GNOSTR_POOL_PLAN.md). Unset: collection is off.
    pub ipfs_api: Option<String>,
}

impl PleblotteryConfig {
    pub fn from_file<P: AsRef<Path>>(path: P) -> anyhow::Result<Self> {
        let contents = fs::read_to_string(path).map_err(|e| {
            anyhow::anyhow!("Failed to read config file: {}", e)
        })?;
        let mut config: Self = toml::from_str(&contents).map_err(|e| {
            anyhow::anyhow!("Failed to parse config file: {}", e)
        })?;
        config.template_distribution_config.mining_server_config =
            Some(config.mining_server_config.clone());
        Ok(config)
    }
}

/// Parses a Bitcoin network name, accepting both the `bitcoin-cli
/// getblockchaininfo` "chain" values (main, test, testnet4, signet,
/// regtest) and the rust-bitcoin names (bitcoin, testnet, ...).
pub fn parse_bitcoin_network(s: &str) -> Option<Network> {
    Network::from_core_arg(s)
        .ok()
        .or_else(|| Network::from_str(s).ok())
}

// =====================
// PlebLotteryMiningServerConfig
// =====================
#[derive(Clone, Debug)]
pub struct PlebLotteryMiningServerConfig {
    pub listening_port: u16,
    pub pub_key: Secp256k1PublicKey,
    pub priv_key: Secp256k1SecretKey,
    pub cert_validity: u64,
    pub inactivity_limit: u64,
    pub coinbase_output_script: bitcoin::ScriptBuf,
    pub coinbase_tag: String,
    pub share_batch_size: usize,
    pub expected_shares_per_minute: f32,
    /// Bitcoin network the pool mines on, when declared in the config
    /// (`network = "regtest"` in `[mining_server_config]`). Setting it
    /// validates the coinbase output address against it at load time;
    /// `pool_server` also warns when it disagrees with the chain the
    /// connected bitcoind reports.
    pub bitcoin_network: Option<Network>,
}

impl PlebLotteryMiningServerConfig {
    // Returns a tuple with (coinbase_output_max_additional_size, coinbase_output_max_additional_sigops).
    pub fn calculate_coinbase_output_constraints(&self) -> (u32, u16) {
        let txout = TxOut {
            value: Amount::ZERO,
            script_pubkey: self.coinbase_output_script.clone(),
        };

        let dummy_transaction = Transaction {
            version: Version::TWO,
            lock_time: LockTime::ZERO,
            input: vec![TxIn {
                previous_output: OutPoint::null(),
                script_sig: ScriptBuf::new(),
                sequence: Sequence::MAX,
                witness: Witness::from(vec![vec![0; 32]]),
            }],
            output: vec![txout.clone()],
        };

        (
            txout.size() as u32,
            dummy_transaction.total_sigop_cost(|_| None) as u16,
        )
    }

    // Constraints the pool declares to the Template Provider: room for its
    // coinbase outputs in every template. When a consensus-split outputs
    // file is configured, reserve 34 bytes / 4 sigop-cost per slot — enough
    // for any split paying the P2PKH CLASS of addresses (script ≤ 25 bytes:
    // P2PKH, P2SH, P2WPKH — what node-generated reward addresses are).
    // P2WSH/P2TR outputs (43 bytes) or bare-multisig outputs (up to 12
    // sigop-cost) would EXCEED this reserve: machine-checked both ways in
    // spec/lean/GnostrCoinbase.lean (reserve_covers_p2pkh_class /
    // reserve_overflows_witness_outputs). If split addresses ever leave the
    // P2PKH class, raise the per-slot constants or restrict parse_split.
    pub fn split_aware_constraints(&self) -> (u32, u16) {
        let (size, sigops) = self.calculate_coinbase_output_constraints();
        if std::env::var("PLEBLOTTERY_COINBASE_OUTPUTS").is_ok() {
            (
                size.max(crate::coinbase::MAX_SPLIT_OUTPUTS as u32 * 34),
                sigops.max(crate::coinbase::MAX_SPLIT_OUTPUTS as u16 * 4),
            )
        } else {
            (size, sigops)
        }
    }
}

impl<'de> Deserialize<'de> for PlebLotteryMiningServerConfig {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct Helper {
            listening_port: u16,
            pub_key: Secp256k1PublicKey,
            priv_key: Secp256k1SecretKey,
            cert_validity: u64,
            inactivity_limit: u64,
            coinbase_output_address: Option<String>,
            coinbase_tag: String,
            share_batch_size: usize,
            expected_shares_per_minute: f32,
            network: Option<String>,
        }
        let helper = Helper::deserialize(deserializer).map_err(|e| {
            serde::de::Error::custom(format!(
                "Failed to deserialize mining server config: {e}"
            ))
        })?;

        if helper.coinbase_tag.len() > 8 {
            return Err(serde::de::Error::custom(
                "coinbase_tag must have at most 8 characters",
            ));
        }

        // When the config declares a network, the coinbase address must be
        // valid for it — a testnet address on a regtest pool silently pays
        // block rewards to a script nobody on that chain controls. With
        // `network = "regtest"` the address may be omitted entirely: the
        // deterministic test-vector wallet's default payout address is used
        // (see crate::regtest).
        let parse_address = |a: &str| {
            Address::from_str(a).map_err(|e| {
                serde::de::Error::custom(format!(
                    "Invalid coinbase output address: {e}"
                ))
            })
        };
        let (address, bitcoin_network) = match helper.network {
            Some(n) => {
                let network = parse_bitcoin_network(&n).ok_or_else(|| {
                    serde::de::Error::custom(format!(
                        "Invalid bitcoin network '{n}' (want main, test, testnet4, signet or regtest)"
                    ))
                })?;
                let checked = match &helper.coinbase_output_address {
                    Some(a) => parse_address(a).and_then(|addr| {
                        addr.require_network(network).map_err(|_| {
                            serde::de::Error::custom(format!(
                                "coinbase output address '{a}' is not valid for network '{n}'"
                            ))
                        })
                    })?,
                    None if network == Network::Regtest => crate::regtest::default_payout_address(),
                    None => {
                        return Err(serde::de::Error::custom(
                            "coinbase_output_address is required (only optional on regtest)",
                        ))
                    }
                };
                (checked, Some(network))
            }
            None => match &helper.coinbase_output_address {
                Some(a) => (parse_address(a)?.assume_checked(), None),
                None => {
                    return Err(serde::de::Error::custom(
                        "coinbase_output_address is required when no network is declared",
                    ))
                }
            },
        };
        Ok(PlebLotteryMiningServerConfig {
            listening_port: helper.listening_port,
            pub_key: helper.pub_key,
            priv_key: helper.priv_key,
            cert_validity: helper.cert_validity,
            inactivity_limit: helper.inactivity_limit,
            coinbase_output_script: address.script_pubkey(),
            coinbase_tag: helper.coinbase_tag,
            share_batch_size: helper.share_batch_size,
            expected_shares_per_minute: helper.expected_shares_per_minute,
            bitcoin_network,
        })
    }
}

impl From<PlebLotteryMiningServerConfig> for Sv2ServerServiceConfig {
    fn from(config: PlebLotteryMiningServerConfig) -> Self {
        Sv2ServerServiceConfig {
            min_supported_version: 2,
            max_supported_version: 2,
            inactivity_limit: config.inactivity_limit,
            tcp_config: Sv2ServerTcpConfig {
                listen_address: SocketAddr::new(
                    IpAddr::V4(Ipv4Addr::new(0, 0, 0, 0)),
                    config.listening_port,
                ),
                pub_key: config.pub_key,
                priv_key: config.priv_key,
                cert_validity: config.cert_validity,
            },
            mining_config: Some(Sv2ServerServiceMiningConfig {
                supported_flags: 0b0101, // standard jobs are supported, rolling version bits is supported
            }),
            job_declaration_config: None,
            template_distribution_config: None,
        }
    }
}

// =====================
// PlebLotteryTemplateDistributionClientConfig
// =====================
#[derive(Clone, Debug)]
pub struct PlebLotteryTemplateDistributionClientConfig {
    pub server_addr: SocketAddr,
    pub auth_pk: Option<Secp256k1PublicKey>,
    pub mining_server_config: Option<PlebLotteryMiningServerConfig>,
}

impl<'de> serde::Deserialize<'de>
    for PlebLotteryTemplateDistributionClientConfig
{
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(serde::Deserialize)]
        struct Helper {
            server_addr: SocketAddr,
            auth_pk: Option<Secp256k1PublicKey>,
        }
        let helper = Helper::deserialize(deserializer).map_err(|e| {
            serde::de::Error::custom(format!(
                "Failed while parsing [template_distribution_config] section: {e}"
            ))
        })?;

        Ok(PlebLotteryTemplateDistributionClientConfig {
            auth_pk: helper.auth_pk,
            server_addr: helper.server_addr,
            mining_server_config: None,
        })
    }
}

impl From<PlebLotteryTemplateDistributionClientConfig>
    for Sv2ClientServiceConfig
{
    fn from(config: PlebLotteryTemplateDistributionClientConfig) -> Self {
        Sv2ClientServiceConfig {
            min_supported_version: 2,
            max_supported_version: 2,
            endpoint_host: Some(config.server_addr.ip().to_string()),
            endpoint_port: Some(config.server_addr.port()),
            vendor: None,
            hardware_version: None,
            device_id: None,
            firmware: None,
            mining_config: None,
            job_declaration_config: None,
            template_distribution_config: Some(
                Sv2ClientServiceTemplateDistributionConfig {
                    server_addr: config.server_addr,
                    auth_pk: config.auth_pk,
                    coinbase_output_constraints: config
                        .mining_server_config
                        .unwrap()
                        .split_aware_constraints(),
                    // TDP defines no SetupConnection flags (unlike mining):
                    // a spec-compliant TP (rbitcoin) rejects any set bit
                    // with unsupported-feature-flags. Must be 0.
                    setup_connection_flags: 0,
                },
            ),
        }
    }
}

// =====================
// PlebLotteryWebConfig
// =====================
#[derive(Clone, Deserialize, Debug)]
pub struct PlebLotteryWebConfig {
    pub listening_port: u16,
}

// =====================
// Tests
// =====================
#[cfg(test)]
mod tests {
    use super::*;

    fn dummy_pub_key() -> Secp256k1PublicKey {
        Secp256k1PublicKey::from_str(
            "9bDuixKmZqAJnrmP746n8zU1wyAQRrus7th9dxnkPg6RzQvCnan",
        )
        .unwrap()
    }

    fn dummy_priv_key() -> Secp256k1SecretKey {
        Secp256k1SecretKey::from_str(
            "zmBEmPhqo3A92FkiLVvyCz6htc3e53ph3ZbD4ASqGaLjwnFLi",
        )
        .unwrap()
    }

    fn make_config(address: &str) -> PlebLotteryMiningServerConfig {
        let address: Address =
            Address::from_str(address).unwrap().assume_checked();
        PlebLotteryMiningServerConfig {
            listening_port: 8332,
            pub_key: dummy_pub_key(),
            priv_key: dummy_priv_key(),
            cert_validity: 3600,
            inactivity_limit: 300,
            coinbase_output_script: address.script_pubkey(),
            coinbase_tag: "test".to_string(),
            share_batch_size: 10,
            expected_shares_per_minute: 1.0,
            bitcoin_network: None,
        }
    }

    // Parses a [mining_server_config] TOML body through the real Deserialize
    // impl, so the network validation is exercised end to end. An empty
    // address string omits the coinbase_output_address line.
    fn parse_mining_config(
        address: &str,
        network: Option<&str>,
    ) -> Result<PlebLotteryMiningServerConfig, toml::de::Error> {
        let network_line = network
            .map(|n| format!("network = \"{n}\"\n"))
            .unwrap_or_default();
        let address_line = if address.is_empty() {
            String::new()
        } else {
            format!("coinbase_output_address = \"{address}\"\n")
        };
        let body = format!(
            "listening_port = 3333\n\
             pub_key = \"9auqWEzQDVyd2oe1JVGFLMLHZtCo2FFqZwtKA5gd9xbuEu7PH72\"\n\
             priv_key = \"mkDLTBBRxdBv998612qipDYoTK3YUrqLe8uWw7gu3iXbSrn2n\"\n\
             cert_validity = 3600\n\
             inactivity_limit = 3600\n\
             {address_line}\
             {network_line}\
             coinbase_tag = \"test\"\n\
             share_batch_size = 10\n\
             expected_shares_per_minute = 1.0\n"
        );
        toml::from_str(&body)
    }

    #[test]
    fn test_regtest_omitted_address_uses_test_vector_default() {
        let config = parse_mining_config("", Some("regtest")).unwrap();
        assert_eq!(
            config.coinbase_output_script,
            crate::regtest::default_payout_address().script_pubkey()
        );
        assert_eq!(config.bitcoin_network, Some(Network::Regtest));
    }

    #[test]
    fn test_mainnet_omitted_address_is_an_error() {
        assert!(parse_mining_config("", Some("main")).is_err());
        assert!(parse_mining_config("", None).is_err());
    }

    #[test]
    fn test_coinbase_script_various_types() {
        let cases = vec![
            // (address, expected script prefix, description)
            (
                "1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa", // P2PKH
                "76a9",
                "Mainnet P2PKH",
            ),
            (
                "3J98t1WpEZ73CNmQviecrnyiWrnqRhWNLy", // P2SH
                "a914",
                "Mainnet P2SH",
            ),
            (
                "bc1qryhgpmfv03qjhhp2dj8nw8g4ewg08jzmgy3cyx", // P2WPKH
                "0014",
                "Mainnet P2WPKH",
            ),
            (
                "bc1p2m7q0yn78rjqh200dz0kut5xcxdnfxk4wcsau7zydnrv9ns875eq37vmkz", // Taproot
                "5120",
                "Mainnet Taproot",
            ),
            (
                "mipcBbFg9gMiCh81Kj8tqqdgoZub1ZJRfn", // P2PKH
                "76a9",
                "Testnet P2PKH",
            ),
            (
                "2N2JD6wb56AfK4tfmM6PwdVmoYk2dCKf4Br", // P2SH
                "a914",
                "Testnet P2SH",
            ),
            (
                "tb1qw8rnkgnk7s48h6w5c0mg7we7gvzykeyp2sze82", // P2WPKH
                "0014",
                "Testnet P2WPKH",
            ),
            (
                "tb1pktwvz28qttg8k6r9wkzrp75lek4tnl6qn9wezfz3l8nhy57q886qf9azpd", // Taproot
                "5120",
                "Testnet Taproot",
            ),
            (
                "bcrt1q2nfxmhd4n3c8834pj72xagvyr9gl57n5r94fsl", // Regtest P2WPKH
                "0014",
                "Regtest P2WPKH",
            ),
        ];

        for (address, expected_prefix, description) in cases {
            let config: PlebLotteryMiningServerConfig = make_config(address);
            let script = config.coinbase_output_script.clone();
            let hex = script.to_hex_string();
            assert!(
                hex.starts_with(expected_prefix),
                "Failed: {}, script: {}",
                description,
                hex
            );
        }
    }
    #[test]
    fn test_coinbase_script_invalid_address_error() {
        let result = std::panic::catch_unwind(|| {
            make_config("this_is_not_a_valid_address")
        });
        assert!(result.is_err(), "Expected panic for invalid address");
    }

    #[test]
    fn test_network_validation_accepts_matching_addresses() {
        // Every network with a correctly-typed coinbase address parses, and
        // the declared network is recorded on the config.
        let cases = vec![
            (
                "bcrt1q2nfxmhd4n3c8834pj72xagvyr9gl57n5r94fsl",
                "regtest",
                Network::Regtest,
            ),
            (
                "bc1qryhgpmfv03qjhhp2dj8nw8g4ewg08jzmgy3cyx",
                "main",
                Network::Bitcoin,
            ),
            (
                "1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa",
                "bitcoin",
                Network::Bitcoin,
            ),
            // testnet / testnet4 / signet share address formats (tb1, m..., 2...).
            (
                "tb1qw8rnkgnk7s48h6w5c0mg7we7gvzykeyp2sze82",
                "test",
                Network::Testnet,
            ),
            (
                "tb1qw8rnkgnk7s48h6w5c0mg7we7gvzykeyp2sze82",
                "testnet4",
                Network::Testnet4,
            ),
            (
                "tb1qw8rnkgnk7s48h6w5c0mg7we7gvzykeyp2sze82",
                "signet",
                Network::Signet,
            ),
            (
                "mipcBbFg9gMiCh81Kj8tqqdgoZub1ZJRfn",
                "signet",
                Network::Signet,
            ),
        ];
        for (address, network, expected) in cases {
            let config = parse_mining_config(address, Some(network))
                .unwrap_or_else(|e| {
                    panic!("{address} on {network} should parse: {e}")
                });
            assert_eq!(
                config.bitcoin_network,
                Some(expected),
                "{address} on {network}"
            );
        }
    }

    #[test]
    fn test_network_validation_rejects_mismatched_addresses() {
        // A mainnet or testnet address must not load for a regtest pool and
        // vice versa — that misconfiguration would pay rewards to a script
        // nobody controls on the node's chain.
        let cases = vec![
            ("tb1qw8rnkgnk7s48h6w5c0mg7we7gvzykeyp2sze82", "regtest"),
            ("bc1qryhgpmfv03qjhhp2dj8nw8g4ewg08jzmgy3cyx", "regtest"),
            ("bcrt1q2nfxmhd4n3c8834pj72xagvyr9gl57n5r94fsl", "test"),
            ("bcrt1q2nfxmhd4n3c8834pj72xagvyr9gl57n5r94fsl", "main"),
            ("tb1qw8rnkgnk7s48h6w5c0mg7we7gvzykeyp2sze82", "main"),
        ];
        for (address, network) in cases {
            assert!(
                parse_mining_config(address, Some(network)).is_err(),
                "{address} on {network} should be rejected"
            );
        }
    }

    #[test]
    fn test_network_field_optional_and_names() {
        // No network declared: any address loads, network stays None.
        let config = parse_mining_config(
            "tb1qw8rnkgnk7s48h6w5c0mg7we7gvzykeyp2sze82",
            None,
        )
        .expect("address without network should parse");
        assert_eq!(config.bitcoin_network, None);

        // Unknown network names are rejected.
        assert!(parse_mining_config(
            "tb1qw8rnkgnk7s48h6w5c0mg7we7gvzykeyp2sze82",
            Some("venus")
        )
        .is_err());

        // parse_bitcoin_network accepts both bitcoin-cli and crate names.
        assert_eq!(parse_bitcoin_network("main"), Some(Network::Bitcoin));
        assert_eq!(parse_bitcoin_network("test"), Some(Network::Testnet));
        assert_eq!(parse_bitcoin_network("testnet4"), Some(Network::Testnet4));
        assert_eq!(parse_bitcoin_network("signet"), Some(Network::Signet));
        assert_eq!(parse_bitcoin_network("regtest"), Some(Network::Regtest));
        assert_eq!(parse_bitcoin_network("bitcoin"), Some(Network::Bitcoin));
        assert_eq!(parse_bitcoin_network("testnet"), Some(Network::Testnet));
        assert_eq!(parse_bitcoin_network("dogecoin"), None);
    }
    #[test]
    fn test_calculate_coinbase_output_constraints() {
        // P2PKH address
        let config = make_config("1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa");
        let (size, sigops) = config.calculate_coinbase_output_constraints();
        assert_eq!(size, 34);
        assert_eq!(sigops, 4);

        // P2SH address
        let config = make_config("3J98t1WpEZ73CNmQviecrnyiWrnqRhWNLy");
        let (size, sigops) = config.calculate_coinbase_output_constraints();
        assert_eq!(size, 32);
        assert_eq!(sigops, 0);

        // P2WPKH address
        let config = make_config("bc1qryhgpmfv03qjhhp2dj8nw8g4ewg08jzmgy3cyx");
        let (size, sigops) = config.calculate_coinbase_output_constraints();
        assert_eq!(size, 31);
        assert_eq!(sigops, 0);

        // Taproot address
        let config = make_config(
            "bc1p2m7q0yn78rjqh200dz0kut5xcxdnfxk4wcsau7zydnrv9ns875eq37vmkz",
        );
        let (size, sigops) = config.calculate_coinbase_output_constraints();
        assert_eq!(size, 43);
        assert_eq!(sigops, 0);
    }
}
