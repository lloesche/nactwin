# nactwin
#
#   make          the nactwin app, ready to run: target/dist/nactwin.exe with the emulator's
#                 runtime embedded (kernel, guest code, client graphics, QEMU)
#   make code     build the host tools and guest code only (release)
#   make guest    build the ARM firmware-side code
#   make guest-native build the static guest init and hardware daemons for the user-mode VM
#   make download fetch every external file this host needs into vendor/ (the targets that need
#                 one fetch it themselves if it is missing, so a plain make does too)
#   make bench    build CoreMark v1.02 and nac-bench for the guest, printing its path
#   make test     run all tests (guest libraries without FFI are tested on the host)
#   make check    formatting, lints and tests — the gate before a merge
#   make kernel   build the guest kernel and uapi headers (on Windows in WSL)
#   make kernel-test build the kernel and nac-init and boot them on an emulated CPU
#                 (KERNEL_TEST_QEMU names the QEMU)
#   make qemu-arm build the patched static-pie qemu-arm interpreter (on Windows in WSL)
#   make qemu-arm-test build qemu-arm and run the ARM and native ioctl probes
#   make openssh  build static musl OpenSSH (sshd, sshd-session, sftp-server, ssh-keygen)
#                 (on Windows in WSL)
#   make mesa     build Mesa for the guest's client graphics (on Windows in WSL)
#   make run             boot the emulator (settings below, see docs/emulator.md)
#   make check-lifecycle headless end-to-end check from factory loading through HMI hold
#   make runtime         assemble the folder the nactwin app starts machines from
#   make dist            the nactwin app as one portable executable, runtime embedded
#   make release         the same for publishing: refuses parts that local.mk replaces, so that
#                        docs/distribution.md describes the result
#   make radio-data      refresh the bundled transmitter catalogue, attribution and stream table
#   make diagrams        render docs/diagrams/*.mmd to SVG with a pinned mermaid-cli
#   make clean           remove build output
#
# Machine-specific settings (toolchain, cache and temp paths, emulator files) go in an untracked
# local.mk. The emulator targets (run, runtime, dist) use POSIX shell commands (mkdir -p, cp, rm):
# on Windows, run make from a POSIX shell such as MSYS2's.

-include local.mk

# What replaces a part of the runtime that is built or fetched here, if local.mk, the command line
# or the environment sets it. make release accepts none of them.
OVERRIDES := $(strip $(foreach name,NAC_KERNEL NAC_KERNEL_MODULES NAC_QEMU_ARM NAC_OPENSSH_DIR \
  SOFT_GPU_PAYLOAD NAC_QEMU_DIR NAC_ANGLE_DIR,$(if $(filter-out undefined,$(origin $(name))),$(name))))

CARGO ?= cargo
PYTHON ?= $(if $(filter Windows_NT,$(OS)),python,python3)
TARGET_DIR := $(or $(CARGO_TARGET_DIR),target)
EXE := $(if $(filter Windows_NT,$(OS)),.exe,)

# The external files (sources, tools, QEMU for Windows), as crates/nac-fetch/manifest.json pins
# them. fetch-<group> fetches what is missing of a group. A target that needs one depends on it;
# build, guest, test and check need none.
VENDOR_DIR ?= vendor
FETCH := $(CARGO) run --release -p nac-fetch -- "$(VENDOR_DIR)"
FETCH_TARGETS := $(addprefix fetch-,kernel qemu-arm openssh mesa bench qemu)

# Bundled radio data (crates/nac-broadcast/data/): CC BY-SA 4.0 transmitter catalogue + attribution,
# and prefetched factual stream URLs from radio-browser.info (public domain).
RADIO_DATA_DIR := crates/nac-broadcast/data
RADIO_TRANSMITTERS := $(RADIO_DATA_DIR)/transmitters/transmitters.tsv
RADIO_ATTRIBUTION := $(RADIO_DATA_DIR)/transmitters/ATTRIBUTION.md
RADIO_STREAMS := $(RADIO_DATA_DIR)/streams.tsv

# The architecture of the emulated machine's Linux side (kernel, init, daemons, qemu-arm, OpenSSH):
# x86_64 or aarch64. The host's hardware virtualization runs the machine, so it is the host's own.
HOST_ARCH := $(if $(filter Windows_NT,$(OS)),x86_64,$(patsubst arm64,aarch64,$(shell uname -m)))
GUEST_ARCH ?= $(HOST_ARCH)
# The build scripts read it.
export GUEST_ARCH
# What is built for it, and the folders it is built in, are kept apart by architecture, so that a
# build or an unpacked archive of the other one never mixes with it. The files are named as in the
# app's runtime folder.
GUEST_OUT := data/guest/$(GUEST_ARCH)

# Guest code: no_std libraries for the firmware's userland (the guest workspace's default
# target), and the static binaries: nac-init, the init of the emulator's initramfs, the emulated
# components' daemons, nac-vucd (the vehicle controller), nac-lvdsd (the touchscreen's LVDS
# back-channel), nac-gnssd (the GNSS receiver), nac-diranad (the Dirana3: AM/FM tuners and audio
# DSP) and nac-csrd (the Bluetooth and Wi-Fi chip's link and lines), with the library they share,
# nac-vlow-test, the low-voltage detector's test, nac-gpio-test, the GPIOs' smoke test,
# nac-sound-test, the sound cards' test, and nac-bench, the self-contained CPU/memory/system
# benchmark.
GUEST_BENCH_TARGET := armv7-unknown-linux-musleabi
GUEST_NATIVE_TARGET := $(GUEST_ARCH)-unknown-linux-musl
GUEST_NATIVE_CRATES := nac-init nac-vucd nac-lvdsd nac-gnssd nac-diranad nac-csrd guest-daemon \
  nac-vlow-test nac-gpio-test nac-sound-test
GUEST_NATIVE := $(addprefix -p ,$(GUEST_NATIVE_CRATES))
GUEST_LIBRARIES := --workspace --exclude nac-bench $(addprefix --exclude ,$(GUEST_NATIVE_CRATES))
GUEST_INIT := $(TARGET_DIR)/$(GUEST_NATIVE_TARGET)/release/nac-init
VUCD := $(TARGET_DIR)/$(GUEST_NATIVE_TARGET)/release/nac-vucd
LVDSD := $(TARGET_DIR)/$(GUEST_NATIVE_TARGET)/release/nac-lvdsd
GNSSD := $(TARGET_DIR)/$(GUEST_NATIVE_TARGET)/release/nac-gnssd
DIRANAD := $(TARGET_DIR)/$(GUEST_NATIVE_TARGET)/release/nac-diranad
CSRD := $(TARGET_DIR)/$(GUEST_NATIVE_TARGET)/release/nac-csrd
# Where the emulation overlay runs it (nac-image's boot::CSR_DAEMON_PATH).
CSRD_GUEST := /usr/lib/nac-emu/csrd
BENCH_COREMARK_DIR ?= data/bench/coremark
BENCH_BIN := $(TARGET_DIR)/$(GUEST_BENCH_TARGET)/release/nac-bench
ifneq ($(wildcard $(BENCH_COREMARK_DIR)/libcoremark.a),)
export NAC_BENCH_COREMARK_DIR := $(abspath $(BENCH_COREMARK_DIR))
endif
SW_OUTPUT := $(TARGET_DIR)/armv7-unknown-linux-gnueabi/release/libwlxs_sw_output.so
SOFT_VIDEO := $(TARGET_DIR)/armv7-unknown-linux-gnueabi/release/libnme_video_soft_shm.so

# The emulated GPU (guest/crates/soft-gpu): its EGL library, and Mesa, built by make mesa
# (guest/crates/soft-gpu/mesa/build.sh) into MESA (a tree of guest files). SOFT_GPU_PAYLOAD in
# local.mk names another such tree to use instead. make run installs both only together: without
# Mesa, the firmware keeps Vivante's EGL.
SOFT_GPU := $(TARGET_DIR)/armv7-unknown-linux-gnueabi/release/libegl.so
MESA := data/soft-gpu/payload
SOFT_GPU_PAYLOAD ?= $(MESA)
# The EGL library links against Mesa's (see guest/crates/soft-gpu/build.rs).
export SOFT_GPU_MESA_DIR := $(abspath $(SOFT_GPU_PAYLOAD))/usr/lib/soft-gpu
SOFT_GPU_MESA := $(wildcard $(SOFT_GPU_PAYLOAD)/usr/lib/*.so* $(SOFT_GPU_PAYLOAD)/usr/lib/soft-gpu/*)
SOFT_GPU_ARGS := $(if $(SOFT_GPU_MESA),--payload /usr/lib/libEGL.so.1=$(SOFT_GPU) \
  $(foreach f,$(SOFT_GPU_MESA),--payload $(patsubst $(SOFT_GPU_PAYLOAD)%,%,$(f))=$(f)))

# make kernel: the guest kernel, built by emu/kernel/build.sh (the pinned release, the patches of
# emu/kernel/series, nac-common.config and the architecture's) in KERNEL_WORK and copied to KERNEL,
# its uapi headers in KERNEL_HEADERS, and the guest's module files (the kernel's module index, the
# module sets of emu/kernel/modules) as a tree of guest files in KERNEL_MODULES, which make run and
# make runtime install. The build needs a case-sensitive filesystem: on Windows it runs in WSL
# (distribution KERNEL_WSL, or the default one), with GUEST_WORK, the folder of all the work
# folders, relative to the WSL home.
KERNEL ?= $(GUEST_OUT)/kernel
KERNEL_MODULES ?= $(GUEST_OUT)/modules
QEMU_ARM ?= $(GUEST_OUT)/qemu-arm
OPENSSH_DIR ?= $(GUEST_OUT)/openssh
GUEST_WORK := $(if $(filter Windows_NT,$(OS)),nactwin,data)/guest-build/$(GUEST_ARCH)
KERNEL_WORK ?= $(GUEST_WORK)/kernel
KERNEL_HEADERS ?= $(GUEST_WORK)/kernel-headers
QEMU_ARM_WORK ?= $(GUEST_WORK)/qemu-arm
OPENSSH_WORK ?= $(GUEST_WORK)/openssh
KERNEL_WSL ?=
ifeq ($(OS),Windows_NT)
MESA_WORK ?= nactwin/mesa-build
# MSYS's shells would rewrite the WSL paths passed to wsl.exe as Windows ones; WSLENV names the
# variables wsl.exe passes on.
WSL := WSLENV="$$WSLENV:GUEST_ARCH" MSYS_NO_PATHCONV=1 MSYS2_ARG_CONV_EXCL='*' wsl $(if $(KERNEL_WSL),-d $(KERNEL_WSL))
wsl_path = "$$($(WSL) --exec wslpath -u '$(subst ','\'',$(abspath $(1)))')"
KERNEL_BUILD = $(WSL) --cd '~' --exec sh $(call wsl_path,emu/kernel/build.sh) \
  --headers "$(KERNEL_HEADERS)" $(call wsl_path,$(VENDOR_DIR)) "$(KERNEL_WORK)" \
  $(call wsl_path,$(KERNEL)) $(call wsl_path,$(KERNEL_MODULES))
QEMU_ARM_BUILD = $(WSL) --cd '~' --exec sh $(call wsl_path,emu/qemu-arm/build.sh) \
  --headers "$(KERNEL_HEADERS)" $(call wsl_path,$(VENDOR_DIR)) "$(QEMU_ARM_WORK)" \
  $(call wsl_path,$(QEMU_ARM))
QEMU_ARM_TEST = $(WSL) --cd '~' --exec sh $(call wsl_path,emu/qemu-arm/tests/check.sh) \
  "$(QEMU_ARM_WORK)/qemu" $(call wsl_path,$(QEMU_ARM)) "$(KERNEL_HEADERS)"
OPENSSH_BUILD = $(WSL) --cd '~' --exec sh $(call wsl_path,emu/openssh/build.sh) \
  $(call wsl_path,$(VENDOR_DIR)) "$(OPENSSH_WORK)" $(call wsl_path,$(OPENSSH_DIR))
MESA_BUILD = $(WSL) --cd '~' --exec sh $(call wsl_path,guest/crates/soft-gpu/mesa/build.sh) \
  $(call wsl_path,$(VENDOR_DIR)) "$(MESA_WORK)" $(call wsl_path,$(MESA))
else
MESA_WORK ?= data/mesa-build
KERNEL_BUILD = sh emu/kernel/build.sh --headers "$(KERNEL_HEADERS)" \
  "$(VENDOR_DIR)" "$(KERNEL_WORK)" "$(KERNEL)" "$(KERNEL_MODULES)"
QEMU_ARM_BUILD = sh emu/qemu-arm/build.sh --headers "$(KERNEL_HEADERS)" \
  "$(VENDOR_DIR)" "$(QEMU_ARM_WORK)" "$(QEMU_ARM)"
QEMU_ARM_TEST = sh emu/qemu-arm/tests/check.sh "$(QEMU_ARM_WORK)/qemu" "$(QEMU_ARM)" \
  "$(KERNEL_HEADERS)"
OPENSSH_BUILD = sh emu/openssh/build.sh "$(VENDOR_DIR)" "$(OPENSSH_WORK)" "$(OPENSSH_DIR)"
MESA_BUILD = sh guest/crates/soft-gpu/mesa/build.sh "$(VENDOR_DIR)" "$(MESA_WORK)" "$(MESA)"
endif

# make run: the guest kernel and its module tree (docs/emulator.md), the firmware's decrypted
# root filesystem image, the NAND image (created on first boot, the eMMC image emmc.img next to
# it), a map image (nac-unpack maps; with it the unit has maps), the rest of the firmware update:
# the test software's image (nac-unpack tsw), the update system seed (nac-unpack update-system),
# the update medium (nac-unpack medium; the update system installs the datastore and the
# packages from it when the unit doesn't have this firmware yet) and the persistence's resource
# package (nac-unpack resources; the factory installs it on a new unit), and how to run QEMU
# (--qemu <exe>; by default the one in NAC_QEMU_DIR, or the system's).
NAC_KERNEL ?= $(KERNEL)
NAC_KERNEL_MODULES ?= $(KERNEL_MODULES)
NAC_QEMU_ARM ?= $(QEMU_ARM)
NAC_OPENSSH_DIR ?= $(OPENSSH_DIR)
# Windows find.exe searches text. Walk the guest tree with make regardless of the host shell.
module_files = $(foreach path,$(wildcard $(1)/*),\
  $(if $(wildcard $(path)/.),$(call module_files,$(path)),$(path)))
# run and check-lifecycle use a prebuilt kernel, so its files are known at parse time.
KERNEL_MODULE_FILES := $(if $(NAC_KERNEL_MODULES),$(call module_files,$(NAC_KERNEL_MODULES)))
KERNEL_MODULE_ARGS := $(foreach f,$(KERNEL_MODULE_FILES),\
  --payload $(patsubst $(NAC_KERNEL_MODULES)%,%,$(f))=$(f))
OPENSSH_PAYLOAD := $(NAC_OPENSSH_DIR)/payload
OPENSSH_FILES := $(if $(wildcard $(OPENSSH_PAYLOAD)),$(call module_files,$(OPENSSH_PAYLOAD)))
OPENSSH_ARGS := $(foreach f,$(OPENSSH_FILES),\
  --payload $(patsubst $(OPENSSH_PAYLOAD)%,%,$(f))=$(f))
NAC_ROOTFS ?= rootfs.fsn
NAC_NAND ?= tmp/nand.img
NAC_MAPS ?=
NAC_TSW ?= tsw.fsn
NAC_UPDATE_SYSTEM ?= update-system.tar
NAC_MEDIUM ?= medium.img
NAC_RESOURCES ?= ResourceInstallation.tar.gz
NAC_QEMU ?= --qemu $(if $(NAC_QEMU_DIR),$(NAC_QEMU_DIR)/)qemu-system-x86_64$(EXE)
NAC_BOOT_ARGS ?=

# make check-lifecycle: headless end-to-end lifecycle check (factory loading, firmware update,
# production starts until the HMI stays up for NAC_CHECK_HOLD or NAC_CHECK_BUDGET is spent).
NAC_CHECK_OUT ?= tmp/lifecycle-check
NAC_CHECK_BUDGET ?= 45m
NAC_CHECK_HOLD ?= 15m
NAC_CHECK_ARGS ?=

# make runtime: the emulator's runtime for the nactwin app (its --runtime option): the guest
# kernel, nac-init, qemu-arm, nac-vucd, nac-lvdsd, nac-gnssd, nac-diranad, the guest
# files (payload/, by guest path) and, if NAC_QEMU_DIR names one, qemu-system-x86_64 with its
# Windows DLLs, licenses and x86 BIOS/boot ROMs/keymaps.
# It goes next to the release build's executable, which finds it there by itself, so a plain build
# of nactwin boots machines too.
RUNTIME_DIR ?= $(TARGET_DIR)/release/runtime
# On Windows that is the vendored QEMU unless local.mk names another.
VENDOR_QEMU := $(VENDOR_DIR)/qemu-windows
NAC_QEMU_DIR ?= $(if $(filter Windows_NT,$(OS)),$(VENDOR_QEMU))
# ANGLE (BSD-3-Clause) provides libEGL.dll and libGLESv2.dll for Windows QEMU's egl-headless
# virglrenderer backend. The vendored QEMU brings both DLLs. For a QEMU without them, set
# NAC_ANGLE_DIR in local.mk to an MSYS2 prefix with bin/libEGL.dll, bin/libGLESv2.dll and
# share/licenses/angleproject/: make runtime copies them into the runtime's qemu/ folder.
NAC_ANGLE_DIR ?=

# What make runtime builds and fetches besides the guest code: whatever local.mk doesn't name a
# copy of.
RUNTIME_BUILDS := $(if $(filter $(KERNEL),$(NAC_KERNEL)),kernel) \
  $(if $(filter $(QEMU_ARM),$(NAC_QEMU_ARM)),qemu-arm) \
  $(if $(filter $(OPENSSH_DIR),$(NAC_OPENSSH_DIR)),openssh) \
  $(if $(filter $(MESA),$(SOFT_GPU_PAYLOAD)),mesa)
# The same with what they build on: qemu-arm is built with the kernel's headers.
LINUX_BUILDS := $(sort $(RUNTIME_BUILDS) $(if $(filter qemu-arm,$(RUNTIME_BUILDS)),kernel))
RUNTIME_QEMU := $(if $(filter $(VENDOR_QEMU),$(NAC_QEMU_DIR)),qemu)
# make run and make check-lifecycle run NAC_QEMU, make kernel-test KERNEL_TEST_QEMU, which local.mk
# can set on their own: by default the one in NAC_QEMU_DIR, or the system's. NAC_QEMU_DIR's emulates
# the host's architecture, so testing the other architecture's kernel takes the system's.
KERNEL_TEST_QEMU ?= $(if $(filter $(HOST_ARCH),$(GUEST_ARCH)),$(if $(NAC_QEMU_DIR),$(NAC_QEMU_DIR)/))qemu-system-$(GUEST_ARCH)$(EXE)
fetch_if_vendored = $(if $(findstring $(VENDOR_QEMU)/,$(1)),fetch-qemu)

# make diagrams: render docs/diagrams/*.mmd to SVG with a pinned mermaid-cli.
# Package and headless-browser caches stay inside git-ignored data/.
MERMAID_CLI := @mermaid-js/mermaid-cli@12.2.0
DIAGRAMS_DIR := docs/diagrams
DIAGRAMS_CONFIG := $(DIAGRAMS_DIR)/mermaid.json
DIAGRAMS_CACHE ?= data/mermaid-cache

.PHONY: all code build guest guest-native bench test lint check
.PHONY: download $(FETCH_TARGETS) kernel kernel-test qemu-arm qemu-arm-test openssh mesa soft-gpu
.PHONY: run check-lifecycle preflight runtime runtime-files dist release
.PHONY: radio-data diagrams clean

all: dist

code: build guest guest-native

download:
	$(FETCH) $(LINUX_BUILDS) $(RUNTIME_QEMU) bench

$(FETCH_TARGETS): fetch-%:
	$(FETCH) $*

build:
	$(CARGO) build --release --workspace

guest:
	cd guest && $(CARGO) build --release $(GUEST_LIBRARIES)
	cd guest && $(CARGO) build --release -p nac-bench --target $(GUEST_BENCH_TARGET)

guest-native:
	cd guest && $(CARGO) build --release $(GUEST_NATIVE) --target $(GUEST_NATIVE_TARGET)

bench: export NAC_BENCH_COREMARK_DIR := $(abspath $(BENCH_COREMARK_DIR))
bench: fetch-bench
	sh guest/crates/nac-bench/coremark/build.sh "$(VENDOR_DIR)" "$(BENCH_COREMARK_DIR)"
	cd guest && $(CARGO) build --release -p nac-bench --target $(GUEST_BENCH_TARGET)
	@echo $(BENCH_BIN)

test:
	$(CARGO) test --release --workspace
	cd guest && $(CARGO) test --release -p blit -p nac-bench -p soft-gpu -p soft-video --target host-tuple

lint:
	$(CARGO) fmt --all --check
	$(CARGO) clippy --release --workspace --all-targets -- -D warnings
	# the app on its own: a workspace build unifies features and can hide one the app lacks
	$(CARGO) clippy --release -p nactwin -- -D warnings
	cd guest && $(CARGO) fmt --all --check
	cd guest && $(CARGO) clippy --release $(GUEST_LIBRARIES) -- -D warnings
	cd guest && $(CARGO) clippy --release -p nac-bench --target $(GUEST_BENCH_TARGET) -- -D warnings
	cd guest && $(CARGO) clippy --release $(GUEST_NATIVE) --target $(GUEST_NATIVE_TARGET) -- -D warnings
	cd guest && $(CARGO) clippy --release -p blit -p nac-bench -p soft-gpu -p soft-video --all-targets --target host-tuple -- -D warnings

check: lint test

kernel: fetch-kernel
	$(KERNEL_BUILD)

kernel-test: kernel guest-native $(call fetch_if_vendored,$(KERNEL_TEST_QEMU))
	$(PYTHON) emu/kernel/tests/boot.py --arch $(GUEST_ARCH) --qemu "$(KERNEL_TEST_QEMU)" \
	  "$(KERNEL)" "$(GUEST_INIT)"

qemu-arm: kernel fetch-qemu-arm
	$(QEMU_ARM_BUILD)

qemu-arm-test: qemu-arm
	$(QEMU_ARM_TEST)

openssh: fetch-openssh
	$(OPENSSH_BUILD)

mesa: fetch-mesa
	$(MESA_BUILD)

# The EGL library again, now that Mesa is there to link against: guest builds it with whatever is
# there, so that it needs no Mesa.
soft-gpu: guest $(filter mesa,$(RUNTIME_BUILDS))
	cd guest && $(CARGO) build --release -p soft-gpu

# Shared firmware, daemon, payload, kernel module and QEMU flags passed to nac-boot and nac-check.
NAC_COMMON_ARGS = --kernel $(NAC_KERNEL) --init $(GUEST_INIT) --qemu-arm $(NAC_QEMU_ARM) \
  --rootfs $(NAC_ROOTFS) \
  $(if $(NAC_MAPS),--maps $(NAC_MAPS)) \
  --tsw $(NAC_TSW) --update-system $(NAC_UPDATE_SYSTEM) --medium $(NAC_MEDIUM) \
  --resources $(NAC_RESOURCES) \
  --payload /usr/lib/libwlxs-sw-output.so=$(SW_OUTPUT) \
  --payload /usr/lib/cinemo/libNmeVideoSoftShm.so=$(SOFT_VIDEO) \
  --vucd $(VUCD) --lvdsd $(LVDSD) \
  --gnssd $(GNSSD) --diranad $(DIRANAD) --payload $(CSRD_GUEST)=$(CSRD) \
  $(SOFT_GPU_ARGS) $(KERNEL_MODULE_ARGS) $(OPENSSH_ARGS) $(NAC_QEMU)

run: build guest guest-native $(call fetch_if_vendored,$(NAC_QEMU))
	$(TARGET_DIR)/release/nac-boot $(NAC_COMMON_ARGS) --nand $(NAC_NAND) --share . $(NAC_BOOT_ARGS)

check-lifecycle: build guest guest-native $(call fetch_if_vendored,$(NAC_QEMU))
	$(TARGET_DIR)/release/nac-check $(NAC_COMMON_ARGS) \
	  --output $(NAC_CHECK_OUT) --budget $(NAC_CHECK_BUDGET) --hold $(NAC_CHECK_HOLD) \
	  $(NAC_CHECK_ARGS)

# The runtime's kernel, qemu-arm, OpenSSH and Mesa are built here unless local.mk names others.
# The preflight comes first, alone, so that nothing is built when something is missing.
runtime: preflight
	$(MAKE) runtime-files

preflight: export KERNEL_WSL := $(KERNEL_WSL)
preflight: export RUST_TARGETS := armv7-unknown-linux-gnueabi $(GUEST_BENCH_TARGET) $(GUEST_NATIVE_TARGET)
preflight:
	@sh preflight.sh $(LINUX_BUILDS)

# Everything is staged into $(RUNTIME_DIR).staging and swapped into place only once every check
# and copy succeeds, so a failed run never leaves a partial runtime folder behind.
runtime-files: guest guest-native $(RUNTIME_BUILDS) soft-gpu $(addprefix fetch-,$(RUNTIME_QEMU))
	test -d "$(NAC_KERNEL_MODULES)" || { echo "runtime: missing kernel modules dir $(NAC_KERNEL_MODULES)" >&2; exit 1; }
	for f in payload/usr/bin/sshd payload/usr/bin/sftp-server payload/usr/bin/ssh-keygen \
	  payload/usr/lib/nac-emu/ssh/sshd-session LICENCE; do \
	  test -f "$(NAC_OPENSSH_DIR)/$$f" || { echo "runtime: missing $(NAC_OPENSSH_DIR)/$$f" >&2; exit 1; }; \
	done
	test -f "$(SOFT_GPU_PAYLOAD)/usr/lib/soft-gpu/libEGL_mesa.so.1" || { \
	  echo "runtime: $(SOFT_GPU_PAYLOAD) has no Mesa" >&2; exit 1; }
ifneq ($(NAC_QEMU_DIR),)
	test -f "$(NAC_QEMU_DIR)/qemu-system-x86_64$(EXE)" || { \
	  echo "runtime: $(NAC_QEMU_DIR) has no qemu-system-x86_64$(EXE)" >&2; exit 1; }
	test -f "$(NAC_QEMU_DIR)/share/bios-256k.bin" || { \
	  echo "runtime: $(NAC_QEMU_DIR)/share has no bios-256k.bin" >&2; exit 1; }
	test -f "$(NAC_QEMU_DIR)/share/linuxboot_dma.bin" || { \
	  echo "runtime: $(NAC_QEMU_DIR)/share has no linuxboot_dma.bin" >&2; exit 1; }
endif
	rm -rf "$(RUNTIME_DIR).staging"
	mkdir -p "$(RUNTIME_DIR).staging/payload/usr/lib/nac-emu"
	cp "$(NAC_KERNEL)" "$(RUNTIME_DIR).staging/kernel"
	cp "$(GUEST_INIT)" "$(RUNTIME_DIR).staging/nac-init"
	cp "$(NAC_QEMU_ARM)" "$(RUNTIME_DIR).staging/qemu-arm"
	cp "$(SW_OUTPUT)" "$(RUNTIME_DIR).staging/payload/usr/lib/libwlxs-sw-output.so"
	mkdir -p "$(RUNTIME_DIR).staging/payload/usr/lib/cinemo"
	cp "$(SOFT_VIDEO)" "$(RUNTIME_DIR).staging/payload/usr/lib/cinemo/libNmeVideoSoftShm.so"
	cp "$(VUCD)" "$(RUNTIME_DIR).staging/nac-vucd"
	cp "$(LVDSD)" "$(RUNTIME_DIR).staging/nac-lvdsd"
	cp "$(GNSSD)" "$(RUNTIME_DIR).staging/nac-gnssd"
	cp "$(DIRANAD)" "$(RUNTIME_DIR).staging/nac-diranad"
	mkdir -p "$(RUNTIME_DIR).staging/payload$(dir $(CSRD_GUEST))"
	cp "$(CSRD)" "$(RUNTIME_DIR).staging/payload$(CSRD_GUEST)"
	mkdir -p "$(RUNTIME_DIR).staging/licenses/transmitters"
	cp "$(RADIO_DATA_DIR)/transmitters/LICENSE" "$(RADIO_ATTRIBUTION)" "$(RUNTIME_DIR).staging/licenses/transmitters/"
	mkdir -p "$(RUNTIME_DIR).staging/licenses/openssh"
	cp "$(NAC_OPENSSH_DIR)/LICENCE" "$(RUNTIME_DIR).staging/licenses/openssh/"
	cp -r "$(NAC_OPENSSH_DIR)/payload/." "$(RUNTIME_DIR).staging/payload/"
	cp -r "$(NAC_KERNEL_MODULES)/." "$(RUNTIME_DIR).staging/payload/"
	cp -r "$(SOFT_GPU_PAYLOAD)/usr" "$(RUNTIME_DIR).staging/payload/"
	cp "$(SOFT_GPU)" "$(RUNTIME_DIR).staging/payload/usr/lib/libEGL.so.1"
ifneq ($(NAC_QEMU_DIR),)
	mkdir -p "$(RUNTIME_DIR).staging/qemu/share"
	cp "$(NAC_QEMU_DIR)/qemu-system-x86_64$(EXE)" "$(RUNTIME_DIR).staging/qemu/"
	for f in "$(NAC_QEMU_DIR)"/*.dll "$(NAC_QEMU_DIR)"/COPYING* "$(NAC_QEMU_DIR)"/LICENSE*; do \
	  if [ -f "$$f" ]; then cp "$$f" "$(RUNTIME_DIR).staging/qemu/" || exit 1; fi; \
	done
	if [ -d "$(NAC_QEMU_DIR)/licenses" ]; then \
	  cp -r "$(NAC_QEMU_DIR)/licenses" "$(RUNTIME_DIR).staging/qemu/"; \
	fi
	for rom in bios-256k.bin linuxboot_dma.bin kvmvapic.bin efi-virtio.rom vgabios-virtio.bin; do \
	  if [ -f "$(NAC_QEMU_DIR)/share/$$rom" ]; then cp "$(NAC_QEMU_DIR)/share/$$rom" "$(RUNTIME_DIR).staging/qemu/share/" || exit 1; fi; \
	done
	if [ -d "$(NAC_QEMU_DIR)/share/keymaps" ]; then \
	  cp -r "$(NAC_QEMU_DIR)/share/keymaps" "$(RUNTIME_DIR).staging/qemu/share/"; \
	fi
ifneq ($(NAC_ANGLE_DIR),)
	cp "$(NAC_ANGLE_DIR)/bin/libEGL.dll" "$(NAC_ANGLE_DIR)/bin/libGLESv2.dll" "$(RUNTIME_DIR).staging/qemu/"
	mkdir -p "$(RUNTIME_DIR).staging/qemu/licenses"
	cp -r "$(NAC_ANGLE_DIR)/share/licenses/angleproject" "$(RUNTIME_DIR).staging/qemu/licenses/angle"
else ifneq ($(RUNTIME_QEMU),)
	mkdir -p "$(RUNTIME_DIR).staging/qemu/licenses/angle"
	cp "$(VENDOR_DIR)/angle-LICENSE" "$(RUNTIME_DIR).staging/qemu/licenses/angle/LICENSE"
endif
endif
	rm -rf "$(RUNTIME_DIR)"
	mv "$(RUNTIME_DIR).staging" "$(RUNTIME_DIR)"

# make dist: nactwin with the runtime folder embedded (it unpacks itself into its data folder on
# first start), copied to DIST_DIR.
DIST_DIR ?= $(TARGET_DIR)/dist

dist: export NACTWIN_EMBED_RUNTIME := $(abspath $(RUNTIME_DIR))
dist: runtime
	$(CARGO) build --release -p nactwin
	mkdir -p $(DIST_DIR)
	cp $(TARGET_DIR)/release/nactwin$(EXE) $(DIST_DIR)/
	@echo "Ready: $(DIST_DIR)/nactwin$(EXE)"

release:
	$(if $(OVERRIDES),$(error make release: unset $(OVERRIDES), so that every part is built or fetched here))
	$(MAKE) dist

radio-data:
	$(CARGO) build --release -p nac-broadcast
	$(TARGET_DIR)/release/nac-broadcast$(EXE) import --catalogue $(RADIO_TRANSMITTERS) --attribution $(RADIO_ATTRIBUTION)
	$(TARGET_DIR)/release/nac-broadcast$(EXE) streams --catalogue $(RADIO_TRANSMITTERS) --output $(RADIO_STREAMS)

diagrams:
	@set -e; \
	cache="$(abspath $(DIAGRAMS_CACHE))"; \
	if command -v cygpath >/dev/null 2>&1; then cache="$$(cygpath -m "$$cache")"; fi; \
	export npm_config_cache="$$cache/npm" \
	       PUPPETEER_CACHE_DIR="$$cache/puppeteer" \
	       XDG_CACHE_HOME="$$cache/xdg-cache" \
	       TMPDIR="$$cache/tmp" TMP="$$cache/tmp" TEMP="$$cache/tmp" \
	       npm_config_update_notifier=false; \
	mkdir -p "$$npm_config_cache" "$$PUPPETEER_CACHE_DIR" "$$XDG_CACHE_HOME" "$$TMPDIR"; \
	for src in $(DIAGRAMS_DIR)/*.mmd; do \
	  [ -f "$$src" ] || { echo "diagrams: no .mmd sources in $(DIAGRAMS_DIR)" >&2; exit 1; }; \
	  out="$${src%.mmd}.svg"; \
	  echo "mmdc $$src -> $$out"; \
	  npx --yes $(MERMAID_CLI) -q --no-font-embed \
	    -c "$(DIAGRAMS_CONFIG)" -b white -i "$$src" -o "$$out"; \
	done

clean:
	$(CARGO) clean
