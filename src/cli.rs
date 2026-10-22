use clap::Parser;

#[derive(Parser, Debug)]
#[command(version, about, long_about = None)]
pub struct Args {
    /// If verbose output (additional logging) should be enabled
    #[arg(short, long)]
    pub verbosity: bool,
}
