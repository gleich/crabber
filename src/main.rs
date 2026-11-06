use clap::Parser;
use tracing::{Level, info};

mod cli;
mod container;

fn main() {
    let args = cli::Args::parse();
    let log_level = if args.verbosity {
        Level::TRACE
    } else {
        Level::ERROR
    };
    tracing_subscriber::fmt().with_max_level(log_level).init();

    info!("done starting up program");
    println!("verbose? {}", args.verbosity);
    info!("exiting program");
}
