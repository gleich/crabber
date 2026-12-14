use std::{
    env, fmt,
    fs::{self, File},
    io::{self, IsTerminal, Read},
    path::{Component, Path},
    process::Command,
    time::Instant,
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use tar::Archive;
use tempfile::{NamedTempFile, tempdir};

use crate::{
    config::{Config, Invocation},
    container::{self, RunMode},
    recipe::{Recipe, Step},
};

const IMAGE_VERSION: u32 = 1;
const MANIFEST: &str = "image.toml";
const ROOTFS: &str = "rootfs";

#[derive(Serialize, Deserialize)]
struct Manifest {
    version: u32,
    #[serde(flatten)]
    config: Config,
}

pub enum BuildSource<'a> {
    Config(&'a Config),
    Recipe(&'a Path),
}

struct BuildProgress {
    step: usize,
    total: usize,
    started: Instant,
    color: bool,
}

impl BuildProgress {
    fn new(total: usize) -> Self {
        Self {
            step: 0,
            total,
            started: Instant::now(),
            color: io::stderr().is_terminal()
                && env::var_os("NO_COLOR").is_none()
                && env::var("TERM").as_deref() != Ok("dumb"),
        }
    }

    fn advance(&mut self, message: impl fmt::Display) {
        self.step += 1;
        let (accent, reset) = if self.color {
            ("\x1b[1;36m", "\x1b[0m")
        } else {
            ("", "")
        };
        eprintln!("{accent}[{}/{}]{reset} {message}", self.step, self.total);
    }

    fn finished(&self, output: &Path) {
        eprintln!(
            "Built {} in {:.2?}",
            output.display(),
            self.started.elapsed()
        );
    }
}

pub fn build(source: BuildSource<'_>, output: &Path) -> Result<()> {
    let (mut config, recipe) = match source {
        BuildSource::Config(config) => (config.clone(), None),
        BuildSource::Recipe(path) => {
            let Recipe { base, steps } = Recipe::read(path)?;
            let name = output
                .file_stem()
                .and_then(|name| name.to_str())
                .context("image output must have a UTF-8 file name")?;
            let config = Config {
                name: name.to_owned(),
                root_filesystem: base,
                invocation: Invocation::shell(Vec::new()),
                environment_variables: Default::default(),
                mounts: Vec::new(),
                memory_limit_mb: None,
                cpu_limit_percent: None,
                max_pids: None,
            };
            (config, Some((path, steps)))
        }
    };

    let mut progress = BuildProgress::new(recipe.as_ref().map_or(2, |(_, steps)| steps.len() + 2));
    let staging = tempdir().context("creating image build directory")?;
    let stage = staging.path().canonicalize()?;
    let source = config.root_filesystem.canonicalize().with_context(|| {
        format!(
            "locating base root filesystem {}",
            config.root_filesystem.display()
        )
    })?;
    ensure!(source.is_dir(), "{} must be a directory", source.display());
    ensure!(
        !stage.starts_with(&source),
        "image build directory is inside the base root filesystem"
    );
    let rootfs = stage.join(ROOTFS);
    progress.advance(format_args!("FROM {}", source.display()));
    let copied = Command::new("cp")
        .args(["-a", "--no-preserve=ownership", "--"])
        .arg(&source)
        .arg(&rootfs)
        .status()
        .context("copying base root filesystem")?;
    ensure!(
        copied.success(),
        "copying base root filesystem failed with {copied}"
    );
    config.root_filesystem = rootfs;

    if let Some((path, steps)) = recipe {
        for (line, step) in steps {
            match step {
                Step::Env(key, value) => {
                    progress.advance(format_args!("ENV {key}"));
                    config.environment_variables.insert(key, value);
                }
                Step::Cmd(invocation) => {
                    progress.advance(format_args!("CMD {invocation}"));
                    config.invocation = invocation;
                }
                Step::Run(invocation) => {
                    progress.advance(format_args!("RUN {invocation}"));
                    let step_config = Config {
                        invocation,
                        ..config.clone()
                    };
                    run_step(&stage, &step_config)
                        .with_context(|| format!("{}:{line}: RUN failed", path.display()))?;
                }
            }
        }
    }

    config.root_filesystem = ROOTFS.into();
    config.mounts.clear();
    progress.advance(format_args!("Exporting {}", output.display()));
    save(
        &stage,
        output,
        &Manifest {
            version: IMAGE_VERSION,
            config,
        },
    )?;
    progress.finished(output);
    Ok(())
}

fn run_step(stage: &Path, config: &Config) -> Result<()> {
    let config_file = stage.join("step.toml");
    fs::write(&config_file, toml::to_string(config)?)?;
    let status = Command::new(env::current_exe()?)
        .env_clear()
        .env("PATH", container::DEFAULT_PATH)
        .arg("run-build-step")
        .arg(config_file)
        .stdout(io::stderr())
        .status()
        .context("starting build container")?;
    ensure!(status.success(), "build container exited with {status}");
    Ok(())
}

fn save(stage: &Path, output: &Path, manifest: &Manifest) -> Result<()> {
    fs::write(stage.join(MANIFEST), toml::to_string(manifest)?)?;
    let parent = output
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let archive = NamedTempFile::new_in(parent)
        .with_context(|| format!("creating temporary archive in {}", parent.display()))?;
    let status = Command::new("tar")
        .env_remove("TAR_OPTIONS")
        .args(["--create", "--file"])
        .arg(archive.path())
        .arg("--directory")
        .arg(stage)
        .args([MANIFEST, ROOTFS])
        .status()
        .context("creating image tar archive")?;
    ensure!(
        status.success(),
        "creating image archive failed with {status}"
    );
    archive
        .persist(output)
        .with_context(|| format!("saving {}", output.display()))?;
    Ok(())
}

pub fn run(path: &Path, invocation: Option<Invocation>, mounts: &[String]) -> Result<u8> {
    let staging = tempdir().context("creating image run directory")?;
    let mut config = unpack(path, staging.path())
        .with_context(|| format!("unpacking image {}", path.display()))?;
    if let Some(invocation) = invocation {
        config.invocation = invocation;
    }
    config.mounts.clear();
    container::spawn(&config, RunMode::Image, mounts).context("failed to run image")
}

fn unpack(path: &Path, destination: &Path) -> Result<Config> {
    let mut archive = Archive::new(File::open(path)?);
    archive.set_mask(0o6000);
    archive.set_overwrite(false);
    let mut manifest = None;
    let mut directories = Vec::new();
    for entry in archive.entries()? {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        let kind = entry.header().entry_type();
        if path == Path::new(MANIFEST) {
            ensure!(
                kind.is_file() && manifest.is_none(),
                "invalid or duplicate {MANIFEST}"
            );
            let mut text = String::new();
            entry.read_to_string(&mut text)?;
            manifest = Some(toml::from_str::<Manifest>(&text).context("parsing image metadata")?);
            continue;
        }
        ensure!(in_rootfs(&path), "invalid image entry {}", path.display());
        ensure!(
            path != Path::new(ROOTFS) || kind.is_dir(),
            "{ROOTFS} must be a directory"
        );
        if kind.is_hard_link() {
            let target = entry.link_name()?.context("missing hard link target")?;
            ensure!(
                in_rootfs(&target),
                "invalid hard link target {}",
                target.display()
            );
        }
        if kind.is_dir() {
            directories.push((path.components().count(), entry));
            continue;
        }
        ensure!(
            kind.is_file() || kind.is_symlink() || kind.is_hard_link() || kind.is_gnu_sparse(),
            "unsupported image entry type for {}",
            path.display()
        );
        ensure!(
            entry.unpack_in(destination)?,
            "could not unpack {}",
            path.display()
        );
    }

    // Apply directory permissions after extracting their contents.
    directories.sort_by_key(|(depth, _)| std::cmp::Reverse(*depth));
    for (_, mut entry) in directories {
        ensure!(
            entry.unpack_in(destination)?,
            "could not unpack image directory"
        );
    }

    let Manifest {
        version,
        mut config,
    } = manifest.context("image is missing image.toml")?;
    ensure!(
        version == IMAGE_VERSION,
        "unsupported image format version {version}"
    );
    let rootfs = destination.join(ROOTFS);
    ensure!(
        config.root_filesystem == Path::new(ROOTFS) && rootfs.symlink_metadata()?.is_dir(),
        "invalid image root filesystem"
    );
    config.root_filesystem = rootfs;
    Ok(config)
}

fn in_rootfs(path: &Path) -> bool {
    path.starts_with(ROOTFS)
        && path
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
}
