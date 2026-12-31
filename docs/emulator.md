# Emulator

The emulator boots the head unit's original root filesystem (firmware 21.08.90.52) in an x86-64
QEMU `q35` virtual machine under host hardware virtualization (WHPX on Windows, KVM on Linux), with
the ARMv7 userland running under static `qemu-arm` (`binfmt_misc`; see [usermode.md](usermode.md)),
and virtual devices for its hardware. The [virtual dashboard](dashboard.md) shows both outputs
and handles touch, steering-wheel and panel input.

## Design

| Area | On the unit | In the emulator |
|---|---|---|
| CPU and ABI | i.MX6 Quad; userland ARMv7, soft-float EABI (`/lib/ld-linux.so.3`) | QEMU `q35`, host CPU under WHPX (Windows) or KVM (Linux), up to 8 virtual CPUs, at least the unit's 4 (see [Speed](#speed)); ARMv7 firmware processes run under static `qemu-arm` (`-cpu cortex-a9`, `-B 0`, user mappings below `0x3f000000`; see [usermode.md](usermode.md)) |
| RAM | 2 GB DDR3 | 5 GiB by default (`--memory 5120`): the unit's 2 GB plus the [emulation's overhead](architecture.md#memory) |
| Kernel | 3.10.17-rt12 i.MX BSP with Continental drivers | Linux 6.6 LTS (`6.6.165`, built by `make kernel`), the machine's own configuration, [`emu/kernel/nac-common.config`](../emu/kernel/nac-common.config) and the board's, [`nac-x86_64.config`](../emu/kernel/nac-x86_64.config) (`CONFIG_PREEMPT`, `CONFIG_CGROUP_FAVOR_DYNMODS`, `CONFIG_BINFMT_MISC`, `CONFIG_OF`, legacy cgroups, virtio, 9p, uinput/CUSE, MTD/UBI/UBIFS, overlayfs, sound, I2C, eCryptfs, netfilter, USB device classes), `SETUP_DTB` support ([`x86-dtb.patch`](../emu/kernel/x86-dtb.patch) and [`qemu-setup-dtb.patch`](../emu/kernel/qemu-setup-dtb.patch), see [boot.md](boot.md)), and drivers of ours: the [low-voltage detector](../emu/kernel/nac-vlow.patch), the [NAND](../emu/kernel/nac-nand.patch), the [VUC bus](../emu/kernel/vuc-bus.patch) (see [vuc.md](vuc.md)), the [SoC temperature](../emu/kernel/soc-thermal.patch) (see [thermal.md](thermal.md)), the [SoC's GPIOs](../emu/kernel/nac-gpio.patch) (see [gpio.md](gpio.md)), the [bootloader exchange data](../emu/kernel/nac-shm-access.patch) (see [imageio.md](imageio.md)), the [sound cards](../emu/kernel/nac-audio.patch) (see [sound.md](sound.md)), the [I2C buses](../emu/kernel/nac-i2c.patch) (see [i2c.md](i2c.md)), the [CAAM](../emu/kernel/caam-blob.patch) with the unit's eCryptfs extension for it ([`blob_key`](../emu/kernel/ecryptfs-blob-key.patch)) (see [caam.md](caam.md)) and [Continental's devices](conti-devices.md) (the kernel trace buffer, the telematics box's USB supervision, the watchdog proxy), applied in the order of [`emu/kernel/series`](../emu/kernel/series) |
| Boot | the bootloader's parameters (`root=`, `run_rsn=`, `boot_inf=`, `img_inf_raw=`), the kernel's initramfs starting the DSP's boot (`avDiranaBoot`) and switching to the root filesystem | the host appends the bootloader's parameters ([`nac-image::bootloader`](../crates/nac-image/src/bootloader.rs)); [`nac-init`](../guest/crates/nac-init) does what the initramfs does ([boot.md](boot.md)) |
| Init | systemd 204 via `early-init` | unchanged, started by `nac-init` |
| GPIOs | the i.MX6's seven banks, used by kernel drivers and through sysfs | the same lines at the same numbers, their other end for the emulated peripherals at `/dev/nac-gpio` ([gpio.md](gpio.md)) |
| NAND | raw NAND, 1 GiB (4 KiB pages with 224 bytes OOB, 256 KiB eraseblocks): `mtd0` the raw partition of the firmware's block manager NBA, `mtd1` oops records, `mtd2` UBI | a disk image of the same chip, data and OOB, presented by the guest kernel's `nac-nand` driver with the unit's partitions and device tree node, written through like flash ([nand.md](nand.md)) |
| Root filesystem | read-only UBIFS on NAND | the update's `rootfs.fsn` copied unchanged into a UBI volume, under an overlayfs whose writable layer holds the emulation overlay ([`nac-image::emulation`](../crates/nac-image/src/emulation.rs)), remounted read-only before handover so `/` starts read-only while `remount,rw` and `remount,ro` work afterwards |
| Writable state | UBI volumes `ubi0_17` (persistence) and `ubi0_60` (`/var`, `/opt`) | the same volumes, initial contents from [`nac-image`](../crates/nac-image) |
| eMMC | `mmcblk1`: raw storage for the image I/O service (p1), the read-only datastore (p2: HMI resources, radio logos, speech, maps) and a read-write one (p3), ext4, mounted by the firmware's `early-init-emmc.sh` | the update partitions and formats the blank image as on the unit. Synchronous SD host probing keeps it at `mmcblk1`; see [eMMC](#emmc) |
| Maps | installed by the navigation from a map update into the datastore's navigation folder (`/media/datastore/nav`) | an ext2 image of that folder with the map update installed, built on the host and mounted over it read-only; see [Maps](#maps) |
| Display | Vivante GPU, two LVDS outputs | virtio-gpu framebuffer 1600×480 holding both 800×480 outputs; the compositor draws through our software output plugin `libwlxs-sw-output.so` ([`guest/crates/sw-output`](../guest/crates/sw-output), pixel work in [`guest/crates/blit`](../guest/crates/blit); ABI in [winston-output-abi.md](winston-output-abi.md)); the [overlay](../crates/nac-image/src/emulation/splash.rs) pads each row of the touchscreen boot logo to 1600 pixels so the cluster half stays black |
| Client graphics | Vivante's EGL and OpenGL ES 1 and 2 on the GPU (Qt Quick needs ES 2), with its direct textures for video | the `soft-gpu` component: our `libEGL.so.1` (EGL and the direct textures) over Mesa's OpenGL ES 1 and 2, rendering on the host GPU via `virgl` by default (`virtio-gpu-gl-pci`) with automatic fallback to `softpipe` in software (see [Client graphics](#client-graphics) and [gpu-acceleration.md](gpu-acceleration.md)) |
| Phone projection picture | Cinemo NME media engine (CarPlay, Android Auto): i.MX6 VPU hardware decoder (`libNmeVideoVPU.so`) and Vivante 2D/IPU video device (`NmeDeviceVIV`) | the emulation overlay edits `/usr/lib/cinemo/cinemo_classes.xml` ([`nac-image::emulation::media`](../crates/nac-image/src/emulation/media.rs)) to remove `NmeCodecVPU` (falling back to the firmware's own software decoder, `NmeCodecNvdecSW`) and remap `NmeDeviceVIV` to our thin shim `libNmeVideoSoftShm.so` ([`guest/crates/soft-video`](../guest/crates/soft-video)), which appends `swap-chain=Wayland-SHM` to the device URL when absent and forwards synchronously to `NmeCreateDeviceSoftVideo` (converting YUV in software and presenting over `wl_shm`); USB video is off, as in the car (`MMS_VIDEO_ENABLED`, `0x8118 = 0` in the hardware info) |
| Vehicle coding | diagnostic telecoding and calibration | the sidebar reads the firmware's public resource descriptors and defaults. The host stores differences from the car in `settings.json`. A changed package installs the effective coding at the next boot through the persistence administrator. Enabling a menu does not supply signals from its vehicle controller. |
| Image I/O | factory-written boot records (FCB/DBBT), hardware info, and secured coding on raw flash; the bootloader's exchange data in RAM, `/proc/oip/ssw/shm_access` | boot records, hardware info (`0x0606`), and secured coding (`0x0636`) filled in idempotently on the raw partition when the host prepares a NAND image; `nac-init` reading the exchange data's images from NBA as the bootloader does, for the guest kernel's `nac-shm-access` driver ([imageio.md](imageio.md)) |
| Low-voltage detector | a supply monitor on GPIOs, `vlow_handler.ko`: `/dev/vlow`, the persistence's emergency page on flash | the guest kernel's `vlow_handler` driver, its supply line set from the host's power supply ([vlow.md](vlow.md)) |
| Kernel trace buffer | Continental's `kmod_printk()` lines in `/dev/conti_kmod_tracing`, read by the trace router | the guest kernel's `conti_kmod_tracing` driver, fed by the USB supervision ([conti-devices.md](conti-devices.md)) |
| Watchdog | `/dev/watchdog`, a proxy: the kernel toggles a lifesign for the VUC, which resets the SoC when it stops | the guest kernel's `conti_wdog` driver, the lifesign an attribute that `nac-vucd` watches ([conti-devices.md](conti-devices.md#the-watchdog-proxy)) |
| Vehicle controller | the VUC, a microcontroller on SPI: `/dev/vuc_*` | `nac-vucd`, a guest daemon serving every `/dev/vuc_*` device the firmware opens with CUSE (lifecycle, keys, CAN, audio, diagnosis, software loading, trace), told the vehicle's state by the host over a virtio serial port; the driver's bus with the link's state (`sync_state`) from a kernel patch ([vuc.md](vuc.md)) |
| Outside temperature | sensor wired to the BSI | The [weather component](../crates/nactwin/src/weather.rs) samples the GNSS location or uses a fixed reading. The cluster and CAN `0x0F6` share the [BSI reading](vuc.md). |
| Instrument cluster | an off-board ECU on the vehicle's comfort CAN bus (12" panoramic display: LVDS2 map pane plus CAN-fed header audio/clock, speed limit and guidance) | `nac-cluster` decodes outgoing CAN frames (`can <id> <hex>`) from the VUC link and the clock broadcast (`0x276`) directly from the host BSI. `nactwin` renders the cluster ([cluster.md](cluster.md)) |
| Sound | the ESAI, three SSI, and S/PDIF cards, all into the Dirana3 audio DSP on I²C, which drives the amplifier | the same ALSA cards from our guest driver [`nac-audio`](../emu/kernel/nac-audio.patch), played through virtio sound devices by QEMU on the host's speakers (or silently); the DSP is the emulated Dirana3, following volume, mute and routing ([sound.md](sound.md), [dirana.md](dirana.md)) |
| I2C | four i.MX I2C controllers, reached from user space through i2c-dev as the device tree's `i2c-config` node lists them | the same buses from our guest driver [`nac-i2c`](../emu/kernel/nac-i2c.patch), with that node; their devices emulated in user space ([i2c.md](i2c.md)): the gyroscope and the accelerometer on bus 0 ([positioning.md](positioning.md)), the Dirana3 on bus 2 ([dirana.md](dirana.md)) |
| Radio, audio DSP | NXP Dirana3 on I²C bus 2 (two AM/FM tuners and the audio DSP), with a reset and a handshake GPIO, booted by the firmware's `avDiranaBoot` | `nac-diranad`, a guest daemon hosting the chip on the bus, its tuners receiving the stations the host puts on air where the car is, from real transmitters; the first tuner's station plays from its live stream on the host ([dirana.md](dirana.md), [broadcast.md](broadcast.md)) |
| Key sealing | the i.MX CAAM, keyed by the SoC's fused master key: seals the encrypted file store's key (`caam_blob`, `cbc(aes_blob)`) | the `caam_blob` driver in our kernel, keyed by a per-machine master key the host passes as a fw_cfg item ([caam.md](caam.md)) |
| Touch, display control | the touchscreen's LVDS back-channel, `lvds_ts.ko`: `/dev/lvds_ts` and the input devices "Continental Local Gestures", "Global Gestures", "Handwriting" | `nac-lvdsd`, a guest daemon serving `/dev/lvds_ts` with CUSE and the input devices with uinput, as the driver of a healthy display does; the host's finger reaches it over a virtio serial port ([lvds.md](lvds.md)) |
| Positioning | a SiRF GNSS receiver on UART3 (`/dev/ttymxc2`) with its time pulse (`pps_gpio_irq.ko`: `/dev/pps_timestamp`) and power lines on GPIOs; a gyroscope (`positioning.ko`: `/dev/gyro`) and an accelerometer on I2C1 | the guest kernel's `nac-positioning` drivers (the unit's devices, the UART) on the emulated GPIO controller and I2C buses, and `nac-gnssd`, the receiver at the wires' far end and the sensors on the bus; the host says where the car is over a virtio serial port ([positioning.md](positioning.md)) |
| Keys | VUC | the VUC's key channel, from the host's `key` and `turn` messages ([vuc.md](vuc.md)) |
| Ethernet | the SoC's, unconnected in the car | none (`-nic none` keeps QEMU from attaching a default PCI NIC and user-mode network that would reach the host's loopback services) |
| USB host | the i.MX6's USB host ports behind an onboard four-port Microchip USB4604 compound hub (`0x0424:0x4604` hub and `0x0424:0x2530` Hub Feature Controller on Bus 3) | two PCI xHCI controllers (`qemu-xhci`): primary `usb.0` (PCI slot `0x18`, five USB 2.0 and four SuperSpeed USB 3.0 ports, carrying the telematics box on port 1 and physical host USB passthrough on the remaining ports) and `usb-onboard.0` (PCI slot `0x19`, two USB 2.0 ports on Bus 3 carrying the emulated USB4604 hub on port 1 and its HFC on port 2, plus one unused USB 3.0 root port on Bus 4); see [USB](#usb) and [usb.md](usb.md) |
| Telematics box | a separate unit with its own SIM on USB (a network device), talking MQTT to the head unit | `nac-atb`, a host-side program that QEMU puts on the USB bus with `usb-redir`, its network side QEMU's user-mode network; present by default, see [atb.md](atb.md) |
| SoC temperature | the i.MX6's sensor, thermal zone 0 (`imx_thermal_zone`), read by the lifecycle manager and passed on to the VUC | a thermal zone of that type from a small kernel driver, reporting a steady 45 °C ([thermal.md](thermal.md)) |
| Bluetooth and Wi-Fi | a CSR9300 (Hydra) on SDIO and UART2, Qualcomm's Hydra driver modules, CSR's Synergy stacks in user space | the chip on the host (`nac-csr`, run by `nac-emu`) behind our modules under the Hydra driver's names (`emu/kernel/modules/csr`), which the firmware's scripts load: `hydra_core` gives `/dev/ptap` and relays it to the chip, carried over a virtio serial port by `nac-csrd`, and `unifi_sdio` gives `/dev/unifi0`, the Wi-Fi interfaces and `/proc/driver/unifi0` and relays them the same way; an idle chip: nobody in range, a hotspot nobody joins ([bluetooth-wifi-chip.md](bluetooth-wifi-chip.md)) |
| Apple authentication chip | on SPI (`/dev/spidev1.0`), reset by GPIO 9 | a chip in software on the host, on I2C bus 3 through `nac-mfid`, if the user has a key and certificate of their own; otherwise none ([carplay-chip.md](carplay-chip.md)) |
| Debug console | UART1, `/dev/ttymxc0`: kernel console, and a login 20 s after boot (`ovip-sys-debug.timer` wants `serial-getty@ttymxc0.service`) | QEMU's 16550 serial port `ttyS0`, also named `/dev/ttymxc0` by a udev rule, so the firmware's own getty runs on it, logging root in without a password; served on a TCP port (see below) |

The emulated parts' guest daemons (`nac-vucd`, `nac-lvdsd`, `nac-gnssd`, `nac-diranad`,
`nac-csrd`, `nac-mfid`, `nac-usbd`) are systemd services of the emulation overlay running in the
root CPU control group
(`cpu:/`) at elevated priority (`Nice=-10`) so the firmware's boot cgroup policy cannot starve
them behind the services waiting on them. One that fails exits with an error and systemd starts
it again (`Restart=on-failure` a second later, or `Restart=always` for `nac-csrd`), as the part
comes back after a glitch on the unit.

Every change to the firmware's files is described in
[`crates/nac-image/src/emulation.rs`](../crates/nac-image/src/emulation.rs), which documents why
each one is needed. Code that runs inside the guest is Rust ([`guest/`](../guest)): `no_std` shared
libraries linked against the firmware's own EGLIBC 2.11, see
[`guest/.cargo/config.toml`](../guest/.cargo/config.toml) and
[`guest/link/eglibc-2.11.ld`](../guest/link/eglibc-2.11.ld).

## Failures

Every part of the unit the firmware drives is emulated, so the firmware's own handling of
failures runs as shipped: `Restart=` restarts a failed service, its `OnFailure=` recovery
(`recovery.exe`) restarts it again and, when it keeps failing, asks the node health monitor to
restart the whole unit; the lifecycle's recovery stops the lifesign, and the VUC resets the unit
([vuc.md](vuc.md#the-watchdog)); every abort runs the firmware's crash handler (`exceptionh.sh`,
the kernel's `core_pattern`: an lz4 core dump and a report of the whole system). The emulation
overlay masks no firmware unit and changes none of its timeouts, restart settings or the node
health monitor's configuration. A failure in the emulator is a gap in the emulation (a device
that behaves differently, factory content the unit has, a kernel feature it offers) and is
closed there.

While parts were still missing, their services failed for good, and the churn of restarts and
crash reports saturated the emulated CPU. The overlay masked them then, part by part, and
rejected the node restarts the recovery asked for (`no_restart_apps = recovery.exe`); both went
with the last missing part. A machine that still has them loses them through the overlay
manifest.

### Overlay manifest

The emulation overlay and the payload land in the overlayfs' writable layer, which a machine
keeps from boot to boot. So that whatever the overlay stops declaring (a mask, an edited
firmware file, or a payload file the host no longer sends) really goes, `nac-init` keeps a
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
what the overlay of that time installed (every mask of the parts it lacked, the mask of
the retired console unit and the link enabling it, the emulator's own units, rules and edited
firmware files), so those machines lose a mask that's no longer needed like any other. Units
the emulator retires are thus left out of the overlay rather than masked for good.

## USB

The Wave 2 unit's USB host ports sit behind an onboard four-port Microchip USB4604 compound hub
(hub function `0x0424:0x4604` at Bus 3, device address 2, and integrated Hub Feature Controller
`0x0424:0x2530` at Bus 3, device address 3) watched by the firmware's USB manager (`usbmgr`,
through udev and libusb) and the sensor framework's USB plug-in (`libUsbPlugIn`). The emulated
machine attaches two PCI xHCI controllers (QEMU's `qemu-xhci`, driven by Linux's `xhci-pci`;
[`nac-emu`'s `usb`](../crates/nac-emu/src/usb.rs)):

- primary controller `usb.0` (PCI slot `0x18`, five USB 2.0 ports on Bus 1 and four SuperSpeed
  USB 3.0 ports on Bus 2): port 1 carries the telematics box (`nac-atb`) when present, and the
  remaining ports are free for physical USB passthrough;
- onboard-hub controller `usb-onboard.0` (PCI slot `0x19`, two USB 2.0 ports on Bus 3 and one
  unused USB 3.0 root port on Bus 4): port 1 carries the host-side emulated USB4604 hub
  (`0x0424:0x4604`, Bus 3 device 2) and port 2 carries its Hub Feature Controller (`0x0424:0x2530`,
  Bus 3 device 3) ([`nac-usb-hub`](../crates/nac-usb-hub)), answering standard USB 2.0 hub class
  requests and the vendor register reads used for telematics-box VBUS and over-current monitoring.

With the xHCI controllers present, `usbmgr` runs without restarting. The manager was masked before;
a machine that has the mask loses it through the [overlay manifest](#overlay-manifest).

Continental's kernel also supervises the telematics box on USB and reports its faults (a link
at full speed, a disabled link, the error rate) to the box manager through `/dev/conti_usbdiag`;
the sensor framework's USB plug-in passes the vehicle's state the other way. The guest kernel's
`conti_usbdiag` driver does the same, see [conti-devices.md](conti-devices.md#the-usb-supervision).

Physical host USB devices on Windows are bridged onto `usb.0` through [`nac-usb`](../crates/nac-usb)
using `usbipd-win` and QMP hot-plug (`usb-redir`), selectable from the `nactwin` sidebar without
replacing Windows device drivers; iPhones that are set up for CarPlay go through Windows' own
WinUSB driver instead. See [usb.md](usb.md).

The media device monitor (`mms-device-monitor`) also prepares USB device-mode FunctionFS for
phone role-switching by loading `g_ffs` (using the unit's `carplay_ncm.conf` Ethernet parameters)
and mounting `functionfs` on `/dev/ffs-conti`. The guest kernel
([`emu/kernel/nac-common.config`](../emu/kernel/nac-common.config)) provides `CONFIG_USB_GADGET`,
`CONFIG_USB_FUNCTIONFS=m` with NCM as on the unit, and `usbip-vudc` as the device controller,
whose USB host is outside the machine; see
[the USB role switch](usb.md#wired-carplay-the-usb-role-switch).

## Client graphics

The firmware's Wayland clients (Qt Quick, WebKit, the navigation renderer) draw with OpenGL ES
through Vivante's EGL, which drives the unit's GPU. The [`soft-gpu`](../guest/crates/soft-gpu)
component replaces it, as one unit:

- **`libEGL.so.1`** (the Rust crate), installed over Vivante's. It exports the EGL calls and the
  `wl_egl_window_*` functions the firmware's programs import (Vivante's EGL exports both, so
  Qt's Wayland plugins link no separate `libwayland-egl`). A window surface renders into a Mesa
  pbuffer of the window's size; `eglSwapBuffers` reads the frame back into a `wl_shm` buffer and
  attaches it to the window's surface, which the compositor shows like any other.
- **Mesa** (24.3, `virgl` and `softpipe`), loaded privately from `/usr/lib/soft-gpu` on its
  surfaceless platform, so it never touches the firmware's old Wayland library; its
  `libGLESv2.so.2` and `libGLESv1_CM.so.1` replace Vivante's, so GL calls go straight to it
  (Vivante's GLES libraries call into Vivante's EGL and can't be loaded without it: the phone
  projections, MirrorLink and Android Auto, link both). Vivante's `libGAL.so` and
  `libwayland-viv.so.0` stay: Qt's libraries list them, without calling them. When the host passes
  `nac.gpu=virgl` (the default `Gpu::Auto` where the host supports `virgl`), `soft-gpu` renders
  through `virgl` on the host GPU; otherwise it falls back to `softpipe` in software (see
  [gpu-acceleration.md](gpu-acceleration.md)).

The library also exports Vivante's direct textures (`GL_VIV_direct_texture`), which Mesa
lacks, both by name and through `eglGetProcAddress`: a texture whose pixels live in memory
the client writes, from `glTexDirectVIV` (MirrorLink draws the phone's screen into it,
RGB565) or the client's own with `glTexDirectVIVMap` (the video framework and `v4lcapture`
map each camera frame, UYVY). `glTexDirectInvalidateVIV` uploads that memory into Mesa's
texture, converting YUV to RGB (BT.601, video range), where the unit's GPU samples it
directly. The Cinemo media engine's EGL video device (`NmeDeviceEGL` in `libNmeVideoDevice.so`)
names planar YUV formats (`YV12`, `NV12`, `I420`) and allocates through `/dev/mxc_ipu`, but the
emulator instead removes `NmeCodecVPU` and routes Cinemo's default `NmeDeviceVIV` class in
`/usr/lib/cinemo/cinemo_classes.xml` to a thin `no_std` shim (`libNmeVideoSoftShm.so` from
[`guest/crates/soft-video`](../guest/crates/soft-video)). Because `NmeCreateDeviceSoftVideo`
selects its swap-chain from a hard-coded fallback order in `libNmeVideoDevice.so` that defaults to
`Wayland-VIV` whenever the device URL omits `swap-chain=`, the shim appends
`swap-chain=Wayland-SHM` for the synchronous factory call (restoring the caller's URL pointer on
return) and forwards to `NmeCreateDeviceSoftVideo`, so the phone's H.264 picture in CarPlay
(`conn_DigitalIPodOut`) and Android Auto (`conn_AndroidAutoProjection.out`) decodes via
`NmeCodecNvdecSW` and is presented as `XRGB8888` frames over `wl_shm` without needing
`/dev/mxc_ipu`, `/dev/mxc_vpu`, or planar YUV direct textures in `soft-gpu`. Both programs open
their window without naming a device, which leaves the engine's default, `NmeDeviceVIV`.
MirrorLink and the cameras don't use the engine: they draw through the direct textures above.

Mesa is built for the unit's ABI (ARMv7 soft-float, EGLIBC 2.11) by
[`mesa/build.sh`](../guest/crates/soft-gpu/mesa/build.sh) with Zig as the cross compiler, which
links against the C library of a chosen glibc version and brings its own C++ library. Zig's
headers are newer than that C library; [`eglibc-2.11-compat.h`](../guest/crates/soft-gpu/mesa/eglibc-2.11-compat.h)
reconciles the two. `make mesa` runs it on the pinned releases of Zig, libdrm and Mesa
([External files](#external-files)). It writes the guest files as a payload tree. `make runtime` builds it and
installs the component; `make run` installs it when the tree exists.

The library logs to the system log under the client's name (`RadioApp: soft-gpu: …`), so its
messages reach the journal and, through the firmware's journal adapter, DLT (`SYS`/`JOUR`) for
every service, including the navigation's, whose units discard their output; a client started
from a terminal prints them there as well. `SOFT_GPU_TRACE` set in a client's environment logs
the calls that set up and show its windows; `systemctl set-environment SOFT_GPU_TRACE=1` turns it
on for every service started afterwards.

The `nactwin` dashboard uses `Gpu::Auto` by default (`nac-boot --gpu auto|virgl|software`),
falling back to software rendering with a sidebar notice if the host cannot run `virgl`. See
[gpu-acceleration.md](gpu-acceleration.md) for the split 2D/3D device layout, Windows ANGLE
bundling, and the Mesa readback workaround.

## Boot

The host prepares nothing but the machine's inputs; [`nac-emu`](../crates/nac-emu) (library and
the `nac-boot` command) starts QEMU with:

| Input | What it is |
|---|---|
| kernel | the image built by `make kernel` |
| initramfs | generated at every start: `nac-init` (x86-64) as `/init`, static `qemu-arm` as `/qemu-arm`, plus a payload of guest files below `/payload` (e.g. the display output plugin as `/payload/usr/lib/libwlxs-sw-output.so`, and the emulated components' daemons `nac-vucd`, `nac-lvdsd`, `nac-gnssd` and `nac-diranad`) |
| device tree | the board's base tree (the root's cell sizes), completed by `device_tree::boot_tree` with the unit's root `model` and `compatible` properties and the bootloader's `/chosen` properties (`device-tree.dtb` in the run folder), passed via `-dtb` (`SETUP_DTB`; see [boot.md](boot.md#in-the-emulator)) |
| disk `nac-rootfs` (read-only) | the update's decrypted production root filesystem image `rootfs.fsn`, a raw UBIFS image |
| disk `nac-nand` | the emulated NAND, an image of the unit's chip (data, OOB and a descriptor of the format, [nand.md](nand.md#the-image)), created as erased flash if missing; the system's state lives here |
| eMMC | an MMC device on the second of two SD host controllers (`sdhci-pci`, QEMU's `emmc`), as on the unit `mmcblk1`; its image created blank (the unit's 16 GB, sparse) if missing; the datastores live here (see [eMMC](#emmc)) |
| disk `nac-maps` (read-only) | the map image, where the machine has maps: the navigation folder with a map update installed (see [Maps](#maps)) |
| disk `nac-tsw` (read-only) | the test software's root filesystem image `tsw.fsn`, from the firmware update |
| disk `nac-update` (read-only) | the update system seed: the update kernel's initramfs, which completes an update (see [The firmware update](#the-firmware-update)) |
| disk `nac-medium` (read-only) | the update medium: the update's steps for the update system, with the datastore and the packages they install |
| fw_cfg `opt/nactwin/caam-otpmk` | the SoC's master key, 32 random bytes made at the machine's first start (`device-key.bin` next to the NAND image) and read by the emulated CAAM at boot, never by the firmware ([caam.md](caam.md)) |
| kernel command line | `console=ttyS0 loglevel=6 printk.devkmsg=on net.ifnames=0 systemd.show_status=0 mtdoops.mtddev=1 scrID=screen1` (oops records on the NAND's `oops` partition and the monochrome Citroën boot logo), then the unit's bootloader's parameters for the start (`nac-boot --boot-mode`, `--run-reason`; see [boot.md](boot.md)), among them `ubi.fm_autoconvert` (UBI with a fastmap) |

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
3. lays out the volumes ([`nac-image::volumes`](../crates/nac-image/src/volumes.rs), under
   the unit's ids): removes those the layout doesn't define (left by an earlier one), creates
   those that are missing and installs the root filesystem images:

   | Volume | Name | Size | Contents |
   |---|---|---|---|
   | `ubi0_51` | `rootfs` | the image's | the production root filesystem, `rootfs.fsn`, copied in when missing, incomplete or changed (size and a hash of its first and last MiB, recorded after the copy), as the update writes it (image `0x633`), in an update start; a new copy starts with an empty writable layer (see [The firmware update](#the-firmware-update)) |
   | `ubi0_50` | `tsw` | the image's | the factory test software's root filesystem, `tsw.fsn` (image `0x632`), the same way, where the machine has it; the bootloader starts it only in the forced test software mode |
   | `ubi0_1` | `overlay` | 256 MiB | the emulator's: the overlayfs' writable layer (`upper/`, `work/`) and the images' stamps |
   | `ubi0_17` | `persist` | 64 MiB | persistence, mounted by the firmware at `/Data/mnt-wt` |
   | `ubi0_60` | `rwdata` | 128 MiB | system state, mounted by the firmware at `/mnt/oip_rw_data` (`/var`, `/opt`) |

   Empty volumes get a fresh UBIFS on their first mount; the firmware's partitions get the
   entries of their initial layout ([`nac-image::partitions`](../crates/nac-image/src/partitions.rs))
   that are missing, at every boot, so an interrupted first fill is completed while what the
   firmware has made of them stays. That layout is what the factory gives a unit and the
   firmware expects to find, among it the firewall's static rules (see
   [Factory content of `/var`](#factory-content-of-var));
4. checks and names the map image, where the machine has maps (see [Maps](#maps));
5. in an update start (the host plays the bootloader and starts the update system where the
   unit would, see [The firmware update](#the-firmware-update)), installs the root filesystem
   images, registers `/qemu-arm` in `binfmt_misc` (`FPC`), and boots the update system;
6. in a normal start, takes back from the writable layer what an earlier boot's emulation
   overlay and payload installed and this boot's no longer declare (see
   [Overlay manifest](#overlay-manifest)), mounts the production root filesystem read-only under
   an overlayfs (`xino=off`, so 64-bit inode numbers do not overflow EGLIBC 2.11), applies the
   emulation overlay and the payload (both idempotent: unchanged files aren't rewritten), shortens
   the kernel's writeback delay so file changes reach the NAND within seconds, remounts the
   overlay read-only before handover (so `/` is read-only when the firmware starts, matching the
   unit's read-only UBIFS root, while `mount -o remount,rw /` and `remount,ro /` work afterwards),
   registers `/qemu-arm` in `binfmt_misc` (`FPC`, keeping the interpreter open across the root
   switch with preserved `argv[0]` and set-user-ID credentials; see
   [usermode.md](usermode.md#boot)), and switches into the new root as the unit's kernel initramfs
   does: its tmpfs on `/tmp`, `/run` and `/dev/shm` move along (the firmware's `early-init` starts
   D-Bus in them before systemd), the emulated hardware powers on, the DSP's boot `avDiranaBoot`
   starts, and `init=` (`/sbin/init`, the firmware's `early-init`) replaces `nac-init` as PID 1
   (see [boot.md](boot.md#in-the-emulator)).

It announces the system it starts on the console (`nac-init: booting the production system`,
`… the update system`), where the `nactwin` app reads it.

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
is ended, never one that has since been given its number: on Linux its command line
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
nac-init: rootfs: copying 356 MiB into ubi0_51
…
nac-init: prepared in 2.5s                                   (a later boot)
nac-init: early audio: /usr/bin/avDiranaBoot.exe started (pid 97)
nac-init: starting /sbin/init
```

A fatal problem stops the boot with its cause on the console instead of a kernel panic.

### eMMC

The unit keeps bulky data on an eMMC beside the NAND, `/dev/mmcblk1`
([`nac-image::emmc`](../crates/nac-image/src/emmc.rs)). A new one is blank: the update system
partitions it. Its `oip-ssw-pers-mmc-part.sh` (with `sgdisk`) lays out a GPT by the eMMC's
size, for an 8, 16 or 32 GB part, and `oip-ssw-pers-mmc-part-fs.sh` formats it:

| Partition | Name | Holds | 16 GB layout (sectors) |
|---|---|---|---|
| 1 | `ImageIO` | raw storage that only the image I/O service reads | 2048–264191 |
| 2 | `ReadOnly` | ext4, the read-only datastore | 264192–28817407 (13.6 GiB) |
| 3 | `ReadWrite` | ext4, the read-write datastore | 28817408–30539741 (0.8 GiB) |

The update then installs the datastore onto it (see [The firmware update](#the-firmware-update)).
The production system's `early-init-emmc.sh`, started by `early-init` before systemd and udev,
mounts p2 read-only at `/mnt/mmc_ovip`, checks p3 with `fsck.ext4 -y` and mounts it at
`/mnt/mmc_ovip_rw`, then touches `/run/emmc_mounted_ro` and `/run/emmc_mounted_rw`, which the
units `emmc-mount` and `emmc-mount-rw` wait for; `media-datastore` and `media-datastore-rw` link
`/media/datastore` and `/media/datastore_rw` into them. The HMI loads every screen from
`/media/datastore/ui` (applications, translations with `default.qm` linking to the English one,
the display universe's images and layouts).

The emulated eMMC is an MMC device, as the unit's: QEMU's eMMC model on the second of two SD
host controllers (the unit's first serves its SD card slot; here it is empty), so the kernel
names it `mmcblk1` and its partitions `mmcblk1p<n>` itself, and the firmware's own udev rule
(`30-imageio-emmc.rules`, which takes an MMC device for the eMMC) gives it `/dev/emmc` and
`/dev/emmcp<n>` and has systemd track it. It is the 16 GB part: the unit's
read-only datastore holds a map update's 10.5 GB of maps (on the unit, a map update installs
them into its navigation folder) next to the datastore's 1.6 GB, which the 8 GB layout's
4.4 GiB can't. The image is a sparse file, created blank next to the NAND image and kept (the
read-write datastore is the unit's state); it takes host disk space only for what the unit
wrote. An eMMC image of the emulator's earlier layout (3 GiB, partitioned by the emulator
itself), which the update system would partition anew over its contents, is found on the host
before QEMU starts: `nac-boot` stops with an error naming the image, and the `nactwin` app makes
it afresh and says so in its sidebar (the next update installs the datastore again; what the unit
stored on its eMMC is lost).

A blank eMMC (no GPT) makes the host start the update, as only the update sets it up. The guest kernel needs the MMC host driver for it
(`CONFIG_MMC_SDHCI_PCI`, in [`emu/kernel/nac-common.config`](../emu/kernel/nac-common.config)).
The kernel [probes the two controllers synchronously](../emu/kernel/nac-emmc-order.patch)
because it assigns host numbers at probe time. With concurrent probes the second controller
can get number zero, leaving early init waiting for a missing `/dev/mmcblk1p2`.

Stopping the machine without a sync can leave the read-write datastore unclean, which the
firmware's `fsck.ext4 -y` repairs at the next boot, as on the unit.

### Maps

Maps come in an update of their own (`map-eur`, about 10.5 GB; see
[firmware-update.md](firmware-update.md#map-updates)). On the unit the navigation installs it:
GenKit unpacks the map packages into its map folder on the read-only datastore
(`/media/datastore/nav/map/<package id>/`), which it remounts writable for that, and links
`map/current` to the installed map; opkg adds the update's version markers to the navigation
folder (`/media/datastore/nav/eur-28.0.0`, `map_date_…`).

Copying 10 GB through the emulated machine would take a quarter of an hour (ext4 writes run at
about 12 MB/s in the guest) and grow the eMMC image tenfold. The emulator instead gives the unit
the navigation folder as a filesystem of its own, as it is after the update:

- **Host, once per map update.** `nac-firmware` builds the *map image* (`nac-unpack maps`): an
  ext2 filesystem ([`nac-image::ext2`](../crates/nac-image/src/ext2/mod.rs), written in one pass on
  any host, no `mke2fs`) holding the packages unpacked as GenKit unpacks them, `map/current`, and
  the `.ipk`'s markers ([`nac-image::maps`](../crates/nac-image/src/maps.rs) has the layout).
  Each package is verified against `HashList.ini` and each of its files against the packages'
  own list (`files.sha256sum`) while it streams into the image; nothing is unpacked anywhere
  first. For the European map that takes about 25 s and makes a 10.7 GB image. The `nactwin`
  app keeps it in its cache's `maps/` folder as `maps-<media id>-<hash>.img`, shared by every
  firmware and machine.
- **Host, per machine.** `nac-emu` attaches the image read-only, with the eMMC (`--maps`).
  Its stamp is part of the installed record. Adding, replacing or removing a map starts the
  update system once. When the firmware stamp still matches on a provisioned unit, the host
  includes `/etc/nac-firmware-installed` in the guest payload so that the update leaves the
  firmware's datastore and packages alone. Once QEMU starts, the host marks the map
  record pending. An interrupted map update retries even if the original disk is selected
  again. A full update forgets the old installation before partitioning the eMMC.
  Only a completed update records the new inventory.
- **Guest, on update.** The image also carries the verified marker package (`.map.ipk`) and
  its control file's name and version (`.map-version`). The update system binds only `map/`
  from the image, leaving its parent writable. It uses opkg to replace an older map package
  or remove it when the disk is gone. This registers the version with the software inventory,
  which reads the date from the package's marker in the navigation folder. At the end of
  the update the system clears the cached package list and system information in persistent
  `/var` so that the application installer rebuilds them on the next boot.
- **Guest, every boot.** `nac-init` checks that the image holds a filesystem and names its disk
  `/dev/nac-maps` (a udev rule keeps the name). A service of the emulation overlay mounts it
  over the datastore's own navigation folder (empty in the firmware's datastore) at
  `/mnt/mmc_ovip/media/datastore/nav`, once the firmware's `early-init-emmc.sh` has mounted the
  datastore and before `media-datastore.service`, which everything of the navigation starts
  after. The large map databases stay on the image and the eMMC keeps its size.
  Without a map disk the service is skipped by its condition: the navigation
  finds the datastore's own, empty folder, as on a unit without maps, and its services run as
  they do there.

The image is read-only, as the unit's datastore is outside of updates: map updates from within
the emulated unit, which GenKit writes into the map folder, are not supported. What GenKit does
beyond unpacking (checking the file list's signature, leasing the map from NavKit's content
provisioning, the map licence's check against the unit's identity in `libDRM`) is left to the
navigation.

### The factory's initial loading

A new unit doesn't start with an update: the factory loads it first. Its bootloader is left in
factory loading (the early persistence's operating mode `FACTORY`), which starts the update
system with `systemd.unit=oip-cpi-usbboot.target` (see [boot.md](boot.md)). That target runs
`ups-loader` (`ups-loader.service`): it brings up the factory link, `usb0` at `192.168.2.4`,
fetches the factory's script `install.txt` from the factory server `ftp://192.168.2.1` and runs
it line by line. Its commands install images through the image I/O service
(`WRITE_IIO_IMAGE`), the persistence's resource tables (`INSTALL_RCT_FILE`: a file fetched to
`/tmp/rct.tar.gz` and installed with `persadmin_tool -c install -p`), packages
(`INSTALL_PACKAGE` and the local repository commands), files (`GET_FILE_FTP`) and shell
commands, set the operating mode (`SET_APPMODE`, in the early persistence) and flush (`SYNC`);
at the end it reports `+++ SUCCESS +++` on its UART. Only after that does the unit see its first
update, which needs the persistence the factory provisioned: the update system's lifecycle
reads its application mode from it.

The emulated unit is loaded the same way, by the host's factory station
([`nac-factory`](../crates/nac-factory)):

- **The script.** The real factory's isn't part of the firmware. The emulated factory's
  installs what a unit needs before an update can run on it and the firmware update carries:
  the persistence's resource tables and default data, the update's own package of them
  (`<…>_ResourceInstallation.tar.gz`, from its registry package; `nac-firmware`'s
  `extract_resources`), then flushes. The images are the host's to install, as in an update.
- **The server.** The factory station is the other end of the factory link, an Ethernet link
  carried by a QEMU `stream` netdev to the host. It has a TCP/IP stack of its own (smoltcp)
  answering at `192.168.2.1` and nothing else, and on it an FTP server with what `ups-loader`'s
  libcurl uses: anonymous login, binary transfers, `SIZE`, and downloads over a passive data
  connection (`EPSV`, `PASV`).
- **No car.** The factory loads the unit on its own: a factory start has no telematics box on
  its USB port (whose network device would take the name `usb0`).
- **The sequence.** The host starts factory loading where the machine has no record of it,
  as on a new unit; when `ups-loader` reports its success, the host records it and switches the
  machine off and on again, as the factory does, into the update.

#### The factory link: the one deviation

The unit's factory link is its USB port in device mode with Linux's Ethernet gadget:
`ups-loader.service` loads `g_ether` and switches the i.MX6's OTG port to device mode
(`…/2184000.usb/ci_hdrc.*/inputs/usbmode`) before it brings `usb0` up. QEMU has no USB device
controller for the emulated board, so the emulated unit can't be a USB device. Its factory link
is a virtio network device instead, which udev names `usb0` by its address, and one drop-in for
`ups-loader.service` leaves out the two gadget steps; it brings `usb0` up and runs `ups-loader`
as the unit does. (The kernel's software device controller, `dummy_hcd`, would let the unit's own
`modprobe g_ether` run, but its host side is in the same guest kernel, so the link would still
need a bridge of the emulator's own to reach the host: no closer to the unit past the first
step.) The unit's `ExecStart` ends with unloading `g_ether`, which fails here after the script
has run; the host acts on the reported success.

### Factory content of `/var`

The root filesystem's `/var` and `/opt` are empty mount points: `early-init-sub1.sh` binds the
`rwdata` volume's over them, and a unit gets that volume's content from the factory; neither the
update nor the factory's initial loading writes it. Most of it the firmware makes itself, but not
the firewall's static rules: `iptables.service` (`iptables_load.sh`) loads every
`/var/oip/iptables/*.rules` with `iptables-restore` and every `/var/oip/ip6tables/*.rules` with
`ip6tables-restore`, and fails when a folder has none. Its `OnFailure=` recovery
(`recovery@iptables:1`) asks for a restart of the unit, at every start. Nothing in the root
filesystem, the test software, the update system or the update's packages writes these folders
(`DynamicFirewall` adds its rules from `/etc/oip/iptables/dynamic`), so they are factory content.

The emulated unit's factory writes one file to each folder, `nac-emu.rules`, generated by
[`nac_image::firewall`](../crates/nac-image/src/firewall.rs) to model the rooted unit's effective
firewall:

- **IPv4 `filter`:** `DROP` policies on `INPUT`, `FORWARD` and `OUTPUT`, with an empty
  `syn_flood` chain (matching the unit's live `iptables-save`: on the unit, repeated
  `:syn_flood - [0:0]` headers across its multi-file boot reload clear the chain body). It allows
  loopback, rooted SSH on TCP 22 (without any temporary exploit rules), DNS (53), HTTP/HTTPS
  (80/443, with the inbound port-80 rate limit `25/min` burst `100`), Webportal MQTTS (8883),
  inbound ATB MQTT (1883 on `usb+` for both `192.168.193.2` and `172.31.254.254`), MirrorLink /
  SSDP / DHCP on `usb+`, ICMP echo, and general DHCP; and explicitly rejects RPC (111), NFS
  (2049), DLT (3490), `eth0` audio-tuning ports (4000/4100), outbound `usb+` TCP SYN bursts above
  10 concurrent connections, and DNS queries for `ipv4.connman.net`, while dropping invalid/malformed
  TCP packets and port 7374.
- **IPv4 `nat` and `mangle`:** an empty `ACCEPT` `nat` table matches the unit; `mangle` is omitted
  from static rules so ConnMan creates and owns its `connman-INPUT` / `connman-POSTROUTING`
  `CONNMARK` chains at runtime.
- **IPv6 `filter`:** `DROP` on all chains with an empty `syn_flood` chain and no allow rules.

Because DLT (TCP 3490) is rejected *before* the loopback allowance on the unit, `dlt-receive -a
localhost` is rejected by default. Developers who need live DLT logs can open loopback 3490 for
the current boot via `nacsh`:

```sh
iptables -I INPUT -i lo -p tcp --dport 3490 -j ACCEPT && \
iptables -I OUTPUT -o lo -p tcp --sport 3490 -j ACCEPT
```

The temporary rules vanish on the next boot. `nac-init` enforces `var/oip/{iptables,ip6tables}/nac-emu.rules`
on every boot, so existing `nand.img` units upgrade automatically while leaving any user-added
rule files beside it untouched.

The rest of `/var` follows `usr/lib/tmpfiles.d/volatile.conf`: `var/{cache,lock,log,run,tmp}`
are relative symlinks into `volatile/*` (which `early-init-sub1.sh` links to `/tmp/volatile`),
and `var/lib/systemd` exists so lifecycle scripts can write `/var/lib/systemd/system_status.txt`.
NAND images created before this layout change must be recreated (by resetting or deleting
`nand.img`) so `rwdata` is formatted with the `volatile/*` symlinks and `var/lib/systemd`.

### The firmware update

On the unit, an update runs in a system of its own. The production system's `swl-manager` finds
the update medium, sets the boot mode to software loading and restarts; the bootloader then
boots the update kernel, `swl-kernel.nbx` (image `0x60B`), whose initramfs (`core-image-swl`)
is a complete system: systemd, the persistence, opkg, `swl-manager`. It partitions and formats
a blank eMMC (see [eMMC](#emmc)) and runs the update's install script, `FirmwareList.ini`: each
fragment has an update script, chosen by the unit's hardware and project codes. Some install
images (the kernels, the bootloader, the root filesystems into `ubi0_51` and `ubi0_50`); the
others work with files:

- the datastore: tarballs unpacked onto the eMMC or the persistence (`INSTALL_TAR_FROM_FILE
  /mnt/mmc_ovip …`) after deleting what they replace (`DELETE_FOLDER`, `DELETE_FILE`): the HMI's
  applications, languages and sounds, the display universe the unit's coding selects, radio
  station logos, the navigation's folders, the speech data (five tarballs, 1.2 GB unpacked:
  Nuance's voices and recogniser models in `media/datastore/speech`, the engines' data in
  `opt/oip/speech`, which the firmware binds over the root filesystem's `/opt/oip/speech`), the
  read-write datastore's folders and the EFS's certificates;
- the package stage: a folder of the update made a local opkg repository
  (`CREATE_LOCAL_REPO …/Firmware/AUTO/packages`), packages installed from it by name, the
  repository dropped, the helper packages removed again. Each package's `postinst` runs in the
  update system:

| Package | What its `postinst` does |
|---|---|
| `ovip-int-create-bt-backup` (`backup`) | saves the Bluetooth stack's system file |
| `oip-ssw-security-usergroup-helper-swl` | takes the `persistency` group's id from the new production root filesystem (`/dev/ubi0_51`, read-only, with `systemd-nspawn`) into the update system's accounts, and migrates the EFS |
| `ovip-int-core-emb-registry-ids-swl` | installs the persistence's resources: `persadmin_tool -c install` of `PSA_NAC_WAVE2_ALL_ResourceInstallation.tar.gz`, every application's resource configuration table (RCT) and its factory and configurable default data for `pers_admin_svc`; deletes pre-production values; creates the contact book's folders |
| `ovip-install-universe-after-swl` | mounts the new production root filesystem writable and runs its `UIFwkLinker` there (chrooted) to link the display universe of the brand coding |
| `ovip-patch-nac-maplink` | links the map folder's `current` where it is missing |
| `ovip-int-firmware-version` | registers the firmware's version |

Then it sets the boot mode back and restarts into the production system. Without the package
stage the persistence stores stay empty: every client of the persistence fails its reads with
"no RCT available for application" (`EPERS_NOPRCTABLE`, -6) and the applications that don't
handle it crash, NavKitApp on the brand coding and the settings application on its profile
pictures' file path among them.

The emulated unit goes through the same update ([`nac-image::update`](../crates/nac-image/src/update.rs)):

- **Host, once per firmware version.** `nac-firmware` extracts the update system's initramfs
  from the fragment carrying its kernel image (`nac-unpack update-system`; the image's format is
  in [firmware-update.md](firmware-update.md)) into the *update system seed*, a tar archive of
  its root, and makes the *update medium* (`nac-unpack medium`; the update script read by
  [`nac-firmware::script`](../crates/nac-firmware/src/script.rs), the medium's format in
  [`nac-image::medium`](../crates/nac-image/src/medium.rs)), an ext2 image of the update scripts'
  file steps for the emulated unit's codes (project `01`, the display universe Essentiel, the
  HMI's default: the brand coding isn't readable in the emulator), each package resolved to its
  file and the version its own control file states, with the tarballs and the repositories'
  indexes and packages they install, all decrypted and verified (1.3 GB, about 15 s). The
  `nactwin` app keeps both in the firmware's cache folder.
- **Host, per machine.** `nac-emu` attaches both read-only with the test software's image
  (`--tsw`, `--update-system`, `--medium`), and plays the bootloader
  ([`nac-emu::bootloader`](../crates/nac-emu/src/bootloader.rs)): it chooses the system of
  every start and passes the bootloader's kernel parameters for it (see [boot.md](boot.md)). It
  starts the update system where the unit needs an update: its eMMC blank, as on a new unit, or
  the production image it gives the machine not the one the last completed update installed (a
  new firmware, or an update that didn't complete); the production system otherwise.
  (`nac-boot --boot-mode` forces one.) QEMU runs without rebooting (`-no-reboot`): a restart of
  the guest ends it, and the host starts it again, on the same ports, with the next start's
  choice, as the unit restarts through its bootloader. The record of the installed firmware
  (`installed-firmware.stamp` next to the NAND image) identifies everything the update
  consumes, a stamp of each of the production and test software images, the update system seed
  and the update medium, as of the start that ran the update; it is written when that start's
  update system announces on the console that the update's steps completed, and goes with the
  NAND. It is the authoritative record of what the unit runs: the app's record of installed
  media follows from it, as the production system starts only once it matches. When the
  update's steps fail (`nac-emu: the update failed: <step>` on the console) or the factory's
  script fails (`--- FAILED ---`), or the factory station fails, the host ends the machine with
  that reason, as it does after three update or factory starts in a row that didn't complete,
  rather than restarting the unit into them forever. Next:
  the early persistence's operating mode (key `0x1200`, which `swl-manager` sets for an update
  and the unit's bootloader reads), read from the NAND image once the emulator reads NBA's raw
  partition, so an update the firmware asks for is honoured as on the unit.
- **Guest, update start.** `nac-init` installs the images, as the update's image steps do: it
  copies a root filesystem image into its volume where the volume doesn't hold it (a new
  production image starts with an empty writable layer). It unpacks the update system into a
  tmpfs, applies its emulation overlay
  ([`emulation::update_system`](../crates/nac-image/src/emulation/update_system.rs): the debug
  console's name, the vehicle controller, the map image, the tool channel's shell and the
  update's steps) and the payload, and starts the update system's own init, the production root
  filesystem unmounted. Its own services partition and format the eMMC (and
  restart the unit once they have) and mount it and the persistence. A service then runs the
  medium's steps once the persistence's administration service runs, the eMMC's datastores and
  the map folder are mounted and the lifecycle has reached where `swl-manager` starts (the
  focussed start through, the security framework's installer run): folders deleted as
  `swl-manager` deletes them (one that is there completely, or the step fails; a path that
  isn't a folder or can't be looked at, such as the encrypted file store when it doesn't
  mount, left with a note; a file's deletion never fails), tarballs unpacked with the update
  system's `tar`, packages with its `opkg-cl` set
  up as `swl-manager` sets it up (opkg's configuration folder, with `swl-manager`'s part of it
  naming the repository as `src/gz local`, the package database in `/Data/mnt-wt/opkg` by
  `--opkglibdir`). A package
  already installed completely in its version is left alone, and opkg first finishes what an
  interrupted run left unpacked or half-configured. When every step has succeeded, the service
  says so on the console (`nac-emu: the update is complete`) and restarts the unit, which the
  host then starts into the production system. An update cut short leaves no record: the next
  start is an update start again.
- **Guest, normal start.** The production root filesystem must be installed; `nac-init` boots
  it.

`swl-manager` itself doesn't run the steps: it drives a whole update from a medium it has
validated as a whole, installing the images through the image I/O service and NBA, which the
host does for the emulated unit. The steps it would run are the update's own, from the update's
script, with the same tools. But `swl-manager` still calls
`opkg status` at startup. That query takes the same lock as a package install or removal.
In the update system, systemd orders `nac-emu-update.service` before `swl-manager.service`
so the steps can finish and request a reboot without racing that query.

The first boot of a new unit or after a new production image takes longer by the update boot:
formatting the eMMC, unpacking 1.6 GB of datastore and installing the persistence's several
thousand keys (minutes in the emulator).

## External files

The sources and tools the build takes from other projects are fetched into `vendor/`
(git-ignored; `VENDOR_DIR` moves it, to a path without spaces). A plain `make` takes the results
[prebuilt](#prebuilt-parts) instead, and needs the sources only of what it builds itself: parts that
aren't published for the sources at hand, or with `PREBUILT=no` all of them. `make download` fetches
what `make` would, parts and sources, and builds none of them. A target that needs a file fetches it
by itself if it is missing; `make code`, `make test` and `make check` need none. What is there is
left alone, and with nothing missing no network is used.

[`crates/nac-fetch/manifest.json`](../crates/nac-fetch/manifest.json) pins each file: version,
licence, URL, SHA-256, the make target that needs it (`group`) and, if not every build host needs
it, the hosts. `mirrors` lists other servers' addresses of the same file, tried in turn when the
URL doesn't deliver. [`nac-fetch`](../crates/nac-fetch) reads it, downloads over HTTPS and puts a
file in place only once its checksum is right; a wrong one stops the build. To change a version,
edit its entry, mirrors included: the next build fetches the new file.

| In `vendor/` | For | Prebuilt in |
|---|---|---|
| `linux.tar.xz`, `cryptodev-linux.tar.gz` | `make kernel` | `guest-linux` |
| `qemu.tar.xz` | `make qemu-arm`, `make qemu` | `guest-linux`, `qemu` |
| `openssh.tar.gz` | `make openssh` | `guest-linux` |
| QEMU's libraries and build tools: `glib.tar.xz`, `python-linux.tar.gz`, … | `make qemu` | `qemu` |
| `mesa.tar.xz`, `libdrm.tar.xz`, `zig.tar.xz` | `make mesa`, `make qemu` | `guest-code`, `qemu` |
| `coremark.tar.gz` | `make bench` | |

Zig is pinned for x86-64 Linux, so `make mesa` runs on x86-64 Linux and on x86-64 Windows (in WSL).
On another host Mesa comes prebuilt; with `PREBUILT=no`, set `SOFT_GPU_PAYLOAD` to one built
elsewhere.

Setting `NAC_QEMU_DIR` ([QEMU](#qemu)), `NAC_KERNEL`, `NAC_QEMU_ARM`, `NAC_OPENSSH_DIR` or
`SOFT_GPU_PAYLOAD` (Mesa) in `local.mk` to files of your own skips the build and download they
replace (`NAC_KERNEL` only together with `NAC_QEMU_ARM`, as `qemu-arm` is built with the kernel's
headers).

Unlike cargo's own `vendor` folders, this one holds no crates and no cargo configuration refers
to it.

### QEMU

The QEMU that runs the machine is our own build, for Windows and Linux usually fetched as a
[prebuilt part](#prebuilt-parts). [`make qemu`](../emu/qemu/build.sh) builds it from the pinned
sources with the parts the machine uses and nothing else, into `data/qemu/<system>`. `make run` and
`make runtime` do that by themselves if they need to, and it builds again only when a source, a
script or the compiler changes. The result is a folder that works in any place; the build checks
that it needs no other libraries than those below and has the devices and backends the machine uses.

| | Windows | Linux | macOS |
|---|---|---|---|
| Runs on | x86-64, Windows 10 or later | x86-64, glibc 2.28 (2018) or later | Apple silicon, macOS 15 or later |
| Built on | x86-64 Linux, or Windows in WSL, with Zig | x86-64 Linux with Zig | Apple silicon with Apple's command line tools |
| Accelerator | WHPX | KVM | HVF |
| Client graphics (virgl) | ANGLE on Direct3D 11 | the system's EGL and GBM | none |
| Sound | DirectSound | PulseAudio | Core Audio |
| Libraries beside the program | libepoxy, ANGLE's `libEGL` and `libGLESv2` with `libc++` and `zlib1` | glib, gmodule and libepoxy in `lib/` | none |
| Libraries of the system | Windows' own | glibc; loaded when used: `libgbm`, `libEGL`, `libpulse` | macOS' own |

The compiler, Python, meson, ninja and pkgconf are among the pinned files; the few other tools it
needs are checked first. `QEMU_SYSTEM=windows` builds the one for Windows on Linux too. ANGLE and its
two libraries aren't built from source: they are MSYS2's packages. On other hosts, install
`qemu-system-<arch>` from the distribution.

A device or backend the machine starts using has to be switched on: devices in
[`devices-x86_64.mak`](../emu/qemu/devices-x86_64.mak), everything else in the options of
`build.sh` and the system's file, along with the check there. For a QEMU of your own, point
`NAC_QEMU_DIR` at a folder with the program and what it needs: `make runtime` copies it whole.

### Prebuilt parts

What runs in the machine, and the QEMU that runs it, take long to build and on Windows need WSL.
What runs in the machine can't be built on macOS at all. GitHub builds both
([`parts.yml`](../.github/workflows/parts.yml)) and publishes them in the release
[`parts`](https://github.com/lloesche/nactwin/releases/tag/parts):

| Part | Contents |
|---|---|
| `guest-linux-x86_64`, `guest-linux-aarch64` | the kernel with its modules, `qemu-arm` and OpenSSH |
| `guest-code` | `nac-init` and the daemons for both architectures, the libraries for the firmware's processes, Mesa |
| `qemu-windows-x86_64`, `qemu-linux-x86_64` | [QEMU](#qemu) |

`make`, `make runtime` and `make run` fetch them into `vendor/`. An archive's name ends in a hash of
everything the part is built from ([`release/parts.sh`](../release/parts.sh)): files in the working
tree, committed or not, and pinned sources. So only the parts that belong to the sources at hand are
ever taken. If a part isn't published for them, because of local changes or because a push to `main`
is only minutes old, `make` names the files that differ from the part it has and builds that part
here. **On Windows that needs WSL.** Git finds the files, so this takes a clone of the repository.

The hash doesn't cover what is around these files: the Makefile, `emu/check-tools.sh`, the workflow
and the tools it installs. After a change there that has to reach the parts, raise `RECIPE` in
`parts.sh`: every part is then built again.

**`make prebuilt` builds all parts for this system here**, and `make PREBUILT=no` makes the app with
them, building what is missing; put `PREBUILT := no` in `local.mk` to keep it that way. The targets
for a single part, such as `make kernel`, always build it.

A Mac builds its QEMU itself, but can't build the guest parts, so there `make` stops instead;
`make GUEST_OUTDATED=yes` uses the part it has all the same. To try changes to those files on a Mac,
push them to a branch (in a fork, Actions have to be enabled). The workflow offers what it builds as
artifacts. Unpack the archives in a folder and name it in `GUEST_PREBUILT`: the parts there are used
unchecked, and nothing is fetched. It must have all the parts the host uses, or `make` stops.

Each archive has its licence texts in `LICENSES.txt`, QEMU's also in `licenses/`, and beside the
`guest-linux` and `qemu` parts are their complete sources.
[`release/contents/`](../release/contents) lists the files a part has, and packing fails if there is
one more or less.

### No firmware

Vehicle firmware, map packages, keys and licences are never downloaded by the build, and it needs
none. The libraries that run in the firmware's processes link against stand-ins made from lists of
the symbols they use ([`firmware-stubs`](../guest/crates/firmware-stubs)); the head unit's loader
then finds the firmware's own. [What is in the executable](distribution.md) lists what `make`
embeds. To run the machine you need your own update package.

## Running it

`nac-unpack rootfs` (see [firmware-update.md](firmware-update.md)) extracts `rootfs.fsn` from an
update package, `nac-unpack tsw`, `update-system` and `medium` the rest of what the machine boots
from it, and `nac-unpack maps` builds the map image of a map update.

1. **Kernel.** `make kernel` builds `data/guest/<arch>/kernel` (`KERNEL`, the default of
   `NAC_KERNEL`), `modules` beside it (`KERNEL_MODULES`), and the kernel's UAPI headers
   (`KERNEL_HEADERS`). It runs [`emu/kernel/build.sh`](../emu/kernel/build.sh) with the native GCC (on Linux directly,
   on Windows in WSL: `KERNEL_WSL` names the distribution), which unpacks the pinned Linux 6.6
   release ([External files](#external-files)), applies the patches
   [`emu/kernel/series`](../emu/kernel/series) lists, in that order, configures exactly what
   [`emu/kernel/nac-common.config`](../emu/kernel/nac-common.config) and the architecture's
   options ([`nac-x86_64.config`](../emu/kernel/nac-x86_64.config)) list, on top of `allnoconfig`
   (failing if Kconfig drops one of its lines), and builds the image. Its tree lives in
   `KERNEL_WORK` (default `data/guest-build/<arch>/kernel`; on Windows
   `nactwin/guest-build/<arch>/kernel` in the WSL home, as the kernel's sources need a case-sensitive filesystem). Builds are incremental; a change to
   the series, a patch, the configuration, the script or the compiler makes the tree anew from the
   release.

   As on the unit, the kernel allows preemption even in RCU read-side critical sections
   (`CONFIG_PREEMPT`). When systemd moves a task into a cgroup, the unit's Linux 3.10
   takes that process's thread group lock. Linux 4.2 introduced a global lock for this
   operation. In our 6.6 kernel, taking it for writing can mean waiting for an RCU grace
   period. Under QEMU a single write to the cgroup's `tasks` file blocked PID 1 for
   11.9 s, longer than the 10 s systemd has to ping the watchdog.

   `CONFIG_CGROUP_FAVOR_DYNMODS` makes `favordynmods` the mount default. The kernel
   then does more work on fork and exit so that moving tasks no longer needs to wait
   for that grace period. The watchdog settings are unchanged.

   For legacy v1 joint hierarchies, [`nac-cgroup-proc-order.patch`](../emu/kernel/nac-cgroup-proc-order.patch)
   prints `/proc/<pid>/cgroup` controllers in Linux 3.10's reverse `subsys_id` order
   (`cpuacct,cpu`, `net_prio,net_cls`, etc.) so the firmware's boot cgroup scripts
   recognize boosted services on the first check instead of retrying continuously.

   A component that needs the kernel changed appends its patch (`-p1`, applying cleanly with
   `git apply` after the ones before it) to `series` and puts the options it needs in
   `nac-common.config`, with what it needs from the kernel besides (`allnoconfig` leaves out
   everything not listed), so every component's change goes into the one kernel.

   With the kernel, `make kernel` writes the guest's module files as a tree of guest files to
   `data/guest/<arch>/modules` (`KERNEL_MODULES`), which `make run` and `make runtime` install: the
   kernel's own modules (the options `nac-common.config` sets to `m`, as the unit's kernel has
   them, such as the loopback sound card the firmware loads by name) and its module index
   (depmod's files for its release, so the firmware's `modprobe` finds those and the modules
   built into it) and the module sets of
   [`emu/kernel/modules`](../emu/kernel/modules). A component whose firmware loads drivers of
   its own by path, built for the firmware's kernel, puts ours under their names there: a
   `Kbuild` built against the kernel as external modules, and an `install` file naming each
   module's path in the guest (the Bluetooth and Wi-Fi chip's, see
   [bluetooth-wifi-chip.md](bluetooth-wifi-chip.md)). For an upstream module set, `source`
   names the release archive in `vendor/`. The build unpacks its top directory and runs its
   Makefile with `KERNEL_DIR` pointing at the built kernel.
   [cryptodev-linux](https://github.com/cryptodev-linux/cryptodev-linux) 1.14 supplies
   the persistence client's `/dev/crypto` that way. Its install path uses `$release`, the guest
   kernel version. The final depmod pass indexes it for the firmware's `modprobe`.
2. **`qemu-arm`.** `make qemu-arm` builds the static-pie interpreter into
   `data/guest/<arch>/qemu-arm` (`QEMU_ARM`, the default of `NAC_QEMU_ARM`). It runs
   [`emu/qemu-arm/build.sh`](../emu/qemu-arm/build.sh) (on Linux directly, on Windows in WSL) with
   the patches in [`emu/qemu-arm/series`](../emu/qemu-arm/series) and the UAPI headers from
   `KERNEL_HEADERS` (running `make kernel` first when needed).
3. **Guest code.** `make guest` builds the ARMv7 display output plugin, EGL library and video
   shim (`armv7-unknown-linux-gnueabi`, linked against stand-ins for the firmware's libraries, see
   [`firmware-stubs`](../guest/crates/firmware-stubs))
   and the static ARMv7 benchmark `nac-bench` (`rustup target add armv7-unknown-linux-musleabi`).
   `make guest-native` builds `nac-init`, the guest daemons and GPIO and low-voltage tests
   (`rustup target add x86_64-unknown-linux-musl`). They run natively on the guest kernel.
   `make mesa` builds Mesa for client graphics into `data/soft-gpu/payload` (on Linux directly, on
   Windows in WSL, in `MESA_WORK`). It names the packages it needs that are missing. `make runtime`
   runs it, unless `SOFT_GPU_PAYLOAD` names another payload, and then links the EGL library against
   it.

   **Architecture.** `GUEST_ARCH` (`x86_64` or `aarch64`, by default the host's) says what the
   kernel, `qemu-arm`, `nac-init`, the daemons and OpenSSH are built for. Each architecture has
   its own output folder, `data/guest/<arch>`, and its own work folders. The arm64 kernel is for
   QEMU's `virt` machine, with [`nac-aarch64.config`](../emu/kernel/nac-aarch64.config) in place of
   the x86-64 options. The build scripts compile natively, so each architecture is built on a
   host of its own. What a host can't build comes as [prebuilt parts](#prebuilt-parts). The emulator
   (`nac-emu`) starts a machine of the host's architecture, so it needs the guest parts and the QEMU
   for that one (see [usermode.md](usermode.md)). An arm64 machine has booted our kernel as far as
   `nac-init`, not the unit yet.

   `make kernel-test` boots the built kernel with `nac-init` on an emulated CPU
   ([`boot.py`](../emu/kernel/tests/boot.py)), without firmware or hardware virtualization.
   `KERNEL_TEST_QEMU` names the QEMU: by default the one in `NAC_QEMU_DIR` for the host's
   architecture, and otherwise the system's.
4. **Boot.** Starting the VM requires host hardware virtualization (WHPX on Windows, KVM on Linux);
   if no usable hypervisor is available, startup fails with a platform setup hint. Set `NAC_ROOTFS`,
   `NAC_NAND`, `NAC_QEMU` (`--qemu <exe>`, by default the one [`make qemu`](#qemu) builds), for maps
   `NAC_MAPS` (the map image), for the rest of the firmware update `NAC_TSW`, `NAC_UPDATE_SYSTEM`
   and `NAC_MEDIUM` (the test software's image, the update system seed and the update medium) and,
   to override the defaults from `make kernel` / `make qemu-arm`, `NAC_KERNEL` and `NAC_QEMU_ARM` in
   `local.mk`, then `make run`, which runs
   ```sh
   nac-boot --kernel <kernel> --init <nac-init> --qemu-arm <qemu-arm> \
     --rootfs <rootfs.fsn> --nand <nand.img> \
     [--maps <maps.img>] \
     [--tsw <tsw.fsn> --update-system <update-system.tar> --medium <medium.img> --resources <rct.tar.gz>] \
     --payload /usr/lib/libwlxs-sw-output.so=<plugin> --vucd <nac-vucd> --lvdsd <nac-lvdsd> \
     --gnssd <nac-gnssd> --diranad <nac-diranad> --share . [--qemu <exe>]
   ```
   (`nac-boot --help` for ports, sizes, the eMMC image and the run folder). Delete the NAND and
   eMMC images (`emmc.img` next to the NAND's) to start from a factory-fresh unit. Interrupting
   `nac-boot` (Ctrl+C) is a power cut.
5. **Virtual dashboard.** `make runtime` assembles the folder the `nactwin` app starts machines from
   (`target/release/runtime`: `kernel`, `nac-init`, `qemu-arm`, `nac-vucd`, `nac-lvdsd`,
   `nac-gnssd`, `nac-diranad`, `payload/`, and QEMU in `qemu/`). It builds `guest` and
   `guest-native`, and builds `kernel` unless `NAC_KERNEL` is overridden and `qemu-arm` unless
   `NAC_QEMU_ARM` is overridden (note that `qemu-arm` itself depends on `kernel` for
   `KERNEL_HEADERS`, so `kernel` still runs when `NAC_QEMU_ARM` is not overridden), and likewise
   `openssh` (`NAC_OPENSSH_DIR`), `mesa` (`SOFT_GPU_PAYLOAD`) and `qemu` (`NAC_QEMU_DIR`). It sits
   next to the release build's executable, where the app looks first, so `target/release/nactwin`
   boots machines with it; elsewhere, point the app at it with `--runtime` or `NACTWIN_RUNTIME`, or
   put it next to the executable as `runtime/`. `make` (or `make dist`) embeds that folder into the
   executable (`target/dist/nactwin`): a single portable file that unpacks its runtime into its data
   folder (`nactwin-data/runtime/<id>`) on first start.

6. **Automated lifecycle check.** `make check-lifecycle` runs [`nac-check`](../crates/nac-check)
   with the same inputs as `make run` (`NAC_KERNEL`, `NAC_KERNEL_MODULES`, `NAC_QEMU_ARM`,
   `NAC_ROOTFS`, `NAC_TSW`, `NAC_UPDATE_SYSTEM`, `NAC_MEDIUM`, `NAC_RESOURCES`, optional
   `NAC_MAPS`, `NAC_QEMU`). It creates a fresh temporary machine folder (deleted on exit and Ctrl-C), starts
   QEMU headless on free ports with the faithful default `--watchdog reset` (override with
   `NAC_CHECK_ARGS='--watchdog log'` on a heavily loaded host), and verifies the exact fresh-unit
   sequence: factory loading (`FactoryComplete`), firmware update (`UpdateComplete`), and
   production start until the HMI stays up continuously for `NAC_CHECK_HOLD` (default `15m`) or
   `NAC_CHECK_BUDGET` (default `45m`) is spent. Any missing stage, extra start, or watchdog reset
   under `--watchdog reset` fails the check, except a single watchdog reset of the first
   production start triggered by `ssw_efsck.service` (`recovery@ssw_efsck:1.service`, when no
   other immediate node-restarting recovery ran) followed by a clean production hold, which passes
   with the warning `firmware repaired EFS key ids and restarted once` (see [caam.md](caam.md));
   logged lifesign stops under `--watchdog log` are also recorded as a warning.

   The HMI counts as **up** only while all of the following hold on fresh guest probes (every
   30 s): the VUC link has reported `reached user-on` in this start; the four core HMI/compositor
   units (`wayland.service`, `ovip-sys-hmi-uifwkmasterprocess.service`,
   `ovip-sys-hmi-uifwksurfacemanager.service`, `ovip-core-ssw-application-framework.service`) are
   `active` with unchanged `MainPID`, no new active recovery handlers (`recovery@` instances)
   appeared since the previous probe, and `/proc/uptime` did not drop; and the
   touchscreen output (left 800×480) has at least 25% non-black pixels (rejecting both dark
   screens and sparse boot splashes, rechecked every 60 s and on the final screenshot). It writes
   a report folder at `NAC_CHECK_OUT` (default `tmp/lifecycle-check`) containing `report.md`
   (timeline table per start, verdict, VUC events, failed units, active recovery handlers, guest
   and host load, linked screenshots), per-start raw logs under `logs/`, and split
   touchscreen/cluster PNGs at fixed production checkpoints (`1m,3m,10m` by default) under
   `screenshots/`. Because `nac-check` always boots a fresh unit through its first production start
   (which exercises the firmware-native first-boot startup path described in
   [Performance](#performance)), its production duration verifies fresh-unit lifecycle stability
   rather than warm-boot startup speed.

7. **Automated fault and power-loss tests.** [`nac-testbed`](../crates/nac-testbed) is a headless
   Rust library crate that boots throwaway QCOW2 overlays of a dedicated read-only base machine
   (prepared once via `make test-machine` and selected via `NACTWIN_TEST_MACHINE`) so tests in
   other repositories can run guest commands, inject car states and driving-aid faults, tap the
   screen, capture screenshots, and cut power cleanly without modifying the base images.

Each start needs only QEMU and host hardware virtualization (WHPX on Windows, KVM on Linux); no
root rights, image tools or Linux host. The shared folder
(`--share`, at `/mnt/host` in the guest) needs a QEMU with 9p support, which QEMU doesn't have on
Windows; nothing depends on it.

While it runs, the machine serves its loopback ports, free ones picked on `127.0.0.1` at every
start (or fixed with `nac-boot`'s port options); `nac-boot` prints them, and the `nactwin` app
shows them in its details panel. Nothing is forwarded to SSH automatically at start:

| Channel | Use |
|---|---|
| SSH / SFTP | OpenSSH (`sshd` and `sftp-server`, built statically for x86-64 musl by `make openssh` from [`emu/openssh/build.sh`](../emu/openssh/build.sh)), listening on port 22 inside the guest with root login and empty password enabled, a persistent Ed25519 host key on `RW_DATA` (`/var/lib/ssh/ssh_host_ed25519_key`), `/var/empty` for privilege separation, `/etc/profile` terminfo setup, and `eth0`/`usb_eth0` removed from ConnMan's `--nodevice=` list. Off at start; in `nactwin`, use **Start SSH forwarding** / **Stop SSH forwarding** in the sidebar to add or remove a runtime forward over QMP (`hostfwd_add`/`hostfwd_remove` on `atb-net`) without restarting, binding `127.0.0.1` unless **Expose SSH on LAN** is checked (`0.0.0.0`). For headless runs, `nac-boot --ssh-port <port>` (and `--ssh-lan`) adds the forward at startup. Port probes bind `127.0.0.1` only so they never trigger host firewall prompts. Unavailable without a telematics box (`--atb absent` / `--no-atb`) |
| serial console | the unit's debug console, as a serial cable to it would carry it: kernel and systemd messages and a root shell. Any raw TCP client attaches, e.g. `ncat 127.0.0.1 <port>` or PuTTY (raw), one at a time; the `nactwin` app shows it on the cockpit's laptop |
| `emu/nacsh.py --port <shell port> -- <command>` | run a command in the guest (root shell on a dedicated virtio console), with clean output and exit status |
| `emu/screenshot.py --port <QMP port> <file.png>` | save the display (the path is resolved by QEMU) |
| VNC | watch the display |
| VUC link | the vehicle's side of the emulated vehicle controller, a line protocol (`ignition off`, `can <id> <hex>`, …; see [vuc.md](vuc.md), [cluster.md](cluster.md)); one client at a time: the `nactwin` app's controls and cluster display while the unit runs, then its fast shutdown |
| touch link | the fingers on the touchscreen, a line protocol (`touch 0:400,240`, …; see [lvds.md](lvds.md)); one client at a time, the `nactwin` app while the machine runs |
| position link | where the car is, for the emulated GNSS receiver, a line protocol (`fix 48.1374 11.5755 519 13.9 90`, …; see [positioning.md](positioning.md)); one client at a time; without one the car is parked in Hamburg |
| radio link | what is on air where the car is, for the emulated Dirana3's tuners, and what they are on, a line protocol (see [broadcast.md](broadcast.md)); one client at a time, the `nactwin` app or `nac-broadcast serve`; without one the tuners receive a built-in test list |
| `/mnt/host` in the guest | the repository, shared live where QEMU has 9p: guest builds are usable without restarting (e.g. bind-mount a fresh plugin build over `/usr/lib/libwlxs-sw-output.so`, then `systemctl restart wayland`) |
| `serial.log`, `qemu.log` (run folder) | everything the serial console printed since the start (kernel, nac-init, systemd, crash reports), whether a client was attached or not; QEMU's own messages. The four starts before keep theirs as `serial.1.log` (the last) to `serial.4.log`, and `qemu.1.log` to `qemu.4.log` |
| `dlt-receive -a localhost` (guest) | the firmware's DLT logs (rejected by default as on the unit; open loopback TCP 3490 temporarily via `nacsh` as shown in [Factory content of `/var`](#factory-content-of-var)) |

The debug console works as on the unit, its login 20 s after boot included, except that it logs
root in right away where the unit asks for a login
([`nac-image::emulation`](../crates/nac-image/src/emulation.rs)). The console is a plain serial
line, which can't carry the terminal's size: programs assume 80×24 until told otherwise. The
`nactwin` app does so over the VUC link (`console <rows> <cols>`) whenever its terminal changes
size, and `nac-vucd` sets it on the console's tty, so a running program follows. With another
client, `stty rows <r> cols <c>` does it. The `nactwin` app starts QEMU paused, attaches to the
console and only then lets the guest run, so its console has everything from the kernel's
first line; a client attaching later sees what follows (and `serial.log` has the rest).

## Speed

The x86-64 virtual machine runs the guest kernel natively on the host CPU under WHPX (Windows) or
KVM (Linux), while the firmware's ARMv7 userland processes are translated by `qemu-arm` (see
[usermode.md](usermode.md)). The machine has eight virtual CPUs, or as many as the host has logical
processors, but at least the unit's four; the app warns below eight. With four, the translated
programs keep every CPU busy for half a minute after the start, with up to 60 of them waiting, and
it is down to chance who misses a time limit: in about four of ten warm WHPX boots
`keyprovider.service` exceeded its 10 s (the unit then restarts itself), and in some the navigation's
`GenKit` never started its cluster display, so the instrument cluster stayed without a map. With
eight, `keyprovider` takes 2 to 3 s and the firmware reports its HMI ready after 9 s instead of 20.
[`nac-cgroup-proc-order.patch`](../emu/kernel/nac-cgroup-proc-order.patch) removes a retry storm
that wasted more of that time.

Use `--cpus` with `nac-boot` or `nac-check` to override the core count;
[`MachineConfig::cpus`](../crates/nac-emu/src/machine.rs) accepts 1 to 8 (`MAX_CPUS = 8`, limited
by `CONFIG_NR_CPUS=8` in [the guest kernel configuration](../emu/kernel/nac-common.config)).

More cores don't make up for work that only exists in the emulator. On the earlier ARM machine,
what kept the CPU busy after boot (measured from `/proc` every 15 s, DLT and the crash reports) was mostly
failure handling: services failing for data or devices the emulator doesn't provide yet, each
failure running the crash handler (an lz4 core dump of up to 140 MB and a system report) and a
recovery that waits five minutes for a readiness message systemd rejects (firmware behaviour:
`recovery@.service` accepts notifications from its main process only, and `recovery.exe` is its
child). Next came processes polling for absent devices (the sensor framework's CAN plugin opening
`/dev/vuc_can` a few times a second, the RTP router `/dev/rtp_*`, a dozen processes waiting for
the error memory daemon's `/tmp/sem`), then the firmware's own logging (DLT, the `top` monitors).
The emulated GPU barely shows: rendering in software matters once screens are drawn, not at boot.

A guest starved of CPU (a heavily loaded host, e.g. several emulators at once) can miss its
watchdog: systemd doesn't ping `/dev/watchdog` in time, the lifesign stops, and the emulated VUC
resets the unit, as the real one would. Test boots on such a host may switch the reset off with
`nac-boot --watchdog log` (the app's "Watchdog resets the unit"): the VUC then only logs and
reports it ([conti-devices.md](conti-devices.md#the-watchdog-proxy)).

## Performance

[`nac-bench`](../guest/crates/nac-bench) is a self-contained static `armv7-unknown-linux-musleabi`
benchmark (EEMBC CoreMark v1.02, memory bandwidth/latency, and Linux syscall primitives; Apache-2.0
plus the CoreMark Acceptable Use Agreement — CoreMark® is a registered trademark of EEMBC): build it
with `make bench` and run the printed binary from `/mnt/host/...` inside the guest.

*Measured on a 16-core Intel Core i9-12900K Windows 11 host (idle guest, CoreMark v1.02 `clang
23.1.4 -O3 -mcpu=cortex-a9 -mfloat-abi=soft -ffreestanding -fno-unwind-tables
-fno-asynchronous-unwind-tables`, `Heap`, 2K run, >= 10 s): System TCG (the archived baseline on
the `system-emulation` branch at `a297e85` that motivated moving to user mode) is `qemu-system-arm`
11.1.94 (`-M virt,highmem=off -cpu cortex-a15 -accel tcg,thread=multi -smp 4 -m 2048`, NAC Linux
6.6.165); WHPX prototype is `qemu-system-x86_64` 11.1.94 (`-M q35 -accel whpx -cpu host -smp 4 -m
2048`, Linux 6.6.165) with static `qemu-arm` 11.1.4; nactwin VM is the production VM (`0960679`,
`qemu-system-x86_64` 11.1.94 `-M q35 -accel whpx -cpu host -smp 4 -m 3072`, Linux 6.6.165, custom
static-pie `qemu-arm` 11.2.0 `-cpu cortex-a9 -B 0`, 32 MiB translation cache; measured on an idle
guest with two other QEMU VMs active on the 24-thread host at ~20% total CPU, whereas System TCG
and WHPX prototype ran on an otherwise idle host).*

| Test | Unit | System TCG (archived) | WHPX prototype | nactwin VM | VM / TCG | Cortex-A9 / i.MX6Q ref | VM / A9 |
|---|---|---:|---:|---:|---:|---:|---:|
| `coremark_1t` | iter/s | 8,030 | 11,056 | 11,721 | 1.46× | 2,342–2,952 @ 996 MHz *(inf.)* / 2,822–3,556 @ 1.2 GHz *(inf.)* | 4.0×–5.0× (996) / 3.3×–4.2× (1.2G) |
| `coremark_4t` | iter/s | 31,451 | 41,422 | 39,068 | 1.24× | **10,371** *(pub.)*–11,807 *(inf.)* @ 996 MHz / 12,495–14,225 @ 1.2 GHz *(inf.)* | 3.3×–3.8× (996) / 2.7×–3.1× (1.2G) |
| `mem_bw_read` | MB/s | 5,334 | 9,538 | 9,108 | 1.71× | ~1,200–2,500 DDR3 *(inf.)* | ~3.6×–7.6× *(inf.)* |
| `mem_bw_copy` | MB/s | 6,614 | 13,425 | 12,649 | 1.91× | ~1,200–2,500 STREAM Copy *(inf.)* | ~5.1×–10.5× *(inf.)* |
| `mem_lat_l1` | ns/op | 3.49 | 1.97 | 1.98 | 1.76× | ~1–4 *(inf.)* | ~0.5×–2.0× *(inf.)* |
| `mem_lat_dram` | ns/op | 195.4 | 47.1 | 83.6 | 2.34× | ~100–150 DDR3 *(inf.)* | ~1.2×–1.8× *(inf.)* |
| `sys_getpid` | ns/op | 966 | 227 | 200 | 4.82× | — | — |
| `sys_ctx_switch` | µs/op | 122.8 | 1.61 | 1.84 | 66.8× | — | — |
| `sys_fork_exec` | ms/op | 14.14 | 5.97 | 6.19 | 2.28× | — | — |
| `sys_mmap_fault` | µs/op | 135.4 | 0.740 | 0.650 | 208× | — | — |
| `sys_tmpfs_write` | MB/s | 65.5 | 16,601 | 14,511 | 222× | — | — |
| `sys_tmpfs_read` | MB/s | 102.4 | 20,169 | 17,086 | 167× | — | — |

Ratios show speedup (`> 1×` = faster, `< 1×` = slower). Published EEMBC CoreMark baselines:
Freescale i.MX6Quad @ 996 MHz 4T Linux GCC 4.6.2 `-O2` = 10,370.75 (2.60/MHz/core,
[EEMBC seq 1488](https://www.eembc.org/viewer/?benchmark_seq=1488)); Freescale i.MX6Quad @ 1,024 MHz
1T Linux GCC 4.6.1 `-O2` = 2,407.70 (2.35/MHz,
[EEMBC seq 1477](https://www.eembc.org/viewer/?benchmark_seq=1477)); Xilinx XC7Z7045 Cortex-A9
@ 1,000 MHz 2T Linux GCC 4.7.2 `-O3` = 2.96/MHz/core
([EEMBC seq 1474](https://www.eembc.org/viewer/?benchmark_seq=1474)). Values marked *(inf.)* are
linearly scaled to 996 MHz / 1.2 GHz or estimated from typical i.MX6 DDR3 performance.

Raw CPU throughput was never the emulator's bottleneck: four system-TCG vCPUs already outpaced a
real i.MX6 Quad by ~2.2×–3.0× on CoreMark and user-space memory copies. The slow-down came from
full-system TCG's emulated MMU and SoftTLB (DRAM pointer chasing at 195 ns), page faults
(135 µs/op), context switches (123 µs/op), and kernel-boundary copies (tmpfs at 65–102 MB/s).
Moving ARM userland onto a native x86-64 Linux kernel in the WHPX VM with static `qemu-arm` raises
raw CoreMark by ~1.2×–1.5× (now 2.7×–3.8× i.MX6Q on 4T), drops DRAM pointer chasing below physical
DDR3 latency (83.6 ns), and accelerates context switches by 67×, `mmap`+page faults by 208×, and
tmpfs I/O by 167×–222× (with `fork`+`exec` at 2.28×, limited by static interpreter startup). See
[architecture.md](architecture.md#6-why-this-architecture-measurements) for the full comparison
including NAND/UBI throughput, VM memory footprint, GPU acceleration, and boot milestones, and
[usermode.md](usermode.md) for the user-mode VM design.

### Boot timing and warm-boot measurement

Boot-time benchmarks and comparisons against the real unit must measure a **warm boot** (the second
production boot or later, after the first boot has persisted the last-used application state), never
the first production boot right after a fresh install or firmware update.

- **First-boot startup race (firmware-native):** On the first production boot after a fresh install
  or update, the firmware's early application launcher races to read its saved last-application file
  before its companion seeding service finishes copying the factory default onto writable storage.
  When the early launcher misses the file, it starts no HMI application and the system waits idle
  until the firmware's 50 s fallback timer brings up the remaining user-mode services, pushing early
  HMI runup completion from ~17–21 s to ~66–72 s. Across controlled runs with maps attached, that
  stall hit **7 of 7** fresh first boots (four on the shipped 5 GiB / 128 MiB cache defaults and
  three across the 6 GiB translation-cache comparison) and **0 of 6** warm subsequent boots on the
  shipped defaults (**17.1–20.7 s** to early HMI runup completion, **65.9–71.9 s** to full user
  mode, identical with or without the telematics box). Because the real head unit has the same
  first-boot-after-update behaviour, the emulator keeps the firmware startup unmodified.
- **Unclean-kill mismatch:** Switching the active HMI application updates the last-application file
  on writable flash right away, whereas the matching last-application persistence key is held in the
  low-voltage emergency store ([vlow.md](vlow.md)) and committed to flash only on a clean VUC
  shutdown (normal or fast) or on undervoltage. An abrupt kill after switching applications leaves
  the two records out of sync so the next boot starts the wrong early application and falls back to
  the same 50 s timer (**3 of 3** observed, ~71–75 s). All normal `nactwin` power-off paths (window
  close, ignition-off BSI sleep, power save, and a 3 s power-cut hold via undervoltage) commit the
  emergency store cleanly; abrupt kills (forcing a second window close, process crash, watchdog
  reset, or interrupting `nac-boot` with Ctrl+C without a VUC shutdown) do not.

## Status

- **Kernel modules:** the firmware's names `vlow_handler`, `positioning`, `pps_gpio_irq`,
  `usbdiag`, `caam_blob` and `snd-imxesai-sdmamux` resolve to built-in drivers through
  `modules.builtin`. `cryptodev` and `g_ffs` (with its gadget/FunctionFS dependencies) are
  modules. The loader still fails on requests
  for hardware or separate drivers that the emulator lacks.

  | Names | Missing emulator support |
  |---|---|
  | `mxc_latency` | i.MX interrupt latency measurements |
  | `adv7182_tvin`, `mxc_v4l2_capture`, `mxc_vout` | Rear camera decoder, capture and video output |
  | `spidev`, `spi_imx` | Raw SPI access and the i.MX controller, including the DAB path |
  | `caam`, `caamalg`, `caamrng` | Hardware acceleration and the CAAM random source. The [blob cipher](caam.md) and virtio entropy are available |
  | `ntw`, `lvds_ts` | Native link drivers. The [VUC](vuc.md) and [touch](lvds.md) daemons provide their devices in user space |
  | `snd_soc_imx_generic_codec`, `snd-soc-fsl-ssi`, `snd-soc-imx-generic-ssi`, `snd_soc_imx_audmux` | Separate codec, serial ports, SSI machine driver and routing hardware. The [sound driver](sound.md) exposes the PCM cards directly |
  | `snd_soc_fsl_asrc_pcm`, `snd_soc_fsl_asrc` | Hardware sample rate conversion. The PCM front end runs on a timer |
  | `mxc_src` | i.MX reset controller |
  | `snd-soc-fsl-spdif`, `snd_soc_imx_spdif`, `snd_soc_spdif_tx` | S/PDIF controller, card and transmitter. The [sound driver](sound.md) exposes the PCM card directly |
  | `galcore` | Vivante GPU device. Client graphics use Mesa |

  The test software also requests `atmel_mxt_ts` for a maXTouch controller. The production
  kernel configuration disables that controller, and the emulator uses the LVDS touch path.
  The update system requests `g_ether` for the factory USB link. The emulator provides Ethernet
  directly (see [the factory link](#the-factory-link-the-one-deviation)).

  The USB manager requests `ovipusbhub`, `phy-mxs-usb`, `phy-nop` and `ci_hdrc_imx` for hub
  controls, PHYs and a ChipIdea controller absent from the emulated xHCI host.
  Early startup requests `sdhci_esdhc_imx`, but the eMMC attaches to a PCI SD host.

- **Boots** the update's untouched `rootfs.fsn` to systemd's default target, with QEMU on Linux or
  natively on Windows; root shell, live share (where available), display and
  screenshots work. Factory loading and update prepare the NAND and eMMC. Later
  boots reuse them. See [measurements](architecture.md#6-why-this-architecture-measurements)
  for boot times. On the archived ARM machine under Windows, `nac-init` took about 105 s
  on first boot and filling the eMMC took another three and a half minutes. The compositor
  started about 30 s after preparation. Later boots reached the firmware's init in about 3 s.
- **Datastore:** the firmware mounts the eMMC's datastores itself (and binds the speech data
  over `/opt/oip/speech` at its first access), its eMMC units are satisfied,
  and the HMI processes find the display universe and register their screens from
  `/media/datastore/ui`.
- **Running:** D-Bus, persistence (`pas-daemon`), lifecycle management (`nodestatemanager-daemon`).
  Getting there required mounting `/run` and `/tmp` before `early-init` (it starts D-Bus on
  `/run/dbus/system_bus_socket` before systemd would hide its socket) and providing the second
  writable volume for `/var` and `/opt` with the `volatile/*` symlinks and `/var/lib/systemd`.
- **NAND:** the unit's chip and partitions; the firmware's block manager NBA runs on its raw
  partition, and the persistence's VLow container keeps its emergency images there
  ([nand.md](nand.md)).
- **Lifecycle:** with ignition on, the VUC asks for `UserOn` and the application framework starts
  the HMI. By default switching off the ignition enters `VisualOff`. The unit can resume until
  the BSI puts the bus to sleep and the VUC requests shutdown ([vuc.md](vuc.md#ignition)).
  Service recovery can restart the unit ([Failures](#failures)).
- **Earlier fresh-unit tests** (factory, update and production starts with watchdog resets
  enabled) reached the radio screen on the first production start without node restarts or
  watchdog resets in two of three fresh units on a lightly loaded host. Every start in that run
  lost one AudioManager start to its 10 s timeout (it waits on PulseAudio, ready about
  11 s after its own start here) and the first production start one `keyProvider` start; both
  were restarted at once. In the third, `ssw_efsck` found an EFS file whose key id wasn't the
  store's in the first production start; as on the unit, its recovery restarted the unit, and the
  next start ran cleanly. That mismatch comes from an uninitialised key-signature bug in the
  firmware's `keyProvider` that the emulator keeps as shipped ([caam.md](caam.md)).
- **Firewall:** `iptables.service` loads the modelled rooted-unit firewall rules (see
  [Factory content of `/var`](#factory-content-of-var)) from `/var/oip/{iptables,ip6tables}/nac-emu.rules`
  on both fresh and upgraded units. Without static rules it failed at every start, and its recovery
  restarts the unit. The guest kernel ([`emu/kernel/nac-common.config`](../emu/kernel/nac-common.config))
  builds the `MARK`, `CONNMARK`, `owner`, `limit`, `connlimit` and Boyer-Moore `string` xtables
  extensions so both ConnMan's `mangle` chains and the unit's static `filter` rules load without
  error.
- **Crash reports:** the firmware's crash reporter (`/usr/bin/cortex`) can itself crash on some
  ARM core dumps and is kept as shipped. Under user-mode emulation, process crashes leave an
  x86-64 core dump of `qemu-arm` instead (see
  [usermode.md](usermode.md#deviations-from-the-unit)).
- **Compositor:** `winston` runs on the software output plugin with both outputs (touchscreen
  at x=0, cluster feed at x=800). The HMI's Qt clients draw through [EGL](#client-graphics).
- **Failures seen on earlier boots:** services missing data or
  keys (MirrorLink's configuration) and the recovery handler itself, which aborts at the end of
  each recovery. The speech service (`OVIPSpeechService`) also missed its 120 s start timeout
  on a heavily loaded first boot.
- **Maps:** a map update's map image is mounted where the navigation reads its maps.
- **Persistence:** the update's package stage installs every application's resource table and
  default data in the update system, as on the unit (see [The firmware update](#the-firmware-update)).
  The hardware info (`0x0606`) and secured coding container (`0x0636`, carrying the Citroën brand
  and display luminance calibration) are provisioned into NBA on the raw NAND and presented to
  user space in `/proc/oip/ssw/shm_access` ([imageio.md](imageio.md)).

## Roadmap

The [virtual dashboard](dashboard.md) is a single executable on Windows and Linux and an app on
macOS. [Publishing](distribution.md#publishing) tells how the downloads are made, and what is still
open.
