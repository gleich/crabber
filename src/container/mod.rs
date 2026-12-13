/*
Credit: Code partly adapted from https://github.com/CarloQuick/container-talk/tree/main
*/
mod mounts;
use mounts::{MountSession, MountSpec};

use anyhow::{Context, Result};
use cgroups_rs::{
    CgroupPid,
    fs::{Cgroup, MaxValue, cgroup_builder::CgroupBuilder, hierarchies},
};
use nix::{
    sched::{CloneFlags, unshare},
    sys::wait::{WaitStatus, waitpid},
    unistd::{ForkResult, Pid, chroot, execvp, fork, getgid, getuid, sethostname},
};
use tracing::info;

use crate::{config::CONFIG, handshake, record};

/// the main entry point to spawn an isolated container.
/// forks the container into a subprocess.
pub fn spawn() -> Result<()> {
    let state_dir = record::prepare_directory()?;

    // user namespace initialization
    let uid = getuid();
    let gid = getgid();
    unshare(CloneFlags::CLONE_NEWUSER).context("failed to unshare user namespace")?;
    fs::write("/proc/self/uid_map", &format!("0 {} 1\n", uid))?; // uid 0 in container = user's uid on host
    fs::write("/proc/self/setgroups", "deny")?; // required before an unprivileged process can write gid_map
    fs::write("/proc/self/gid_map", &format!("0 {} 1\n", gid))?; // gid 0 in container = user's gid on host
    info!(
        "created user namespace mapping uid {} and gid {} to root",
        uid, gid
    );

    // pid namespace initialization - next forked child will be pid 1
    unshare(CloneFlags::CLONE_NEWPID).context("failed to unshare PID namespace")?;
    info!("created pid namespace");

    let (parent_handshake, mut child_handshake) =
        handshake::pair().context("failed to create startup handshake pipes")?;

    // container fork
    match unsafe { fork() } {
        Ok(ForkResult::Child) => {
            drop(parent_handshake);
            if child_handshake.wait_for_release().is_err() {
                std::process::exit(1);
            }

            // fork successful! child is in an isolated container
            if let Err(e) = run_container() {
                child_handshake.report_failure();
                eprintln!("[Container Error]: {:?}", e);
                std::process::exit(1);
            }
            // `execvp` replaces the image. if `run_container` returns `Ok`, something went wrong.
            unreachable!()
        }
        Ok(ForkResult::Parent { child }) => {
            drop(child_handshake);
            info!("forked container process with pid {}", child);

            let mut container = Container {
                pid: child,
                cgroup: None,
                record: None,
            };
            let started = container.start(parent_handshake, &state_dir);
            // even on startup or bookkeeping failure the parent must reap the child.
            let waited = container.wait();
            let cleaned = container.cleanup();
            started?;
            waited?;
            cleaned
        }
        Err(err) => Err(err).context("failed to fork container process"),
    }
}

/// the parent's handle on a forked container process and the resources tied to it.
struct Container {
    pid: Pid,
    cgroup: Option<Cgroup>,
    record: Option<PathBuf>,
}

impl Container {
    /// applies cgroup limits, releases the child, and registers it once its command has started.
    /// dropping the handshake on failure makes the child exit, so `wait` still returns.
    fn start(&mut self, handshake: handshake::Parent, state_dir: &Path) -> Result<()> {
        self.cgroup = setup_cgroup(self.pid)?;
        handshake.start_child()?;
        self.record = record::register(state_dir, self.pid)?;
        Ok(())
    }

    fn wait(&self) -> Result<()> {
        loop {
            match waitpid(self.pid, None) {
                Ok(done @ (WaitStatus::Exited(..) | WaitStatus::Signaled(..))) => {
                    info!("container process exited with {:?}", done);
                    return Ok(());
                }
                Ok(_) | Err(Errno::EINTR) => continue,
                Err(err) => {
                    return Err(err).context("failed while waiting for container process");
                }
            }
        }
    }

    fn cleanup(self) -> Result<()> {
        let unregistered = record::unregister(self.record);
        if let Some(cg) = self.cgroup {
            cg.delete().context("failed to delete container cgroup")?;
            info!("cleaned up cgroup for {}", CONFIG.name);
        }
        unregistered
    }
}

/// configures a cgroup with optional memory, cpu, and pid limits and attaches the child process.
/// returns `Ok(None)` if no resource limits were specified in `Config`.
fn setup_cgroup(child_pid: Pid) -> Result<Option<Cgroup>> {
    if CONFIG.memory_limit_mb.is_none()
        && CONFIG.cpu_limit_percent.is_none()
        && CONFIG.max_pids.is_none()
    {
        return Ok(None);
    }

    let hier = hierarchies::auto();
    let mut builder = CgroupBuilder::new(&CONFIG.name);

    if let Some(mem_mb) = CONFIG.memory_limit_mb {
        let bytes = (mem_mb * 1024 * 1024) as i64;
        builder = builder.memory().memory_hard_limit(bytes).done();
        info!("configured cgroup memory limit: {} MB", mem_mb);
    }

    if let Some(cpu_pct) = CONFIG.cpu_limit_percent {
        // 100,000 us (100ms) is the standard linux cfs period.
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
        .context("failed to build cgroup (ensure root privileges or a delegated cgroup slice)")?;

    cg.add_task(CgroupPid::from(child_pid.as_raw() as u64))
        .context("failed to assign container process to cgroup")?;

    Ok(Some(cg))
}

/// sets up remaining namespaces (uts, mount) and replaces the process image via `execvp`.
fn run_container() -> Result<()> {
    // === uts namespace ===
    unshare(CloneFlags::CLONE_NEWUTS).context("failed to isolate UTS namespace")?;
    sethostname(&CONFIG.name).context("failed to set container hostname")?;
    info!("created uts namespace with hostname {}", CONFIG.name);

    // === mount namespace ===
    unshare(CloneFlags::CLONE_NEWNS).context("failed to isolate mount namespace")?;
    info!("created mount namespace");

    let mut session = MountSession::new(&config.root_filesystem, &config.container_path)?;

    // Mount standard virtual filesystems (/proc, /tmp, /dev)
    session.apply_all(&MountSpec::standard_container_mounts())?;

    // Apply custom bind mounts from TOML or CLI (if any)
    for raw_spec in &config.mounts {
        let spec: MountSpec = raw_spec.parse()?;
        session.apply_one(&spec)?;
    }

    // Save mounts so they don't disappear when `session` is dropped
    session.commit();

    // change the root directory of the process
    chroot(rootfs).context("failed to change the root dir")?;
    std::env::set_current_dir("/").context("failed to set working directory to container root")?;
    info!("changed root to {}", rootfs.display());

    // execute whatever command was passed in
    let mut argv: Vec<CString> = Vec::new();
    argv.push(CString::new(CONFIG.command.clone())?);
    for arg in &CONFIG.args {
        argv.push(CString::new(arg.clone())?);
    }

    info!("executing {} with args {:?}", CONFIG.command, CONFIG.args);
    execvp(&argv[0], &argv).context("failed to execute inside container")?;
}
