#[cfg(target_os = "linux")]
#[path = "../rootfs.rs"]
mod rootfs;

fn main() -> std::process::ExitCode {
    #[cfg(target_os = "linux")]
    match rootfs::run() {
        Ok(()) => return std::process::ExitCode::SUCCESS,
        Err(error) => eprintln!("prepare-rootfs: {error:#}"),
    }

    #[cfg(not(target_os = "linux"))]
    eprintln!("Run prepare-rootfs inside Ubuntu (VM or WSL).");

    std::process::ExitCode::FAILURE
}
