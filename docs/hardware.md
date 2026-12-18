# Hardware and system architecture

From the device trees in the bootloader fragments and the root filesystem of firmware
21.08.90.52. The device tree model is `"Continental NAC CN/EU Quad Variant"`,
`compatible = "fsl,imx6q-wave2", "fsl,imx6q-ovip", "fsl,imx6q"`; the update carries two board
revisions (`…_BL_01`, `…_BL_02`).

## Main board

| Part | Details |
|---|---|
| SoC | NXP i.MX6 Quad: 4× Cortex-A9 with NEON/VFPv3; operating points 1.2 GHz, 996, 852, 792 and 396 MHz (the usable maximum depends on the part's fused speed grade) |
| RAM | 2 GB DDR3 |
| GPU | Vivante GC2000 (3D, OpenGL ES 2.0), GC320 (2D), GC355 (OpenVG); VPU for hardware video decoding; IPU display controller |
| Displays | two LVDS outputs, both 800×480 (see [Displays](#displays)) |
| Storage | raw NAND (GPMI, UBI) and eMMC (see [Storage](#storage)) |
| Vehicle link | a separate vehicle microcontroller ("VUC") on SPI |
| Other | CSR Bluetooth and UniFi Wi-Fi, Dirana3 on I²C, the audio DSP behind the ESAI and SSI interfaces and the two AM/FM tuners ([sound.md](sound.md), [dirana.md](dirana.md)), DAB module on SPI (`spidev2.1`), GNSS receiver (CSR SiRFstarV) on UART3 with a time pulse, I²C gyroscope and accelerometer for dead reckoning (see [positioning.md](positioning.md)), ADV7180/7182 video input (rear camera), CAAM crypto engine |

Hardware variants are told apart by a hardware string and a project code in
`FirmwareList.ini`: `B8/B9/BB` vs `F9/FB` select a unit without or with DAB, project codes
`01–05` and `22–25` the 2016 and 2019 DAB modules; further codes select HiFi audio and GPS.

## Software platform

- Linux 3.10.17-rt12 (i.MX BSP) with Continental's own drivers in `kernel/oip/`.
- Userland for ARMv7 with the soft-float EABI (armel): EGLIBC 2.11.1, systemd 204, Qt 5.2.1,
  Wayland 1.x with Continental's compositor `winston` (see [winston-output-abi.md](winston-output-abi.md)).
- Boot (see [boot.md](boot.md)): the bootloader picks the system from its boot information and
  appends `root=`, `run_rsn=`, `boot_inf=` and `img_inf_raw=` to the kernel command line; the
  main kernel's initramfs starts the DSP's boot (`avDiranaBoot`) and switches to the root
  filesystem, `/sbin/init` → `early-init`, which runs `/usr/bin/early-init.sh` (D-Bus, kernel modules,
  persistence mount) and then starts systemd. The default target is `focussed.target`.
- Services follow GENIVI conventions: NodeStateManager for lifecycle, GENIVI persistence
  (`pers_admin_svc`) for settings and state, DLT for logging. Failing services are restarted by
  Continental's `recovery@` units.

## Vehicle interface: buttons, touch and signals

The kernel has no CAN drivers. The car's CAN bus terminates in the **VUC**, which talks to the
i.MX6 over SPI through Continental's `ntw.ko` (user side: `rtprouter`). It exposes character
devices such as `/dev/vuc_key`, `/dev/vuc_key2`, `/dev/vuc_aud`, `/dev/vuc_lvds`, `/dev/vuc_dia`.

- **Steering-wheel and panel keys** arrive as CAN → VUC → SPI → `/dev/vuc_key` (read by the HMI
  library) and `/dev/vuc_key2` (read by `AudioSystemAdapter`, which also handles rotary events).
  Both would take an input device "Continental Keys" (`/dev/input/keys0`) instead, but nothing in
  this firmware creates one.
- **Touch** comes from the display unit over the LVDS link's UART back-channel (`lvds_ts.ko`) as
  input devices "Continental Local Gestures", "Continental Global Gestures" and "Continental
  Handwriting"; the same link carries the display's control (`/dev/lvds_ts`), see
  [lvds.md](lvds.md).
- **Vehicle signals** (speed, reverse, climate state, the cluster's display requests, …) reach the
  applications through the sensor framework from the same VUC link.

The VUC's own firmware (`Vuc.s`) ships in the update's `4010214` fragment. Its channels, and how
the emulator stands in for it: [vuc.md](vuc.md).

## Displays

Both outputs are 800×480 LVDS links:

- **LVDS 1** drives the 7" touchscreen.
- **LVDS 2** feeds the 12" panoramic instrument cluster, which is a separate ECU: it draws its
  own gauges and status bar and places the head unit's video in part of its screen.

The feed is a second, independent map rendering, not a copy of the touchscreen:
`CClusterDisplayController` in the navigation application creates its own map view
(`createMapViewInstance`), rendered by TomTom's engine (`CMapViewer2AdapterCluster`). The cluster
requests display modes (for example full-screen navigation) as vehicle signals, handled in
`CClusterDisplay::processDisplayModeSignal`. The feature is enabled by the coding parameter
`ATT_DG_ECRAN_SECOND_DISPLAY`; `DispMgrDaemon` monitors and tests both links.

## Storage

| Device | Contents | Mounted at |
|---|---|---|
| NAND (1 GiB, 4 KiB pages with 224 bytes OOB, 256 KiB eraseblocks), `mtd0` `nba` | the raw partition of the firmware's block manager NBA: bootloader, kernels, the persistence's emergency data (see [nand.md](nand.md)) | — |
| NAND, `mtd1` `oops` | the kernel's oops records | — |
| NAND, `mtd2` `ubi`: UBI volumes | root filesystems (`ubi0_50`, `ubi0_51`) and fast-boot system (read-only UBIFS) | `/` |
| NAND, `ubi0_17` | persistence: GENIVI stores, EFS (eCryptfs, key sealed by the CAAM, see [caam.md](caam.md): certificates, device key) | `/Data/mnt-wt` |
| NAND, `ubi0_60` | system state, bind-mounted over `/var` and `/opt` | `/mnt/oip_rw_data` |
| eMMC (`mmcblk1`), partition 1 | raw storage of the image I/O service: its big images | — |
| NAND, raw partition (`mtd0`, NBA) | the image I/O service's small images: bootloader, the hardware info the factory writes, the persistence's early, secured (the vehicle's coding) and emergency data, the audio DSP's data (see [imageio.md](imageio.md)) | — |
| RAM, the bootloader's exchange data | the image I/O images the bootloader read for the kernel: `/proc/oip/ssw/shm_access/iio_<id>` | — |
| eMMC, partition 2 | the datastore: HMI resources (applications, translations, display universes), radio logos, speech and map data; ext4, read-only | `/mnt/mmc_ovip` (`/media/datastore`) |
| eMMC, partition 3 | the read-write datastore: navigation user data, contacts, crash reports; ext4 | `/mnt/mmc_ovip_rw` (`/media/datastore_rw`) |

The NAND holds the root filesystem and all persistent state. On ageing units, write-heavy
additions (logs, caches) belong on tmpfs or the eMMC's read-write partition instead.
