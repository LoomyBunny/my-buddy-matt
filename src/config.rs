use std::env;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result};

pub const DEFAULT_MUSIC_DIR: &str = "/music";
pub const DEFAULT_DATA_DIR: &str = "/data";
pub const DEFAULT_PORT: u16 = 8080;
pub const DEFAULT_SCAN_BATCH_SIZE: usize = 25;

#[derive(Debug, Clone)]
pub struct Config {
    pub music_dir: PathBuf,
    pub data_dir: PathBuf,
    pub port: u16,
    pub scan_batch_size: usize,
    pub scan_batch_delay: Duration,
    pub test_scan_gate_dir: Option<PathBuf>,
}

impl Config {
    pub fn from_env() -> Result<Self> {
        let music_dir = PathBuf::from(env_or_default("MUSIC_DIR", DEFAULT_MUSIC_DIR));
        let data_dir = PathBuf::from(env_or_default("DATA_DIR", DEFAULT_DATA_DIR));
        let port_value = env_or_default("PORT", &DEFAULT_PORT.to_string());
        let port = port_value
            .parse::<u16>()
            .with_context(|| format!("PORT must be a valid port number, got {port_value:?}"))?;

        let scan_batch_size = match optional_env("MY_BUDDY_MATT_TEST_SCAN_BATCH_SIZE")? {
            Some(value) => value
                .parse::<usize>()
                .with_context(|| format!("invalid scan batch size {value:?}"))?,
            None => DEFAULT_SCAN_BATCH_SIZE,
        };
        if scan_batch_size == 0 {
            anyhow::bail!("MY_BUDDY_MATT_TEST_SCAN_BATCH_SIZE must be at least 1");
        }
        let scan_delay_ms = match optional_env("MY_BUDDY_MATT_TEST_SCAN_DELAY_MS")? {
            Some(value) => value
                .parse::<u64>()
                .with_context(|| format!("invalid scan delay {value:?}"))?,
            None => 0,
        };
        let test_scan_gate_dir =
            optional_env("MY_BUDDY_MATT_TEST_SCAN_GATE_DIR")?.map(PathBuf::from);

        Ok(Self {
            music_dir,
            data_dir,
            port,
            scan_batch_size,
            scan_batch_delay: Duration::from_millis(scan_delay_ms),
            test_scan_gate_dir,
        })
    }
}

fn optional_env(name: &str) -> Result<Option<String>> {
    match env::var(name) {
        Ok(value) if !value.trim().is_empty() => Ok(Some(value)),
        _ => Ok(None),
    }
}

fn env_or_default(name: &str, default: &str) -> String {
    match env::var(name) {
        Ok(value) if !value.trim().is_empty() => value,
        _ => default.to_string(),
    }
}
