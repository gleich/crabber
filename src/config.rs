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
}

impl Config {
    pub fn new(args: &cli::Args) -> Result<Self> {
        let path = &args.filepath;
        let contents = fs::read_to_string(path).context(format!("reading from {}", path))?;
        let config = toml::from_str(&contents).context("parsing toml")?;
        info!("loaded configuration from {}", path);
        Ok(config)
    }
}
