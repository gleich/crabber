//! `crabber stats` uses the same running containers as `crabber ps`.
//! Start at `run` for the refresh loop. Each call to `frame` reads the counters,
//! updates each container's CPU history, and builds one table. The Linux-specific
//! work of finding processes and reading their counters lives in linux.rs.

mod linux;

use std::{
    collections::{HashMap, VecDeque},
    fmt::Write as _,
    io::{self, IsTerminal, Write},
    thread,
    time::{Duration, Instant},
};

use anyhow::Result;
use rustix::{
    param::clock_ticks_per_second,
    time::{ClockId, clock_gettime},
};

use crate::record::{self, Record};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Source {
    Cgroup,
    Proc,
}

#[derive(Debug)]
struct Usage {
    source: Source,
    // Total CPU time used so far. We need two readings to calculate a percentage.
    cpu: Duration,
    // Both memory values are in bytes. The source tells us how to interpret a missing limit.
    memory: u64,
    limit: Option<u64>,
    // Linux counts each thread as a task, so one process can contribute several PIDs.
    tasks: u64,
}

/// Both providers take the VM's PID for the container's first process.
/// Inside the container that process is PID 1, which wouldn't identify it from the VM.
trait MetricsProvider {
    fn sample(&self, pid: i32) -> Result<Usage>;
}

fn sample_all(records: &[Record], procfs: &linux::Procfs, quiet: bool) -> Vec<Result<Usage>> {
    // Scoped threads finish before we leave this function. They can borrow the
    // records and read the same process map without copying it or locking it.
    thread::scope(|scope| {
        let mut jobs = Vec::new();
        for record in records {
            jobs.push(scope.spawn(|| linux::sample(record.vm_pid, procfs, quiet)));
        }

        // Join in the same order as ps, even if a later container finishes first.
        // Keep failed readings in their original slots so zip pairs each result
        // with the right container and the other rows can still be displayed.
        let mut samples = Vec::new();
        for job in jobs {
            samples.push(job.join().expect("stats thread panicked"));
        }
        samples
    })
}

struct CpuSample {
    time: Instant,
    cpu: Duration,
}

impl CpuSample {
    fn percent_since(&self, previous: Option<&CpuSample>) -> Option<f64> {
        // A missing baseline means "unknown" (--). Zero percent means we actually
        // observed the container sitting idle for a measurable amount of time.
        let previous = previous?;
        let elapsed = self.time.duration_since(previous.time);
        if elapsed.is_zero() {
            return None;
        }
        // Use the actual elapsed time because reading the counters also takes time.
        // 1.5 CPU seconds in 1 real second is 150% across multiple cores.
        let used = self.cpu.checked_sub(previous.cpu)?;
        Some(100.0 * used.as_secs_f64() / elapsed.as_secs_f64())
    }
}

#[derive(Default)]
struct History {
    points: VecDeque<CpuSample>,
    source: Option<Source>,
}

impl History {
    /// Return the last interval and a time-weighted average over up to five intervals.
    fn update(&mut self, now: Instant, usage: &Usage) -> (Option<f64>, Option<f64>) {
        const WINDOW: usize = 5;
        let sample = CpuSample {
            time: now,
            cpu: usage.cpu,
        };
        // A cgroup tracks CPU time even after a task exits. The /proc sum can drop
        // when a process disappears. Start over if the total drops or we switch
        // sources, since subtracting unrelated totals could produce a huge spike.
        let reset = self.points.back().is_some_and(|last| sample.cpu < last.cpu);
        if self.source != Some(usage.source) || reset {
            self.points.clear();
        }
        self.source = Some(usage.source);

        // The back holds the most recent reading and the front holds the oldest.
        // Comparing the endpoints gives longer intervals their proper weight.
        // Calculate both rates before discarding the oldest of the five readings.
        let current = sample.percent_since(self.points.back());
        let average = sample.percent_since(self.points.front());
        if self.points.len() == WINDOW {
            self.points.pop_front();
        }
        self.points.push_back(sample);
        (current, average)
    }
}

fn memory(bytes: u64) -> String {
    let mut value = bytes as f64;
    let mut unit = "B";
    for next in ["KiB", "MiB", "GiB", "TiB"] {
        if value < 1024.0 {
            break;
        }
        value /= 1024.0;
        unit = next;
    }
    format!("{value:.1}{unit}")
}

fn uptime(since_boot: Duration, start_ticks: u64) -> String {
    // The registry stores the process start time in ticks since the VM booted.
    // Convert it to the same units as CLOCK_BOOTTIME before subtracting.
    let start = Duration::from_secs_f64(start_ticks as f64 / clock_ticks_per_second() as f64);
    let seconds = since_boot.saturating_sub(start).as_secs();
    format!(
        "{:02}:{:02}:{:02}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    )
}

fn percent(value: Option<f64>) -> String {
    value.map_or_else(|| "--".to_owned(), |v| format!("{v:.1}%"))
}

// The ID combines VM PID and start time. A new container can reuse a name or
// a PID without inheriting a previous container's CPU readings.
type Histories = HashMap<String, History>;

// A snapshot needs an initial CPU reading. Only report warnings on the displayed sample.
fn start_history(records: &[Record], histories: &mut Histories) -> Result<()> {
    let procfs = linux::Procfs::new()?;
    let initial = sample_all(records, &procfs, true);
    let now = Instant::now();
    for (record, sample) in records.iter().zip(initial) {
        if let Ok(usage) = sample {
            // Insert an empty history on the first visit. Only the baseline matters
            // here, so we ignore the percentages returned by update.
            histories
                .entry(record.id())
                .or_default()
                .update(now, &usage);
        }
    }
    Ok(())
}

fn frame(records: &[Record], histories: &mut Histories) -> Result<String> {
    if records.is_empty() {
        histories.clear();
        return Ok("No running containers.\n".to_owned());
    }
    // All sampling threads share a single scan of /proc for this refresh.
    let procfs = linux::Procfs::new()?;
    let samples = sample_all(records, &procfs, false);
    let now = Instant::now();
    // Instant measures the gap between samples. Uptime needs a clock that shares
    // its starting point with the process start time recorded by Linux.
    let since_boot = Duration::try_from(clock_gettime(ClockId::Boottime))?;
    let mut next = Histories::new();
    let mut rows = Vec::new();
    let mut ids = "ID".len();
    let mut names = "NAME".len();
    for (record, sample) in records.iter().zip(samples) {
        // Recheck the PID and start time after sampling. The original process
        // could have exited and Linux could already have reused its PID.
        if !record.is_live()? {
            continue;
        }
        let id = record.id();
        // Keep control characters in a hostname from changing the terminal layout.
        let name = record.hostname.escape_debug().to_string();
        let metrics = match sample {
            Ok(usage) => {
                // Move each successful history into the next frame. Replacing the
                // old map below drops exited containers and stale readings after errors.
                let mut history = histories.remove(&id).unwrap_or_default();
                let (current, average) = history.update(now, &usage);
                next.insert(id.clone(), history);
                // "max" means the cgroup has no explicit memory cap. With /proc
                // we can't tell what the cap is, so show "--" instead.
                let (source, limit) = match usage.source {
                    Source::Cgroup => (
                        "cgroup",
                        usage.limit.map(memory).unwrap_or_else(|| "max".into()),
                    ),
                    Source::Proc => ("proc", "--".into()),
                };
                let mem = format!("{} / {limit}", memory(usage.memory));
                format!(
                    "{:>6} {:>6}  {mem:<20} {:>4}  {:>8}  {source}",
                    percent(current),
                    percent(average),
                    usage.tasks,
                    uptime(since_boot, record.start_ticks)
                )
            }
            Err(err) => format!("metrics unavailable: {err}"),
        };
        // Wait until we know the widest ID and name before printing the header.
        ids = ids.max(id.len());
        names = names.max(name.chars().count());
        rows.push((id, name, metrics));
    }
    *histories = next;
    if rows.is_empty() {
        return Ok("No running containers.\n".to_owned());
    }
    let mut table = format!(
        "{:<ids$}  {:<names$}  {:>6} {:>6}  {:<20} {:>4}  {:>8}  SOURCE\n",
        "ID", "NAME", "CPU", "AVG", "MEMORY / LIMIT", "PIDS", "UPTIME"
    );
    for (id, name, metrics) in rows {
        writeln!(table, "{id:<ids$}  {name:<names$}  {metrics}")?;
    }
    Ok(table)
}

pub fn run(selector: Option<&str>, no_stream: bool, interval: Duration) -> Result<()> {
    // Resolve a name once. If that container exits, following a new one with the
    // same name would silently change what the user is monitoring.
    let target = selector.map(record::find_running).transpose()?;
    let mut histories = Histories::new();
    let mut out = io::stdout().lock();
    let interactive = out.is_terminal() && !no_stream;
    loop {
        let records = match &target {
            // A one-element slice lets the same code handle one container or many.
            Some(record) if record.is_live()? => std::slice::from_ref(record),
            Some(_) => return Ok(()),
            // With no selector, rescan even after an empty frame to pick up new containers.
            None => &record::running_containers()?,
        };
        if no_stream && !records.is_empty() {
            // Live mode can wait for the next refresh to show CPU. A one-shot
            // snapshot gets a short sampling interval before its only frame.
            start_history(records, &mut histories)?;
            thread::sleep(Duration::from_millis(250));
        }
        let table = frame(records, &mut histories)?;
        // Move the cursor home and clear old rows only for a live terminal.
        // Files, pipes, and one-shot snapshots should contain plain text.
        let prefix = if interactive { "\x1b[H\x1b[2J" } else { "" };
        if let Err(err) = write!(out, "{prefix}{table}").and_then(|_| out.flush()) {
            return match err.kind() {
                // A reader such as `head` can finish before the monitor does.
                io::ErrorKind::BrokenPipe => Ok(()),
                _ => Err(err.into()),
            };
        }
        if no_stream {
            return Ok(());
        }
        thread::sleep(interval);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usage(cpu_ms: u64) -> Usage {
        Usage {
            source: Source::Proc,
            cpu: Duration::from_millis(cpu_ms),
            memory: 0,
            limit: None,
            tasks: 1,
        }
    }

    #[test]
    fn measures_multicore_load_and_weights_by_elapsed_time() {
        let mut history = History::default();
        let t = Instant::now();
        assert_eq!(history.update(t, &usage(500)), (None, None));
        assert_eq!(
            history.update(t + Duration::from_secs(1), &usage(2000)),
            (Some(150.0), Some(150.0))
        );
        assert_eq!(
            history.update(t + Duration::from_secs(4), &usage(2500)),
            (Some(100.0 * 0.5 / 3.0), Some(50.0))
        );
        // Keep CPU time fixed for five seconds. Once the busy intervals fall
        // out of the window, both the current rate and the average should be zero.
        for i in 5..=8 {
            history.update(t + Duration::from_secs(i), &usage(2500));
        }
        assert_eq!(
            history.update(t + Duration::from_secs(9), &usage(2500)),
            (Some(0.0), Some(0.0))
        );
    }

    #[test]
    fn ignores_zero_elapsed_time_and_resets_on_counter_or_source_change() {
        let mut history = History::default();
        let t = Instant::now();
        history.update(t, &usage(500));
        assert_eq!(history.update(t, &usage(500)), (None, None));
        assert_eq!(
            history.update(t + Duration::from_secs(1), &usage(100)),
            (None, None)
        );
        let switched = Usage {
            source: Source::Cgroup,
            ..usage(1500)
        };
        assert_eq!(
            history.update(t + Duration::from_secs(2), &switched),
            (None, None)
        );
    }

    #[test]
    fn formats_binary_units_and_whole_seconds_since_start() {
        assert_eq!(memory(1024), "1.0KiB");
        assert_eq!(memory(64 * 1024 * 1024), "64.0MiB");
        let start = clock_ticks_per_second() * 3 / 2;
        assert_eq!(uptime(Duration::from_secs(2), start), "00:00:00");
        assert_eq!(uptime(Duration::from_secs(3663), start), "01:01:01");
    }
}
