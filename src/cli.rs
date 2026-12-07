use std::path::PathBuf;

use clap::{Parser, Subcommand};

#[derive(Subcommand, Debug)]
pub enum Command {
    /// List this running crabber containers
    Ps,
}

#[derive(Parser, Debug)]
#[command(version, about, long_about = None)]
pub struct Args {
    #[command(subcommand)]
    pub command: Option<Command>,

    /// If verbose output (additional logging) should be enabled
    #[arg(short, long)]
    pub verbosity: bool,

    /// Relative path to the configuration file
    #[arg(short, long, default_value = "crabber.toml")]
    pub config: PathBuf,
}
