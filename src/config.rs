use std::env;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result};

use crate::up_next::UpNextOptions;

pub const DEFAULT_MUSIC_DIR: &str = "/music";
pub const DEFAULT_DATA_DIR: &str = "/data";
pub const DEFAULT_PORT: u16 = 8080;
pub const DEFAULT_SCAN_BATCH_SIZE: usize = 25;
pub const DEFAULT_SCAN_EVENT_DEBOUNCE_MS: u64 = 250;
pub const DEFAULT_SCAN_RECONCILE_INTERVAL_SECS: u64 = 300;

#[derive(Debug, Clone)]
pub struct Config {
    pub music_dir: PathBuf,
    pub data_dir: PathBuf,
    pub port: u16,
    pub expected_authorities: Vec<String>,
    pub scan_batch_size: usize,
    pub scan_batch_delay: Duration,
    pub scan_event_debounce: Duration,
    pub scan_reconcile_interval: Duration,
    pub test_scan_gate_dir: Option<PathBuf>,
    pub up_next_batch_size: usize,
    pub up_next_candidate_limit: usize,
    pub up_next_batch_delay: Duration,
    pub test_up_next_gate_dir: Option<PathBuf>,
}

impl Config {
    pub fn from_env() -> Result<Self> {
        let music_dir = PathBuf::from(env_or_default("MUSIC_DIR", DEFAULT_MUSIC_DIR));
        let data_dir = PathBuf::from(env_or_default("DATA_DIR", DEFAULT_DATA_DIR));
        let port_value = env_or_default("PORT", &DEFAULT_PORT.to_string());
        let port = port_value
            .parse::<u16>()
            .with_context(|| format!("PORT must be a valid port number, got {port_value:?}"))?;

        let expected_authorities = match optional_env("EXPECTED_AUTHORITIES")? {
            Some(value) => {
                let authorities = value
                    .split(',')
                    .map(str::trim)
                    .filter(|authority| !authority.is_empty())
                    .map(validate_expected_authority)
                    .collect::<Result<Vec<_>>>()?;
                if authorities.is_empty() {
                    anyhow::bail!("EXPECTED_AUTHORITIES must contain at least one authority");
                }
                authorities
            }
            None => vec![
                format!("127.0.0.1:{port}"),
                format!("localhost:{port}"),
                format!("[::1]:{port}"),
            ],
        };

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
        let scan_event_debounce_ms = match optional_env("SCAN_EVENT_DEBOUNCE_MS")? {
            Some(value) => value
                .parse::<u64>()
                .with_context(|| format!("invalid scan event debounce {value:?}"))?,
            None => DEFAULT_SCAN_EVENT_DEBOUNCE_MS,
        };
        let scan_reconcile_interval_secs = match optional_env("SCAN_RECONCILE_INTERVAL_SECS")? {
            Some(value) => value
                .parse::<u64>()
                .with_context(|| format!("invalid scan reconciliation interval {value:?}"))?,
            None => DEFAULT_SCAN_RECONCILE_INTERVAL_SECS,
        };
        if scan_reconcile_interval_secs == 0 {
            anyhow::bail!("SCAN_RECONCILE_INTERVAL_SECS must be at least 1");
        }
        let test_scan_gate_dir =
            optional_env("MY_BUDDY_MATT_TEST_SCAN_GATE_DIR")?.map(PathBuf::from);
        let up_next_defaults = UpNextOptions::default();
        let up_next_batch_size = match optional_env("MY_BUDDY_MATT_TEST_UP_NEXT_BATCH_SIZE")? {
            Some(value) => value
                .parse::<usize>()
                .with_context(|| format!("invalid Up Next batch size {value:?}"))?,
            None => up_next_defaults.batch_size,
        };
        if up_next_batch_size == 0 {
            anyhow::bail!("MY_BUDDY_MATT_TEST_UP_NEXT_BATCH_SIZE must be at least 1");
        }
        let up_next_candidate_limit =
            match optional_env("MY_BUDDY_MATT_TEST_UP_NEXT_CANDIDATE_LIMIT")? {
                Some(value) => value
                    .parse::<usize>()
                    .with_context(|| format!("invalid Up Next candidate limit {value:?}"))?,
                None => up_next_defaults.candidate_limit,
            };
        if up_next_candidate_limit == 0 {
            anyhow::bail!("MY_BUDDY_MATT_TEST_UP_NEXT_CANDIDATE_LIMIT must be at least 1");
        }
        let up_next_delay_ms = match optional_env("MY_BUDDY_MATT_TEST_UP_NEXT_DELAY_MS")? {
            Some(value) => value
                .parse::<u64>()
                .with_context(|| format!("invalid Up Next delay {value:?}"))?,
            None => 0,
        };
        let test_up_next_gate_dir =
            optional_env("MY_BUDDY_MATT_TEST_UP_NEXT_GATE_DIR")?.map(PathBuf::from);

        Ok(Self {
            music_dir,
            data_dir,
            port,
            expected_authorities,
            scan_batch_size,
            scan_batch_delay: Duration::from_millis(scan_delay_ms),
            scan_event_debounce: Duration::from_millis(scan_event_debounce_ms),
            scan_reconcile_interval: Duration::from_secs(scan_reconcile_interval_secs),
            test_scan_gate_dir,
            up_next_batch_size,
            up_next_candidate_limit,
            up_next_batch_delay: Duration::from_millis(up_next_delay_ms),
            test_up_next_gate_dir,
        })
    }
}

fn validate_expected_authority(value: &str) -> Result<String> {
    if value.contains("://")
        || value.contains('/')
        || value.contains('@')
        || value.chars().any(char::is_whitespace)
    {
        anyhow::bail!(
            "invalid expected authority {value:?}; use host[:port] without a scheme or path"
        );
    }
    Ok(value.to_ascii_lowercase())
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
