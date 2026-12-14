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
4. `cargo run -- run` (start a container using `crabber.toml` inside the VM)
5. `make sync` (syncs changes from the host files here in this directory over to the VM)
6. `make autosync` (same as `make sync`, but keeps running in a separate terminal and syncs every time a file changes. Press Ctrl-C to stop it)
7. `make pull` (pulls changes made inside the VM back to the host files in this directory. This replaces the host copy, so it refuses to run if the local git working tree has any uncommitted changes)
8. `make stop` (stops the VM for when you're done with development)
9. `make cleanup` (deletes the VM for when you're done with this project)

## List running containers

Start a container with `cargo run -- run`. In a second terminal in the same Ubuntu VM,
run `cargo run -- ps` from the project directory, or `~/crabber/target/debug/crabber ps`
from anywhere. The list shows your running containers with their ID, hostname,
VM PID, and command. A shell waiting for input stays on the list until it exits.

## Monitor resource usage

Leave the container shell open. From the project directory in a second VM terminal,
run one of these commands:

```sh
cargo run -- stats                  # refresh every second, including new containers
cargo run -- stats --interval 2     # refresh every two seconds
cargo run -- stats --no-stream      # print one snapshot and exit
cargo run -- stats crabber          # follow the default shell by name until it exits
```

Use the full ID from `crabber ps` if several containers share a name. Ctrl-C in
the monitor stops only the monitor. To see the task count change, run `sleep 10`
inside the shell while watching the table.

- **CPU** measures usage since the last refresh. One fully busy core is 100%.
  **AVG** averages up to five intervals, weighted by elapsed time. Both show
  `--` until the second reading. A single snapshot samples twice, 250 ms apart.
- **MEMORY / LIMIT** uses the container's own cgroup v2 counters when available
  (`SOURCE` is `cgroup`). A limit of `max` means no cap on that cgroup.
  Without a dedicated cgroup, `proc` sums resident memory for visible processes
  in the container's PID namespace. Shared pages can count more than once.
  The limit is shown as `--` when unavailable.
- **PIDS** counts tasks, including threads and commands started with `crabber exec`.
  **UPTIME** measures time since the container's first process started.

## Checkpoint root filesystem

Inside Ubuntu, follow the [root filesystem setup guide](docs/Rootfs.md), then run:

```sh
cargo run --bin prepare-rootfs
cargo test --test prepare_rootfs -- --include-ignored
```

The Rust utility prepares `/bin/sh`, `/bin/echo`, and basic utilities, and saves
a matching TOML configuration. Its Rust integration tests work before the
configuration and container feature branches are integrated.
