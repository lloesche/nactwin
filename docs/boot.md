# Boot chain

How the unit starts the firmware (bootloader `BL V11.2:4.9.2` of the update's
`1010107_EU_BL_01`/`_02` fragments, the kernels of `1010102` and `101010a`, firmware
21.08.90.52), and how the emulator does the same.

## On the unit

### The bootloader's boot information

The bootloader (image `0x601`; a second bootloader `0x60D` can stand in for it) works out a
32-bit *boot information* word from these sources, the first that has one:

| Source | What it gives |
|---|---|
| hardware | four strapping inputs, which board configuration (`HWCONFIG`) names, active low: the startup mode |
| injection | a word the last run left in the memory it shares with the bootloader (the exchange data the bootloader passes on in `/chosen/exchg-data-toc`) |
| persistency | the early persistence's operating mode (key `0x1200`): `FACTORY` forces the factory load, `SWL` the update system |
| USB loading | a word from USB |

| Bits | Field |
|---|---|
| 8–15 | start reason, `run_rsn=`: `NONE`, `WAKEUP_CAN` (1), `WAKEUP_MEDIA_EJECT`, `WAKEUP_MEDIA_INSERT`, `WAKEUP_HEVAC`, `WAKEUP_PHONE`, `WAKEUP_PWRON_BUTTON`, `STARTUP_FSTP` (7), `STARTUP_STP`, `RESTART_SW_REQUEST` (9), `RESTART_INT_HEALTH`, `RESTART_EXT_HEALTH` (11), `RESTART_UNEXPECTED`, `RESTART_USER` (13) |
| 16 | boot the alternative kernel image |
| 18 | start the second bootloader |
| 20–23 | the hardware sample, as `libprodDiranaDomainCfg` reads it (below) |
| 24–27 | startup mode: none (0), `FORCED_SWL` (1), `FORCED_TSW` (2), `FORCED_FACTLOAD` (3), `FORCED_TSW_IMG` (4); `PLTF05`–`PROD15` are reserved |

The startup mode picks the kernel and the root filesystem:

| Startup mode | Kernel image | `root=` |
|---|---|---|
| none | `0x630`, `kernel.nbx`: the main kernel, initramfs "earlyaudio" | `ubi0_51` |
| `FORCED_SWL`, `FORCED_FACTLOAD` | `0x60B`, `swl-kernel.nbx`: the update system, a kernel with its whole system in its initramfs | none |
| `FORCED_TSW` | `0x60A`, `tsw-kernel.nbx`: the test software's kernel, initramfs "earlytsw" | `ubi0_50` |
| `FORCED_TSW_IMG` | `0x63B` | none |

### The kernel command line

The bootloader starts from the bootargs of its own device tree: the debug UART as console at
115200 baud with quiet logging, kernel oops records on the NAND's second partition, USB
autosuspend off, the low-voltage detector committing its page itself, and memory reservations
for the GPU and display. It appends, in this order:

1. `root=` as above;
2. `enable_wait_mode=off` on some board revisions;
3. `run_rsn=<start reason>` (decimal) and `boot_inf=x<word>`, the word in lowercase hex without
   leading zeros (the bootloader's `printf` has no uppercase digits);
4. `systemd.unit=`: from a table of (startup mode, start reason, operating mode) rules,
   `default.target` except in the transport operating mode (`oip-cpi-transportMode.target`) and
   the factory load (`FORCED_FACTLOAD`, which the operating mode `FACTORY`
   forces: `oip-cpi-usbboot.target`, by which the update system knows it does the factory's
   initial loading);
5. the board configuration's (`HWCONFIG`) and the early persistence's (key `0x106`) attachments.
   The bootloader's default configuration attaches `ip=off rootfstype=ubifs ro
   ubi.fm_autoconvert ubi.mtd=2 caam`, systemd's D-Bus address
   (`systemd.setenv=DBUS_SYSTEM_BUS_ADDRESS=unix:path=/run/dbus/system_bus_socket`, which the
   units that start before `/var` is mounted need) and `use_calibration`;
6. `img_inf_raw=<bootloader>,<state>;<kernel>,0`: the images it booted, by id in decimal, e.g.
   `1537,0;1584,0`.

It also sets `/chosen/secure-boot_info` in the kernel's device tree: the HAB (secure boot) status,
`HAB_EVT_CFGSTS:<config><state>` and a line `HAB: Status: 0x.., Configuration: 0x..,
HAB State: 0x..` (0xf0 success; 0xcc closed, 0xf0 open; 0x99 trusted, 0xaa secure, 0x66 not).

Readers in the firmware:

| Parameter | Read by | How |
|---|---|---|
| `root=` | the kernels' initramfs | the last `root=` of `/proc/cmdline`, mounted read-only as UBIFS |
| `boot_inf=` | `libprodDiranaDomainCfg` (`avDiranaBoot`'s DSP configuration) | `strstr(cmdline, "boot_inf=x")`, then the 3rd character after the `x`: `0`–`3` C0 sample, `4`–`7` C1, `8`, `9`, `A`, `B` C2, anything else (`C`–`F`, lowercase, none) the D sample. Without `boot_inf=x` the pointer is NULL and `avDiranaBoot` crashes. |
| `run_rsn=` | `libgph` (GPS) | looks for `run_rsn=<n> boot_inf` with the reasons 1, 7, 9 and 11 when it wakes the GNSS receiver |
| `img_inf_raw=` | `swl-manager`, `DiagSvcTsw` | `<id>,<state>` pairs separated by `;` |
| `/chosen/secure-boot_info` | `HABInfo` (`ovip-core-ssw-security-habi.service`), `DiagSvcTsw` | logged for diagnosis |
| `/model` (`/proc/device-tree/model`) | `printOIPBuildInfo.sh`, `exceptionh.sh` | logged as the hardware variant in build info and crash reports |
| `/proc/cpuinfo` `Hardware` | `printOIPBuildInfo.sh`, `exceptionh.sh` | logged in build info and crash reports; populated from the matched kernel `machine_desc` (`Freescale i.MX6 Quad/DualLite (Device Tree)` on `fsl,imx6q`) |

### The kernel's initramfs and the early audio

The main kernel carries an initramfs of its own. Its init (a BusyBox script) mounts `devtmpfs`,
`proc`, `sysfs` and tmpfs on `/tmp`, `/run` and `/dev/shm` (writing `mounted_by_initramfs`
into the first two), loads the SPI drivers, and starts the DSP's boot in the background:

```text
avDiranaBoot.exe -t DIRANA3 -p /dev/dirana_boot.pipe -r 32000 -d 500 &
```

It boots the Dirana3 DSP over I²C, sets up its early audio (topology, filters, the turn
indicator's click-clack) and stays running. The init then loads the NAND and UBIFS drivers, mounts the last `root=`
read-only, moves `/tmp`, `/sys`, `/proc`, `/dev` (with `/dev/shm`) and `/run` into it (writing
`moved_tmp_dir` and `moved_run_dir`) and switches to `init=`, by default `/sbin/init`, which is
the firmware's `early-init`. `early-init` builds on that: it starts D-Bus before systemd, links
`/dev/dirana_boot.pipe` into `/run/audio` and moves `avDiranaBoot` into the audio control group.
The program and its libraries in the initramfs are the same files as in the root filesystem.

### The test software

`tsw.fsn` is the factory **test software** (TSW): a small system of the same build with
systemd started directly (`/sbin/init` → systemd), default target `oip-cpi-tswMode.target`,
test services (`RadioAppTSW`, `avTSWCdspAudio.exe`, `DiagSvcTsw`) and its own DSP boot unit.
Its kernel's initramfs ("earlytsw") only mounts `root=ubi0_50` and switches to it. The bootloader
boots it only in the startup mode `FORCED_TSW`: it is not part of a normal start, which runs no
second system before the main one; the early audio of a normal start is the main kernel's
initramfs.

## In the emulator

The host plays the bootloader, `nac-init` the main kernel's initramfs:

- [`nac_image::bootloader`](../crates/nac-image/src/bootloader.rs) is the bootloader's logic: a
  start's [`BootMode`] (normal, update, test software) and start reason give the boot
  information word and the parameters above, in the bootloader's order and format. `nac-emu`
  appends them to the emulator's own command line (`nac-boot --boot-mode`, `--run-reason`; by
  default a normal start, woken by the car, `WAKEUP_CAN`). For the series unit the word is
  `0x10d00100`: hardware sample D (`d`) in bits 20–23, and bit 28 set so the word has its eight
  digits and the sample sits where `libprodDiranaDomainCfg` reads it. What the units carry in
  bits 28–31 isn't known; that they carry something there follows from where the library reads
  the sample.
- The device tree: QEMU makes the `virt` board's tree. `nac-emu` has QEMU write it for the
  machine's configuration (`-machine dumpdtb`, a run that only makes the board), replaces the
  root `model` and `compatible` properties with the unit's ([`BOARD_MODEL`] and
  [`BOARD_COMPATIBLE`], see [hardware.md](hardware.md), so build-info and crash scripts see the
  unit instead of `linux,dummy-virt`), and adds the bootloader's `/chosen` properties
  ([`Boot::chosen`]: `secure-boot_info` of a closed, trusted unit) with a small device tree editor
  ([`fdt`](../crates/nac-emu/src/fdt.rs)), and boots with the result (`-dtb`, `device-tree.dtb` in
  the run folder). The guest kernel's
  [`nac-machine.patch`](../emu/kernel/nac-machine.patch) matches `fsl,imx6q` so `/proc/cpuinfo`
  `Hardware` reports `Freescale i.MX6 Quad/DualLite (Device Tree)` while leaving all machine
  callbacks null like `GENERIC_DT`. `exchg-data-toc` is left for the exchange data, which needs
  memory set aside for it.
- `nac-init` mounts what the initramfs mounts, with the same marker files and the script's plain
  mount options, and takes the system the command line asks for ([`Handover::of`]): the vehicle
  system (`root=ubi0_51` and its boot information), or the update system, for an update or the
  factory's initial loading; the test software's start is refused. Its root filesystem volume is
  the system's (it doesn't mount by `root=`). It prepares the emulated NAND and eMMC; for the
  vehicle system it mounts the root filesystem under the emulation's overlay, moves its mounts
  into it and switches to it. There it runs the emulated hardware's power-on programs (the
  payload's `/usr/lib/nac-emu/power-on/`, see
  [`nac_image::boot::POWER_ON_DIR`](../crates/nac-image/src/boot.rs)): each sets its
  peripheral's initial state, as the unit's peripherals are up before its first program, and
  exits, within ten seconds; what keeps emulating the peripheral is a systemd service. Then it
  starts `avDiranaBoot.exe` as the initramfs does (from the root filesystem: the same file) and
  replaces itself with `init=`.

The update and factory loading modes start the update kernel, whose initramfs is the update
system: `nac-init` installs the firmware's images into the NAND and starts the update system's
own `/init` instead (see [emulator.md](emulator.md#the-firmware-update)); the host chooses
between the modes at every start as the bootloader would ([`nac_emu::bootloader`]). The test
software mode's command line is complete, and `nac-init` refuses it until the emulator boots
that system.

Not emulated: the exchange data with the bootloader (`/chosen/exchg-data-toc`).

[`BootMode`]: ../crates/nac-image/src/bootloader.rs
[`Handover::of`]: ../guest/crates/nac-init/src/handover.rs
[`nac_emu::bootloader`]: ../crates/nac-emu/src/bootloader.rs
[`Boot::chosen`]: ../crates/nac-image/src/bootloader.rs
[`BOARD_MODEL`]: ../crates/nac-image/src/bootloader.rs
[`BOARD_COMPATIBLE`]: ../crates/nac-image/src/bootloader.rs
