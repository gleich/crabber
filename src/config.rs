use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use once_cell::sync::OnceCell;
use serde::{Deserialize, Serialize};
use tracing::info;

static CONFIG: OnceCell<Config> = OnceCell::new();

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Config {
    pub name: String,
    pub root_filesystem: PathBuf,
    #[serde(flatten)]
    pub invocation: Invocation,
    #[serde(default)]
    pub environment_variables: HashMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mounts: Vec<String>,
    pub memory_limit_mb: Option<u64>,
    pub cpu_limit_percent: Option<u64>,
    pub max_pids: Option<i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Invocation {
    #[serde(rename = "command")]
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
}

impl Invocation {
    pub fn from_argv(argv: Vec<String>) -> Option<Self> {
        let mut args = argv.into_iter();
        Some(Self {
            program: args.next()?,
            args: args.collect(),
        })
    }

    pub fn shell(args: Vec<String>) -> Self {
        Self {
            program: "/bin/sh".to_owned(),
            args,
        }
    }
}

impl Config {
    pub fn global(path: Option<&Path>) -> Result<&'static Self> {
        CONFIG.get_or_try_init(|| Self::read(path.unwrap_or(Path::new("crabber.toml"))))
    }

    fn read(path: &Path) -> Result<Self> {
        let contents = fs::read_to_string(path)
            .with_context(|| format!("reading {}", path.display()))?;
        let config: Self = toml::from_str(&contents)
            .with_context(|| format!("parsing {}", path.display()))?;
        ensure!(
            config.root_filesystem.is_dir(),
            "{} (root_filesystem) must be a directory",
            config.root_filesystem.display()
        );
        info!("loaded configuration from {}", path.display());
        Ok(config)
    }
}
