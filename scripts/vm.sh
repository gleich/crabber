#!/usr/bin/env bash
set -euo pipefail

project_dir=$(pwd -P)
guest_dir=/home/ubuntu/crabber
guest_pull_archive=/home/ubuntu/.crabber-pull.tar.gz
multipass=${MULTIPASS:-}

if [[ ! "$VM_NAME" =~ ^[a-zA-Z]([a-zA-Z0-9-]*[a-zA-Z0-9])?$ ]]; then
	echo 'VM_NAME must start with a letter, end with a letter or digit, and contain only letters, digits, and hyphens.' >&2
	exit 1
fi

if [[ -z "$multipass" ]]; then
	if [[ -n "${WSL_DISTRO_NAME:-}" || -n "${WSL_INTEROP:-}" ]]; then
		multipass=$(command -v multipass.exe || true)
		if [[ -z "$multipass" && -x '/mnt/c/Program Files/Multipass/bin/multipass.exe' ]]; then
			multipass='/mnt/c/Program Files/Multipass/bin/multipass.exe'
		fi
	else
		multipass=$(command -v multipass || true)
	fi
fi

if [[ -z "$multipass" ]] || ! command -v "$multipass" >/dev/null 2>&1; then
	echo 'Multipass was not found. On WSL, install it on Windows and enable WSL interop.' >&2
	echo 'For a custom install, use make MULTIPASS="/path/to/multipass" setup.' >&2
	exit 1
fi

instances=$("$multipass" list)
state=$(printf '%s\n' "$instances" | awk -v name="$VM_NAME" '$1 == name { print $2 }')

guest_exec() {
	"$multipass" exec "$VM_NAME" --no-map-working-directory -- "$@"
}

require_vm() {
	if [[ -z "$state" ]]; then
		echo "VM '$VM_NAME' does not exist. Run make setup first." >&2
		exit 1
	fi
	if [[ "$state" == Deleted || "$state" == DELETED ]]; then
		echo "VM '$VM_NAME' is deleted. Run make cleanup, then make setup." >&2
		exit 1
	fi
}

require_running() {
	require_vm
	if [[ "$state" != Running ]]; then
		echo 'The VM is not running. Run make start first.' >&2
		exit 1
	fi
}

start_vm() {
	require_vm
	"$multipass" start "$VM_NAME"
	if ! guest_exec test -f /home/ubuntu/.crabber-ready; then
		echo 'VM setup is incomplete. Run make setup.' >&2
		exit 1
	fi
}

sync_project() {
	echo "Copying the host project to $VM_NAME:$guest_dir"
	COPYFILE_DISABLE=1 tar --no-xattrs -C "$project_dir" \
		--exclude='./.git' --exclude='./target' --exclude='.DS_Store' -czf - . |
		"$multipass" transfer - "$VM_NAME:/home/ubuntu/.crabber-project.tar.gz"

	guest_exec bash -s <<'SCRIPT'
set -euo pipefail
staging_dir=$(mktemp -d)
trap 'rm -rf "$staging_dir"; rm -f /home/ubuntu/.crabber-project.tar.gz' EXIT
tar --no-same-owner -xzf /home/ubuntu/.crabber-project.tar.gz -C "$staging_dir"
mkdir -p /home/ubuntu/crabber
rsync -a --delete --exclude='/.git' --exclude='/target' "$staging_dir/" /home/ubuntu/crabber/
SCRIPT
}

autosync_project() {
	marker=$(mktemp)
	next_marker=$(mktemp)
	trap 'rm -f "$marker" "$next_marker"' EXIT

	sync_project
	echo 'Watching for changes. Press Ctrl-C to stop.'
	while sleep 1; do
		touch "$next_marker"
		changed=$(find "$project_dir" \
			\( -path "$project_dir/.git" -o -path "$project_dir/target" -o -name .DS_Store \) -prune \
			-o -newer "$marker" -print -quit)
		if [[ -n "$changed" ]]; then
			bash "$0" sync || echo 'Sync failed. Retrying on the next change.' >&2
		fi
		mv "$next_marker" "$marker"
	done
}

pull_project() {
	local_changes=$(git -C "$project_dir" status --porcelain)
	if [[ -n "$local_changes" ]]; then
		echo 'The local git working tree has uncommitted changes. Commit or stash them before running make pull.' >&2
		exit 1
	fi

	if ! command -v rsync >/dev/null 2>&1; then
		echo 'rsync was not found on the host. Install it to use make pull.' >&2
		exit 1
	fi

	echo "Copying $VM_NAME:$guest_dir to the host project"
	pull_staging_dir=$(mktemp -d)
	trap 'rm -rf "$pull_staging_dir"; guest_exec rm -f "$guest_pull_archive"' EXIT

	guest_exec tar -C "$guest_dir" --exclude='./.git' --exclude='./target' -czf "$guest_pull_archive" .
	"$multipass" transfer "$VM_NAME:$guest_pull_archive" - |
		tar --no-same-owner -xzf - -C "$pull_staging_dir"

	rsync -a --delete --exclude='/.git' --exclude='/target' --exclude='.DS_Store' \
		"$pull_staging_dir/" "$project_dir/"
}

case "$1" in
setup)
	if [[ -z "$state" ]]; then
		"$multipass" launch "$UBUNTU_VERSION" --name "$VM_NAME" \
			--cpus "$VM_CPUS" --memory "$VM_MEMORY" --disk "$VM_DISK"
	else
		require_vm
		"$multipass" start "$VM_NAME"
	fi
	guest_exec sudo cloud-init status --wait
	guest_exec bash -s -- "$RUST_TOOLCHAIN" <scripts/provision.sh
	sync_project
	echo 'Setup complete. Run make shell to work in Ubuntu.'
	;;
start)
	start_vm
	sync_project
	echo 'VM started. Run make shell to work in Ubuntu.'
	;;
shell)
	start_vm
	sync_project
	exec "$multipass" exec "$VM_NAME" --working-directory "$guest_dir" -- bash -il
	;;
sync)
	require_running
	sync_project
	;;
autosync)
	require_running
	autosync_project
	;;
pull)
	require_running
	pull_project
	;;
stop)
	if [[ -n "$state" ]]; then
		require_vm
		"$multipass" stop "$VM_NAME"
	fi
	;;
cleanup)
	if [[ -n "$state" ]]; then
		"$multipass" delete --purge "$VM_NAME"
	fi
	;;
esac
