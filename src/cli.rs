//! CLI flags and stderr logging for the demo orchestrator.
//!
//! Extracted from `gnostr-pool-orchestrator`: this binary's flags are the
//! canonical demo interface, and the `log` facade is backed by a tiny
//! stderr logger (no env_logger dependency). Every line is stamped with the
//! short build hash from build.rs so a debug capture is self-describing.

use clap::Parser;
use std::path::PathBuf;

use crate::chain::SIGNET_CHALLENGE_DEFAULT;

#[derive(Parser, Debug)]
#[command(
    name = "gnostr-pool",
    about = "gnostr-pool demo orchestrator",
    version = concat!(
        env!("CARGO_PKG_VERSION"),
        " (",
        env!("BUILD_GIT_HASH"),
        ")"
    ),
    disable_help_flag = true,
    next_line_help = true,
    term_width = 80
)]
/// Convention: doc comments below ARE the `-h`/`--help` text (clap
/// derive). Keep every `///` line at or under 80 columns — with
/// `next_line_help`'s 10-space indent that keeps the whole help inside
/// the classic 80-column terminal. The `cli_docs_respect_80_columns`
/// test enforces this; wrap with a sentence break, don't abbreviate away
/// meaning.
pub struct Args {
    /// Boot a cluster of N pool nodes + 1 miner node.
    ///
    /// Headless; add --dashboard to also serve the dashboard.
    #[arg(
        long,
        help_heading = "Cluster",
        value_parser = clap::value_parser!(u32).range(1..=20)
    )]
    pub pools: Option<u32>,

    /// Join a running mesh through this peer.
    ///
    /// Accepts a multiaddr or a bare peer ID.
    #[arg(long, help_heading = "Cluster")]
    pub connect: Option<String>,

    /// Join a running mesh as a single miner WITHOUT dialing: the
    /// meshes merge over mDNS (every pool node sets
    /// Discovery.MDNS.Enabled), the decentralized discovery path —
    /// --connect is the explicit/WAN fallback.
    #[arg(long, help_heading = "Cluster")]
    pub join: bool,

    /// Stable label for this deployment in the Pool Mesh display.
    ///
    /// Nodes started by one orchestrator share a cluster ID so the
    /// dashboard can group pools and miners by machine/deployment.
    /// Defaults to a random ID persisted in .gnostr/pool/.ipfs/
    /// cluster-id. The label is SHA-256 hashed; the raw string never
    /// appears on the wire.
    #[arg(long, help_heading = "Cluster")]
    pub cluster_label: Option<String>,

    /// Pool endpoint host for the miner's upstreams (connect companion).
    ///
    /// The miner dials SV2 at <HOST>:3333 and fetches the anchor
    /// delegation from http://<HOST>:1337 — both default to 127.0.0.1,
    /// which only works co-located with the pool. Point this at the
    /// pool machine (or a tunnel's local end) so a --connect miner on
    /// another machine can actually work.
    #[arg(long, help_heading = "Cluster")]
    pub pool_endpoint: Option<String>,

    /// Anchor enforcement on hashrate claims: off | warn | on.
    ///
    /// The verifier reconstructs each window claim's mint time from its
    /// weeble anchor (weeble*height + wobble is the claim's consensus
    /// time, by Euclidean division) and checks freshness plus same-chain
    /// height. off: anchors ignored. warn: log would-reject verdicts but
    /// accept everything — the burn-in mode that shows what enforcement
    /// would do on a live mesh. on: stale or foreign-chain claims are
    /// dropped from quorum accounting. Unanchored claims (pre-anchor
    /// miners) always pass; they are logged in warn/on.
    #[arg(
        long,
        default_value = "off",
        value_parser = ["off", "warn", "on"],
        help_heading = "Mining"
    )]
    pub enforce_anchor: String,

    /// Mine only the gap ranges (miners skip the rest of the nonce
    /// space; the preset ranges — see util::gaps_to_toml).
    #[arg(long, help_heading = "Mining")]
    pub gaps: bool,

    /// Run a mixed miner set (cluster mode, needs --miners >= 2).
    ///
    /// Even positions hash the full 32-bit nonce range, odd positions hash
    /// only the --gaps ranges (defaulting to the 'example' preset).
    #[arg(long, help_heading = "Mining")]
    pub mixed: bool,

    /// Fixed delay between hash attempts.
    ///
    /// Bare milliseconds, Nms, or (fractional) Ns — e.g. --delay 1s keeps
    /// the chain under the height-4950 subsidy cliff on long runs.
    #[arg(long, help_heading = "Mining")]
    pub delay: Option<String>,

    /// Declare N cooperating CPU miners (nonce stride).
    #[arg(long, help_heading = "Mining", default_value_t = 1)]
    pub miners: u32,

    /// Override the derived nonce_start partition.
    #[arg(long, help_heading = "Mining")]
    pub nonce_start: Option<u32>,

    /// Nonce stride across ALL miners in the deployment, including
    /// remote machines.
    ///
    /// Defaults to the local miner count. Set the SAME stride on every
    /// machine (e.g. 3) and a distinct --nonce-start per machine (0, 1,
    /// 2) so local and remote CPU miners never grind the same nonces.
    /// Not compatible with --mixed.
    #[arg(
        long,
        help_heading = "Mining",
        value_parser = clap::value_parser!(u32).range(1..)
    )]
    pub nonce_stride: Option<u32>,

    /// Segregate this mesh onto a private protocol channel.
    ///
    /// Every node started with the SAME string forms one mesh that only
    /// receives transactions (templates, mempool feed, shares,
    /// heartbeats) on the derived channel — nodes without the string
    /// never see them. The string is PRIVATE: pubsub topics and the
    /// protocol id are derived from its SHA-256, so it never appears on
    /// the wire, in logs, or in heartbeats. Works on every --chain.
    /// Omit for the default public mesh.
    #[arg(long, help_heading = "Protocol")]
    pub protocol: Option<String>,

    /// Join the broader IPFS network.
    ///
    /// Default bootstrap peers + public DHT, and every node runs a
    /// discovery sidecar that re-provides the pool's rendezvous CID and
    /// connects out to the other providers.
    #[arg(long, help_heading = "Protocol")]
    pub public: bool,

    /// Self-send 0.001 BTC every SECS seconds.
    ///
    /// Decimals allowed. Signs through the wallet sidecar's miner-hd
    /// (the bootstrap coinbases it owns). Runs on regtest and the
    /// private (--signetchallenge) signet; 0 = off.
    #[arg(long, help_heading = "Chain", default_value_t = 0.0)]
    pub tx_spam: f64,

    /// Mempool size cap for every launched node, MB.
    ///
    /// rbitcoin gets --mempool-size-mb N (N × 1e6 weight units), the
    /// Core-shaped wallet/Qt nodes -maxmempool=N. Default 1024 — the
    /// tx demos and per-block joins accumulate fast on the private
    /// signet's 30s blocks, and the pool mines whatever the mempool
    /// holds.
    #[arg(long, help_heading = "Chain", default_value_t = 1024)]
    pub mempool_size_mb: u32,

    /// Alice/Bob/Charlie labeled flows every SECS seconds.
    ///
    /// Small cyclic sends between three demo wallets, every transaction
    /// labeled "coinjoin Alice -> Bob · origin miner-N" via settxlabel
    /// and a "from <name>" address label — so the GUI's transaction
    /// list shows origins, not bare hashes. Testing aid; 0 = off.
    /// Runs on regtest and the private (--signetchallenge) signet.
    #[arg(long, help_heading = "Chain", default_value_t = 0.0)]
    pub tx_notes: f64,

    /// One labeled CoinJoin-style fan-out per found block.
    ///
    /// Independent of --tx-spam: triggered by new block tips (no
    /// interval). miner-hd pays Alice, Bob, and Charlie in ONE
    /// transaction per block, labeled "coinjoin height N" — every
    /// block carries a join the audit trail and GUI can show. Runs on
    /// regtest and the private (--signetchallenge) signet; off on the
    /// official signet.
    #[arg(long, help_heading = "Chain")]
    pub coinjoin_spam: bool,

    /// Also launch a Bitcoin Qt node wired into this regtest network.
    #[arg(long, help_heading = "Gui")]
    pub gui: bool,

    /// Serve the pool dashboard on http://127.0.0.1:8199 (off by default).
    ///
    /// Runs are headless, terminal logging only. GNOSTR_POOL_DASHBOARD=0 forces
    /// it off even with the flag.
    #[arg(long, help_heading = "Gui")]
    pub dashboard: bool,

    /// Open the dashboard in the default browser once it serves.
    ///
    /// Only meaningful with --dashboard: polls the URL until it answers,
    /// then launches the platform opener (macOS `open`, else `xdg-open`).
    /// On --chain testnet5 a second tab opens the public miner-stats
    /// lookup for the pool's payout address (testnet5.com/miner).
    #[arg(long, help_heading = "Gui")]
    pub open: bool,

    /// CPU usage cap (duty cycle, 1-100) for each CPU miner.
    #[arg(
        long,
        help_heading = "Mining",
        default_value_t = 1,
        value_parser = clap::value_parser!(u64).range(1..=100)
    )]
    pub cpu_percent: u64,

    /// Full reset before boot — every TEST network (never mainnet).
    ///
    /// Stop the chain node, pool server, miners and IPFS daemons, then
    /// wipe this chain's datadir + wallets (custom signets: only their
    /// fingerprint namespace), the mesh repos (peer IDs change!), TP
    /// chains and logs. Safe because test-network keys are
    /// deterministic — wallets re-derive, chains re-mint/re-sync.
    #[arg(long, help_heading = "Lifecycle")]
    pub clean: bool,

    /// Chain to boot the cluster on.
    ///
    /// "regtest" (default), "testnet5" — the BIP95 draft whose rules
    /// rbitcoin validates — or "signet": the GLOBAL public signet
    /// (official challenge; the sidecar peers with the real network
    /// and the pool runs its economy on live templates), or a private
    /// mintable signet with --signetchallenge 51 (OP_TRUE) and
    /// --signet-block-time. See docs/SIGNET_MODES.md. Testnet5 ships
    /// no seeds: the chain node dials the public seed from the
    /// in-tree example conf (GNOSTR_CHAIN_ADDNODE overrides, legacy
    /// name GNOSTR_T5_ADDNODE); point BITCOIND_BIN at a
    /// testnet5-capable build for the wallet sidecar. Private chains
    /// that must accept REMOTE chain peers (the MM tooling) set
    /// GNOSTR_CHAIN_LISTEN=0.0.0.0 to open the p2p port to the LAN.
    #[arg(long, help_heading = "Chain", default_value = "regtest")]
    pub chain: String,

    /// Custom signet: mint a signed block every SECS (0 = off).
    ///
    /// rbitcoin produces the block itself against the signet challenge
    /// (--signetchallenge), so the chain advances without a miner — the
    /// payout loop runs on a schedule. Signet only; ignored on other
    /// chains.
    #[arg(long, help_heading = "Chain", default_value_t = 0)]
    pub signet_block_time: u16,

    /// Custom signet: the challenge script, hex. Default (hidden for
    /// readability): Core's OFFICIAL signet challenge — the real
    /// signet and its block signer; transcribed from the in-tree
    /// Core's src/kernel/chainparams.cpp, guarded by
    /// signet_default_challenge_matches_core_source. Pass 51 (OP_TRUE)
    /// for the private signet the pool mints itself with
    /// --signet-block-time — the pool holds no official-signet signer
    /// keys and cannot mint against the default. Every launched node
    /// (rbitcoin-node, wallet sidecar, Qt) validates blocks against
    /// this, and the signet datadir is namespaced by its fingerprint,
    /// so two signets never share a store. Signet only; ignored
    /// elsewhere.
    #[arg(
        long,
        help_heading = "Chain",
        default_value = SIGNET_CHALLENGE_DEFAULT,
        hide_default_value = true,
        value_parser = crate::chain::valid_signet_challenge
    )]
    pub signetchallenge: String,

    /// Run no local CPU miners.
    ///
    /// In cluster mode, boots the chain, pool nodes, pool server, and
    /// verifier only (remote miners join via --connect or --join). In
    /// --connect / --join mode, joins the mesh without cpu_miner_sv2.
    #[arg(long, help_heading = "Lifecycle")]
    pub no_mine: bool,

    /// Debug: assemble the verified mining quorum as fast as possible.
    ///
    /// Tiny measurement windows (4s), low share target (8 leading-zero
    /// bits, GNOSTR_SHARE_BITS overrides), 2s aggregator.
    /// Measurements are coarser and noisier; for development only.
    #[arg(
        long,
        help_heading = "Lifecycle",
        help = "Debug: assemble the verified quorum fast (development only)",
        long_help = concat!(
            "Debug: assemble the verified mining quorum as fast as",
            " possible.\n",
            "Tiny measurement windows (4s), low share target (8",
            " leading-zero bits, GNOSTR_SHARE_BITS overrides), 2s",
            " aggregator. Measurements are coarser and noisier; for",
            " development only."
        )
    )]
    pub debug_quorum: bool,

    /// Bitcoin node datadir (created if missing).
    ///
    /// Defaults to ./data/<chain> (./data/regtest, ./data/testnet5,
    /// ./data/signet) so networks never share a store.
    #[arg(long, help_heading = "Chain", default_value = "./data")]
    pub datadir: PathBuf,

    /// Bitcoin node config file (passed to rbitcoin-node --conf).
    ///
    /// Optional snake_case key=value file for extra rbitcoin knobs.
    /// The orchestrator's explicit flags (--network, --datadir, RPC,
    /// SV2 TP, mempool, fee floor) still win on duplicate keys.
    #[arg(long, help_heading = "Chain")]
    pub conf: Option<PathBuf>,

    /// Log verbosity: off, error, warn, info, debug or trace.
    ///
    /// Diagnostics go to stderr; stdout keeps the run summary.
    #[arg(
        long,
        help_heading = "Lifecycle",
        default_value = "info",
        value_parser = parse_log_level
    )]
    pub logging: log::LevelFilter,

    /// Print short help.
    #[arg(
        short = 'h',
        action = clap::ArgAction::HelpShort,
        help_heading = "Lifecycle"
    )]
    pub help_short: Option<bool>,

    /// Print verbose help.
    #[arg(
        long = "help",
        action = clap::ArgAction::HelpLong,
        help_heading = "Lifecycle"
    )]
    pub help_long: Option<bool>,
}

fn parse_log_level(s: &str) -> Result<log::LevelFilter, String> {
    s.parse()
        .map_err(|_| format!("invalid --logging level '{s}'"))
}

struct StderrLogger;

impl log::Log for StderrLogger {
    fn enabled(&self, _: &log::Metadata) -> bool {
        true
    }
    fn log(&self, rec: &log::Record) {
        // Stamp every line with the short build hash so a debug capture is
        // self-describing: any log line identifies the commit that built it.
        // Once the orchestrator knows its network, the mesh scope rides
        // along (designer ask): regtest / testnet5 / signet /
        // signet-<fp8> — a captured line names its network too.
        // Wrap at the terminal width, capped at the repo's 80-column
        // rule (designer ask): continuation lines indent under the
        // message start, and identifiers are never split (util's
        // wrap_log_line — a broken hash breaks copy-paste).
        let prefix = match crate::paths::network_label() {
            Some(net) => format!(
                "{:5} {} [{}] {}: ",
                rec.level(),
                env!("BUILD_GIT_HASH"),
                net,
                rec.target()
            ),
            None => format!(
                "{:5} {} {}: ",
                rec.level(),
                env!("BUILD_GIT_HASH"),
                rec.target()
            ),
        };
        let width = crate::util::log_wrap_width();
        let msg = crate::util::wrap_log_line(
            &rec.args().to_string(),
            prefix.chars().count(),
            width,
        );
        eprintln!("{prefix}{msg}")
    }
    fn flush(&self) {}
}

static LOGGER: StderrLogger = StderrLogger;

pub fn init_logging(level: log::LevelFilter) {
    let _ = log::set_logger(&LOGGER);
    log::set_max_level(level);
}

/// Validate cross-flag constraints and derive the miner's gap/delay specs.
///
/// Exits with a message on invalid input — that is the CLI contract, shared
/// by both modes. Returns `(gaps_toml, delay_ms)`, the parsed forms handed
/// to the mining stack (None when the flag was not given).
impl Args {
    /// The validated [`crate::chain::ChainNet`] for `--chain`.
    pub fn net(&self) -> crate::chain::ChainNet {
        crate::chain::ChainNet::parse(&self.chain)
            .expect("--chain validated in validate_and_derive")
    }

    /// `--connect` / `--join` without `--pools`: this process joins an
    /// existing pool as a miner. A joiner runs no pool server or TP
    /// client, so it must never mint kick/signet blocks onto a chain
    /// the pool is already mining.
    pub fn is_connect_only(&self) -> bool {
        (self.connect.is_some() || self.join) && self.pools.is_none()
    }
}

pub fn validate_and_derive(args: &Args) -> (Option<String>, Option<String>) {
    if let Err(e) = validate_mining_flags(args) {
        eprintln!("{e}");
        std::process::exit(1);
    }
    if let Some(p) = args.protocol.as_deref() {
        if p.trim().is_empty() {
            eprintln!("--protocol must not be empty or whitespace-only");
            std::process::exit(1);
        }
    }
    if crate::chain::ChainNet::parse(&args.chain).is_none() {
        eprintln!(
            "--chain must be 'regtest', 'testnet5' or 'signet' (got '{}')",
            args.chain
        );
        std::process::exit(1);
    }
    if let Some(l) = args.cluster_label.as_deref() {
        if l.trim().is_empty() {
            eprintln!("--cluster-label must not be empty or whitespace-only");
            std::process::exit(1);
        }
    }
    if let Err(e) = validate_conf_file(args.conf.as_deref()) {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
    // --gaps is a switch (designer call): when set, miners mine ONLY the
    // gap ranges — the preset. --mixed (cluster mode) splits the run's
    // miners into two classes: even positions hash the full 32-bit nonce
    // range, odd positions hash only the gaps.
    let gaps_spec = if args.gaps || args.mixed {
        Some("example")
    } else {
        None
    };
    let gaps_toml = match gaps_spec.map(crate::util::gaps_to_toml) {
        Some(Ok(g)) => Some(g),
        Some(Err(e)) => {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
        None => None,
    };
    let delay_ms = match args.delay.as_deref().map(crate::util::delay_to_ms) {
        Some(Ok(d)) => Some(d),
        Some(Err(e)) => {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
        None => None,
    };
    (gaps_toml, delay_ms)
}

/// `--conf` must name an existing regular file: rbitcoin-node exits at
/// startup on a missing conf, which would otherwise surface only after
/// the 30s RPC wait as a generic "chain node not answering".
pub fn validate_conf_file(
    conf: Option<&std::path::Path>,
) -> Result<(), String> {
    if let Some(path) = conf {
        if !path.is_file() {
            return Err(format!(
                "--conf {} does not exist or is not a regular file",
                path.display()
            ));
        }
    }
    Ok(())
}

/// Cross-flag checks for the local miner set and nonce partitioning.
pub fn validate_mining_flags(args: &Args) -> Result<(), String> {
    if args.miners < 1 {
        return Err("--miners must be a positive integer".into());
    }
    if args.mixed && args.miners < 2 {
        return Err("--mixed requires --miners 2 or more".into());
    }
    if args.mixed && args.nonce_stride.is_some() {
        return Err("--nonce-stride cannot be combined with --mixed".into());
    }
    if args.no_mine && args.mixed {
        return Err("--mixed requires local miners (remove --no-mine)".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{validate_conf_file, validate_mining_flags, Args};
    use clap::CommandFactory;

    /// The rendered help (short AND long) must wrap within 80 columns on
    /// any terminal — `max_term_width = 80` above is what enforces it;
    /// this test fails if that attribute ever disappears or drifts.
    #[test]
    fn help_renders_within_80_columns() {
        let mut cmd = <Args as CommandFactory>::command();
        for (label, help) in [
            ("short", cmd.render_help().to_string()),
            ("long", cmd.render_long_help().to_string()),
        ] {
            for line in help.lines() {
                // chars, not bytes: em-dashes and quotes are multibyte
                // but occupy one column.
                let cols = line.chars().count();
                assert!(
                    cols <= 80,
                    "{label} help line is {cols} columns (max 80): {line}"
                );
            }
        }
        let _ = &mut cmd;
    }

    /// Doc comments become clap help text; keep them inside the 80-column
    /// convention so `-h` renders cleanly in a classic terminal.
    #[test]
    fn cli_docs_respect_80_columns() {
        for (n, line) in include_str!("cli.rs").lines().enumerate() {
            let t = line.trim_start();
            if t.starts_with("///") {
                assert!(
                    line.len() <= 80,
                    "cli.rs:{} is {} columns (max 80): {}",
                    n + 1,
                    line.len(),
                    line.trim()
                );
            }
        }
    }

    /// --signetchallenge defaults to Core's official signet challenge
    /// (hidden from help for readability — the blob is ~140 chars), 51
    /// selects the private mintable signet, and non-hex is rejected.
    #[test]
    fn signetchallenge_defaults_to_core_and_validates() {
        use clap::Parser;
        let args = Args::try_parse_from(["gnostr-pool-orchestrator"]).unwrap();
        assert_eq!(
            args.signetchallenge,
            crate::chain::SIGNET_CHALLENGE_DEFAULT
        );
        let args =
            Args::try_parse_from(["x", "--signetchallenge", "51"]).unwrap();
        assert_eq!(args.signetchallenge, "51");
        assert!(Args::try_parse_from(["x", "--signetchallenge", "zz"]).is_err());
        assert!(
            Args::try_parse_from(["x", "--signetchallenge", "5"]).is_err(),
            "odd-length hex"
        );
    }

    /// --conf is optional; when given it must be an existing regular file.
    #[test]
    fn conf_parses_and_validates_existing_file() {
        use clap::Parser;
        let args = Args::try_parse_from(["x"]).unwrap();
        assert_eq!(args.conf, None);
        assert!(validate_conf_file(args.conf.as_deref()).is_ok());

        let args =
            Args::try_parse_from(["x", "--conf", "./node.conf"]).unwrap();
        assert_eq!(args.conf, Some(std::path::PathBuf::from("./node.conf")));

        let dir = std::env::temp_dir()
            .join(format!("gnostr-cli-conf-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("node.conf");
        std::fs::write(&file, "max_inbound=8\n").unwrap();
        assert!(validate_conf_file(Some(&file)).is_ok());
        assert!(validate_conf_file(Some(&dir)).is_err());
        let missing = dir.join("missing.conf");
        let err = validate_conf_file(Some(&missing)).unwrap_err();
        assert!(err.contains("--conf"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Joiners (--connect / --join without --pools) never run a pool and
    /// must never mint kick/signet blocks onto the pool's chain.
    #[test]
    fn connect_only_distinguishes_joiners_from_pools() {
        use clap::Parser;
        let parse = |extra: &[&str]| {
            let mut argv = vec!["x"];
            argv.extend_from_slice(extra);
            Args::try_parse_from(argv).unwrap()
        };
        assert!(!parse(&[]).is_connect_only());
        assert!(!parse(&["--pools", "2"]).is_connect_only());
        assert!(
            parse(&["--connect", "/ip4/127.0.0.1/tcp/4101"]).is_connect_only()
        );
        assert!(parse(&["--join"]).is_connect_only());
        assert!(!parse(&["--join", "--pools", "2"]).is_connect_only());
        assert!(!parse(&["--connect", "12D3KooW", "--pools", "1"])
            .is_connect_only());
    }

    /// --nonce-stride defaults to unset, rejects 0, and conflicts with
    /// --mixed; --no-mine conflicts with --mixed.
    #[test]
    fn nonce_stride_and_no_mine_flags_validate() {
        use clap::Parser;
        let parse = |extra: &[&str]| {
            let mut argv = vec!["x"];
            argv.extend_from_slice(extra);
            Args::try_parse_from(argv)
        };
        let default = parse(&[]).unwrap();
        assert_eq!(default.nonce_stride, None);
        assert!(validate_mining_flags(&default).is_ok());

        let pool_only = parse(&["--pools", "2", "--no-mine"]).unwrap();
        assert!(pool_only.no_mine);
        assert!(validate_mining_flags(&pool_only).is_ok());

        let remote = parse(&[
            "--connect",
            "12D3KooW",
            "--nonce-start",
            "1",
            "--nonce-stride",
            "3",
        ])
        .unwrap();
        assert_eq!(remote.nonce_start, Some(1));
        assert_eq!(remote.nonce_stride, Some(3));
        assert!(validate_mining_flags(&remote).is_ok());

        assert!(parse(&["--nonce-stride", "0"]).is_err());
        let mixed_stride =
            parse(&["--mixed", "--miners", "2", "--nonce-stride", "3"])
                .unwrap();
        assert!(validate_mining_flags(&mixed_stride).is_err());
        let no_mine_mixed =
            parse(&["--no-mine", "--mixed", "--miners", "2"]).unwrap();
        assert!(validate_mining_flags(&no_mine_mixed).is_err());
    }
}
