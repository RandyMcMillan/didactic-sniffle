//! Chain bootstrap and wallet management: the rbitcoin chain node, the
//! Core wallet sidecar, the --gui Qt node, the --tx-spam filler, the
//! reward-account wallets, and the consensus-driven coinbase split.
//!
//! Extracted from `gnostr-pool-orchestrator`. Network/RPC settings are
//! explicit on every node's argv (overriding any `--conf` file) so every
//! checkout on every machine runs the nodes identically; the chain, ports
//! and auth never drift. The datadir and the IPFS runtime home are caller
//! parameters — the orchestrator passes its `datadir()` and `ipfs_home()`.

use crate::child_reaper::track;
use crate::util;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// Node network/RPC settings — explicit on argv (winning over any `--conf`)
/// so every checkout on every machine runs the node identically; the chain,
/// ports and auth never drift.
pub const RPC_USER: &str = "pleb";
pub const RPC_PASSWORD: &str = "pleb";
pub const P2P_PORT: u16 = 18444;
pub const RPC_PORT: u16 = 18443;
pub const FALLBACK_FEE: &str = "0.00001";
/// The --gui Qt node runs on its own datadir/RPC port (the main node keeps
/// RPC_PORT), so both can be up at once.
pub const QT_RPC_PORT: u16 = 18543;
pub const QT_P2P_PORT: u16 = 18445;
/// Headless wallet sidecar: the in-tree Core bitcoind from `make core`,
/// holding the test-vector HD wallet so fill_mempool / --tx-spam can sign.
/// Its own datadir and ports, so it runs next to rbitcoin (chain) and Qt.
pub const WALLET_RPC_PORT: u16 = 18643;
pub const WALLET_P2P_PORT: u16 = 18646;

/// SV2 Template Provider listen address served by the rbitcoin node;
/// pleblottery's committed config.toml already points here.
pub const SV2_TP_ADDR: &str = "127.0.0.1:8442";

/// Pool payout and maturity-bootstrap address on regtest: the deterministic
/// BIP39 test-vector wallet (m/44'/1'/0'/0/0) — pleblottery's
/// `default_payout_address()` (src/regtest.rs) derives this exact string,
/// pinned by its unit test. Public keys; never real funds.
pub const REGTEST_PAYOUT_ADDR: &str =
    "bcrt1qz754rp9kk9vdewx4wm7pstvm0u2rwlgy6276fh";

/// Pool payout address on the BIP95 testnet5 draft: the SAME committed
/// BIP39 test-vector receive key as [`REGTEST_PAYOUT_ADDR`] with the testnet
/// bech32 hrp (`tb1q…`), so the coins are never lost — the account xprv
/// (`HD_ACCOUNT_XPRV`) spends both. Pinned by pleblottery's
/// `default_payout_address_testnet5` unit test.
pub const TESTNET5_PAYOUT_ADDR: &str =
    "tb1qz754rp9kk9vdewx4wm7pstvm0u2rwlgycr8h77";

/// Pool payout address on custom signet: signet uses the testnet bech32
/// hrp (`tb1q…`), so the SAME committed BIP39 test-vector receive key as
/// [`TESTNET5_PAYOUT_ADDR`] spends it — the account xprv
/// (`HD_ACCOUNT_XPRV`) covers both. Never real funds.
pub const SIGNET_PAYOUT_ADDR: &str = TESTNET5_PAYOUT_ADDR;

/// Default signet challenge: the OFFICIAL signet multisig from Bitcoin
/// Core's chainparams (`SigNetParams`, the no-`-signetchallenge`
/// branch) — 1-of-2 CHECKMULTISIG. This is what `--chain signet` joins
/// by default: the real signet, with the real block signer. The hex
/// below is transcribed from `src/kernel/chainparams.cpp` in the
/// in-tree Core checkouts (testnet5/, rbitcoin/third_party/bitcoin/);
/// the test `signet_default_challenge_matches_core_source` re-reads
/// that file and fails on any drift. Pass `--signetchallenge 51`
/// (OP_TRUE) for the private mintable signet the pool produces itself.
pub const SIGNET_CHALLENGE_DEFAULT: &str = "512103ad5e0edad18cb1f0fc0d28a3d4f1f3e445640337489abb10404f2d1e086be430210359ef5021964fe22d6f8e05b2463c9540ce96883fe3b278760f048f5189f2e6c452ae";

/// The private-signet preset: the trivially-true script `OP_TRUE`
/// (0x51). Anyone's block satisfies it, which is exactly what a private
/// test signet wants — real consensus validation and block-production
/// rules, zero ceremony; the pool's `--signet-block-time` minter can
/// produce these blocks itself (it holds no official-signet signer
/// keys, so it CANNOT mint against [`SIGNET_CHALLENGE_DEFAULT`]).
pub const SIGNET_CHALLENGE_OP_TRUE: &str = "51";

/// Clap validator for --signetchallenge: non-empty, even-length hex.
pub fn valid_signet_challenge(s: &str) -> Result<String, String> {
    if s.is_empty() || s.len() % 2 != 0 {
        return Err("signet challenge must be non-empty even-length hex".into());
    }
    if !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("signet challenge must be hex".into());
    }
    Ok(s.to_string())
}

/// Chain the cluster boots on: the local regtest, the BIP95 testnet5
/// draft whose rules rbitcoin now validates end to end, or signet —
/// the OFFICIAL signet by default (Core's chainparams challenge), or
/// a custom private signet via --signetchallenge (OP_TRUE, 51, is the
/// mintable preset: the pool produces those blocks itself).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChainNet {
    Regtest,
    Testnet5,
    Signet,
}

impl ChainNet {
    /// rbitcoin-node `--network` value.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Regtest => "regtest",
            Self::Testnet5 => "testnet5",
            Self::Signet => "signet",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "regtest" => Some(Self::Regtest),
            "testnet5" => Some(Self::Testnet5),
            "signet" => Some(Self::Signet),
            _ => None,
        }
    }

    /// The network's default p2p port, which rbitcoin-node binds when no
    /// `-port` is passed. The RPC port is an explicit local choice and stays
    /// [`RPC_PORT`] on every network.
    pub fn p2p_port(self) -> u16 {
        match self {
            Self::Regtest => P2P_PORT,
            Self::Testnet5 => 18353,
            Self::Signet => 38333,
        }
    }

    /// Deterministic reward address for bootstrap/kick mining.
    pub fn payout_addr(self) -> &'static str {
        match self {
            Self::Regtest => REGTEST_PAYOUT_ADDR,
            Self::Testnet5 => TESTNET5_PAYOUT_ADDR,
            Self::Signet => SIGNET_PAYOUT_ADDR,
        }
    }

    /// The Bitcoin-network identity for address validation.
    fn bitcoin_network(self) -> bitcoin::Network {
        match self {
            Self::Regtest => bitcoin::Network::Regtest,
            Self::Testnet5 => bitcoin::Network::Testnet,
            Self::Signet => bitcoin::Network::Signet,
        }
    }

    /// Validate an operator-supplied payout address for `net` — the
    /// mainnet-readiness seam (the design destination: mainnet mining
    /// with operator-supplied payout config, never a committed key; the
    /// test-vector key is PUBLIC, so real coins to it are spendable by
    /// anyone). Defaults stay `ChainNet::payout_addr`; an override must
    /// parse and match the chain's network — the machine-checked basis is
    /// the GnostrAddress separation theorems (bc1/tb1/bcrt1 can never
    /// collide).
    pub fn validated_payout_addr(
        addr: &str,
        net: ChainNet,
    ) -> Result<String, String> {
        use std::str::FromStr;
        let parsed = bitcoin::Address::from_str(addr)
            .map_err(|e| format!("payout address does not parse: {e}"))?;
        parsed
            .require_network(net.bitcoin_network())
            .map(|a| a.to_string())
            .map_err(|e| {
                format!("payout address does not match {}: {e}", net.as_str())
            })
    }

    /// Only regtest bootstraps its own chain (the maturity pad below
    /// height 101). Testnet5 is mined for real or not at all; custom
    /// signet mints via `--signet-block-time` when the operator asks.
    pub fn bootstrap(self) -> bool {
        matches!(self, Self::Regtest)
    }
}

/// Full rbitcoin-node argv: the optional operator conf (`--conf`), the
/// network selector plus listeners, cookie and SV2 template-provider
/// keyfile. rbitcoin merges the conf first and applies CLI flags after
/// it, so network, datadir, ports and auth stay explicit on the command
/// line and always win — the node can never boot onto the wrong chain.
/// Extracted so the launch shape is unit-testable without a node.
fn rbitcoin_node_argv(
    net: ChainNet,
    data: &Path,
    signet_block_time: u16,
    private_pool: bool,
    addnode: Option<String>,
    listen: Option<String>,
    challenge: &str,
    mempool_mb: u32,
    log_level: Option<&str>,
    conf: Option<&Path>,
) -> Vec<String> {
    let mut argv: Vec<String> = Vec::new();
    if let Some(conf) = conf {
        argv.push("--conf".into());
        argv.push(conf.to_string_lossy().into_owned());
    }
    argv.extend(network_argv(net, signet_block_time, challenge));
    // The node's own sync detail (headers chunks, ibd accepted counts,
    // per-peer lines) lands in rbitcoin-node.log; follow the
    // orchestrator's verbosity so --logging debug/trace shows it there.
    if let Some(level) = log_level {
        argv.push("--log-level".into());
        argv.push(level.into());
    }
    argv.extend([
        "--datadir".into(),
        data.to_string_lossy().into_owned(),
        "--rpc-listen".into(),
        format!("127.0.0.1:{RPC_PORT}"),
        "--rpc-cookie-file".into(),
        data.join("rpc.cookie").to_string_lossy().into_owned(),
        "--sv2-tp-listen".into(),
        SV2_TP_ADDR.into(),
        "--sv2-tp-authority-sec-file".into(),
        data.join("sv2-authority.key")
            .to_string_lossy()
            .into_owned(),
        // Headroom for the demo traffic the pool then mines; N × 1e6
        // weight units, not MiB.
        "--mempool-size-mb".into(),
        mempool_mb.to_string(),
    ]);
    // BIP14 identity: every node we launch marks the pool and its
    // chain in the subversion — the first thing a peer sees in the
    // version handshake. rbitcoin presents a bare default unless
    // --ua-comment is passed (an operator --conf need not set it).
    argv.push("--ua-comment=gnostr-pool".into());
    argv.push(format!("--ua-comment={}", net.as_str()));
    // Testnet5 ships no seeds (BIP95 draft): the call site defaults
    // this to the public seed from the in-tree example conf — the
    // local sidecar can never be the source (it launches -listen=0
    // and v2transport=0, and rbitcoin's IBD syncs only from OUTBOUND
    // v2 peers). rbitcoin's conf key is `connect` (repeatable
    // outbound dial target).
    if let Some(peers) = addnode {
        // Comma-separated lists fan out: rbitcoin's --connect is
        // repeatable (one address per flag; it does no comma parsing
        // of its own), so GNOSTR_CHAIN_ADDNODE=a,b,c becomes one
        // --connect per trimmed non-empty entry — the MM topology
        // where a joiner peers with several LAN chain nodes at once.
        for peer in peers.split(',').map(str::trim).filter(|p| !p.is_empty()) {
            argv.push(format!("--connect={peer}"));
        }
    }
    // rbitcoin binds loopback when --listen is omitted; a cluster
    // that wants REMOTE chain peers (the MM battery's private-signet
    // leg: seed-isolated chain nodes peer with the source machine)
    // sets GNOSTR_CHAIN_LISTEN (e.g. 0.0.0.0) to open the p2p port to
    // the LAN. Demo chains only — never a mainnet datadir.
    if let Some(addr) = listen {
        let addr = addr.trim();
        if !addr.is_empty() {
            // rbitcoin wants host:port; a bare IP gets the chain's
            // p2p port (0.0.0.0 alone died at startup with 'invalid
            // socket address syntax', 2026-12-11).
            if addr.contains(':') {
                argv.push(format!("--listen={addr}"));
            } else {
                argv.push(format!("--listen={addr}:{}", net.p2p_port()));
            }
        }
    }
    if net.is_global_signet(challenge) {
        // Pull the public chain from the LOCAL sidecar: rbitcoin only
        // syncs from OUTBOUND peers, and the sidecar's -addnode dials
        // IN — so without this its IBD crawled public seeds at ~970
        // blocks/hour while a fully-synced Core sat peered next to it.
        // Measured on a scratch pair: --connect to the local Core
        // synced 500 blocks in ~5s (~100 blk/s, validation-bound) —
        // the full signet lands in under an hour instead of days.
        // Global only: on a custom signet rbitcoin is the SOURCE and
        // the sidecar peers to it, so a reverse connect would be
        // circular.
        argv.push(format!("--connect=127.0.0.1:{WALLET_P2P_PORT}"));
    }
    if net.is_custom_signet(challenge) || private_pool {
        // Isolation is TOPOLOGY, not a node patch (the fork's
        // --mempool-local-only is dead): rbitcoin's dns_seeds() keys
        // on the network enum alone, so a custom-challenge node would
        // dial the OFFICIAL signet seeds — same message start, the
        // handshake succeeds, and official headers/txs leak into the
        // private chain (Core's own custom-challenge branch ships no
        // seeds for the same reason). With no outbound dialing, the
        // only peers are our isolated sidecar/Qt: nothing foreign
        // relays in, and local txs are announced only to our own
        // nodes. That is the private pool's whole mempool-isolation
        // story — zero rbitcoin modification.
        argv.push("--no-seeds".into());
    }
    // Zero-fee admission: the pool MINES its own anchors, and a miner
    // may include zero-fee transactions (they never relay, so only the
    // block-finder can). rbitcoin's floor of 0 admits any non-negative
    // fee (meets_min_relay_fee_at).
    argv.push("--min-relay-tx-fee".into());
    argv.push("0".into());
    argv
}

/// Core-shaped node argv (wallet sidecar and Qt node share it): same
/// test-vector wallet policy, never mining. Peering is mode-aware
/// (docs/SIGNET_MODES.md): isolated local chains (regtest, testnet5,
/// custom signet) peer ONLY with the chain node (`-connect=` is
/// restricted — `-addnode=` would also sync the public signet, which
/// out-works a private chain and leaves the wallet rescanned against
/// the wrong blocks), while the GLOBAL signet peers publicly via Core's
/// built-in seeds with the chain node as an additive `-addnode=`.
/// `listen` differs (sidecar off, Qt on) and the ports/datadir are the
/// caller's. Extracted so the launch shape is unit-testable without a
/// node.
fn core_node_argv(
    net: ChainNet,
    datadir: &Path,
    listen: bool,
    p2p_port: u16,
    rpc_port: u16,
    challenge: &str,
    mempool_mb: u32,
    log_level: Option<&str>,
) -> Vec<String> {
    let mut v = vec![
        format!("-chain={}", net.as_str()),
        "-server=1".into(),
        format!("-listen={}", u8::from(listen)),
        format!("-datadir={}", datadir.display()),
        format!("-rpcuser={RPC_USER}"),
        format!("-rpcpassword={RPC_PASSWORD}"),
        format!("-fallbackfee={FALLBACK_FEE}"),
        // Headroom for the demo traffic, same policy as
        // rbitcoin-node's --mempool-size-mb.
        format!("-maxmempool={mempool_mb}"),
        // Zero-fee admission, same policy as rbitcoin-node above: the
        // wallet/Qt nodes take the pool's zero-fee anchors through
        // sendrawtransaction.
        "-minrelaytxfee=0".into(),
        // The coinjoin memo section (jobs::memo) pushes the anchor's
        // OP_RETURN well past the 83-byte default datacarrier — the
        // sidecar's mempool would refuse the join as nonstandard at
        // submit time. Headroom for a full mixed round; admissible
        // because the pool mines its own blocks.
        "-datacarriersize=4096".into(),
        // BIP14 identity, same marker as rbitcoin-node's --ua-comment.
        "-uacomment=gnostr-pool".into(),
        format!("-port={p2p_port}"),
        format!("-rpcport={rpc_port}"),
    ];
    // Follow the orchestrator's verbosity (parameter, not a global):
    // -debug=net shows the actual getheaders/headers/block p2p traffic
    // — the sync-verification view — and -loglevel raises the default
    // categories. Noisy by design while functionality is verified.
    if let Some(level) = log_level {
        v.push("-debug=net".into());
        v.push(format!("-loglevel={level}"));
    }
    if net.is_global_signet(challenge) {
        // Global signet (docs/SIGNET_MODES.md): peer with the public
        // network via Core's built-in signet seeds; the local chain
        // node is an ADDITIVE peer — -connect would cut this node off
        // from the public peers and the chain would never sync.
        v.push(format!("-addnode=127.0.0.1:{}", net.p2p_port()));
    } else {
        // Isolated local chains (regtest, testnet5, custom signet):
        // peer ONLY with the chain node (-connect is restricted) —
        // -addnode would also sync the public network, which out-works
        // a private chain and leaves the wallet rescanned against the
        // wrong blocks.
        v.push(format!("-connect=127.0.0.1:{}", net.p2p_port()));
    }
    if net.is_custom_signet(challenge) {
        // Without this the node keeps the OFFICIAL signet challenge
        // and rejects every private block the bridge submits. Core
        // takes this one in = form only: a space-separated value dies
        // with "Command line contains unexpected token" — unlike
        // rbitcoin's space-separated --signet-challenge.
        //
        // The GLOBAL signet must NOT carry this flag, not even with
        // the default value spelled out: Core's SigNetParams only
        // populates vSeeds/vFixedSeeds in the no-override branch
        // (`if (!options.challenge)`), so an explicit
        // -signetchallenge=<default> boots a peerless node — DNS
        // seeding runs with an empty seed list ("0 addresses found
        // from DNS seeds") and 0 fixed seeds are added. Omitting the
        // flag IS the global signet.
        v.push(format!("-signetchallenge={challenge}"));
    }
    v
}

/// Network-dependent rbitcoin-node argv: the chain selector plus, for
/// custom signet, the challenge and optional auto-mint interval.
/// Extracted so the signet wiring is unit-testable without a node.
fn network_argv(
    net: ChainNet,
    signet_block_time: u16,
    challenge: &str,
) -> Vec<String> {
    let mut v = vec!["--network".into(), net.as_str().into()];
    if net == ChainNet::Signet {
        v.push("--signet-challenge".into());
        v.push(challenge.into());
        if signet_block_time > 0 {
            v.push("--signet-block-time".into());
            v.push(signet_block_time.to_string());
        }
    }
    v
}

/// The default data subdirectory for a network: the chain name, except
/// custom signet which namespaces one level deeper by challenge
/// fingerprint — the same per-challenge isolation Bitcoin Core uses for
/// `-signetchallenge` data dirs, so two custom signets never share a
/// store even if both are "signet".
pub fn chain_subdir(net: ChainNet, challenge: &str) -> String {
    match net {
        ChainNet::Regtest => "regtest".into(),
        ChainNet::Testnet5 => "testnet5".into(),
        ChainNet::Signet => {
            format!("signet/{}", signet_challenge_fingerprint(challenge))
        }
    }
}

/// The `-datadir` for a Core-shaped node (wallet sidecar, Qt). Core
/// appends its chain subdir (`signet/`) to `-datadir` itself, and —
/// checked in the in-tree Core source — does NOT namespace by
/// challenge, so a second custom signet would reuse the same chain
/// state. gnostr-pool applies the same `<base>/signet/<fingerprint>`
/// rule it uses for its own datadir whenever the challenge is not
/// Core's default. The official signet, regtest and testnet5 keep the
/// plain base.
fn core_datadir(base: &Path, net: ChainNet, challenge: &str) -> PathBuf {
    if net.is_custom_signet(challenge) {
        base.join("signet")
            .join(signet_challenge_fingerprint(challenge))
    } else {
        base.to_path_buf()
    }
}

impl ChainNet {
    /// The signet network mode (docs/SIGNET_MODES.md): the official
    /// challenge joins the real public signet (Global); any other
    /// challenge is the isolated, pool-mintable private signet
    /// (Custom). Every other chain is neither.
    pub fn is_global_signet(self, challenge: &str) -> bool {
        self == ChainNet::Signet && challenge == SIGNET_CHALLENGE_DEFAULT
    }

    pub fn is_custom_signet(self, challenge: &str) -> bool {
        self == ChainNet::Signet && challenge != SIGNET_CHALLENGE_DEFAULT
    }

    /// Whether rbitcoin can mint blocks on this network itself: regtest,
    /// or the OP_TRUE custom signet (the keyless challenge). These are the
    /// chains the pool bootstraps with a kick block.
    pub fn pool_mintable(self, challenge: &str) -> bool {
        self.bootstrap()
            || (self == ChainNet::Signet
                && challenge == SIGNET_CHALLENGE_OP_TRUE)
    }

    /// The mesh namespace scope for this chain configuration: a custom
    /// signet scopes by its challenge fingerprint so a global and a
    /// custom signet demo never share topics; every other chain keeps
    /// its plain name. Only the mesh scope changes — the chain the
    /// nodes run stays `signet`.
    pub fn mesh_scope(self, challenge: &str) -> String {
        if self.is_custom_signet(challenge) {
            let fp = signet_challenge_fingerprint(challenge);
            format!("signet-{}", &fp[..8])
        } else {
            self.as_str().to_string()
        }
    }
}

/// Full SHA-256 of the signet challenge script bytes, hex-encoded —
/// the fingerprint a custom-signet datadir is namespaced by. Distinct
/// challenges (OP_TRUE test signet, a real multisig signet, …) get
/// distinct stores; same challenge, same store, on every machine.
pub fn signet_challenge_fingerprint(challenge: &str) -> String {
    let bytes = hex_decode(challenge)
        .unwrap_or_else(|| panic!("invalid signet challenge hex: {challenge}"));
    fingerprint(&bytes)
}

/// Hex of the SHA-256 of `data` — the fingerprint form used for
/// challenge-keyed directories. Full digest, never truncated.
pub fn fingerprint(data: &[u8]) -> String {
    let digest = crate::jobs::crypto::sha256(data);
    let mut s = String::with_capacity(64);
    for b in digest {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

/// Minimal even-length hex decoder (the challenge is 1+ bytes; no
/// external hex dep for one call site).
fn hex_decode(hex: &str) -> Option<Vec<u8>> {
    if !hex.len().is_multiple_of(2) {
        return None;
    }
    let val = |c: u8| -> Option<u8> {
        match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            b'A'..=b'F' => Some(c - b'A' + 10),
            _ => None,
        }
    };
    let bytes = hex.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks(2) {
        out.push((val(pair[0])? << 4) | val(pair[1])?);
    }
    Some(out)
}

/// BIP39 test-vector HD account key at m/44'/1'/0' — the demo wallet that
/// owns the regtest bootstrap coinbases. Same key material as
/// examples/fill_mempool.rs and pleblottery; never real funds. NOTE:
/// pleblottery's BIP32_ROOT_XPRV does NOT derive this account (its
/// tprv8hJX… root maps elsewhere); the account-level key is authoritative —
/// pinned by FIRST_RECEIVE_PUBKEY / FIRST_LEGACY_ADDRESS.
pub const HD_ACCOUNT_XPRV: &str = "tprv8g1nJcBzrQy3NKfYUhU23uQ1fGptLiiTzrpnVCmz88NEMsjoVxFyBK6fwC89TQFrXGK18YAJKgKSdippujScJUNBZgtJR1T7Xh9grNZa8F2";

/// Last height with a nonzero regtest subsidy (halving every 150 blocks;
/// 50 BTC >> 33 == 0).
pub const LAST_SUBSIDY_HEIGHT: u64 = 4949;

fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

/// The orchestrator keeps the pool server log at the checkout root.
fn log_path() -> PathBuf {
    root().join("pool_server.log")
}

/// JSON-RPC against the main chain node (rbitcoin-node).
pub fn btc(args: &[&str]) -> Option<String> {
    rpc(RPC_PORT, None, args)
}

/// JSON-RPC against the wallet sidecar: node-level calls with None, wallet
/// calls with Some(name) (bitcoin-cli's -rpcwallet maps to the
/// /wallet/<name> URL prefix).
pub fn wbtc(wallet: Option<&str>, args: &[&str]) -> Option<String> {
    rpc(WALLET_RPC_PORT, wallet, args)
}

/// JSON-RPC against the --gui Qt node (only up with --gui, on its own
/// datadir/ports). Wallet calls with Some(name) map to /wallet/<name>.
pub fn qbtc(wallet: Option<&str>, args: &[&str]) -> Option<String> {
    // The Qt node is a GUI convenience — NO boot path may block long on
    // it. Its wallet lock wedges easily (an interrupted import rescan
    // convoys every later wallet call), and the 10-minute sidecar
    // import budget turned that into whole-boot stalls TWICE in one
    // session (start_coinjoin_spam's party wallets, then
    // cluster_mesh's ensure_reward_accounts — sampled parked in
    // qbtc→curl both times while the mesh never came up). 30s is
    // generous for any healthy Qt wallet call; on timeout the callers'
    // existing warning paths degrade the GUI copies and boot goes on.
    rpc_t(QT_RPC_PORT, wallet, args, 30)
}

/// JSON-RPC against a Core-shaped node on `port`. Speaks Core's HTTP Basic
/// shape, which rbitcoin accepts via --rpc-cookie-file. Args follow
/// bitcoin-cli conventions: each param is parsed as JSON when possible
/// ("101", "true"), otherwise passed as a string. Returns the unwrapped
/// `result` (strings unquoted), like bitcoin-cli's stdout.
pub fn rpc(port: u16, wallet: Option<&str>, args: &[&str]) -> Option<String> {
    // The long pole is importdescriptors on a fresh sidecar wallet —
    // timestamp 0 rescans the whole chain (signet: ~300k blocks) while
    // bitcoind holds the wallet lock and answers no other wallet RPC.
    // 10 minutes is generous for that rescan; on timeout curl exits 28,
    // the call returns None, and the caller's warning path keeps boot
    // going.
    rpc_t(port, wallet, args, 600)
}

/// [`rpc`] with an explicit curl timeout: probe-style callers (the
/// coinjoin party-wallet setup against the Qt node) must NOT inherit
/// the 10-minute import budget — a Qt whose wallet lock is wedged (an
/// interrupted import rescanning) otherwise stalls the whole boot: the
/// stack sample showed orchestrator::run parked in
/// start_coinjoin_spam → qbtc → curl for minutes while the mesh never
/// came up.
pub fn rpc_t(
    port: u16,
    wallet: Option<&str>,
    args: &[&str],
    max_secs: u32,
) -> Option<String> {
    let params: Vec<serde_json::Value> = args[1..]
        .iter()
        .map(|a| {
            serde_json::from_str(a)
                .unwrap_or_else(|_| serde_json::Value::String(a.to_string()))
        })
        .collect();
    let body = serde_json::json!({
        "jsonrpc": "1.0",
        "id": "gnostr-pool",
        "method": args[0],
        "params": params,
    });
    let userpass = format!("{RPC_USER}:{RPC_PASSWORD}");
    let path = match wallet {
        Some(w) => format!("/wallet/{w}"),
        None => "/".to_string(),
    };
    let url = format!("http://127.0.0.1:{port}{path}");
    let out = util::run(
        "curl",
        &[
            "-sf",
            "-m",
            &max_secs.to_string(),
            "-u",
            &userpass,
            "--data-binary",
            &body.to_string(),
            "-H",
            "content-type: application/json",
            &url,
        ],
    )?;
    let v: serde_json::Value = serde_json::from_str(&out).ok()?;
    if !v["error"].is_null() {
        return None;
    }
    match &v["result"] {
        serde_json::Value::String(s) => Some(s.clone()),
        other => Some(other.to_string()),
    }
}

/// [`rpc_t`] that keeps the node's error message: Err carries the
/// JSON-RPC error text (Core's refusal reason — "txn-mempool-
/// conflict", "nonstandard", …) or the transport failure. The `-f`
/// curl flag is dropped on purpose: Core answers RPC errors with
/// HTTP 500 plus a JSON body, and `-f` throws the body away — that
/// is how a rejected submission used to become the opaque "RPC
/// error or rejected".
pub fn rpc_verbose(
    port: u16,
    wallet: Option<&str>,
    args: &[&str],
    max_secs: u32,
) -> Result<String, String> {
    let params: Vec<serde_json::Value> = args[1..]
        .iter()
        .map(|a| {
            serde_json::from_str(a)
                .unwrap_or_else(|_| serde_json::Value::String(a.to_string()))
        })
        .collect();
    let body = serde_json::json!({
        "jsonrpc": "1.0",
        "id": "gnostr-pool",
        "method": args[0],
        "params": params,
    });
    let userpass = format!("{RPC_USER}:{RPC_PASSWORD}");
    let path = match wallet {
        Some(w) => format!("/wallet/{w}"),
        None => "/".to_string(),
    };
    let url = format!("http://127.0.0.1:{port}{path}");
    let out = util::run(
        "curl",
        &[
            "-s",
            "-m",
            &max_secs.to_string(),
            "-u",
            &userpass,
            "--data-binary",
            &body.to_string(),
            "-H",
            "content-type: application/json",
            &url,
        ],
    )
    .ok_or_else(|| format!("curl to :{port} failed (transport)"))?;
    let v: serde_json::Value = serde_json::from_str(&out)
        .map_err(|e| format!("non-JSON from :{port}: {e}"))?;
    if !v["error"].is_null() {
        return Err(v["error"]["message"]
            .as_str()
            .map(String::from)
            .unwrap_or_else(|| v["error"].to_string()));
    }
    match &v["result"] {
        serde_json::Value::String(s) => Ok(s.clone()),
        other => Ok(other.to_string()),
    }
}

/// Map a JSON-RPC batch response body onto per-call results in REQUEST
/// order, matched by id (the spec does not promise response order). A
/// call that answered an error maps to None; a malformed body maps the
/// whole batch to None. Pure for testing.
fn batch_results(body: &str, n: usize) -> Option<Vec<Option<String>>> {
    let v: serde_json::Value = serde_json::from_str(body).ok()?;
    let arr = v.as_array()?;
    let mut results: Vec<Option<String>> = vec![None; n];
    for item in arr {
        let id = usize::try_from(item["id"].as_u64()?).ok()?;
        if id >= n {
            return None;
        }
        results[id] = if item["error"].is_null() {
            match &item["result"] {
                serde_json::Value::String(s) => Some(s.clone()),
                other => Some(other.to_string()),
            }
        } else {
            None
        };
    }
    Some(results)
}

/// Batched JSON-RPC against a Core-shaped node on `port`: one HTTP
/// round trip carries every call (Core and rbitcoin both answer batch
/// arrays). Args follow the same JSON-or-string convention as [`rpc`];
/// per-call results come back in request order, an errored call as
/// None. Wallet-scoped calls stay single — the batch walks node-level
/// methods only.
pub fn rpc_batch(
    port: u16,
    calls: &[Vec<String>],
) -> Option<Vec<Option<String>>> {
    if calls.is_empty() {
        return Some(Vec::new());
    }
    let body: Vec<serde_json::Value> = calls
        .iter()
        .enumerate()
        .map(|(i, args)| {
            let params: Vec<serde_json::Value> = args[1..]
                .iter()
                .map(|a| {
                    serde_json::from_str(a).unwrap_or_else(|_| {
                        serde_json::Value::String(a.to_string())
                    })
                })
                .collect();
            serde_json::json!({
                "jsonrpc": "1.0",
                "id": i,
                "method": args[0],
                "params": params,
            })
        })
        .collect();
    let userpass = format!("{RPC_USER}:{RPC_PASSWORD}");
    let url = format!("http://127.0.0.1:{port}/");
    let out = util::run(
        "curl",
        &[
            "-sf",
            "-m",
            "600",
            "-u",
            &userpass,
            "--data-binary",
            &serde_json::Value::Array(body).to_string(),
            "-H",
            "content-type: application/json",
            &url,
        ],
    )?;
    batch_results(&out, calls.len())
}

/// (--clean, regtest only) Wipe everything a run creates so the boot that
/// follows is a fresh slate: the regtest chain + wallets, the IPFS mesh
/// repos (peer IDs change!), the TP side chains, leftover pool/miner
/// processes and the logs. Refuses to touch a node running a non-regtest
/// chain.
/// The directories a regtest --clean wipes under the wallet/Qt roots:
/// ONLY the regtest namespace (Core namespaces chain data per network
/// below the root), never the roots themselves — a synced signet or
/// testnet5 datadir shares the root and must survive a regtest reset.
/// Pure for testing.
/// The directories a --clean wipes under the wallet/Qt roots for a
/// chain configuration: ONLY that chain's namespace (Core namespaces
/// chain data per network below the root, and custom signets one level
/// deeper by full challenge fingerprint), never the roots themselves —
/// other networks' datadirs share the roots and must survive. The
/// GLOBAL signet wipes the whole signet namespace (its data lives at
/// the namespace root; custom-fingerprint subdirs are disposable
/// test chains that re-mint in seconds). Pure for testing.
fn chain_wipe_dirs(
    net: ChainNet,
    challenge: &str,
    wallet_root: &str,
    qt_root: &str,
) -> [PathBuf; 2] {
    let ns = match net {
        ChainNet::Regtest => "regtest".to_string(),
        ChainNet::Testnet5 => "testnet5".to_string(),
        ChainNet::Signet if net.is_custom_signet(challenge) => {
            format!("signet/{}", signet_challenge_fingerprint(challenge))
        }
        ChainNet::Signet => "signet".to_string(),
    };
    [
        Path::new(wallet_root).join(&ns),
        Path::new(qt_root).join(&ns),
    ]
}

/// Perform the wallet/Qt half of the chain wipe. Separate from
/// clean_chain_state (which kills processes and can exit the process)
/// so the deletion behavior itself is testable against real
/// directories.
fn wipe_chain_namespaces(
    net: ChainNet,
    challenge: &str,
    wallet_root: &str,
    qt_root: &str,
) {
    for d in chain_wipe_dirs(net, challenge, wallet_root, qt_root) {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// Full reset for a TEST network (designer standing order: --clean
/// works on every testing network — the keys are deterministic, so
/// wallets re-derive and chains re-mint/re-sync; NEVER mainnet — the
/// ChainNet enum has no mainnet variant today and the guard below
/// must refuse it the day one exists).
pub fn clean_chain_state(
    net: ChainNet,
    challenge: &str,
    datadir: &Path,
    ipfs_home: &Path,
) {
    println!("--clean: resetting chain, mesh state and logs...");
    // Stop sibling runs first — they own the miners, pool server and
    // daemons we are about to kill, and a live owner would keep racing the
    // reset. Match the EXECUTABLE, never a bare argv substring: the old
    // `pkill -f` patterns killed anything merely CONTAINING the string —
    // a concurrent `cargo test` (test binaries live under
    // .../gnostr-pool-ffi/...), an ssh task whose remote command mentions
    // the binary, an editor — all SIGTERM'd by a sibling's --clean,
    // observed live more than once.
    kill_by_exe("gnostr-pool-orchestrator", None);
    // Leftover pool processes from previous runs.
    kill_by_exe("gnostr-pool-server", None);
    kill_by_exe("cpu_miner_sv2", None);
    // The pool server's Template Provider bitcoind (a grandchild the
    // reaper cannot see); the datadir argument scopes it to ours.
    kill_by_exe("bitcoind", Some("template-provider/.bitcoin-"));
    // A stale GUI node holds its datadir lock and blocks the next --gui.
    // Wait for it to die before its datadir is wiped below.
    let qt_pat = format!("bitcoin-qt.*-datadir={}", qt_datadir());
    let _ = Command::new("pkill").args(["-f", &qt_pat]).status();
    let qt_gone =
        || util::run("pgrep", &["-f", &qt_pat]).is_none_or(|p| p.is_empty());
    for _ in 0..15 {
        if qt_gone() {
            break;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    // The wallet sidecar (in-tree bitcoind) likewise holds ./data-wallet;
    // its argv carries the canonical datadir path. Wait for it to actually
    // die — a slow exit would still hold the RPC port when the fresh
    // sidecar starts below, and our RPCs would hit the stale process.
    let wallet_dir = wallet_data_dir();
    let wallet_pat = wallet_dir.to_string_lossy().to_string();
    let _ = Command::new("pkill").args(["-f", &wallet_pat]).status();
    let wallet_gone = || {
        util::run("pgrep", &["-f", &wallet_pat]).is_none_or(|p| p.is_empty())
    };
    for _ in 0..15 {
        if wallet_gone() {
            break;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    // IPFS daemons recorded in pidfiles are ours by definition; --clean
    // kills them regardless of whether their owning run is still alive.
    if let Ok(rd) = std::fs::read_dir(ipfs_home) {
        for entry in rd.flatten() {
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) != Some("pid") {
                continue;
            }
            if let Ok(text) = std::fs::read_to_string(&path) {
                if let Some(Ok(dpid)) =
                    text.lines().next().map(|l| l.trim().parse::<i32>())
                {
                    unsafe {
                        libc::kill(dpid, libc::SIGTERM);
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    // Stop the chain node, but only when it mines THIS chain — a live
    // FOREIGN chain's datadir is never wiped (and mainnet is never
    // wiped at all: deterministic keys make every test network's wipe
    // safe; real funds are not). Bounded waits: escalate to SIGTERM,
    // then SIGKILL if the node will not stop politely.
    if let Some(info) = btc(&["getblockchaininfo"]) {
        let chain = serde_json::from_str::<serde_json::Value>(&info)
            .ok()
            .and_then(|v| v["chain"].as_str().map(String::from))
            .unwrap_or_else(|| "unknown".into());
        if chain != net.as_str() {
            eprintln!(
                "error: --clean refused: the running node is on chain \
                 '{chain}', not {}.",
                net.as_str()
            );
            std::process::exit(1);
        }
        println!("--clean: stopping the chain node...");
        let _ = btc(&["stop"]);
        for _ in 0..60 {
            if btc(&["getblockchaininfo"]).is_none() {
                break;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    }
    // rbitcoin's argv carries `--datadir <abs path>`; match on the
    // canonical path itself so the pattern fits both argv forms.
    let data = chain_datadir(datadir);
    let datadir_pat = data.to_string_lossy().to_string();
    let node_gone = || {
        util::run("pgrep", &["-f", &datadir_pat]).is_none_or(|p| p.is_empty())
    };
    for _ in 0..30 {
        if node_gone() {
            break;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    if !node_gone() {
        println!("--clean: node still running; sending SIGTERM...");
        let _ = Command::new("pkill").args(["-f", &datadir_pat]).status();
        for _ in 0..15 {
            if node_gone() {
                break;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    }
    if !node_gone() {
        println!("--clean: node ignored SIGTERM; sending SIGKILL...");
        let _ = Command::new("pkill")
            .args(["-9", "-f", &datadir_pat])
            .status();
        for _ in 0..10 {
            if node_gone() {
                break;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    }
    // rbitcoin keeps the whole chain state in the datadir root (no
    // regtest/blocks+chainstate split); the cookie and SV2 key inside are
    // regenerated at the next boot.
    let _ = std::fs::remove_dir_all(datadir);
    // The wallet/Qt roots hold EVERY network's datadir (Core namespaces
    // chain data per network below the root): wipe ONLY the regtest
    // namespaces. A regtest --clean must never destroy a synced signet
    // or testnet5 datadir sharing the root — the roots themselves stay.
    wipe_chain_namespaces(net, challenge, &wallet_datadir(), &qt_datadir());
    // The Qt datadir's stale (longer) regtest chain would otherwise
    // reorg the fresh one the moment Qt peers back in — already wiped
    // above, scoped to the regtest namespace like the wallet root.
    let _ = std::fs::remove_dir_all(ipfs_home);
    // TP side chains live in template-provider/.bitcoin-<port>.
    let tp_dir = root().join("pleblottery/template-provider");
    if let Ok(rd) = std::fs::read_dir(&tp_dir) {
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with(".bitcoin-") {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
    }
    let _ = std::fs::remove_file(log_path());
    let _ = std::fs::remove_file(root().join("qt-node.log"));
    let _ = std::fs::remove_file(root().join("rbitcoin-node.log"));
    let _ = std::fs::remove_file(root().join("wallet-node.log"));
    println!(
        "--clean: wiped this chain's datadir + Qt/sidecar wallets, mesh repos, \
         TP chains and logs."
    );
}

pub struct BtcNode {
    pub chain: String,
    pub p2p_port: u16,
}

/// SIGTERM every process whose EXECUTABLE is `exe` and whose argv
/// contains `must_contain` when given. Candidates come from
/// `pgrep -f` (argv match), but each is confirmed against
/// `ps -o comm=` — the executable path, not the command line — so a
/// process that merely MENTIONS the name (an ssh command string, a
/// `cargo test` binary under a .../gnostr-pool-ffi/ path, an editor)
/// is never killed. Self is always excluded.
fn kill_by_exe(exe: &str, must_contain: Option<&str>) {
    let pattern = must_contain.unwrap_or(exe);
    let Some(cands) = util::run("pgrep", &["-f", pattern]) else {
        return;
    };
    let self_pid = std::process::id() as i32;
    for pid in cands.lines().filter_map(|l| l.trim().parse::<i32>().ok()) {
        if pid == self_pid {
            continue;
        }
        let pid_s = pid.to_string();
        let Some(comm) = util::run("ps", &["-o", "comm=", "-p", &pid_s]) else {
            continue;
        };
        let comm = comm.trim();
        if comm != exe && !comm.ends_with(&format!("/{exe}")) {
            continue;
        }
        if let Some(arg) = must_contain {
            let argv = util::run("ps", &["-o", "command=", "-p", &pid_s])
                .unwrap_or_default();
            if !argv.contains(arg) {
                continue;
            }
        }
        println!("--clean: stopping {exe} pid {pid}");
        unsafe {
            libc::kill(pid, libc::SIGTERM);
        }
    }
}

/// The rbitcoin-node binary, building it from the in-tree workspace first
/// when missing (debug profile is plenty for regtest).
fn ensure_rbitcoin_built() -> Option<PathBuf> {
    let rbitcoin = root().join("rbitcoin");
    let bin = util::target_dir(&rbitcoin).join("debug/rbitcoin-node");
    // Always run the build: cargo is a no-op when the binary is fresh, and
    // this closes the stale-binary failure class (a cached rbitcoin-node
    // from before a source change would otherwise boot and fail on new
    // flags like --network testnet5).
    println!("ensuring rbitcoin-node is built...");
    // util::cargo_bin: a bare "cargo" spawn fails under a stripped PATH
    // (nohup/systemd/non-login ssh) and used to surface as the
    // misleading "rbitcoin-node unavailable" with no cause. The child
    // also needs the cargo shim's own directory on ITS PATH: the rustup
    // shim execs a real cargo that resolves `rustc` by PATH lookup.
    let cargo = util::cargo_bin();
    let mut cmd = Command::new(&cargo);
    cmd.args(["build", "-p", "rbitcoin-node"])
        .current_dir(&rbitcoin)
        // Pin the build's output to the SAME directory the check below
        // reads. An inherited CARGO_TARGET_DIR (shared build caches)
        // otherwise sends the binary elsewhere while target_dir() —
        // whose cargo-metadata probe can fail under a stripped PATH —
        // falls back to rbitcoin/target: build "succeeds", check
        // fails, no chain (bit the overnight soak AND the hardened
        // smoke, 2026-12-10/11).
        .env("CARGO_TARGET_DIR", util::target_dir(&rbitcoin));
    if let Some(shim_dir) = Path::new(&cargo).parent() {
        let mut paths = vec![shim_dir.to_path_buf()];
        if let Some(p) = std::env::var_os("PATH") {
            paths.extend(std::env::split_paths(&p));
        }
        if let Ok(joined) = std::env::join_paths(paths) {
            cmd.env("PATH", joined);
        }
    }
    match cmd.output() {
        Err(e) => {
            eprintln!(
                "error: could not run cargo ({cargo}): {e} — add \
                 ~/.cargo/bin to PATH or install Rust"
            );
            None
        }
        Ok(o) if !o.status.success() => {
            eprintln!(
                "error: could not build rbitcoin-node in {}:\n{}",
                rbitcoin.display(),
                String::from_utf8_lossy(&o.stderr)
            );
            None
        }
        Ok(_) if bin.exists() => Some(bin),
        Ok(_) => {
            // Fingerprint-vs-artifact skew: aggressive build caches
            // (this box's wrapper GC) delete the BINARY while cargo's
            // fingerprints still say fresh, so the build above was a
            // no-op "success" (bit three boots on 2026-12-11). Bust
            // the fingerprint with a touch and retry once before
            // giving up.
            eprintln!(
                "cargo build succeeded but {} is missing — busting the \
                 stale fingerprint and retrying once",
                bin.display()
            );
            let _ = std::fs::File::options()
                .append(true)
                .open(rbitcoin.join("crates/rbitcoin-node/src/main.rs"))
                .and_then(|f| f.set_modified(std::time::SystemTime::now()));
            let retry = Command::new(&cargo)
                .args(["build", "-p", "rbitcoin-node"])
                .current_dir(&rbitcoin)
                .env("CARGO_TARGET_DIR", util::target_dir(&rbitcoin))
                .output();
            if matches!(retry, Ok(ref o) if o.status.success()) && bin.exists()
            {
                Some(bin)
            } else {
                eprintln!(
                    "error: cargo build succeeded but {} is missing",
                    bin.display()
                );
                None
            }
        }
    }
}

/// Write a secret file (RPC cookie, SV2 authority key) owner-only.
fn write_secret(path: &Path, content: &str) {
    use std::os::unix::fs::PermissionsExt;
    if std::fs::write(path, content).is_ok() {
        let _ = std::fs::set_permissions(
            path,
            std::fs::Permissions::from_mode(0o600),
        );
    }
}

/// 32 bytes of randomness as hex (SV2 TP authority secret).
fn random_hex_32() -> String {
    use std::io::Read;
    let mut buf = [0u8; 32];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        let _ = f.read_exact(&mut buf);
    }
    buf.iter().map(|b| format!("{b:02x}")).collect()
}

/// Whether a `--flag` appears in an rbitcoin-node `--help` text.
/// Substring is safe for our full flag names (no flag is a prefix of
/// another we pass). Pure for testing — the private-pool preflight
/// and the flag-contract test share it.
fn rbitcoin_help_has_flag(help: &str, flag: &str) -> bool {
    help.contains(flag)
}

/// A binary's `--help` text, stdout AND stderr merged — rbitcoin
/// prints help to stderr (clap convention), so a stdout-only read
/// sees nothing and every flag looks missing.
fn help_text(bin: &Path) -> String {
    let Ok(out) = std::process::Command::new(bin).arg("--help").output() else {
        return String::new();
    };
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// The chain datadir, canonicalized so pgrep patterns and rbitcoin's argv
/// agree on one absolute spelling of the path.
fn chain_datadir(datadir: &Path) -> PathBuf {
    let _ = std::fs::create_dir_all(datadir);
    std::fs::canonicalize(datadir).unwrap_or_else(|_| datadir.to_path_buf())
}

pub fn ensure_chain_node(
    datadir: &Path,
    net: ChainNet,
    private_pool: bool,
    signet_block_time: u16,
    challenge: &str,
    mempool_mb: u32,
    conf: Option<&Path>,
) -> BtcNode {
    if btc(&["getblockchaininfo"]).is_none() {
        let Some(bin) = ensure_rbitcoin_built() else {
            eprintln!("error: rbitcoin-node unavailable; cannot boot a chain");
            std::process::exit(1);
        };
        if net == ChainNet::Testnet5 {
            // testnet5 was a fork patch at the old pin; upstream
            // master (0.9.99+) carries BIP-95 natively. Its strict
            // config refuses unknown networks and the node dies at
            // boot with one cryptic line — fail here instead, loudly,
            // naming the fix.
            let help = help_text(&bin);
            if !rbitcoin_help_has_flag(&help, "testnet5") {
                eprintln!(
                    "error: this rbitcoin-node build does not know \
                     --network testnet5. BIP-95 support landed upstream \
                     on rbitcoin master (the 0.10.0 line, full params + \
                     BIP-54) — bump the rbitcoin submodule past v0.9.2, \
                     or port the fork patch (stash@{{0}}). Refusing to \
                     boot."
                );
                std::process::exit(1);
            }
        }
        let data = chain_datadir(datadir);
        crate::util::log_sidecar_version("sidecar rbitcoin-node", &bin, "-V");
        // RPC auth (Core-format cookie; rbitcoin accepts Basic against it)
        // and the SV2 TP authority key live in the datadir as 0600 files —
        // never in argv, where `ps` would show them.
        write_secret(
            &data.join("rpc.cookie"),
            &format!("{RPC_USER}:{RPC_PASSWORD}"),
        );
        let key_path = data.join("sv2-authority.key");
        if !key_path.exists() {
            write_secret(&key_path, &random_hex_32());
        }
        let logf = std::fs::File::create(root().join("rbitcoin-node.log"))
            .expect("create rbitcoin-node.log");
        // Testnet5 ships no seeds (BIP95 draft), and rbitcoin's IBD
        // syncs only from OUTBOUND v2 peers — the wallet sidecar can
        // never be its source (listen=0, v2transport=0 in the example
        // conf). Default the dial target to the network's public seed
        // from the in-tree example conf (probe-verified BIP324 v2 +
        // 148 blk/s IBD, 2026-12-10) so a plain `--chain testnet5` —
        // and the smoke — syncs unaided. GNOSTR_T5_ADDNODE overrides.
        let addnode = std::env::var("GNOSTR_CHAIN_ADDNODE")
            .ok()
            .or_else(|| std::env::var("GNOSTR_T5_ADDNODE").ok())
            .or_else(|| {
                (net == ChainNet::Testnet5)
                    .then(|| "tn5.21m.dev:18353".to_string())
            });
        // Opt-in LAN listen for MM runs (see the builder's note).
        let listen = std::env::var("GNOSTR_CHAIN_LISTEN").ok();
        // Follow the orchestrator's verbosity (a parameter, not a
        // global read, inside the argv builder).
        let node_log = match log::max_level() {
            log::LevelFilter::Trace => Some("trace"),
            log::LevelFilter::Debug => Some("debug"),
            _ => None,
        };
        let argv = rbitcoin_node_argv(
            net,
            &data,
            signet_block_time,
            private_pool,
            addnode,
            listen,
            challenge,
            mempool_mb,
            node_log,
            conf,
        );
        let child = Command::new(&bin)
            .args(&argv)
            .stdout(logf.try_clone().expect("clone log fd"))
            .stderr(logf)
            .spawn();
        let conf_arg = conf
            .map(|p| format!("--conf {} ", p.display()))
            .unwrap_or_default();
        println!(
            "rbitcoin-node launching: {conf_arg}--network {} --datadir {} \
             (rpc 127.0.0.1:{RPC_PORT}, sv2-tp {SV2_TP_ADDR}, p2p {})",
            net.as_str(),
            data.display(),
            net.p2p_port(),
        );
        match child {
            Ok(c) => {
                track(&c);
            }
            Err(e) => {
                eprintln!("error: could not launch rbitcoin-node: {e}");
                std::process::exit(1);
            }
        }
        for _ in 0..30 {
            if btc(&["getblockchaininfo"]).is_some() {
                break;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    }

    let info: serde_json::Value =
        serde_json::from_str(&btc(&["getblockchaininfo"]).unwrap_or_default())
            .unwrap_or(serde_json::Value::Null);
    let chain = info["chain"].as_str().unwrap_or("unknown").to_string();
    if chain != net.as_str() {
        eprintln!(
            "error: the chain node on rpc {RPC_PORT} is '{chain}', but \
             --chain {} was requested. Refusing to run against the \
             wrong network.\n\x20       Stop the other orchestrator (or \
             its rbitcoin-node), or give this run its own store with \
             --datadir ./data/{}.",
            net.as_str(),
            chain_subdir(net, challenge),
        );
        std::process::exit(1);
    }
    println!("Bitcoin node chain: {chain}");

    if net.bootstrap() {
        // No wallet RPC (rbitcoin has none by design): maturity bootstrap
        // mines to the deterministic test-vector address, whose key the
        // demo signer (and --gui wallet) already controls.
        let height: u64 = btc(&["getblockcount"])
            .and_then(|h| h.parse().ok())
            .unwrap_or(0);
        if height < 101 {
            let _ = btc(&[
                "generatetoaddress",
                &(101 - height).to_string(),
                net.payout_addr(),
            ]);
        }
        if height > LAST_SUBSIDY_HEIGHT {
            eprintln!(
                "warning: regtest chain is at height {height} — the block \
                 subsidy has\n\x20        halved to 0 BTC (halving every 150 \
                 blocks), so pool coinbases\n\x20        pay nothing. For \
                 visible rewards, reset the chain with --clean."
            );
        }
    } else {
        let height: u64 = btc(&["getblockcount"])
            .and_then(|h| h.parse().ok())
            .unwrap_or(0);
        println!(
            "{}: height {height} — no bootstrap on this network; \
             rewards pay {} (deterministic test-vector key).",
            net.as_str(),
            net.payout_addr(),
        );
        if net.is_global_signet(challenge) {
            println!(
                "signet: GLOBAL mode (docs/SIGNET_MODES.md) — the sidecar \
                 peers with the public signet and the chain syncs from \
                 it; the pool cannot sign official-challenge blocks, so \
                 block production stays with the public signers. Reward \
                 accounts are watch-only until faucet-funded: {} from \
                 https://signet.bitcoincontract.org/ (or another public \
                 signet faucet).",
                net.payout_addr(),
            );
        }
    }
    BtcNode {
        chain,
        p2p_port: net.p2p_port(),
    }
}

// ---------------------------------------------------------------------------
// Wallet sidecar: in-tree Core bitcoind holding the test-vector HD wallet
// ---------------------------------------------------------------------------

/// The in-tree testnet5 repo ships a reference conf (community bootstrap
/// peer tn5.21m.dev, network section). On testnet5 the GUI and the wallet
/// sidecar load it; explicit argv passed after `-conf` still wins on every
/// duplicate key (rpcuser, rpcport, datadir, port), so the orchestrator's
/// ports and credentials are unaffected.
fn testnet5_example_conf() -> Option<String> {
    let conf = root().join("testnet5/bitcoin.example-testnet5.conf");
    conf.exists().then(|| format!("-conf={}", conf.display()))
}

/// The sidecar's datadir (its own, so it can run next to the chain node and
/// a --gui Qt). Local to the checkout by default, like ./data.
fn wallet_datadir() -> String {
    std::env::var("BITCOIN_WALLET_DATADIR")
        .unwrap_or_else(|_| "./data-wallet".to_string())
}

/// Canonical absolute spelling (created if missing), so argv and pgrep
/// patterns agree on one path.
fn wallet_data_dir() -> PathBuf {
    let p = PathBuf::from(wallet_datadir());
    let _ = std::fs::create_dir_all(&p);
    std::fs::canonicalize(&p).unwrap_or(p)
}

/// A Bitcoin Core binary: BITCOIND_BIN / BITCOIN_CLI_BIN wins; on testnet5
/// the in-tree ./testnet5 build next (stock Core answers "Unknown chain
/// testnet5" and dies); then the in-tree submodule build (`make core`);
/// then PATH.
fn core_bin(name: &str, net: ChainNet) -> Option<String> {
    let env_key = match name {
        "bitcoind" => "BITCOIND_BIN",
        "bitcoin-cli" => "BITCOIN_CLI_BIN",
        _ => "",
    };
    if let Ok(p) = std::env::var(env_key) {
        if !p.is_empty() && Path::new(&p).exists() {
            return Some(p);
        }
    }
    if net == ChainNet::Testnet5 {
        let t5 = root().join("testnet5/build/bin").join(name);
        if t5.exists() {
            return Some(t5.to_string_lossy().to_string());
        }
    }
    let local =
        root().join(format!("rbitcoin/third_party/bitcoin/build/bin/{name}"));
    if local.exists() {
        return Some(local.to_string_lossy().to_string());
    }
    util::run("which", &[name])
}

/// Start (or attach to) the wallet sidecar and make sure the demo HD wallet
/// `miner-hd` exists with the test-vector descriptors imported, so it owns
/// the bootstrap and pool coinbases. Returns true when the wallet RPC is
/// usable. No-op (false) when no Core binary is available.
///
/// On testnet5 the binary must know the chain: point BITCOIND_BIN at a
/// testnet5-capable build (e.g. the in-tree ./testnet5 build); stock Core
/// v32 answers "Unknown chain testnet5" and dies.
pub fn start_wallet_sidecar(
    net: ChainNet,
    challenge: &str,
    mempool_mb: u32,
) -> bool {
    if net == ChainNet::Testnet5
        && std::env::var("BITCOIND_BIN")
            .ok()
            .filter(|p| !p.is_empty())
            .is_none()
        && !root().join("testnet5/build/bin/bitcoind").exists()
    {
        eprintln!(
            "note: testnet5 wallet sidecar needs a testnet5-capable bitcoind:\n\
             \x20      testnet5/build/bin/bitcoind is missing. Build it: \
             git submodule update --init testnet5 && \\\n\x20        \
             (cd testnet5 && cmake -B build && cmake --build build)\n\x20      \
             or set BITCOIND_BIN. Sidecar off."
        );
        return false;
    }
    if wbtc(None, &["getblockchaininfo"]).is_none() {
        let Some(bin) = core_bin("bitcoind", net) else {
            eprintln!(
                "note: bitcoind not found (run `make core`) — wallet sidecar \
                 off; fill_mempool and --tx-spam need it."
            );
            return false;
        };
        let data = core_datadir(&wallet_data_dir(), net, challenge);
        // bitcoind refuses a missing -datadir (unlike bitcoin-qt, which
        // we pre-create in start_gui) — the namespaced custom-signet
        // path needs creating here.
        if let Err(e) = std::fs::create_dir_all(&data) {
            eprintln!(
                "warning: could not create wallet sidecar datadir {}: {e}",
                data.display()
            );
            return false;
        }
        // bitcoind answers -version, not -V.
        crate::util::log_sidecar_version(
            "sidecar bitcoind (wallet)",
            Path::new(&bin),
            "-version",
        );
        let logf = match std::fs::File::create(root().join("wallet-node.log")) {
            Ok(f) => f,
            Err(e) => {
                eprintln!("warning: could not create wallet-node.log: {e}");
                return false;
            }
        };
        // Like rbitcoin-node, the sidecar stays our child and dies with
        // us. It never mines; peering is mode-aware (core_node_argv):
        // isolated chains peer only with the chain node, the global
        // signet also peers publicly via Core's built-in seeds.
        let mut argv: Vec<String> = Vec::new();
        if net == ChainNet::Testnet5 {
            if let Some(conf) = testnet5_example_conf() {
                argv.push(conf);
            }
        }
        let core_log = match log::max_level() {
            log::LevelFilter::Trace => Some("trace"),
            log::LevelFilter::Debug => Some("debug"),
            _ => None,
        };
        argv.extend(core_node_argv(
            net,
            &data,
            false,
            WALLET_P2P_PORT,
            WALLET_RPC_PORT,
            challenge,
            mempool_mb,
            core_log,
        ));
        let child = Command::new(&bin)
            .args(&argv)
            .stdout(logf.try_clone().expect("clone log fd"))
            .stderr(logf)
            .spawn();
        match child {
            Ok(c) => {
                track(&c);
                println!(
                    "wallet sidecar launching: {bin}\n  datadir: {} (chain \
                     {}, rpc 127.0.0.1:{WALLET_RPC_PORT}, peered to the \
                     chain node)",
                    data.display(),
                    net.as_str(),
                );
            }
            Err(e) => {
                eprintln!("warning: could not launch wallet sidecar: {e}");
                return false;
            }
        }
        for _ in 0..30 {
            if wbtc(None, &["getblockchaininfo"]).is_some() {
                break;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    }
    if wbtc(None, &["getblockchaininfo"]).is_none() {
        eprintln!(
            "warning: wallet sidecar RPC did not come up on :{WALLET_RPC_PORT}"
        );
        if net == ChainNet::Testnet5 {
            eprintln!(
                "note: testnet5 needs a testnet5-capable bitcoind, e.g. \
                 BITCOIND_BIN=$PWD/testnet5/build/bin/bitcoind.",
            );
        }
        return false;
    }
    // Attached or freshly started: make sure it peers with the chain node.
    let _ = wbtc(
        None,
        &["addnode", &format!("127.0.0.1:{}", net.p2p_port()), "add"],
    );
    if net.is_global_signet(challenge) {
        // Global signet: the sidecar syncs the public chain from
        // Core's built-in seeds; carry its blocks UP to the chain
        // node (rbitcoin has no seed support and does not sync from
        // the inbound sidecar peer).
        start_signet_block_bridge(BridgeWay::ToChainNode);
    } else if net == ChainNet::Signet {
        // Custom signet: the p2p path stalls on this network (see
        // start_signet_block_bridge); carry the pool's own blocks
        // DOWN to the sidecar over RPC instead.
        start_signet_block_bridge(BridgeWay::ToSidecar);
    }
    ensure_hd_wallet(net)
}

/// Heights to fetch from the chain node so the sidecar reaches the
/// pool tip: everything above the sidecar's current height. None when
/// caught up (or the pool has no blocks yet). Pure for testing.
fn bridge_target(
    local_tip: u64,
    pool_tip: u64,
) -> Option<std::ops::RangeInclusive<u64>> {
    if pool_tip == 0 || local_tip >= pool_tip {
        None
    } else {
        Some(local_tip + 1..=pool_tip)
    }
}

/// Classify a submitblock RPC result: Ok when the block was accepted
/// or already known ("duplicate"/"inconclusive"/empty); Err carries
/// Core's rejection reason. Pure for testing.
fn submit_outcome(result: Option<&str>) -> Result<(), String> {
    match result.map(str::trim) {
        None | Some("") | Some("null") | Some("duplicate")
        | Some("inconclusive") => Ok(()),
        Some(other) => Err(other.chars().take(120).collect()),
    }
}

/// Headers per batch in the Global header walk: one HTTP round trip
/// per stage (hashes, headers, submits) per chunk.
const HEADER_WALK_BATCH: u64 = 2000;

/// The `blocks`/`headers` height out of a getblockchaininfo reply.
fn chain_info_height(info: &str, key: &str) -> Option<u64> {
    serde_json::from_str::<serde_json::Value>(info)
        .ok()?
        .get(key)?
        .as_u64()
}

/// One pass of the Global header walk: carry every header the sidecar
/// knows past the chain node's header tip, over batched RPC — Core
/// answers getblockhash/getblockheader in bulk and rbitcoin's
/// submitheader takes batches too. Measured rate: ~2k headers per
/// 15-25s (rbitcoin's per-header MTP check dominates the submit
/// stage), so a cold 300k+ gap lands in ~an hour — still ~40x the
/// native p2p header pace — while warm gaps land in seconds; progress
/// prints per chunk. Sequential from the chain node's own
/// header tip (submitheader requires the parent), idempotent (known
/// headers answer null), restart-safe; a rejected header stops the
/// pass and the next pass resumes from what stuck. Bodies still arrive
/// over the body walk — this stages the header index the template
/// builder needs. (rbitcoin stamps templates on the CONNECTED tip
/// today — `template_prev` moves on block connect — so miners follow
/// the body walk until the rbitcoin update stamps on the header tip;
/// docs/SIGNET_MODES.md.) Returns the chain node's header height after
/// the pass, or None while either node is unreachable.
fn header_walk_pass() -> Option<u64> {
    // Every early None logs at debug: the walk failing silently for a
    // whole run (a batch-shape drift looks exactly like "nodes still
    // booting" from the outside) is how the walk once sat out an
    // entire Global run unnoticed.
    let local = chain_info_height(&btc(&["getblockchaininfo"])?, "headers")
        .or_else(|| {
            log::debug!("header walk: chain node height unreadable");
            None
        })?;
    let net =
        chain_info_height(&wbtc(None, &["getblockchaininfo"])?, "headers")
            .or_else(|| {
                log::debug!("header walk: sidecar height unreadable");
                None
            })?;
    let Some(gap) = bridge_target(local, net) else {
        return Some(local);
    };
    let first = *gap.start();
    let last = *gap.end();
    log::debug!("header walk: carrying {first}..={last} to the chain node");
    let mut h = first;
    while h <= last {
        let end = (h + HEADER_WALK_BATCH - 1).min(last);
        let hash_calls: Vec<Vec<String>> = (h..=end)
            .map(|i| vec!["getblockhash".into(), i.to_string()])
            .collect();
        let hashes = rpc_batch(WALLET_RPC_PORT, &hash_calls).or_else(|| {
            log::debug!("header walk: getblockhash batch failed @{h}");
            None
        })?;
        let header_calls: Vec<Vec<String>> = hashes
            .iter()
            .map(|hash| {
                hash.as_ref().map(|hash| {
                    vec!["getblockheader".into(), hash.clone(), "false".into()]
                })
            })
            .collect::<Option<Vec<_>>>()?;
        let headers =
            rpc_batch(WALLET_RPC_PORT, &header_calls).or_else(|| {
                log::debug!("header walk: getblockheader batch failed @{h}");
                None
            })?;
        let submit_calls: Vec<Vec<String>> = headers
            .iter()
            .map(|hex| {
                hex.as_ref()
                    .map(|hex| vec!["submitheader".into(), hex.clone()])
            })
            .collect::<Option<Vec<_>>>()?;
        let results = rpc_batch(RPC_PORT, &submit_calls).or_else(|| {
            log::debug!("header walk: submitheader batch failed @{h}");
            None
        })?;
        if let Some(i) = results.iter().position(|r| r.is_none()) {
            log::warn!(
                "signet bridge: chain node rejected header {} — the walk \
                 resumes from what stuck next pass",
                h + i as u64
            );
            return btc(&["getblockchaininfo"])
                .and_then(|s| chain_info_height(&s, "headers"));
        }
        // Per-chunk progress at info: a cold gap is ~2k headers per
        // 15-25s (rbitcoin's per-header MTP check dominates), so a
        // 300k+ walk runs ~an hour — the operator must SEE it climb
        // (a silent hour read as "the walk is dead" once already).
        log::info!(
            "signet bridge: header walk carried ..={end} ({}/{last})",
            end
        );
        h = end + 1;
    }
    log::info!(
        "signet bridge: carried headers {first}..={last} to the chain \
         node (header walk)"
    );
    Some(last)
}

/// Which way the signet RPC block bridge carries blocks (the p2p path
/// stalls on this network — see start_signet_block_bridge).
#[derive(Clone, Copy, PartialEq, Eq)]
enum BridgeWay {
    /// Custom signet: the chain node mints the pool's blocks; carry
    /// them DOWN to the Core sidecar.
    ToSidecar,
    /// Global signet: the Core sidecar syncs the public chain from
    /// Core's built-in seeds; carry its blocks UP to the chain node.
    /// rbitcoin has no seed support and does not sync from the
    /// inbound sidecar peer (observed live: it answers the sidecar's
    /// getheaders but never requests), so the bridge is its only
    /// sync path. rbitcoin's submitblock speaks Core's result shape
    /// (null = accepted, "duplicate" = held), which submit_outcome
    /// already classifies.
    ToChainNode,
}

/// Signet-only block bridge (TEST_MATRIX known gaps): rbitcoin serves
/// the private signet, but its inbound version handshake stalls
/// against Core on this network — regtest syncs fine (transport v2,
/// version 70016 observed), so it is signet-specific — and the
/// wallet/Qt sidecars never receive a single block. Bridge blocks
/// over RPC instead, in the direction the mode needs: poll the SOURCE
/// node for new tips and submitblock each to the SINK. Custom signet
/// carries the pool's minted blocks down to the sidecar, then rescans
/// the demo wallets once so the descriptors the import already
/// activated pick up the coinbases they missed; the global signet
/// carries the public chain up to the chain node (no rescan — the
/// sidecar is the source, and its wallets scan new blocks as they
/// connect). The first global catch-up walks the public history
/// block-by-block over RPC — signet blocks are small, and the tip
/// moves at the public 10-minute rhythm, so the gap closes once and
/// then tracks. Idempotent across restarts: submitblock answers
/// "duplicate" for known blocks, and the rescan is range-bounded to
/// the bridged chain.
fn start_signet_block_bridge(way: BridgeWay) {
    // Proof of life: the bridge used to start silently, so "no bridge
    // lines in the log" was indistinguishable from "the bridge never
    // started" — a whole debugging session turned on that ambiguity.
    match way {
        BridgeWay::ToSidecar => log::info!(
            "signet bridge: up (custom — pool-minted blocks down to \
             the sidecar)"
        ),
        BridgeWay::ToChainNode => log::info!(
            "signet bridge: up (global — public headers+blocks up to \
             the chain node)"
        ),
    }
    std::thread::spawn(move || {
        let source = |args: &[&str]| match way {
            BridgeWay::ToSidecar => btc(args),
            BridgeWay::ToChainNode => wbtc(None, args),
        };
        let sink_submit = |hex: &str| match way {
            BridgeWay::ToSidecar => {
                rpc(WALLET_RPC_PORT, None, &["submitblock", hex])
            }
            BridgeWay::ToChainNode => btc(&["submitblock", hex]),
        };
        let sink_tip = || match way {
            BridgeWay::ToSidecar => wbtc(None, &["getblockcount"]),
            BridgeWay::ToChainNode => btc(&["getblockcount"]),
        };
        let sink_name = match way {
            BridgeWay::ToSidecar => "the sidecar",
            BridgeWay::ToChainNode => "the chain node",
        };
        let mut rescanned = false;
        loop {
            std::thread::sleep(Duration::from_secs(5));
            if way == BridgeWay::ToChainNode {
                // Headers before bodies: the batched walk pins the
                // chain node's header index to the public tip in
                // minutes; the serial body walk below then validates
                // at its own pace (see header_walk_pass).
                let _ = header_walk_pass();
            }
            let local: u64 =
                match sink_tip().and_then(|s| s.trim().parse().ok()) {
                    Some(h) => h,
                    None => continue, // sink still booting (or gone)
                };
            let pool_tip: u64 = match source(&["getblockcount"])
                .and_then(|s| s.trim().parse().ok())
            {
                Some(h) => h,
                None => continue, // source not answering
            };
            if let Some(range) = bridge_target(local, pool_tip) {
                let first = *range.start();
                let last = *range.end();
                let mut first_rejection: Option<String> = None;
                for h in range {
                    let hash = match source(&["getblockhash", &h.to_string()]) {
                        Some(hash) => hash.trim().to_string(),
                        None => break,
                    };
                    let hex = match source(&["getblock", &hash, "0"]) {
                        Some(hex) => hex.trim().to_string(),
                        None => break,
                    };
                    let r = sink_submit(&hex);
                    if let Err(e) = submit_outcome(r.as_deref()) {
                        if first_rejection.is_none() {
                            first_rejection = Some(e);
                        }
                        break;
                    }
                    if way == BridgeWay::ToChainNode && h % 10000 == 0 {
                        // The global catch-up walks ~10^5 blocks; say
                        // so while it grinds.
                        log::info!(
                            "signet bridge: catching the chain node up \
                             ({h}/{last})"
                        );
                    }
                }
                // Report against what actually stuck, not what we sent.
                let now: u64 =
                    sink_tip().and_then(|s| s.trim().parse().ok()).unwrap_or(0);
                match first_rejection {
                    Some(reason) => log::warn!(
                        "signet bridge: {sink_name} rejected block \
                         {first}..: {reason}"
                    ),
                    None if now >= last => log::info!(
                        "signet bridge: carried blocks {first}..={last} to \
                         {sink_name}"
                    ),
                    None => log::warn!(
                        "signet bridge: {sink_name} at {now}, expected \
                         {last} (blocks not sticking)"
                    ),
                }
            }
            if way == BridgeWay::ToSidecar
                && !rescanned
                && pool_tip > 0
                && local >= pool_tip
            {
                // Caught up: make every loaded demo wallet rescan the
                // now-complete chain so the coinbases become spendable.
                let wallets: Vec<String> = wbtc(None, &["listwallets"])
                    .and_then(|s| serde_json::from_str(&s).ok())
                    .and_then(|v: serde_json::Value| {
                        v["result"].as_array().map(|a| {
                            a.iter()
                                .filter_map(|w| w.as_str().map(String::from))
                                .collect()
                        })
                    })
                    .unwrap_or_default();
                for w in wallets {
                    let _ = rpc(
                        WALLET_RPC_PORT,
                        Some(&w),
                        &["rescanblockchain", "0"],
                    );
                }
                log::info!(
                    "signet bridge: wallets rescanned over the bridged chain"
                );
                rescanned = true;
            }
        }
    });
}

/// Import descriptor bodies into `wallet` (checksum via
/// getdescriptorinfo, timestamp 0, even-indexed bodies receive /
/// odd-indexed internal). Shared by miner-hd and the deterministic
/// demo-party wallets.
fn import_wallet_descriptors(
    call: &dyn Fn(Option<&str>, &[&str]) -> Option<String>,
    node: &str,
    wallet: &str,
    bodies: &[String],
) -> bool {
    let mut descs = Vec::new();
    for (i, body) in bodies.iter().enumerate() {
        let desc = call(None, &["getdescriptorinfo", body]).and_then(|out| {
            let v = serde_json::from_str::<serde_json::Value>(&out).ok()?;
            // Core v32 getdescriptorinfo strips private keys from its
            // `descriptor` field; keep our tprv body and take only the
            // checksum.
            let c = v["checksum"].as_str()?;
            Some(format!("{body}#{c}"))
        });
        let Some(d) = desc else {
            eprintln!("warning: getdescriptorinfo failed on the {node}");
            return false;
        };
        descs.push(serde_json::json!({
            "desc": d, "timestamp": 0, "active": true,
            "internal": i % 2 == 1, "range": [0, 999],
        }));
    }
    let payload = serde_json::Value::Array(descs).to_string();
    if call(Some(wallet), &["importdescriptors", &payload]).is_none() {
        eprintln!("warning: importdescriptors failed on the {node}");
        return false;
    }
    true
}

/// Create/load `miner-hd` and make sure it owns the demo payout key:
/// import the test-vector BIP44 receive/change chains (legacy pkh +
/// bech32 wpkh) when it does not. Fresh imports rescan from 0, so the
/// wallet picks up every bootstrap and pool coinbase paying
/// the chain's payout address. `call` is the node's RPC (sidecar or Qt) and
/// `node` names it in messages — both nodes keep their own wallet copy
/// (a wallet dir loads into only one node), tracking the same keys.
pub fn ensure_hd_wallet_on(
    call: &dyn Fn(Option<&str>, &[&str]) -> Option<String>,
    node: &str,
    net: ChainNet,
) -> bool {
    const WALLET: &str = "miner-hd";
    let loaded = call(Some(WALLET), &["getwalletinfo"]).is_some()
        || call(None, &["loadwallet", WALLET]).is_some()
        || call(
            None,
            // blank=true: no random seed descriptors, only what we import.
            &[
                "createwallet",
                WALLET,
                "false",
                "true",
                "",
                "false",
                "true",
                "true",
            ],
        )
        .is_some();
    if !loaded {
        eprintln!("warning: could not create/load {node} wallet '{WALLET}'");
        return false;
    }
    if owns_payout_addr_on(call, WALLET, net.payout_addr()) {
        return true;
    }
    let bodies = [
        format!("pkh({HD_ACCOUNT_XPRV}/0/*)"),
        format!("pkh({HD_ACCOUNT_XPRV}/1/*)"),
        format!("wpkh({HD_ACCOUNT_XPRV}/0/*)"),
        format!("wpkh({HD_ACCOUNT_XPRV}/1/*)"),
    ];
    if !import_wallet_descriptors(call, node, WALLET, &bodies) {
        return false;
    }
    // importdescriptors reports per-item failures inside a successful call;
    // the real contract is that the wallet ends up owning the payout key.
    if !owns_payout_addr_on(call, WALLET, net.payout_addr()) {
        eprintln!("warning: descriptor import did not take on the {node}");
        return false;
    }
    println!(
        "{node} wallet '{WALLET}': test-vector HD descriptors imported \
         (rescanning from 0)"
    );
    true
}

pub fn ensure_hd_wallet(net: ChainNet) -> bool {
    ensure_hd_wallet_on(&|wallet, args| wbtc(wallet, args), "sidecar", net)
}

/// Does the node's wallet own the chain's payout address (i.e. the
/// test-vector descriptors are imported)? The address is chain-encoded
/// (bcrt1… on regtest, tb1… on signet/testnet5) — asking about the
/// regtest form on a signet wallet answers "not mine" even when the
/// import succeeded (the signet-debug finding).
pub fn owns_payout_addr_on(
    call: &dyn Fn(Option<&str>, &[&str]) -> Option<String>,
    wallet: &str,
    payout_addr: &str,
) -> bool {
    call(Some(wallet), &["getaddressinfo", payout_addr])
        .and_then(|out| serde_json::from_str::<serde_json::Value>(&out).ok())
        .and_then(|v| v["ismine"].as_bool())
        .unwrap_or(false)
}

/// Load miner-hd into the GUI as well: the Qt node keeps its own copy of
/// the test-vector HD wallet (same descriptors, same keys — a wallet dir
/// loads into only one node), so the bootstrap coins and test spends show
/// up next to the miner-N reward wallets.
pub fn ensure_qt_hd_wallet(net: ChainNet) {
    ensure_hd_wallet_on(&|wallet, args| qbtc(wallet, args), "Qt GUI node", net);
}

// ---------------------------------------------------------------------------
// --tx-spam mempool filler (regtest and the private signet)
// ---------------------------------------------------------------------------

/// Chains the tx demos may flood: the disposable local ones. The
/// official signet is never spammed — the orchestrator only starts
/// these on regtest or a custom (--signetchallenge) signet.
pub fn tx_demo_chains(chain: &str) -> bool {
    matches!(chain, "regtest" | "signet")
}

pub fn start_tx_spam(secs: f64, chain: &str) {
    if secs <= 0.0 || !tx_demo_chains(chain) {
        return;
    }
    // rbitcoin has no wallet RPC by design; self-sends sign through the
    // wallet sidecar's 'miner-hd' (the bootstrap coinbases it owns).
    if wbtc(Some("miner-hd"), &["getwalletinfo"]).is_none() {
        eprintln!(
            "note: --tx-spam needs the wallet sidecar (unavailable) — off"
        );
        return;
    }
    println!("--tx-spam: self-sending 0.001 BTC every {secs}s from 'miner-hd'");
    std::thread::spawn(move || {
        loop {
            let addr = wbtc(Some("miner-hd"), &["getnewaddress"]);
            if let Some(a) = &addr {
                // Pre-label the receive address BEFORE sending: the incoming
                // transaction then shows "from miner-hd" automatically in the
                // Core GUI and listtransactions when it lands — no post-hoc
                // labeling pass needed. Same pattern labels any miner-N
                // wallet payment with its source.
                let _ = wbtc(
                    Some("miner-hd"),
                    &["setlabel", a, "tx-spam from miner-hd"],
                );
            }
            // sendtoaddress address amount "" "" subtractfeefromamount=true
            let sent = addr.and_then(|a| {
                wbtc(
                    Some("miner-hd"),
                    &["sendtoaddress", &a, "0.001", "", "", "true"],
                )
            });
            if let Some(txid) = sent {
                // Label the tx itself on the sent side (Core 25+); older Cores
                // ignore the unknown RPC and the address label above carries
                // the story.
                let _ = wbtc(
                    Some("miner-hd"),
                    &["settxlabel", &txid, "miner-hd → miner-hd (tx-spam)"],
                );
            }
            // Failures (e.g. the 25-unconfirmed-descendant limit) just skip one
            // interval; the pool mines several regtest blocks per second.
            std::thread::sleep(Duration::from_secs_f64(secs));
        }
    });
}

// ---------------------------------------------------------------------------
// --tx-notes labeled-flow demo (regtest and the private signet)
// ---------------------------------------------------------------------------

/// The demo wallets: Alice, Bob, Charlie send to each other in a cycle
/// so the GUI's transaction list shows labeled flows — "coinjoin
/// Alice -> Bob", origin miner attached — instead of bare hashes.
pub const TX_NOTE_WALLETS: [&str; 3] = ["alice", "bob", "charlie"];

/// The (from, to) pair the demo walks, one step per tick.
fn note_flow(tick: u64) -> (&'static str, &'static str) {
    const FLOWS: [(&str, &str); 6] = [
        ("alice", "bob"),
        ("alice", "charlie"),
        ("bob", "alice"),
        ("bob", "charlie"),
        ("charlie", "alice"),
        ("charlie", "bob"),
    ];
    FLOWS[(tick as usize) % FLOWS.len()]
}

/// The note every leg carries: the flow, the origin miner, the window
/// bucket — one line that answers "where did this come from".
fn note_text(from: &str, to: &str, origin: &str, tick: u64) -> String {
    format!(
        "coinjoin {from} -> {to} · origin {origin} · leg {}",
        tick + 1
    )
}

/// Custom signet has no miner of its own: `--signet-block-time` only
/// sets the consensus spacing, and rbitcoin's RPC miner (enabled for
/// OP_TRUE signets) must be DRIVEN. Mine one block to the network's
/// payout address every `secs` seconds so the chain advances on a
/// schedule — the audit trail's anchors then land per block.
///
/// DEMO SCAFFOLDING (docs/DEMO_VS_REAL.md): the pool mining every
/// block is the private-chain harness. In the real flow the pool is
/// one miner among many — its joins compete for inclusion like any
/// transaction, and the fee goes to whoever finds the block.
/// One bootstrap block on a minable chain, mined at boot BEFORE the pool
/// server starts. rbitcoin's SV2 TP holds templates while the node is in
/// IBD or its mempool is unmaintained — both gates clear only when a
/// fresh tip connects, and on a fresh private chain nothing else can
/// produce that first block: without the kick the pool waits forever
/// for templates that never come (the fresh-custom-signet deadlock).
/// Regtest and the OP_TRUE custom signet only — the chains rbitcoin can
/// mint itself. Loud by design: every block after this one is the pool's.
pub fn kick_bootstrap_block(net: ChainNet, challenge: &str) {
    if !net.pool_mintable(challenge) {
        return;
    }
    let addr = net.payout_addr().to_string();
    for attempt in 1..=30 {
        match btc(&["generatetoaddress", "1", &addr]) {
            Some(h) => {
                let hash = serde_json::from_str::<serde_json::Value>(&h)
                    .ok()
                    .and_then(|v| {
                        v.get(0).and_then(|x| x.as_str().map(String::from))
                    })
                    .unwrap_or(h);
                log::info!(
                    "bootstrap: kick block {hash} — TP gates open, \
                     the pool mines from here"
                );
                println!("bootstrap: kick block {hash} — pool templates live");
                return;
            }
            None => {
                if attempt == 30 {
                    log::warn!(
                        "bootstrap: kick block failed {attempt} times — \
                         the pool may hold for templates"
                    );
                    return;
                }
                std::thread::sleep(Duration::from_secs(1));
            }
        }
    }
}

pub fn start_signet_minter(secs: u16, net: ChainNet) {
    if secs == 0 || net != ChainNet::Signet {
        return;
    }
    let addr = net.payout_addr().to_string();
    log::info!("signet minter: one block every {secs}s to {addr}");
    std::thread::spawn(move || {
        // Failure-transition logging: a dead chain node used to spam
        // this line EVERY interval (a 1s cadence buried the terminal);
        // warn once on the transition, note recovery, and let the
        // chain-node supervisor's relaunch be the loud event.
        let mut failing = false;
        loop {
            std::thread::sleep(Duration::from_secs(u64::from(secs)));
            match btc(&["generatetoaddress", "1", &addr]) {
                Some(h) => {
                    // The RPC result is an ARRAY of the new block
                    // hashes — log the hash, not the raw array (the
                    // "block at height [\"…\"]" line said nothing).
                    let hash = serde_json::from_str::<serde_json::Value>(&h)
                        .ok()
                        .and_then(|v| {
                            v.as_array()?.first()?.as_str().map(String::from)
                        })
                        .unwrap_or(h);
                    if failing {
                        log::info!(
                            "signet minter: chain node back — mining \
                             resumed at block {hash}"
                        );
                        failing = false;
                    }
                    log::debug!("signet minter: mined block {hash}");
                }
                None => {
                    if !failing {
                        log::warn!(
                            "signet minter: generatetoaddress failed \
                             (chain node down — the supervisor relaunches \
                             it; further failures quiet until recovery)"
                        );
                        failing = true;
                    }
                }
            }
        }
    });
}

/// Small cyclic sends between Alice/Bob/Charlie, every transaction
/// labeled on both sides: the receiving address is pre-labeled "from
/// <name>" in the destination wallet (the GUI then renders the origin
/// on the incoming transaction as it lands), and the sent transaction
/// itself carries the full note via `settxlabel` (Core 25+). Regtest
/// only; a testing aid for following flows in the GUI and
/// listtransactions. Wallets are created (or loaded) and funded once
/// from miner-hd.

/// The deterministic demo users: one test-vector branch each (receive +
/// change, bech32) and a CoinJoin activity weight — heavy users join
/// most blocks, casual users drop in and out, so the per-block joins
/// vary in membership like real ones. They are normal wallets too:
/// they pay each other and consolidate utxos (see the economy tick in
/// start_coinjoin_spam). Same keys on every orchestrator, in the
/// sidecar AND the Qt GUI; nothing is lost on a wipe.
pub const DEMO_PARTY_WALLETS: [(&str, &str, u8); 5] = [
    ("alice", "9", 80),
    ("bob", "10", 70),
    ("charlie", "11", 55),
    ("dave", "12", 35),
    ("erin", "13", 25),
];

/// Per-user behavior draws: deterministic from (height, name, purpose),
/// so every orchestrator simulates the SAME economy for a chain and a
/// given height always replays identically. Returns 0..=255.
///
/// DEMO SCAFFOLDING (docs/DEMO_VS_REAL.md): every `draw`-derived
/// behavior — who joins (`joins_coinjoin`), the round amount
/// (`join_amount_sats`), who pays (`pays_peer`), who consolidates —
/// is the deterministic test harness, NOT the design. The real flow
/// replaces draws with published round parameters and live
/// participation; the construction those behaviors drive is
/// unchanged.
fn draw(height: u64, name: &str, purpose: &str) -> u64 {
    let digest = crate::jobs::crypto::sha256(
        format!("{height}:{name}:{purpose}").as_bytes(),
    );
    digest[0] as u64
}

/// Does the party join this block's CoinJoin? Weight is a percent.
fn joins_coinjoin(height: u64, name: &str, weight: u8) -> bool {
    draw(height, name, "join") % 100 < u64::from(weight)
}

/// This block's equal-output amount: 0.0005..=0.0015 BTC in 0.00025
/// steps — joins vary in size like real ones.
fn join_amount_sats(height: u64) -> u64 {
    50_000 + (draw(height, "amount", "join") % 5) * 25_000
}

/// Does the party make an ordinary peer payment this block? About half
/// the CoinJoin weight — they are normal users who also join.
fn pays_peer(height: u64, name: &str, weight: u8) -> bool {
    draw(height, name, "pay") % 100 < u64::from(weight / 2)
}

/// Ordinary payment amount: 0.0004..=0.0012 BTC.
fn pay_amount_sats(height: u64) -> u64 {
    40_000 + (draw(height, "amount", "pay") % 5) * 20_000
}

/// Consolidation appetite: a party sweeps its dust into one output
/// roughly every third qualifying block.
fn consolidates(height: u64, name: &str) -> bool {
    draw(height, name, "sweep") % 100 < 30
}

/// Create/load one party wallet on `node` and seed it with its branch
/// when not already seeded (probe listdescriptors for the branch path,
/// so an existing random-seeded wallet gets UPGRADED in place — its
/// old keys stay spendable, new addresses come from the deterministic
/// branch).
fn ensure_party_wallet_on(
    call: &dyn Fn(Option<&str>, &[&str]) -> Option<String>,
    node: &str,
    name: &str,
    branch: &str,
) -> bool {
    let loaded = call(Some(name), &["getwalletinfo"]).is_some()
        || call(None, &["loadwallet", name]).is_some()
        || call(
            None,
            // blank=true: no random seed descriptors, only ours.
            &[
                "createwallet",
                name,
                "false",
                "true",
                "",
                "false",
                "true",
                "true",
            ],
        )
        .is_some();
    if !loaded {
        eprintln!("warning: could not create/load {node} wallet '{name}'");
        return false;
    }
    let seeded = call(Some(name), &["listdescriptors"])
        .map(|out| out.contains(&format!("/{branch}/0/*")))
        .unwrap_or(false);
    if seeded {
        return true;
    }
    let bodies = [
        format!("wpkh({HD_ACCOUNT_XPRV}/{branch}/0/*)"),
        format!("wpkh({HD_ACCOUNT_XPRV}/{branch}/1/*)"),
    ];
    let ok = import_wallet_descriptors(call, node, name, &bodies);
    if ok {
        println!(
            "{node} wallet '{name}': deterministic test-vector branch \
             /{branch} imported (rescanning from 0)"
        );
    }
    ok
}

/// Create the Alice/Bob/Charlie demo wallets (deterministic test-vector
/// branches — see DEMO_PARTY_WALLETS) on the wallet sidecar and the Qt
/// GUI, and fund them from miner-hd until each holds more than 0.5 BTC.
/// Shared by --tx-notes and --coinjoin-spam so either flag works
/// standalone. The funding lives on the sidecar: those are the wallets
/// that sign and transmit.
///
/// DEMO SCAFFOLDING (docs/DEMO_VS_REAL.md): the 2.0 BTC stakes are the
/// faucet — demo funding so the GUI shows realistic wallets. There is
/// no faucet in the real flow: parties bring their own utxos, and the
/// leg-excess cap (LEG_EXCESS_CAP_SATS) is exactly what keeps these
/// stake-sized utxos out of joins.
fn ensure_note_wallets() -> bool {
    if wbtc(Some("miner-hd"), &["getwalletinfo"]).is_none() {
        return false;
    }
    for (name, branch, _) in DEMO_PARTY_WALLETS {
        let _ = ensure_party_wallet_on(
            &|wallet, args| wbtc(wallet, args),
            "sidecar",
            name,
            branch,
        );
        if qbtc(None, &["getblockchaininfo"]).is_some() {
            // qbtc's short timeout applies: a wedged Qt wallet lock
            // degrades the GUI copies of the party wallets, never the
            // boot — the coinjoin economy runs on the sidecar wallets
            // regardless.
            let _ = ensure_party_wallet_on(
                &|wallet, args| qbtc(wallet, args),
                "Qt GUI node",
                name,
                branch,
            );
        }
    }
    for (name, _, _) in DEMO_PARTY_WALLETS {
        let funded = wbtc(Some(name), &["getbalance"])
            .and_then(|b| b.parse::<f64>().ok())
            .map(|b| b > 0.5)
            .unwrap_or(false);
        if !funded {
            let addr = wbtc(Some(name), &["getnewaddress"]);
            if let Some(a) = addr {
                let _ = wbtc(
                    Some("miner-hd"),
                    &["sendtoaddress", &a, "2.0", "", "", "true"],
                );
            }
        }
    }
    true
}

pub fn start_tx_notes(secs: f64, chain: &str) {
    if secs <= 0.0 || !tx_demo_chains(chain) {
        return;
    }
    if !ensure_note_wallets() {
        eprintln!("note: --tx-notes needs the wallet sidecar — off");
        return;
    }
    println!("--tx-notes: Alice/Bob/Charlie labeled flows every {secs}s");
    std::thread::spawn(move || {
        let mut tick = 0u64;
        loop {
            let (from, to) = note_flow(tick);
            let origin = format!("miner-{}", (tick % 5) + 1);
            let note = note_text(from, to, &origin, tick);
            let addr = wbtc(Some(to), &["getnewaddress"]);
            if let Some(a) = &addr {
                // Receiving side: label before the tx lands so the GUI
                // shows the origin automatically (same pattern as
                // tx-spam).
                let _ =
                    wbtc(Some(to), &["setlabel", a, &format!("from {from}")]);
            }
            let sent = addr.and_then(|a| {
                wbtc(
                    Some(from),
                    &["sendtoaddress", &a, "0.001", "", "", "true"],
                )
            });
            if let Some(txid) = sent {
                let _ = wbtc(Some(from), &["settxlabel", &txid, &note]);
                println!("--tx-notes: {note} — {txid}");
            }
            tick += 1;
            std::thread::sleep(Duration::from_secs_f64(secs));
        }
    });
}

// ---------------------------------------------------------------------------
// --coinjoin-spam: one labeled fan-out join per found block
// ---------------------------------------------------------------------------

/// The --coinjoin-spam label for one block's join.

/// One spendable utxo for a join party: the smallest confirmed-or-not
/// output at least `min_sats` (the round amount plus margin), so the
/// join stays small and the equal outputs it creates are next round's
/// inputs.
/// The most a join leg may burn: the construction has no change
/// output, so a leg's input minus the equal output is FEE. In the
/// real world an input far above the round amount is a catastrophic
/// mistake — a 2 BTC stake utxo once produced a 3.99 BTC fee here —
/// so a party may only join with a utxo inside this cap; otherwise
/// it sits out and the top-up right-sizes it for next block.
/// Mainnet would derive the bound from the fee rate; the demo's
/// tolerance is flat. GnostrCoinjoin.fee_within_cap proves the cap
/// bounds the whole transaction's fee by n × cap.
///
/// REAL-WORLD NOTE (docs/DEMO_VS_REAL.md): in the real flow this
/// window stops being the pool's picker and becomes the ACCEPTANCE
/// policy — each party's wallet matches its own utxos; the pool
/// rejects any submitted leg whose excess exceeds the cap.
const LEG_EXCESS_CAP_SATS: u64 = 50_000;

/// The join's minimum leg margin from the network's own fee estimate
/// (designer): estimatesmartfee on the sidecar (Core's estimator;
/// rbitcoin implements the same RPC), priced over a ~1 kvB join,
/// floored at 1_000 sats and clamped at half the leg-excess cap so
/// the pick window never inverts. A private 1s-block chain has no
/// fee market — Core answers "Insufficient data or no feerate
/// found" — so the fallback is the flat 5_000-sat margin the
/// economy always used.
fn suggested_min_fee_sats() -> u64 {
    const FALLBACK: u64 = 5_000;
    wbtc(None, &["estimatesmartfee", "6"])
        .or_else(|| qbtc(None, &["estimatesmartfee", "6"]))
        .and_then(|t| parse_fee_estimate(&t))
        .unwrap_or(FALLBACK)
}

/// feerate (BTC/kvB) → sats for a ~1 kvB join. None on "insufficient
/// data", a missing or zero rate, or malformed JSON. Pure, tested.
fn parse_fee_estimate(text: &str) -> Option<u64> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    let rate = v["feerate"].as_f64()?;
    if rate <= 0.0 {
        return None;
    }
    let sats = (rate * 1e8).round() as u64;
    Some(sats.clamp(1_000, LEG_EXCESS_CAP_SATS / 2))
}

/// The smallest coin in [min_sats, max_sats] — the join leg pick.
/// Pure and tested; the RPC half is party_utxo.
///
/// REAL-WORLD REUSABLE (docs/DEMO_VS_REAL.md): this window logic is
/// the piece that survives the demo — wallet-side matching and the
/// pool's acceptance check are the same predicate over different
/// coin sources.
fn pick_utxo(
    coins: &[(String, u32, u64)],
    min_sats: u64,
    max_sats: u64,
) -> Option<(String, u32, u64)> {
    coins
        .iter()
        .filter(|(_, _, sats)| *sats >= min_sats && *sats <= max_sats)
        .min_by_key(|(_, _, sats)| *sats)
        .cloned()
}

fn party_utxo(
    wallet: &str,
    min_sats: u64,
    max_sats: u64,
    sidecar: bool,
) -> Option<(String, u32, u64)> {
    let text = ncall(sidecar, Some(wallet), &["listunspent", "0"])?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    // chain::rpc already unwraps the result envelope — this IS the array.
    let coins: Vec<(String, u32, u64)> = v
        .as_array()?
        .iter()
        .filter_map(|u| {
            Some((
                u["txid"].as_str()?.to_string(),
                u["vout"].as_u64()? as u32,
                (u["amount"].as_f64()? * 1e8).round() as u64,
            ))
        })
        .collect();
    pick_utxo(&coins, min_sats, max_sats)
}

pub fn start_coinjoin_spam(chain: &str) {
    if !tx_demo_chains(chain) {
        return;
    }
    if !ensure_note_wallets() {
        eprintln!("note: --coinjoin-spam needs the wallet sidecar — off");
        return;
    }
    println!(
        "--coinjoin-spam: a simulated economy per block — a CoinJoin          of 2-5 of the demo users (membership and amounts vary by          height), ordinary peer payments, and utxo consolidations;          each user signs its own transactions"
    );
    std::thread::spawn(move || {
        let mut last_tip = String::new();
        loop {
            std::thread::sleep(Duration::from_secs(2));
            let tip = match crate::chain::btc(&["getbestblockhash"]) {
                Some(t) => t.trim().to_string(),
                None => continue,
            };
            if tip == last_tip {
                continue;
            }
            last_tip = tip.clone();
            let height: u64 = crate::chain::btc(&["getblockcount"])
                .and_then(|h| h.trim().parse().ok())
                .unwrap_or(0);
            economy_tick(height, &tip);
        }
    });
}

/// One block of the demo economy. All activity is deterministic in
/// the height (see the draw helpers), so every orchestrator replays
/// the same economy and the GUI tells a coherent story: varying
/// CoinJoin membership and sizes, normal users paying each other,
/// and occasional utxo consolidations. Joins pay their excess
/// (inputs minus the equal outputs) as the fee — SIGHASH_SINGLE
/// leaves the excess nowhere else to go; consolidations are
/// zero-fee; peer payments ride the wallet's sendtoaddress.
/// Wallet calls with node fallback: the demo users live on the
/// sidecar (with a Qt mirror); the miner reward wallets live on the
/// Qt node when the GUI is up, otherwise the sidecar. Sidecar first,
/// then Qt.
fn pcall(wallet: Option<&str>, args: &[&str]) -> Option<String> {
    wbtc(wallet, args).or_else(|| qbtc(wallet, args))
}

/// Route a call to the node that OWNS the wallet: the demo users live
/// on the sidecar (Qt holds display-only copies), the miner reward
/// wallets live on whichever node ensure_reward_accounts put them on.
/// Mixing copies is what bit us: two wallet files with the same name
/// but divergent address books produce "Witness program hash
/// mismatch" at signing time.
fn ncall(sidecar: bool, wallet: Option<&str>, args: &[&str]) -> Option<String> {
    if sidecar {
        wbtc(wallet, args)
    } else {
        qbtc(wallet, args)
    }
}

/// A tx label lands in BOTH nodes' copies of the wallet — the GUI
/// lists the Qt node's wallets, the economy spends the sidecar's;
/// same keys, different wallet files, and Core labels are per-file.
fn label_tx_both(wallet: &str, txid: &str, note: &str) {
    let _ = wbtc(Some(wallet), &["settxlabel", txid, note]);
    let _ = qbtc(Some(wallet), &["settxlabel", txid, note]);
}

/// Same for address labels.
fn label_addr_both(wallet: &str, addr: &str, label: &str) {
    let _ = wbtc(Some(wallet), &["setlabel", addr, label]);
    let _ = qbtc(Some(wallet), &["setlabel", addr, label]);
}

/// Does this loaded wallet name belong to a miner's reward account
/// (`miner-N`, optionally `@<pool fingerprint>`)? miner-hd and the
/// demo users are not. Pure for testing.
fn is_miner_reward_wallet(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("miner-") else {
        return false;
    };
    let digits: String =
        rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return false;
    }
    matches!(rest[digits.len()..].chars().next(), None | Some('@'))
}

/// The miner reward wallets currently loaded (either node).
fn miner_reward_wallets() -> Vec<String> {
    pcall(None, &["listwallets"])
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .and_then(|v| {
            v["result"].as_array().map(|a| {
                a.iter()
                    .filter_map(|w| w.as_str().map(String::from))
                    .collect::<Vec<String>>()
            })
        })
        .unwrap_or_default()
        .into_iter()
        .filter(|w| is_miner_reward_wallet(w))
        .collect()
}

/// Which economy scenario this block's join runs: 0 = demo users,
/// 1 = miner-to-miner, 2 = mixed. Deterministic in the height.
fn join_scenario(height: u64) -> u8 {
    match draw(height, "scenario", "join") % 100 {
        d if d < 40 => 0,
        d if d < 75 => 1,
        _ => 2,
    }
}

/// Everyone in today's economy: the deterministic demo users (always
/// the sidecar's copies) plus the loaded miner reward wallets (weight
/// 60 — they mine more than they join), tagged with the node that
/// owns them so every call routes there.
fn participants() -> Vec<(String, u8, bool)> {
    let mut v: Vec<(String, u8, bool)> = DEMO_PARTY_WALLETS
        .iter()
        .map(|(n, _, w)| (n.to_string(), *w, true))
        .collect();
    for m in miner_reward_wallets() {
        // The owner is whichever node actually loads the wallet.
        let sidecar = wbtc(Some(&m), &["getwalletinfo"]).is_some();
        v.push((m, 60, sidecar));
    }
    v
}

fn economy_tick(height: u64, tip: &str) {
    let everyone = participants();
    run_coinjoin(height, tip, &everyone);
    for (name, weight, sidecar) in &everyone {
        if pays_peer(height, name, *weight) {
            peer_payment(height, name, &everyone);
        }
        maybe_consolidate(height, name, *sidecar);
    }
}

/// The block's CoinJoin, drawn from the scenario's candidate set:
/// the parties whose join draw lands under their weight (some blocks
/// have none — that is fine, the ordinary activity still runs).
///
/// DEMO SCAFFOLDING (docs/DEMO_VS_REAL.md): this whole driver — the
/// scenario draw, the RPC wallets, the faucet top-up — is the test
/// harness. The DESIGN is the transaction shape it produces (see
/// build_join): SIGHASH_SINGLE legs, index alignment, no orchestrator
/// output, excess-is-fee, the leg cap, the anchor outside every
/// signature. In the real flow the pool publishes the round and
/// accepts legs; it does not drive the parties.
/// Each party contributes one utxo of at least the round amount plus
/// margin — and at most LEG_EXCESS_CAP_SATS above it: no change
/// output exists, so an input far above the amount would burn its
/// excess as fee, a real-world mistake, never a join. Each party
/// receives an equal output at the same index (SIGHASH_SINGLE:
/// each signature commits to the input set and the signer's own output
/// only); the excess is the transaction fee, collected by the block
/// producer through the coinbase — no coordinator output exists.
/// Parties without a qualifying utxo get a right-sized top-up so the
/// economy keeps turning.
fn run_coinjoin(height: u64, tip: &str, everyone: &[(String, u8, bool)]) {
    let scenario = join_scenario(height);
    let label = match scenario {
        0 => "users",
        1 => "miners",
        _ => "mixed",
    };
    // The economy's own peer payments pick the smallest utxos too, so
    // a join's pick can be spent between listing and signing — retry
    // once with fresh picks before giving the block up.
    let mut last_err = String::new();
    for _attempt in 0..2 {
        match build_join(height, tip, scenario, everyone) {
            Ok(built) => {
                return submit_join(height, tip, scenario, label, built);
            }
            Err(e) => last_err = e,
        }
    }
    if !last_err.is_empty() {
        eprintln!(
            "--coinjoin-spam: block {height} {label} join aborted: {last_err}"
        );
    }
}

/// Assemble and sequentially sign one join. Err carries WHY (for the
/// abort line); the caller retries on races. Ok carries the signed
/// hex, the joining party names (for labels), and the equal amount.
///
/// MIXED (docs/DEMO_VS_REAL.md): the transaction this builds is THE
/// DESIGN — ordered equal outputs at the input indices, SIGHASH_SINGLE
/// per leg, the excess as fee, the memo anchor last. The way it is
/// driven here — the pool's own RPC wallets, the faucet top-up, the
/// height draws — is DEMO SCAFFOLDING. Read the construction, not the
/// driving.
fn build_join(
    height: u64,
    tip: &str,
    scenario: u8,
    everyone: &[(String, u8, bool)],
) -> Result<(String, Vec<String>, u64), String> {
    let candidates: Vec<&(String, u8, bool)> = everyone
        .iter()
        .filter(|(n, _, _)| match scenario {
            0 => !is_miner_reward_wallet(n),
            1 => is_miner_reward_wallet(n),
            _ => true,
        })
        .collect();
    let amount = join_amount_sats(height);
    let min_fee = suggested_min_fee_sats();
    let mut parties: Vec<(String, (String, u32, u64), bool)> = Vec::new();
    let mut total_in = 0u64;
    for (name, weight, sidecar) in candidates {
        if !joins_coinjoin(height, name, *weight) {
            continue;
        }
        match party_utxo(
            name,
            amount + min_fee,
            amount + LEG_EXCESS_CAP_SATS,
            *sidecar,
        ) {
            Some(u) => {
                total_in += u.2;
                parties.push((name.clone(), u, *sidecar));
            }
            None => {
                // DEMO SCAFFOLDING (docs/DEMO_VS_REAL.md): the economy
                // refills the party RIGHT-SIZED — the round amount
                // plus a small margin, so the new utxo fits the
                // leg-excess cap — and it joins next block. The real
                // top-up is self-service: the party splits its own
                // coins to the published window.
                let addr = ncall(*sidecar, Some(name), &["getnewaddress"]);
                if let Some(a) = addr {
                    if let Some(txid) = pcall(
                        Some("miner-hd"),
                        &[
                            "sendtoaddress",
                            &a,
                            &format!("{:.8}", (amount + 25_000) as f64 / 1e8),
                            "",
                            "",
                            "true",
                        ],
                    ) {
                        let note = format!(
                            "top-up {} (economy refill)",
                            short_name(name)
                        );
                        let txid = txid.trim_matches('"').to_string();
                        label_tx_both("miner-hd", &txid, &note);
                        label_tx_both(name, &txid, &note);
                    }
                }
            }
        }
    }
    if parties.len() < 2 {
        return Err(format!("only {} parties", parties.len()));
    }
    let inputs: String = {
        let arr: Vec<String> = parties
            .iter()
            .map(|(_, (txid, vout, _), _)| {
                format!("{{\"txid\":\"{txid}\",\"vout\":{vout}}}")
            })
            .collect();
        format!("[{}]", arr.join(","))
    };
    // Party addresses first: each party's equal output pays a fresh
    // address, and the same address resolves the party's pubkey for
    // its sealed memo (getaddressinfo — the wallet proves ownership).
    let mut legs: Vec<(String, bool, String, Option<secp256k1::PublicKey>)> =
        Vec::new();
    for (name, _, sidecar) in &parties {
        let a = ncall(*sidecar, Some(name), &["getnewaddress"]).ok_or_else(
            || format!("{} getnewaddress failed", short_name(name)),
        )?;
        label_addr_both(name, &a, "coinjoin join");
        let pk = ncall(*sidecar, Some(name), &["getaddressinfo", &a])
            .and_then(|r| {
                serde_json::from_str::<serde_json::Value>(&r)
                    .ok()
                    .and_then(|j| j["pubkey"].as_str().map(String::from))
            })
            .and_then(|h| hex_decode(&h))
            .and_then(|b| secp256k1::PublicKey::from_slice(&b).ok());
        legs.push((name.clone(), *sidecar, a, pk));
    }
    // The anchor payload is the memo section (jobs::memo): the tip,
    // the scenario-1 plaintext miner memo (designer: plaintext stays,
    // for now), and one sealed memo per party — the section exceeds
    // Core's 80-byte standardness envelope, admissible only because
    // the pool mines its own blocks (same rule as the sealed entity
    // anchors, jobs::wiring). The memo CONTENT is DEMO SCAFFOLDING —
    // a deterministic placeholder ({v, party, height, amount_sats,
    // note}) pending the designer's spec; the sealing mechanism and
    // the codec are the design. A party whose pubkey does not resolve
    // is skipped (trace-visible), never a join failure — the
    // wiring.rs rule.
    let tip_bytes = hex_decode(tip).ok_or("tip hex decode failed")?;
    let tip_arr: [u8; 32] = tip_bytes
        .try_into()
        .map_err(|_| "tip is not 32 bytes".to_string())?;
    let plaintext = if scenario == 1 {
        let names: Vec<String> =
            parties.iter().map(|(n, _, _)| n.clone()).collect();
        Some(miner_memo(height, &names))
    } else {
        None
    };
    let mut memos: Vec<(secp256k1::PublicKey, Vec<u8>)> = Vec::new();
    for (name, _, _, pk) in &legs {
        match pk {
            Some(pk) => {
                let memo = serde_json::json!({
                    "v": 1,
                    "party": short_name(name),
                    "height": height,
                    "amount_sats": amount,
                    "note": "placeholder pending designer content",
                });
                memos.push((*pk, memo.to_string().into_bytes()));
            }
            None => log::debug!(
                "coinjoin: no pubkey for {} — memo skipped",
                short_name(name)
            ),
        }
    }
    let section = crate::jobs::memo::build_section(
        &crate::jobs::memo::demo_pool_memo_key(),
        &tip_arr,
        height,
        // The assembler's grind field, written 0: a delegated miner
        // increments it to re-root the merkle tree without touching
        // a leg signature (zero_tail_irrelevant, proven live in E1).
        Some(0),
        plaintext.as_deref().map(str::as_bytes),
        &memos,
    )
    .map_err(|e| format!("memo section: {e}"))?;
    let data = hex_encode(&section);
    // SIGHASH_SINGLE construction (designer): input i pairs with
    // output i. Outputs are an ORDERED array — each party's equal
    // output at the SAME index as their input, the zero-value
    // OP_RETURN last (committed by no signature, carrying nothing).
    // No coordinator output exists: the excess over the equal outputs
    // is the transaction FEE, collected by whoever mines the block
    // through the coinbase — value flows by consensus, never to a
    // beneficiary named in the transaction.
    let mut out_arr: Vec<serde_json::Value> = Vec::new();
    for (_, _, a, _) in &legs {
        let mut m = serde_json::Map::new();
        // Fixed-point string, same as the top-up call above: Core
        // parses string amounts exactly (AmountFromValue), so no
        // f64 round-trip ever touches money.
        m.insert(
            a.clone(),
            serde_json::json!(format!("{:.8}", amount as f64 / 1e8)),
        );
        out_arr.push(serde_json::Value::Object(m));
    }
    out_arr.push(serde_json::json!({ "data": data }));
    let fee_sats = total_in - amount * parties.len() as u64;
    let outputs_json = serde_json::Value::Array(out_arr).to_string();
    let raw = pcall(
        Some("miner-hd"),
        &["createrawtransaction", &inputs, &outputs_json],
    )
    .ok_or("createrawtransaction failed")?;
    log::debug!(
        "coinjoin: {} parties, {} sats each, fee {fee_sats} sats to the \
         block producer",
        parties.len(),
        amount
    );
    // Each party signs ONLY its own input, SIGHASH_SINGLE: the
    // signature commits to the shared input set and to that party's
    // own equal output at the same index — nothing else. No
    // whole-transaction consent, nothing a builder can redirect
    // (GnostrCoinjoin). Sequential composition still holds: Core
    // preserves signatures already present.
    let mut hex_tx = raw;
    for (name, _, sidecar) in &parties {
        let resp = ncall(
            *sidecar,
            Some(name),
            &["signrawtransactionwithwallet", &hex_tx, "[]", "SINGLE"],
        );
        hex_tx = match resp {
            Some(r) => {
                // chain::rpc already unwraps the envelope: the object
                // IS the result — {"hex": ..., "complete": ...}.
                let v: serde_json::Value =
                    serde_json::from_str(&r).unwrap_or_default();
                v["hex"].as_str().map(String::from).ok_or_else(|| {
                    let err = v["error"]["message"]
                        .as_str()
                        .unwrap_or("no hex in sign result");
                    format!("{} could not sign: {err}", short_name(name))
                })?
            }
            None => return Err(format!("{} gave no answer", short_name(name))),
        };
    }
    let names: Vec<String> =
        parties.iter().map(|(n, _, _)| n.clone()).collect();
    Ok((hex_tx, names, amount))
}

/// Broadcast the signed join and label every involved wallet (on both
/// nodes — the GUI reads the Qt copies).
fn submit_join(
    height: u64,
    tip: &str,
    scenario: u8,
    label: &str,
    built: (String, Vec<String>, u64),
) {
    let (hex_tx, names, _amount) = built;
    // Submit through the SIDECAR — the node whose wallets fund the
    // join — not the chain node: the sidecar's mempool then marks the
    // inputs spent IMMEDIATELY, so the next tick's payments and joins
    // (which pick utxos from these same wallets) can never re-select
    // them. Submitting to rbitcoin instead left a relay-lag window,
    // and on the 1s cadence the next tick routinely double-spent the
    // join's inputs with a fee-paying tx — the zero-fee, RBF-signaling
    // join got replaced and the wallets showed it CONFLICTED (the
    // designer's alice-wallet report). The sidecar relays to rbitcoin
    // for mining; both accept zero fee.
    let out = crate::jobs::submit::submit_with_retry(
        &[crate::jobs::submit::Endpoint::Rpc {
            port: WALLET_RPC_PORT,
        }],
        &hex_tx,
        2,
        Duration::from_secs(3),
    );
    if out.accepted {
        let txid = out.txid.unwrap_or_else(|| "txid?".to_string());
        let who = names
            .iter()
            .map(|n| short_name(n))
            .collect::<Vec<_>>()
            .join("+");
        // The label carries the OP_RETURN payload (the GUI user gets
        // the memo / the block report without decoding hex).
        let note = if scenario == 1 {
            format!(
                "coinjoin height {height} ({label}) · {who} in → {} \
                 equal outs · {} · opreturn {tip}",
                names.len(),
                miner_memo(height, &names)
            )
        } else {
            format!(
                "coinjoin height {height} ({label}) · {who} in → {} \
                 equal outs · opreturn {tip}",
                names.len()
            )
        };
        for name in &names {
            label_tx_both(name, &txid, &note);
        }
        label_tx_both("miner-hd", &txid, &note);
        println!("--coinjoin-spam: {note} — {txid}");
    } else {
        eprintln!(
            "--coinjoin-spam: block {height} {label} join rejected: {}",
            out.detail
        );
    }
}

/// A miner's display name drops the @fingerprint suffix.
fn short_name(wallet: &str) -> String {
    match wallet.split_once('@') {
        Some((base, _)) => base.to_string(),
        None => wallet.to_string(),
    }
}

/// Miner-to-miner memos ride the miner-scenario join's OP_RETURN after
/// the 32-byte tip report: "<from>-><to>: <phrase>", deterministic in
/// the height so every orchestrator writes the same memo. Realistic
/// chatter — the public column of the matrix can read them with
/// getrawtransaction; the private meaning is pool-internal.
const MINER_MEMOS: [&str; 6] = [
    "payout received, thanks",
    "shares look fair this window",
    "next split per the scores",
    "consolidating my dust",
    "good job on that block",
    "watch the time drift",
];

/// DEMO SCAFFOLDING (docs/DEMO_VS_REAL.md): the plaintext miner memo
/// is demo chatter — deterministic phrases so the GUI tells a story.
/// The sealed per-party memos (jobs::memo) are the design; this slot
/// stays plaintext only until the designer's content spec lands.
fn miner_memo(height: u64, names: &[String]) -> String {
    let phrase = MINER_MEMOS
        [(draw(height, "memo", "miners") as usize) % MINER_MEMOS.len()];
    let from = names
        .first()
        .map(|n| short_name(n))
        .unwrap_or_else(|| "miner".into());
    let to = names
        .get(1)
        .map(|n| short_name(n))
        .unwrap_or_else(|| "pool".into());
    format!("{from}->{to}: {phrase}")
}

#[cfg(test)]
fn hex_memo(text: &str) -> String {
    hex_encode(text.as_bytes())
}

fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// An ordinary payment: the party sends a small amount to a
/// deterministic peer — normal-wallet behavior between joins.
/// DEMO SCAFFOLDING (docs/DEMO_VS_REAL.md): economy color, not the
/// design — it exists so the demo chain looks lived-in.
fn peer_payment(height: u64, from: &str, everyone: &[(String, u8, bool)]) {
    let peers: Vec<(&str, bool)> = everyone
        .iter()
        .map(|(n, _, s)| (n.as_str(), *s))
        .filter(|(n, _)| *n != from)
        .collect();
    let (to, to_sidecar) =
        peers[(draw(height, from, "peer") as usize) % peers.len()];
    let amount = pay_amount_sats(height);
    let addr = match ncall(to_sidecar, Some(to), &["getnewaddress"]) {
        Some(a) => a,
        None => return,
    };
    label_addr_both(to, &addr, &format!("from {from}"));
    let from_sidecar = wbtc(Some(from), &["getwalletinfo"]).is_some()
        || !qbtc(Some(from), &["getwalletinfo"]).is_some();
    let sent = ncall(
        from_sidecar,
        Some(from),
        &[
            "sendtoaddress",
            &addr,
            &format!("{:.8}", amount as f64 / 1e8),
            "",
            "",
            "true",
        ],
    );
    if let Some(txid) = sent {
        let note = format!(
            "{} -> {} · {} sats",
            capitalize(from),
            capitalize(to),
            amount
        );
        // Both wallets carry the label — the GUI shows origin on the
        // receiving side as it lands.
        label_tx_both(from, &txid, &note);
        label_tx_both(to, &txid, &note);
        println!("--coinjoin-spam: pay {note} — {txid}");
    }
}

/// A consolidation: with several small utxos, the party sweeps up to
/// six of them into one self output (zero fee) — normal-wallet hygiene.
/// DEMO SCAFFOLDING (docs/DEMO_VS_REAL.md): economy color; in the real
/// flow consolidating/splitting to the published window is the
/// party's own job before a round.
fn maybe_consolidate(height: u64, name: &str, sidecar: bool) {
    if !consolidates(height, name) {
        return;
    }
    let text = match ncall(sidecar, Some(name), &["listunspent", "0"]) {
        Some(t) => t,
        None => return,
    };
    let v: serde_json::Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(_) => return,
    };
    let mut coins: Vec<(String, u32, u64)> = v
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|u| {
                    Some((
                        u["txid"].as_str()?.to_string(),
                        u["vout"].as_u64()? as u32,
                        (u["amount"].as_f64()? * 1e8).round() as u64,
                    ))
                })
                .collect()
        })
        .unwrap_or_default();
    coins.retain(|(_, _, sats)| *sats >= 1_000);
    if coins.len() < 4 {
        return;
    }
    coins.sort_by_key(|(_, _, sats)| *sats);
    let take: Vec<_> = coins.into_iter().take(6).collect();
    let total: u64 = take.iter().map(|(_, _, s)| s).sum();
    let inputs = format!(
        "[{}]",
        take.iter()
            .map(|(t, v, _)| format!("{{\"txid\":\"{t}\",\"vout\":{v}}}"))
            .collect::<Vec<_>>()
            .join(",")
    );
    let self_addr = match ncall(sidecar, Some(name), &["getnewaddress"]) {
        Some(a) => a,
        None => return,
    };
    let outputs = format!("{{\"{}\":{:.8}}}", self_addr, total as f64 / 1e8);
    let raw =
        match pcall(Some(name), &["createrawtransaction", &inputs, &outputs]) {
            Some(r) => r,
            None => return,
        };
    // chain::rpc unwraps the envelope — the object IS the result.
    let signed =
        ncall(sidecar, Some(name), &["signrawtransactionwithwallet", &raw])
            .and_then(|r| {
                serde_json::from_str::<serde_json::Value>(&r)
                    .ok()
                    .and_then(|j| j["hex"].as_str().map(String::from))
            });
    if let Some(hex) = signed {
        let out = crate::jobs::submit::submit_with_retry(
            &[crate::jobs::submit::Endpoint::Rpc { port: RPC_PORT }],
            &hex,
            1,
            Duration::from_secs(3),
        );
        if out.accepted {
            let txid = out.txid.unwrap_or_else(|| "txid?".to_string());
            let note = format!(
                "{}: consolidate {} utxos → 1",
                capitalize(name),
                take.len()
            );
            label_tx_both(name, &txid, &note);
            println!("--coinjoin-spam: {note} — {txid}");
        }
    }
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

// ---------------------------------------------------------------------------
// --gui: Qt node for watching the miner-N reward wallets
// ---------------------------------------------------------------------------

/// The --gui Qt node's datadir (its own, so both nodes can be up at once).
/// Local to the checkout by default, like the main node's ./data.
pub fn qt_datadir() -> String {
    std::env::var("BITCOIN_QT_DATADIR")
        .unwrap_or_else(|_| "./data-qt".to_string())
}

pub fn start_gui(
    net: ChainNet,
    challenge: &str,
    mempool_mb: u32,
) -> Option<String> {
    // BITCOIN_QT_BIN wins; on testnet5 the in-tree t5 build is REQUIRED
    // (stock Core answers "Unknown chain testnet5" and dies, and a silent
    // fallback would open a regtest GUI against a testnet5 mesh). Missing
    // t5 build = loud error with the build recipe, no fallback.
    let t5_gui = root().join("testnet5/build/bin/bitcoin-gui");
    if net == ChainNet::Testnet5
        && std::env::var("BITCOIN_QT_BIN")
            .ok()
            .filter(|p| !p.is_empty())
            .is_none()
        && !t5_gui.exists()
    {
        eprintln!(
            "error: --gui on testnet5 needs the in-tree t5 build:\n\x20       \
             testnet5/build/bin/bitcoin-gui is missing.\n\x20       Build it: \
             git submodule update --init testnet5 && \\\n\x20         \
             (cd testnet5 && cmake -B build && cmake --build build)\n\x20       \
             or point BITCOIN_QT_BIN at a testnet5-capable bitcoin-gui."
        );
        return None;
    }
    let qt_bin = std::env::var("BITCOIN_QT_BIN")
        .ok()
        .filter(|p| !p.is_empty())
        .or_else(|| {
            (net == ChainNet::Testnet5 && t5_gui.exists())
                .then(|| t5_gui.to_string_lossy().to_string())
        })
        .or_else(|| {
            let local = root().join("bin/bitcoin-qt");
            local.exists().then(|| local.to_string_lossy().to_string())
        })
        .or_else(|| util::run("which", &["bitcoin-qt"]))
        .unwrap_or_default();
    if qt_bin.is_empty() || !Path::new(&qt_bin).exists() {
        eprintln!("warning: bitcoin-qt not found (PATH or in-tree bundle)");
        eprintln!(
            "         run `make install-gui` or set BITCOIN_QT_BIN to a \
             bitcoin-qt path."
        );
        return None;
    }
    // bitcoin-qt answers -version, not -V.
    util::log_sidecar_version(
        "sidecar bitcoin-qt",
        Path::new(&qt_bin),
        "-version",
    );
    let qt_datadir = core_datadir(Path::new(&qt_datadir()), net, challenge)
        .to_string_lossy()
        .to_string();
    // bitcoin-qt (unlike bitcoind -daemon) refuses a missing datadir.
    if let Err(e) = std::fs::create_dir_all(&qt_datadir) {
        eprintln!("warning: could not create Qt datadir {qt_datadir}: {e}");
        return None;
    }
    let cli_datadir = qt_datadir.clone();
    let chain_arg = format!("-chain={}", net.as_str());
    // The CLI must know the chain too: stock Core answers "Unknown chain
    // testnet5" and dies, which used to stall this wait for the full 90s
    // and leave the GUI without reward wallets (core_bin picks the in-tree
    // t5 build on testnet5).
    let cli_bin = core_bin("bitcoin-cli", net)
        .unwrap_or_else(|| "bitcoin-cli".to_string());
    let cli = move |args: &[&str]| -> Option<String> {
        let mut a: Vec<String> = vec![
            chain_arg.clone(),
            format!("-datadir={cli_datadir}"),
            format!("-rpcuser={RPC_USER}"),
            format!("-rpcpassword={RPC_PASSWORD}"),
            format!("-rpcport={QT_RPC_PORT}"),
            // bitcoin-cli's default client timeout is 900s: a Qt that
            // accepts the connection but stalls (wallet lock convoy,
            // early init) parked start_gui — and with it the whole
            // mesh boot — for minutes (sampled live in the
            // one-verified-miner session). Bound every call.
            "-rpcclienttimeout=30".to_string(),
        ];
        a.extend(args.iter().map(|s| s.to_string()));
        let aref: Vec<&str> = a.iter().map(String::as_str).collect();
        util::run(&cli_bin, &aref)
    };

    // A Qt on this datadir already holds the lock: attach when its RPC
    // answers; otherwise it is stale (e.g. started without -server=1) — kill
    // it and relaunch below.
    let bin_name = Path::new(&qt_bin)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "bitcoin-qt".into());
    let qt_pat = format!("{bin_name}.*-datadir={qt_datadir}");
    let qt_alive =
        || util::run("pgrep", &["-f", &qt_pat]).is_some_and(|p| !p.is_empty());
    let mut attached = false;
    if qt_alive() {
        for _ in 0..5 {
            if cli(&["getblockchaininfo"]).is_some() {
                attached = true;
                break;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
        if attached {
            println!("Qt node already running on {qt_datadir} — attaching.");
        } else {
            println!(
                "stale Qt node holds {qt_datadir} (RPC dead) — restarting it."
            );
            let _ = Command::new("pkill").args(["-f", &qt_pat]).status();
            for _ in 0..10 {
                if !qt_alive() {
                    break;
                }
                std::thread::sleep(Duration::from_secs(1));
            }
        }
    }
    if !attached && util::port_in_use(QT_RPC_PORT) {
        println!(
            "Qt node RPC port {QT_RPC_PORT} already in use — attaching to the running GUI."
        );
        attached = true;
    }
    if !attached {
        let logf = std::fs::File::create(root().join("qt-node.log")).ok()?;
        // Priority policy (keep in sync with cpu_miner::start_cpu_miner and
        // sidecars::start_hashrate): the Qt node is UI chrome plus a regtest
        // full node whose work is trivial — it runs niced so that under CPU
        // contention the quorum pipeline (hashrate verification, time sync,
        // kubo heartbeats) and the share/template path (pool server, TP
        // bitcoinds, chain node) always win. Nice only matters under load;
        // on a quiet machine the GUI is unaffected.
        let mut qt_cmd = if cfg!(unix) {
            let mut c = Command::new("nice");
            c.arg("-n").arg("10").arg(&qt_bin);
            c
        } else {
            Command::new(&qt_bin)
        };
        let mut qt_argv: Vec<String> = Vec::new();
        if net == ChainNet::Testnet5 {
            if let Some(conf) = testnet5_example_conf() {
                qt_argv.push(conf);
            }
        }
        let core_log = match log::max_level() {
            log::LevelFilter::Trace => Some("trace"),
            log::LevelFilter::Debug => Some("debug"),
            _ => None,
        };
        qt_argv.extend(core_node_argv(
            net,
            Path::new(&qt_datadir),
            true,
            QT_P2P_PORT,
            QT_RPC_PORT,
            challenge,
            mempool_mb,
            core_log,
        ));
        match qt_cmd
            .args(&qt_argv)
            .stdout(logf.try_clone().ok()?)
            .stderr(logf)
            .spawn()
        {
            Ok(child) => {
                track(&child);
                println!("Qt node launching: {qt_bin}");
                println!(
                    "  datadir: {qt_datadir} (explicit, overrides any default)"
                );
            }
            Err(e) => {
                eprintln!("warning: could not launch bitcoin-qt: {e}");
                return None;
            }
        }
    }
    // Wait for the GUI's RPC (the orchestrator creates the miner-N reward
    // wallets on it via ensure_reward_accounts), and peer it onto the main
    // node's chain so it sees the pool's blocks.
    for _ in 0..90 {
        if cli(&["getblockchaininfo"]).is_some() {
            break;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    if cli(&["getblockchaininfo"]).is_none() {
        eprintln!(
            "warning: Qt node RPC did not come up; reward wallets unavailable in the GUI."
        );
    }
    // Peer the GUI node onto the main node's chain.
    let _ = cli(&["addnode", &format!("127.0.0.1:{}", net.p2p_port()), "add"]);
    // The GUI also gets the test-vector HD wallet: the bootstrap coins
    // show next to the miner-N reward wallets.
    ensure_qt_hd_wallet(net);
    // The demo parties live in the GUI too: same deterministic branches
    // as the sidecar copies (ensure_note_wallets may have run before
    // the Qt RPC was up).
    for (name, branch, _) in DEMO_PARTY_WALLETS {
        let _ = ensure_party_wallet_on(
            &|wallet, args| qbtc(wallet, args),
            "Qt GUI node",
            name,
            branch,
        );
    }
    None
}

/// One reward-account wallet per miner, for the consensus-driven coinbase
/// split (docs/DECENTRALIZED_MINING_STRATEGY.md): wallet `miner-N` on the
/// accounting node collects miner-N's share of the block reward, so the
/// split is auditable per miner instead of landing in one pooled wallet.
/// The wallets live on the --gui Qt node when it is up (a wallet dir can be
/// loaded by only one node, and the GUI must list them) and otherwise on
/// the wallet sidecar. The miner -> address map is (re)written to
/// `ipfs_home()/reward-accounts.json` for the payout path to consume.
/// One reward-account wallet per miner, NAMED BY THE MINER'S MESH IDENTITY
/// (`miner-N@<pool fingerprint>` — pass idents, not plain names): the wallet
/// is the miner's economic identity, and the fingerprint makes it
/// attributable on the Qt GUI across machines. The same ident keys
/// `reward-accounts.json`, which `start_reward_split` joins against the
/// pools' `<pool-ident>.scores` files.
pub fn ensure_reward_accounts(
    miner_names: &[String],
    on_qt: bool,
    ipfs_home: &Path,
    net: ChainNet,
) {
    if miner_names.is_empty() {
        return;
    }
    let node = if on_qt {
        "Qt GUI node"
    } else {
        "wallet sidecar"
    };
    let call = |wallet: Option<&str>, args: &[&str]| -> Option<String> {
        if on_qt {
            qbtc(wallet, args)
        } else {
            wbtc(wallet, args)
        }
    };
    if call(None, &["getblockchaininfo"]).is_none() {
        eprintln!("note: reward accounts skipped — {node} RPC not answering");
        return;
    }
    let mut accounts = serde_json::Map::new();
    for (i, name) in miner_names.iter().enumerate() {
        // createwallet errors when the wallet already exists (a previous
        // run persisted it in the datadir) — load it instead.
        if call(None, &["createwallet", name]).is_none() {
            let _ = call(None, &["loadwallet", name]);
        }
        // Regtest keeps the historical getnewaddress behavior. Testnet5
        // derives each miner's reward address from the committed test-vector
        // account at m/44'/1'/0'/0/<i> (descriptor `wpkh(<acct>/0/<i>)`), so
        // the coins are never lost: the account xprv in this file spends
        // them, and re-running derives the same addresses again.
        let addr = match net {
            ChainNet::Regtest => call(Some(name), &["getnewaddress"]),
            ChainNet::Testnet5 | ChainNet::Signet => {
                deterministic_reward_address(&call, name, i)
            }
        };
        match addr {
            Some(addr) => {
                println!("reward account {name}: {addr} ({node})");
                accounts.insert(name.clone(), addr.into());
            }
            None => eprintln!(
                "warning: could not open miner wallet '{name}' on the {node}"
            ),
        }
    }
    if !accounts.is_empty() {
        let path = ipfs_home.join("reward-accounts.json");
        if let Err(e) = std::fs::write(
            &path,
            serde_json::to_string_pretty(&serde_json::Value::Object(accounts))
                .unwrap_or_default(),
        ) {
            eprintln!("warning: could not write {}: {e}", path.display());
        }
    }
}

/// Derive miner `i`'s deterministic testnet5 reward address from the
/// committed test-vector account (`m/44'/1'/0'/0/<i>`, descriptor
/// `wpkh(<acct>/0/<i>)`) and import the key into the miner wallet:
/// `getdescriptorinfo` checksums the descriptor, `importdescriptors` makes
/// the wallet spend it, `deriveaddresses` returns the tb1q address. The
/// committed account xprv is the recovery path — the wallet is convenience.
fn deterministic_reward_address(
    call: &impl Fn(Option<&str>, &[&str]) -> Option<String>,
    wallet: &str,
    index: usize,
) -> Option<String> {
    let probe = format!("wpkh({HD_ACCOUNT_XPRV}/0/{index})");
    let info = call(None, &["getdescriptorinfo", &probe])?;
    let desc = serde_json::from_str::<serde_json::Value>(&info).ok()?
        ["descriptor"]
        .as_str()?
        .to_string();
    let imports = serde_json::json!([{
        "desc": desc,
        "timestamp": "now",
        "label": "testnet5 deterministic reward",
    }])
    .to_string();
    let _ = call(Some(wallet), &["importdescriptors", &imports]);
    let derived = call(None, &["deriveaddresses", &desc])?;
    serde_json::from_str::<serde_json::Value>(&derived)
        .ok()?
        .as_array()?
        .first()?
        .as_str()
        .map(str::to_string)
}

/// Aggregate the pools' verified hashrate-scores (their `<pool>.scores`
/// sidecar files) into the coinbase split the pool server reads (docs/
/// DECENTRALIZED_MINING_STRATEGY.md): each miner's weight is its median
/// verified H/s across pools over the total. Miners without a fresh score
/// (nothing verified in the last 3 minutes) or without a reward-account
/// address are not paid; when nobody is eligible the split file is removed
/// and the pool pays the single configured address again.
///
/// Pure aggregation, split out of the loop below so the payout math is
/// unit-testable without timers or the filesystem: `pool_scores` is each
/// pool's raw scores-file text keyed by pool name, `accounts` the miner ->
/// reward address map. Returns (miner, address, median H/s) sorted by miner
/// for a stable summary line.
fn aggregate_rates(
    pool_scores: &[(String, String)],
    accounts: &std::collections::HashMap<String, String>,
    now: f64,
    stale_after: f64,
    run_start: f64,
) -> Vec<(String, String, f64)> {
    // Verified rates per miner, one entry per pool's attestation.
    let mut by_miner: std::collections::HashMap<String, Vec<f64>> =
        std::collections::HashMap::new();
    for (_, text) in pool_scores {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(text) else {
            continue;
        };
        let Some(entries) = v.as_object() else {
            continue;
        };
        for (miner, e) in entries {
            let (Some(hr), Some(ts)) =
                (e["hashrate"].as_f64(), e["ts"].as_f64())
            else {
                continue;
            };
            if now - ts > stale_after {
                continue;
            }
            // Verification must be THIS run's (designer: percentages on
            // the terminal mean verified hashrate — a restarted run
            // showing instant splits from the PREVIOUS run's .scores
            // files, up to stale_after old, put miners in the quorum
            // with no current-run verification). The .scores files
            // persist in .gnostr across restarts; only attestations
            // stamped after this run started count.
            if ts < run_start {
                continue;
            }
            by_miner.entry(miner.clone()).or_default().push(hr);
        }
    }

    let mut rates: Vec<(String, String, f64)> = Vec::new();
    for (miner, mut hrs) in by_miner {
        hrs.sort_by(f64::total_cmp);
        let mid = hrs.len() / 2;
        let median = if hrs.len() % 2 == 1 {
            hrs[mid]
        } else {
            (hrs[mid - 1] + hrs[mid]) / 2.0
        };
        if median <= 0.0 {
            continue;
        }
        let Some(addr) = accounts.get(&miner) else {
            continue;
        };
        rates.push((miner, addr.clone(), median));
    }
    rates.sort_by(|a, b| a.0.cmp(&b.0));
    rates
}

pub fn start_reward_split(
    pool_names: Vec<String>,
    ipfs_home: PathBuf,
    debug: bool,
    net: ChainNet,
    challenge: &str,
) {
    if pool_names.is_empty() {
        return;
    }
    let stale_after = if debug { 60.0 } else { 180.0 };
    let interval = if debug { 2 } else { 10 };
    let kick_addr = net.payout_addr().to_string();
    // The kick block unfreezes the TP's template activation after the
    // quorum hold (the TP only emits SetNewPrevHash on a tip change) — on
    // any chain rbitcoin can mint, not just regtest. Without it a fresh
    // custom signet verifies the quorum and then starves: no new template,
    // no jobs, no blocks.
    let kick = net.pool_mintable(challenge);
    std::thread::spawn(move || {
        let mut last_summary = String::new();
        let mut first_score_at: Option<f64> = None;
        // The run's birth: only attestations at or after this instant
        // may put a miner in the split (see aggregate_rates).
        let run_start = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs_f64();
        loop {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs_f64();

            // Verified rates per miner, one raw scores file per pool.
            let mut pool_scores: Vec<(String, String)> = Vec::new();
            for p in &pool_names {
                if let Ok(text) = std::fs::read_to_string(
                    ipfs_home.join(format!("{p}.scores")),
                ) {
                    pool_scores.push((p.clone(), text));
                }
            }

            // Miner name -> reward-account address (created at spin-up).
            let accounts: std::collections::HashMap<String, String> =
                std::fs::read_to_string(ipfs_home.join("reward-accounts.json"))
                    .ok()
                    .and_then(|t| serde_json::from_str(&t).ok())
                    .unwrap_or_default();

            let rates = aggregate_rates(
                &pool_scores,
                &accounts,
                now,
                stale_after,
                run_start,
            );
            // Miners with at least one fresh, payable score — the quorum-hold
            // view: every miner with a reward account must be in this set.
            let scored: std::collections::HashSet<String> =
                rates.iter().map(|(m, _, _)| m.clone()).collect();

            // Debug quorum: once the first miner is verified, hold the
            // announcement until EVERY miner with a reward account has a
            // fresh score — up to 45s more (a few measurement rounds) —
            // so the single announced split is the full quorum, not
            // whoever happened to attest first. Anchored to the first
            // score, not to aggregator start (mesh boot takes most of
            // the lead time).
            let complete = accounts.is_empty()
                || accounts.keys().all(|m| scored.contains(m));
            if !complete && last_summary.is_empty() {
                let first = *first_score_at.get_or_insert(now);
                if !debug || now - first < 45.0 {
                    std::thread::sleep(Duration::from_secs(interval));
                    continue;
                }
            }
            if complete {
                first_score_at = None;
            }

            let rates = aggregate_rates(
                &pool_scores,
                &accounts,
                now,
                stale_after,
                run_start,
            );
            let total: f64 = rates.iter().map(|(_, _, r)| r).sum();

            let path = coinbase_outputs_path(&ipfs_home);
            if total <= 0.0 || rates.is_empty() {
                let _ = std::fs::remove_file(&path);
            } else {
                let outputs: Vec<_> = rates
                    .iter()
                    .map(|(m, a, r)| {
                        // INTEGER milli-H/s weights: the pool's coinbase
                        // split is exact integer arithmetic end to end
                        // (machine-checked — pleblottery::coinbase_spec).
                        // Unnormalized; the pool divides by the total.
                        serde_json::json!({
                            "miner": m,
                            "address": a,
                            "weight": (r * 1000.0).round() as u64,
                        })
                    })
                    .collect();
                let body = serde_json::json!({ "updated": now, "outputs": outputs, "total_hashrate": total });
                if let Ok(text) = serde_json::to_string_pretty(&body) {
                    // The Template Provider only emits SetNewPrevHash on tip
                    // changes; during the hold nobody mined, so the tip is
                    // frozen and the pool's channels would sit in
                    // ChainTipNotSet forever. On regtest mine ONE kick
                    // block so the TP emits a fresh activation and mining
                    // can start. Testnet5 cannot be kick-mined (the real
                    // difficulty forbids it): the first real block resumes
                    // templates.
                    let first_split = std::fs::metadata(&path).is_err();
                    // ALWAYS write the split file — it is what unblocks the
                    // pool. The kick block (which mines one regtest block so
                    // the TP emits a fresh activation) is regtest-only.
                    if std::fs::write(&path, text).is_ok()
                        && first_split
                        && kick
                    {
                        let _ = btc(&["generatetoaddress", "1", &kick_addr]);
                        println!(
                            "quorum verified: kick block mined, templates resume"
                        );
                    }
                }
                let summary = rates
                    .iter()
                    .map(|(m, _, r)| format!("{m}={:.1}%", 100.0 * r / total))
                    .collect::<Vec<_>>()
                    .join(" ");
                let summary = format!(
                    "{} — {}",
                    crate::util::human_hashrate(total),
                    summary
                );
                let changed = summary != last_summary;
                // Debug quorum: fluctuating 4s-window scores would spam a
                // new line every aggregation — announce the split once.
                if changed && (!debug || last_summary.is_empty()) {
                    println!("reward split: {summary}");
                }
                if changed {
                    last_summary = summary;
                }
            }
            std::thread::sleep(Duration::from_secs(interval));
        }
    });
}

/// The consensus-split coinbase outputs the pool server reads (env
/// `PLEBLOTTERY_COINBASE_OUTPUTS`): rewritten from the pools' verified
/// hashrate-scores by `start_reward_split`. Runtime state, so it lives in
/// the IPFS runtime home next to the scores files it aggregates — never in
/// the pleblottery source tree.
pub fn coinbase_outputs_path(ipfs_home: &Path) -> PathBuf {
    ipfs_home.join("coinbase-outputs.json")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ChainNet: parse/spell/ports/payout/bootstrap per network.
    #[test]
    fn chain_net_maps_the_supported_networks() {
        assert_eq!(ChainNet::parse("regtest"), Some(ChainNet::Regtest));
        assert_eq!(ChainNet::parse("TESTNET5"), Some(ChainNet::Testnet5));
        assert_eq!(ChainNet::parse("signet"), Some(ChainNet::Signet));
        assert_eq!(ChainNet::parse("testnet4"), None);
        assert_eq!(ChainNet::parse("mainnet"), None);
        assert_eq!(ChainNet::parse(""), None);

        assert_eq!(ChainNet::Regtest.as_str(), "regtest");
        assert_eq!(ChainNet::Testnet5.as_str(), "testnet5");
        assert_eq!(ChainNet::Signet.as_str(), "signet");

        // p2p: rbitcoin's network default; regtest keeps the historical
        // constant, testnet5 is Core's CTestNet5Params port, signet is
        // Core's CSignetParams port.
        assert_eq!(ChainNet::Regtest.p2p_port(), P2P_PORT);
        assert_eq!(ChainNet::Testnet5.p2p_port(), 18353);
        assert_eq!(ChainNet::Signet.p2p_port(), 38333);

        // Payout: same test-vector key, different hrp. Never lose the coins.
        assert_eq!(ChainNet::Regtest.payout_addr(), REGTEST_PAYOUT_ADDR);

        // Regression (signet debug): the ownership check must ask about
        // the CHAIN's payout address. A wallet that owns the signet
        // address passes with the signet address and fails with the
        // regtest one — the old hardcoded REGTEST_PAYOUT_ADDR made every
        // signet import report "did not take".
        let signet_addr = ChainNet::Signet.payout_addr();
        assert!(signet_addr.starts_with("tb1q"));
        let signet_wallet = |_: Option<&str>, args: &[&str]| {
            (args[0] == "getaddressinfo" && args[1] == signet_addr)
                .then(|| "{\"ismine\":true}".to_string())
        };
        assert!(owns_payout_addr_on(&signet_wallet, "miner-hd", signet_addr));
        assert!(!owns_payout_addr_on(
            &signet_wallet,
            "miner-hd",
            REGTEST_PAYOUT_ADDR
        ));
        assert!(ChainNet::Testnet5.payout_addr().starts_with("tb1q"));
        assert_eq!(ChainNet::Signet.payout_addr(), SIGNET_PAYOUT_ADDR);
        assert_eq!(ChainNet::Signet.payout_addr(), TESTNET5_PAYOUT_ADDR);
        assert!(REGTEST_PAYOUT_ADDR.starts_with("bcrt1q"));

        // Only regtest bootstraps/kick-mines its own chain; signet mints
        // via --signet-block-time instead.
        assert!(ChainNet::Regtest.bootstrap());
        assert!(!ChainNet::Testnet5.bootstrap());
        assert!(!ChainNet::Signet.bootstrap());
    }

    /// Custom signet wiring: the challenge and the optional auto-mint
    /// interval appear only for signet, in a stable order — this argv
    /// is what makes a private test signet come up with real consensus
    /// rules and zero ceremony. The challenge is threaded, not global:
    /// a distinct value must surface verbatim.
    #[test]
    fn signet_network_argv_carries_challenge_and_block_time() {
        // Signet carries the challenge it was given (OP_TRUE shown).
        let argv = network_argv(ChainNet::Signet, 0, SIGNET_CHALLENGE_OP_TRUE);
        assert_eq!(
            argv,
            vec![
                "--network",
                "signet",
                "--signet-challenge",
                SIGNET_CHALLENGE_OP_TRUE,
            ]
        );
        assert_eq!(SIGNET_CHALLENGE_OP_TRUE, "51");

        // Threading: any challenge surfaces verbatim.
        let argv = network_argv(ChainNet::Signet, 0, "aabbcc");
        assert!(argv
            .windows(2)
            .any(|w| w == ["--signet-challenge", "aabbcc"]));

        // A mint interval is appended when asked for.
        let argv = network_argv(ChainNet::Signet, 30, SIGNET_CHALLENGE_OP_TRUE);
        assert_eq!(
            argv,
            vec![
                "--network",
                "signet",
                "--signet-challenge",
                "51",
                "--signet-block-time",
                "30",
            ]
        );

        // Other chains never carry signet flags.
        for net in [ChainNet::Regtest, ChainNet::Testnet5] {
            assert_eq!(
                network_argv(net, 30, SIGNET_CHALLENGE_OP_TRUE),
                vec!["--network", net.as_str()]
            );
        }
    }

    /// The Global chain node pulls the public chain from the LOCAL
    /// sidecar: rbitcoin only syncs from OUTBOUND peers and the
    /// sidecar's -addnode dials IN, so the Global argv carries
    /// --connect to the sidecar's p2p port (measured on a scratch
    /// pair: 500 blocks in ~5s, vs ~970 blocks/hour crawling public
    /// seeds). Custom signet and the other chains must NOT carry it —
    /// there rbitcoin is the block SOURCE and a reverse connect would
    /// be circular.
    /// GNOSTR_CHAIN_LISTEN renders as rbitcoin's --listen (the MM
    /// battery's LAN-reachability knob); omitted means rbitcoin's
    /// loopback default.
    #[test]
    fn chain_listen_renders_when_set() {
        let argv = rbitcoin_node_argv(
            ChainNet::Signet,
            Path::new("/tmp/pool-test-listen"),
            30,
            false,
            None,
            Some("0.0.0.0".into()),
            SIGNET_CHALLENGE_OP_TRUE,
            1024,
            None,
            None,
        );
        assert!(
            argv.iter().any(|a| a == "--listen=0.0.0.0:38333"),
            "a bare IP must gain the chain p2p port: {argv:?}"
        );
        let off = rbitcoin_node_argv(
            ChainNet::Signet,
            Path::new("/tmp/pool-test-nolisten"),
            30,
            false,
            None,
            None,
            SIGNET_CHALLENGE_OP_TRUE,
            1024,
            None,
            None,
        );
        assert!(
            !off.iter().any(|a| a.starts_with("--listen")),
            "no listen flag without the env: {off:?}"
        );
    }

    #[test]
    fn addnode_env_fans_out_comma_separated_peers() {
        let argv = rbitcoin_node_argv(
            ChainNet::Signet,
            Path::new("/tmp/pool-test-addnode"),
            30,
            true,
            Some("192.168.1.74:38333, 192.168.1.71:38333,,".to_string()),
            None,
            SIGNET_CHALLENGE_OP_TRUE,
            1024,
            None,
            None,
        );
        let connects: Vec<&String> = argv
            .iter()
            .filter(|a| a.starts_with("--connect="))
            .collect();
        assert_eq!(
            connects,
            vec![
                "--connect=192.168.1.74:38333",
                "--connect=192.168.1.71:38333"
            ],
            "comma list must fan out to one --connect per peer: {argv:?}"
        );
        // A single address stays a single flag (no behavior change).
        let single = rbitcoin_node_argv(
            ChainNet::Signet,
            Path::new("/tmp/pool-test-addnode"),
            30,
            true,
            Some("192.168.1.74:38333".to_string()),
            None,
            SIGNET_CHALLENGE_OP_TRUE,
            1024,
            None,
            None,
        );
        assert_eq!(
            single
                .iter()
                .filter(|a| a.starts_with("--connect="))
                .count(),
            1
        );
    }

    #[test]
    fn global_rbitcoin_connects_out_to_the_sidecar() {
        let global = rbitcoin_node_argv(
            ChainNet::Signet,
            Path::new("/tmp/pool-test-global"),
            0,
            false,
            None,
            None,
            SIGNET_CHALLENGE_DEFAULT,
            1024,
            None,
            None,
        );
        assert!(
            global.iter().any(|a| a
                == &format!("--connect=127.0.0.1:{WALLET_P2P_PORT}")),
            "global rbitcoin argv must dial the sidecar: {global:?}"
        );
        assert!(
            !global.iter().any(|a| a == "--no-seeds"),
            "global keeps the public seeds as fallback"
        );
        // Isolation is topology: a custom signet (and any private
        // pool) must never dial the OFFICIAL signet seeds — rbitcoin's
        // dns_seeds() keys on the network enum alone, so without
        // --no-seeds a private chain leaks official headers/txs.
        let custom = rbitcoin_node_argv(
            ChainNet::Signet,
            Path::new("/tmp/pool-test-custom"),
            30,
            false,
            None,
            None,
            SIGNET_CHALLENGE_OP_TRUE,
            1024,
            None,
            None,
        );
        assert!(
            custom.iter().any(|a| a == "--no-seeds"),
            "custom signet must not dial official seeds: {custom:?}"
        );
        let private = rbitcoin_node_argv(
            ChainNet::Regtest,
            Path::new("/tmp/pool-test-private"),
            0,
            true,
            None,
            None,
            SIGNET_CHALLENGE_DEFAULT,
            1024,
            None,
            None,
        );
        assert!(
            private.iter().any(|a| a == "--no-seeds"),
            "a private pool is isolated by topology (--no-seeds)"
        );
        for (net, ch) in [
            (ChainNet::Signet, SIGNET_CHALLENGE_OP_TRUE),
            (ChainNet::Regtest, SIGNET_CHALLENGE_DEFAULT),
            (ChainNet::Testnet5, SIGNET_CHALLENGE_DEFAULT),
        ] {
            let rb = rbitcoin_node_argv(
                net,
                Path::new("/tmp/pool-test-other"),
                0,
                false,
                None,
                None,
                ch,
                1024,
                None,
                None,
            );
            assert!(
                !rb.iter()
                    .any(|a| a
                        == &format!("--connect=127.0.0.1:{WALLET_P2P_PORT}")),
                "{net:?} must not dial the sidecar"
            );
        }
    }

    /// Zero-fee admission is the pool's whole-anchor story: the pool
    /// MINES its anchors (zero-fee txs never relay, so only the
    /// block-finder can include them), so every node it launches must
    /// admit fee=0 — rbitcoin via --min-relay-tx-fee 0 (meets_min_
    /// relay_fee_at with a 0 floor admits any non-negative fee), the
    /// Core-shaped wallet/Qt nodes via -minrelaytxfee=0.
    #[test]
    fn zero_fee_admission_is_in_every_node_argv() {
        let rb = rbitcoin_node_argv(
            ChainNet::Signet,
            Path::new("/tmp/pool-test-signet"),
            30,
            false,
            None,
            None,
            SIGNET_CHALLENGE_OP_TRUE,
            1024,
            None,
            None,
        );
        let pos = rb
            .windows(2)
            .position(|w| w == ["--min-relay-tx-fee", "0"])
            .expect("rbitcoin-node argv must carry --min-relay-tx-fee 0");
        assert!(pos > 1, "fee policy follows the network selector");
        assert!(
            rb.iter().any(|a| a == "--mempool-size-mb"),
            "rbitcoin-node argv must size the mempool"
        );

        for listen in [false, true] {
            let core = core_node_argv(
                ChainNet::Regtest,
                Path::new("/tmp/pool-test-wallet"),
                listen,
                18646,
                18643,
                SIGNET_CHALLENGE_OP_TRUE,
                1024,
                None,
            );
            assert!(
                core.iter().any(|a| a == "-minrelaytxfee=0"),
                "core argv (listen={listen}) must admit zero fee"
            );
            assert!(
                core.iter().any(|a| a == "-datacarriersize=4096"),
                "core argv (listen={listen}) must admit the memo anchors"
            );
            assert!(
                core.iter().any(|a| a == "-maxmempool=1024"),
                "core argv (listen={listen}) must size the mempool"
            );
        }
    }

    /// The Core-shaped nodes must follow ONLY the pool's chain node:
    /// Peering is mode-aware (docs/SIGNET_MODES.md): an isolated local
    /// chain (regtest, testnet5, custom signet) dials ONLY the chain
    /// node — with -addnode the sidecar would also sync the public
    /// signet, which carries more work than the private OP_TRUE chain;
    /// the wallet then rescans the WRONG chain, owns the payout
    /// address, and still sees zero coinbase transactions (demo-found:
    /// txcount 0 at maturity). The GLOBAL signet inverts it: public
    /// seeds plus the chain node as an additive peer, or the chain
    /// never syncs.
    #[test]
    fn core_node_peering_is_mode_aware() {
        for listen in [false, true] {
            for (net, challenge) in [
                (ChainNet::Signet, SIGNET_CHALLENGE_OP_TRUE),
                (ChainNet::Regtest, SIGNET_CHALLENGE_DEFAULT),
                (ChainNet::Testnet5, SIGNET_CHALLENGE_DEFAULT),
            ] {
                let core = core_node_argv(
                    net,
                    Path::new("/tmp/pool-test-wallet"),
                    listen,
                    18646,
                    18643,
                    challenge,
                    1024,
                    None,
                );
                let want = format!("-connect=127.0.0.1:{}", net.p2p_port());
                assert!(
                    core.iter().any(|a| a == &want),
                    "{} argv (listen={listen}) must dial only the chain \
                     node",
                    net.as_str()
                );
                assert!(
                    !core.iter().any(|a| a.starts_with("-addnode")),
                    "{}: -addnode would also sync the public network",
                    net.as_str()
                );
            }
            let core = core_node_argv(
                ChainNet::Signet,
                Path::new("/tmp/pool-test-wallet"),
                listen,
                18646,
                18643,
                SIGNET_CHALLENGE_DEFAULT,
                1024,
                None,
            );
            assert!(
                core.iter().any(|a| a == "-addnode=127.0.0.1:38333"),
                "global signet keeps the chain node as an additive peer"
            );
            assert!(
                !core.iter().any(|a| a.starts_with("-connect=")),
                "global signet must NOT be -connect-restricted (no sync)"
            );
        }
    }

    /// The mesh scope (docs/SIGNET_MODES.md): a custom signet scopes by
    /// its challenge fingerprint; the global signet and every other
    /// chain keep the plain name.
    #[test]
    fn mesh_scope_separates_custom_signets() {
        assert_eq!(
            ChainNet::Signet.mesh_scope(SIGNET_CHALLENGE_DEFAULT),
            "signet"
        );
        let scoped = ChainNet::Signet.mesh_scope(SIGNET_CHALLENGE_OP_TRUE);
        assert!(
            scoped.starts_with("signet-")
                && scoped.len() == "signet-".len() + 8,
            "custom signet scopes by the fingerprint prefix: {scoped}"
        );
        assert_eq!(
            scoped,
            format!(
                "signet-{}",
                &signet_challenge_fingerprint(SIGNET_CHALLENGE_OP_TRUE)[..8]
            )
        );
        assert_eq!(
            ChainNet::Regtest.mesh_scope(SIGNET_CHALLENGE_DEFAULT),
            "regtest"
        );
        assert_eq!(
            ChainNet::Testnet5.mesh_scope(SIGNET_CHALLENGE_DEFAULT),
            "testnet5"
        );
        // Topics derived for the two signet modes are disjoint.
        let global = crate::topics::MeshTopics::derive(
            None,
            &ChainNet::Signet.mesh_scope(SIGNET_CHALLENGE_DEFAULT),
        );
        let custom = crate::topics::MeshTopics::derive(
            None,
            &ChainNet::Signet.mesh_scope(SIGNET_CHALLENGE_OP_TRUE),
        );
        assert_ne!(global.control, custom.control);
    }

    /// Miner reward wallet names: `miner-N`, optionally @suffixed;
    /// miner-hd and the demo users are not reward accounts. The
    /// scenario picker stays in {0,1,2} and varies by height.
    #[test]
    fn miner_wallet_matching_and_scenarios() {
        assert!(is_miner_reward_wallet("miner-1"));
        assert!(is_miner_reward_wallet("miner-12@97e2f288"));
        assert!(!is_miner_reward_wallet("miner-hd"));
        assert!(!is_miner_reward_wallet("alice"));
        assert!(!is_miner_reward_wallet("miner"));
        assert!(!is_miner_reward_wallet("miner-x@97e2f288"));
        assert_eq!(short_name("miner-3@97e2f288"), "miner-3");
        assert_eq!(short_name("alice"), "alice");
        for h in 0..64 {
            assert!(join_scenario(h) <= 2);
        }
        let counts = (0..256u64).fold([0u32; 3], |mut c, h| {
            c[join_scenario(h) as usize] += 1;
            c
        });
        assert!(
            counts.iter().all(|&c| c > 0),
            "all three scenarios occur: {counts:?}"
        );
    }

    /// Miner-to-miner memos: deterministic in the height, name the
    /// first two parties, and hex-encode losslessly.
    #[test]
    fn miner_memos_are_deterministic_and_lossless() {
        let names = vec![
            "miner-1@97e2f288".to_string(),
            "miner-2@97e2f288".to_string(),
        ];
        let m1 = miner_memo(7, &names);
        assert_eq!(m1, miner_memo(7, &names), "same height, same memo");
        assert!(m1.contains("miner-1->miner-2:"), "{m1}");
        let h = hex_memo(&m1);
        let decoded: String = (0..h.len() / 2)
            .map(|i| {
                u8::from_str_radix(&h[2 * i..2 * i + 2], 16).unwrap() as char
            })
            .collect();
        assert_eq!(decoded, m1, "hex_memo round-trips");
    }

    /// The economy draws are deterministic per height and stagger the
    /// users: heavier weights join more blocks, zero weight never,
    /// amounts stay in their bands.
    #[test]
    fn economy_draws_stagger_users_and_stay_in_bounds() {
        assert_eq!(draw(7, "alice", "join"), draw(7, "alice", "join"));
        assert_ne!(
            draw(7, "alice", "join"),
            draw(7, "alice", "pay"),
            "purpose separates the streams"
        );
        assert!(joins_coinjoin(7, "alice", 100));
        assert!(!joins_coinjoin(7, "alice", 0));
        let joins = |w: u8| {
            (0..256u64)
                .filter(|h| joins_coinjoin(*h, "user", w))
                .count()
        };
        assert!(
            joins(80) > joins(25),
            "heavy users join more blocks than casual ones"
        );
        for h in 0..64 {
            assert!((50_000..=150_000).contains(&join_amount_sats(h)));
            assert!((40_000..=120_000).contains(&pay_amount_sats(h)));
        }
    }

    /// The leg-excess cap: a party joins only with a utxo CLOSE to
    /// the round amount — no change output exists, so a far-above
    /// stake utxo would burn its excess as fee (the 3.99 BTC fee
    /// bug). The giant is never picked; dust is never picked; the
    /// smallest in-cap coin wins.
    #[test]
    fn pick_utxo_never_picks_a_far_above_utxo() {
        let coins = vec![
            ("giant".to_string(), 0u32, 199_999_859u64),
            ("fit-big".to_string(), 1, 140_000),
            ("fit-small".to_string(), 2, 120_000),
            ("dust".to_string(), 3, 30_000),
        ];
        // amount 100_000: window [105_000, 150_000].
        let pick = pick_utxo(&coins, 105_000, 150_000);
        assert_eq!(pick, Some(("fit-small".to_string(), 2, 120_000)));
        // Only the giant and dust remain: no join, the top-up fires.
        let poor = vec![coins[0].clone(), coins[3].clone()];
        assert_eq!(pick_utxo(&poor, 105_000, 150_000), None);
        // The cap boundary is inclusive; one sat over is out.
        let edge = vec![
            ("edge".to_string(), 0, 150_000),
            ("over".to_string(), 1, 150_001),
        ];
        assert_eq!(
            pick_utxo(&edge, 105_000, 150_000),
            Some(("edge".to_string(), 0, 150_000))
        );
    }

    /// The fee estimate drives the join's minimum margin when the
    /// network has one; "insufficient data" (a private chain with no
    /// fee market), a zero rate, and garbage all fall back.
    #[test]
    fn parse_fee_estimate_reads_core_and_rbitcoin_shapes() {
        assert_eq!(
            parse_fee_estimate(r#"{"feerate":0.00001000,"blocks":6}"#),
            Some(1_000),
            "1 sat/vB over ~1 kvB = 1000 sats"
        );
        assert_eq!(
            parse_fee_estimate(r#"{"feerate":0.00020000,"blocks":3}"#),
            Some(20_000)
        );
        // Clamped at half the leg-excess cap so the pick window
        // never inverts.
        assert_eq!(
            parse_fee_estimate(r#"{"feerate":0.01000000,"blocks":2}"#),
            Some(LEG_EXCESS_CAP_SATS / 2)
        );
        assert_eq!(
            parse_fee_estimate(
                r#"{"errors":["Insufficient data or no feerate found"],"blocks":6}"#
            ),
            None
        );
        assert_eq!(parse_fee_estimate("not json"), None);
        assert_eq!(parse_fee_estimate(r#"{"feerate":0.0}"#), None);
    }

    /// The signet bridge carries exactly the blocks the sidecar is
    /// missing: everything above its tip, nothing when caught up.
    #[test]
    fn bridge_target_carries_only_the_missing_blocks() {
        assert_eq!(bridge_target(0, 0), None, "pool has no blocks yet");
        assert_eq!(bridge_target(5, 5), None, "caught up");
        assert_eq!(bridge_target(9, 5), None, "sidecar ahead: nothing to do");
        let r = bridge_target(0, 3).expect("genesis-only sidecar, pool at 3");
        assert_eq!((*r.start(), *r.end()), (1, 3));
        assert_eq!(r.count(), 3);
        let r = bridge_target(100, 103).expect("three new blocks");
        assert_eq!(r.count(), 3, "no refetch of known blocks");
    }

    /// Batch responses map onto per-call results by id, not position
    /// (the JSON-RPC spec promises no order); an errored call is None;
    /// a malformed body fails the whole batch.
    #[test]
    fn batch_results_match_by_id_not_position() {
        let body = r#"[
            {"jsonrpc":"1.0","result":"bb","error":null,"id":1},
            {"jsonrpc":"1.0","result":"aa","error":null,"id":0},
            {"jsonrpc":"1.0","result":null,"error":{"code":-1},"id":2}
        ]"#;
        let r = batch_results(body, 3).expect("well-formed batch");
        assert_eq!(
            r,
            vec![Some("aa".to_string()), Some("bb".to_string()), None]
        );
        // Numeric results unwrap like rpc()'s (unquoted JSON).
        let body = r#"[{"result":332895,"error":null,"id":0}]"#;
        assert_eq!(
            batch_results(body, 1).unwrap(),
            vec![Some("332895".to_string())]
        );
        assert!(batch_results("not json", 1).is_none());
        assert!(
            batch_results(r#"{"result":1,"id":0}"#, 1).is_none(),
            "a single-object reply is not a batch"
        );
        assert!(
            batch_results(r#"[{"result":1,"error":null,"id":7}]"#, 1).is_none(),
            "an out-of-range id fails the batch"
        );
        assert_eq!(batch_results("[]", 0), Some(vec![]));
    }

    /// The header walk reads its heights out of getblockchaininfo.
    #[test]
    fn chain_info_height_reads_blocks_and_headers() {
        let info = r#"{"chain":"signet","blocks":124182,"headers":332898}"#;
        assert_eq!(chain_info_height(info, "blocks"), Some(124182));
        assert_eq!(chain_info_height(info, "headers"), Some(332898));
        assert_eq!(chain_info_height(info, "nope"), None);
        assert_eq!(chain_info_height("not json", "headers"), None);
    }

    /// The payout override seam validates against the chain's
    /// network: each committed const passes on its own chain, a
    /// tb1… address is refused on regtest (and vice versa), garbage
    /// is refused — the mainnet-readiness property (an operator's
    /// bc1… override will be held to the same rule).
    #[test]
    fn validated_payout_addr_enforces_the_chain_network() {
        for net in [ChainNet::Regtest, ChainNet::Testnet5, ChainNet::Signet] {
            assert_eq!(
                ChainNet::validated_payout_addr(net.payout_addr(), net)
                    .unwrap(),
                net.payout_addr(),
                "{net:?} accepts its own const"
            );
        }
        assert!(
            ChainNet::validated_payout_addr(
                TESTNET5_PAYOUT_ADDR,
                ChainNet::Regtest
            )
            .is_err(),
            "a tb1… address must not pay a regtest coinbase"
        );
        assert!(
            ChainNet::validated_payout_addr(
                REGTEST_PAYOUT_ADDR,
                ChainNet::Signet
            )
            .is_err(),
            "a bcrt1… address must not pay a signet coinbase"
        );
        assert!(ChainNet::validated_payout_addr(
            "not-an-address",
            ChainNet::Signet
        )
        .is_err());
    }

    /// The private-pool preflight matches flags out of --help text.
    #[test]
    fn rbitcoin_help_flag_matching() {
        let help = "usage: rbitcoin-node [--network NET] \
                    [--mempool-size-mb MB] [--no-seeds]";
        assert!(rbitcoin_help_has_flag(help, "--no-seeds"));
        assert!(rbitcoin_help_has_flag(help, "--network"));
        // A missing flag is missing even when a sibling shares the stem.
        let without = "usage: [--mempool-size-mb MB] [--mempool-expiry N]";
        assert!(!rbitcoin_help_has_flag(without, "--no-seeds"));
        assert!(rbitcoin_help_has_flag(without, "--mempool-size-mb"));
    }

    /// Flag contract with the BUILT rbitcoin-node (mirrors the sidecar
    /// contract in sidecars.rs): every flag the launcher passes must
    /// appear in its --help — v0.9.2's strict parser refuses unknown
    /// arguments, so a renamed flag is a boot death, and this test is
    /// where that gets caught instead. --mempool-local-only is
    /// deliberately NOT in the common set: it is a fork patch pending
    /// port (the private-pool preflight guards it at boot). Skipped
    /// when the binary is not built (CI).
    #[test]
    fn rbitcoin_node_flags_match_the_built_binary() {
        let bin =
            crate::util::target_dir(&crate::paths::root().join("rbitcoin"))
                .join("debug/rbitcoin-node");
        if !bin.exists() {
            eprintln!("skip: rbitcoin-node not built at {}", bin.display());
            return;
        }
        let help = help_text(&bin);
        assert!(
            rbitcoin_help_has_flag(&help, "--network"),
            "the --help probe itself works (help goes to stderr)"
        );
        for flag in [
            "--conf",
            "--network",
            "--signet-challenge",
            "--signet-block-time",
            "--datadir",
            "--rpc-listen",
            "--rpc-cookie-file",
            "--sv2-tp-listen",
            "--sv2-tp-authority-sec-file",
            "--mempool-size-mb",
            "--ua-comment",
            "--min-relay-tx-fee",
            "--connect",
            "--no-seeds",
        ] {
            assert!(
                rbitcoin_help_has_flag(&help, flag),
                "rbitcoin-node --help no longer lists {flag} — the \
                 launcher's argv needs updating"
            );
        }
        // The --network VALUES we pass are part of the surface too.
        // testnet5 is deliberately absent from this list: it is a
        // fork patch pending port (the boot preflight guards it).
        for value in ["regtest", "signet"] {
            assert!(
                rbitcoin_help_has_flag(&help, value),
                "rbitcoin-node --help no longer lists --network \
                 {value}"
            );
        }
    }

    /// RPC method contract with the rbitcoin source: every method the
    /// orchestrator sends to the chain node must appear in rbitcoin's
    /// dispatch (methods/mod.rs). A rename upstream is a SILENT
    /// feature death here — rpc() maps method-not-found to None and
    /// callers just see "node not answering" — so the strings are
    /// locked to the source. Skipped when the submodule is absent
    /// (CI checks out without submodules).
    #[test]
    fn rbitcoin_rpc_methods_match_the_dispatch() {
        let path = crate::paths::root()
            .join("rbitcoin/crates/rbitcoin-rpc/src/methods/mod.rs");
        let Ok(src) = std::fs::read_to_string(&path) else {
            eprintln!("skip: {} not present", path.display());
            return;
        };
        for m in [
            "generatetoaddress",
            "getbestblockhash",
            "getblock",
            "getblockchaininfo",
            "getblockcount",
            "getblockhash",
            "getblocktemplate",
            "getmempoolinfo",
            "getnetworkhashps",
            "getrawmempool",
            "sendrawtransaction",
            "stop",
            "submitblock",
            "submitheader",
        ] {
            assert!(
                src.contains(&format!("\"{m}\"")),
                "rbitcoin's dispatch no longer names {m} — the \
                 orchestrator calls it"
            );
        }
    }

    /// --clean is chain-aware (designer order: it works on every test
    /// network — deterministic keys make wipes safe — and never on
    /// mainnet): each chain wipes exactly its own namespace, and a
    /// CUSTOM signet goes one level deeper (its full challenge
    /// fingerprint) so the global signet's synced datadir and other
    /// custom signets survive.
    #[test]
    fn clean_wipe_dirs_are_chain_scoped() {
        let d = |net, ch| chain_wipe_dirs(net, ch, "/w", "/q");
        assert_eq!(
            d(ChainNet::Regtest, SIGNET_CHALLENGE_DEFAULT),
            [PathBuf::from("/w/regtest"), PathBuf::from("/q/regtest")]
        );
        assert_eq!(
            d(ChainNet::Testnet5, SIGNET_CHALLENGE_DEFAULT),
            [PathBuf::from("/w/testnet5"), PathBuf::from("/q/testnet5")]
        );
        // Global signet: the whole signet namespace (its data lives at
        // the namespace root).
        assert_eq!(
            d(ChainNet::Signet, SIGNET_CHALLENGE_DEFAULT),
            [PathBuf::from("/w/signet"), PathBuf::from("/q/signet")]
        );
        // Custom signet: ONLY its fingerprint subdirectory.
        let custom = d(ChainNet::Signet, SIGNET_CHALLENGE_OP_TRUE);
        let fp = signet_challenge_fingerprint(SIGNET_CHALLENGE_OP_TRUE);
        assert_eq!(
            custom,
            [
                PathBuf::from(format!("/w/signet/{fp}")),
                PathBuf::from(format!("/q/signet/{fp}")),
            ]
        );
        for dir in &custom {
            assert_ne!(
                dir.as_path(),
                Path::new("/w/signet"),
                "a custom-signet clean must never wipe the signet root"
            );
        }
    }

    /// The --clean incident of 2026-11-29, as a behavioral test: a
    /// custom-signet clean must wipe ALL THREE stores — the rbitcoin
    /// datadir's chain state AND the Core sidecar's AND the Qt's
    /// (whose -datadir IS the fingerprinted path, so Core nests its
    /// chain data one level deeper inside it) — because a surviving
    /// stale chain on ANY of them poisons the fresh one over p2p:
    /// the fresh rbitcoin (tip 1) met an old 483-header chain, most-
    /// work rewound to 0, and rbitcoin 0.9.99 shut itself down
    /// ("restart to resume IBD") — the dead-chain/minter-spam bug.
    /// Sibling networks (the global signet's data at the namespace
    /// root, another custom signet's fingerprint) must survive.
    #[test]
    fn custom_signet_clean_wipes_all_three_stores() {
        let base = std::env::temp_dir()
            .join(format!("gnostr-clean3-{}", std::process::id()));
        let wallet = base.join("data-wallet");
        let qt = base.join("data-qt");
        let fp = signet_challenge_fingerprint(SIGNET_CHALLENGE_OP_TRUE);
        let other_fp = signet_challenge_fingerprint("00");
        // The sidecar namespaces under its root; the Qt's -datadir IS
        // the fingerprinted path, so Core nests its chain data inside.
        let sidecar_chain = wallet.join("signet").join(&fp);
        let qt_chain = qt.join("signet").join(&fp).join("signet").join(&fp);
        for d in [
            sidecar_chain.clone(),
            qt_chain.clone(),
            wallet.join("signet"), // global-signet data at the root
            qt.join("signet").join(&other_fp),
        ] {
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("sentinel"), b"x").unwrap();
        }
        // The rbitcoin store: clean_chain_state removes the datadir it
        // is given (the per-chain path) directly, not via the helper —
        // simulated here by the same remove it performs.
        let rb = base.join("data").join("signet").join(&fp);
        std::fs::create_dir_all(&rb).unwrap();
        let _ = std::fs::remove_dir_all(&rb);

        wipe_chain_namespaces(
            ChainNet::Signet,
            SIGNET_CHALLENGE_OP_TRUE,
            wallet.to_str().unwrap(),
            qt.to_str().unwrap(),
        );

        assert!(!rb.exists(), "the rbitcoin store is wiped");
        assert!(
            !sidecar_chain.exists(),
            "the sidecar's custom-signet chain is wiped"
        );
        assert!(
            !qt.join("signet").join(&fp).exists(),
            "the Qt's fingerprinted datadir is wiped whole (nested \
             chain data included)"
        );
        assert!(
            wallet.join("signet").join("sentinel").is_file(),
            "the GLOBAL signet's data at the namespace root survives"
        );
        assert!(
            qt.join("signet").join(&other_fp).join("sentinel").is_file(),
            "a sibling custom signet survives"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    /// A regtest --clean wipes ONLY the regtest namespace under the
    /// wallet/Qt roots — verified against real directories: the
    /// regtest sentinel is deleted, the signet/testnet5 sentinels and
    /// the roots themselves survive. (A synced signet wallet sat one
    /// --clean away from deletion before this scoping.)
    #[test]
    fn regtest_clean_never_wipes_the_shared_roots() {
        let base = std::env::temp_dir()
            .join(format!("gnostr-wipe-test-{}", std::process::id()));
        let wallet = base.join("data-wallet");
        let qt = base.join("data-qt");
        for root in [&wallet, &qt] {
            for chain in ["regtest", "signet", "testnet5"] {
                let d = root.join(chain);
                std::fs::create_dir_all(&d).unwrap();
                std::fs::write(d.join("sentinel"), b"x").unwrap();
            }
        }
        wipe_chain_namespaces(
            ChainNet::Regtest,
            SIGNET_CHALLENGE_DEFAULT,
            wallet.to_str().unwrap(),
            qt.to_str().unwrap(),
        );
        for root in [&wallet, &qt] {
            assert!(root.is_dir(), "the root itself survives");
            assert!(
                !root.join("regtest").exists(),
                "the regtest namespace is wiped"
            );
            for chain in ["signet", "testnet5"] {
                assert!(
                    root.join(chain).join("sentinel").is_file(),
                    "{chain} data survives a regtest clean"
                );
            }
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    /// submitblock result classification: accepted/duplicate/inconclusive
    /// (and the empty/None transport forms) are fine; anything else is
    /// Core's rejection reason, surfaced by the bridge.
    #[test]
    fn submit_outcome_accepts_and_rejects() {
        assert!(submit_outcome(None).is_ok());
        assert!(submit_outcome(Some("")).is_ok());
        assert!(submit_outcome(Some(" null ")).is_ok());
        assert!(submit_outcome(Some("duplicate")).is_ok());
        assert!(submit_outcome(Some("inconclusive")).is_ok());
        let e = submit_outcome(Some("bad-signet-blok")).unwrap_err();
        assert!(e.contains("bad-signet"), "{e}");
    }

    /// Custom signet: the Core-shaped nodes only accept blocks that
    /// satisfy the pool's challenge — without -signetchallenge they
    /// keep the OFFICIAL signet challenge and submitblock rejects
    /// every private block ("block does not meet signet challenge"
    /// class). Core takes this arg in = form only (a space-separated
    /// value dies with "unexpected token"), unlike rbitcoin's
    /// space-separated --signet-challenge. Other networks never carry
    /// the flag — and neither does the GLOBAL signet: an explicit
    /// -signetchallenge (even the default value) skips Core's built-in
    /// seed list entirely, booting a peerless node.
    #[test]
    fn core_nodes_carry_the_signet_challenge_on_signet() {
        let core = core_node_argv(
            ChainNet::Signet,
            Path::new("/tmp/pool-test-wallet"),
            false,
            18646,
            18643,
            SIGNET_CHALLENGE_OP_TRUE,
            1024,
            None,
        );
        assert!(
            core.iter().any(|a| a
                == &format!("-signetchallenge={SIGNET_CHALLENGE_OP_TRUE}")),
            "custom signet core argv must carry the challenge (= form)"
        );

        // Global signet: NO -signetchallenge, or Core's SigNetParams
        // skips vSeeds/vFixedSeeds and the node can never sync.
        let core = core_node_argv(
            ChainNet::Signet,
            Path::new("/tmp/pool-test-wallet"),
            false,
            18646,
            18643,
            SIGNET_CHALLENGE_DEFAULT,
            1024,
            None,
        );
        assert!(
            !core.iter().any(|a| a.starts_with("-signetchallenge")),
            "global signet must omit -signetchallenge (built-in seeds)"
        );

        for net in [ChainNet::Regtest, ChainNet::Testnet5] {
            let core = core_node_argv(
                net,
                Path::new("/tmp/pool-test-wallet"),
                false,
                18646,
                18643,
                SIGNET_CHALLENGE_OP_TRUE,
                1024,
                None,
            );
            assert!(
                !core.iter().any(|a| a.starts_with("-signetchallenge")),
                "{:?} must not carry a signet challenge",
                net
            );
        }
    }

    /// The default challenge is transcribed from the in-tree Core's
    /// chainparams; this test re-reads that source and fails on any
    /// drift between what we hand rbitcoin-node (--signet-challenge)
    /// and what Core validates (-signetchallenge). Skipped on machines
    /// without the Core checkout (the const still pins the value).
    #[test]
    fn signet_default_challenge_matches_core_source() {
        let candidates = [
            "testnet5/src/kernel/chainparams.cpp",
            "rbitcoin/third_party/bitcoin/src/kernel/chainparams.cpp",
        ];
        let mut checked = 0;
        for path in candidates {
            let Ok(text) = std::fs::read_to_string(path) else {
                continue;
            };
            // The SigNetParams default branch: bin = "<hex>"_hex_v_u8;
            // take the FIRST such assignment per file (the default —
            // later ones are -signetchallenge overrides).
            let hex: Option<String> = text.lines().find_map(|l| {
                let l = l.trim();
                let rest = l.strip_prefix("bin = \"")?;
                let end = rest.find('"')?;
                Some(rest[..end].to_string())
            });
            let Some(hex) = hex else { continue };
            assert_eq!(
                hex, SIGNET_CHALLENGE_DEFAULT,
                "{path}: Core's default signet challenge drifted from \
                 our SIGNET_CHALLENGE_DEFAULT — re-transcribe"
            );
            checked += 1;
        }
        if checked == 0 {
            eprintln!(
                "signet_default_challenge_matches_core_source: no in-tree \
                 Core chainparams.cpp found — const value stands alone"
            );
        }
    }

    /// Core-shaped node datadirs: plain base for the official signet
    /// (and other chains); <base>/signet/<fp> for a custom challenge,
    /// so two custom signets never share Core chain state (Core itself
    /// does not namespace by challenge).
    #[test]
    fn core_datadir_is_namespaced_for_custom_signet() {
        let base = Path::new("/tmp/pool-test-datadir");
        assert_eq!(
            core_datadir(base, ChainNet::Regtest, "51"),
            base.to_path_buf()
        );
        assert_eq!(
            core_datadir(base, ChainNet::Signet, SIGNET_CHALLENGE_DEFAULT),
            base.to_path_buf(),
            "official signet keeps the plain base"
        );
        let custom = core_datadir(base, ChainNet::Signet, "51");
        assert_eq!(
            custom,
            base.join("signet").join(signet_challenge_fingerprint("51")),
            "custom signet namespaces by challenge fingerprint"
        );
        assert_ne!(
            core_datadir(base, ChainNet::Signet, "51"),
            core_datadir(base, ChainNet::Signet, "52"),
        );
    }

    /// Every launched node identifies the pool in its BIP14 subversion
    /// (rbitcoin --ua-comment, Core -uacomment) — the marker peers see
    /// in the version handshake, and the first thing checked when
    /// diagnosing a stalled handshake.
    #[test]
    fn launched_nodes_identify_the_pool_in_subversion() {
        let rb = rbitcoin_node_argv(
            ChainNet::Signet,
            Path::new("/tmp/pool-test-signet"),
            30,
            false,
            None,
            None,
            SIGNET_CHALLENGE_OP_TRUE,
            1024,
            None,
            None,
        );
        assert!(
            rb.iter().any(|a| a == "--ua-comment=gnostr-pool"),
            "rbitcoin-node must carry the pool marker"
        );
        assert!(
            rb.iter().any(|a| a == "--ua-comment=signet"),
            "the chain marker rides too"
        );

        let core = core_node_argv(
            ChainNet::Signet,
            Path::new("/tmp/pool-test-wallet"),
            false,
            18646,
            18643,
            SIGNET_CHALLENGE_OP_TRUE,
            1024,
            None,
        );
        assert!(
            core.iter().any(|a| a == "-uacomment=gnostr-pool"),
            "Core-shaped nodes must carry the pool marker"
        );
    }

    /// --conf leads the rbitcoin argv, and the orchestrator's explicit
    /// network/datadir/RPC/SV2/mempool/fee flags follow it so rbitcoin's
    /// CLI-over-conf precedence keeps the demo invariants pinned.
    #[test]
    fn conf_flag_precedes_explicit_chain_argv() {
        let conf = Path::new("/tmp/pool-test-rbitcoin.conf");
        let argv = rbitcoin_node_argv(
            ChainNet::Regtest,
            Path::new("/tmp/pool-test-conf-data"),
            0,
            false,
            None,
            None,
            SIGNET_CHALLENGE_DEFAULT,
            1024,
            None,
            Some(conf),
        );
        assert_eq!(
            &argv[..2],
            ["--conf", "/tmp/pool-test-rbitcoin.conf"],
            "conf leads the argv: {argv:?}"
        );
        for flag in [
            "--network",
            "--datadir",
            "--rpc-listen",
            "--rpc-cookie-file",
            "--sv2-tp-listen",
            "--mempool-size-mb",
            "--min-relay-tx-fee",
        ] {
            let pos = argv
                .iter()
                .position(|a| a == flag)
                .unwrap_or_else(|| panic!("missing {flag} in {argv:?}"));
            assert!(pos >= 2, "{flag} must follow --conf: {argv:?}");
        }
        let without = rbitcoin_node_argv(
            ChainNet::Regtest,
            Path::new("/tmp/pool-test-conf-data"),
            0,
            false,
            None,
            None,
            SIGNET_CHALLENGE_DEFAULT,
            1024,
            None,
            None,
        );
        assert!(
            !without.iter().any(|a| a == "--conf"),
            "no --conf flag when unset: {without:?}"
        );
    }

    /// Custom-signet stores are namespaced by challenge fingerprint —
    /// the Bitcoin Core rule for -signetchallenge data dirs — so two
    /// custom signets never share a store. The fingerprint is the full
    /// SHA-256 of the challenge script bytes, hex.
    #[test]
    fn signet_datadir_is_namespaced_by_challenge_fingerprint() {
        assert_eq!(chain_subdir(ChainNet::Regtest, "51"), "regtest");
        assert_eq!(chain_subdir(ChainNet::Testnet5, "51"), "testnet5");

        let fp = signet_challenge_fingerprint(SIGNET_CHALLENGE_OP_TRUE);
        assert_eq!(fp.len(), 64, "full sha256 hex, never truncated");
        assert_eq!(
            chain_subdir(ChainNet::Signet, SIGNET_CHALLENGE_OP_TRUE),
            format!("signet/{fp}")
        );

        // The fingerprint is the sha256 of the RAW challenge bytes:
        // OP_TRUE (0x51). Distinct challenges must give distinct dirs.
        assert_eq!(fp, fingerprint(&[0x51]));
        let other = fingerprint(b"OP_TRUE OP_RETURN <deadbeef>");
        assert_ne!(fp, other);
        let official = chain_subdir(ChainNet::Signet, SIGNET_CHALLENGE_DEFAULT);
        assert_ne!(
            chain_subdir(ChainNet::Signet, SIGNET_CHALLENGE_OP_TRUE),
            official,
            "private and official signets never share a store"
        );
        let subdir = chain_subdir(ChainNet::Signet, SIGNET_CHALLENGE_OP_TRUE);
        let (head, _) = subdir.split_once('/').expect("signet/<fp> shape");
        assert_eq!(head, "signet");
    }

    #[test]
    fn hex_decode_roundtrips() {
        assert_eq!(hex_decode("51"), Some(vec![0x51]));
        assert_eq!(hex_decode("deadBEEF"), Some(vec![0xde, 0xad, 0xbe, 0xef]));
        assert_eq!(hex_decode("5"), None);
        assert_eq!(hex_decode("zz"), None);
    }

    /// A pool scores file: miner ident -> {hashrate, ts}.
    fn scores(entries: &[(&str, f64, f64)]) -> String {
        let m: serde_json::Map<String, serde_json::Value> = entries
            .iter()
            .map(|(m, hr, ts)| {
                (m.to_string(), serde_json::json!({"hashrate": hr, "ts": ts}))
            })
            .collect();
        serde_json::Value::Object(m).to_string()
    }

    fn accounts(
        pairs: &[(&str, &str)],
    ) -> std::collections::HashMap<String, String> {
        pairs
            .iter()
            .map(|(m, a)| (m.to_string(), a.to_string()))
            .collect()
    }

    const NOW: f64 = 1_000_000.0;

    #[test]
    fn aggregate_median_across_pools() {
        // Two pools attest three miners; the miner's rate is the MEDIAN
        // across pools, not the mean — a single inflated attestation must
        // not move a miner's pay.
        let pool_scores = vec![
            (
                "pool-1".into(),
                scores(&[("miner-1@a", 100.0, NOW), ("miner-2@b", 200.0, NOW)]),
            ),
            (
                "pool-2".into(),
                scores(&[
                    ("miner-1@a", 104.0, NOW),
                    ("miner-2@b", 208.0, NOW),
                    ("miner-3@c", 300.0, NOW),
                ]),
            ),
            (
                "pool-3".into(),
                scores(&[
                    ("miner-1@a", 10_000.0, NOW), // outlier: median ignores it
                    ("miner-2@b", 202.0, NOW),
                    ("miner-3@c", 360.0, NOW),
                ]),
            ),
        ];
        let accts = accounts(&[
            ("miner-1@a", "addr1"),
            ("miner-2@b", "addr2"),
            ("miner-3@c", "addr3"),
        ]);
        let rates = aggregate_rates(&pool_scores, &accts, NOW, 180.0, 0.0);
        assert_eq!(rates.len(), 3);
        // sorted by miner name
        assert_eq!(rates[0].0, "miner-1@a");
        assert!((rates[0].2 - 104.0).abs() < f64::EPSILON);
        assert!((rates[1].2 - 202.0).abs() < f64::EPSILON); // median of [200,202,208]
        assert!((rates[2].2 - 330.0).abs() < f64::EPSILON); // median of [300,360] = 330
        assert_eq!(rates[0].1, "addr1");
    }

    /// The restart hole (designer: terminal percentages mean VERIFIED
    /// hashrate): .scores files persist across runs, so a restarted
    /// run used to show instant splits from the PREVIOUS run's
    /// attestations — up to stale_after old — putting miners in the
    /// quorum with no verification in the current run. Scores stamped
    /// before the run started must not count, however fresh they are.
    #[test]
    fn aggregate_scores_from_a_previous_run_never_enter_the_split() {
        let run_start = NOW - 10.0; // this run booted 10s ago
        let pool_scores = vec![(
            "pool-1".into(),
            scores(&[
                // Previous run's attestation: 30s old — fresh by
                // stale_after (180s), but from BEFORE this run.
                ("miner-old@a", 500.0, NOW - 30.0),
                // This run's attestation: counts.
                ("miner-new@b", 100.0, NOW - 1.0),
            ]),
        )];
        let accts =
            accounts(&[("miner-old@a", "addrA"), ("miner-new@b", "addrB")]);
        let rates =
            aggregate_rates(&pool_scores, &accts, NOW, 180.0, run_start);
        assert_eq!(rates.len(), 1, "only the current run's attestation");
        assert_eq!(rates[0].0, "miner-new@b");
        // Without the floor the old score would have entered — pin the
        // contrast so a regression to 4-arg semantics is loud.
        let unfloored = aggregate_rates(&pool_scores, &accts, NOW, 180.0, 0.0);
        assert_eq!(unfloored.len(), 2);
    }

    #[test]
    fn aggregate_stale_scores_excluded() {
        let pool_scores = vec![(
            "pool-1".into(),
            scores(&[
                ("miner-1@a", 100.0, NOW),         // fresh
                ("miner-2@b", 200.0, NOW - 179.0), // fresh (just inside)
                ("miner-3@c", 300.0, NOW - 181.0), // stale
            ]),
        )];
        let accts = accounts(&[
            ("miner-1@a", "addr1"),
            ("miner-2@b", "addr2"),
            ("miner-3@c", "addr3"),
        ]);
        let rates = aggregate_rates(&pool_scores, &accts, NOW, 180.0, 0.0);
        assert_eq!(rates.len(), 2);
        assert!(rates.iter().all(|(m, _, _)| m != "miner-3@c"));
    }

    #[test]
    fn aggregate_requires_reward_account() {
        // A verified miner with no reward account is measured but NOT paid
        // — the address lookup is what ties a score to a payout.
        let pool_scores = vec![(
            "pool-1".into(),
            scores(&[("miner-1@a", 100.0, NOW), ("miner-2@b", 200.0, NOW)]),
        )];
        let accts = accounts(&[("miner-1@a", "addr1")]);
        let rates = aggregate_rates(&pool_scores, &accts, NOW, 180.0, 0.0);
        assert_eq!(rates.len(), 1);
        assert_eq!(rates[0].0, "miner-1@a");
    }

    #[test]
    fn aggregate_skips_malformed_files_and_entries() {
        let pool_scores = vec![
            ("pool-1".into(), "{ not json".to_string()),
            ("pool-2".into(), "42".to_string()), // valid JSON, not an object
            ("pool-3".into(), scores(&[("miner-1@a", 100.0, NOW)])),
            (
                "pool-4".into(),
                // entry missing ts must be skipped without killing the file
                serde_json::json!({"miner-1@a": {"hashrate": 500.0}})
                    .to_string(),
            ),
        ];
        let accts = accounts(&[("miner-1@a", "addr1")]);
        let rates = aggregate_rates(&pool_scores, &accts, NOW, 180.0, 0.0);
        assert_eq!(rates.len(), 1);
        assert!((rates[0].2 - 100.0).abs() < f64::EPSILON);
    }

    #[test]
    fn aggregate_zero_and_negative_medians_unpaid() {
        let pool_scores = vec![
            (
                "pool-1".into(),
                scores(&[("miner-1@a", 0.0, NOW), ("miner-2@b", -10.0, NOW)]),
            ),
            (
                "pool-2".into(),
                scores(&[("miner-1@a", 0.0, NOW), ("miner-2@b", -5.0, NOW)]),
            ),
        ];
        let accts = accounts(&[("miner-1@a", "addr1"), ("miner-2@b", "addr2")]);
        let rates = aggregate_rates(&pool_scores, &accts, NOW, 180.0, 0.0);
        assert!(rates.is_empty());
    }

    /// The tx-notes demo walks every (from, to) pair exactly once per
    /// six ticks, and the note names the flow and the origin miner.
    #[test]
    fn tx_notes_cycle_covers_all_directed_pairs() {
        let mut seen = std::collections::BTreeSet::new();
        for tick in 0..6 {
            let flow = super::note_flow(tick);
            assert!(super::TX_NOTE_WALLETS.contains(&flow.0), "{flow:?}");
            assert!(super::TX_NOTE_WALLETS.contains(&flow.1), "{flow:?}");
            assert_ne!(flow.0, flow.1);
            assert!(seen.insert(flow), "duplicate flow {flow:?}");
        }
        assert_eq!(seen.len(), 6, "all directed pairs in one cycle");
        let note = super::note_text("alice", "bob", "miner-3", 41);
        assert!(note.contains("alice -> bob"), "{note}");
        assert!(note.contains("miner-3"), "{note}");
    }
}
