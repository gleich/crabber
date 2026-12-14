use std::{
    env, fs,
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use nix::unistd::{Pid, getpid, getuid};
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

use crate::config::{Config, Invocation};

#[derive(Deserialize, Serialize)]
pub struct Record {
    pub vm_pid: i32,
    pub start_ticks: u64,
    pub launcher_pid: Option<i32>,
    pub hostname: String,
    #[serde(flatten)]
    invocation: Invocation,
}

impl Record {
    pub fn is_live(&self) -> Result<bool> {
        Ok(live_start_ticks(self.vm_pid)? == Some(self.start_ticks))
    }

    pub fn id(&self) -> String {
        format!("{}-{}", self.vm_pid, self.start_ticks)
    }

    fn filename(&self) -> String {
        format!("{}.toml", self.id())
    }
}

/// resolve this before entering the user namespace, while the vm uid is visible.
fn runtime_directory() -> Result<PathBuf> {
    let uid = getuid().as_raw();
    let login_dir = PathBuf::from(format!("/run/user/{uid}"));
    let xdg = env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
    let dir = match xdg.filter(|path| path.is_absolute()) {
        Some(path) => path.join("crabber"),
        None if login_dir.is_dir() => login_dir.join("crabber"),
        None => {
            // a non-login shell can lack a runtime directory. pids restart each boot.
            let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id")?;
            PathBuf::from(format!("/tmp/crabber-{uid}-{}", boot.trim()))
        }
    };
    Ok(dir)
}

pub fn prepare_directory() -> Result<PathBuf> {
    let dir = runtime_directory()?;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .with_context(|| format!("creating runtime directory {}", dir.display()))?;
    check_directory(&dir)?;
    Ok(dir)
}

fn check_directory(dir: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(dir)?;
    ensure!(
        metadata.is_dir() && metadata.uid() == getuid().as_raw() && metadata.mode() & 0o077 == 0,
        "{} must be a private directory owned by the current user",
        dir.display()
    );
    Ok(())
}

/// a missing or exited process cannot keep a container running.
fn live_start_ticks(pid: i32) -> Result<Option<u64>> {
    let path = format!("/proc/{pid}/stat");
    let stat = match fs::read(&path) {
        Ok(stat) => stat,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err).context(path),
    };
    parse_stat(&stat)
        .map(|stat| stat.map(|stat| stat.start_ticks))
        .with_context(|| format!("reading process identity from {path}"))
}

#[derive(Debug, PartialEq, Eq)]
pub struct ProcessStat {
    pub parent_pid: i32,
    pub start_ticks: u64,
}

pub fn stat_fields(stat: &[u8]) -> Result<Option<std::str::SplitAsciiWhitespace<'_>>> {
    // field 2 is a parenthesized process name and can contain spaces, ')' or non-utf-8.
    let end = stat
        .iter()
        .rposition(|&byte| byte == b')')
        .context("missing process name")?;
    let mut fields = str::from_utf8(&stat[end + 1..])?.split_ascii_whitespace();
    let state = fields.next().context("missing process state")?; // field 3
    if matches!(state, "Z" | "X" | "x") {
        return Ok(None);
    }
    Ok(Some(fields)) // starts at field 4 (parent PID)
}

pub fn parse_stat(stat: &[u8]) -> Result<Option<ProcessStat>> {
    let Some(mut fields) = stat_fields(stat)? else {
        return Ok(None);
    };
    let parent_pid = fields.next().context("missing parent PID")?.parse()?; // field 4
    let start_ticks = fields
        .nth(17)
        .context("missing process start time")?
        .parse()?; // field 22
    Ok(Some(ProcessStat {
        parent_pid,
        start_ticks,
    }))
}

pub fn register(dir: &Path, pid: Pid, config: &Config) -> Result<Option<PathBuf>> {
    let vm_pid = pid.as_raw();
    let Some(start_ticks) = live_start_ticks(vm_pid)? else {
        return Ok(None);
    };
    let record = Record {
        vm_pid,
        start_ticks,
        launcher_pid: Some(getpid().as_raw()),
        hostname: config.name.clone(),
        invocation: config.invocation.clone(),
    };
    let path = dir.join(record.filename());
    let mut temp = NamedTempFile::new_in(dir)?;
    temp.write_all(toml::to_string(&record)?.as_bytes())?;
    temp.persist(&path)
        .with_context(|| format!("publishing {}", path.display()))?;
    Ok(Some(path))
}

pub fn path_for(record: &Record) -> Result<PathBuf> {
    Ok(runtime_directory()?.join(record.filename()))
}

pub fn unregister(record: Option<PathBuf>) -> Result<()> {
    if let Some(path) = record {
        match fs::remove_file(&path) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => (),
            result => result.with_context(|| format!("removing {}", path.display()))?,
        }
    }
    Ok(())
}

fn read_live_record(entry: &fs::DirEntry) -> Result<Option<Record>> {
    if !entry.file_type()?.is_file() {
        return Ok(None);
    }
    let text = match fs::read_to_string(entry.path()) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err.into()),
    };
    let record: Record = toml::from_str(&text)?;
    ensure!(record.vm_pid > 0, "invalid container PID");
    Ok(record.is_live()?.then_some(record))
}

pub fn running_containers() -> Result<Vec<Record>> {
    let dir = runtime_directory()?;
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err).with_context(|| format!("listing {}", dir.display())),
    };
    check_directory(&dir)?;
    let mut records = Vec::new();
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "toml") {
            match read_live_record(&entry) {
                Ok(Some(record)) => records.push(record),
                Ok(None) => (),
                Err(err) => eprintln!("Skipping {}: {err:#}", path.display()),
            }
        }
    }
    records.sort_by_key(|record| (record.start_ticks, record.vm_pid));
    Ok(records)
}

pub fn find_running(id_or_name: &str) -> Result<Record> {
    let mut records = running_containers()?;
    if let Some(index) = records.iter().position(|record| record.id() == id_or_name) {
        return Ok(records.swap_remove(index));
    }
    let mut matches = records
        .into_iter()
        .filter(|record| record.hostname == id_or_name);
    let Some(record) = matches.next() else {
        bail!("no running container matches {id_or_name:?}");
    };
    if let Some(other) = matches.next() {
        let ids = std::iter::once(record.id())
            .chain(std::iter::once(other.id()))
            .chain(matches.map(|record| record.id()))
            .collect::<Vec<_>>()
            .join(", ");
        bail!(
            "multiple running containers are named {id_or_name:?}; use an ID from crabber ps ({ids})"
        );
    }
    Ok(record)
}

pub fn list_running() -> Result<()> {
    let records = running_containers()?;
    if records.is_empty() {
        println!("No running containers.");
        return Ok(());
    }
    println!("{:<20} {:<16} {:>7}  COMMAND", "ID", "NAME", "VM PID");
    for record in records {
        println!(
            "{:<20} {:<16} {:>7}  {}",
            record.id(),
            record.hostname.escape_debug().to_string(),
            record.vm_pid,
            record.invocation
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{ProcessStat, parse_stat};

    #[test]
    fn reads_start_ticks_after_the_entire_process_name() {
        let stat =
            b"351 (sh ) with \xff) S 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 3123 23";
        assert_eq!(
            parse_stat(stat).unwrap(),
            Some(ProcessStat {
                parent_pid: 4,
                start_ticks: 3123
            })
        );
        assert!(parse_stat(b"351 (sh) S 4 5").is_err());
    }

    #[test]
    fn ignores_zombie_and_dead_processes() {
        assert_eq!(parse_stat(b"351 (sh) Z").unwrap(), None);
        assert_eq!(parse_stat(b"351 (sh) X").unwrap(), None);
    }
}
