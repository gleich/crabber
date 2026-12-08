use std::{collections::HashMap, fs, path::PathBuf, sync::LazyLock};

use anyhow::{Context, Ok, Result, bail};
use clap::Parser;
use serde::{Deserialize, Serialize};
use tracing::info;

use crate::cli;

pub static CONFIG: LazyLock<Config> = LazyLock::new(|| {
    let args = cli::Args::parse();
    read(&args).unwrap_or_else(|err| {
        eprintln!("failed to read configuration file: {err:#}");
        std::process::exit(1);
    })
});

#[derive(Debug, Serialize, Deserialize)]
pub struct Config {
    pub name: String,
    pub root_filesystem: PathBuf,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub environment_variables: HashMap<String, String>,
    pub memory_limit_mb: Option<u64>,
    pub cpu_limit_percent: Option<u64>,
    pub max_pids: Option<i64>,
}

fn read(args: &cli::Args) -> Result<Config> {
    let path = &args.config;
    let contents = fs::read_to_string(path).context(format!("reading from {}", path.display()))?;
    let config: Config = toml::from_str(&contents).context("parsing toml")?;

    // validating
    let rootfs = &config.root_filesystem;
    if !rootfs.exists() {
        bail!("{} (root_filesystem) doesn't exist", rootfs.display());
    }

    info!("loaded configuration from {}", path.display());
    Ok(config)
}
