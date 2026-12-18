# Emulator

The emulator boots the head unit's original root filesystem (firmware 21.08.90.52) in QEMU's
generic ARM machine, with the hardware it expects replaced piece by piece: the GPU by a software
display output, the vehicle microcontroller by fake devices, the NAND and the eMMC by virtual
disks. The goal is the full system with both screens and its inputs; the
[virtual dashboard](dashboard.md) builds on it.

## Design

| Area | On the unit | In the emulator |
|---|---|---|
| CPU and ABI | i.MX6 Quad; userland ARMv7, soft-float EABI (`/lib/ld-linux.so.3`) | QEMU `virt`, Cortex-A15, multi-threaded TCG (a host thread per core), 4 cores as the unit (see [Speed](#speed)) |
| Kernel | 3.10.17-rt12 i.MX BSP with Continental drivers | Linux 6.6 LTS (6.6.165, built by `make kernel`), `multi_v7_defconfig` + [`emu/kernel/nac-virt.config`](../emu/kernel/nac-virt.config) (kuser helpers, SWP emulation, legacy cgroups, virtio, 9p, uinput/CUSE, MTD/UBI/UBIFS, overlayfs, sound, I2C), drivers of ours: the [low-voltage detector](../emu/kernel/nac-vlow.patch), the [NAND](../emu/kernel/nac-nand.patch), the [VUC bus](../emu/kernel/vuc-bus.patch) (see [vuc.md](vuc.md)), the [SoC temperature](../emu/kernel/soc-thermal.patch) (see [thermal.md](thermal.md)), the [SoC's GPIOs](../emu/kernel/nac-gpio.patch) (see [gpio.md](gpio.md)), the [bootloader exchange data](../emu/kernel/nac-shm-access.patch) (see [imageio.md](imageio.md)), the [sound cards](../emu/kernel/nac-audio.patch) (see [sound.md](sound.md)) and the [I2C buses](../emu/kernel/nac-i2c.patch) (see [i2c.md](i2c.md)), applied in the order of [`emu/kernel/series`](../emu/kernel/series) |
| Boot | the bootloader's parameters (`root=`, `run_rsn=`, `boot_inf=`, `img_inf_raw=`), the kernel's initramfs starting the DSP's boot (`avDiranaBoot`) and switching to the root filesystem | the host appends the bootloader's parameters ([`nac-image::bootloader`](../crates/nac-image/src/bootloader.rs)); [`nac-init`](../guest/crates/nac-init) does what the initramfs does ([boot.md](boot.md)) |
| Init | systemd 204 via `early-init` | unchanged, started by `nac-init` |
| GPIOs | the i.MX6's seven banks, used by kernel drivers and through sysfs | the same lines at the same numbers, their other end for the emulated peripherals at `/dev/nac-gpio` ([gpio.md](gpio.md)) |
| NAND | raw NAND, 1 GiB (4 KiB pages with 224 bytes OOB, 256 KiB eraseblocks): `mtd0` the raw partition of the firmware's block manager NBA, `mtd1` oops records, `mtd2` UBI | a disk image of the same chip, data and OOB, presented by the guest kernel's `nac-nand` driver with the unit's partitions and device tree node, written through like flash ([nand.md](nand.md)) |
| Root filesystem | read-only UBIFS on NAND | the update's `rootfs.fsn` copied unchanged into a UBI volume, under an overlayfs whose writable layer holds the emulation overlay ([`nac-image::emulation`](../crates/nac-image/src/emulation.rs)) |
| Writable state | UBI volumes `ubi0_17` (persistence) and `ubi0_60` (`/var`, `/opt`) | the same volumes, initial contents from [`nac-image`](../crates/nac-image) |
| eMMC | `mmcblk1`: raw storage for the image I/O service (p1), the read-only datastore (p2: HMI resources, radio logos, speech, maps) and a read-write one (p3), ext4, mounted by the firmware's `early-init-emmc.sh` | a disk image with the same partitions and the update's datastore, ext2 (which the firmware's ext4 mounts read), under the unit's device names; see [eMMC](#emmc) |
| Display | Vivante GPU, two LVDS outputs | virtio-gpu framebuffer 1600×480 holding both 800×480 outputs; the compositor draws through our software output plugin `libwlxs-sw-output.so` ([`guest/crates/sw-output`](../guest/crates/sw-output), pixel work in [`guest/crates/blit`](../guest/crates/blit); ABI in [winston-output-abi.md](winston-output-abi.md)); no text console on it, so the screens stay dark until the compositor draws, as on the unit |
| Client graphics | Vivante's EGL and OpenGL ES 1 and 2 on the GPU (Qt Quick needs ES 2), with its direct textures for video | the `soft-gpu` component: our `libEGL.so.1` (EGL and the direct textures) over Mesa's OpenGL ES 1 and 2 in software (see [Client graphics](#client-graphics)) |
| Image I/O | factory-written hardware info on raw flash; the bootloader's exchange data in RAM, `/proc/oip/ssw/shm_access` | the hardware info written into NBA's volume when the host makes a new NAND image, as the factory does; `nac-init` reading the exchange data's images from it as the bootloader does, for the guest kernel's `nac-shm-access` driver ([imageio.md](imageio.md)) |
| Low-voltage detector | a supply monitor on GPIOs, `vlow_handler.ko`: `/dev/vlow`, the persistence's emergency page on flash | the guest kernel's `nac-vlow` driver, its supply line set from the host's power supply ([vlow.md](vlow.md)) |
| Vehicle controller | the VUC, a microcontroller on SPI: `/dev/vuc_*` | `nac-vucd`, a guest daemon serving every `/dev/vuc_*` device the firmware opens with CUSE (lifecycle, keys, CAN, audio, diagnosis, software loading, trace), told the vehicle's state by the host over a virtio serial port; the driver's bus with the link's state (`sync_state`) from a kernel patch ([vuc.md](vuc.md)) |
| Sound | the ESAI and three SSI cards, all into the Dirana3 audio DSP on I²C, which drives the amplifier | the same ALSA cards from our guest driver [`nac-audio`](../emu/kernel/nac-audio.patch), played through a virtio sound device by QEMU on the host's speakers (or silently); the DSP is the emulated Dirana3, configured but not processing sound ([sound.md](sound.md), [dirana.md](dirana.md)) |
| I2C | four i.MX I2C controllers, reached from user space through i2c-dev as the device tree's `i2c-config` node lists them | the same buses from our guest driver [`nac-i2c`](../emu/kernel/nac-i2c.patch), with that node; their devices emulated in user space ([i2c.md](i2c.md)): the gyroscope and the accelerometer on bus 0 ([positioning.md](positioning.md)), the Dirana3 on bus 2 ([dirana.md](dirana.md)) |
| Radio, audio DSP | NXP Dirana3 on I²C bus 2 (two AM/FM tuners and the audio DSP), with a reset and a handshake GPIO, booted by the firmware's `avDiranaBoot` | `nac-diranad`, a guest daemon hosting the chip on the bus, its tuners receiving a station list with RDS ([dirana.md](dirana.md)) |
| Touch, display control | the touchscreen's LVDS back-channel, `lvds_ts.ko`: `/dev/lvds_ts` and the input devices "Continental Local Gestures", "Global Gestures", "Handwriting" | `nac-lvdsd`, a guest daemon serving `/dev/lvds_ts` with CUSE and the input devices with uinput, as the driver of a healthy display does; the host's finger reaches it over a virtio serial port ([lvds.md](lvds.md)) |
| Positioning | a SiRF GNSS receiver on UART3 (`/dev/ttymxc2`) with its time pulse (`pps_gpio_irq.ko`: `/dev/pps_timestamp`) and power lines on GPIOs; a gyroscope (`positioning.ko`: `/dev/gyro`) and an accelerometer on I2C1 | the guest kernel's `nac-positioning` drivers (the unit's devices, the UART) on the emulated GPIO controller and I2C buses, and `nac-gnssd`, the receiver at the wires' far end and the sensors on the bus; the host says where the car is over a virtio serial port ([positioning.md](positioning.md)) |
| Keys | VUC | the VUC's key channel, from the host's `key` and `turn` messages ([vuc.md](vuc.md)) |
| Ethernet | the SoC's, unconnected in the car | none: a QEMU user-mode network would let the guest reach the host's loopback services |
| USB host | the i.MX6's USB host ports behind Continental's hub driver | an xHCI controller (`qemu-xhci`) where emulated and passed-through USB devices attach, see [USB](#usb) |
| Telematics box | a separate unit with its own SIM on USB (a network device), talking MQTT to the head unit | `nac-atb`, a host-side program that QEMU puts on the USB bus with `usb-redir`, its network side QEMU's user-mode network; present by default, see [atb.md](atb.md) |
| SoC temperature | the i.MX6's sensor, thermal zone 0 (`imx_thermal_zone`), read by the lifecycle manager and passed on to the VUC | a thermal zone of that type from a small kernel driver, reporting a steady 45 °C ([thermal.md](thermal.md)) |
| Debug console | UART1, `/dev/ttymxc0`: kernel console, and a login 20 s after boot (`ovip-sys-debug.timer` wants `serial-getty@ttymxc0.service`) | the board's PL011 `ttyAMA0`, also named `/dev/ttymxc0` by a udev rule, so the firmware's own getty runs on it, logging root in without a password; served on a TCP port (see below) |

The emulated parts' guest daemons (`nac-vucd`, `nac-lvdsd`, `nac-gnssd`, `nac-diranad`) are
systemd services of the emulation overlay; one that fails exits with an error and systemd starts
it again a second later (`Restart=on-failure`), as the part comes back after a glitch on the unit.

Every change to the firmware's files is described in
[`crates/nac-image/src/emulation.rs`](../crates/nac-image/src/emulation.rs), which documents why
each one is needed. Code that runs inside the guest is Rust ([`guest/`](../guest)): `no_std` shared
libraries linked against the firmware's own EGLIBC 2.11, see
[`guest/.cargo/config.toml`](../guest/.cargo/config.toml) and
[`guest/link/eglibc-2.11.ld`](../guest/link/eglibc-2.11.ld).

## Absent hardware

The emulated unit lacks hardware the firmware drives: the Bluetooth/Wi-Fi chip. Left alone, their services fail and are restarted
for good: `Restart=` and the `OnFailure=` recovery start them again, and every abort runs the
firmware's crash handler (`exceptionh.sh`, set as the kernel's `core_pattern`: an lz4 core dump
and a report of the whole system). On a booted machine that was about five crash reports a
minute, a failing mount of the speech data (then not installed) hundreds of times a minute and
the USB manager restarting every second; with the DLT logs this kept the emulated CPU saturated
(load 16–20), so the HMI was starved and the root shell stopped answering.

The emulation overlay ([`absent_hardware`](../crates/nac-image/src/emulation/absent_hardware.rs))
presents that hardware as absent: it masks the services that drive it, grouped by the part that
is missing, so they never start. Masking rather than a `ConditionPathExists=` on the hardware's
device, because most of them are started on demand by D-Bus: activating a masked unit fails at
once with an error for the caller, while a unit skipped by its condition counts as started and
leaves every caller waiting for the bus's activation timeout (25 s; measured on the emulator),
long enough for an HMI process's watchdog to fire. The units that require a masked one fail to
start, once, without a restart.

The table of parts, with the devices that show each on the unit and the units masked for it,
is [`absent_hardware`](../crates/nac-image/src/emulation/absent_hardware.rs) itself. In short:
the i.MX CAAM that seals the EFS key and the Bluetooth/Wi-Fi chip.

An emulated component that provides a part (the VUC's channels served by `nac-vucd`, the LVDS
back-channel served by `nac-lvdsd`, the sound cards, the Dirana3 hosted by `nac-diranad`) takes its services back by removing its part
from that table. The HMI's own processes are never masked: the audio settings application, for
one, starts without the audio services, as on a unit whose audio hardware failed. The firmware's
crash handler is kept: once the loops are gone it runs for real crashes only, which is what it is
for.

### Overlay manifest

The emulation overlay and the payload land in the overlayfs' writable layer, which a machine
keeps from boot to boot. So that a part removed from the table (or anything else the overlay
stops declaring, or a payload file the host no longer sends) really goes, `nac-init` keeps a
record of what they install, `installed.manifest` beside the writable layer
([`nac-image::manifest`](../crates/nac-image/src/manifest.rs)): each path with what was put
there (a directory, a file's content hash, a symlink's target). At every boot, before the
overlayfs is mounted, each recorded entry this boot's overlay and payload no longer declare is
removed from the writable layer itself, so the firmware's own file reappears (removing it
through the overlayfs would leave a whiteout hiding it). An entry is removed only where it is
still as installed: a file whose content has the recorded hash, a symlink with the recorded
target, a directory once it is empty. What the firmware or a user changed, and anything never
recorded, stays. The record is rewritten (written beside it, synced and renamed, and only when
it changes) before the new overlay is applied, so an interrupted boot loses nothing. Paths that
can't be recorded (not UTF-8, or with a tab or line break) are logged and installed unrecorded.

A writable layer from before the record has none; it gets the *legacy record*, a fixed table of
what the overlay of that time installed (every mask of its absent-hardware table, the mask of
the retired console unit and the link enabling it, the emulator's own units, rules and edited
firmware files), so those machines lose a mask that's no longer needed like any other. Units
the emulator retires are thus left out of the overlay rather than masked for good.

## USB

The unit's USB host ports are run by the firmware's USB manager (`usbmgr`, through udev and
libusb), and USB devices attach to them: the telematics box, a phone, a memory stick. The
emulated machine has one xHCI controller on PCI (QEMU's `qemu-xhci`, which the guest kernel's
`xhci-pci` drives) with its root hub, on bus `usb.0` ([`nac-emu`'s `usb`](../crates/nac-emu/src/usb.rs)):
shared hardware, where every emulated or passed-through device is plugged in. With it the USB
manager finds its root hub and runs; without it the manager failed and was restarted every
second. The manager was masked as absent hardware before; a machine that has the
mask loses it through the [overlay manifest](#overlay-manifest).

On the unit, Continental's kernel also has a USB diagnosis driver (`usbdiag`, built in) with a
character device `/dev/conti_usbdiag`, which reports USB faults (over-current, a link at full
speed, a disabled link) to the box manager and the sensor framework's USB plug-in. The emulator's
kernel has no such driver; both programs open the device, fail and try again.

## Client graphics

The firmware's Wayland clients (Qt Quick, WebKit, the navigation renderer) draw with OpenGL ES
through Vivante's EGL, which drives the unit's GPU. The [`soft-gpu`](../guest/crates/soft-gpu)
component replaces it, as one unit:

- **`libEGL.so.1`** (the Rust crate), installed over Vivante's. It exports the EGL calls and the
  `wl_egl_window_*` functions the firmware's programs import (Vivante's EGL exports both, so
  Qt's Wayland plugins link no separate `libwayland-egl`). A window surface renders into a Mesa
  pbuffer of the window's size; `eglSwapBuffers` reads the frame back into a `wl_shm` buffer and
  attaches it to the window's surface, which the compositor shows like any other.
- **Mesa** (24.3, softpipe), loaded privately from `/usr/lib/soft-gpu` on its surfaceless
  platform, so it never touches the firmware's old Wayland library; its `libGLESv2.so.2` and
  `libGLESv1_CM.so.1` replace Vivante's, so GL calls go straight to it (Vivante's GLES
  libraries call into Vivante's EGL and can't be loaded without it: the phone projections,
  MirrorLink and Android Auto, link both). Vivante's `libGAL.so` and `libwayland-viv.so.0`
  stay: Qt's libraries list them, without calling them.

The library also exports Vivante's direct textures (`GL_VIV_direct_texture`), which Mesa
lacks, both by name and through `eglGetProcAddress`: a texture whose pixels live in memory
the client writes, from `glTexDirectVIV` (MirrorLink draws the phone's screen into it,
RGB565) or the client's own with `glTexDirectVIVMap` (the video framework and `v4lcapture`
map each camera frame, UYVY). `glTexDirectInvalidateVIV` uploads that memory into Mesa's
texture, converting YUV to RGB (BT.601, video range), where the unit's GPU samples it
directly. The Cinemo media engine's video device (`libNmeVideoDevice.so`) looks the calls up
at run time; the planar formats its code names (YV12, NV12, I420) aren't served yet.

Mesa is built for the unit's ABI (ARMv7 soft-float, EGLIBC 2.11) by
[`mesa/build.sh`](../guest/crates/soft-gpu/mesa/build.sh) with Zig as the cross compiler, which
links against the C library of a chosen glibc version and brings its own C++ library. Zig's
headers are newer than that C library; [`eglibc-2.11-compat.h`](../guest/crates/soft-gpu/mesa/eglibc-2.11-compat.h)
reconciles the two. The script fetches libdrm and Mesa (checked against pinned checksums of the
signed releases) and writes the guest files as a payload tree; `make run` and `make runtime`
install the component when that tree exists.

The library logs to the system log under the client's name (`RadioApp: soft-gpu: …`), so its
messages reach the journal and, through the firmware's journal adapter, DLT (`SYS`/`JOUR`) for
every service, including the navigation's, whose units discard their output; a client started
from a terminal prints them there as well. `SOFT_GPU_TRACE` set in a client's environment logs
the calls that set up and show its windows; `systemctl set-environment SOFT_GPU_TRACE=1` turns it
on for every service started afterwards.

A later replacement can keep the EGL library and swap Mesa for a GLES library that streams the
commands to the host, to render on its GPU.

## Boot

The host prepares nothing but the machine's inputs; [`nac-emu`](../crates/nac-emu) (library and
the `nac-boot` command) starts QEMU with:

| Input | What it is |
|---|---|
| kernel | the zImage built below |
| initramfs | generated at every start: `nac-init` as `/init`, plus a payload of guest files below `/payload` (e.g. the display output plugin as `/payload/usr/lib/libwlxs-sw-output.so`, and the emulated components' daemons `nac-vucd`, `nac-lvdsd`, `nac-gnssd` and `nac-diranad`) |
| device tree | the `virt` board's, as QEMU makes it for the machine, with the unit's bootloader's `/chosen` properties added (`device-tree.dtb` in the run folder; see [boot.md](boot.md#in-the-emulator)) |
| disk `nac-rootfs` (read-only) | the update's decrypted root filesystem image `rootfs.fsn`, a raw UBIFS image |
| disk `nac-nand` | the emulated NAND, an image of the unit's chip (data, OOB and a descriptor of the format, [nand.md](nand.md#the-image)), created as erased flash if missing; the system's state lives here |
| disk `nac-emmc` | the emulated eMMC, created blank (3 GiB of zeros) if missing; the datastores live here (see [eMMC](#emmc)) |
| disk `nac-datastore` (read-only) | the datastore seed, with the eMMC: what the update installs onto it, as one archive |
| kernel command line | `console=ttyAMA0 loglevel=6 printk.devkmsg=on net.ifnames=0 systemd.show_status=0 mtdoops.mtddev=1` (the last as on the unit: oops records on the NAND's `oops` partition), then the unit's bootloader's parameters for the start (`nac-boot --boot-mode`, `--run-reason`; see [boot.md](boot.md)), among them `ubi.fm_autoconvert` (UBI with a fastmap) |

Disks are told apart by their virtio serial ([`nac-image::boot`](../crates/nac-image/src/boot.rs)
holds this contract). The host creates a new NAND image in full, under a temporary name renamed
into place when complete: erased flash can't be a sparse file, and writing 1 GiB takes the host
about a second, the emulated machine minutes. An existing image of another format is refused
before QEMU starts (the `nactwin` app replaces it by a fresh one and says so). `nac-init` then,
at every boot:

1. reads the chip's geometry from the NAND image's descriptor, checks that the root filesystem
   image was made for it (UBIFS records its page and eraseblock size and refuses others), and has
   the `nac-nand` driver present the disk as the unit's NAND: `mtd0` `nba`, `mtd1` `oops`,
   `mtd2` `ubi` (see [nand.md](nand.md));
2. checks the UBI partition's first eraseblock that isn't erased: it must hold UBI's header for
   that geometry, or the whole partition be erased flash; anything else stops the boot before UBI
   could misread it. It attaches UBI to `mtd2` (unless the kernel has, by `ubi.mtd=2`), which
   formats erased flash itself;
3. creates the volumes that are missing:

   | Volume | Name | Size | Contents |
   |---|---|---|---|
   | `ubi0_0` | `rootfs` | the image's | `rootfs.fsn`, copied in when missing, incomplete or changed (size and a hash of its first and last MiB, recorded after the copy); a new copy starts with an empty writable layer |
   | `ubi0_1` | `overlay` | 256 MiB | the overlayfs' writable layer (`upper/`, `work/`) and the rootfs stamp |
   | `ubi0_17` | `persist` | 64 MiB | persistence, mounted by the firmware at `/Data/mnt-wt` |
   | `ubi0_60` | `rwdata` | 128 MiB | system state, mounted by the firmware at `/mnt/oip_rw_data` (`/var`, `/opt`) |

   Empty volumes get a fresh UBIFS on their first mount; the firmware's partitions get the
   entries of their initial layout ([`nac-image::partitions`](../crates/nac-image/src/partitions.rs))
   that are missing, at every boot, so an interrupted first fill is completed while what the
   firmware has made of them stays;
4. prepares the eMMC, where the machine has one: partitions and fills it at the first boot, and
   gives it the unit's device names (see [eMMC](#emmc));
5. takes back from the writable layer what an earlier boot's emulation overlay and payload
   installed and this boot's no longer declare (see [Overlay manifest](#overlay-manifest)),
   mounts the rootfs volume read-only under an overlayfs, applies the emulation overlay and the
   payload (both idempotent: unchanged files aren't rewritten), shortens the kernel's writeback
   delay so file changes reach the NAND within seconds, and switches into the new root as the
   unit's kernel initramfs does: its tmpfs on `/tmp`, `/run` and `/dev/shm` move along (the
   firmware's `early-init` starts D-Bus in them before systemd), the emulated hardware powers on,
   the DSP's boot `avDiranaBoot` starts, and `init=` (`/sbin/init`, the firmware's `early-init`)
   replaces `nac-init` as PID 1 (see [boot.md](boot.md#in-the-emulator)).

Stopping the emulator is a power cut, and the NAND is built to survive one: the `nac-nand`
driver makes every erase and program reach the disk image before it completes, so
the image always holds what real flash would, in the order it was written, and UBI and UBIFS
recover as on the unit. That holds however QEMU ends (stopped, killed, crashed): what it wrote
is in the host's page cache, which outlives it. A power loss of the host itself is not
covered, as nothing flushes the image to the host's disk. Each step of a first boot is durable
before the next starts (the rootfs stamp is written only after the copy, and removed before a
new one), so an interrupted boot is completed by the next. To lose nothing recent, `nac-emu`
stops a machine by first running `sync` in the guest's root shell (for up to five seconds),
then quitting QEMU.

A running machine holds an exclusive lock on its run folder (`.lock`): a second program starting
the same machine fails with a clear error and leaves the first one alone. QEMU records its process
id in the run folder (`qemu.pid`). A QEMU still named there once a start has the lock outlived
the program that started it (after a crash), and is ended. Only the process that wrote the file
is ended, never one that has since been given its number: on Linux and in WSL its command line
must name the pid file, on Windows it must have started before the file was written. A start
fails with a clear error when one of the machine's ports is taken. On Windows, QEMU is also tied
to the starting program through a job object and ends with it.

On the console its log reads, for a first boot:

```text
nac-init: NAND /dev/vdb: 1024 MiB, 4096+224 byte pages, 256 KiB eraseblocks
nac-init: NAND partitions: mtd0 "nba", mtd1 "oops", mtd2 "ubi"
nac-init: UBI partition is erased flash (992 MiB): UBI formats it
nac-init: UBI attached to mtd2, 940 MiB free
nac-init: creating volume ubi0_1 "overlay" (256 MiB)
nac-init: rootfs: not installed, incomplete or another image: installing
nac-init: rootfs: copying 356 MiB into ubi0_0
…
nac-init: prepared in 2.5s                                   (a later boot)
nac-init: early audio: /usr/bin/avDiranaBoot.exe started (pid 97)
nac-init: starting /sbin/init
```

A fatal problem stops the boot with its cause on the console instead of a kernel panic.

### eMMC

The unit keeps bulky data on an eMMC beside the NAND, `/dev/mmcblk1` with three partitions
([`nac-image::emmc`](../crates/nac-image/src/emmc.rs)): raw storage that only the image I/O
service reads (p1), the read-only datastore (p2) and the read-write one (p3). The firmware's
`early-init-emmc.sh`, started by `early-init` before systemd and udev, mounts p2 read-only at
`/mnt/mmc_ovip`, checks p3 with `fsck.ext4 -y` and mounts it at `/mnt/mmc_ovip_rw`, then touches
`/run/emmc_mounted_ro` and `/run/emmc_mounted_rw`, which the units `emmc-mount` and
`emmc-mount-rw` wait for; `media-datastore` and `media-datastore-rw` link `/media/datastore`
and `/media/datastore_rw` into them. The HMI loads every screen from `/media/datastore/ui`
(applications, translations with `default.qm` linking to the English one, the display universe's
images and layouts).

The datastore's content comes from the update: tarballs its script unpacks into the partitions
(`INSTALL_TAR_FROM_FILE /mnt/mmc_ovip …` in `FirmwareList.ini`).
[`nac-image::datastore`](../crates/nac-image/src/datastore.rs) lists those the emulator installs:
the HMI's applications, languages and sounds, the default display universe (Essentiel: the
brand coding that selects another isn't readable in the emulator), radio station logos, the
navigation's folders, the speech data, and the read-write datastore's initial folders. Left out
are the other universes and the maps, a separate update.

The speech data is the bulk of it: five tarballs (`speech1`…`speech5-app-data-resource`, 1.2 GB
unpacked) that the update unpacks onto the read-only datastore like the others, after deleting
the previous version. Nuance's speech synthesis voices and the recogniser's models land in
`/mnt/mmc_ovip/media/datastore/speech` (`tts`, `asr`), read through `/media/datastore`; the
engines' own data lands in `/mnt/mmc_ovip/opt/oip/speech`, which the firmware binds over the
root filesystem's empty `/opt/oip/speech` on first access (`opt-oip-speech.automount` and
`.mount`, required by the speech service `ovip-sys-speech-app`). So the emulator installs it
onto the same partition at the same paths, and the firmware's own units mount it.

The emulator's partition sizes follow from that: the read-only datastore gets 1920 MiB for its
1.5 GiB, the read-write one the rest of the 3 GiB disk. No filesystem partition reaches 2 GiB:
the firmware's only `mke2fs`, BusyBox's, has no large file support and fails on such a device
(a larger `--emmc-size` leaves the space beyond unused). An eMMC image the guest would refuse,
such as one of an earlier layout (1 GiB, a 640 MiB datastore), is found on the host before QEMU
starts, by the guest's own check: `nac-boot` stops with an error naming the image, and the
`nactwin` app makes it afresh and says so in its sidebar (the datastore comes back from the
seed; what the unit stored on its eMMC is lost).

How the pieces divide the work:

- **Host, once per firmware version.** `nac-firmware` decrypts and verifies those payloads and
  writes the *datastore seed* (`nac-unpack datastore`): one plain tar archive of every entry,
  by its path on the unit (`mnt/mmc_ovip/media/datastore/…`), with owner, mode, date and links
  as in the payloads. About 1.6 GB, streamed from the package in about 15 s; the guest unpacks it
  without decompressing anything. The `nactwin` app keeps it next to the root filesystem in the
  firmware's cache folder, as `datastore-<hash>.tar`: the name follows from the payload list and
  the seed's format, so a change to either makes a new seed (and the guest a new fill).
- **Host, per machine.** `nac-emu` attaches the eMMC image, created blank next to the NAND image
  and kept (the read-write datastore is the unit's state), and the seed read-only, told apart
  by serial.
- **Guest, every boot.** `nac-init` checks the eMMC's first sector: zeros get the partition
  table, the table gets used, anything else stops the boot. The eMMC and its partitions get the
  unit's names in `/dev` (`mmcblk1p2` → `vdc2`), so the firmware's own script mounts them. Each
  datastore partition records the seed it was filled from (`nac-emu-datastore.stamp` at its
  root: size and a hash of the seed's first and last MiB, written only once the partition's
  entries are on the disk, so an interrupted fill is redone). One that doesn't record this
  seed is brought up to it: the read-only datastore is made afresh (with the firmware's own
  `mke2fs`, BusyBox's, which makes ext2) and filled; the read-write one gets a filesystem only
  where it has none and then the seed's entries it lacks, each written under a temporary name
  and renamed into place, so nothing the firmware wrote there is replaced and nothing
  half-written is taken for complete. Each entry goes onto its own partition only: a link in
  the seed that leads elsewhere fails the fill.
- **Emulation overlay.** A udev rule keeps those names, adds the ones the firmware's own rule
  gives an eMMC (`/dev/emmc`, `/dev/emmcp<n>`) and tags them for systemd, whose eMMC patrol
  service waits for `dev-emmc.device`.

Filling the datastore takes the emulated machine about three and a half minutes at the first
boot (QEMU on Windows: 13 s for the filesystems, three minutes unpacking 1.6 GB); later boots
only check the stamp, and a new seed (another firmware, or another payload list) fills it
anew. Stopping the machine without a sync can leave the read-write datastore unclean, which the
firmware's `fsck.ext4 -y` repairs at the next boot, as on the unit.
Without a seed (`nac-boot` without `--datastore`) the machine has no eMMC, and the firmware's
eMMC script finds nothing to mount.

## Running it

Firmware and keys are not part of this repository. `nac-unpack rootfs` (see
[firmware-update.md](firmware-update.md)) extracts `rootfs.fsn` from an update package,
`nac-unpack datastore` its datastore seed.

1. **Kernel.** `make kernel` builds it into `data/kernel/zImage` (`KERNEL`), the default of
   `NAC_KERNEL`. It runs [`emu/kernel/build.sh`](../emu/kernel/build.sh) (on Linux directly, on
   Windows in WSL: `KERNEL_WSL` names the distribution; needs an ARM cross compiler,
   `arm-linux-gnu-gcc` by default, `CROSS_COMPILE` for another), which downloads the pinned
   Linux 6.6 release and checks it against kernel.org's signed checksum, applies the patches
   [`emu/kernel/series`](../emu/kernel/series) lists, in that order, configures
   `multi_v7_defconfig` with `nac-virt.config` merged on top (failing if Kconfig drops one of
   its lines) and builds the zImage. Its tree lives in `KERNEL_WORK` (default
   `data/kernel-build`; on Windows `nactwin/kernel-build` in the WSL home, as the kernel's
   sources need a case-sensitive filesystem). Builds are incremental; a change to the series,
   a patch, the fragment, the script or the compiler makes the tree anew from the release.

   A component that needs the kernel changed appends its patch (`-p1`, applying cleanly with
   `git apply` after the ones before it) to `series` and puts the options it needs in
   `nac-virt.config`, so every component's change goes into the one kernel.
2. **Guest code.** `make guest` builds `nac-init`, `nac-vucd`, `nac-lvdsd` and `nac-gnssd` (static,
   `armv7-unknown-linux-musleabi`: `rustup target add armv7-unknown-linux-musleabi`), the display
   output plugin and the EGL library (need the firmware's libraries in `data/guest-sysroot/`).
   Mesa, for client graphics (on Linux; on Windows in WSL; needs meson, ninja, Mako, bison, flex
   and the ARM cross binutils):
   ```sh
   guest/crates/soft-gpu/mesa/build.sh <zig> data/soft-gpu data/soft-gpu/payload
   ```
3. **Boot.** Set `NAC_ROOTFS`, `NAC_NAND`, `NAC_QEMU` (`--qemu <exe>` or, on Windows,
   `--wsl <distro>`), for the eMMC `NAC_DATASTORE` (the seed) and, for a kernel other than
   `make kernel`'s, `NAC_KERNEL` in `local.mk`, then `make run`, which runs
   ```sh
   nac-boot --kernel <zImage> --init <nac-init> --rootfs <rootfs.fsn> --nand <nand.img> \
     [--datastore <datastore.tar>] --payload /usr/lib/libwlxs-sw-output.so=<plugin> \
     --vucd <nac-vucd> --lvdsd <nac-lvdsd> --gnssd <nac-gnssd> --share . \
     [--qemu <exe> | --wsl <distro>]
   ```
   (`nac-boot --help` for ports, sizes, the eMMC image and the run folder). Delete the NAND and
   eMMC images (`emmc.img` next to the NAND's) to start from a factory-fresh unit. Interrupting
   `nac-boot` (Ctrl+C) is a power cut.
4. **Virtual dashboard.** `make runtime` assembles the folder the `nactwin` app starts machines
   from (`target/release/runtime`: `zImage`, `nac-init`, `nac-vucd`, `nac-lvdsd`, `nac-gnssd`, `payload/`, and with
   `NAC_QEMU_DIR` a QEMU build in `qemu/`). It sits next to the release build's executable, where the app looks
   first, so `target/release/nactwin` boots machines with it; elsewhere, point the app
   at it with `--runtime` or `NACTWIN_RUNTIME`, or put it next to the executable as `runtime/`.
   `make` (or `make dist`) embeds that folder into the executable (`target/dist/nactwin`),
   building the kernel first unless `NAC_KERNEL` names another: a single portable file that unpacks its runtime into its data folder (`nactwin-data/runtime/<id>`) on first
   start.

Each start needs only QEMU; no root rights, image tools or Linux host. The shared folder
(`--share`, at `/mnt/host` in the guest) needs a QEMU with 9p support, which builds for Windows
lack; nothing depends on it.

While it runs, the machine serves seven loopback ports, free ones picked at every start (or fixed
with `nac-boot`'s port options); `nac-boot` prints them, and the `nactwin` app shows them in its
details panel:

| Channel | Use |
|---|---|
| serial console | the unit's debug console, as a serial cable to it would carry it: kernel and systemd messages and a root shell. Any raw TCP client attaches, e.g. `ncat 127.0.0.1 <port>` or PuTTY (raw), one at a time; the `nactwin` app shows it on the cockpit's laptop |
| `emu/nacsh.py --port <shell port> -- <command>` | run a command in the guest (root shell on a dedicated virtio console), with clean output and exit status |
| `emu/screenshot.py --port <QMP port> <file.png>` | save the display (the path is resolved by QEMU) |
| VNC | watch the display |
| VUC link | the vehicle's side of the emulated vehicle controller, a line protocol (`ignition off`, …; see [vuc.md](vuc.md)); one client at a time: the `nactwin` app's controls while the ignition is on, then its switch-off |
| touch link | the fingers on the touchscreen, a line protocol (`touch 0:400,240`, …; see [lvds.md](lvds.md)); one client at a time, the `nactwin` app while the machine runs |
| position link | where the car is, for the emulated GNSS receiver, a line protocol (`fix 48.1374 11.5755 519 13.9 90`, …; see [positioning.md](positioning.md)); one client at a time; without one the car is parked in Frankfurt |
| `/mnt/host` in the guest | the repository, shared live where QEMU has 9p: guest builds are usable without restarting (e.g. bind-mount a fresh plugin build over `/usr/lib/libwlxs-sw-output.so`, then `systemctl restart wayland`) |
| `serial.log`, `qemu.log` (run folder) | everything the serial console printed since the start (kernel, nac-init, systemd, crash reports), whether a client was attached or not; QEMU's own messages |
| `dlt-receive -a localhost` (guest) | the firmware's DLT logs |

The debug console works as on the unit, its login 20 s after boot included, except that it logs
root in right away where the unit asks for a login
([`nac-image::emulation`](../crates/nac-image/src/emulation.rs)). The console is a plain serial
line: the guest isn't told the terminal's size, so full-screen programs assume 80×24 until
`stty rows <r> cols <c>` says otherwise. The `nactwin` app starts QEMU paused, attaches to the
console and only then lets the guest run, so its console has everything from the kernel's
first line; a client attaching later sees what follows (and `serial.log` has the rest).

## Speed

QEMU emulates the unit's CPU in software (TCG), each emulated core on a host thread of its own.
The machine has the unit's four cores by default; up to eight, the most the `virt` board's GICv2
interrupt controller serves, can be given (`--cpus`,
[`MachineConfig::cpus`](../crates/nac-emu/src/machine.rs)), and the firmware runs unchanged on
them. Measured on a booted machine, eight cores didn't keep the emulated CPU any less busy: the
extra time went into the same failure loops.

More cores don't make up for work that only exists in the emulator. What kept the emulated CPU
busy on a booted machine (measured from `/proc` every 15 s, DLT and the crash reports) was mostly
failure handling: services failing for data or devices the emulator doesn't provide yet, each
failure running the crash handler (an lz4 core dump of up to 140 MB and a system report) and a
recovery that waits five minutes for a readiness message systemd rejects (firmware behaviour:
`recovery@.service` accepts notifications from its main process only, and `recovery.exe` is its
child). Next came processes polling for absent devices (the sensor framework's CAN plugin opening
`/dev/vuc_can` a few times a second, the RTP router `/dev/rtp_*`, a dozen processes waiting for
the error memory daemon's `/tmp/sem`), then the firmware's own logging (DLT, the `top` monitors).
The emulated GPU barely shows: rendering in software matters once screens are drawn, not at boot.


- **Boots** the update's untouched `rootfs.fsn` to systemd's default target, with QEMU on Linux,
  in WSL or natively on Windows; root shell, live share (where available), display and
  screenshots work. A first boot formats the NAND's UBI partition and copies the root filesystem
  into it: `nac-init` takes about 105 s with QEMU on Windows, and about three and a half
  minutes more to fill the eMMC's datastore.
  Later boots reuse the NAND and eMMC and are in the firmware's init after about 3 s; the
  compositor runs about 30 s after a first boot's preparation.
- **Datastore:** the firmware mounts the eMMC's datastores itself (and binds the speech data
  over `/opt/oip/speech` at its first access), its eMMC units are satisfied,
  and the HMI processes find the display universe and register their screens from
  `/media/datastore/ui`.
- **Running:** D-Bus, persistence (`pas-daemon`), lifecycle management (`nodestatemanager-daemon`).
  Getting there required three emulation fixes: mounting `/run` and `/tmp` before `early-init`
  (it starts D-Bus before systemd would hide its socket), providing the second writable volume
  for `/var` and `/opt`, and pointing `/var/run` at `/run`.
- **NAND:** the unit's chip and partitions; the firmware's block manager NBA runs on its raw
  partition, and the persistence's VLow container keeps its emergency images there
  ([nand.md](nand.md)).
- **Lifecycle:** the emulated VUC asks for user-on at boot, so the lifecycle reaches user-on and
  the application framework starts the HMI applications; switching the ignition off walks the
  firmware through visual-off into its shutdown ([vuc.md](vuc.md)). Services that fail for lack
  of hardware can't restart the whole unit.
- **Compositor:** `winston` runs on the software output plugin with both outputs (touchscreen
  at x=0, cluster feed at x=800) and repaints them; its watchdog stays satisfied. Window drawing
  (`draw_view`, buffer upload, blending) is implemented and unit-tested but hasn't drawn a real
  client window yet: the firmware has no plain `wl_shm` client, and the HMI's clients need
  OpenGL ES (next step).
- **Not running:** services that need hardware the emulator lacks, masked (see
  [Absent hardware](#absent-hardware)).
- **Still failing,** with those masked (load about 9–10 instead of 16–20, the root shell
  answering within seconds), and not for lack of hardware: the navigation without its map data
  (`NavKitApp` crashes and is restarted at once), services missing data or keys (MirrorLink's
  configuration, the EFS security services) and the recovery handler itself, which aborts at the
  end of each recovery. The speech service (`OVIPSpeechService`) finds its data but doesn't
  report ready within its 120 s start timeout on a first boot's loaded machine: it gets a few
  seconds of CPU in that time, and later needs the compositor.
- The persistence stores start empty: no application has its resource table, so every key read
  fails. The settings application, the first screen the HMI shows after a first boot, crashes
  on it (a key's missing file path, `profilePicture1`, reaches its logger as a null string), and
  the UI framework's zone watchdog then removes the screen. The firmware's registry
  (`/usr/share/ovip/Si/*_ERG_EmbRegistryIDs.csv`) lists each key with its application, size and
  default.

## Roadmap

1. **Client graphics:** software EGL/GLES for Qt's Wayland clients (done: the `soft-gpu`
   component loads in the firmware's clients; shown on screen once the HMI runs).
2. **HMI:** satisfy the lifecycle, persistence and vehicle-signal dependencies until the HMI and
   the cluster map render.
3. **Input:** touch (done: the LVDS back-channel, [lvds.md](lvds.md)); steering-wheel and panel
   keys; vehicle signals.
4. **Virtual dashboard:** one portable executable per platform (Windows, macOS, Linux). It takes
   the original update packages and boots the untouched root filesystem under an overlayfs
   (done: `nactwin` as one executable with QEMU, the guest kernel and the guest components
   embedded, verified on Windows); left: builds for macOS and Linux with their QEMU, and the map
   data. QEMU (GPL-2) ships with its source offer.
