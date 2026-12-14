macro_rules! linux_only {
    ($($item:item)*) => { $(#[cfg(target_os = "linux")] $item)* };
}

linux_only! {
    mod cli;
    mod config;
    mod container;
    mod handshake;
    mod image;
    mod recipe;
    mod record;
    mod stats;

    fn main() -> anyhow::Result<std::process::ExitCode> {
        cli::run()
    }
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("crabber can only run on Linux");
    std::process::exit(1);
}
