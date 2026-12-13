use std::{path::PathBuf, sync::LazyLock};

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use tracing::{Level, info};

use crate::{config::CONFIG, container, record};

#[derive(Subcommand, Debug)]
pub enum Command {
    /// run a crabber container
    Run,
    /// list this running crabber containers
    Ps,
}

#[derive(Parser, Debug)]
#[command(version, about, long_about = None)]
pub struct Args {
    #[command(subcommand)]
    pub command: Command,

    /// if verbose output (additional logging) should be enabled
    #[arg(short, long)]
    pub verbose: bool,

    /// relative path to the configuration file
    #[arg(short, long, default_value = "crabber.toml")]
    pub filepath: String,

    /// Optional bind mounts in the format 'source:target[:ro|rw]'
    #[arg(short = 'm', long = "mount")]
    pub mounts: Vec<String>,

    pub config: PathBuf,
}

pub fn run() -> Result<()> {
    let args = Args::parse();
    let log_level = if args.verbose {
        Level::TRACE
    } else {
        Level::ERROR
    };
    tracing_subscriber::fmt().with_max_level(log_level).init();

    info!("done starting up program");
    println!("verbose? {}", args.verbose);

    match args.command {
        Command::Run => {
            LazyLock::force(&CONFIG);
            container::spawn().context("failed to spawn container")?;
            info!("exiting program");
            Ok(())
        }
        Command::Ps => record::list_running(),
    }
}
