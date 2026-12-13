macro_rules! linux_only {
    ($($item:item)*) => { $(#[cfg(target_os = "linux")] $item)* };
}

linux_only! {
    mod cli;
    mod config;
    mod container;
    mod handshake;
    mod record;

    fn main() -> anyhow::Result<()> {
        cli::run()
    }
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("crabber can only run on Linux");
    std::process::exit(1);
}
