# Architecture

nactwin runs the original Continental NAC Wave 2 ARMv7 firmware unchanged inside a
hypervisor-accelerated virtual machine of the host's own architecture, replacing every piece of car
hardware with a self-contained emulated component. This document maps the real head unit onto
nactwin's layers, traces one request across the stack, catalogues every emulated component, walks
through the boot and power lifecycle, and shows what runs where.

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
| Digital audio (ESAI & SSI) | ALSA cards `imxesai`, `soundbluetooth`, `soundtexttospee`, `soundsoundgener`, `snd-aloop` | `nac-audio` guest kernel driver backed by QEMU `virtio-sound-pci` | `nac-emu` | [sound.md](sound.md) |
| Bluetooth & Wi-Fi (CSR9300) | `/dev/ptap` (BCSP/BCCMD/HCI), `/dev/unifi0`, `/dev/unifiudi0`, `unifi0`/`unifi1` (WEXT), `/proc/driver/unifi0`, GPIOs | 9 Hydra/UniFi kernel modules (`hydra_core`, `unifi_sdio`, `nac_csr_link`, ...), `nac-csrd` (virtio-serial `nac-csr`), host idle chip | `nac-csr`, `nac-csrd`, `nac-emu` | [bluetooth-wifi-chip.md](bluetooth-wifi-chip.md) |
| GNSS receiver & inertial sensors | `/dev/ttymxc2` (SiRF binary), `/dev/pps_timestamp`, GNSS GPIOs, `/dev/gyro` & accelerometer on I2C bus 0 | `nac-positioning` guest kernel driver, `nac-gnssd` (virtio-serial `nac-position`), host position owner | `nac-gnss`, `nac-gnssd` | [positioning.md](positioning.md) |
| Raw NAND flash | `/dev/mtd0` (`nba`, 4 KiB + 224 B OOB), `/dev/mtd1` (`oops`), `/dev/mtd2` (`ubi`: rootfs, persist, rwdata, overlay) | `nac-nand` MTD-over-block kernel driver over `virtio-blk-pci` image + `nac-ubi-sysfs` | `nac-image`, `nac-emu`, `nac-init` | [nand.md](nand.md) |
| eMMC & navigation maps | `/dev/mmcblk1` (`/dev/emmc`: ImageIO raw, RO/RW datastores), `/media/datastore/nav` | QEMU `emmc` on second `sdhci-pci` host + read-only ext2 map image over `virtio-blk-pci` | `nac-image`, `nac-firmware`, `nac-emu`, `nac-init` | [emulator.md](emulator.md), [firmware-update.md](firmware-update.md) |
| Image I/O & exchange data | Factory boot records, hardware info, secured coding in NBA; `/proc/oip/ssw/shm_access` | Host NBA factory provisioning (`nac-image::factory`), `nac-init` handover to `nac-shm-access` driver | `nac-iio`, `nac-image`, `nac-init` | [imageio.md](imageio.md) |
| CAAM key sealing & EFS | `caam_blob` sysfs blob, `cbc(aes_blob)`, eCryptfs `blob_key`, `/dev/crypto` | Per-machine master key via QEMU `fw_cfg`, `caam-blob` & `ecryptfs-blob-key` kernel patches, `cryptodev` | `nac-emu` | [caam.md](caam.md) |
| SoC GPIOs & I2C buses | Seven GPIO banks via sysfs/gpiolib; four `/dev/i2c-*` buses and `/proc/device-tree/i2c-config` | `nac-gpio` (`/dev/nac-gpio` peripheral wire) and `nac-i2c` (`/dev/nac-i2c-*` user-space bus hosts) | `nac-gpio`, `nac-i2c`, `guest-daemon` | [gpio.md](gpio.md), [i2c.md](i2c.md) |
| Low-voltage detector & thermal | `/dev/vlow` (emergency flash page & supply events), thermal zone 0 (`imx_thermal_zone`) | `vlow_handler` kernel driver (driven from VUC link `supply` commands) and `nac-soc-thermal` driver (steady 45 °C) | `nac-vuc`, `nac-vucd` | [vlow.md](vlow.md), [thermal.md](thermal.md) |
| Continental kernel devices | `/dev/watchdog`, `/dev/conti_kmod_tracing`, `/dev/conti_usbdiag` | `conti_wdog` (lifesign watched by `nac-vucd`), `conti_kmod_tracing`, `conti_usbdiag` kernel drivers | `nac-vuc`, `nac-vucd` | [conti-devices.md](conti-devices.md) |
| Onboard USB hub & host USB | USB4604 hub & Hub Feature Controller on Bus 3; physical USB devices on Bus 1/2 (`usbmgr`) | Two `qemu-xhci` controllers; `nac-usb-hub` over `usb-redir`; `nac-usb` (`usbipd-win` + `usb-redir` QMP hot-plug on Windows) | `nac-usb-hub`, `nac-usb`, `nac-link`, `nac-emu` | [usb.md](usb.md) |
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
| **Host PC** (Windows / Linux) | `nactwin` (cockpit UI, sidebar, BSI model, `nac-cluster`, car position owner), `nac-emu` (`nac-boot`), `nac-image`, `nac-firmware` (`nac-unpack`), `nac-broadcast`, `nac-csr`, `nac-atb`, `nac-usb-hub`, `nac-usb` (Windows), `nac-factory`, `nac-check`, bundled QEMU and ANGLE (Windows) | Decrypted update inputs on disk only (`rootfs.fsn`, `tsw.fsn`, update seed/medium, map image) |
| **VM — x86-64 kernel** (Linux 6.6) | Kernel config (`nac-x86.config`), all patches in `emu/kernel/series` (`nac-nand`, `nac-audio`, `nac-i2c`, `nac-gpio`, `nac-positioning`, `caam-blob`, `ecryptfs-blob-key`, `vlow_handler`, `nac-shm-access`, `nac-vuc-bus`, `nac-soc-thermal`, `conti_*`, `nac-ubi-sysfs`, `nac-wext`, `x86-dtb`, `qemu-setup-dtb`), CSR modules, and `cryptodev` | None (the unit's Linux 3.10 kernel and `.ko` binaries never run) |
| **VM — Native x86-64 user space** | `nac-init`, patched static `qemu-arm`, the five static musl hardware daemons (`nac-vucd`, `nac-lvdsd`, `nac-diranad`, `nac-gnssd`, `nac-csrd`), and x86-64 guest test tools (`nac-vlow-test`, `nac-gpio-test`) | None |
| **VM — ARMv7 user space** (under `qemu-arm`) | Three ARMv7 replacement/shim shared libraries linked against the firmware's EGLIBC 2.11 (`sw-output` with `blit`/`fbdev`/`guest-runtime`, `soft-gpu` with `guest-runtime` + Mesa, `soft-video` with `guest-runtime`), ARMv7 tools (`nac-bench`, `probe`), and the overlayfs emulation units/udev rules (`nac-image::emulation`) | Everything from `rootfs.fsn`, eMMC datastores, and the update system: `early-init`, systemd 204, D-Bus, GENIVI services, `winston`, Qt 5 HMI, TomTom navigation (`GenKit`, `NavKitApp`), Cinemo media engine, `brsCore`, `avDiranaBoot`, Synergy BT/Wi-Fi stacks, `usbmgr`, `TelematicBoxManagerSvc`, ConnMan, `ups-loader` |

Two design rules explain why the boundary sits here:

- **Why the three shared libraries are ARMv7 while the five daemons are x86-64:** `sw-output`,
  `soft-gpu`, and `soft-video` are shared libraries loaded directly into ARMv7 firmware processes
  (`winston`, Qt Quick, TomTom navigation, Cinemo), so they must match the firmware's ARMv7
  soft-float EGLIBC ABI. The five hardware daemons are independent processes talking only to the
  kernel and virtio-serial ports, so running them as native x86-64 musl binaries avoids translation
  overhead completely.
- **Why the firmware image stays untouched:** Every emulator unit, udev rule, replacement library,
  and configuration override is applied in the overlayfs writable layer by `nac-image::emulation`
  and tracked by `installed.manifest` (see [emulator.md](emulator.md#overlay-manifest)). Removing
  an override from the overlay restores the firmware's original file cleanly on the next boot.
