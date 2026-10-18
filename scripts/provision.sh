#!/usr/bin/env bash
set -euo pipefail

rust_toolchain=${1:-stable}
rm -f "$HOME/.crabber-ready"

sudo apt-get update
sudo env DEBIAN_FRONTEND=noninteractive apt-get install -y \
    build-essential ca-certificates curl git iproute2 libssl-dev \
    pkg-config rsync strace util-linux

if [[ ! -x "$HOME/.cargo/bin/rustup" ]]; then
    installer=$(mktemp)
    trap 'rm -f "$installer"' EXIT
    curl --proto '=https' --tlsv1.2 -fsSL https://sh.rustup.rs -o "$installer"
    sh "$installer" -y --profile minimal --default-toolchain none
fi

"$HOME/.cargo/bin/rustup" toolchain install "$rust_toolchain" \
    --profile minimal --component rustfmt --component clippy
"$HOME/.cargo/bin/rustup" default "$rust_toolchain"
"$HOME/.cargo/bin/rustc" --version

sudo unshare --mount --pid --fork --mount-proc sh -c 'test "$$" -eq 1'
touch "$HOME/.crabber-ready"
