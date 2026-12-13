#![cfg(target_os = "linux")]

use std::{
    env, fs,
    io::Read,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::{Command, Output},
};

fn crabber(dir: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_crabber"));
    cmd.current_dir(dir).env("XDG_RUNTIME_DIR", dir);
    cmd
}

fn success(output: Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn archives_the_rootfs_and_portable_configuration() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir_all(root.join("base/bin")).unwrap();
    fs::write(root.join("base/bin/tool"), "program").unwrap();
    fs::set_permissions(
        root.join("base/bin/tool"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    symlink("tool", root.join("base/bin/alias")).unwrap();
    fs::write(
        root.join("crabber.toml"),
        "name = 'fixture'\nroot_filesystem = 'base'\ncommand = '/bin/tool'\n\
         args = ['two words']\nmemory_limit_mb = 64\ncpu_limit_percent = 25\nmax_pids = 8\n\
         mounts = ['/host/data:/data:ro']\n\
         [environment_variables]\nMESSAGE = 'hello'\n",
    )
    .unwrap();
    let conflicting = crabber(root)
        .args([
            "--config",
            "crabber.toml",
            "build",
            "Dockerfile",
            "-o",
            "fixture.tar",
        ])
        .output()
        .unwrap();
    assert!(!conflicting.status.success());
    assert!(String::from_utf8_lossy(&conflicting.stderr).contains("specify either"));

    let built = crabber(root)
        .args(["--config", "crabber.toml", "build", "-o", "fixture.tar"])
        .output()
        .unwrap();
    let progress = String::from_utf8_lossy(&built.stderr);
    assert!(progress.contains("[1/2] FROM") && progress.contains("[2/2] Exporting fixture.tar"));
    assert_eq!(success(built), "fixture.tar\n");

    let file = fs::File::open(root.join("fixture.tar")).unwrap();
    let mut archive = tar::Archive::new(file);
    let mut saw_executable = false;
    let mut saw_symlink = false;
    let mut saw_manifest = false;
    for entry in archive.entries().unwrap() {
        let mut entry = entry.unwrap();
        match entry.path().unwrap().to_str().unwrap() {
            "image.toml" => {
                let mut text = String::new();
                entry.read_to_string(&mut text).unwrap();
                let metadata: toml::Table = toml::from_str(&text).unwrap();
                assert_eq!(metadata["version"].as_integer(), Some(1));
                assert_eq!(metadata["root_filesystem"].as_str(), Some("rootfs"));
                assert_eq!(metadata["name"].as_str(), Some("fixture"));
                assert_eq!(metadata["command"].as_str(), Some("/bin/tool"));
                assert_eq!(metadata["args"][0].as_str(), Some("two words"));
                assert_eq!(
                    metadata["environment_variables"]["MESSAGE"].as_str(),
                    Some("hello")
                );
                assert_eq!(metadata["memory_limit_mb"].as_integer(), Some(64));
                assert_eq!(metadata["cpu_limit_percent"].as_integer(), Some(25));
                assert_eq!(metadata["max_pids"].as_integer(), Some(8));
                assert!(!metadata.contains_key("mounts"));
                saw_manifest = true;
            }
            "rootfs/bin/tool" => saw_executable = entry.header().mode().unwrap() & 0o111 == 0o111,
            "rootfs/bin/alias" => {
                saw_symlink = entry.link_name().unwrap().as_deref() == Some(Path::new("tool"));
            }
            _ => {}
        }
    }
    assert!(saw_executable && saw_symlink && saw_manifest);
}

#[test]
#[ignore = "requires Linux user namespaces and a rootfs containing /bin/sh"]
fn runs_build_steps_and_starts_each_container_from_a_fresh_rootfs() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let base = env::var_os("CRABBER_TEST_ROOTFS")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/home/ubuntu/rootfs/alpine"))
        .canonicalize()
        .unwrap();
    symlink(&base, root.join("base rootfs")).unwrap();
    fs::write(
        root.join("crabber.toml"),
        "name = 'global-config'\nroot_filesystem = 'base rootfs'\ncommand = '/bin/sh'\n\
         args = ['-c', 'echo \"$MESSAGE\"']\n[environment_variables]\nMESSAGE = 'global config'\n",
    )
    .unwrap();
    assert_eq!(
        success(crabber(root).arg("run").output().unwrap()),
        "global config\n"
    );
    fs::write(
        root.join("Dockerfile"),
        r#"FROM "base rootfs"
ENV MESSAGE two words
RUN ["/bin/sh", "-c", "echo \"$MESSAGE\" > /tmp/built"]
RUN test -f /tmp/built
CMD ["/bin/sh", "-ec", "test -c /dev/null; echo discarded > /dev/null; cat /tmp/built; test ! -e /tmp/changed; touch /tmp/changed"]
"#,
    )
    .unwrap();
    let build = || {
        crabber(root)
            .args(["build", "-o", "fixture.tar"])
            .output()
            .unwrap()
    };
    let built = build();
    let progress = String::from_utf8_lossy(&built.stderr);
    assert!(progress.contains("[2/6] ENV MESSAGE") && progress.contains("[5/6] CMD"));
    assert_eq!(success(built), "fixture.tar\n");
    assert!(!base.join("tmp/built").exists());
    let run = |args: &[&str]| {
        crabber(root)
            .args(["run", "fixture.tar"])
            .args(args)
            .output()
            .unwrap()
    };
    for _ in 0..2 {
        assert_eq!(success(run(&[])), "two words\n");
    }
    assert_eq!(
        success(run(&[
            "/bin/sh",
            "-c",
            "echo \"$MESSAGE|$1\"",
            "sh",
            "override"
        ])),
        "two words|override\n"
    );
    assert_eq!(run(&["/bin/sh", "-c", "exit 7"]).status.code(), Some(7));

    let host_file = root.join("host-data");
    fs::write(&host_file, "mounted from host\n").unwrap();
    let mount = format!("{}:/tmp/host-data:ro", host_file.display());
    assert_eq!(
        success(
            crabber(root)
                .args(["--mount", &mount, "run", "fixture.tar"])
                .args(["/bin/sh", "-ec", "test -r /proc/1/stat; cat /tmp/host-data"])
                .output()
                .unwrap()
        ),
        "mounted from host\n"
    );

    let saved = fs::read(root.join("fixture.tar")).unwrap();
    fs::write(
        root.join("Dockerfile"),
        "FROM \"base rootfs\"\nRUN exit 9\n",
    )
    .unwrap();
    assert!(!build().status.success());
    assert_eq!(fs::read(root.join("fixture.tar")).unwrap(), saved);
}
