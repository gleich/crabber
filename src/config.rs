use std::{collections::HashMap, fs};

use anyhow::{Context, Ok, Result};
use serde::{Deserialize, Serialize};
use tracing::info;

use crate::cli;

#[derive(Debug, Serialize, Deserialize)]
pub struct Config {
    pub root_filesystem: String,
    pub container_path: String,
    pub hostname: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub environment_variables: HashMap<String, String>,
    #[serde(default)]
    pub mounts: Vec<String>,
    pub memory_limit_mb: Option<u64>,
    pub cpu_limit_percent: Option<u64>,
    pub max_pids: Option<i64>,
}

impl Config {
    pub fn new(args: &cli::Args) -> Result<Self> {
        let path = &args.filepath;
        let contents = fs::read_to_string(path).context(format!("reading from {}", path))?;
        let mut config: Config = toml::from_str(&contents).context("parsing toml")?;

        // Merge any CLI -v flags onto the TOML mounts (no-op if none were passed)
        config.mounts.extend(args.mounts.iter().cloned());

        info!("loaded configuration from {}", path);
        Ok(config)
    }
}
