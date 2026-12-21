use std::env;
use std::path::PathBuf;

use anyhow::{Context, Result};

pub const DEFAULT_MUSIC_DIR: &str = "/music";
pub const DEFAULT_DATA_DIR: &str = "/data";
pub const DEFAULT_PORT: u16 = 8080;

#[derive(Debug, Clone)]
pub struct Config {
    pub music_dir: PathBuf,
    pub data_dir: PathBuf,
    pub port: u16,
}

impl Config {
    pub fn from_env() -> Result<Self> {
        let music_dir = PathBuf::from(env_or_default("MUSIC_DIR", DEFAULT_MUSIC_DIR));
        let data_dir = PathBuf::from(env_or_default("DATA_DIR", DEFAULT_DATA_DIR));
        let port_value = env_or_default("PORT", &DEFAULT_PORT.to_string());
        let port = port_value
            .parse::<u16>()
            .with_context(|| format!("PORT must be a valid port number, got {port_value:?}"))?;

        Ok(Self {
            music_dir,
            data_dir,
            port,
        })
    }
}

fn env_or_default(name: &str, default: &str) -> String {
    match env::var(name) {
        Ok(value) if !value.trim().is_empty() => value,
        _ => default.to_string(),
    }
}
