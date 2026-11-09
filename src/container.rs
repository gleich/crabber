/*
Credit: Code adapted from https://github.com/CarloQuick/container-talk/tree/main
*/

use anyhow::{Context, Result};
use nix::{
    mount::{MsFlags, mount},
    sched::{CloneFlags, unshare},
    sys::wait::waitpid,
    unistd::{ForkResult, chroot, execvp, fork, getcwd, gethostname, getpid, getuid, sethostname},
};
use std::ffi::CString;
use std::path::PathBuf;

/// Wrapper struct for arguments to this module.
#[derive(Debug, Clone)]
pub struct ContainerConfig {
    rootfs: PathBuf,
    container_dir: PathBuf,
    hostname: String,
    command: String,
    args: Vec<String>,
}
impl ContainerConfig {
    /// Public `ContainerConfig` constructor.
    pub fn new<P1, P2>( rootfs: P1, container_dir: P2, hostname: String, command: String, args: Vec<String> ) -> Result<Self> 
    where
        P1: Into<PathBuf>,
        P2: Into<PathBuf>,
    {
        let rootfs = rootfs.into();
        let container_dir = container_dir.into();

        if !rootfs.exists() {
            anyhow::bail!("RootFS directory does not exist: {:?}", rootfs);
        }
        if !container_dir.exists() {
            std::fs::create_dir_all(&container_dir)
                .context("Failed to create container mount directory")?;
        }

        Ok(Self{rootfs, container_dir, hostname, command, args})
    }
}

/// The main entry point to request and spawn an isolated container.
/// Forks the container into a subprocess.
pub fn spawn_container(config: ContainerConfig) -> Result<()> {
    // User Namespace Initialization
    let uid_map = format!("0 {} 1\n", nix::unistd::getuid());
    let gid_map = format!("0 {} 1\n", nix::unistd::getgid());
    
    unshare(CloneFlags::CLONE_NEWUSER).context("Failed to unshare user namespace")?;
    write_proc_mappings(&uid_map, &gid_map).context("Failed to configure user/group mappings")?;

    // PID Namespace Initialization - next forked child will be PID 1
    unshare(CloneFlags::CLONE_NEWPID).context("Failed to unshare PID namespace")?;

    // Container Fork
    match unsafe { fork() } {
        Ok(ForkResult::Parent { child }) => {
            // The host program waits here until the container finishes executing
            waitpid(child, None).context("Failed while waiting for container process")?;
            Ok(())
        }
        Ok(ForkResult::Child) => {
            // Fork successful! Child is in an isolated container
            if let Err(e) = run_container(config) {
                eprintln!("[Container Error]: {:?}", e);
                std::process::exit(1);
            }
            // `execvp` replaces the image. If run_container returns Ok, something went wrong.
            unreachable!()
        }
        Err(err) => Err(err).context("Failed to fork container process"),
    }
}

/// Sets up remaining namespaces (UTS, Mount) and replaces the process image via execvp.
fn run_container(config: ContainerConfig) -> Result<()> {
    // === UTS NAMESPACE ===
    unshare(CloneFlags::CLONE_NEWUTS).context("Failed to isolate UTS namespace")?;
    sethostname(&config.hostname).context("Failed to set container hostname")?;

    // === MOUNT NAMESPACE ===
    unshare(CloneFlags::CLONE_NEWNS).context("Failed to isolate mount namespace")?;
    
    // mount rootfs where it was configured to go
    mount(
        Some(&config.rootfs),
        &config.container_dir,
        None::<&str>,
        MsFlags::MS_BIND,
        None::<&str>,
    )
    .context("Failed to mount rootfs")?;

    // Change the root directory of the process
    chroot(&config.container_dir).context("Failed to change the root dir")?;
    std::env::set_current_dir("/").context("Failed to set working directory to container root")?;

    // Execute whatever command was passed in
    let mut argv: Vec<CString> = Vec::new();
    argv.push(CString::new(config.command.clone())?);
    for arg in &config.args {
        argv.push(CString::new(arg.clone())?);
    }

    execvp(&argv[0], &argv).context("Failed to execute inside container")?;
    
    Ok(())
}

/// Helper function to write container UID/GID maps
fn write_proc_mappings(uid_map: &str, gid_map: &str) -> Result<()> {
    std::fs::write("/proc/self/uid_map", uid_map)?;
    std::fs::write("/proc/self/setgroups", "deny")?;
    std::fs::write("/proc/self/gid_map", gid_map)?;
    Ok(())
}

/// Prints useful debug info about the current process
pub fn print_debug_info(label: &str) -> Result<()> {
    println!(
        "[{}] UID: {}, Hostname: {:?}, PID: {}, CWD: {:?}",
        label,
        getuid(),
        gethostname()?.to_string_lossy(),
        getpid(),
        getcwd()?
    );
    Ok(())
}