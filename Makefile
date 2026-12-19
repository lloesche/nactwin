# nactwin
#
#   make          the nactwin app, ready to run: target/dist/nactwin.exe with the emulator's
#                 runtime embedded (kernel, guest code, client graphics, QEMU)
#   make code     build the host tools and guest code only (release)
#   make guest    build the code that runs inside the head unit (needs data/guest-sysroot)
#   make guest-x86 build the x86-64 static guest init for the user-mode VM
#   make bench    fetch/build CoreMark v1.02 and build nac-bench for the guest, printing its path
#   make test     run all tests (guest libraries without FFI are tested on the host)
#   make check    formatting, lints and tests — the gate before a merge
#   make kernel   build the emulator's ARM guest kernel (on Windows in WSL)
#   make kernel-x86 build the user-mode VM's x86-64 guest kernel and uapi headers (on Windows in WSL)
#   make qemu-arm-test build qemu-arm and run the ARM and native ioctl probes
#   make qemu-arm build the patched static-pie qemu-arm interpreter (on Windows in WSL)
#   make run             boot the emulator (settings below, see docs/emulator.md)
#   make check-lifecycle headless end-to-end check from factory loading through HMI hold
#   make runtime         assemble the folder the nactwin app starts machines from
#   make dist            the nactwin app as one portable executable, runtime embedded
#   make radio-data      refresh the bundled transmitter catalogue, attribution and stream table
#   make clean           remove build output
#
# Machine-specific settings (toolchain, cache and temp paths, emulator files) go in an untracked
# local.mk. The emulator targets (run, runtime, dist) use POSIX shell commands (mkdir -p, cp, rm):
# on Windows, run make from a POSIX shell such as MSYS2's.

-include local.mk

CARGO ?= cargo
TARGET_DIR := $(or $(CARGO_TARGET_DIR),target)
EXE := $(if $(filter Windows_NT,$(OS)),.exe,)

# Bundled radio data (crates/nac-broadcast/data/): CC BY-SA 4.0 transmitter catalogue + attribution,
# and prefetched factual stream URLs from radio-browser.info (public domain).
RADIO_DATA_DIR := crates/nac-broadcast/data
RADIO_TRANSMITTERS := $(RADIO_DATA_DIR)/transmitters/transmitters.tsv
RADIO_ATTRIBUTION := $(RADIO_DATA_DIR)/transmitters/ATTRIBUTION.md
RADIO_STREAMS := $(RADIO_DATA_DIR)/streams.tsv

# Guest code: no_std libraries for the firmware's userland (the guest workspace's default
# target), and the static binaries: nac-init, the init of the emulator's initramfs, the emulated
# components' daemons, nac-vucd (the vehicle controller), nac-lvdsd (the touchscreen's LVDS
# back-channel), nac-gnssd (the GNSS receiver), nac-diranad (the Dirana3: AM/FM tuners and audio
# DSP) and nac-csrd (the Bluetooth and Wi-Fi chip's link and lines), with the library they share,
# nac-vlow-test, the low-voltage detector's test, nac-gpio-test, the GPIOs' smoke test, and
# nac-bench, the self-contained CPU/memory/system benchmark.
GUEST_DAEMON_TARGET := armv7-unknown-linux-musleabi
GUEST_INIT_TARGET := x86_64-unknown-linux-musl
GUEST_STATIC_CRATES := nac-vucd nac-lvdsd nac-gnssd nac-diranad nac-csrd guest-daemon \
  nac-vlow-test nac-gpio-test nac-bench
GUEST_STATIC := $(addprefix -p ,$(GUEST_STATIC_CRATES))
GUEST_LIBRARIES := --workspace --exclude nac-init $(addprefix --exclude ,$(GUEST_STATIC_CRATES))
GUEST_INIT := $(TARGET_DIR)/$(GUEST_INIT_TARGET)/release/nac-init
VUCD := $(TARGET_DIR)/$(GUEST_DAEMON_TARGET)/release/nac-vucd
LVDSD := $(TARGET_DIR)/$(GUEST_DAEMON_TARGET)/release/nac-lvdsd
GNSSD := $(TARGET_DIR)/$(GUEST_DAEMON_TARGET)/release/nac-gnssd
DIRANAD := $(TARGET_DIR)/$(GUEST_DAEMON_TARGET)/release/nac-diranad
CSRD := $(TARGET_DIR)/$(GUEST_DAEMON_TARGET)/release/nac-csrd
# Where the emulation overlay runs it (nac-image's boot::CSR_DAEMON_PATH).
CSRD_GUEST := /usr/lib/nac-emu/csrd
BENCH_COREMARK_DIR ?= data/bench/coremark
BENCH_BIN := $(TARGET_DIR)/$(GUEST_DAEMON_TARGET)/release/nac-bench
ifneq ($(wildcard $(BENCH_COREMARK_DIR)/libcoremark.a),)
export NAC_BENCH_COREMARK_DIR := $(abspath $(BENCH_COREMARK_DIR))
endif
SW_OUTPUT := $(TARGET_DIR)/armv7-unknown-linux-gnueabi/release/libwlxs_sw_output.so

# The emulated GPU (guest/crates/soft-gpu): its EGL library, and Mesa, built by
# guest/crates/soft-gpu/mesa/build.sh into SOFT_GPU_PAYLOAD (a tree of guest files). Both are
# installed only together: without Mesa, the firmware keeps Vivante's EGL.
SOFT_GPU := $(TARGET_DIR)/armv7-unknown-linux-gnueabi/release/libegl.so
SOFT_GPU_PAYLOAD ?= data/soft-gpu/payload
# The EGL library links against Mesa's (see guest/crates/soft-gpu/build.rs).
export SOFT_GPU_MESA_DIR := $(abspath $(SOFT_GPU_PAYLOAD))/usr/lib/soft-gpu
SOFT_GPU_MESA := $(wildcard $(SOFT_GPU_PAYLOAD)/usr/lib/*.so* $(SOFT_GPU_PAYLOAD)/usr/lib/soft-gpu/*)
SOFT_GPU_ARGS := $(if $(SOFT_GPU_MESA),--payload /usr/lib/libEGL.so.1=$(SOFT_GPU) \
  $(foreach f,$(SOFT_GPU_MESA),--payload $(patsubst $(SOFT_GPU_PAYLOAD)%,%,$(f))=$(f)))

# make kernel: the guest kernel, built by emu/kernel/build.sh (the pinned release, the patches of
# emu/kernel/series, nac-virt.config) in KERNEL_WORK and copied to KERNEL, and the guest's module
# files (the kernel's module index, the module sets of emu/kernel/modules) as a tree of guest
# files in KERNEL_MODULES, which make run and make runtime install. The build needs a
# case-sensitive filesystem: on Windows it runs in WSL (distribution KERNEL_WSL, or the default
# one), with KERNEL_WORK relative to the WSL home.
KERNEL ?= data/kernel/zImage
KERNEL_MODULES ?= data/kernel/modules
KERNEL_X86 ?= data/kernel/bzImage
KERNEL_X86_MODULES ?= data/kernel/modules-x86
QEMU_ARM ?= data/qemu-arm/qemu-arm
KERNEL_WSL ?=
ifeq ($(OS),Windows_NT)
KERNEL_WORK ?= nactwin/kernel-build
KERNEL_X86_WORK ?= nactwin/kernel-x86-build
KERNEL_X86_HEADERS ?= nactwin/kernel-x86-headers
QEMU_ARM_WORK ?= nactwin/qemu-arm-build
# MSYS's shells would rewrite the WSL paths passed to wsl.exe as Windows ones.
WSL := MSYS_NO_PATHCONV=1 MSYS2_ARG_CONV_EXCL='*' wsl $(if $(KERNEL_WSL),-d $(KERNEL_WSL))
wsl_path = "$$($(WSL) --exec wslpath -u '$(subst ','\'',$(abspath $(1)))')"
KERNEL_BUILD = $(WSL) --cd '~' --exec sh $(call wsl_path,emu/kernel/build.sh) "$(KERNEL_WORK)" \
  $(call wsl_path,$(KERNEL)) $(call wsl_path,$(KERNEL_MODULES))
KERNEL_X86_BUILD = $(WSL) --cd '~' --exec sh $(call wsl_path,emu/kernel/build.sh) \
  --arch x86_64 --headers "$(KERNEL_X86_HEADERS)" "$(KERNEL_X86_WORK)" \
  $(call wsl_path,$(KERNEL_X86)) $(call wsl_path,$(KERNEL_X86_MODULES))
QEMU_ARM_BUILD = $(WSL) --cd '~' --exec sh $(call wsl_path,emu/qemu-arm/build.sh) \
  --headers "$(KERNEL_X86_HEADERS)" "$(QEMU_ARM_WORK)" $(call wsl_path,$(QEMU_ARM))
QEMU_ARM_TEST = $(WSL) --cd '~' --exec sh $(call wsl_path,emu/qemu-arm/tests/check.sh) \
  "$(QEMU_ARM_WORK)/qemu" $(call wsl_path,$(QEMU_ARM)) "$(KERNEL_X86_HEADERS)"
else
KERNEL_WORK ?= data/kernel-build
KERNEL_X86_WORK ?= data/kernel-x86-build
KERNEL_X86_HEADERS ?= data/kernel/headers-x86
QEMU_ARM_WORK ?= data/qemu-arm-build
KERNEL_BUILD = sh emu/kernel/build.sh "$(KERNEL_WORK)" "$(KERNEL)" "$(KERNEL_MODULES)"
KERNEL_X86_BUILD = sh emu/kernel/build.sh --arch x86_64 --headers "$(KERNEL_X86_HEADERS)" \
  "$(KERNEL_X86_WORK)" "$(KERNEL_X86)" "$(KERNEL_X86_MODULES)"
QEMU_ARM_BUILD = sh emu/qemu-arm/build.sh --headers "$(KERNEL_X86_HEADERS)" \
  "$(QEMU_ARM_WORK)" "$(QEMU_ARM)"
QEMU_ARM_TEST = sh emu/qemu-arm/tests/check.sh "$(QEMU_ARM_WORK)/qemu" "$(QEMU_ARM)" \
  "$(KERNEL_X86_HEADERS)"
endif

# make run: the guest kernel and its module tree (docs/emulator.md), the firmware's decrypted
# root filesystem image, the NAND image (created on first boot, the eMMC image emmc.img next to
# it), a map image (nac-unpack maps; with it the unit has maps), the rest of the firmware update:
# the test software's image (nac-unpack tsw), the update system seed (nac-unpack update-system),
# the update medium (nac-unpack medium; the update system installs the datastore and the
# packages from it when the unit doesn't have this firmware yet) and the persistence's resource
# package (nac-unpack resources; the factory installs it on a new unit), and how to run QEMU
# (--qemu <exe>).
NAC_KERNEL ?= $(KERNEL_X86)
NAC_KERNEL_MODULES ?= $(KERNEL_X86_MODULES)
NAC_QEMU_ARM ?= $(QEMU_ARM)
# Windows find.exe searches text. Walk the guest tree with make regardless of the host shell.
module_files = $(foreach path,$(wildcard $(1)/*),\
  $(if $(wildcard $(path)/.),$(call module_files,$(path)),$(path)))
# run and check-lifecycle use a prebuilt kernel, so its files are known at parse time.
KERNEL_MODULE_FILES := $(if $(NAC_KERNEL_MODULES),$(call module_files,$(NAC_KERNEL_MODULES)))
KERNEL_MODULE_ARGS := $(foreach f,$(KERNEL_MODULE_FILES),\
  --payload $(patsubst $(NAC_KERNEL_MODULES)%,%,$(f))=$(f))
NAC_ROOTFS ?= rootfs.fsn
NAC_NAND ?= tmp/nand.img
NAC_MAPS ?=
NAC_TSW ?= tsw.fsn
NAC_UPDATE_SYSTEM ?= update-system.tar
NAC_MEDIUM ?= medium.img
NAC_RESOURCES ?= ResourceInstallation.tar.gz
NAC_QEMU ?= --qemu qemu-system-x86_64
NAC_BOOT_ARGS ?=

# make check-lifecycle: headless end-to-end lifecycle check (factory loading, firmware update,
# production starts until the HMI stays up for NAC_CHECK_HOLD or NAC_CHECK_BUDGET is spent).
NAC_CHECK_OUT ?= tmp/lifecycle-check
NAC_CHECK_BUDGET ?= 45m
NAC_CHECK_HOLD ?= 15m
NAC_CHECK_ARGS ?=

# make runtime: the emulator's runtime for the nactwin app (its --runtime option): the x86-64 guest
# kernel (bzImage), nac-init, qemu-arm, nac-vucd, nac-lvdsd, nac-gnssd, nac-diranad, the guest
# files (payload/, by guest path) and, if NAC_QEMU_DIR names one, a QEMU build, copied as it is.
# It goes next to the release build's executable, which finds it there by itself, so a plain build
# of nactwin boots machines too.
RUNTIME_DIR ?= $(TARGET_DIR)/release/runtime
NAC_QEMU_DIR ?=
# ANGLE (BSD-3-Clause) provides libEGL.dll and libGLESv2.dll for Windows QEMU's egl-headless
# virglrenderer backend. When NAC_ANGLE_DIR is set (e.g. in local.mk, pointing to an MSYS2
# prefix with bin/libEGL.dll, bin/libGLESv2.dll and share/licenses/angleproject/), make runtime
# copies both DLLs and the entire share/licenses/angleproject/ directory (currently LICENSE, plus
# any third-party notices shipped alongside it) into the runtime's qemu/ folder.
NAC_ANGLE_DIR ?=

.PHONY: all code build guest guest-x86 bench test lint check kernel kernel-x86
.PHONY: qemu-arm qemu-arm-test run check-lifecycle runtime dist radio-data clean

all: dist

code: build guest guest-x86

build:
	$(CARGO) build --release --workspace

guest:
	cd guest && $(CARGO) build --release $(GUEST_LIBRARIES)
	cd guest && $(CARGO) build --release $(GUEST_STATIC) --target $(GUEST_DAEMON_TARGET)

guest-x86:
	cd guest && $(CARGO) build --release -p nac-init --target $(GUEST_INIT_TARGET)

bench: export NAC_BENCH_COREMARK_DIR := $(abspath $(BENCH_COREMARK_DIR))
bench:
	sh guest/crates/nac-bench/coremark/build.sh $(BENCH_COREMARK_DIR)
	cd guest && $(CARGO) build --release -p nac-bench --target $(GUEST_DAEMON_TARGET)
	@echo $(BENCH_BIN)

test:
	$(CARGO) test --release --workspace
	cd guest && $(CARGO) test --release -p blit -p nac-bench --target host-tuple

lint:
	$(CARGO) fmt --all --check
	$(CARGO) clippy --release --workspace --all-targets -- -D warnings
	# the app on its own: a workspace build unifies features and can hide one the app lacks
	$(CARGO) clippy --release -p nactwin -- -D warnings
	cd guest && $(CARGO) fmt --all --check
	cd guest && $(CARGO) clippy --release $(GUEST_LIBRARIES) -- -D warnings
	cd guest && $(CARGO) clippy --release $(GUEST_STATIC) --target $(GUEST_DAEMON_TARGET) -- -D warnings
	cd guest && $(CARGO) clippy --release -p nac-init --target $(GUEST_INIT_TARGET) -- -D warnings
	cd guest && $(CARGO) clippy --release -p blit -p nac-bench --all-targets --target host-tuple -- -D warnings

check: lint test

kernel:
	$(KERNEL_BUILD)

kernel-x86:
	$(KERNEL_X86_BUILD)

qemu-arm: kernel-x86
	$(QEMU_ARM_BUILD)

qemu-arm-test: qemu-arm
	$(QEMU_ARM_TEST)

# Shared firmware, daemon, payload, kernel module and QEMU flags passed to nac-boot and nac-check.
NAC_COMMON_ARGS = --kernel $(NAC_KERNEL) --init $(GUEST_INIT) --qemu-arm $(NAC_QEMU_ARM) \
  --rootfs $(NAC_ROOTFS) \
  $(if $(NAC_MAPS),--maps $(NAC_MAPS)) \
  --tsw $(NAC_TSW) --update-system $(NAC_UPDATE_SYSTEM) --medium $(NAC_MEDIUM) \
  --resources $(NAC_RESOURCES) \
  --payload /usr/lib/libwlxs-sw-output.so=$(SW_OUTPUT) --vucd $(VUCD) --lvdsd $(LVDSD) \
  --gnssd $(GNSSD) --diranad $(DIRANAD) --payload $(CSRD_GUEST)=$(CSRD) \
  $(SOFT_GPU_ARGS) $(KERNEL_MODULE_ARGS) $(NAC_QEMU)

run: build guest guest-x86
	$(TARGET_DIR)/release/nac-boot $(NAC_COMMON_ARGS) --nand $(NAC_NAND) --share . $(NAC_BOOT_ARGS)

check-lifecycle: build guest guest-x86
	$(TARGET_DIR)/release/nac-check $(NAC_COMMON_ARGS) \
	  --output $(NAC_CHECK_OUT) --budget $(NAC_CHECK_BUDGET) --hold $(NAC_CHECK_HOLD) \
	  $(NAC_CHECK_ARGS)

# The runtime's x86-64 kernel and qemu-arm are built here unless local.mk names others.
runtime: guest guest-x86 $(if $(filter $(KERNEL_X86),$(NAC_KERNEL)),kernel-x86) $(if $(filter $(QEMU_ARM),$(NAC_QEMU_ARM)),qemu-arm)
	mkdir -p $(RUNTIME_DIR)/payload/usr/lib/nac-emu
	cp $(NAC_KERNEL) $(RUNTIME_DIR)/bzImage
	cp $(GUEST_INIT) $(RUNTIME_DIR)/nac-init
	cp $(NAC_QEMU_ARM) $(RUNTIME_DIR)/qemu-arm
	cp $(SW_OUTPUT) $(RUNTIME_DIR)/payload/usr/lib/libwlxs-sw-output.so
	cp $(VUCD) $(RUNTIME_DIR)/nac-vucd
	cp $(LVDSD) $(RUNTIME_DIR)/nac-lvdsd
	cp $(GNSSD) $(RUNTIME_DIR)/nac-gnssd
	cp $(DIRANAD) $(RUNTIME_DIR)/nac-diranad
	mkdir -p $(RUNTIME_DIR)/payload$(dir $(CSRD_GUEST))
	cp $(CSRD) $(RUNTIME_DIR)/payload$(CSRD_GUEST)
	mkdir -p $(RUNTIME_DIR)/licenses/transmitters
	cp $(RADIO_DATA_DIR)/transmitters/LICENSE $(RADIO_ATTRIBUTION) $(RUNTIME_DIR)/licenses/transmitters/
	if [ -d "$(NAC_KERNEL_MODULES)" ]; then \
	  cp -r "$(NAC_KERNEL_MODULES)/." "$(RUNTIME_DIR)/payload/"; \
	fi
ifneq ($(SOFT_GPU_MESA),)
	cp -r $(SOFT_GPU_PAYLOAD)/usr $(RUNTIME_DIR)/payload/
	cp $(SOFT_GPU) $(RUNTIME_DIR)/payload/usr/lib/libEGL.so.1
endif
ifneq ($(NAC_QEMU_DIR),)
	rm -rf $(RUNTIME_DIR)/qemu
	cp -r $(NAC_QEMU_DIR) $(RUNTIME_DIR)/qemu
ifneq ($(NAC_ANGLE_DIR),)
	cp "$(NAC_ANGLE_DIR)/bin/libEGL.dll" "$(NAC_ANGLE_DIR)/bin/libGLESv2.dll" "$(RUNTIME_DIR)/qemu/"
	mkdir -p "$(RUNTIME_DIR)/qemu/licenses"
	rm -rf "$(RUNTIME_DIR)/qemu/licenses/angle"
	cp -r "$(NAC_ANGLE_DIR)/share/licenses/angleproject" "$(RUNTIME_DIR)/qemu/licenses/angle"
endif
endif

# make dist: nactwin with the runtime folder embedded (it unpacks itself into its data folder on
# first start), copied to DIST_DIR.
DIST_DIR ?= $(TARGET_DIR)/dist

dist: export NACTWIN_EMBED_RUNTIME := $(abspath $(RUNTIME_DIR))
dist: runtime
	$(CARGO) build --release -p nactwin
	mkdir -p $(DIST_DIR)
	cp $(TARGET_DIR)/release/nactwin$(EXE) $(DIST_DIR)/

radio-data:
	$(CARGO) build --release -p nac-broadcast
	$(TARGET_DIR)/release/nac-broadcast$(EXE) import --catalogue $(RADIO_TRANSMITTERS) --attribution $(RADIO_ATTRIBUTION)
	$(TARGET_DIR)/release/nac-broadcast$(EXE) streams --catalogue $(RADIO_TRANSMITTERS) --output $(RADIO_STREAMS)

clean:
	$(CARGO) clean
