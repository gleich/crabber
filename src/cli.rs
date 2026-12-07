use clap::{Parser, Subcommand};

#[derive(Subcommand, Debug)]
pub enum Command {
    /// List this user's running containers in the VM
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

    /// Path to the configuration file
    #[arg(short, long, default_value = "crabber.toml")]
    pub filepath: String,
}
