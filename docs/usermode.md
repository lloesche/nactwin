# User mode

The emulator's second way of running the firmware. The firmware's ARM processes run under
`qemu-arm`, QEMU's user-mode emulator, inside a virtual machine of the host's own architecture
with our own Linux kernel, accelerated by the host's hypervisor (WHPX on Windows, KVM on Linux).
System emulation, the whole unit in `qemu-system-arm` ([emulator.md](emulator.md)), stays as the
fallback for hosts without one. This document is the design: the boundary between the two
backends, how each emulated part attaches in the virtual machine, the boot, what the firmware
sees, and the hosts. See [Status](#status) for what exists.

## Why

Raw CPU speed is not the emulator's bottleneck (see [emulator.md](emulator.md#performance), whose
user-mode column is a benchmark under a native Linux kernel): system emulation spends its time in
the emulated MMU, page faults, context switches and kernel copies. In user mode the kernel runs
natively in the virtual machine, so only the firmware's user-space instructions are translated.
Measured in the machine this design builds on (WHPX, a static `qemu-arm` 11.1, the firmware's own
userland booting): `fork`+`exec` 2.4× faster than system emulation, context switches 76×, page
faults 183×, tmpfs I/O 200× to 250×; the firmware's heavy services start 3.4× to 8.4× sooner
(the HMI's application framework in 3.3 s instead of 20.7 s), with a guest load of about 4
instead of 22 to 46.

## The backend boundary

`nac-emu` starts a machine in one of two backends. Everything outside the backend stays as it is:
the machine's inputs (NAND, eMMC, firmware images), its loopback ports and links, the QMP control,
the console log, the start sequence through the host's bootloader, the run folder's lock and pid
file. The `nactwin` app and `nac-check` see the same [`Machine`](../crates/nac-emu/src/lib.rs)
either way.

### The interface

```rust
/// How the firmware's ARM code runs (`nac-boot --emulation system|user`, the app's settings).
pub enum Emulation { System, User }

/// What runs, resolved from the preference when the machine starts (crate-private).
enum Backend {
    /// The whole unit emulated: `qemu-system-arm`, QEMU's `virt` board, TCG.
    System,
    /// A virtual machine of the host's architecture under its hypervisor, running our kernel;
    /// the firmware's processes run under `qemu-arm`.
    User(HostAccel),
}
```

The pair mirrors [`Gpu`](../crates/nac-emu/src/gpu.rs) and its crate-private `Renderer`: the
preference is public, what it resolves to is not. `HostAccel` (WHPX, KVM, later HVF) and its
detection come from `nac-emu`'s accelerator module, the one place with platform code for it.
`Backend` is a closed enum, not a trait: there are two backends, and later arm64 hosts are
parameters of the second (the host's architecture and accelerator), not a third. All that is
backend-specific lives in its methods:

| Method | `System` | `User` on an x86-64 host | `User` on an arm64 host (later) |
|---|---|---|---|
| `resolve(preference, host)`: the backend, or why it can't run | always | QEMU on the host itself (not in WSL), the runtime's guest set for the host's architecture, the accelerator usable (the Windows Hypervisor Platform present, `/dev/kvm` openable) and QEMU built with it; otherwise an error with the accelerator's setup hint | the same with HVF or KVM |
| `guest_arch()`: the guest set it boots, and QEMU's `qemu-system-<arch>` | `arm` | `x86_64` | `aarch64` |
| `board_args()`: board, CPU, accelerator, kernel and command line | `-M virt,highmem=off -cpu cortex-a15 -accel tcg,thread=multi`, `console=ttyAMA0` (PL011) | `-M q35 -cpu host -accel whpx` or `kvm`, `console=ttyS0` (16550) | `-M virt -cpu host -accel hvf` or `kvm`, `console=ttyAMA0` |
| `board_tree()`: the device tree before the unit's additions | the board's, as QEMU makes it (the `dumpdtb` run a start already makes) | an empty root with an empty `/chosen` (see [Boot](#boot)) | the same |

`device_tree::prepare` then adds the unit's root `model` and `compatible` and the bootloader's
`/chosen` to either base, unchanged, and the result reaches the kernel with `-dtb`. Every device
below the board is the same QEMU device in both backends, and
[`machine.rs`](../crates/nac-emu/src/machine.rs) keeps building them without asking which one
runs. The one board-specific device argument today, the eMMC's SD bus path
(`/gpex-pcihost/pcie.0/mmc1/sd-bus`), becomes `pcie.0/mmc1/sd-bus`, which QEMU resolves on both
boards. The CPU limit stays `MAX_CPUS` (8): the `virt` board's interrupt controller serves no
more, and the x86 kernel's configuration is built for as many.

### Starting

`Machine::start` resolves the backend first, once per machine (the guest's restarts through the
host's bootloader keep it), and then probes the host's GPU and sound support for the backend's
QEMU program, as both probes ask that program. `Emulation::System` is the default until user mode
passes the automated lifecycle check (factory loading, update, a 15-minute HMI hold);
`Emulation::User` is chosen explicitly and fails with the setup hint where it can't run.

Once user mode passes, the default becomes an `Auto` preference that falls back to system
emulation where user mode can't run, or where QEMU exits at start with the accelerator's failure
in its log. That fallback joins the two `Machine::start` already has (sound, then GPU, each a
field, an accessor and a branch of its retry loop) as one model rather than a third copy:
`Machine::fallbacks()` lists `Fallback { what: Backend | Gpu | Sound, reason }`, the retry loop
asks each resolution whether the log shows its failure and downgrades that one (re-probing GPU
and sound after a backend fallback), and the app's sidebar shows the list.

### What the runtime holds

Guest files fall into two kinds. The firmware's side (the display output plugin, `soft-gpu`
and Mesa) is ARMv7 code linked against the firmware's EGLIBC, which runs under either backend.
The machine's side runs on the guest kernel's architecture: the kernel, its modules, `nac-init`,
the emulated parts' daemons and, in user mode, `qemu-arm`. A guest set is a folder of a fixed
layout, one per architecture:

```text
runtime/
  qemu/              qemu-system-arm, qemu-system-x86_64 (and their libraries)
  payload/           the firmware's side, by guest path (shared)
  guest-arm/         kernel (zImage), nac-init, files/ (the daemons, modules/, by guest path)
  guest-x86_64/      kernel (bzImage), nac-init, files/ (the same, and /qemu-arm)
```

`MachineConfig` takes the guest folders by architecture in place of its single kernel and init;
`payload` stays the firmware's side. `qemu-arm` is a file of the x86-64 set like any other, at the
initramfs path the x86-64 `nac-init` registers. `nac-boot` takes a set with
`--guest <arch>=<folder>` in place of `--kernel`, `--init` and the daemon options. QEMU is named
by its folder (`--qemu-dir`, in place of `--qemu <executable>`), from which the backend takes its
program; a preparatory change of its own. Nothing else changes: the pid-file check already knows
every `qemu-system*` program; `nac-check`'s host load counts them all instead of
`qemu-system-arm` only.

A machine can change backends from one run to the next (each `Machine::start`): its disks are
the same, and the machine-side files installed into the firmware's root (the kernel modules)
follow the guest set, the [overlay manifest](emulator.md#overlay-manifest) taking back the other
set's.

## Devices on the x86-64 machine

Every emulated part already reaches the guest through a PCI or virtio device, a socket or the
guest kernel alone, so none needs a new transport on q35: the same QEMU devices sit on q35's PCI
root as they do on `virt`'s. Nothing in the guest depends on a PCI address (disks are told apart
by serial, the factory link by its MAC address, the eMMC by being on the second SD host). What
changes is on the guest's side: the machine's side is rebuilt for x86-64, and the firmware's
requests reach our drivers in a new way.

### How the firmware's requests reach our drivers

`qemu-arm` is a 64-bit process, so the kernel sees the firmware's system calls as native ones
(`in_compat_syscall()` is false) carrying ARM32 data. Upstream `qemu-arm` translates the ioctls it
knows and refuses all others (`ENOTTY`); our patches add the rest (see
[The firmware's ioctls](#the-firmwares-ioctls)), passing a request through with its bytes
unchanged where its layout is the same on both. With `-B 0` the firmware's addresses are the same
numbers in the host process, so a pointer inside such a request is valid as it is. Our drivers
and daemons therefore read and write the ARM32 layout explicitly, on both backends:

- structures of fixed-width fields with explicit padding (no `long`, `size_t`, pointer or
  `time_t` field), an ARM pointer as a `__u32` turned into a user pointer with
  `u64_to_user_ptr()`; such a structure has the same size on ARM32 and x86-64, so
  `_IOWR(…, struct …)` encodes the same ioctl number on both;
- the same for records passed by `read`, `write` and `mmap`.

Most of ours already are (the low-voltage detector's and the image I/O's structures are
fixed-width throughout); porting is checking each against these rules. The CUSE daemons get the
firmware's request bytes the same way and parse them with explicit layouts. On the ARM kernel
these layouts are the native ones, so one source serves both backends, without `#ifdef`.

Two standard interfaces carry layout-dependent records in plain reads, which our drivers don't
own: evdev's `input_event` (a `timeval`: 24 bytes on x86-64, 16 on ARM), which the firmware reads
from the touch daemon's input devices, and ALSA's timer records. Upstream `qemu-arm` passes reads
through unchanged; a patch converts these records for the file descriptors they belong to (QEMU's
file descriptor translators).

### The firmware's ioctls

The firmware's requests, by family, from a census of the requests in a factory loading, an update
and two production starts in system emulation (the counts are its calls). *Upstream*: QEMU's
`linux-user` translates it. *Raw*: the layout is the same on ARM32 and x86-64, so a patch passes
it through. *Patch*: the layout differs (a `long`, pointer or `time_t` field) and a patch
converts it.

| Family | Requests (calls) | Translation |
|---|---|---|
| Block devices, terminals, sockets' interface queries, `tun`, `FIEMAP`, USB file system, DRM version, ALSA timer setup | `BLK*`, `TC*`, `TIOC*`, `SIOCGIF*`, `TUNSET*`, `USBDEVFS_*`, … (about 10,800) | upstream (USB and DRM need QEMU built with their headers) |
| ALSA PCM position and state | `SYNC_PTR` (585,093), `STATUS` (17,110) | raw: 6.6's native ioctl path hands the 32-bit `SYNC_PTR` to the kernel's own 32-bit handler, and has one for the 32-bit `STATUS` too, whose layout against ARM's is still to check |
| ALSA PCM and control, fixed layouts | `INFO`, `PVERSION`, `TTSTAMP`, `PREPARE`, `START`, `DROP`, `HW_FREE`; the control device's card, device and PCM info | raw |
| ALSA PCM, layouts with `long` fields | `DELAY` (17,110), `HW_REFINE`, `HW_PARAMS`, `SW_PARAMS`, `CHANNEL_INFO` | patch |
| ALSA timer records | `TREAD`, then the records it reads | raw; the records patched |
| Watchdog | `WDIOC_KEEPALIVE` (46,293), `SETTIMEOUT`, `SETOPTIONS`, `GETSUPPORT` | raw |
| I2C | `I2C_RDWR` (22,418): messages with buffer pointers | patch |
| Our drivers and daemons | the gyroscope (about 45,000), the touch daemon, the low-voltage detector, the image I/O | raw (the rules above) |
| MTD and UBI | `MEMGETBADBLOCK`, `ECCGETSTATS`, `MEMGETINFO`, `MEMERASE`, `MEMREADOOB64`, `MTDFILEMODE`, `UBI_IOC*` | raw |
| MTD's old out-of-band requests | `MEMREADOOB`, `MEMWRITEOOB`: a buffer pointer | patch |
| DRM `virtgpu` | `EXECBUFFER`, `RESOURCE_CREATE`, `WAIT`, `MAP`, `GEM_CLOSE`, `GET_CAPS`, … (about 2,200) | raw: fixed-width fields, pointers as 64-bit numbers |
| Framebuffer | `FBIOGET_FSCREENINFO`, `FBIOGET_VSCREENINFO`; `FBIOBLANK`; one unidentified 60-byte read | upstream; raw; refused until identified |
| evdev queries, uinput | `EVIOCG*`, `UI_*` | raw (uinput is the daemons', native in user mode) |
| evdev records | the events the firmware reads | patched |
| `/dev/crypto` | `CIOCGSESSION`, `CIOCCRYPT`, `CIOCFSESSION`, `CIOCGSESSINFO`, `CIOCASYMFEAT` (348): nested pointers | patch |
| autofs | `AUTOFS_DEV_IOCTL_*` (96) | raw |
| Network configuration | `SIOCSIFNAME`, `SIOCETHTOOL`, `SIOCSIFVLAN`, wireless extensions beyond `SIOCGIWNAME` | patch |
| Others | `RNDADDENTROPY`, `CDROM_GET_CAPABILITY`, `TIOCVHANGUP` | raw |

The converters are about a dozen: five ALSA requests, I2C, MTD's two out-of-band requests,
cryptodev, the network requests and the two kinds of records. The census covers what those runs
did; menus they didn't visit and peripherals they didn't have may add requests.

### Each emulated part

| Part | On q35 | Guest side |
|---|---|---|
| CPU | the host's, under WHPX or KVM; the firmware's code under `qemu-arm -cpu cortex-a9`, the unit's core | — |
| Kernel | our 6.6 tree for x86-64, `emu/kernel/nac-x86.config` beside `nac-virt.config`, the same patch series | every patch builds for x86-64; the drivers follow the rules above |
| Debug console | QEMU's 16550, `ttyS0`, on the same TCP port and log | the emulation overlay's udev rule names `ttyS0` `ttymxc0` too |
| Tool shell, VUC, touch, position, radio and chip links | the same `virtio-serial-pci` ports | daemons built for `x86_64-unknown-linux-musl` |
| NAND, root filesystems, update system, medium, maps | the same `virtio-blk-pci` disks | `nac-nand` builds as is |
| eMMC | the same two `sdhci-pci` hosts and QEMU's `emmc` on the second one's bus | — |
| Display, client graphics | the same `virtio-gpu-pci` (and `virtio-gpu-gl-pci` for `virgl`) | none in the kernel; `soft-gpu`, Mesa and the output plugin stay ARM libraries, their DRM and framebuffer ioctls translated by `qemu-arm` |
| Sound | the same `virtio-sound-pci` | `nac-audio` declares explicit sync (`SNDRV_PCM_INFO_EXPLICIT_SYNC`) on both backends, so alsa-lib updates the stream position with `SYNC_PTR`, which `qemu-arm` translates, instead of mapping the status and control pages; sample data stays mapped |
| Key sealing | fw_cfg at q35's I/O ports `0x510`–`0x511` (its selector little-endian), the same `-fw_cfg` item | `caam-blob` reads the master key through those ports on x86, through the device tree's MMIO device on ARM; still privately, not through the kernel's fw_cfg sysfs driver, which would let the firmware read it |
| Low-voltage detector, image I/O, kernel trace buffer, USB supervision, SoC temperature, GPIOs, VUC bus | none: devices of the guest kernel alone | build for x86-64; `soc-thermal` stays thermal zone 0 (no ACPI or package thermal driver in the x86 configuration); the GPIO banks keep their numbers (no other GPIO chip) |
| Watchdog | none: the guest kernel's | the standard requests reach `conti_wdog` through `qemu-arm` |
| I2C buses and their devices | none: `nac-i2c`'s buses, the devices in the daemons | `nac-i2c` builds; no `i2c-i801` for q35's SMBus, which would take `/dev/i2c-0`; `I2C_RDWR` translated by `qemu-arm` |
| Radio and audio DSP | the radio link | `nac-diranad` for x86-64 |
| Positioning | the position link | `nac-positioning` with its gyroscope's and time pulse's own requests in ARM32 layout, passed through raw; `nac-gnssd` for x86-64 |
| Touch, display control | the touch link | `nac-lvdsd` for x86-64; its input devices read through `qemu-arm`'s evdev conversion |
| Vehicle controller, keys, cluster | the VUC link | `nac-vucd` for x86-64 |
| Bluetooth and Wi-Fi chip | its serial port | `hydra_core` and `unifi_sdio` build for x86-64; the wireless extensions' requests translated by `qemu-arm` |
| `/dev/crypto` | — | cryptodev builds for x86-64; its requests carry pointers and are translated by `qemu-arm` |
| USB host, telematics box, host USB devices | the same `qemu-xhci`, `usb-redir` and hot-plug | — |
| Factory link, entropy, live share | the same `virtio-net-pci`, `virtio-rng-pci`, `virtio-9p-pci` | — |

## Boot

The host starts `qemu-system-x86_64 -M q35 -accel whpx|kvm -cpu host` with the kernel
(`bzImage`), the initramfs and the kernel command line as today (`console=ttyS0`), and the device
tree with `-dtb`, which QEMU's x86 loader passes to the kernel as a `setup_data` entry of type
`SETUP_DTB` (boot protocol 2.09 and later).

**The device tree.** The firmware reads seven paths of it (fixed strings in its root filesystem):
the root `model`, `/chosen/secure-boot_info`, the `i2c-config` node's two properties, the NAND
partition's `volume`, and the `positioning` node with its GNSS UART. Our drivers already add the
nodes as overlays (NAND, I2C, positioning), and the host sets the root's identity and `/chosen`.
So the user backend's tree is the root's `model` and `compatible` and the bootloader's `/chosen`,
nothing else, and the drivers' overlays complete it at boot as on ARM. The unit's original tree
(from the bootloader fragments) is not used: the firmware reads nothing more from it, it would
describe an i.MX6's CPUs, interrupt controller and buses to an x86 kernel whose device tree code
acts on such nodes, and it would have to be extracted from each firmware at the prepare step. The
x86 kernel needs two small fixes to take a tree on an ACPI machine (`emu/kernel/x86-dtb.patch`):
early flattened trees selectable on x86-64, and no CE4100 interrupt controller or HPET setup from
the tree when ACPI has done it.

**`nac-init`** is built for x86-64 and does what it does today (the NAND, UBI, the volumes, the
overlay with `xino=off`, as 64-bit inode numbers overflow EGLIBC 2.11's), and before the handover
it registers `qemu-arm` with `binfmt_misc` for ARM ELF executables, with the flags `F`, `P`, `C`
and `O`: `F` has the kernel open the interpreter at registration, so it stays usable after the
switch into the firmware's root, which never contains it; `P` keeps a program's own `argv[0]`
(login shells, `exec -a`); `C` runs the interpreter with the executable's set-user-ID bit and file
capabilities, which the kernel would otherwise ignore, and implies `O` (the interpreter gets the
executable open, so it needn't be readable). The root filesystem's one set-user-ID program is
D-Bus's activation helper (`dbus-daemon-launch-helper`, root), which the system bus, running
as its own user, needs to start services. The feasibility run booted with these flags.
`/sbin/init` (the firmware's `early-init`) then starts under `qemu-arm` as PID 1. The daemons it
starts through systemd are x86-64 programs, which the kernel runs natively.

**`qemu-arm`** is a static PIE build of the QEMU release we bundle, with our patch series
(`emu/qemu-arm/series`). `binfmt_misc` passes it no options and systemd clears the environment of
services, so its defaults are built in: guest base 0 (`-B 0`), the `cortex-a9` CPU, and the
unit's address space. With the unit's split of 1 GiB for user space and 3 GiB for the kernel, a
process maps below `0x3f000000` and finds the kernel's helper page at `0xffff0000`; the default
keeps the firmware's mappings below that limit and the helper page where it is. QEMU's own
`-R` can't express it: a reserved space below the helper page stops `qemu-arm` at start (it
fails an assertion setting up that page). As a PIE `qemu-arm` loads above
4 GiB, as do its heap and mappings, leaving the lower 4 GiB to the firmware.

**`vm.mmap_min_addr`** is the unit's 4096 (`CONFIG_DEFAULT_MMAP_MIN_ADDR`), below where ARM
executables are linked (`0x8000` and up), so their mappings succeed at their own addresses.

## What the firmware sees

The firmware reads the system's identity from a few files; in user mode each is what the unit
shows, or what system emulation shows today:

| What | Read by (examples) | In user mode |
|---|---|---|
| `/proc/cpuinfo` | the lifecycle manager (counts `processor` lines), PulseAudio, the media engine and the navigation (NEON and VFP in `Features`), the build info script (`Hardware`), the VPU library (`Revision`) | `qemu-arm`'s own, which it serves for ARM programs: a Cortex-A9 per machine CPU (the unit's four by default) with the unit's features (from `-cpu cortex-a9`), and the board's `Hardware`, `Revision` and `Serial` lines, which a patch in `qemu-arm`'s series adds with the unit's values |
| `uname -m`, the auxiliary vector | the C library, scripts | `armv7l` and the Cortex-A9's capabilities, from `qemu-arm` |
| `/proc/device-tree` | see [Boot](#boot) | the unit's identity, `/chosen` and our drivers' nodes, without system emulation's `virt` nodes |
| `/sys/class/dmi/id` | systemd's machine id setup, the media engine | absent, as on the unit: no `CONFIG_DMIID` |
| input devices | the HMI | only the unit's (ours): no ACPI buttons, PS/2 or PC speaker drivers |
| `/sys/class/thermal/thermal_zone0`, `/dev/i2c-*`, GPIO numbers | see the table above | the unit's |
| `/sys/devices/soc0` | the VPU library | absent, as in system emulation |

## Hosts

| Host | Backend, once user mode is the default | Machine | Status |
|---|---|---|---|
| Windows, x86-64 | user, WHPX (the Windows Hypervisor Platform feature) | q35, x86-64 kernel | first |
| Linux, x86-64 | user, KVM | q35, x86-64 kernel | first |
| macOS, arm64 | user, HVF | `virt`, arm64 kernel, `qemu-arm` built for arm64 | later |
| Linux, arm64 | user, KVM | the same | later |
| any host without a usable accelerator | system | `virt`, ARM kernel | as today |

Apple's processors don't run 32-bit ARM code, so arm64 hosts run the firmware under `qemu-arm`
too. Nothing in the design is x86-specific beyond the x86 machine's own parts (q35's board
arguments, the 16550 console, fw_cfg's I/O ports, the x86 kernel configuration and its device
tree patch): the guest set follows the host's architecture, the drivers' ARM32 rules hold on an
arm64 kernel (where `qemu-arm` is a 64-bit process as well), `caam-blob`'s MMIO path serves
`virt`, and `qemu-arm`'s patches are written for 64-bit little-endian Linux hosts rather than
for x86-64.

## Deviations from the unit

User mode changes what the firmware can observe in a few places, inherent to running its
processes under `qemu-arm`. None is known to change its behaviour:

- `/proc/<pid>/cmdline` and `/proc/<pid>/exe` of another process name `qemu-arm` (a process's own
  are emulated);
- a crashing process leaves an x86-64 core dump of `qemu-arm`, which the firmware's crash handler
  archives but can't decode;
- `qemu-arm` doesn't implement `set_robust_list`, so a thread that dies holding a robust mutex
  leaves it locked where the unit's kernel would hand it on. Accepted: no program in the root
  filesystem uses robust mutexes (only the C library's thread library names them), so the
  firmware's shared-memory users (the persistence, DLT) lose nothing when a service crashes and
  is restarted;
- `/proc/version` names the x86-64 build.

The live share (`/mnt/host`, 9p) passes the host's 64-bit inode numbers, which a program
without large-file support can't hold (`EOVERFLOW`); it is a development aid the firmware never
uses.

## Roadmap

1. **The machine:** the x86-64 kernel and its configuration, `nac-init` for x86-64 and the
   handover, the `qemu-arm` build with its defaults, accelerator detection with its setup hint.
2. **`qemu-arm`'s translations:** raw passthrough for the requests whose layouts match (our
   drivers', most of ALSA's, DRM's, MTD's and the watchdog's), about a dozen converters for the
   rest (see [The firmware's ioctls](#the-firmwares-ioctls)), the evdev and ALSA timer records.
3. **The boundary in `nac-emu`:** `Emulation` and `Backend`, the guest sets in the runtime and in
   `nac-boot`, QEMU named by its folder.
4. **The parts on x86-64:** the drivers and daemons, `caam-blob`'s port reader, `nac-audio`'s
   explicit sync, the `cpuinfo` lines, the firmware-visible view in the x86 configuration.
5. **The default:** `Auto` with its fallbacks, once the lifecycle check passes in user mode.

## Status

Designed, not implemented. A feasibility run booted the firmware's untouched userland under a
static `qemu-arm` in a WHPX machine to systemd's default target, without emulated devices; the
numbers above are from it.
