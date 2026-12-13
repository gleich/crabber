use std::{
    fs,
    io::ErrorKind,
    path::{Component, Path, PathBuf},
    str::FromStr,
};

use anyhow::{Context, Result, bail, ensure};
use nix::mount::{MntFlags, MsFlags, mount, umount2};
use tracing::{info, warn};

/// Represents the different types of mounts a container needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MountKind {
    /// Virtual process filesystem (/proc)
    Proc,
    /// In-memory temporary filesystem (/tmp, /dev/shm)
    Tmpfs { size_mb: usize, mode: u16 },
    /// Host directory or file mapped into the container
    Bind { source: PathBuf, read_only: bool },
}

/// A single mount instruction relative to the container's rootfs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountSpec {
    pub target: PathBuf,
    pub kind: MountKind,
}

impl MountSpec {
    pub fn proc(target: impl Into<PathBuf>) -> Self {
        Self {
            target: target.into(),
            kind: MountKind::Proc,
        }
    }

    pub fn tmpfs(target: impl Into<PathBuf>, size_mb: usize, mode: u16) -> Self {
        Self {
            target: target.into(),
            kind: MountKind::Tmpfs { size_mb, mode },
        }
    }

    pub fn bind(source: impl Into<PathBuf>, target: impl Into<PathBuf>, read_only: bool) -> Self {
        Self {
            target: target.into(),
            kind: MountKind::Bind {
                source: source.into(),
                read_only,
            },
        }
    }

    /// Shortcut to return the default virtual filesystems most Linux containers expect.
    pub fn standard_container_mounts() -> Vec<Self> {
        let mut mounts = vec![Self::proc("/proc"), Self::tmpfs("/dev", 16, 0o755)];
        mounts.extend(
            [
                "/dev/null",
                "/dev/zero",
                "/dev/full",
                "/dev/random",
                "/dev/urandom",
            ]
            .into_iter()
            .map(|path| Self::bind(path, path, false)),
        );
        mounts
    }
}

/// Parses strings like "/host/dir:/container/dir" or "/host/dir:/container/dir:ro".
impl FromStr for MountSpec {
    type Err = anyhow::Error;

    fn from_str(spec: &str) -> Result<Self> {
        let parts: Vec<&str> = spec.split(':').collect();
        let (src, dst, mode) = match parts.as_slice() {
            [src, dst] => (*src, *dst, "rw"),
            [src, dst, mode] => (*src, *dst, *mode),
            _ => bail!("invalid bind mount '{spec}': expected 'source:target[:ro|rw]'"),
        };

        if src.is_empty() || dst.is_empty() {
            bail!("bind mount source and target cannot be empty in '{spec}'");
        }

        let read_only = match mode {
            "ro" => true,
            "rw" => false,
            other => bail!("invalid mount option '{other}': expected 'ro' or 'rw'"),
        };

        Ok(Self::bind(
            PathBuf::from(src),
            PathBuf::from(dst),
            read_only,
        ))
    }
}

/// Manages active mounts.
/// If an error occurs during setup, `Drop` unmounts everything in reverse order.
/// Call `commit()` once setup succeeds so the mounts stay alive for the container.
pub struct MountSession {
    rootfs: PathBuf,
    mounted_targets: Vec<PathBuf>,
    committed: bool,
}

impl MountSession {
    /// Isolates the current namespace and prepares the rootfs.
    pub fn new(rootfs: &Path) -> Result<Self> {
        let rootfs = rootfs
            .canonicalize()
            .context("locating mount root filesystem")?;

        // Prevent mount events inside this namespace from leaking to the host
        mount(
            None::<&str>,
            "/",
            None::<&str>,
            MsFlags::MS_REC | MsFlags::MS_PRIVATE,
            None::<&str>,
        )
        .context("failed to make mount namespace private")?;

        mount(
            Some(&rootfs),
            &rootfs,
            None::<&str>,
            MsFlags::MS_BIND | MsFlags::MS_REC,
            None::<&str>,
        )
        .with_context(|| format!("failed to bind mount rootfs {}", rootfs.display()))?;

        Ok(Self {
            mounted_targets: vec![rootfs.clone()],
            rootfs,
            committed: false,
        })
    }

    /// Applies a list of mount specs inside `self.rootfs` before `chroot`.
    pub fn apply_all(&mut self, specs: &[MountSpec]) -> Result<()> {
        for spec in specs {
            self.apply_one(spec)?;
        }
        Ok(())
    }

    /// Resolves paths safely, creates missing mount points, and performs the syscall.
    pub fn apply_one(&mut self, spec: &MountSpec) -> Result<()> {
        let host_target = self.resolve_in_rootfs(&spec.target)?;
        prepare_mount_target(&host_target, &spec.kind)?;

        match &spec.kind {
            MountKind::Proc => {
                mount(
                    Some("proc"),
                    &host_target,
                    Some("proc"),
                    MsFlags::MS_NOSUID | MsFlags::MS_NOEXEC | MsFlags::MS_NODEV,
                    None::<&str>,
                )
                .with_context(|| format!("failed to mount proc at {}", host_target.display()))?;
            }
            MountKind::Tmpfs { size_mb, mode } => {
                let data = format!("size={size_mb}m,mode={mode:o}");
                mount(
                    Some("tmpfs"),
                    &host_target,
                    Some("tmpfs"),
                    MsFlags::MS_NOSUID | MsFlags::MS_NODEV,
                    Some(data.as_str()),
                )
                .with_context(|| format!("failed to mount tmpfs at {}", host_target.display()))?;
            }
            MountKind::Bind { source, read_only } => {
                // Initial bind mount
                mount(
                    Some(source),
                    &host_target,
                    None::<&str>,
                    MsFlags::MS_BIND | MsFlags::MS_REC,
                    None::<&str>,
                )
                .with_context(|| {
                    format!(
                        "failed to bind mount {} -> {}",
                        source.display(),
                        host_target.display()
                    )
                })?;

                // Linux requires a separate remount call to enforce read-only on bind mounts
                if *read_only {
                    mount(
                        None::<&str>,
                        &host_target,
                        None::<&str>,
                        MsFlags::MS_BIND
                            | MsFlags::MS_REMOUNT
                            | MsFlags::MS_RDONLY
                            | MsFlags::MS_REC,
                        None::<&str>,
                    )
                    .with_context(|| {
                        format!("failed to remount {} as read-only", host_target.display())
                    })?;
                }
            }
        }

        info!("mounted {:?} at {}", spec.kind, spec.target.display());
        self.mounted_targets.push(host_target);
        Ok(())
    }

    /// Marks the session successful so `Drop` will not tear down the mounts.
    pub fn commit(mut self) {
        self.committed = true;
    }

    fn resolve_in_rootfs(&self, container_path: &Path) -> Result<PathBuf> {
        let stripped = container_path.strip_prefix("/").unwrap_or(container_path);
        let mut target = self.rootfs.clone();
        for part in stripped.components() {
            match part {
                Component::Normal(name) => target.push(name),
                Component::CurDir => continue,
                _ => bail!("invalid container mount path {}", container_path.display()),
            }
            match fs::symlink_metadata(&target) {
                Ok(metadata) => ensure!(
                    !metadata.file_type().is_symlink(),
                    "container mount target {} traverses a symbolic link",
                    container_path.display()
                ),
                Err(err) if err.kind() == ErrorKind::NotFound => (),
                Err(err) => {
                    return Err(err).with_context(|| format!("checking {}", target.display()));
                }
            }
        }
        Ok(target)
    }
}

impl Drop for MountSession {
    fn drop(&mut self) {
        if self.committed {
            return;
        }

        // Unmount in reverse order (LIFO) in case nested mounts were created
        for target in self.mounted_targets.iter().rev() {
            if let Err(err) = umount2(target, MntFlags::MNT_DETACH) {
                warn!("failed to rollback mount {}: {}", target.display(), err);
            }
        }
    }
}

/// Ensures the destination file or directory exists before calling `mount()`.
fn prepare_mount_target(host_target: &Path, kind: &MountKind) -> Result<()> {
    if let MountKind::Bind { source, .. } = kind {
        let metadata = source
            .metadata()
            .with_context(|| format!("reading bind mount source {}", source.display()))?;
        if !metadata.is_dir() {
            if let Some(parent) = host_target.parent() {
                fs::create_dir_all(parent)?;
            }
            if !host_target.exists() {
                fs::File::create(host_target)?;
            }
            return Ok(());
        }
    }
    fs::create_dir_all(host_target)
        .with_context(|| format!("failed to create mount directory {}", host_target.display()))
}
