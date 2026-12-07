# crabber

Team members:

- Matt Gleich
- Nolan Byer
- Jinhan Lin

## Setup

To run this project please make sure that you have [multipass](https://canonical.com/multipass) installed on your system. This is used to launch the Ubuntu VM used for development. Once you have it installed run the following commands:

1. `make setup` (installs the VM on you machine)
2. `make start` (runs the VM and copies the current directory to the machine)
3. `make shell` (connects you to a shell running the program)
4. `cargo run` (the VM comes with the rust toolchains installed so you can just run cargo run to run the project)
5. `make sync` (syncs changes from the host files here in this directory over to the VM)
6. `make autosync` (same as `make sync`, but keeps running in a separate terminal and syncs every time a file changes. Press Ctrl-C to stop it)
7. `make pull` (pulls changes made inside the VM back to the host files in this directory. This replaces the host copy, so it refuses to run if the local git working tree has any uncommitted changes)
8. `make stop` (stops the VM for when you're done with development)
9. `make cleanup` (deletes the VM for when you're done with this project)

## List running containers

Start a container with `cargo run`. In a second terminal in the same Ubuntu VM,
run `cargo run -- ps` from the project directory, or `~/crabber/target/debug/crabber ps`
from anywhere. The list shows your running containers with their ID, hostname,
VM PID, and command. A shell waiting for input stays on the list until it exits.

## Checkpoint root filesystem

Inside Ubuntu, follow the [root filesystem setup guide](docs/Rootfs.md), then run:

```sh
cargo run --bin prepare-rootfs
cargo test --test prepare_rootfs -- --include-ignored
```

The Rust utility prepares `/bin/sh`, `/bin/echo`, and basic utilities, and saves
a matching TOML configuration. Its Rust integration tests work before the
configuration and container feature branches are integrated.
