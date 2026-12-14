#![cfg(target_os = "linux")]

use std::{
    env, fs,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

fn crabber(dir: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_crabber"));
    cmd.current_dir(dir).env("XDG_RUNTIME_DIR", dir);
    cmd
}

fn ps(dir: &Path) -> String {
    output(crabber(dir).arg("ps"))
}

fn stats(dir: &Path, selector: Option<&str>) -> String {
    output(crabber(dir).args(["stats", "--no-stream"]).args(selector))
}

fn output(cmd: &mut Command) -> String {
    let output = cmd.output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn stats_rejects_invalid_intervals_and_missing_containers() {
    let dir = tempfile::tempdir().unwrap();
    for args in [
        &["--interval", "0"][..],
        &["--interval", "1", "--no-stream"],
        &["missing", "--no-stream"],
    ] {
        let output = crabber(dir.path())
            .arg("stats")
            .args(args)
            .output()
            .unwrap();
        assert!(!output.status.success(), "{args:?}");
    }
}

#[test]
fn lists_without_config_and_ignores_reused_pids_and_partial_records() {
    let dir = tempfile::tempdir().unwrap();
    let empty = "No running containers.\n";
    assert_eq!(ps(dir.path()), empty);

    let registry = dir.path().join("crabber");
    assert!(!registry.exists());
    fs::DirBuilder::new().mode(0o700).create(&registry).unwrap();
    let pid = std::process::id();
    let stat = fs::read_to_string("/proc/self/stat").unwrap();
    let ticks: u64 = stat
        .rsplit_once(')')
        .unwrap()
        .1
        .split_whitespace()
        .nth(19)
        .unwrap()
        .parse()
        .unwrap();
    let record = |start| {
        format!(
            "vm_pid = {pid}\nstart_ticks = {start}\nhostname = 'test-shell'\ncommand = '/bin/sh'\nargs = ['two words']"
        )
    };
    fs::write(registry.join("stale.toml"), record(ticks + 1)).unwrap();
    let partial = registry.join("pending.tmp");
    fs::write(&partial, record(ticks)).unwrap();
    assert_eq!(ps(dir.path()), empty);
    assert_eq!(stats(dir.path(), None), empty);
    let stale = crabber(dir.path())
        .args(["exec", "test-shell", "/bin/sh"])
        .output()
        .unwrap();
    assert!(!stale.status.success());
    assert!(String::from_utf8_lossy(&stale.stderr).contains("no running container"));

    fs::rename(partial, registry.join(format!("{pid}-{ticks}.toml"))).unwrap();
    let list = ps(dir.path());
    assert_eq!(list.lines().count(), 2, "{list}");
    assert!(list.contains(&format!("{pid}-{ticks}")));
    assert!(list.contains("test-shell") && list.contains(r#"/bin/sh "two words""#));

    let snapshot = stats(dir.path(), Some("test-shell"));
    assert_eq!(snapshot.lines().count(), 2, "{snapshot}");
    assert!(!snapshot.contains('\x1b'));
    let row = snapshot.lines().nth(1).unwrap();
    assert!(row.starts_with(&format!("{pid}-{ticks} ")));
    assert!(
        row.contains("test-shell") && row.contains('%') && row.ends_with("proc"),
        "{row}"
    );
}

#[test]
#[ignore = "requires Ubuntu user/mount/PID namespaces and a rootfs containing /bin/sh"]
fn tracks_two_shells_independently_and_skips_failed_startup() {
    let dir = tempfile::tempdir().unwrap();
    let rootfs = env::var_os("CRABBER_TEST_ROOTFS")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/home/ubuntu/rootfs/alpine"));
    let config = |name: &str, command: &str| {
        let path = dir.path().join(format!("{name}.toml"));
        fs::write(
            &path,
            format!(
                "root_filesystem = {rootfs:?}\nname = 'same-host'\ncommand = {command:?}\n\
                 [environment_variables]\nEXEC_TEST = 'from container'"
            ),
        )
        .unwrap();
        path
    };
    let start = |name| {
        crabber(dir.path())
            .arg("--config")
            .arg(config(name, "/bin/sh"))
            .arg("run")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap()
    };
    let mut first = start("first");
    let mut second = start("second");
    let deadline = Instant::now() + Duration::from_secs(10);
    let both = loop {
        let list = ps(dir.path());
        if list.matches("same-host").count() == 2 {
            break list;
        }
        assert!(Instant::now() < deadline, "shells did not appear: {list}");
        thread::sleep(Duration::from_millis(20));
    };
    let launcher = second.id();
    let shell_pid =
        fs::read_to_string(format!("/proc/{launcher}/task/{launcher}/children")).unwrap();
    let survivor = both
        .lines()
        .find(|line| line.split_whitespace().nth(2) == Some(shell_pid.trim()))
        .expect("second shell's VM PID should appear in the list");
    let first_id = both
        .lines()
        .skip(1)
        .find(|line| *line != survivor)
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap();
    let second_id = survivor.split_whitespace().next().unwrap();
    let exec = |selector: &str, args: &[&str]| {
        crabber(dir.path())
            .args(["exec", selector])
            .args(args)
            .output()
            .unwrap()
    };
    let ambiguous = exec("same-host", &["/bin/sh", "-c", "exit"]);
    let error = String::from_utf8_lossy(&ambiguous.stderr);
    assert!(
        !ambiguous.status.success() && error.contains("multiple running containers"),
        "{error}"
    );
    assert!(error.contains(first_id) && error.contains(second_id));
    let ambiguous = crabber(dir.path())
        .args(["stats", "--no-stream", "same-host"])
        .output()
        .unwrap();
    assert!(!ambiguous.status.success());
    assert!(String::from_utf8_lossy(&ambiguous.stderr).contains("multiple running containers"));
    let snapshot = stats(dir.path(), None);
    let ids = |table: &str| {
        table
            .lines()
            .skip(1)
            .map(|row| row.split_whitespace().next().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(&snapshot), ids(&both));

    let joined = exec(
        first_id,
        &[
            "/bin/sh",
            "-ec",
            "test \"$$\" -gt 1; test -r /proc/1/stat; test \"$(hostname)\" = same-host; printf '%s\\n' \"$EXEC_TEST\" | tee /tmp/crabber-exec-probe",
        ],
    );
    assert!(
        joined.status.success(),
        "{}",
        String::from_utf8_lossy(&joined.stderr)
    );
    assert_eq!(joined.stdout, b"from container\n");
    assert!(
        exec(
            second_id,
            &["/bin/sh", "-c", "test ! -e /tmp/crabber-exec-probe"]
        )
        .status
        .success()
    );
    assert_eq!(
        exec(first_id, &["/bin/sh", "-c", "exit 7"]).status.code(),
        Some(7)
    );

    // `Child::wait` closes stdin, so each foreground shell receives eof and exits.
    assert!(first.wait().unwrap().success());
    let after = ps(dir.path());
    assert_eq!(after.lines().count(), 2, "{after}");
    assert_eq!(after.lines().nth(1), Some(survivor));
    let named = exec("same-host", &["/bin/echo", "two words"]);
    assert!(
        named.status.success(),
        "{}",
        String::from_utf8_lossy(&named.stderr)
    );
    assert_eq!(named.stdout, b"two words\n");
    let ready_path = dir.path().join("exec-ready");
    let mut exec_session = crabber(dir.path())
        .args([
            "exec",
            second_id,
            "/bin/sh",
            "-c",
            "echo ready; exec sleep 30",
        ])
        .stdout(fs::File::create(&ready_path).unwrap())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while fs::read_to_string(&ready_path).unwrap() != "ready\n" {
        assert!(
            exec_session.try_wait().unwrap().is_none(),
            "exec stopped before it was ready"
        );
        assert!(Instant::now() < deadline, "exec did not become ready");
        thread::sleep(Duration::from_millis(20));
    }

    // exec's process has a different host parent but shares the shell's PID namespace.
    let snapshot = stats(dir.path(), Some(second_id));
    let row = snapshot.lines().nth(1).unwrap();
    assert!(row.starts_with(second_id) && row.ends_with("proc"), "{row}");
    assert_eq!(row.split_whitespace().rev().nth(2), Some("2"), "{row}");

    // Keep the shell's input open so it can't exit on EOF when the launcher is reaped.
    let shell_input = second.stdin.take().unwrap();
    second.kill().unwrap();
    second.wait().unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        let status = exec_session.try_wait().unwrap();
        if status.is_some() || Instant::now() >= deadline {
            break status;
        }
        thread::sleep(Duration::from_millis(20));
    };
    drop(shell_input);
    if status.is_none() {
        exec_session.kill().unwrap();
        exec_session.wait().unwrap();
    }
    assert_eq!(
        status.and_then(|status| status.code()),
        Some(137),
        "exec must stop when its container launcher dies"
    );
    assert_eq!(ps(dir.path()), "No running containers.\n");

    let failed = crabber(dir.path())
        .arg("--config")
        .arg(config("failed", "/missing"))
        .arg("run")
        .output()
        .unwrap();
    assert!(!failed.status.success());
    assert_eq!(fs::read_dir(dir.path().join("crabber")).unwrap().count(), 0);
}
