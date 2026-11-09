/*
Credit: Code adapted from https://github.com/CarloQuick/container-talk/tree/main
*/

use anyhow::{Context, Result};
use nix::{
    mount::{MsFlags, mount},
    sched::{CloneFlags, unshare},
    sys::wait::waitpid,
    unistd::{
        ForkResult, chroot, execvp, fork, getcwd, getgid, gethostname, getpid, getuid, sethostname,
    },
};
use std::ffi::CString;
use std::path::Path;
use tracing::info;

use crate::config::Config;

/// The main entry point to request and spawn an isolated container.
/// Forks the container into a subprocess.
pub fn spawn_container(config: &Config) -> Result<()> {
    prepare_directories(config)?;

    // User Namespace Initialization
    let uid = getuid();
    let gid = getgid();
    let uid_map = format!("0 {} 1\n", uid);
    let gid_map = format!("0 {} 1\n", gid);

    unshare(CloneFlags::CLONE_NEWUSER).context("Failed to unshare user namespace")?;
    write_proc_mappings(&uid_map, &gid_map).context("Failed to configure user/group mappings")?;
    info!(
        "created user namespace mapping uid {} and gid {} to root",
        uid, gid
    );

    // PID Namespace Initialization - next forked child will be PID 1
    unshare(CloneFlags::CLONE_NEWPID).context("Failed to unshare PID namespace")?;
    info!("created pid namespace");

    // Container Fork
    match unsafe { fork() } {
        Ok(ForkResult::Parent { child }) => {
            info!("forked container process with pid {}", child);
            // The host program waits here until the container finishes executing
            let status =
                waitpid(child, None).context("Failed while waiting for container process")?;
            info!("container process exited with {:?}", status);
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

/// Ensures the rootfs exists and creates the container mount directory if needed.
fn prepare_directories(config: &Config) -> Result<()> {
    if !Path::new(&config.root_filesystem).exists() {
        anyhow::bail!(
            "RootFS directory does not exist: {:?}",
            config.root_filesystem
        );
    }
    std::fs::create_dir_all(&config.container_path)
        .context("Failed to create container mount directory")?;
    info!("prepared container directory at {}", config.container_path);
    Ok(())
}

/// Sets up remaining namespaces (UTS, Mount) and replaces the process image via execvp.
fn run_container(config: &Config) -> Result<()> {
    // === UTS NAMESPACE ===
    unshare(CloneFlags::CLONE_NEWUTS).context("Failed to isolate UTS namespace")?;
    sethostname(&config.hostname).context("Failed to set container hostname")?;
    info!("created uts namespace with hostname {}", config.hostname);

    // === MOUNT NAMESPACE ===
    unshare(CloneFlags::CLONE_NEWNS).context("Failed to isolate mount namespace")?;
    info!("created mount namespace");

    // mount rootfs where it was configured to go
    mount(
        Some(config.root_filesystem.as_str()),
        config.container_path.as_str(),
        None::<&str>,
        MsFlags::MS_BIND,
        None::<&str>,
    )
    .context("Failed to mount rootfs")?;
    info!(
        "mounted {} at {}",
        config.root_filesystem, config.container_path
    );

    // Change the root directory of the process
    chroot(config.container_path.as_str()).context("Failed to change the root dir")?;
    std::env::set_current_dir("/").context("Failed to set working directory to container root")?;
    info!("changed root to {}", config.container_path);

    // Execute whatever command was passed in
    let mut argv: Vec<CString> = Vec::new();
    argv.push(CString::new(config.command.clone())?);
    for arg in &config.args {
        argv.push(CString::new(arg.clone())?);
    }

    info!("executing {} with args {:?}", config.command, config.args);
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
