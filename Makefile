# nactwin
#
#   make          build everything (release): host tools and guest code
#   make guest    build the code that runs inside the head unit (needs data/guest-sysroot)
#   make test     run all tests (guest libraries without FFI are tested on the host)
#   make check    formatting, lints and tests — the gate before a merge
#   make images   build the emulator disk images (Linux; on Windows via WSL, see docs/emulator.md);
#                 FRESH_PERSIST=1 also resets the writable partitions
#   make run      boot the emulator
#   make clean    remove build output
#
# Machine-specific settings (toolchain, cache and temp paths) go in an untracked local.mk.

-include local.mk

CARGO ?= cargo
# the emulator scripts need Linux: on Windows they run in WSL
ifeq ($(OS),Windows_NT)
WSL ?= wsl -d Fedora --
endif
FRESH_PERSIST ?= 0

.PHONY: all build guest test lint check images run clean

all: build guest

build:
	$(CARGO) build --release --workspace

guest:
	cd guest && $(CARGO) build --release

test:
	$(CARGO) test --release --workspace
	cd guest && $(CARGO) test --release -p blit --target host-tuple

lint:
	$(CARGO) fmt --all --check
	$(CARGO) clippy --release --workspace --all-targets -- -D warnings
	cd guest && $(CARGO) fmt --all --check
	cd guest && $(CARGO) clippy --release --workspace -- -D warnings
	cd guest && $(CARGO) clippy --release -p blit --all-targets --target host-tuple -- -D warnings

check: lint test

images: build
	$(WSL) env FRESH_PERSIST=$(FRESH_PERSIST) bash emu/mkimage.sh

run:
	$(WSL) bash emu/run.sh

clean:
	$(CARGO) clean
