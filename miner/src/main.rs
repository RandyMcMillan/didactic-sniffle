//! The `cpu_miner_sv2` binary: loads the configuration, runs one `Sv2CpuMiner` and turns
//! its outcome into the exit status.

mod args;

use cpu_miner_sv2::client::Sv2CpuMiner;
use std::process::ExitCode;
use stratum_apps::config_helpers::logging::init_logging;

use crate::args::process_cli_args;

#[tokio::main]
async fn main() -> ExitCode {
    let config = process_cli_args().unwrap_or_else(|e| {
        eprintln!("Sv2 CPU Miner config error: {e}");
        std::process::exit(1);
    });

    init_logging(config.log_file.as_deref());

    // A refused/dropped connection is not fatal: the pool server may
    // still be booting (its binary builds first) or respawning under its
    // supervisor — reconnect with a short backoff instead of exiting and
    // leaving the pool with no hashrate. Fatal (config/protocol) errors
    // still exit.
    let exit_code = loop {
        let mut client = Sv2CpuMiner::new(config.clone()).await;
        let result = tokio::select! {
            result = client.start() => result,
            _ = tokio::signal::ctrl_c() => {
                tracing::info!("Received Ctrl+C, shutting down...");
                client.shutdown().await;
                break ExitCode::SUCCESS;
            }
        };
        match result {
            Ok(()) => {
                client.shutdown().await;
                break ExitCode::SUCCESS;
            }
            Err(cpu_miner_sv2::error::Sv2CpuMinerError::Io(e)) => {
                tracing::error!(
                    "Client connection error: {e} — reconnecting in 5s"
                );
                client.shutdown().await;
                tokio::time::sleep(std::time::Duration::from_secs(5))
                    .await;
            }
            Err(e) => {
                tracing::error!("Client error: {e}");
                client.shutdown().await;
                break ExitCode::FAILURE;
            }
        }
    };
    exit_code
}
