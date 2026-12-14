//! Linux provides two ways to measure a container. A dedicated cgroup already
//! totals the work of its tasks. For containers without one, we find the processes
//! in the same PID namespace and add up their individual /proc readings.

use std::{collections::HashMap, fs, io, os::unix::fs::MetadataExt, path::Path, time::Duration};

use anyhow::{Context, Result};
use nix::unistd::Pid;
use rustix::param::{clock_ticks_per_second, page_size};

use super::{MetricsProvider, Source, Usage};
use crate::{container::cgroup_name, record};

struct CgroupV2;

pub fn sample(pid: i32, procfs: &impl MetricsProvider, quiet: bool) -> Result<Usage> {
    // Missing limits are normal. If a counter fails to read, still try /proc
    // and warn on the displayed reading so --no-stream doesn't warn twice.
    match cgroup_usage(pid) {
        Ok(Some(usage)) => return Ok(usage),
        Ok(None) => (), // Containers without limits don't get their own cgroup.
        Err(err) => {
            if !quiet {
                eprintln!("Could not read cgroup for PID {pid}: {err:#}. Using /proc instead.");
            }
        }
    }
    procfs.sample(pid)
}

fn cgroup_usage(pid: i32) -> Result<Option<Usage>> {
    // A v2 membership line looks like "0::/crabber-1234". Check the exact path
    // that setup_cgroup creates before trusting any group totals. Otherwise we
    // might count a shared login session or the entire VM as one container.
    let expected = format!("0::/{}", cgroup_name(Pid::from_raw(pid)));
    let membership = match fs::read_to_string(format!("/proc/{pid}/cgroup")) {
        Ok(text) => text,
        // A short-lived process can exit between the registry lookup and this read.
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err.into()),
    };
    if !membership.lines().any(|line| line == expected) {
        return Ok(None);
    }
    Ok(Some(CgroupV2.sample(pid)?))
}

impl MetricsProvider for CgroupV2 {
    fn sample(&self, pid: i32) -> Result<Usage> {
        let name = cgroup_name(Pid::from_raw(pid));
        read_cgroup(&Path::new("/sys/fs/cgroup").join(name))
    }
}

fn read_cgroup(dir: &Path) -> Result<Usage> {
    let cpu = fs::read_to_string(dir.join("cpu.stat"))?;
    // Find the total by name. Adding user_usec and system_usec to usage_usec
    // would count the same CPU time twice.
    let mut micros = None;
    for line in cpu.lines() {
        let mut fields = line.split_whitespace();
        if fields.next() == Some("usage_usec") {
            micros = fields.next();
            break;
        }
    }
    let micros = micros.context("missing usage_usec")?.parse()?;
    // memory.current is the group's current usage, including charges such as
    // file cache. memory.max holds a byte count or the literal word "max".
    let limit = fs::read_to_string(dir.join("memory.max"))?;
    Ok(Usage {
        source: Source::Cgroup,
        cpu: Duration::from_micros(micros),
        memory: fs::read_to_string(dir.join("memory.current"))?
            .trim()
            .parse()?,
        limit: match limit.trim() {
            "max" => None,
            bytes => Some(bytes.parse()?),
        },
        tasks: fs::read_to_string(dir.join("pids.current"))?
            .trim()
            .parse()?,
    })
}

/// Map each PID namespace to the VM PIDs we could see during this scan.
/// Walking only the shell's children would miss commands started by `crabber exec`,
/// since those commands join the namespace from a different parent in the VM.
pub struct Procfs {
    namespaces: HashMap<u64, Vec<i32>>,
    host_namespace: u64,
}

fn namespace(pid: i32) -> io::Result<u64> {
    // metadata follows the ns/pid link. Processes in the same PID namespace
    // see the same namespace inode number, so it works as a key for this scan.
    Ok(fs::metadata(format!("/proc/{pid}/ns/pid"))?.ino())
}

impl Procfs {
    pub fn new() -> Result<Self> {
        let mut namespaces: HashMap<u64, Vec<i32>> = HashMap::new();
        let host_namespace = fs::metadata("/proc/self/ns/pid")?.ino();
        for entry in fs::read_dir("/proc")? {
            // Only numeric entries represent process IDs. Skip files such as
            // meminfo and aliases such as self that could count a process twice.
            let name = entry?.file_name();
            let Ok(pid) = name.to_string_lossy().parse::<i32>() else {
                continue;
            };
            // Some processes belong to other users or exit while we scan.
            // An unreadable namespace shouldn't prevent us from listing the rest.
            if let Ok(ns) = namespace(pid) {
                namespaces.entry(ns).or_default().push(pid);
            }
        }
        Ok(Self {
            namespaces,
            host_namespace,
        })
    }
}

impl MetricsProvider for Procfs {
    fn sample(&self, pid: i32) -> Result<Usage> {
        // Count the container's first process once, even if the earlier scan
        // missed it. Its PID is the one supplied by the registry.
        let mut total = process_usage(&fs::read(format!("/proc/{pid}/stat"))?)?;
        let ns = namespace(pid)?;
        // A record outside a private namespace must never report the entire host.
        if ns == self.host_namespace {
            return Ok(total);
        }
        let Some(pids) = self.namespaces.get(&ns) else {
            return Ok(total);
        };

        for &other in pids {
            if other == pid {
                continue;
            }
            // Check the namespace again after reading stat. If another container
            // has reused this PID since we built the map, discard the reading.
            let Ok(stat) = fs::read(format!("/proc/{other}/stat")) else {
                continue;
            };
            if namespace(other).ok() != Some(ns) {
                continue;
            }
            if let Ok(usage) = process_usage(&stat) {
                total.cpu += usage.cpu;
                // Resident memory (RSS) is an estimate here. A page shared by two
                // processes can appear in both totals.
                total.memory += usage.memory;
                total.tasks += usage.tasks;
            }
        }
        Ok(total)
    }
}

// /proc/<pid>/stat counts CPU in clock ticks and resident memory in pages.
fn process_usage(stat: &[u8]) -> Result<Usage> {
    // Linux numbers the fields starting at 1. record::stat_fields handles the
    // process name and state, leaving us at field 4. Skip fields 4 through 13.
    let mut fields = record::stat_fields(stat)?
        .context("process exited")?
        .skip(10);
    // Fields 14 and 15 are user and kernel CPU time. Fields 16 and 17 contain
    // the same counters for children this process has waited for. That way a
    // short command can finish between samples and still count toward its shell.
    let mut ticks = 0_u64;
    for _ in 14..=17 {
        ticks += fields.next().context("missing CPU time")?.parse::<u64>()?;
    }
    // nth(n) skips n fields and consumes the next one. We're at 18, so nth(2)
    // reads the thread count at 20. From 21, nth(3) reads resident pages at 24.
    let tasks = fields.nth(2).context("missing thread count")?.parse()?; // 20
    let pages: u64 = fields.nth(3).context("missing RSS")?.parse()?; // 24
    Ok(Usage {
        source: Source::Proc,
        // Ask Linux for both conversion factors so the result is in the same
        // units as the cgroup reading on any supported VM.
        cpu: Duration::from_secs_f64(ticks as f64 / clock_ticks_per_second() as f64),
        memory: pages * page_size() as u64,
        limit: None,
        tasks,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_cpu_memory_and_task_count_from_cgroup_v2() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        fs::write(
            path.join("cpu.stat"),
            "user_usec 10\nusage_usec 12345\nsystem_usec 5\n",
        )
        .unwrap();
        fs::write(path.join("memory.current"), "4096\n").unwrap();
        fs::write(path.join("memory.max"), "67108864\n").unwrap();
        fs::write(path.join("pids.current"), "3\n").unwrap();
        let usage = read_cgroup(path).unwrap();
        assert_eq!(usage.cpu, Duration::from_micros(12345));
        assert_eq!(usage.memory, 4096);
        assert_eq!(usage.limit, Some(64 * 1024 * 1024));
        assert_eq!(usage.tasks, 3);
        fs::write(path.join("memory.max"), "max\n").unwrap();
        assert_eq!(read_cgroup(path).unwrap().limit, None);
        fs::write(path.join("cpu.stat"), "user_usec 10\n").unwrap();
        assert!(read_cgroup(path).is_err());
    }

    #[test]
    fn reads_process_and_reaped_child_time_threads_and_rss() {
        // Each numeric value equals its field number, so the expected CPU time
        // is 14 + 15 + 16 + 17 = 62 ticks even with a tricky process name.
        let stat = b"42 (a ) b\xff) S 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24";
        let usage = process_usage(stat).unwrap();
        assert_eq!(
            usage.cpu,
            Duration::from_secs_f64(62.0 / clock_ticks_per_second() as f64)
        );
        assert_eq!(usage.tasks, 20);
        assert_eq!(usage.memory, 24 * page_size() as u64);
        assert_eq!(usage.limit, None);
        assert!(process_usage(b"42 (short) S 4").is_err());
        assert!(process_usage(b"42 (gone) Z").is_err());
    }
}
