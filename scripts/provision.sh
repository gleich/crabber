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

alpine_version=3.24.4
alpine_rootfs="$HOME/rootfs/alpine"
if [[ ! -e "$alpine_rootfs/bin/sh" ]]; then
	arch=$(uname -m)
	case "$arch" in
	aarch64) alpine_sha256=4b14c18f7e90a063b61462ea1462a5732c154bf6adad594974fe6487cd98a8de ;;
	x86_64) alpine_sha256=cdaa38cb8de3537967ee5b6c9b6cd00cc962da2b018e6eea48696bb274923012 ;;
	*)
		echo "No Alpine rootfs available for $arch" >&2
		exit 1
		;;
	esac
	alpine_tarball=$(mktemp)
	curl --proto '=https' --tlsv1.2 -fsSL -o "$alpine_tarball" \
		"https://dl-cdn.alpinelinux.org/alpine/v${alpine_version%.*}/releases/$arch/alpine-minirootfs-$alpine_version-$arch.tar.gz"
	echo "$alpine_sha256  $alpine_tarball" | sha256sum -c --quiet
	mkdir -p "$alpine_rootfs"
	tar -xzf "$alpine_tarball" -C "$alpine_rootfs"
	rm -f "$alpine_tarball"
fi

echo 'kernel.apparmor_restrict_unprivileged_userns = 0' |
	sudo tee /etc/sysctl.d/60-crabber-userns.conf >/dev/null
sudo sysctl -q -p /etc/sysctl.d/60-crabber-userns.conf

# crabber creates container cgroups at the cgroup root, so the VM user needs to own it.
# the ubuntu user already has passwordless sudo, so this grants nothing it couldn't already do.
sudo tee /etc/systemd/system/crabber-cgroup.service >/dev/null <<EOF
[Unit]
Description=Let $(id -un) create crabber container cgroups

[Service]
Type=oneshot
ExecStart=chown $(id -un) /sys/fs/cgroup /sys/fs/cgroup/cgroup.procs
ExecStart=chmod u+w /sys/fs/cgroup

[Install]
WantedBy=multi-user.target
EOF
sudo systemctl daemon-reload
sudo systemctl enable --now crabber-cgroup.service

sudo unshare --mount --pid --fork --mount-proc sh -c 'test "$$" -eq 1'
unshare --user --map-root-user true
check_cgroup=/sys/fs/cgroup/crabber-setup-check
mkdir -p "$check_cgroup"
sh -c "echo \$\$ >$check_cgroup/cgroup.procs"
controllers=$(cat "$check_cgroup/cgroup.controllers")
rmdir "$check_cgroup"
for controller in cpu memory pids; do
	if [[ " $controllers " != *" $controller "* ]]; then
		echo "the $controller cgroup controller is not available" >&2
		exit 1
	fi
done
touch "$HOME/.crabber-ready"
