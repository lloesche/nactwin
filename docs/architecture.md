# Architecture

nactwin runs the original Continental NAC Wave 2 ARMv7 firmware unchanged inside a
hypervisor-accelerated virtual machine of the host's own architecture, replacing every piece of car
hardware with a self-contained emulated component. This document maps the real head unit onto
nactwin's layers, traces one request across the stack, catalogues every emulated component, walks
through the boot and power lifecycle, shows what runs where, and summarises the measurements that
drove the architecture.

Each emulated subsystem has its own topic document in `docs/` with wire formats, protocols, and
implementation details; this overview links to them rather than duplicating them. The diagrams below
are pre-rendered from `docs/diagrams/*.mmd` by `make diagrams`.

## 1. The real car vs. nactwin

On the car, the head unit is an NXP i.MX6 Quad SoC running a vendor Linux 3.10 kernel with
Continental's drivers and ARMv7 user space, wired to its own peripherals and to the car's body
controller (BSI) and panoramic instrument cluster through a separate vehicle microcontroller (VUC).

In nactwin, the host desktop app (`nactwin.exe` on Windows) draws the cockpit — sidebar, both
screens, steering-wheel and panel controls — and launches QEMU's `q35` machine under hardware
virtualization (WHPX; the platform code keeps KVM on Linux possible). Our x86-64 Linux 6.6 kernel runs natively inside the
VM, while `qemu-arm` translates only the firmware's ARMv7 user-space processes. Each hardware
subsystem is replaced by a matching guest kernel driver, a native x86-64 guest daemon, or a
host-side Rust component.

![Architecture comparison of the real Citroën C4 Grand Picasso II NAC head unit stack (driver, ARMv7 firmware, Linux 3.10 BSP, i.MX6 Quad SoC, LVDS displays, VUC/BSI, board chips, and storage) alongside nactwin's QEMU q35 virtual machine, qemu-arm translator, x86-64 Linux 6.6 kernel, native guest daemons, and host PC app and backends](diagrams/real-car-vs-nactwin.svg)

Source: [real-car-vs-nactwin.mmd](diagrams/real-car-vs-nactwin.mmd)

Key architectural choices reflected in this layout:

- **User-mode emulation inside a native VM:** System-emulating an ARM CPU spends most of its time
  in soft-MMU page faults and kernel context switches. Running our x86-64 Linux 6.6 kernel
  natively under WHPX or KVM and translating only ARMv7 user space through `qemu-arm` keeps the
  guest kernel fast while leaving every firmware binary untouched (see [usermode.md](usermode.md)).
- **Raw NAND with OOB semantics (`nac-nand`):** Rather than Linux's generic `block2mtd` (which
  models RAM-like MTD without out-of-band data), our guest kernel includes `nac-nand`, an
  MTD-over-block driver implementing the unit's 4 KiB page and 224-byte OOB flash geometry. Both
  UBI and the firmware's raw block manager (NBA) run unmodified on top of it (see
  [nand.md](nand.md)).
- **Self-contained, replaceable parts:** Each hardware system owns its own state and communicates
  across clean links (virtio-serial line protocols, `usb-redir`, or virtual buses). Digital PCM
  audio flows straight from `nac-audio` through QEMU's `virtio-sound-pci` to the host audio
  driver, while FM radio plays its live stream on the host through `nac-broadcast` controlled by
  `nac-diranad`'s tuner/DSP state (see [hardware.md](hardware.md), [emulator.md](emulator.md),
  [sound.md](sound.md), [broadcast.md](broadcast.md), and [dashboard.md](dashboard.md)).

## 2. Layer stack of one firmware process

Every firmware binary is a 32-bit ARMv7 soft-float ELF executable running under `qemu-arm`, which
is itself a 64-bit native x86-64 process inside the VM. When a firmware process makes a system
call, `qemu-arm` translates arguments, ioctl structures, and ABI-dependent read/write records
between 32-bit ARM and 64-bit x86-64 before invoking the native guest kernel.

The stack below traces a concrete interaction end to end: a finger touching the 7-inch touchscreen
in `nactwin` flowing up to `winston` and the Qt HMI, alongside `DispMgrDaemon` and
`NodeStateManager` issuing display-control ioctls down to `/dev/lvds_ts`.

![Layer stack of one firmware process tracing a touchscreen click and /dev/lvds_ts ioctl across six layers: ARMv7 firmware (winston, Qt HMI, DispMgrDaemon, NodeStateManager), qemu-arm record and ioctl translation, x86-64 Linux 6.6 uinput and CUSE, native nac-lvdsd guest daemon, QEMU q35 virtio-serial and touch link, and the host nactwin cockpit](diagrams/process-layer-stack.svg)

Source: [process-layer-stack.mmd](diagrams/process-layer-stack.mmd)

Three translation patterns cover every interface the firmware uses (details in
[usermode.md](usermode.md)):

- **Struct-converting translators in `qemu-arm`:** Standard Linux interfaces whose ABI differs
  between ARM32 and x86-64 — `evdev` `input_event` timestamps and ALSA timer records
  (`arm-records.patch`), ALSA PCM parameters, `I2C_RDWR`, legacy MTD OOB ioctls, `/dev/crypto`,
  wireless extensions (`WEXT`), and `iptables` netfilter sockets (`arm-ioctl.patch`,
  `nac-netfilter.patch`) — are converted by our `qemu-arm` patch series. Module loading and keyring
  system calls (`init_module`, `add_key`, `keyctl`) are forwarded by `nac-syscalls.patch`.
- **Raw fixed-width ioctl passthrough in `arm-ioctl.patch`:** Upstream `qemu-arm` rejects unknown
  ioctls with `ENOTTY`, so our own drivers (`/dev/gyro`, `/dev/pps_timestamp`, `/dev/vlow`,
  `nac-shm-access`) and CUSE `/dev/lvds_ts` are still registered in `arm-ioctl.patch` to lock and
  forward ARM32 buffers without struct conversion (also overriding mis-encoded sizes/directions for
  `/dev/lvds_ts`). Because `nac-defaults.patch` runs `qemu-arm` with guest base zero, embedded
  ARM32 pointers match numerically in the host process.
- **Plain `read`/`write` byte-framed devices:** Devices that exchange raw byte frames over ordinary
  `read` and `write` syscalls need no ioctl or record translation. For example, a BSI comfort-CAN
  update from `nactwin::bsi` crosses the VUC virtio-serial link to `nac-vucd`, which serves the
  channel frame on `/dev/vuc_can` through CUSE for `SensorFramework` to decode and publish to the
  HMI.

## 3. Emulated components

Every emulated part of the head unit and its surrounding vehicle systems, mapped from what the
firmware expects to the crates and topic documents that implement it:

| Unit part | What the firmware sees | Emulated with | Crate(s) | Doc |
|---|---|---|---|---|
| SoC CPU & ARMv7 userland | 4x Cortex-A9, ARMv7 soft-float EABI, `/proc/cpuinfo`, `/proc/device-tree` | QEMU `q35` under WHPX/KVM, x86-64 Linux 6.6, static `qemu-arm` (`binfmt_misc`) | `nac-emu`, `nac-init` | [usermode.md](usermode.md), [boot.md](boot.md) |
| Vehicle controller (VUC) & BSI | `/dev/vuc_*` channels (`vuc_sys`, `vuc_can`, `vuc_key`, `vuc_key2`, `vuc_aud`, `vuc_dia`, `vuc_swl`, `vuc_tra`, ...), `vuc` bus `sync_state` | `nac-vucd` (CUSE + virtio-serial `nac-vuc`), `nac-vuc-bus` kernel driver, host BSI state machine | `nac-vuc`, `nac-vucd`, `nac-cuse`, `nactwin` | [vuc.md](vuc.md) |
| Instrument cluster (12-inch) | Outgoing CAN frames on `/dev/vuc_can`, LVDS2 map pane (right half of `/dev/fb0`), cluster display-mode CAN requests | Pure host-side CAN decoder fed by VUC link, composited with LVDS2 feed in cockpit | `nac-cluster`, `nactwin` | [cluster.md](cluster.md), [dashboard.md](dashboard.md) |
| Displays, GPU & video | `/dev/fb0` (1600×480), `winston` output plugin, Vivante EGL/GLES & `GL_VIV_direct_texture`, Cinemo NME video device | `virtio-gpu-pci` (2D scanout) + optional `virtio-gpu-gl-pci` (3D `virgl`; omitted on `softpipe` fallback), `sw-output`, `soft-gpu` + Mesa, `soft-video` (`Wayland-SHM` swap-chain shim) | `sw-output`, `blit`, `fbdev`, `guest-runtime`, `soft-gpu`, `soft-video`, `nac-emu` | [gpu-acceleration.md](gpu-acceleration.md), [winston-output-abi.md](winston-output-abi.md), [emulator.md](emulator.md) |
| Touchscreen & LVDS back-channel | `/dev/lvds_ts` ioctls and `/dev/input/{localgestures0,globalgestures0,handwriting0}` | `nac-lvdsd` (CUSE + `uinput` + virtio-serial `nac-lvds`), host pointer input | `nac-lvds`, `nac-lvdsd`, `nac-cuse` | [lvds.md](lvds.md) |
| Dirana3 AM/FM tuners & audio DSP | I2C bus 2 (`/dev/i2c-2`), reset and handshake GPIOs, `avDiranaBoot` | `nac-diranad` (`/dev/nac-i2c-2`, `/dev/nac-gpio`, virtio-serial `nac-radio`), host transmitter/reception/stream engine | `nac-dirana`, `nac-diranad`, `nac-broadcast` | [dirana.md](dirana.md), [broadcast.md](broadcast.md) |
| Digital audio (ESAI, SSI & S/PDIF) | ALSA cards `imxesai`, `soundbluetooth`, `soundtexttospee`, `soundsoundgener`, `imxspdif`, `snd-aloop` | `nac-audio` guest kernel driver backed by QEMU `virtio-sound-pci` devices | `nac-emu` | [sound.md](sound.md) |
| Bluetooth & Wi-Fi (CSR9300) | `/dev/ptap` (BCSP/BCCMD/HCI), `/dev/ttymxc1`, `/dev/unifi0`, `/dev/unifiudi0`, `unifi0`/`unifi1` (WEXT), `/proc/driver/unifi0`, GPIOs | 9 Hydra/UniFi kernel modules (`hydra_core`, `unifi_sdio`, `nac_csr_link`, ...), `nac-csrd` (virtio-serial `nac-csr`), host idle chip | `nac-csr`, `nac-csrd`, `nac-emu` | [bluetooth-wifi-chip.md](bluetooth-wifi-chip.md) |
| Apple authentication chip | `/dev/i2c-3` (`/dev/spidev1.0` on the unit), reset GPIO | `nac-mfid` (`/dev/nac-i2c-3`, `/dev/nac-gpio`, virtio-serial `nac-mfi`), host software chip with the user's own identity; `carplay-hash` (SHA-256 for the newer chip generation) | `nac-mfi`, `nac-mfid`, `carplay-hash` | [carplay-chip.md](carplay-chip.md) |
| GNSS receiver & inertial sensors | `/dev/ttymxc2` (SiRF binary), `/dev/pps_timestamp`, GNSS GPIOs, `/dev/gyro` & accelerometer on I2C bus 0 | `nac-positioning` guest kernel driver, `nac-gnssd` (virtio-serial `nac-position`), host position owner | `nac-gnss`, `nac-gnssd` | [positioning.md](positioning.md) |
| Raw NAND flash | `/dev/mtd0` (`nba`, 4 KiB + 224 B OOB), `/dev/mtd1` (`oops`), `/dev/mtd2` (`ubi`: rootfs, persist, rwdata, overlay) | `nac-nand` MTD-over-block kernel driver over `virtio-blk-pci` image + `nac-ubi-sysfs` | `nac-image`, `nac-emu`, `nac-init` | [nand.md](nand.md) |
| eMMC & navigation maps | `/dev/mmcblk1` (`/dev/emmc`: ImageIO raw, RO/RW datastores), `/media/datastore/nav` | QEMU `emmc` on second `sdhci-pci` host + read-only ext2 map image over `virtio-blk-pci` | `nac-image`, `nac-firmware`, `nac-emu`, `nac-init` | [emulator.md](emulator.md), [firmware-update.md](firmware-update.md) |
| Image I/O & exchange data | Factory boot records, hardware info, secured coding in NBA; `/proc/oip/ssw/shm_access` | Host NBA factory provisioning (`nac-image::factory`), `nac-init` handover to `nac-shm-access` driver | `nac-iio`, `nac-image`, `nac-init` | [imageio.md](imageio.md) |
| CAAM key sealing & EFS | `caam_blob` sysfs blob, `cbc(aes_blob)`, eCryptfs `blob_key`, `/dev/crypto` | Per-machine master key via QEMU `fw_cfg`, `caam-blob` & `ecryptfs-blob-key` kernel patches, `cryptodev` | `nac-emu` | [caam.md](caam.md) |
| SoC GPIOs & I2C buses | Seven GPIO banks via sysfs/gpiolib; four `/dev/i2c-*` buses and `/proc/device-tree/i2c-config` | `nac-gpio` (`/dev/nac-gpio` peripheral wire) and `nac-i2c` (`/dev/nac-i2c-*` user-space bus hosts) | `nac-gpio`, `nac-i2c`, `guest-daemon` | [gpio.md](gpio.md), [i2c.md](i2c.md) |
| Low-voltage detector & thermal | `/dev/vlow` (emergency flash page & supply events), thermal zone 0 (`imx_thermal_zone`) | `vlow_handler` kernel driver (driven from VUC link `supply` commands) and `nac-soc-thermal` driver (steady 45 °C) | `nac-vuc`, `nac-vucd` | [vlow.md](vlow.md), [thermal.md](thermal.md) |
| Continental kernel devices | `/dev/watchdog`, `/dev/conti_kmod_tracing`, `/dev/conti_usbdiag` | `conti_wdog` (lifesign watched by `nac-vucd`), `conti_kmod_tracing`, `conti_usbdiag` kernel drivers | `nac-vuc`, `nac-vucd` | [conti-devices.md](conti-devices.md) |
| Onboard USB hub & host USB | USB4604 hub & Hub Feature Controller on Bus 3; physical USB devices on Bus 1/2 (`usbmgr`) | Two `qemu-xhci` controllers; `nac-usb-hub` over `usb-redir`; `nac-usb` (`usbipd-win`, WinUSB for iPhones, + `usb-redir` QMP hot-plug on Windows) | `nac-usb-hub`, `nac-usb`, `nac-link`, `nac-emu` | [usb.md](usb.md) |
| Telematics box (ATB / BTA) | USB CDC Ethernet (`usb0`), private subnet, MQTT client to head-unit broker | Host `nac-atb` over QEMU `usb-redir`, gated slirp network, MQTT client, cockpit roof buttons | `nac-atb`, `nac-link`, `nac-emu`, `nactwin` | [atb.md](atb.md), [connectivity.md](connectivity.md) |
| Factory station & debug UART | Factory Ethernet (`usb0`) + FTP server (`ups-loader`); debug console (`/dev/ttymxc0`) | `nac-factory` (smoltcp + FTP over `virtio-net-pci` / QEMU `stream` netdev); QEMU 16550 `ttyS0` aliased to `ttymxc0` on cockpit laptop | `nac-factory`, `nac-link`, `nac-emu`, `nactwin` | [emulator.md](emulator.md), [dashboard.md](dashboard.md) |

## 4. Boot and lifecycle sequence

Just like the real unit, a brand-new machine progresses through three distinct boot modes chosen by
the host's bootloader logic (`nac-emu::bootloader`): **FactoryLoad** (once, to provision
persistence resource tables), **Update** (whenever the eMMC is blank or a new firmware image is
supplied), and **Normal** (production). QEMU runs with `-no-reboot`, so every guest reboot returns
control to the host, which picks the next boot mode and relaunches QEMU cleanly.

Once production boots, the simulated BSI (`nactwin::bsi`) and the emulated VUC power state machine
(`nac-vuc::power`) drive the firmware's application modes (`Booting` → `UserOn` / `VisualOff` →
`Shutdown` → `PowerOff`), matching the real vehicle's wake, ignition-off, economy-mode, and
standby transitions.

![Sequence diagram of nactwin's boot modes and VUC power lifecycle across nactwin/BSI, QEMU q35, nac-init, ARMv7 firmware, and nac-vucd: optional Stage 1 FactoryLoad, optional Stage 2 Update, and Stage 3 production boot through Booting, UserOn, VisualOff, Shutdown, and PowerOff](diagrams/boot-and-lifecycle.svg)

Source: [boot-and-lifecycle.mmd](diagrams/boot-and-lifecycle.mmd)

Additional lifecycle details:

- **Instant resume & power cut:** Switching START/STOP back on before the BSI bus sleep timer
  expires moves the unit straight from `VisualOff` back to `UserOn` without rebooting. Holding
  START/STOP for three seconds after ignition off drops the supply line on `/dev/vlow` and cuts
  power immediately (see [vuc.md](vuc.md#ignition) and [vlow.md](vlow.md)).
- **Watchdog & automated verification:** If systemd stops petting `/dev/watchdog` or a VUC startup
  timer expires, the emulated VUC resets the unit just like the real car (configurable to log-only
  via `--watchdog log`). The `nac-check` tool (`make check-lifecycle`) exercises this entire
  fresh-unit sequence from `FactoryLoad` through `Update` to a sustained production HMI hold (see
  [emulator.md](emulator.md#running-it)).

## 5. What runs where

nactwin keeps a sharp boundary between what we build and what comes from the firmware update, and
between native execution and ARM translation:

![Execution boundary diagram showing what runs on the Host PC (nactwin, host crates, QEMU, ANGLE), inside the VM's native x86-64 zone (Linux 6.6 kernel, guest daemons, static qemu-arm), and inside the VM's ARMv7 user-space zone (our graphics shims and overlay alongside the unchanged NAC firmware), with the interfaces between them](diagrams/what-runs-where.svg)

Source: [what-runs-where.mmd](diagrams/what-runs-where.mmd)

| Execution zone | Ours (nactwin) | Firmware's (unchanged) |
|---|---|---|
| **Host PC** (Windows / Linux) | `nactwin` (cockpit UI, sidebar, BSI model, `nac-cluster`, car position owner), `nac-emu` (`nac-boot`), `nac-image`, `nac-firmware` (`nac-unpack`), `nac-broadcast`, `nac-csr`, `nac-mfi`, `nac-iphone`, `nac-atb`, `nac-usb-hub`, `nac-usb` (Windows), `nac-factory`, `nac-check`, bundled QEMU and ANGLE (Windows) | Decrypted update inputs on disk only (`rootfs.fsn`, `tsw.fsn`, update seed/medium, map image) |
| **VM — x86-64 kernel** (Linux 6.6) | Kernel config (`nac-common.config`, `nac-x86_64.config`), all patches in `emu/kernel/series` (`nac-nand`, `nac-audio`, `nac-i2c`, `nac-gpio`, `nac-positioning`, `caam-blob`, `ecryptfs-blob-key`, `nac-usb-device`, `vlow_handler`, `nac-shm-access`, `nac-vuc-bus`, `nac-soc-thermal`, `conti_*`, `nac-ubi-sysfs`, `nac-wext`, `x86-dtb`, `qemu-setup-dtb`), CSR modules, and `cryptodev` | None (the unit's Linux 3.10 kernel and `.ko` binaries never run) |
| **VM — Native x86-64 user space** | `nac-init`, patched static `qemu-arm`, the seven static musl hardware daemons (`nac-vucd`, `nac-lvdsd`, `nac-diranad`, `nac-gnssd`, `nac-csrd`, `nac-mfid`, `nac-usbd`), and x86-64 guest test tools (`nac-vlow-test`, `nac-gpio-test`, `nac-sound-test`, `nac-mfi-test`) | None |
| **VM — ARMv7 user space** (under `qemu-arm`) | Four ARMv7 replacement/shim shared libraries linked against the firmware's EGLIBC 2.11 (`sw-output` with `blit`/`fbdev`/`guest-runtime`, `soft-gpu` with `guest-runtime` + Mesa, `soft-video` and `carplay-hash` with `guest-runtime`), ARMv7 tools (`nac-bench`, `probe`), and the overlayfs emulation units/udev rules (`nac-image::emulation`) | Everything from `rootfs.fsn`, eMMC datastores, and the update system: `early-init`, systemd 204, D-Bus, GENIVI services, `winston`, Qt 5 HMI, TomTom navigation (`GenKit`, `NavKitApp`), Cinemo media engine, `brsCore`, `avDiranaBoot`, Synergy BT/Wi-Fi stacks, `usbmgr`, `TelematicBoxManagerSvc`, ConnMan, `ups-loader` |

Two design rules explain why the boundary sits here:

- **Why the four shared libraries are ARMv7 while the seven daemons are x86-64:** `sw-output`,
  `soft-gpu`, `soft-video` and `carplay-hash` are shared libraries loaded directly into ARMv7
  firmware processes (`winston`, Qt Quick, TomTom navigation, Cinemo), so they must match the
  firmware's ARMv7 soft-float EGLIBC ABI. The seven hardware daemons are independent processes talking
  only to the kernel and virtio-serial ports, so running them as native x86-64 musl binaries avoids
  translation overhead completely.
- **Why the firmware image stays untouched:** Every emulator unit, udev rule, replacement library,
  and configuration override is applied in the overlayfs writable layer by `nac-image::emulation`
  and tracked by `installed.manifest` (see [emulator.md](emulator.md#overlay-manifest)). Removing
  an override from the overlay restores the firmware's original file cleanly on the next boot.

## 6. Why this architecture: measurements

nactwin started on full-system ARM emulation (`qemu-system-arm` MT-TCG, archived on the
`system-emulation` branch at `a297e85`). Four TCG vCPUs already outpaced a real i.MX6 Quad on raw
CPU compute, yet booting the firmware took minutes, watchdog timers tripped, and guest load
climbed past 20–40. Microbenchmarks isolated why: full-system TCG spent its time inside the
emulated MMU, SoftTLB misses, context switches, page faults, and kernel-boundary copies. Moving
the Linux 6.6 kernel onto a native hypervisor-accelerated x86-64 VM and translating only ARMv7
user space with static `qemu-arm` keeps raw compute only ~1.2×–1.5× faster while accelerating
kernel/MMU primitives by **67×–222×** and UBIFS flash writes by **4.2×**.

![Horizontal bar chart showing nactwin VM speedups over archived System TCG: modest 1.2x to 4.8x gains on CoreMark, memory copy, raw UBI, fork+exec, DRAM latency, UBI attach, UBIFS write, and getpid contrasted against massive 67x to 222x speedups on context switches, tmpfs reads, mmap page faults, and tmpfs writes](diagrams/architecture-speedup.svg)

Source: [architecture-speedup.mmd](diagrams/architecture-speedup.mmd)

*Environment:* 16-core/24-thread Intel Core i9-12900K (Windows 11; NVIDIA GeForce RTX 5080 for GPU
rows); bundled QEMU `11.1.94` (`qemu-system-arm` `-M virt,highmem=off -cpu cortex-a15 -accel
tcg,thread=multi -smp 4 -m 2048` on archived `system-emulation` `a297e85`; `qemu-system-x86_64`
`-M q35 -accel whpx -cpu host -smp 4` with `-m 2048` for the static `qemu-arm` `11.1.4` WHPX
prototype and `-m 3072` for `nactwin VM` `0960679` running custom static-pie `qemu-arm` `11.2.0`
`-cpu cortex-a9 -B 0`, 32 MiB translation cache); Linux `6.6.165` (`CONFIG_PREEMPT`,
`CONFIG_CGROUP_FAVOR_DYNMODS`); `nac-bench` with CoreMark v1.02 (`clang 23.1.4 -O3 -mcpu=cortex-a9
-mfloat-abi=soft -ffreestanding -fno-unwind-tables -fno-asynchronous-unwind-tables`, `Heap`, 2K,
≥ 10 s); Mesa `24.3.4` + `virglrenderer` `1.3.0` + ANGLE D3D11 for GPU rows. All `nactwin VM`
`nac-bench` rows and both eras' NAND/UBI rows below were measured fresh on `0960679` vs `a297e85`
(idle guest, with two other QEMU VMs active on the 24-thread host at ~20% total CPU, whereas the
archived `System TCG` and `WHPX prototype` `nac-bench` baselines ran on an otherwise idle host);
ratios show speedup (`> 1×` = faster). See [emulator.md#performance](emulator.md#performance) for
the full `nac-bench` table and EEMBC CoreMark reference citations.

### CPU

| Test | Unit | i.MX6Q ref | System TCG (archived) | WHPX prototype | nactwin VM (today) | VM / TCG |
|---|---|---:|---:|---:|---:|---:|
| `coremark_1t` | iter/s | 2,342–2,952 @ 996 MHz *(inf.)* / 2,822–3,556 @ 1.2 GHz *(inf.)* | 8,030 | 11,056 | **11,721** | **1.46×** |
| `coremark_4t` | iter/s | **10,371** *(pub.)*–11,807 *(inf.)* @ 996 MHz / 12,495–14,225 @ 1.2 GHz *(inf.)* | 31,451 | 41,422 | **39,068** | **1.24×** |

### Memory

| Test | Unit | i.MX6Q ref *(inf.)* | System TCG (archived) | WHPX prototype | nactwin VM (today) | VM / TCG |
|---|---|---:|---:|---:|---:|---:|
| `mem_bw_read` | MB/s | ~1,200–2,500 DDR3 | 5,334 | 9,538 | **9,108** | **1.71×** |
| `mem_bw_copy` | MB/s | ~1,200–2,500 STREAM Copy | 6,614 | 13,425 | **12,649** | **1.91×** |
| `mem_lat_l1` | ns/op | ~1–4 | 3.49 | 1.97 | **1.98** | **1.76×** |
| `mem_lat_dram` | ns/op | ~100–150 DDR3 | 195.4 | 47.1 | **83.6** | **2.34×** |

Running ~150 ARMv7 firmware processes (~1,000 threads) each inside its own `qemu-arm` process
introduced a second architectural trade-off: per-process JIT and QOM memory overhead. The physical
unit has **2 GB DDR3** ([hardware.md](hardware.md)), whereas unpatched `qemu-arm` consumed
3,286 MiB PSS (90% interpreter overhead) and OOM-killed the HMI even on a 4 GiB VM. Sharing
read-only `cp_regs` across threads (`-83%` per-thread heap: 725 → 121 KiB/thread), removing the
firmware's ARM32 `vm.lowmem_reserve_ratio` (which locked 494 MiB of x86-64 `DMA32`), capping glibc
arenas at two, shrinking the initial QHT and jump cache, setting `ARM_MAX_VQ=1`, and keeping
`MADV_DONTNEED` + `malloc_trim(0)` reclamation on flush cut interpreter overhead while keeping
upstream's **128 MiB** translation cache so heavy processes (up to 109 MiB in `NavigationApp` with
maps loaded) never flush or retranslate during boot. The shipped default VM RAM is **5 GiB**
(`--memory 5120`: the unit's 2 GB plus the emulation's overhead, leaving >1 GiB headroom above the
3,096 MiB peak guest working set and ~3,978 MiB peak host QEMU RSS):

| VM memory configuration (complete media, `t = 200 s`) | VM RAM | Total PSS | `MemAvailable` (min / end) | TB flushes / retrans. | Runup / Busy CPU | OOM kills |
|---|---:|---:|---:|---:|---:|---:|
| Unpatched `qemu-arm` 11.2.0 (`t = 140 s`, pre-OOM, no maps) | 4 GiB | 3,286 MiB | 11 MiB | 0 / 0 | — | **Yes** (`RadioApp` @ 141 s) |
| Tier 1 (shared `cp_regs`, `M_ARENA_MAX=2`, dropped ARM reserve, no maps) | 4 GiB | 3,137 MiB | 777 MiB *(end)* | 0 / 0 | — | 0 (OOM at 2 GiB) |
| Tier 2 with 16 MiB TB cap (rejected: `AudioManager`/nav timeouts, no maps) | 2 GiB | 1,746 MiB | 105 / 147 MiB | — | 45.6 s / 545.0 s | 0 |
| Tier 2 with 32 MiB TB cap (with maps, 6 GiB test VM) | 6 GiB | 2,315 MiB | 3,591 / 3,628 MiB | 40 / +1.72M (+31%) | 67.5 s / 252.6 s | 0 |
| Tier 2 with 64 MiB TB cap (with maps, 6 GiB test VM) | 6 GiB | 2,702 MiB | 3,200 / 3,222 MiB | 7 / +408k (+7.4%) | 66.9 s / 250.1 s | 0 |
| **Shipped default (Tier 1 + Tier 2 reclaim, 128 MiB cache; measured at 6 GiB)** | **5 GiB** *(default)* | **3,049 MiB** | **2,856 / 2,857 MiB** *(at 6 GiB)* | **0 / 0** | **66.1 s / 245.8 s** | **0** |

The `66.1–67.5 s` runup times in the 32 / 64 / 128 MiB rows above were all measured on fresh first
production boots before the last-used application file had been persisted, so all three hit the
firmware-native 50 s fallback race. On warm subsequent boots (the required baseline for boot-time
comparisons), the shipped 5 GiB / 128 MiB cache defaults reach early HMI runup completion in
**17.1–20.7 s** (`0/6` stalls; see [emulator.md#performance](emulator.md#performance)).

Kernel KSM was also measured and left disabled: default KSM saved only 5.6 MiB net after 186 s,
and aggressive KSM cost 25–46 CPU-seconds for 81–89 MiB without preventing OOM.

### Syscalls and OS primitives

| Test | Unit | System TCG (archived) | WHPX prototype | nactwin VM (today) | Proto / TCG | VM / TCG |
|---|---|---:|---:|---:|---:|---:|
| `sys_getpid` | ns/op | 966 | 227 | **200** | 4.26× | **4.82×** |
| `sys_ctx_switch` (CPU 0) | µs/op | 122.8 | 1.61 | **1.84** | 76× | **66.8×** |
| `sys_fork_exec` | ms/op | 14.14 | 5.97 | **6.19** | 2.37× | **2.28×** |
| `sys_mmap_fault` | µs/op | 135.4 | 0.740 | **0.650** | 183× | **208×** |
| `sys_tmpfs_write` | MB/s | 65.5 | 16,601 | **14,511** | 253× | **222×** |
| `sys_tmpfs_read` | MB/s | 102.4 | 20,169 | **17,086** | 197× | **167×** |

Dynamic `qemu-arm` 9.2.4 (23 shared libraries) took 10.51 ms per `fork+exec` in the early WHPX
prototype (1.35× TCG); building `qemu-arm` as a single static-pie binary cut interpreter startup by
~41% to 6.19 ms (2.28× TCG).

### Storage (NAND, UBI, UBIFS, and eMMC)

NAND/UBI rows were measured fresh on identical idle guests using a 1 GiB `nac-nand` image
(4 KiB + 224 B OOB pages, 256 KiB eraseblocks, 992 MiB UBI partition) and a 64 MiB
low-compressibility payload (`67,108,864` bytes from `/dev/ubi0_51`, `bs=256 KiB`, `sync` included
in write timing, `echo 3 > /proc/sys/vm/drop_caches` before reads; UBIFS stored 53.5 MiB on flash,
confirming real NAND writes rather than zero-compression):

| Storage operation | Unit | System TCG (`a297e85`) | nactwin VM (`0960679`) | VM / TCG |
|---|---|---:|---:|---:|
| First-boot NAND format + 356 MiB `rootfs` + 39 MiB `tsw` (`nac-init`) | s | 82.6 | **32.0** | **2.58×** |
| Warm-boot `nac-init` preparation (fastmap + overlay) | s | 2.4 | **0.8** | **3.00×** |
| UBI attach — cold full scan (3,968 PEBs, no fastmap) | s | 2.17 | **0.75** | **2.88×** |
| UBI attach — warm fastmap (`ubi.fm_autoconvert`) | s | 0.29 | **0.10** | **2.92×** |
| UBIFS sequential write + `sync` (64 MiB, `/dev/ubi0_60`) | MB/s | 3.56 | **15.08** | **4.23×** |
| UBIFS sequential read (64 MiB, cold after `drop_caches`) | MB/s | 11.86 | **39.24** | **3.31×** |
| Raw UBI sequential write + `sync` (`ubiupdatevol`, 64 MiB) | MB/s | 11.49 | **24.23** | **2.11×** |
| Raw UBI sequential read (`dd`, 64 MiB, cold after `drop_caches`) | MB/s | 14.13 | **27.85** | **1.97×** |
| eMMC ext4 write (historical TCG) / update speech-bundle extract (VM) | MB/s | ~12 | ~6.6–7.7 *(tar extract)* | — |

Raw UBI scales by ~2× because `nac-nand` commits every 4 KiB page + OOB synchronously over
`virtio-blk`. UBIFS gains **3.3×–4.2×** because its in-kernel CRC32, LZO compression, and B-tree
indexing execute natively on x86-64 rather than under ARM TCG; on the VM, UBIFS cold read even
outpaces raw UBI read because UBIFS reads 16% fewer flash bytes (53.5 vs 64 MiB) with page-cache
readahead while running LZO decompression and CRC32 natively. Heavy host-side bulk work (creating
the 1 GiB erased NAND image in ~1 s, building the 1.3 GB update medium in ~15 s, and packing the
10.5 GB Europe map into an ext2 image in ~25 s) stays on the host rather than crossing the emulated
eMMC bus.

### GPU and 3D rendering

Measured on the archived 4-core System TCG baseline on Windows 11 + RTX 5080 (ANGLE D3D11 +
`virglrenderer` 1.3.0 + Mesa 24.3.4; see [gpu-acceleration.md](gpu-acceleration.md#measured-performance)
for the Linux host comparison and the ANGLE idle-flush fence-kick patch that turned 2,681 ms
readbacks into 7.36 ms):

| Workload | `softpipe` (CPU) | `virgl` (host GPU) | Speedup |
|---|---:|---:|---:|
| 800×480 ES 2.0 triangle render + `glFinish()` | 391.3 ms (2.6 FPS) | 2.4–4.0 ms | ~100×–160× |
| 800×480 `glReadPixels` (`virgl` unpatched: 2,681 ms) | 498.7 ms (2.0 FPS) | **7.36 ms** *(with fence-kick)* | **67.8×** *(364× vs unpatched)* |
| `RadioApp` Qt Quick FM slider drag (`eglSwapBuffers` median) | 202.0 ms (~5 FPS) | **16.0 ms (~60 FPS)** | **12.6×** |
| `HMIInternalApplication` (`eglSwapBuffers` steady / 1st frame) | 129.5 / 1,571 ms | **42.0 / 241 ms** | **3.1× / 6.5×** |
| TomTom `GenKit` 3D map engine (steady median / min) | did not reach 1st swap in 3.5 min | **54.5 ms** (min 15 ms) | — |
| TomTom `NavigationApp` UI (steady median / min) | did not reach 1st swap in 3.5 min | **68.0 ms** (min 17 ms) | — |

### Boot milestones, services, and lifecycle

Before moving to user mode, kernel tuning on archived System TCG eliminated `HIGHMEM`
(`CONFIG_VMSPLIT_1G`, commit `eea1cd0`, which still left `SOC_READY` at 12.6–25.0 s from kernel
`base running`) and fixed 11.9 s PID 1 cgroup v1 RCU stalls (`CONFIG_PREEMPT` +
`CONFIG_CGROUP_FAVOR_DYNMODS`, commit `a297e85`, now also enabled in `nac-common.config`). Switching
to the user-mode VM cut heavy service startup by **3.4×–8.4×**, dropped guest boot load from
22–46 to ~4, and brought visual HMI startup under one minute. The table below compiles historical
archived-TCG boot runs alongside 3–4 GiB `nactwin VM` runs (`4a1958e`–`bc4fac3`; see the Storage
table above for fresh `0960679` vs `a297e85` `nac-init` timings):

| Milestone / service | System TCG (archived) | WHPX prototype *(no devices)* | nactwin VM (today) | Speedup |
|---|---:|---:|---:|---:|
| Minimal kernel boot to idle initramfs | 1.79 s | 1.12 s | — | 1.6× *(proto)* |
| Kernel `base running` (`conti-wdog-proxy`) | 5.7–12.6 s | — | **5.8–6.1 s** | ~1.0×–2.1× |
| `SOC_READY_TIMEOUT` (`nac-vucd` → `c1 00`, 10 s limit) | 5.3–9.7 s *(frequent 10 s resets)* | — | **4.1–4.2 s** *(0 resets, +5.8 s margin)* | ~1.3×–2.4× |
| `FAST_SHUTDOWN_TIMEOUT` (12 s limit) | 4.1–12.0 s | — | **2.6–4.8 s** | ~1.6×–2.5× |
| `dlt-daemon` socket listening | 18.2–24.6 s | 7.5 s | — | 2.4×–3.3× *(proto)* |
| `ovip-core-ssw-application-framework` (Qt5) | 20.7 s | 3.3 s | — | **6.2×** *(proto)* |
| `ovip-core-sound-generator` | 30.5 s | 3.6 s | — | **8.4×** *(proto)* |
| `ovip-core-soundgen-waitmsg` | 23.8 s | 7.0 s | — | **3.4×** *(proto)* |
| `oip-ssw-unique-machine-id` | 22.0 s | 5.4 s | — | **4.1×** *(proto)* |
| `ovip-core-ssw-carinfo` / `node-health-monitor` | 14.0 / 11.5 s | 2.8 / 2.3 s | — | **5.0× / 4.9×** *(proto)* |
| `media-audiomanager` (10 s start timeout) | timed out @ 10 / 21.8 s | 2.9 s | **8.9–9.5 s** *(0 timeouts)* | >2.3× |
| `pulseaudio` / `keyprovider` | 13.0–20.1 / 7.9–13.4 s | — | **7.0–7.9 / 3.7–5.5 s** | ~1.9×–2.6× |
| Language + cluster calibration install (1st prod) | 59.1 s stock (11.1 s opt.) | — | **1.3 s** | **8.6×** *(46× vs stock)* |
| Guest 1-min load average at boot | 22–46 peak | ~4 (`3.84`) | — | ~6×–10× lower |
| `systemd-analyze` total boot | ~4m56s *(unfinished @ user-on)* | — | **32.7 s** *(0 failed units)* | ~9.0× |
| Firmware `HMI ready` (`c1 0f 01`, guest monotonic) | 33.0 s *(42–166 s host)* | — | **23.1 s** | 1.4× |
| HMI runup marker (warm boot: 5 GiB / 128 MiB defaults; earlier 3–4 GiB / 32 MiB) | — | — | **17.1–20.7 s** *(0/6 stalls)* / **31.5–34.3 s** | — |
| Visual FM Radio screen visible (host elapsed) | ~2m02s–4m31s | — | **46.2 s** | **2.6×–5.9×** |
| Fresh-unit `FactoryLoad` stage | 3m01s *(quiet `a297e85`; 3m53s–6m03s earlier)* | — | 2m32s–4m06s *(shared host)* | ~0.8×–1.2× |
| Fresh-unit `Update` stage | 7m44s *(quiet `a297e85`; 8m08s–9m58s earlier)* | — | 6m15s–9m38s *(shared host)* | ~0.8×–1.2× |

`FactoryLoad` and `Update` remain close between eras because `Update` is dominated by synchronous
eMMC speech-bundle extraction (~6.6–7.7 MB/s) rather than guest CPU; production boot, service
responsiveness, and watchdog margin are where the user-mode VM transforms the experience. Boot-time
comparisons should always use a warm subsequent production boot rather than the first boot after
install (see [emulator.md#performance](emulator.md#performance)).
