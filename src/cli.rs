use std::{
    path::{Path, PathBuf},
    process::ExitCode,
};

use anyhow::{Context, Result, bail, ensure};
use clap::{Parser, Subcommand};
use tracing::{Level, info};

use crate::{
    config::{Config, Invocation},
    container::{self, RunMode},
    image::{self, BuildSource},
    record, stats,
};

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Build an image from a Dockerfile or from --config
    Build {
        /// Build recipe (defaults to Dockerfile)
        recipe: Option<PathBuf>,
        /// Destination tar archive
        #[arg(short, long)]
        output: PathBuf,
    },
    /// Run an image, or start a container from --config when no image is supplied
    Run {
        /// Image tar archive
        image: Option<PathBuf>,
        /// Override the image's default command and arguments
        #[arg(value_name = "COMMAND", trailing_var_arg = true)]
        command: Vec<String>,
    },
    /// List running crabber containers
    Ps,
    /// Monitor CPU, memory, tasks and uptime of running containers
    Stats {
        /// Container ID or unique name from crabber ps (defaults to all)
        container: Option<String>,
        /// Print a single snapshot and exit
        #[arg(long)]
        no_stream: bool,
        /// Seconds between live updates (at least 1)
        #[arg(
            long,
            default_value_t = 1,
            value_parser = clap::value_parser!(u64).range(1..),
            conflicts_with = "no_stream"
        )]
        interval: u64,
    },
    /// Run a command in a running container
    Exec {
        /// Container ID or name from crabber ps
        container: String,
        /// Command and arguments to run inside the container
        #[arg(required = true, value_name = "COMMAND", trailing_var_arg = true)]
        command: Vec<String>,
    },
    #[command(hide = true)]
    RunBuildStep { step_config: PathBuf },
}

#[derive(Parser, Debug)]
#[command(version, about, long_about = None)]
pub struct Args {
    #[command(subcommand)]
    pub command: Command,

    /// if verbose output (additional logging) should be enabled
    #[arg(short, long)]
    pub verbose: bool,

    /// Container configuration file (defaults to crabber.toml for run without an image)
    #[arg(
        short,
        long,
        visible_short_alias = 'f',
        visible_alias = "filepath",
        global = true
    )]
    pub config: Option<PathBuf>,

    /// Optional bind mounts in the format 'source:target[:ro|rw]'
    #[arg(short = 'm', long = "mount", global = true)]
    pub mounts: Vec<String>,
}

pub fn run() -> Result<ExitCode> {
    let args = Args::parse();
    let log_level = if args.verbose {
        Level::TRACE
    } else {
        Level::ERROR
    };
    tracing_subscriber::fmt().with_max_level(log_level).init();

    info!("done starting up program");

    match args.command {
        Command::Build { recipe, output } => {
            ensure!(
                args.mounts.is_empty(),
                "--mount is only supported when running a container"
            );
            let source = match (recipe.as_deref(), args.config.as_deref()) {
                (Some(_), Some(_)) => bail!("specify either a build recipe or --config"),
                (None, Some(path)) => BuildSource::Config(Config::global(Some(path))?),
                (recipe, None) => BuildSource::Recipe(recipe.unwrap_or(Path::new("Dockerfile"))),
            };
            image::build(source, &output)?;
            println!("{}", output.display());
            Ok(ExitCode::SUCCESS)
        }
        Command::Run { image, command } => {
            let status = match (image.as_deref(), args.config.as_deref()) {
                (Some(_), Some(_)) => bail!("an image supplies its own configuration"),
                (Some(path), None) => {
                    image::run(path, Invocation::from_argv(command), &args.mounts)?
                }
                (None, path) => {
                    let config = Config::global(path)?;
                    container::spawn(config, RunMode::Configured, &args.mounts)
                        .context("failed to spawn container")?
                }
            };
            Ok(ExitCode::from(status))
        }
        Command::Ps => {
            record::list_running()?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Stats {
            container,
            no_stream,
            interval,
        } => {
            ensure!(
                args.config.is_none() && args.mounts.is_empty(),
                "stats reads running containers and does not accept --config or --mount"
            );
            stats::run(
                container.as_deref(),
                no_stream,
                std::time::Duration::from_secs(interval),
            )?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Exec {
            container: id,
            command,
        } => {
            ensure!(
                args.config.is_none() && args.mounts.is_empty(),
                "exec uses the running container's configuration and mounts"
            );
            let invocation = Invocation::from_argv(command).context("specify a command to run")?;
            let record = record::find_running(&id)?;
            let status = container::exec(&record, &invocation)
                .with_context(|| format!("running command in container {}", record.id()))?;
            Ok(ExitCode::from(status))
        }
        Command::RunBuildStep { step_config } => {
            let config = Config::global(Some(&step_config))?;
            let status = container::spawn(config, RunMode::Image, &[])?;
            Ok(ExitCode::from(status))
        }
    }
}
