/*
Credit: Code partly adapted from https://github.com/CarloQuick/container-talk/tree/main
*/

use anyhow::Result;
#[cfg(target_os = "linux")]
use {
    anyhow::Context,
    cgroups_rs::{
        CgroupPid,
        fs::{Cgroup, MaxValue, cgroup_builder::CgroupBuilder, hierarchies},
    },
    nix::{
        mount::{MsFlags, mount},
        sched::{CloneFlags, unshare},
        sys::wait::waitpid,
        unistd::{
            ForkResult, Pid, chroot, execvp, fork, getcwd, getgid, gethostname, getpid, getuid,
            pipe, read, sethostname, write,
        },
    },
    std::{ffi::CString, path::Path},
    tracing::info,
};

use crate::config::Config;

pub struct Container<'a> {
    pub config: &'a Config,
}

impl Container<'_> {
    #[cfg(not(target_os = "linux"))]
    pub fn spawn(&self) -> Result<()> {
        anyhow::bail!(
            "cannot spawn {}: containers can only be spawned on Linux",
            self.config.hostname
        )
    }

    /// The main entry point to request and spawn an isolated container.
    /// Forks the container into a subprocess.
    #[cfg(target_os = "linux")]
    pub fn spawn(&self) -> Result<()> {
        prepare_directories(self.config)?;

        // User Namespace Initialization
        let uid = getuid();
        let gid = getgid();
        let uid_map = format!("0 {} 1\n", uid);
        let gid_map = format!("0 {} 1\n", gid);

        unshare(CloneFlags::CLONE_NEWUSER).context("Failed to unshare user namespace")?;
        write_proc_mappings(&uid_map, &gid_map)
            .context("Failed to configure user/group mappings")?;
        info!(
            "created user namespace mapping uid {} and gid {} to root",
            uid, gid
        );

        // PID Namespace Initialization - next forked child will be PID 1
        unshare(CloneFlags::CLONE_NEWPID).context("Failed to unshare PID namespace")?;
        info!("created pid namespace");

        // Synchronization pipe so the parent applies cgroup limits before the child calls execvp
        let (read_fd, write_fd) = pipe().context("Failed to create sync pipe")?;

        // Container Fork
        match unsafe { fork() } {
            Ok(ForkResult::Parent { child }) => {
                drop(read_fd);
                info!("forked container process with pid {}", child);

                // Configure cgroups and assign the child PID before unblocking the child
                let cgroup = setup_cgroup(self.config, child)?;

                // Child can continue now, sync pipe did its job
                let _ = write(&write_fd, &[1u8]);
                drop(write_fd);

                // The host program waits here until the container finishes executing
                let status =
                    waitpid(child, None).context("Failed while waiting for container process")?;
                info!("container process exited with {:?}", status);

                // Clean up cgroup resources now that the container has exited
                if let Some(cg) = cgroup {
                    cg.delete().context("Failed to delete container cgroup")?;
                    info!("cleaned up cgroup for {}", self.config.hostname);
                }

                Ok(())
            }
            Ok(ForkResult::Child) => {
                drop(write_fd);

                // Wait for parent to finish setting up cgroup limits
                let mut buf = [0u8; 1];
                let _ = read(&read_fd, &mut buf);
                drop(read_fd);

                // Fork successful! Child is in an isolated container
                if let Err(e) = run_container(self.config) {
                    eprintln!("[Container Error]: {:?}", e);
                    std::process::exit(1);
                }
                // `execvp` replaces the image. If run_container returns Ok, something went wrong.
                unreachable!()
            }
            Err(err) => Err(err).context("Failed to fork container process"),
        }
    }
}

/// Configures a cgroup with optional memory, CPU, and PID limits and attaches the child process.
/// Returns `Ok(None)` if no resource limits were specified in `Config`.
#[cfg(target_os = "linux")]
fn setup_cgroup(config: &Config, child_pid: Pid) -> Result<Option<Cgroup>> {
    if config.memory_limit_mb.is_none()
        && config.cpu_limit_percent.is_none()
        && config.max_pids.is_none()
    {
        return Ok(None);
    }

    let hier = hierarchies::auto();
    let mut builder = CgroupBuilder::new(&config.hostname);

    if let Some(mem_mb) = config.memory_limit_mb {
        let bytes = (mem_mb * 1024 * 1024) as i64;
        builder = builder.memory().memory_hard_limit(bytes).done();
        info!("configured cgroup memory limit: {} MB", mem_mb);
    }

    if let Some(cpu_pct) = config.cpu_limit_percent {
        // 100,000 us (100ms) is the standard Linux CFS period.
        // e.g., 50% -> 50,000 us quota per 100,000 us period; 200% -> 2 cores.
        let period: u64 = 100_000;
        let quota: i64 = ((cpu_pct * period) / 100) as i64;
        builder = builder.cpu().quota(quota).period(period).done();
        info!("configured cgroup CPU limit: {}%", cpu_pct);
    }

    if let Some(pids) = config.max_pids {
        builder = builder
            .pid()
            .maximum_number_of_processes(MaxValue::Value(pids))
            .done();
        info!("configured cgroup max PIDs: {}", pids);
    }

    let cg = builder
        .build(hier)
        .context("Failed to build cgroup (ensure root privileges or a delegated cgroup slice)")?;

    cg.add_task(CgroupPid::from(child_pid.as_raw() as u64))
        .context("Failed to assign container process to cgroup")?;

    Ok(Some(cg))
}

/// Ensures the rootfs exists and creates the container mount directory if needed.
#[cfg(target_os = "linux")]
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
#[cfg(target_os = "linux")]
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
#[cfg(target_os = "linux")]
fn write_proc_mappings(uid_map: &str, gid_map: &str) -> Result<()> {
    std::fs::write("/proc/self/uid_map", uid_map)?;
    std::fs::write("/proc/self/setgroups", "deny")?;
    std::fs::write("/proc/self/gid_map", gid_map)?;
    Ok(())
}

/// Prints useful debug info about the current process
#[cfg(target_os = "linux")]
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
