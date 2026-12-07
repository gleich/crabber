use anyhow::{Context, Result};
use clap::Parser;
use tracing::{Level, info};

mod cli;
mod config;
mod container;
#[cfg(target_os = "linux")]
mod state;

#[cfg(not(target_os = "linux"))]
mod state {
    pub fn list_running() -> anyhow::Result<()> {
        anyhow::bail!("containers can only be listed on Linux")
    }
}

fn main() -> Result<()> {
    let args = cli::Args::parse();
    let log_level = if args.verbosity {
        Level::TRACE
    } else {
        Level::ERROR
    };
    tracing_subscriber::fmt().with_max_level(log_level).init();

    if let Some(cli::Command::Ps) = args.command {
        return state::list_running();
    }

    info!("done starting up program");
    println!("verbose? {}", args.verbosity);
    let config = config::Config::new(&args).context("failed to read configuration file")?;
    container::Container { config: &config }
        .spawn()
        .context("failed to spawn container")?;
    info!("exiting program");
    Ok(())
}
