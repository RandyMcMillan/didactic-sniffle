//! Command-line arguments and configuration loading for the Sv2 CPU Miner binary.

use clap::Parser;
use cpu_miner_sv2::config::Sv2CpuMinerConfig;
use cpu_miner_sv2::error::Sv2CpuMinerError;
use std::path::PathBuf;
use stratum_apps::config_helpers::load_config;

#[derive(Debug, Parser)]
#[command(
    author,
    version = concat!(env!("CARGO_PKG_VERSION"), " (", env!("BUILD_GIT_HASH"), ")"),
    about,
    long_about = None
)]
pub struct Args {
    #[arg(
        short = 'c',
        long = "config",
        help = "Path to the TOML configuration file",
        default_value = "config.toml"
    )]
    pub config_path: PathBuf,
    #[arg(
        short = 'f',
        long = "log-file",
        help = "Path to the log file. If not set, logs will only be written to stdout."
    )]
    pub log_file: Option<PathBuf>,
    #[arg(
        long = "delay",
        value_name = "DELAY",
        value_parser = parse_delay_ms,
        help = "Fixed delay between hash attempts, slowing block discovery: \
                a bare number or '250ms' is milliseconds, '2s'/'0.5s' seconds. \
                Overrides hash_delay_ms from the config."
    )]
    pub delay_ms: Option<u64>,
}

/// Parses a `--delay` value into milliseconds: `250`/`250ms` = 250 ms,
/// `2s`/`0.5s` = 2000/500 ms.
fn parse_delay_ms(s: &str) -> Result<u64, String> {
    if let Some(ms) = s.strip_suffix("ms") {
        return ms
            .trim()
            .parse::<u64>()
            .map_err(|e| format!("invalid milliseconds '{ms}': {e}"));
    }
    if let Some(secs) = s.strip_suffix('s') {
        let secs: f64 = secs
            .trim()
            .parse()
            .map_err(|e| format!("invalid seconds '{secs}': {e}"))?;
        return Ok((secs * 1000.0) as u64);
    }
    s.parse::<u64>().map_err(|e| {
        format!("invalid delay '{s}' (want e.g. 250, 250ms or 2s): {e}")
    })
}

/// Prefix for environment variables that override config file values, e.g.
/// `CPU_MINER__SERVER_ADDR`.
const ENV_PREFIX: &str = "CPU_MINER";

/// Comma-separated list fields of [`Sv2CpuMinerConfig`] (see `load_config`).
const LIST_KEYS: &[&str] = &[];

/// Externally tagged enum fields of [`Sv2CpuMinerConfig`] (see `load_config`).
const ENUM_KEYS: &[&str] = &[];

/// Process CLI args, if any.
pub fn process_cli_args() -> Result<Sv2CpuMinerConfig, Sv2CpuMinerError> {
    let args = Args::parse();

    // Env vars prefixed `CPU_MINER__` override values from the optional TOML file.
    let mut config: Sv2CpuMinerConfig =
        load_config(&args.config_path, ENV_PREFIX, LIST_KEYS, ENUM_KEYS)?;
    config.validate()?;

    // The CLI flag wins over a log_file set in the config.
    if let Some(log_file) = args.log_file {
        config.log_file = Some(log_file);
    }
    // So does --delay over hash_delay_ms.
    if let Some(delay_ms) = args.delay_ms {
        config.hash_delay_ms = delay_ms;
    }

    Ok(config)
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE_CONFIG: &str =
        concat!(env!("CARGO_MANIFEST_DIR"), "/config.toml");

    /// The shipped example leaves `auth_pk` unset (unauthenticated connections are
    /// supported), so this also proves the string-typed fields (`SocketAddr`)
    /// survive the loader.
    #[test]
    fn example_config_loads() {
        let config: Sv2CpuMinerConfig =
            load_config(EXAMPLE_CONFIG, ENV_PREFIX, LIST_KEYS, ENUM_KEYS)
                .unwrap_or_else(|e| panic!("config.toml must load: {e}"));
        assert!(config.auth_pk.is_none());
        assert!(config.validate().is_ok());
    }

    #[test]
    fn env_var_overrides_file_value() {
        // SAFETY: the tests in this module are the only writers of this variable.
        unsafe { std::env::set_var("CPU_MINER__N_STANDARD_CHANNELS", "7") };
        let config: Sv2CpuMinerConfig =
            load_config(EXAMPLE_CONFIG, ENV_PREFIX, LIST_KEYS, ENUM_KEYS)
                .unwrap_or_else(|e| panic!("{e}"));
        unsafe { std::env::remove_var("CPU_MINER__N_STANDARD_CHANNELS") };
        assert_eq!(config.n_standard_channels, 7);
    }

    #[test]
    fn delay_parses_milliseconds_and_seconds() {
        assert_eq!(parse_delay_ms("250"), Ok(250));
        assert_eq!(parse_delay_ms("250ms"), Ok(250));
        assert_eq!(parse_delay_ms("2s"), Ok(2000));
        assert_eq!(parse_delay_ms("0.5s"), Ok(500));
        assert!(parse_delay_ms("soon").is_err());
    }
}
