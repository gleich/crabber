.DEFAULT_GOAL := help
.NOTPARALLEL:

VM_NAME ?= crabber
UBUNTU_VERSION ?= 24.04
VM_CPUS ?= 2
VM_MEMORY ?= 4G
VM_DISK ?= 25G
RUST_TOOLCHAIN ?= stable
MULTIPASS ?=

export VM_NAME UBUNTU_VERSION VM_CPUS VM_MEMORY VM_DISK RUST_TOOLCHAIN MULTIPASS

.PHONY: help setup start stop cleanup shell sync

help:
	@printf '%s\n' \
		'make setup   Create/start Ubuntu, install Rust and tools, and copy the project' \
		'make start   Start an existing VM and refresh its project copy' \
		'make shell   Start, refresh the project, and open a shell in ~/crabber' \
		'make sync    Refresh the project copy in a running VM' \
		'make stop    Stop the VM' \
		'make cleanup Permanently delete this VM and its disk' \
		'' \
		'Edit files on the host. Sync replaces the VM checkout, except .git and target.' \
		'WSL uses Windows Multipass through multipass.exe.'

setup start stop cleanup shell sync:
	@bash scripts/vm.sh $@
