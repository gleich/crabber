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
    let output = crabber(dir).arg("ps").output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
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

    fs::rename(partial, registry.join(format!("{pid}-{ticks}.toml"))).unwrap();
    let list = ps(dir.path());
    assert_eq!(list.lines().count(), 2, "{list}");
    assert!(list.contains(&format!("{pid}-{ticks}")));
    assert!(list.contains("test-shell") && list.contains(r#"/bin/sh "two words""#));
}

#[test]
#[ignore = "requires Ubuntu user/mount/PID namespaces and a rootfs containing /bin/sh"]
fn tracks_two_shells_independently_and_skips_failed_startup() {
    let dir = tempfile::tempdir().unwrap();
    let rootfs = env::var_os("CRABBER_TEST_ROOTFS")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/home/ubuntu/rootfs/alpine"));
    let config = |name: &str, command: &str| {
        let mount = dir.path().join(name);
        let path = dir.path().join(format!("{name}.toml"));
        fs::write(&path, format!(
            "root_filesystem = {rootfs:?}\ncontainer_path = {mount:?}\nhostname = 'same-host'\ncommand = {command:?}"
        )).unwrap();
        path
    };
    let start = |name| {
        crabber(dir.path())
            .arg("--filepath")
            .arg(config(name, "/bin/sh"))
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
    // Child::wait closes stdin, so each foreground shell receives EOF and exits.
    assert!(first.wait().unwrap().success());
    let after = ps(dir.path());
    assert_eq!(after.lines().count(), 2, "{after}");
    assert_eq!(after.lines().nth(1), Some(survivor));
    assert!(second.wait().unwrap().success());
    assert_eq!(ps(dir.path()), "No running containers.\n");

    let failed = crabber(dir.path())
        .arg("--filepath")
        .arg(config("failed", "/missing"))
        .output()
        .unwrap();
    assert!(!failed.status.success());
    assert_eq!(fs::read_dir(dir.path().join("crabber")).unwrap().count(), 0);
}
