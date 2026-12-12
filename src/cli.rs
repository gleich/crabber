use clap::Parser;

#[derive(Parser, Debug)]
#[command(version, about, long_about = None)]
pub struct Args {
    /// If verbose output (additional logging) should be enabled
    #[arg(short, long)]
    pub verbosity: bool,

    /// Path to the configuration file
    #[arg(short, long, default_value = "crabber.toml")]
    pub filepath: String,

    /// Optional bind mounts in the format 'source:target[:ro|rw]'
    #[arg(short = 'm', long = "mount")]
    pub mounts: Vec<String>,
}
