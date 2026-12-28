# nac-coding
#
#   make          the complete program, with the one for the unit embedded; prints its path
#   make test     run all tests
#   make check    formatting, lints and tests
#   make clean    remove the program and what cargo built for this workspace
#
# It takes Rust with the target armv7-unknown-linux-musleabi, and GNU make. Machine-specific settings
# (toolchain, cache and temp paths) may go in the repository's untracked local.mk, as for the
# emulator.

.DEFAULT_GOAL := all

-include ../local.mk

CARGO ?= cargo
TARGET_DIR := $(or $(CARGO_TARGET_DIR),../target)
EXE := $(if $(filter Windows_NT,$(OS)),.exe,)
AGENT_TARGET := armv7-unknown-linux-musleabi
AGENT := $(abspath $(TARGET_DIR))/$(AGENT_TARGET)/release/nac-coding-agent
# Not target/release/, where a plain cargo build puts a program without the agent.
PROGRAM := $(TARGET_DIR)/dist/nac-coding$(EXE)

.PHONY: all agent test lint check clean

all: export NAC_CODING_AGENT := $(AGENT)
all: agent
	$(CARGO) build --release --locked -p nac-coding
	mkdir -p $(TARGET_DIR)/dist
	cp $(TARGET_DIR)/release/nac-coding$(EXE) $(PROGRAM)
	@echo "Ready: $(abspath $(PROGRAM))"

agent:
	$(CARGO) build --release --locked -p nac-coding-agent --target $(AGENT_TARGET)

test:
	$(CARGO) test --release --locked --workspace

lint:
	$(CARGO) fmt --all --check
	$(CARGO) clippy --release --locked --workspace --all-targets -- -D warnings
	$(CARGO) clippy --release --locked -p nac-coding-agent --target $(AGENT_TARGET) -- -D warnings

check: lint test

clean:
	$(CARGO) clean -p nac-coding -p nac-coding-agent -p nac-coding-link
	$(CARGO) clean -p nac-coding-agent --target $(AGENT_TARGET)
	rm -f $(PROGRAM)
