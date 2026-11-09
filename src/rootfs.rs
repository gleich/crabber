use std::{
    env, fs,
    io::{self, Write},
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use anyhow::{Context, Result, bail, ensure};
use clap::Parser;

const APPLETS: &[&str] = &[
    "sh", "echo", "cat", "ls", "pwd", "id", "hostname", "env", "true", "false", "sleep", "ps",
    "mkdir", "rmdir", "touch", "rm", "mount", "umount",
];

#[derive(Parser)]
#[command(
    name = "prepare-rootfs",
    about = "Prepare a small BusyBox root filesystem and its TOML configuration"
)]
struct Args {
    /// New directory to create; defaults to the user's local data directory.
    destination: Option<PathBuf>,

    /// Executable from Ubuntu's busybox-static package.
    #[arg(long, default_value = "/bin/busybox")]
    busybox: PathBuf,
}

pub fn run() -> Result<()> {
    let args = Args::parse();
    let busybox = args
        .busybox
        .canonicalize()
        .context("BusyBox not found; install busybox-static or use --busybox PATH")?;
    check_busybox(&busybox)?;
    let destination = match args.destination {
        Some(path) => path,
        None => default_destination()?,
    };
    ensure!(
        !destination.as_os_str().is_empty(),
        "destination must not be empty"
    );
    toml_path(&destination)?;
    require_new_path(&destination)?;

    let absolute = std::path::absolute(&destination)?;
    let name = absolute
        .file_name()
        .context("choose a new directory name")?;
    let parent = absolute.parent().context("destination has no parent")?;
    fs::create_dir_all(parent).context("creating the parent directory")?;
    let root = parent.canonicalize()?.join(name);
    let mount = root.with_file_name(format!("{}-mount", name.to_string_lossy()));
    let config = root.with_file_name(format!("{}.toml", name.to_string_lossy()));
    for path in [&root, &mount, &config] {
        require_new_path(path)?;
    }
    let contents = format!(
        "root_filesystem = {}\ncontainer_path = {}\n",
        toml_path(&root)?,
        toml_path(&mount)?,
    );

    // create_dir and create_new fail if a path appears after the checks above.
    fs::create_dir(&root).context("creating the root filesystem directory")?;
    let mut mount_created = false;
    let mut config_created = false;
    let result = (|| -> Result<()> {
        populate(&root, &busybox)?;
        fs::create_dir(&mount).context("creating the mount directory")?;
        mount_created = true;
        set_mode(&mount, 0o700)?;
        let mut file = fs::File::create_new(&config).context("creating the configuration file")?;
        config_created = true;
        file.write_all(contents.as_bytes())?;
        Ok(())
    })();

    // On an ordinary error, remove only paths created by this invocation.
    if result.is_err() {
        if config_created {
            report_cleanup(fs::remove_file(&config), &config);
        }
        if mount_created {
            report_cleanup(fs::remove_dir(&mount), &mount);
        }
        report_cleanup(fs::remove_dir_all(&root), &root);
    }
    result?;
    println!("Root filesystem: {}", root.display());
    println!("Mount directory: {}", mount.display());
    println!("Configuration: {}", config.display());
    Ok(())
}

fn default_destination() -> Result<PathBuf> {
    let data = env::var_os("XDG_DATA_HOME").filter(|value| !value.is_empty());
    let data = match data {
        Some(path) => PathBuf::from(path),
        None => PathBuf::from(env::var_os("HOME").context("HOME is unset; supply a destination")?)
            .join(".local/share"),
    };
    Ok(data.join("crabber/rootfs/checkpoint"))
}

fn require_new_path(path: &Path) -> Result<()> {
    // symlink_metadata also detects dangling symlinks.
    match fs::symlink_metadata(path) {
        Ok(_) => bail!("path already exists: {}", path.display()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("checking {}", path.display())),
    }
}

fn command_output(command: &mut Command) -> Result<String> {
    let output = command
        .output()
        .with_context(|| format!("running {command:?}"))?;
    ensure!(
        output.status.success(),
        "{command:?} failed: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(String::from_utf8(output.stdout)?)
}

fn check_busybox(busybox: &Path) -> Result<()> {
    ensure!(
        busybox.is_file(),
        "BusyBox not found; install busybox-static or use --busybox PATH"
    );
    let headers = command_output(
        Command::new("readelf")
            .env("LC_ALL", "C")
            .arg("-l")
            .arg(busybox),
    )
    .context("checking BusyBox; install binutils for readelf")?;
    let libraries = command_output(
        Command::new("readelf")
            .env("LC_ALL", "C")
            .arg("-d")
            .arg(busybox),
    )?;
    ensure!(
        !headers.contains("INTERP") && !libraries.contains("NEEDED"),
        "BusyBox must be statically linked; use the busybox-static package"
    );
    let available = command_output(Command::new(busybox).arg("--list"))?;
    for applet in APPLETS {
        ensure!(
            available.lines().any(|line| line == *applet),
            "BusyBox is missing {applet}"
        );
    }
    Ok(())
}

fn populate(root: &Path, busybox: &Path) -> Result<()> {
    set_mode(root, 0o755)?;
    for directory in ["bin", "etc", "dev", "proc", "sys", "run", "root", "tmp"] {
        fs::create_dir(root.join(directory))?;
        set_mode(&root.join(directory), 0o755)?;
    }
    set_mode(&root.join("root"), 0o700)?;
    set_mode(&root.join("tmp"), 0o1777)?;
    let binary = root.join("bin/busybox");
    fs::copy(busybox, &binary).context("copying BusyBox")?;
    set_mode(&binary, 0o755)?;
    for applet in APPLETS {
        symlink("busybox", root.join("bin").join(applet))?;
    }
    fs::write(root.join("etc/passwd"), "root:x:0:0:root:/root:/bin/sh\n")?;
    fs::write(root.join("etc/group"), "root:x:0:\n")?;
    let checksum =
        command_output(Command::new("sha256sum").stdin(Stdio::from(fs::File::open(binary)?)))?;
    let checksum = checksum
        .split_whitespace()
        .next()
        .context("missing BusyBox checksum")?;
    fs::write(
        root.join(".crabber-rootfs-info"),
        format!(
            "format=1\narchitecture={}\nbusybox_sha256={checksum}\n",
            env::consts::ARCH
        ),
    )?;
    for file in ["etc/passwd", "etc/group", ".crabber-rootfs-info"] {
        set_mode(&root.join(file), 0o644)?;
    }
    Ok(())
}

fn set_mode(path: &Path, mode: u32) -> Result<()> {
    fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    Ok(())
}

fn toml_path(path: &Path) -> Result<String> {
    let text = path.to_str().context("paths must be valid UTF-8")?;
    ensure!(
        !text.chars().any(char::is_control),
        "paths must not contain control characters"
    );
    Ok(format!(
        "\"{}\"",
        text.replace('\\', "\\\\").replace('"', "\\\"")
    ))
}

fn report_cleanup(result: io::Result<()>, path: &Path) {
    if let Err(error) = result {
        eprintln!("Could not clean up {}: {error}", path.display());
    }
}
