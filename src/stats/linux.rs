use std::{
    collections::HashMap, fs, io, os::unix::fs::MetadataExt, path::Path, sync::OnceLock,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use nix::unistd::Pid;
use rustix::param::{clock_ticks_per_second, page_size};

use super::{MetricsProvider, Source, Usage};
use crate::{container::cgroup_name, record};

pub struct CgroupV2;

impl MetricsProvider for CgroupV2 {
    fn sample(&self, pid: i32) -> Result<Usage> {
        let name = cgroup_name(Pid::from_raw(pid));
        let membership = fs::read_to_string(format!("/proc/{pid}/cgroup"))?;
        // Never charge a shared login session or the VM's root cgroup to a container.
        ensure!(
            membership
                .lines()
                .any(|line| line.strip_prefix("0::/") == Some(&name)),
            "no dedicated cgroup"
        );
        read_cgroup(&Path::new("/sys/fs/cgroup").join(name))
    }
}

fn read_cgroup(dir: &Path) -> Result<Usage> {
    let cpu = fs::read_to_string(dir.join("cpu.stat"))?;
    let micros = cpu
        .lines()
        .find_map(|line| {
            let mut fields = line.split_whitespace();
            match fields.next()? {
                "usage_usec" => fields.next(),
                _ => None,
            }
        })
        .context("missing usage_usec")?
        .parse()?;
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

/// Processes started by exec share the PID namespace but aren't children of PID 1.
/// Build the namespace index at most once per refresh, shared by all workers.
#[derive(Default)]
pub struct Procfs {
    namespaces: OnceLock<io::Result<HashMap<u64, Vec<i32>>>>,
}

fn namespace(pid: i32) -> io::Result<u64> {
    Ok(fs::metadata(format!("/proc/{pid}/ns/pid"))?.ino())
}

fn index_namespaces() -> io::Result<HashMap<u64, Vec<i32>>> {
    let mut index = HashMap::new();
    for entry in fs::read_dir("/proc")? {
        let entry = entry?;
        if let Ok(pid) = entry.file_name().to_string_lossy().parse::<i32>()
            && let Ok(ns) = namespace(pid)
        {
            index.entry(ns).or_insert_with(Vec::new).push(pid);
        }
    }
    Ok(index)
}

impl MetricsProvider for Procfs {
    fn sample(&self, pid: i32) -> Result<Usage> {
        let mut total = process_usage(&fs::read(format!("/proc/{pid}/stat"))?)?;
        let ns = namespace(pid)?;
        // A record outside a private namespace must never report the entire host.
        if ns != fs::metadata("/proc/self/ns/pid")?.ino() {
            let index = self
                .namespaces
                .get_or_init(index_namespaces)
                .as_ref()
                .map_err(|err| anyhow::anyhow!("listing /proc: {err}"))?;
            for &other in index.get(&ns).into_iter().flatten() {
                if other == pid {
                    continue;
                }
                // Short-lived tasks can disappear (or their PID can be reused) mid-scan.
                if let Ok(stat) = fs::read(format!("/proc/{other}/stat"))
                    && namespace(other).ok() == Some(ns)
                    && let Ok(usage) = process_usage(&stat)
                {
                    total.cpu += usage.cpu;
                    total.memory += usage.memory;
                    total.tasks += usage.tasks;
                }
            }
        }
        Ok(total)
    }
}

// /proc/<pid>/stat counts CPU in clock ticks and resident memory in pages.
fn process_usage(stat: &[u8]) -> Result<Usage> {
    let mut fields = record::stat_fields(stat)?
        .context("process exited")?
        .skip(10);
    let mut next = || -> Result<u64> {
        Ok(fields
            .next()
            .context("missing process statistic")?
            .parse()?)
    };
    // Fields 14..=17 include reaped children so their work survives a shell's wait().
    let ticks = next()? + next()? + next()? + next()?;
    let tasks = fields.nth(2).context("missing thread count")?.parse()?; // 20
    let pages: u64 = fields.nth(3).context("missing RSS")?.parse()?; // 24
    Ok(Usage {
        source: Source::Proc,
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
