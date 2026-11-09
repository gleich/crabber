#![cfg(target_os = "linux")]

use std::{
    env, fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::atomic::{AtomicUsize, Ordering},
};

static NEXT_ID: AtomicUsize = AtomicUsize::new(0);

// Each test owns a separate directory, including when tests run in parallel.
struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let path = env::temp_dir().join(format!("crabber-rootfs-test-{}-{id}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_prepare-rootfs"));
        command.current_dir(&self.0);
        command
    }

    fn create(&self, name: &str) -> PathBuf {
        success(self.command().arg(name).output().unwrap());
        self.0.join(name)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn success(output: Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn failure(output: Output, message: &str) {
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(message), "{stderr}");
}

#[test]
fn creates_files_links_permissions_and_configuration() {
    let fixture = Fixture::new();
    let root = fixture.create("rootfs with spaces");
    for directory in ["bin", "etc", "dev", "proc", "sys", "run", "root", "tmp"] {
        assert!(root.join(directory).is_dir());
    }
    for applet in ["sh", "echo", "cat", "ls", "id", "hostname", "ps", "mount"] {
        assert_eq!(
            fs::read_link(root.join("bin").join(applet)).unwrap(),
            Path::new("busybox")
        );
    }
    assert_eq!(
        fs::read(root.join("bin/busybox")).unwrap(),
        fs::read("/bin/busybox").unwrap()
    );
    for (path, mode) in [("bin/busybox", 0o755), ("tmp", 0o1777), ("root", 0o700)] {
        assert_eq!(
            fs::metadata(root.join(path)).unwrap().permissions().mode() & 0o7777,
            mode
        );
    }
    let mount = fixture.0.join("rootfs with spaces-mount");
    assert_eq!(fs::read_dir(&mount).unwrap().count(), 0);
    assert_eq!(
        fs::read_to_string(fixture.0.join("rootfs with spaces.toml")).unwrap(),
        format!(
            "root_filesystem = \"{}\"\ncontainer_path = \"{}\"\n",
            root.display(),
            mount.display()
        ),
    );
    let info = fs::read_to_string(root.join(".crabber-rootfs-info")).unwrap();
    assert!(info.contains(&format!("architecture={}\n", env::consts::ARCH)));
    let hash = info
        .lines()
        .find_map(|line| line.strip_prefix("busybox_sha256="))
        .unwrap();
    assert_eq!(hash.len(), 64);
    assert!(hash.bytes().all(|byte| byte.is_ascii_hexdigit()));
}

#[test]
fn uses_xdg_data_home_by_default() {
    let fixture = Fixture::new();
    success(
        fixture
            .command()
            .env("XDG_DATA_HOME", &fixture.0)
            .output()
            .unwrap(),
    );
    assert!(fixture.0.join("crabber/rootfs/checkpoint/bin/sh").is_file());
    assert!(fixture.0.join("crabber/rootfs/checkpoint.toml").is_file());
}

#[test]
fn falls_back_to_home_by_default() {
    let fixture = Fixture::new();
    success(
        fixture
            .command()
            .env("XDG_DATA_HOME", "")
            .env("HOME", &fixture.0)
            .output()
            .unwrap(),
    );
    assert!(
        fixture
            .0
            .join(".local/share/crabber/rootfs/checkpoint/bin/sh")
            .is_file()
    );
}

#[test]
fn supports_relative_paths_and_escapes_toml() {
    let fixture = Fixture::new();
    let name = "parent \\ unicode-λ/root \"quoted\"";
    let root = fixture.create(name);
    assert!(root.join("bin/sh").is_file());
    let config = fs::read_to_string(fixture.0.join(format!("{name}.toml"))).unwrap();
    assert!(config.contains("parent \\\\ unicode-λ/root \\\"quoted\\\""));
    assert!(config.contains(&fixture.0.display().to_string()));
}

#[test]
fn preserves_existing_rootfs_on_rerun() {
    let fixture = Fixture::new();
    let root = fixture.create("rootfs");
    fs::write(root.join("keep.txt"), "user changes").unwrap();
    failure(
        fixture.command().arg("rootfs").output().unwrap(),
        "already exists",
    );
    assert_eq!(
        fs::read_to_string(root.join("keep.txt")).unwrap(),
        "user changes"
    );
    assert!(root.join("bin/sh").is_file());
}

#[test]
fn refuses_existing_files_and_empty_directories() {
    for directory in [false, true] {
        let fixture = Fixture::new();
        let root = fixture.0.join("rootfs");
        if directory {
            fs::create_dir(&root).unwrap();
        } else {
            fs::write(&root, "keep").unwrap();
        }
        failure(
            fixture.command().arg("rootfs").output().unwrap(),
            "already exists",
        );
        if directory {
            assert_eq!(fs::read_dir(root).unwrap().count(), 0);
        } else {
            assert_eq!(fs::read_to_string(root).unwrap(), "keep");
        }
    }
}

#[test]
fn refuses_symlinks_including_dangling_links() {
    for target_exists in [false, true] {
        let fixture = Fixture::new();
        let target = fixture.0.join("target");
        if target_exists {
            fs::create_dir(&target).unwrap();
        }
        let root = fixture.0.join("rootfs");
        symlink(&target, &root).unwrap();
        failure(
            fixture.command().arg("rootfs").output().unwrap(),
            "already exists",
        );
        assert_eq!(fs::read_link(root).unwrap(), target);
    }
}

#[test]
fn preserves_existing_mount_directory_and_config() {
    for name in ["rootfs-mount", "rootfs.toml"] {
        let fixture = Fixture::new();
        let existing = fixture.0.join(name);
        if name.ends_with("-mount") {
            fs::create_dir(&existing).unwrap();
        } else {
            fs::write(&existing, "keep").unwrap();
        }
        failure(
            fixture.command().arg("rootfs").output().unwrap(),
            "already exists",
        );
        assert!(!fixture.0.join("rootfs").exists());
        assert!(existing.exists());
        if existing.is_file() {
            assert_eq!(fs::read_to_string(existing).unwrap(), "keep");
        }
    }
}

#[test]
fn rejects_missing_and_dynamic_executables() {
    let fixture = Fixture::new();
    for (binary, message) in [
        ("missing", "BusyBox not found"),
        ("/bin/ls", "statically linked"),
    ] {
        failure(
            fixture
                .command()
                .args(["--busybox", binary, "rootfs"])
                .output()
                .unwrap(),
            message,
        );
        assert!(!fixture.0.join("rootfs").exists());
    }
}

#[test]
fn validates_arguments_and_prints_help() {
    let fixture = Fixture::new();
    assert!(success(fixture.command().arg("--help").output().unwrap()).contains("--busybox"));
    for args in [
        vec!["--unknown"],
        vec!["--busybox"],
        vec!["one", "two"],
        vec![""],
    ] {
        assert!(
            !fixture
                .command()
                .args(args)
                .output()
                .unwrap()
                .status
                .success()
        );
    }
    failure(
        fixture.command().arg("bad\npath").output().unwrap(),
        "control characters",
    );
}

#[test]
fn removes_partial_rootfs_when_a_required_tool_fails() {
    let fixture = Fixture::new();
    let tools = fixture.0.join("tools");
    fs::create_dir(&tools).unwrap();
    symlink("/usr/bin/readelf", tools.join("readelf")).unwrap();
    // readelf is available, but checksum generation will fail during setup.
    failure(
        fixture
            .command()
            .env("PATH", tools)
            .arg("rootfs")
            .output()
            .unwrap(),
        "sha256sum",
    );
    for name in ["rootfs", "rootfs-mount", "rootfs.toml"] {
        assert!(!fixture.0.join(name).exists());
    }
}

#[test]
#[ignore = "requires Ubuntu with unprivileged user/mount/PID namespaces enabled"]
fn executes_echo_and_shell_inside_namespaces() {
    let fixture = Fixture::new();
    let root = fixture.create("rootfs");
    let inside = || {
        let mut command = Command::new("timeout");
        command.args([
            "10s",
            "unshare",
            "--user",
            "--map-root-user",
            "--mount",
            "--pid",
            "--fork",
            "chroot",
        ]);
        command.arg(&root);
        command
    };
    assert_eq!(
        success(inside().args(["/bin/echo", "hello"]).output().unwrap()),
        "hello\n"
    );
    let outside = fixture.0.join("host-only");
    fs::write(&outside, "host file").unwrap();
    let output = inside().args([
        "/bin/sh", "-c",
        "test \"$$\" -eq 1 && test \"$(/bin/id -u)\" -eq 0 && test ! -e \"$1\" && /bin/touch /tmp/checkpoint && /bin/echo pid=$$",
        "sh",
    ]).arg(outside).output().unwrap();
    assert_eq!(success(output), "pid=1\n");
    assert!(root.join("tmp/checkpoint").is_file());
    assert_eq!(
        inside()
            .args(["/bin/sh", "-c", "exit 7"])
            .output()
            .unwrap()
            .status
            .code(),
        Some(7)
    );
}
