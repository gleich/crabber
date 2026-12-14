/*
Credit: Code partly adapted from https://github.com/CarloQuick/container-talk/tree/main
*/
mod exec;
mod mounts;

pub use self::exec::exec;

use std::{
    convert::Infallible,
    fs,
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result};
use cgroups_rs::{
    CgroupPid,
    fs::{Cgroup, MaxValue, cgroup_builder::CgroupBuilder, hierarchies},
};
use nix::{
    errno::Errno,
    sched::{CloneFlags, unshare},
    sys::wait::{WaitStatus, waitpid},
    unistd::{ForkResult, Pid, chroot, fork, getgid, getuid, sethostname},
};
use tracing::info;

use crate::{config::Config, handshake, record};

use self::mounts::{MountSession, MountSpec};

pub const DEFAULT_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

pub enum RunMode {
    Configured,
    Image,
}

/// the main entry point to spawn an isolated container.
/// forks the container into a subprocess.
pub fn spawn(config: &Config, mode: RunMode, mounts: &[String]) -> Result<u8> {
    let bind_mounts = config
        .mounts
        .iter()
        .chain(mounts)
        .map(|spec| spec.parse::<MountSpec>())
        .collect::<Result<Vec<_>>>()?;
    let state_dir = record::prepare_directory()?;

    // user namespace initialization
    let uid = getuid();
    let gid = getgid();
    unshare(CloneFlags::CLONE_NEWUSER).context("failed to unshare user namespace")?;
    fs::write("/proc/self/uid_map", format!("0 {} 1\n", uid))?; // uid 0 in container = user's uid on host
    fs::write("/proc/self/setgroups", "deny")?; // required before an unprivileged process can write gid_map
    fs::write("/proc/self/gid_map", format!("0 {} 1\n", gid))?; // gid 0 in container = user's gid on host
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
            let Err(error) = run_container(config, mode, &bind_mounts);
            child_handshake.report_failure();
            eprintln!("[Container Error]: {error:#}");
            std::process::exit(1);
        }
        Ok(ForkResult::Parent { child }) => {
            drop(child_handshake);
            info!("forked container process with pid {}", child);

            let mut container = Container {
                pid: child,
                cgroup: None,
                record: None,
            };
            let started = container.start(parent_handshake, &state_dir, config);
            // even on startup or bookkeeping failure the parent must reap the child.
            let waited = wait_for_child(child);
            let cleaned = container.cleanup();
            started?;
            let status = waited?;
            cleaned?;
            Ok(status)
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
    fn start(
        &mut self,
        handshake: handshake::Parent,
        state_dir: &Path,
        config: &Config,
    ) -> Result<()> {
        self.cgroup = setup_cgroup(self.pid, config)?;
        handshake.start_child()?;
        self.record = record::register(state_dir, self.pid, config)?;
        Ok(())
    }

    fn cleanup(self) -> Result<()> {
        let unregistered = record::unregister(self.record);
        if let Some(cg) = self.cgroup {
            cg.delete().context("failed to delete container cgroup")?;
            info!("cleaned up cgroup for PID {}", self.pid);
        }
        unregistered
    }
}

fn wait_for_child(pid: Pid) -> Result<u8> {
    loop {
        match waitpid(pid, None) {
            Ok(done @ WaitStatus::Exited(_, code)) => {
                info!("container process exited with {:?}", done);
                return Ok(code as u8);
            }
            Ok(done @ WaitStatus::Signaled(_, signal, _)) => {
                info!("container process exited with {:?}", done);
                return Ok(128 + signal as u8);
            }
            Ok(_) | Err(Errno::EINTR) => continue,
            Err(err) => return Err(err).context("failed while waiting for container process"),
        }
    }
}

pub(crate) fn cgroup_name(pid: Pid) -> String {
    format!("crabber-{pid}")
}

fn attach_to_cgroup(cgroup: &Cgroup, pid: Pid) -> Result<()> {
    cgroup
        .add_task_by_tgid(CgroupPid::from(pid.as_raw() as u64))
        .context("failed to assign process to container cgroup")
}

/// configures a cgroup with optional memory, cpu, and pid limits and attaches the child process.
/// returns `Ok(None)` if no resource limits were specified in `Config`.
fn setup_cgroup(child_pid: Pid, config: &Config) -> Result<Option<Cgroup>> {
    if config.memory_limit_mb.is_none()
        && config.cpu_limit_percent.is_none()
        && config.max_pids.is_none()
    {
        return Ok(None);
    }

    let hier = hierarchies::auto();
    let name = cgroup_name(child_pid);
    let mut builder = CgroupBuilder::new(&name);

    if let Some(mem_mb) = config.memory_limit_mb {
        let bytes = mem_mb
            .checked_mul(1024 * 1024)
            .and_then(|bytes| i64::try_from(bytes).ok())
            .context("memory limit is too large")?;
        builder = builder.memory().memory_hard_limit(bytes).done();
        info!("configured cgroup memory limit: {} MB", mem_mb);
    }

    if let Some(cpu_pct) = config.cpu_limit_percent {
        // 100,000 us (100ms) is the standard linux cfs period.
        // e.g., 50% -> 50,000 us quota per 100,000 us period; 200% -> 2 cores.
        let period: u64 = 100_000;
        let quota = cpu_pct
            .checked_mul(period)
            .and_then(|quota| i64::try_from(quota / 100).ok())
            .context("CPU limit is too large")?;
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

    if let Err(err) = attach_to_cgroup(&cg, child_pid) {
        if let Err(cleanup) = cg.delete() {
            tracing::warn!(%cleanup, "failed to delete unassigned container cgroup");
        }
        return Err(err);
    }

    Ok(Some(cg))
}

fn run_container(config: &Config, mode: RunMode, bind_mounts: &[MountSpec]) -> Result<Infallible> {
    // === uts namespace ===
    unshare(CloneFlags::CLONE_NEWUTS).context("failed to isolate UTS namespace")?;
    sethostname(&config.name).context("failed to set container hostname")?;
    info!("created uts namespace with hostname {}", config.name);

    // === mount namespace ===
    unshare(CloneFlags::CLONE_NEWNS).context("failed to isolate mount namespace")?;
    info!("created mount namespace");

    let rootfs = config.root_filesystem.as_path();
    let mut session = MountSession::new(rootfs)?;
    session.apply_all(&MountSpec::standard_container_mounts())?;
    // Image build steps share their rootfs, including files written under /tmp.
    if let RunMode::Configured = mode {
        session.apply_one(&MountSpec::tmpfs("/tmp", 64, 0o1777))?;
    }
    session.apply_all(bind_mounts)?;
    session.commit();

    // change the root directory of the process
    chroot(rootfs).context("failed to change the root dir")?;
    std::env::set_current_dir("/").context("failed to set working directory to container root")?;
    info!("changed root to {}", rootfs.display());

    // execute whatever command was passed in
    let invocation = &config.invocation;
    let mut command = Command::new(&invocation.program);
    if let RunMode::Image = mode {
        command.env_clear().env("PATH", DEFAULT_PATH);
    }
    command
        .args(&invocation.args)
        .envs(&config.environment_variables);

    info!(
        "executing {} with args {:?}",
        invocation.program, invocation.args
    );
    Err(command.exec()).context("failed to execute inside container")
}
