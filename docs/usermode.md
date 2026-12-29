# User mode

How the emulator runs the firmware. The firmware's ARM processes run under `qemu-arm`, QEMU's
user-mode emulator, inside a virtual machine of the host's own architecture with our own Linux
kernel, accelerated by the host's hypervisor (WHPX on Windows, KVM on Linux, HVF on
macOS). There is no system-emulation fallback: a host without a usable hypervisor fails at start
with an actionable setup hint. This document describes the machine, how each emulated part attaches
in the virtual machine, the boot, what the firmware sees, and the hosts. See [Status](#status) for
what exists.

## Why

Raw CPU speed is not the emulator's bottleneck (see [emulator.md](emulator.md#performance) and
[architecture.md](architecture.md#6-why-this-architecture-measurements)): system emulation spends
its time in the emulated MMU, page faults, context switches and kernel copies. In user mode the kernel runs
natively in the virtual machine, so only the firmware's user-space instructions are translated.
Measured in the machine this design builds on (WHPX, a static `qemu-arm` 11.1, the firmware's own
userland booting): `fork`+`exec` 2.4× faster than system emulation, context switches 76×, page
faults 183×, tmpfs I/O 200× to 250×; the firmware's heavy services start 3.4× to 8.4× sooner
(the HMI's application framework in 3.3 s instead of 20.7 s), with a guest load of about 4
instead of 22 to 46.

## The machine

`nac-emu` boots a single virtual machine of the host's architecture under its hardware hypervisor
(`HostAccel`: WHPX on Windows, KVM on Linux, HVF on macOS). Everything outside the
board stays as it was: the machine's inputs (NAND, eMMC, firmware images), its loopback ports and
links, the QMP control, the console log, the start sequence through the host's bootloader, and the
run folder's lock and pid file.

| Host architecture | QEMU program | Board, CPU, accelerator and console | Base device tree |
|---|---|---|---|
| x86-64 (Windows, Linux) | `qemu-system-x86_64` | `-M q35 -cpu host -accel whpx` or `kvm`, `console=ttyS0` (16550) | a root with nothing but its cell sizes (see [Boot](#boot)) |
| arm64 (macOS, Linux) | `qemu-system-aarch64` | `-M virt,gic-version=3,msi=gicv2m,dtb-randomness=off -cpu host -accel hvf` or `kvm`, `console=ttyAMA0` (PL011) | QEMU's own tree for the board, dumped before the start |

[`board.rs`](../crates/nac-emu/src/board.rs) describes the board and everything named after
it. `device_tree::boot_tree` completes the board's base tree with the unit's root `model` and
`compatible` and the bootloader's `/chosen`, and the result reaches the kernel with `-dtb`. Every
emulated device below the board is the same PCI/virtio device (`emmc` uses the relative SD bus path
`pcie.0/mmc1/sd-bus`). The CPU limit is `MAX_CPUS` (8).

On `virt` the kernel knows the hardware from the device tree alone, and QEMU loads a tree given with
`-dtb` in place of its own. So before a machine's first start, QEMU runs once with the same board,
CPU, accelerator and memory and `-machine dumpdtb=`, which writes the board's tree
(`board-tree.dtb` in the run folder) and exits without running a guest; every start completes that
tree. QEMU pads the file to 1 MiB and doubles a tree's size when it loads one, while the arm64
kernel takes at most 2 MiB; `fdt` therefore writes it back without the unused space (under 10 KB).
The interrupt controller is fixed to a GICv3 with GICv2m, which Apple's
hypervisor provides from macOS 15 on; the start is refused on earlier releases and on Intel Macs.
KVM offers a GICv3 only on hosts that have one, so arm64 Linux needs such a host (a Raspberry Pi 4,
for example, has a GICv2).

### Starting

`Machine::start` probes host virtualization (`HostAccel`) and verifies that the selected QEMU
executable supports it. If either check fails, start returns an error carrying a platform setup
hint (for example enabling the Windows Hypervisor Platform feature or granting `/dev/kvm` access)
rather than falling back to TCG. It then probes GPU and sound support for that QEMU binary, embeds
`qemu-arm` into `/qemu-arm` of the initramfs, and waits for QMP so any accelerator startup failure
surfaces immediately.

### What the runtime holds

Guest files fall into two kinds. The firmware's side (the display output plugin, `soft-gpu`
and Mesa) is ARMv7 code linked against the firmware's EGLIBC. The machine's side runs on the guest
kernel's architecture: the kernel, its modules, `nac-init`, `qemu-arm`, and the
emulated parts' daemons. See [the dashboard runtime](dashboard.md) for what ships together.

## Devices on the x86-64 machine

Every emulated part reaches the guest through a PCI or virtio device, a socket or the guest
kernel alone, sitting on q35's PCI root with no extra transport. Nothing in the guest depends on a
PCI address (disks are told apart by serial, the factory link by its MAC address, the eMMC by being
on the second SD host). What changes is on the guest's side: the machine's side is rebuilt for
x86-64, and the firmware's requests reach our drivers in a new way.

### How the firmware's requests reach our drivers

`qemu-arm` is a 64-bit process, so the kernel sees the firmware's system calls as native ones
(`in_compat_syscall()` is false) carrying ARM32 data. Upstream `qemu-arm` translates the ioctls it
knows and refuses all others (`ENOTTY`); our patches add the rest (see
[The firmware's ioctls](#the-firmwares-ioctls)), passing a request through with its bytes
unchanged where its layout is the same on both. With `-B 0` the firmware's addresses are the same
numbers in the host process, so a pointer inside such a request is valid as it is. Our drivers
and daemons therefore read and write the ARM32 layout explicitly:

- structures of fixed-width fields with explicit padding (no `long`, `size_t`, pointer or
  `time_t` field), an ARM pointer as a `__u32` turned into a user pointer with
  `u64_to_user_ptr()`; such a structure has the same size on ARM32 and x86-64, so
  `_IOWR(…, struct …)` encodes the same ioctl number on both;
- the same for records passed by `read`, `write` and `mmap`.

Most of ours already are (the low-voltage detector's and the image I/O's structures are
fixed-width throughout); porting is checking each against these rules. The CUSE daemons get the
firmware's request bytes the same way and parse them with explicit layouts.

Two standard interfaces carry layout-dependent records in plain reads, which our drivers don't
own: evdev's `input_event` (a `timeval`: 24 bytes on x86-64, 16 on ARM), which the firmware reads
from the touch daemon's input devices, and ALSA's timer records. Upstream `qemu-arm` passes reads
through unchanged; a patch converts these records for the file descriptors they belong to (QEMU's
file descriptor translators).

### The firmware's ioctls

The firmware's requests, by family, from a census of the requests in a factory loading, an update
and two production starts in system emulation (the counts are its calls). *Upstream*: QEMU's
`linux-user` translates it. *Raw* means the kernel accepts the ARM bytes unchanged, either
because the layouts match or because Linux 6.6 has a 32-bit handler on its native ioctl path.
The latter handles the 132-byte `SYNC_PTR` and 108-byte `STATUS` requests. With
`SNDRV_PCM_INFO_EXPLICIT_SYNC`, alsa-lib uses `SYNC_PTR` for stream position while keeping
sample data mapped. *Patch* means `qemu-arm` translates the record or resolves nested pointers
before calling the kernel.

| Family | Requests (calls) | Translation |
|---|---|---|
| Block devices, terminals, sockets' interface queries, `tun`, `FIEMAP`, USB file system, DRM version, ALSA timer setup | `BLK*`, `TC*`, `TIOC*`, `SIOCGIF*`, `TUNSET*`, `USBDEVFS_*`, … (about 10,800) | upstream (USB and DRM need QEMU built with their headers) |
| ALSA PCM position and state | `SYNC_PTR` (585,093), `STATUS` (17,110) | raw |
| ALSA PCM and control, fixed layouts | `INFO`, `PVERSION`, `TTSTAMP`, `PREPARE`, `START`, `DROP`, `HW_FREE`, `DRAIN`, `RESET`, `RESUME`, `PAUSE`, `HWSYNC`; the control device's card, device and PCM info | raw |
| ALSA PCM, layouts with `long` fields | `DELAY` (17,110), `HW_REFINE`, `HW_PARAMS`, `SW_PARAMS`, `CHANNEL_INFO`; `WRITEI_FRAMES` and `READI_FRAMES`, by which CarPlay, MirrorLink, the voice prompts and Bluetooth music hand over frames in a buffer of their own | patch |
| ALSA timer records | `TREAD`, then the records it reads | raw; the records patched |
| Watchdog | `WDIOC_KEEPALIVE` (46,293), `SETTIMEOUT`, `SETOPTIONS`, `GETSUPPORT` | raw |
| I2C | `I2C_RDWR` (22,418): messages with buffer pointers; `I2C_SLAVE` (the Apple authentication chip's library): a plain value | patch |
| Our drivers and daemons | the gyroscope (about 45,000), the touch daemon, the low-voltage detector, the image I/O | raw (the rules above) |
| MTD and UBI | `MEMGETBADBLOCK`, `ECCGETSTATS`, `MEMGETINFO`, `MEMERASE`, `MEMREADOOB64`, `MTDFILEMODE`, `UBI_IOC*` | raw |
| MTD's old out-of-band requests | `MEMREADOOB`, `MEMWRITEOOB`: a buffer pointer | patch |
| DRM `virtgpu` | `EXECBUFFER`, `RESOURCE_CREATE`, `WAIT`, `MAP`, `GEM_CLOSE`, `GET_CAPS`, … (about 2,200) | raw: fixed-width fields, pointers as 64-bit numbers |
| Framebuffer | `FBIOGET_FSCREENINFO`, `FBIOGET_VSCREENINFO`; `FBIOBLANK` | upstream; raw |
| Display controller | `0x803c462f` (60-byte colour-space conversion coefficients) | refused |
| evdev queries, uinput | `EVIOCG*`, `UI_*` | raw (uinput is the daemons', native in user mode) |
| evdev records | the events the firmware reads | patched |
| `/dev/crypto` | `CIOCGSESSION`, `CIOCCRYPT`, `CIOCFSESSION`, `CIOCGSESSINFO`, `CIOCASYMFEAT` (348): nested pointers | patch |
| autofs | `AUTOFS_DEV_IOCTL_*` (96) | raw |
| Network configuration | `SIOCSIFNAME`, `SIOCETHTOOL`, `SIOCSIFVLAN` | patch |
| Others | `RNDADDENTROPY`, `CDROM_GET_CAPABILITY`, `TIOCVHANGUP` | raw |

The converters are about a dozen: six ALSA requests, I2C, MTD's two out-of-band requests,
cryptodev, the network requests and the two kinds of records. The census covers what those runs
did; menus they didn't visit and peripherals they didn't have may add requests.

### Each emulated part

| Part | On q35 | Guest side |
|---|---|---|
| CPU | the host's, under WHPX or KVM; the firmware's code under `qemu-arm -cpu cortex-a9`, the unit's core | — |
| Kernel | our 6.6 tree for x86-64, `emu/kernel/nac-common.config` and `nac-x86_64.config`, `emu/kernel/series` | every patch builds for x86-64; the drivers follow the rules above |
| Debug console | QEMU's 16550, `ttyS0`, on the same TCP port and log | the emulation overlay's udev rule names `ttyS0` (on arm64 `ttyAMA0`) `ttymxc0` too |
| Tool shell, VUC, touch, position, radio and chip links | the same `virtio-serial-pci` ports | daemons built for `x86_64-unknown-linux-musl` |
| NAND, root filesystems, update system, medium, maps | the same `virtio-blk-pci` disks | `nac-nand` builds as is |
| eMMC | the same two `sdhci-pci` hosts and QEMU's `emmc` on the second one's bus | — |
| Display, client graphics | the same `virtio-gpu-pci` (and `virtio-gpu-gl-pci` for `virgl`) | none in the kernel; `soft-gpu`, Mesa and the output plugin stay ARM libraries, their DRM and framebuffer ioctls translated by `qemu-arm` |
| Sound | `virtio-sound-pci` | `nac-audio` uses explicit sync (see below) |
| Key sealing | fw_cfg at q35's I/O ports `0x510`–`0x511` (its selector little-endian), the same `-fw_cfg` item | `caam-blob` reads the master key privately through those I/O ports rather than through the kernel's fw_cfg sysfs driver, which would let the firmware read it |
| Low-voltage detector, image I/O, kernel trace buffer, USB supervision, SoC temperature, GPIOs, VUC bus | none: devices of the guest kernel alone | build for x86-64; `soc-thermal` stays thermal zone 0 (no ACPI or package thermal driver in the x86 configuration); the GPIO banks keep their numbers (no other GPIO chip) |
| Watchdog | none: the guest kernel's | the standard requests reach `conti_wdog` through `qemu-arm` |
| I2C buses and their devices | none: `nac-i2c`'s buses, the devices in the daemons | `nac-i2c` builds; no `i2c-i801` for q35's SMBus, which would take `/dev/i2c-0`; `I2C_RDWR` translated and `I2C_SLAVE` passed on by `qemu-arm` |
| Radio and audio DSP | the radio link | `nac-diranad` for x86-64 |
| Positioning | the position link | `nac-positioning` with its gyroscope's and time pulse's own requests in ARM32 layout, passed through raw; `nac-gnssd` for x86-64 |
| Touch, display control | the touch link | `nac-lvdsd` for x86-64; its input devices read through `qemu-arm`'s evdev conversion |
| Vehicle controller, keys, cluster | the VUC link | `nac-vucd` for x86-64 |
| Bluetooth and Wi-Fi chip | serial port | x86-64 modules and WEXT translation (see below) |
| `/dev/crypto` | — | cryptodev builds for x86-64; its requests carry pointers and are translated by `qemu-arm` |
| USB host, telematics box, host USB devices | the same `qemu-xhci`, `usb-redir` and hot-plug | — |
| Factory link, entropy, live share | the same `virtio-net-pci`, `virtio-rng-pci`, `virtio-9p-pci` | — |

`nac-audio` advertises `SNDRV_PCM_INFO_EXPLICIT_SYNC`. This tells alsa-lib to update the stream
position through `SYNC_PTR`, which `qemu-arm` translates, instead of mapping the status and
control pages. Sample data stays mapped.

The Bluetooth and Wi-Fi modules `hydra_core` and `unifi_sdio` build for x86-64. For wireless
extensions (WEXT), `qemu-arm` repacks the pointer, length and flags of `iw_point` and checks
the extra data against the command's limit. Fixed-width requests keep the ARM layout.

**Module and keyring syscalls.** Upstream QEMU `linux-user` leaves `init_module`, `finit_module`,
`delete_module`, `add_key`, `request_key` and `keyctl` unimplemented (`ENOSYS`). The firmware's
ARM userland needs the module syscalls to load `cryptodev`, `snd-aloop`, `nac_csr_link` and the
Bluetooth/Wi-Fi modules, and `add_key` for `keyprovider.service` to install the encrypted file
store's key in root's user keyring (the firmware mounts eCryptfs directly with `/bin/mount -i`
and has no `ecryptfs-utils`). `emu/qemu-arm/nac-syscalls.patch` forwards those syscalls (with
`lock_user` / `lock_user_string` on guest buffers and strings, and only the link/unlink scalar
family plus `KEYCTL_READ` in `keyctl`; any other `keyctl` command logs an unimplemented warning
and returns `EOPNOTSUPP`).

## Boot

On x86-64, the host starts `qemu-system-x86_64 -M q35 -accel whpx|kvm -cpu host` with the kernel,
the initramfs, the kernel command line (`console=ttyS0`), and the device
tree with `-dtb`, which QEMU's x86 loader passes to the kernel as a `setup_data` entry of type
`SETUP_DTB` (boot protocol 2.09 and later).

**The device tree.** The firmware reads seven paths of it (fixed strings in its root filesystem):
the root `model`, `/chosen/secure-boot_info`, the `i2c-config` node's two properties, the NAND
partition's `volume`, and the `positioning` node with its GNSS UART. Our drivers already add the
nodes as overlays (NAND, I2C, positioning), and the host sets the root's identity and `/chosen`.
So the VM's tree is the root's `model` and `compatible` and the bootloader's `/chosen`,
nothing else, and the drivers' overlays complete it at boot. The unit's original tree
(from the bootloader fragments) is not used: the firmware reads nothing more from it, it would
describe an i.MX6's CPUs, interrupt controller and buses to an x86 kernel whose device tree code
acts on such nodes, and it would have to be extracted from each firmware at the prepare step. The
x86 kernel needs three small fixes to take a tree on an ACPI machine (`emu/kernel/x86-dtb.patch`):
early flattened trees selectable on x86-64, passing the DTB's physical address instead of its
fixmap virtual address to `early_init_dt_verify`, and skipping CE4100 interrupt controller and
HPET setup when ACPI is active. A separate workaround (`emu/kernel/qemu-setup-dtb.patch`) repairs
an offset bug in QEMU's `x86_load_linux` (11.1.94 / 11.2.0), where `hdr.setup_data` omits the
`setup_size` bytes stripped from `FW_CFG_KERNEL_DATA`.

**`nac-init`** is built for x86-64 and prepares the guest root (the NAND, UBI, the volumes, the
overlay with `xino=off`, as 64-bit inode numbers overflow EGLIBC 2.11's); before the handover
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

The firmware reads the system's identity from a few files; each matches what the unit shows (or
what the emulator presents in its place):

| What | Read by (examples) | In user mode |
|---|---|---|
| `/proc/cpuinfo` | the lifecycle manager (counts `processor` lines), PulseAudio, the media engine and the navigation (NEON and VFP in `Features`), the build info script (`Hardware`) | `qemu-arm`'s own, which it serves for ARM programs: a Cortex-A9 per machine CPU (eight by default, see [Speed](emulator.md#speed)) with the unit's features (from `-cpu cortex-a9`), `Hardware` set unconditionally to `Freescale i.MX6 Quad/DualLite (Device Tree)` by `emu/qemu-arm/nac-cpuinfo.patch`, and `Revision` (`0000`) and `Serial` (`0000000000000000`) from `qemu-arm` |
| `/proc/<pid>/statm`, `/proc/<pid>/status` | the browser engine (`CStatistics` checks `VmRSS` against a 180 MiB exit threshold), process monitors | virtualized for the calling process and its threads by `emu/qemu-arm/nac-proc-statm.patch` to count only guest VMAs (excluding `qemu-arm`'s ELF, heap, `reserved_va` holes and 128 MiB TCG code-gen buffer), with monotonic per-process `VmPeak` and `VmHWM` sampled on read and reset across `fork` (other processes fall through unchanged) |
| `uname -m`, the auxiliary vector | the C library, scripts | `armv7l` and the Cortex-A9's capabilities, from `qemu-arm` |
| `/proc/device-tree` | see [Boot](#boot) | the unit's identity, `/chosen` and our drivers' nodes |
| `/sys/class/dmi/id` | systemd's machine id setup, the media engine | absent, as on the unit: no `CONFIG_DMIID` |
| input devices | the HMI | only the unit's (ours): no ACPI buttons, PS/2 or PC speaker drivers |
| `/sys/class/thermal/thermal_zone0`, `/dev/i2c-*`, GPIO numbers | see the table above | the unit's |
| `/sys/devices/virtual/ubi/ubi0` | ImageIO (`libssw-imageio`) | restored by [`emu/kernel/nac-ubi-sysfs.patch`](../emu/kernel/nac-ubi-sysfs.patch) (`CONFIG_MTD_UBI_VIRTUAL_SYSFS`), leaving `ubi->dev.parent` unset as in pre-6.3 Linux while keeping `/sys/class/ubi` intact |
| `/sys/devices/soc0` | the VPU library (`soc_id`, `revision`); `hfc`, speech recognition and Android Auto (the ASRC's clock settings) | only the clock settings, from `nac-audio` ([sound.md](sound.md)) |

### ARM alignment faults

The unit's Linux kernel has alignment fixups for halfword (`LDRH/STRH`), word (`LDR/STR`),
doubleword (`LDRD/STRD`) and multiple-register (`LDM/STM`) transfers. The navigation library
loads several words from a message at an address two bytes off a word boundary. The x86-64
kernel cannot fix up that ARM instruction, so [the interpreter](../emu/qemu-arm/nac-alignment.patch)
relaxes alignment only for ordinary `LDM/STM`, the transfers that fault in the firmware.
Without this, the positioning logger and GenKit receive `SIGBUS`. Misaligned `LDRD/STRD`,
VFP transfers and exclusive accesses still fault.

## Hosts

| Host | Accelerator | Machine | Status |
|---|---|---|---|
| Windows, x86-64 | WHPX (the Windows Hypervisor Platform feature) | q35, x86-64 kernel | first |
| Linux, x86-64 | KVM | q35, x86-64 kernel | first |
| macOS 15 or later, arm64 | HVF | `virt`, arm64 kernel, `qemu-arm` built for arm64 | machine described, the unit not booted yet |
| Linux, arm64, on a host with a GICv3 | KVM | the same | as on macOS |
| any host without a usable accelerator | — | fails at start with the platform setup hint (no fallback) | by design |

Apple's processors don't run 32-bit ARM code, so arm64 hosts run the firmware under `qemu-arm`
too. Nothing in the design is x86-specific beyond the x86 machine's own parts (q35's board
arguments, the 16550 console, fw_cfg's I/O ports, the x86 kernel configuration and its device
tree patch): the guest set follows the host's architecture, the drivers' ARM32 rules hold on an
arm64 kernel (where `qemu-arm` is a 64-bit process as well), and `qemu-arm`'s patches are written for 64-bit little-endian Linux hosts rather than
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
- `/proc/version` names the x86-64 build;
- `/proc/sys/vm/lowmem_reserve_ratio` keeps the guest kernel's default (`256 32 0` on x86-64
  without `CONFIG_ZONE_DMA`) instead of the firmware's `4 1`: the emulation overlay drops that
  line from `/etc/sysctl.d/00-memory.conf` (leaving `fs.mqueue.msgsize_max`), because `4 1` is
  tuned for 32-bit ARM `Normal` and `HighMem` zones and would otherwise lock away a quarter of
  `Normal` (about 494 MiB on a 4 GiB VM) inside `DMA32`.

The live share (`/mnt/host`, 9p) passes the host's 64-bit inode numbers, which a program
without large-file support can't hold (`EOVERFLOW`); it is a development aid the firmware never
uses.

## Status

`main` runs the x86-64 user-mode VM directly with no system-emulation path (archived on
`system-emulation`): the x86-64 6.6 kernel (`make kernel`), `nac-init` for
`x86_64-unknown-linux-musl` (`make guest-native`, `binfmt_misc` flags `FPC`), the static-pie
`qemu-arm` 11.2.0 build (`make qemu-arm`, defaulting to guest base 0, `cortex-a9` and the
`< 0x3f000000` user address space with the `0xffff0000` helper page, plus
[memory reductions](../emu/qemu-arm/nac-memory.patch) sharing the read-only ARM
coprocessor table across threads, shrinking `ARM_MAX_VQ` to 128-bit NEON, capping glibc arenas at
two, shrinking the initial QHT and per-thread jump cache, and reclaiming discarded translation-cache
pages with `MADV_DONTNEED` and `malloc_trim` on flush while keeping the upstream 128 MiB default
cache size), a 5 GiB default VM memory size (the unit's 2 GB plus the emulation's overhead), and
WHPX/KVM detection as the sole `nac-emu` launch path (missing hypervisor returns an error with a
setup hint). The guest drivers and daemons run on x86-64. Factory loading and update lead into
production boot with a working FM radio screen
([measurements](architecture.md#6-why-this-architecture-measurements)).
The dashboard plays FM streams on the host ([broadcast.md](broadcast.md)).
`make check-lifecycle` checks the sequence and watches for HMI restarts
([emulator.md](emulator.md)).

QEMU's table of a process's POSIX timers has 32 entries, and `timer_create` fails beyond them.
Linux limits them by `RLIMIT_SIGPENDING` only, and the AM/FM core (`brsCore`) creates more than 60.
It goes on without the ones it doesn't get, so its timeouts for them never come.
[A patch](../emu/qemu-arm/nac-timers.patch) sizes the table for every timer ID, which leaves the
kernel's limit.

The firmware's CarPlay library uses two calls that QEMU doesn't know, and
[a patch](../emu/qemu-arm/nac-carplay.patch) passes them on: the socket option `IPV6_MULTICAST_IF`,
without which it has no mDNS socket on the iPhone's network, and `remap_file_pages`, with which it
maps its ring buffers twice in a row.

The ARM ioctl patches translate the observed PCM and control requests, watchdog, standard
framebuffer operations, virtio GPU, input, I2C, flash, cryptodev, autofs and network setup,
plus the unit commands. The record patch converts evdev and uinput events and timestamped
ALSA timer reads. The patch series also covers UniFi, the WEXT commands of `unifi_sdio` and
the `fanotify_init` and `fanotify_mark` calls used by persistence checks. The framebuffer
request `0x803c462f` reads the display controller's colour-space conversion coefficients.
It returns `ENOTTY` because virtio-gpu has no such registers. ARM Mesa can submit virgl
commands and read back pixels.

ConnMan uses IPv4 iptables to restore and save connection marks and mark packets by owner, and
the firewall service restores IPv4 and IPv6 rule sets. ConnMan, `iptables-restore` and
`ip6tables-restore` use the same [netfilter path](../emu/qemu-arm/nac-netfilter.patch) on
`SOL_IP` and `SOL_IPV6` to check match and target revisions, read and replace tables and update
counters. ARM EABI and x86-64 align rule entries, counters and most extensions (`MARK`,
`CONNMARK`, `owner`, `state`, `connlimit`, `string`, `REJECT`) identically. On replacement the
interpreter widens the old counters pointer in a private copy and maps the output buffer. The
`limit` match (`struct xt_rateinfo`) differs in size (32 bytes on ARM32 vs 40 bytes on x86-64
because of its kernel-internal `unsigned long prev` and `master` pointer), so tables containing
`limit` matches are rewritten between ARM32 and x86-64 layouts across `SET_REPLACE`, `GET_INFO`
and `GET_ENTRIES`, remapping entry, hook, underflow and standard-target jump offsets. Each table
and counter buffer is limited to 1 MiB, well above the size of the unit's rules. Linux checks
permissions and validates the rules.

Run `make qemu-arm-test` to run the [interpreter tests](../emu/qemu-arm/tests/).
The alignment probe checks copied bytes and base register writeback in ARM and Thumb code.
A child process must still receive `SIGBUS` on a misaligned `LDREX`.
On x86-64 Linux (WSL on Windows), install the kernel and
[static interpreter build dependencies](../emu/qemu-arm/build.sh), a native C compiler
(`cc`) and `arm-linux-gnu-gcc` (Fedora package `gcc-arm-linux-gnu`). The target builds the
x86-64 kernel headers. The freestanding ARM probes need no ARM sysroot.
