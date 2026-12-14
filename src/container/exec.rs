use std::{
    convert::Infallible,
    ffi::OsStr,
    fs::File,
    io::Read,
    os::{
        fd::OwnedFd,
        unix::{ffi::OsStrExt, process::CommandExt},
    },
    path::Path,
    process::Command,
};

use anyhow::{Context, Result, ensure};
use cgroups_rs::fs::{Cgroup, hierarchies};
use nix::{
    fcntl::{OFlag, open, openat},
    sched::{CloneFlags, setns},
    sys::stat::Mode,
    unistd::{ForkResult, Pid, chdir, chroot, fchdir, fork},
};
use rustix::{
    event::{PollFd, PollFlags, poll},
    io::Errno,
    process::{Pid as ProcessId, PidfdFlags, Signal, pidfd_open, pidfd_send_signal},
};

use crate::{
    config::Invocation,
    handshake,
    record::{self, Record},
};

use super::{DEFAULT_PATH, attach_to_cgroup, cgroup_name, wait_for_child};

pub fn exec(record: &Record, invocation: &Invocation) -> Result<u8> {
    let record_path = record::path_for(record)?;
    let target = Target::open(record)?;
    for (name, flag, namespace) in &target.namespaces {
        setns(namespace, *flag).with_context(|| format!("joining container {name} namespace"))?;
    }

    let (parent, mut child) = handshake::pair().context("creating exec startup pipes")?;
    // setns selects the PID namespace for children, so fork before executing the command.
    match unsafe { fork() }.context("starting a process in the container PID namespace")? {
        ForkResult::Child => {
            drop(parent);
            if child.wait_for_release().is_err() {
                std::process::exit(1);
            }
            let Err(error) = target.run(invocation);
            child.report_failure();
            eprintln!("[Container Error]: {error:#}");
            std::process::exit(1);
        }
        ForkResult::Parent { child: pid } => {
            drop(child);
            let supervised = target.supervise(pid, parent);
            let exited = wait_for_child(pid);
            if supervised? {
                record::unregister(Some(record_path))?;
            }
            exited
        }
    }
}

fn release_in_cgroup(cgroup: Option<&Cgroup>, pid: Pid, parent: handshake::Parent) -> Result<()> {
    if let Some(cgroup) = cgroup {
        attach_to_cgroup(cgroup, pid)?;
    }
    parent.start_child()
}

struct Target {
    namespaces: Vec<(&'static str, CloneFlags, OwnedFd)>,
    init: OwnedFd,
    launcher: OwnedFd,
    root: OwnedFd,
    environment: Vec<u8>,
    cgroup: Option<Cgroup>,
}

impl Target {
    fn open(record: &Record) -> Result<Self> {
        let pid = Pid::from_raw(record.vm_pid);
        let directory_flags = OFlag::O_PATH | OFlag::O_DIRECTORY | OFlag::O_CLOEXEC;
        // Open everything relative to one proc directory so PID reuse can't retarget our lookups.
        let proc = open(
            format!("/proc/{pid}").as_str(),
            directory_flags,
            Mode::empty(),
        )
        .context("opening running container process")?;
        let stat = record::parse_stat(&read_proc_entry(&proc, "stat")?)?
            .context("container is no longer running")?;
        ensure!(
            stat.start_ticks == record.start_ticks,
            "container is no longer running"
        );
        ensure!(
            record
                .launcher_pid
                .map_or(stat.parent_pid > 1, |pid| pid == stat.parent_pid),
            "container launcher is no longer running"
        );
        let init = open_pidfd(record.vm_pid).context("watching the container process")?;
        let launcher = open_pidfd(stat.parent_pid).context("watching the container launcher")?;
        let namespaces = [
            ("user", CloneFlags::CLONE_NEWUSER),
            ("mnt", CloneFlags::CLONE_NEWNS),
            ("uts", CloneFlags::CLONE_NEWUTS),
            ("pid", CloneFlags::CLONE_NEWPID),
        ]
        .into_iter()
        .map(|(name, flag)| {
            Ok((
                name,
                flag,
                open_proc_entry(&proc, &format!("ns/{name}"), OFlag::O_RDONLY)?,
            ))
        })
        .collect::<Result<_>>()?;
        let root = open_proc_entry(&proc, "root", directory_flags)?;
        let environment = read_proc_entry(&proc, "environ")?;
        let cgroups = read_proc_entry(&proc, "cgroup")?;
        ensure!(
            record::parse_stat(&read_proc_entry(&proc, "stat")?)? == Some(stat),
            "container is no longer running"
        );

        let group = cgroup_name(pid);
        let cgroup = str::from_utf8(&cgroups)?
            .lines()
            .filter_map(|line| line.splitn(3, ':').nth(2))
            .any(|path| Path::new(path).file_name() == Some(OsStr::new(&group)))
            .then(|| Cgroup::load(hierarchies::auto(), group));
        Ok(Self {
            namespaces,
            init,
            launcher,
            root,
            environment,
            cgroup,
        })
    }

    fn supervise(&self, pid: Pid, parent: handshake::Parent) -> Result<bool> {
        let child = open_pidfd(pid.as_raw()).context("watching the exec process")?;
        let result = release_in_cgroup(self.cgroup.as_ref(), pid, parent)
            .and_then(|()| self.stop_on_launcher_exit(&child));
        if result.is_err() {
            let _ = pidfd_send_signal(&child, Signal::KILL);
        }
        result
    }

    fn stop_on_launcher_exit(&self, child: &OwnedFd) -> Result<bool> {
        let mut processes = [
            PollFd::new(child, PollFlags::IN),
            PollFd::new(&self.launcher, PollFlags::IN),
        ];
        loop {
            match poll(&mut processes, None) {
                Err(Errno::INTR) => continue,
                result => {
                    result.context("waiting for the exec process or container launcher")?;
                    break;
                }
            }
        }
        if !processes[0].revents().is_empty() {
            return Ok(false);
        }
        // Killing PID 1 from the host PID namespace stops the command and its descendants.
        match pidfd_send_signal(&self.init, Signal::KILL) {
            Ok(()) | Err(Errno::SRCH) => Ok(true),
            Err(err) => Err(err).context("stopping container after its launcher exited"),
        }
    }

    fn run(self, invocation: &Invocation) -> Result<Infallible> {
        fchdir(&self.root).context("entering the container root filesystem")?;
        chroot(".").context("setting the command's root directory")?;
        chdir("/").context("setting the command's working directory")?;

        let environment = self
            .environment
            .split(|&byte| byte == 0)
            .filter_map(|entry| {
                let equals = entry.iter().position(|&byte| byte == b'=')?;
                let (key, value) = entry.split_at(equals);
                Some((key, &value[1..]))
            })
            .filter(|(key, _)| !key.is_empty())
            .map(|(key, value)| (OsStr::from_bytes(key), OsStr::from_bytes(value)));
        let error = Command::new(&invocation.program)
            .args(&invocation.args)
            .env_clear()
            .env("PATH", DEFAULT_PATH)
            .envs(environment)
            .exec();
        Err(error).with_context(|| format!("executing {:?}", invocation.program))
    }
}

fn open_pidfd(pid: i32) -> Result<OwnedFd> {
    let pid = ProcessId::from_raw(pid).context("invalid process ID")?;
    Ok(pidfd_open(pid, PidfdFlags::empty())?)
}

fn open_proc_entry(proc: &OwnedFd, name: &str, flags: OFlag) -> Result<OwnedFd> {
    openat(proc, name, flags | OFlag::O_CLOEXEC, Mode::empty())
        .with_context(|| format!("opening container process entry {name}"))
}

fn read_proc_entry(proc: &OwnedFd, name: &str) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    File::from(open_proc_entry(proc, name, OFlag::O_RDONLY)?)
        .read_to_end(&mut data)
        .with_context(|| format!("reading container process entry {name}"))?;
    Ok(data)
}
