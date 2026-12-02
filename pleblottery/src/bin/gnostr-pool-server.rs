use integration_tests_sv2::*;
use pleblottery::{service::PlebLotteryService, state::SharedStateHandle};
use serde::Deserialize;
use std::time::Duration;
use tokio::time::sleep;

#[derive(Deserialize, Debug, Clone)]
pub struct BlockTemplate {
    pub previousblockhash: String,
    pub height: u64,
    pub bits: String,
    pub curtime: u64,
    pub target: String,
    pub coinbasevalue: u64,
}

#[derive(Deserialize, Debug)]
struct JsonRpcResponse<T> {
    result: Option<T>,
    error: Option<serde_json::Value>,
}

#[derive(Deserialize, Debug)]
struct BlockchainInfo {
    chain: String,
}

/// Polls a local `bitcoind` for block templates over JSON-RPC. Works on any
/// network the node is on (main, test, testnet4, signet, regtest); the
/// network is detected from the node itself via `getblockchaininfo`.
pub struct BitcoindTemplateProvider {
    rpc_url: String,
    user: String,
    pass: String,
}

impl BitcoindTemplateProvider {
    pub fn new(url: &str, user: &str, pass: &str) -> Self {
        Self {
            rpc_url: url.to_string(),
            user: user.to_string(),
            pass: pass.to_string(),
        }
    }

    /// One JSON-RPC call inside spawn_blocking.
    async fn rpc_call<T: serde::de::DeserializeOwned + Send + 'static>(
        &self,
        method: &str,
        params: serde_json::Value,
    ) -> Result<T, Box<dyn std::error::Error + Send + Sync>> {
        let rpc_url = self.rpc_url.clone();
        let user = self.user.clone();
        let pass = self.pass.clone();
        let method = method.to_string();

        tokio::task::spawn_blocking(
            move || -> Result<T, Box<dyn std::error::Error + Send + Sync>> {
                use base64::{engine::general_purpose, Engine as _};
                let auth_header = format!(
                    "Basic {}",
                    general_purpose::STANDARD
                        .encode(format!("{}:{}", user, pass))
                );

                let resp = ureq::post(&rpc_url)
                    .set("Authorization", &auth_header)
                    .send_json(serde_json::json!({
                        "jsonrpc": "1.0",
                        "id": "pleblottery",
                        "method": method,
                        "params": params,
                    }))?;

                let rpc_res: JsonRpcResponse<T> = resp.into_json()?;
                if let Some(err) = rpc_res.error {
                    return Err(format!("RPC Error: {:?}", err).into());
                }
                rpc_res
                    .result
                    .ok_or_else(|| format!("Empty result from {method}").into())
            },
        )
        .await?
    }

    /// Asks the node which chain it is on: main, test, testnet4, signet or
    /// regtest (the `chain` field of `getblockchaininfo`).
    pub async fn fetch_chain(
        &self,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        let info: BlockchainInfo = self
            .rpc_call("getblockchaininfo", serde_json::json!([]))
            .await?;
        Ok(info.chain)
    }

    /// Polls `bitcoind` for `getblocktemplate`. Signet nodes require the
    /// signet rule set (Core and rbitcoin both 500 without it).
    pub async fn fetch_template(
        &self,
        chain: &str,
    ) -> Result<BlockTemplate, Box<dyn std::error::Error + Send + Sync>> {
        let rules: &[&str] = if chain == "signet" {
            &["segwit", "signet"]
        } else {
            &["segwit"]
        };
        self.rpc_call(
            "getblocktemplate",
            serde_json::json!([{"rules": rules}]),
        )
        .await
    }

    /// Starts the background sync loop that polls bitcoind
    pub async fn start_bridging<F>(&self, chain: &str, mut on_new_template: F)
    where
        F: FnMut(BlockTemplate) + Send + 'static,
    {
        println!(
            "🌉 bitcoind TDP Bridge started ({chain}). Polling {}...",
            self.rpc_url
        );
        let mut last_hash = String::new();

        loop {
            match self.fetch_template(chain).await {
                Ok(template) => {
                    if template.previousblockhash != last_hash {
                        println!(
                            "📦 New Block Template fetched from bitcoind ({chain})! Height: {}, PrevHash: {}",
                            template.height, template.previousblockhash
                        );
                        last_hash = template.previousblockhash.clone();
                        on_new_template(template);
                    }
                }
                Err(e) => {
                    eprintln!(
                        "⚠️ Failed to fetch block template from bitcoind: {}",
                        e
                    );
                }
            }

            // Poll every 2 seconds
            sleep(Duration::from_secs(2)).await;
        }
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    if std::env::args()
        .skip(1)
        .any(|a| a == "-V" || a == "--version")
    {
        println!(
            "gnostr-pool-server {} ({})",
            env!("CARGO_PKG_VERSION"),
            env!("BUILD_GIT_HASH")
        );
        return Ok(());
    }
    // Initialize tracing/logging. RUST_LOG controls verbosity
    // (e.g. RUST_LOG=debug); unset defaults to info, matching the
    // orchestrator's --logging default.
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .try_init();

    println!("🚀 Starting Stratum V2 Template Provider server...");

    // 1. Start the upstream SV2 Template Provider server dynamically. The
    // template interval defaults to 20s; PLEBLOTTERY_SV2_INTERVAL overrides
    // it (the orchestrator sets 2s with --debug-quorum so the pool picks up
    // the first verified split immediately).
    let sv2_interval = std::env::var("PLEBLOTTERY_SV2_INTERVAL")
        .ok()
        .and_then(|v| v.parse::<u32>().ok());
    // Template source (E3.6): an external SV2 TP when PLEBLOTTERY_TP_ADDR
    // is set; otherwise start our own provider, whose isolated bitcoind has
    // an empty mempool, so jobs are coinbase-only and the anchor delegation
    // never fires. auth_pk stays unset (unauthenticated), matching the
    // committed config.
    //
    // The orchestrator ALWAYS sets PLEBLOTTERY_TP_ADDR to rbitcoin-node's
    // TP (127.0.0.1:8442): the pool then mines the orchestrator's chain
    // and SubmitSolution lands pool-found blocks on it. The sv2-services
    // client ↔ rbitcoin TP handshake this required was fixed in the E3.6
    // arc (setup_connection_flags=0, group_channel_id) and is verified
    // live. The embedded provider remains for standalone pool development
    // only — blocks mined there reach no other node.
    let (_tp, tp_address) = match std::env::var("PLEBLOTTERY_TP_ADDR") {
        Ok(addr) if !addr.trim().is_empty() => {
            println!("📦 Using external SV2 Template Provider at {addr}");
            let parsed = addr
                .parse()
                .expect("PLEBLOTTERY_TP_ADDR must be host:port");
            (None, parsed)
        }
        _ => {
            let (tp, addr) = start_template_provider(sv2_interval);
            (Some(tp), addr)
        }
    };
    println!(
        "📦 Upstream SV2 Template Provider running at {}",
        tp_address
    );
    // Hand the TP address to the launcher script through a file: grepping it
    // out of the log races with log truncation when runs overlap.
    if let Ok(path) = std::env::var("PLEBLOTTERY_TP_ADDR_FILE") {
        if let Err(e) = std::fs::write(&path, tp_address.to_string()) {
            eprintln!("⚠️ could not write TP address file {path}: {e}");
        }
    }

    // 2. Load config (PLEBLOTTERY_CONFIG overrides the path; the run script
    // points it at a generated copy that pays the node's own regtest wallet)
    // and override server_addr with the dynamic provider address.
    let config_path = std::env::var("PLEBLOTTERY_CONFIG")
        .unwrap_or_else(|_| "./config.toml".to_string());
    let mut config =
        pleblottery::config::PleblotteryConfig::from_file(&config_path)
            .unwrap_or_else(|e| panic!("Failed to load {config_path}: {e}"));

    config.template_distribution_config.server_addr = tp_address;

    let shared_state = SharedStateHandle::default();

    println!(
        "⚡ Starting Pleblottery Mining Server on port {}...",
        config.mining_server_config.listening_port
    );

    // Phase 1 of GNOSTR_POOL_PLAN.md: collect shares gossiped on the shares
    // pubsub topic into the share DAG. PLEBLOTTERY_IPFS_API (host:port)
    // overrides the config file's ipfs_api; PLEBLOTTERY_SHARES_TOPIC overrides
    // the topic (the orchestrator passes its chain-scoped namespace).
    let ipfs_api = std::env::var("PLEBLOTTERY_IPFS_API")
        .ok()
        .or_else(|| config.ipfs_api.clone());
    let shares_topic = std::env::var("PLEBLOTTERY_SHARES_TOPIC")
        .ok()
        .filter(|t| !t.trim().is_empty())
        .unwrap_or_else(|| {
            pleblottery::share_dag::DEFAULT_SHARES_TOPIC.to_string()
        });
    if let Some(api) = ipfs_api {
        println!("🔗 Share DAG collector subscribing via IPFS API {api}");
        pleblottery::share_dag::spawn_share_dag_task(
            &api,
            shared_state.clone(),
            &shares_topic,
        );
    }

    // 3. Initialize and start PlebLottery Service
    // The web server serves the pool dashboard API and — critically for
    // E3.5 — the anchor-delegation endpoint the delegated gaps miners
    // fetch (GET /api/delegation). It shares the mining service's state,
    // so it must run in THIS binary (src/main.rs's web server is a
    // different, unused entrypoint).
    {
        let web_config = config.web_config.clone();
        let web_state = shared_state.clone();
        tokio::spawn(async move {
            if let Err(e) = pleblottery::web::server::start_web_server(
                &web_config, web_state,
            )
            .await
            {
                eprintln!("⚠️ Web server failed: {e}");
            }
        });
    }

    // 3. Instantiate the template provider pointing at local bitcoind and
    // detect the network from the node BEFORE building the mining service,
    // so the pool validates coinbase-split addresses against the ACTUAL
    // chain rather than a possibly-stale config `network`. (The committed
    // config defaults to regtest; on signet that mismatch made parse_split
    // reject every signet split address, so the quorum read as unverified
    // and the pool never sent jobs.) Defaults match the hardcoded node
    // settings in the gnostr-pool orchestrator (regtest, RPC 18443,
    // pleb/pleb); override with PLEBLOTTERY_BITCOIN_RPC_URL / _USER / _PASS.
    let provider = BitcoindTemplateProvider::new(
        &std::env::var("PLEBLOTTERY_BITCOIN_RPC_URL")
            .unwrap_or_else(|_| "http://127.0.0.1:18443".to_string()),
        &std::env::var("PLEBLOTTERY_BITCOIN_RPC_USER")
            .unwrap_or_else(|_| "pleb".to_string()),
        &std::env::var("PLEBLOTTERY_BITCOIN_RPC_PASS")
            .unwrap_or_else(|_| "pleb".to_string()),
    );
    let chain = match provider.fetch_chain().await {
        Ok(chain) => {
            println!("⛓️  bitcoind reports chain: {chain}");
            chain
        }
        Err(e) => {
            eprintln!("⚠️ Could not detect bitcoin network from bitcoind: {e}");
            "unknown".to_string()
        }
    };
    // Validate against the detected network; warn if the config disagrees.
    if let Some(detected) = pleblottery::config::parse_bitcoin_network(&chain)
    {
        if let Some(declared) = config.mining_server_config.bitcoin_network {
            if declared != detected {
                eprintln!(
                    "⚠️ config declares network '{}' but bitcoind is on \
                     '{chain}'; using the detected network for validation",
                    declared.to_core_arg()
                );
            }
        }
        config.mining_server_config.bitcoin_network = Some(detected);
    }

    // 4. Initialize and start PlebLottery Service
    let mut pleblottery_service = PlebLotteryService::new(
        config.mining_server_config.clone(),
        config.template_distribution_config.clone(),
        shared_state,
    )
    .await?;

    tokio::spawn(async move {
        if let Err(e) = pleblottery_service.start().await {
            eprintln!("PlebLottery service error: {:?}", e);
        }
    });

    // 5. Start bridging templates in the background
    let bridge_chain = chain.clone();
    tokio::spawn(async move {
        let cb_chain = bridge_chain.clone();
        provider
            .start_bridging(&bridge_chain, move |template| {
                println!(
                    "🔄 Forwarding {cb_chain} template height {} to SV2 server",
                    template.height
                );
            })
            .await;
    });

    println!("✅ Pleblottery + bitcoind ({chain}) bridge is live! Downstream miners can connect.");
    println!("Press Ctrl-C to stop.");

    // Keep alive
    loop {
        sleep(Duration::from_secs(3600)).await;
    }
}
