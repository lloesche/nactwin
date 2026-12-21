# Image I/O

The firmware keeps small data that has to outlive any filesystem on raw flash, as *images* of
its image I/O service ("ImageIO"): the bootloaders, the hardware info the factory writes, the
persistence's containers, the audio DSP's data, and the update's big images on the eMMC. The
bootloader reads a few of them before the kernel starts and leaves them in RAM for user space:
the *exchange data*, which the kernel presents in `/proc/oip/ssw/shm_access`. In the emulator,
the kernel's `nac-shm-access` driver presents it; the host writes what the factory writes, and
`nac-init` reads what the bootloader reads, both in NBA's on-flash format.

## On the unit

From firmware 21.08.90.52: the image I/O libraries (`libssw-imageio.so.2`, its plugin, its cache
library `libssw-imageio-cache.so.2`, the flash layouts in `/usr/lib/imageio`), the persistence's
container library (`libssw_pers_erg_access.so.0`) and services, the bootloader (fragment
`1010107`), the kernel (its built-in shared memory driver), the readers of the hardware info, and
the persistence's resource tables (the update's `PSA_NAC_WAVE2_ALL_ResourceInstallation`).

### Media and layout

The library reaches four media: NBA's volume on the NAND's raw partition (see
[nand.md](nand.md)), UBI volumes, the eMMC's first partition (`/dev/emmcp1`), and files (a
fallback layout under `/Data/mnt-c/##ImageIO_filebased##`). The plugin picks a *default flash
table* by the hardware it finds: the NAND's eraseblock size (256 or 512 KiB) and whether there is
an eMMC. A Wave 2 unit runs `NAND256-eMMC`, as its bootloader, which has that table built in.
`iio-starter.service` (`ssw-imageio-starter`) scans the media at boot, after NBA, and builds the
flash table the library's users share.

The `NAND256-eMMC` table, by medium (NBA addresses are in 248 KiB logical eraseblocks: 256 KiB
less NBA's two header pages):

| Id | Medium, address | What |
|---|---|---|
| `0x0601`, `0x060D` | NBA, LEB 0, 1 | the bootloader and its second copy (the update's fragments `1010107`/`1010108`) |
| `0x0606`, `0x0635` | NBA, LEB 3, 2 | the hardware info and its alternative copy |
| `0x0636`, `0x0637` | NBA, LEB 5, 4 | the persistence's secured data (the vehicle's coding among it) |
| `0x0646` | NBA, LEB 6–9 | the audio DSP's data (`libprodDiranaDomainCfg.so`) |
| `0x0603`, `0x0604` | NBA, LEB 10, 11 | the persistence's early data |
| `0x060E`, `0x063A` | NBA, LEB 12, 13 | further small images |
| `0x061B`, `0x061C` | NBA, LEB 14, 15 | the persistence's emergency data (see [vlow.md](vlow.md)) |
| `0x0630` | NBA, LEB 16–31 | a kernel |
| `0x0638`, `0x0639` | NBA, LEB 32, 33 | further images |
| `0x063F` | eMMC, 0 | the eMMC's own flash table |
| `0x060B`, `0x063B`, `0x0631`, `0x0618`, `0x060A`, `0x0602`, `0x062C` | eMMC, from 1 MiB | the update's big images (32 MiB and 4 MiB slots) |
| `0x0611`, `0x0632`–`0x0634`, `0x063C`, `0x063D`, `0x0648`, `0x067F` | UBI volume of the same number | volume images (`0x0611`: the persistence's filesystem) |

A pair (standard and alternative id) holds two copies of one image; a counter in each copy's
header tells which is newer, and readers take the newer one.

### Images

An image is a 64-byte header and its data. An *FLI* image has the header first, an *NBX* image
(written in whole eraseblocks: kernels, filesystems) has it in its last 64 bytes. The header
(little-endian):

| Offset | Size | Field |
|---|---|---|
| 0 | 4 | magic `0x55AA55AA` |
| 6 | 2 | the image's id |
| 8 | 4 | the image's size, header included |
| 12 | 2 | header version 3, subversion 3 |
| 16 | 2 | state flags |
| 18 | 2 | CRC16 of the data |
| 20 | 4 | the data's size |
| 24 | 4 | write count, kept by the library |
| 28 | 4 | the image's version |
| 32 | 4 | a flash address to write it to, `0xFFFFFFFF` for the table's |
| 40 | 4 | `0xFFFFFFFF` |
| 44 | 4 | type: 0 FLI, 1 NBX |
| 48 | 4 | the copy's generation, kept by the library |

Everything else is zero. The CRC16 is CRC-16/XMODEM (polynomial `0x1021`, initial value 0, no
reflection): `libssw-crc16`. There is no CRC over the header. The library checks the data's CRC
when an image is written (`IioWriteImage`, `IioWriteImageWithPolicy`), not when it is read.

### The hardware info

The factory writes the hardware info once, as the FLI image `0x0606`
(`/usr/bin/run_after_Full_SWL.sh`: `ssw-imageio-update -o write -f HWInfo1…<board>…fli` from
`OVIP_PSA_HWinfo.zip`; neither the tool nor the archive is part of the update). Its data is a
container of keys, entry after entry, without a header of its own:

| Offset | Size | Field |
|---|---|---|
| 0 | 2 | key |
| 2 | 2 | CRC16 of the value |
| 4 | 4 | the value's size |
| 8 | size | the value, padded with zeros to a multiple of 4 |

Readers walk the entries from the start and check each one they pass, so a bad entry hides all
keys behind it. Programs ask the persistence for the resource (`ERG_OIP_HWI_…` for the unprefixed
names below, or the full name where shown), whose id is `0x0200` and the key (`ssw_ergUserReadData`,
or `pclKeyReadData` through the `hwinfo` plugin). The keys of the resource table, with what reads
them:

| Key | Resource | Size | Read by |
|---|---|---|---|
| `0x0000`–`0x0006` | `HW_VERSION`, `HW_MODUL_ID`, `PLATFORM_ID`, `OEM_SUPPLIER_ID`, `PRODUCTION_DATE`, `SERIAL_NUMBER`, `SVA2C` | 4, 4, 4, 4, 4, 16, 16 | Wi-Fi manager (`HW_VERSION` selects its MIB), `swl-manager` |
| `0x010E`–`0x0115` | `HAB_SRK0`–`7` | 11 | diagnosis |
| `0x400D` | `ERG_OVIP_SSW_UIN` | 20 | `libsecuUtils`, `DiagSvcTsw`, `DiagSvcPrdRdbi`, `ApplicationInstaller`, `NavKitApp`, `GenKit`, `TsmMiddleware`, `libBrwSystemPlugin`, `libAndroidAutoAppLogic`, `libMediaAppLogic`: 20 uppercase ASCII hex characters (`0D01` Wave 2 prefix + 8-byte SoC identifier); without it persistence falls back to twenty `'0'` characters |
| `0x8100`–`0x8102` | `PRODUCTION_DATE_DEVICE`, `SERIAL_NUMBER_DEVICE`, `SVA2C_DEVICE` | 4, 16, 16 | `oip-ssw-unique-machine-id`: the machine id is the serial's ASCII in hex, padded with `30`; without a serial it makes a random one and logs that the unit was not set up |
| `0x8103` | `CUSTOMER_PRODUCT_ID` | 4 | `swl-manager` |
| `0x8104`, `0x8106`, `0x8109` | `BT_MACADDR`, `WIFI_MACADDR`, `ETH_MACADDR` | 6 | `csr_chip_power`, the Bluetooth service, the Wi-Fi library (the Wi-Fi address least significant byte first) |
| `0x8105` | `TSC_CONSTANTS` | 48 | |
| `0x8107`, `0x8108`, `0x811C` | `APPLE_AUTH_GPIO`, `_DEVICE`, `_REV` | 1, 32, 3 | |
| `0x8116` | `DIRANA_HERO_CONFIG` | 32/33 | the radio (`brsCore`): byte 0 format version (1: 32 bytes, 2: 33), 1 chip type (logged only), 6 antennas (phase diversity needs 2), then fields its log names `agc1`, `agc2`, `ab`, `agpio1`, `agpio2` (bytes 7–11; the GPIOs `0xFF` when unused) and `co` (byte 32), 13–14 and 16–17 the tuner's interrupt GPIOs (bank, pin; `0xFF` unused). Without it the radio skips identifying its Dirana3 chip |
| `0x8117` | `CONN_CONFIG` | 32 | `csr_chip_power`, the Bluetooth service: board type (byte 1), sub-variant (2), Wi-Fi crystal trim (3), a trim of the test mode (4) |
| `0x8118` | `MMS_VIDEO_ENABLED` | 1 | media: `0x00` disables USB video indexing and playback, `0x01` enables all video features, `0x11` enables without DivX |
| `0x8119` | `MEDIA_GN_CLIENT_ID` | 44 | media |
| `0x811A` | `DAB` | 3 | the radio: version 1, byte 1 whether a DAB module is fitted |
| `0x811B` | `TEF` | 6 | the radio's tuner |

`csr_chip_power` (`csr_powerup.service`, after `ssw-persistence-hwi.service`) sets the Bluetooth
and Wi-Fi chip up by board type (byte 1 of `CONN_CONFIG`; byte 0 it doesn't read): 1 an older two-chip board, 2 SGM, **3 Wave 2** (a CSR 9300 on
`/dev/ttymxc1`, reset GPIO 51, firmware from `/lib/firmware/wave2`, crystal trim 70 unless
byte 3 gives 1–176; sub-variant 1 is a board without the 9300), 4 none, 5 GWM. Anything else,
an unreadable hardware info included, is the development board ("SDB"): a chip on
`/dev/ttyUSB0`, no reset pins.

### The persistence's containers

`libssw_pers_erg_access` routes a resource id by its bits 24–27 to a container image, each read
through the exchange data (`IioCacheOpenImageWithPolicy`): `0x02…` the hardware info
(`0x0606`/`0x0635`), `0x00…`/`0x01…` the secured data (`0x0636`/`0x0637`, then the early data),
`0x06…` the early data (`0x0603`/`0x0604`), `0x03…` the emergency data (`0x061B`/`0x061C`). The
resource tables put 746 resources into the secured storage, the vehicle's coding among them
(`ERG_OVIP_SSW_TELECODING_FCT_…`, `ERG_OVIP_DME_…`, for example `0x010088A0`, the brand
configuration). Their factory defaults come with the update's resources: the persistence's
installation writes them through the secured data's service; the vehicle's own coding comes
later, from the diagnosis tester over the VUC's diagnosis channel.

### The exchange data

The bootloader reads the images of its *cache table* before it starts the kernel, the newer copy
of each pair, and leaves them in RAM behind a table of contents (TOC), whose physical address it
puts in the device tree's `/chosen/exchg-data-toc`. The `NAND256-eMMC` cache table:

| Image | File | Owner | Area |
|---|---|---|---|
| `0xFF80`/`0xFF00` | `iio_ff80` | `persIio` | the bootloader's own flash table (no reader in the root filesystem) |
| `0x0603`/`0x0604` | `iio_0603` | `persErly` | permanent |
| `0x0636`/`0x0637` | `iio_0636` | `persScrd` | permanent |
| `0x0606`/`0x0635` | `iio_0606` | `persHwi` | permanent |
| `0x0646`/`0x0600` | `iio_0646` | `audmgr` | temporary |

The TOC: a 44-byte header (magic `0x92340AC2`, version `0x01000000`, the number of entries, the
permanent area's start and end, the temporary area's start and end), then 56 bytes per image:
its start and end (physical addresses), its file's name (24 bytes), mode, owner and group.

The kernel's driver checks magic, version and count, and creates one file per entry in
`/proc/oip/ssw/shm_access`, with the entry's name, mode, owner and group (all `0666` here). On
each file:

| Operation | What it does |
|---|---|
| `mmap` | maps the image (shared, from its start; it must not reach past the image's last page) |
| `read`, `write` | within the image; a write past its end writes nothing |
| `ioctl 0x80045F02` | `SHM_ACCESS_IOCTL_GET_SIZE`: the image's size, a `u32` |
| `ioctl 0x5F01` | marks a temporary image for deletion (`EACCES` for a permanent one); once its file is closed, the entry goes 100 ms later, and with the last temporary image the area's memory |
| `open` | fails with `EACCES` on an image marked for deletion |

The cache library opens `iio_<standard id>`, takes its size, maps it (read-only and with a shared
lock, or writable and locked exclusively), checks the header's magic and that its id is the
pair's, and hands out the image or its data; closing it can write a new size into the header
and ask for the deletion. Writing through the cache changes only the RAM copy: the persistence's
services write their containers to flash themselves.

## In the emulator

| Part | Where | What |
|---|---|---|
| raw flash | the NAND's raw partition with NBA ([nand.md](nand.md)), the eMMC's first partition | the media, as on the unit; the firmware's image I/O library and `iio-starter` run unchanged |
| exchange data | the guest kernel's `nac-shm-access` ([`emu/kernel/nac-shm-access.patch`](../emu/kernel/nac-shm-access.patch), `CONFIG_NAC_SHM_ACCESS`) | `/proc/oip/ssw/shm_access` with the unit's files and operations, from exchange data handed to it in a file |
| factory | [`nac_image::factory`](../crates/nac-image/src/factory.rs), when `nac-emu` prepares a NAND image | the i.MX6 boot records (FCB/DBBT), the hardware info, and the secured coding container |
| bootloader | [`nac-init`](../guest/crates/nac-init/src/preload.rs), before it hands over to the firmware | reads the cache table's images from NBA's volume into the exchange data |
| formats | [`nac-iio`](../crates/nac-iio) | images, the hardware info and secured containers, boot records (FCB/DBBT), the exchange data, NBA's on-flash format |

### The driver

The emulator has no bootloader: the kernel comes from the host. The driver presents the files as
the unit's does, from exchange data in the TOC's layout with offsets into the data where the unit
has physical addresses: a file whose path is written, once, to
`/sys/module/nac_shm_access/parameters/exchange`. It checks magic, version, count and that every
image lies in the data and in its area, copies each image into memory of its own, and creates
the files. It takes all of the images or none: a TOC with an image outside the data or its
area, a name that isn't a plain file name (empty, with a `/`, `.` or `..`) or a name twice is
refused, and a file that can't be created takes the ones made before it back. Unlike the unit's
driver it answers an unknown request with `ENOTTY` (not `EINVAL`), and it frees each deleted
image's memory with its file, where the unit frees the temporary area as a whole with its last
image.

### NBA on flash

What the bootloader reads and the factory writes, from NBA's daemon (`ssw_pers_nba_svc`) and
the blocks it writes ([`nac_iio::nba`](../crates/nac-iio/src/nba.rs)):

- NBA's volume of the unit: PEBs 8 to 95 of the raw partition, 60 LEBs (the device tree's
  `volume`). The daemon keeps the first 8 PEBs to itself (its scan reports them `RESERVED`) and
  puts LEBs from PEB 16 on. A LEB is the eraseblock less its first two pages: 62 pages,
  248 KiB.
- A PEB's first page starts with its header, nine little-endian words: 0, the magic `HabN`
  (`0x4E626148`), the PEB, the LEB, a sequence number (one more than the highest of the blocks
  in use; the daemon's log calls it EC), the page with the block's state (2, the first data
  page), 1, the LEB's update count (each new copy of the LEB one more), 0.
- The header's page keeps its OOB erased. The block's state is an 8-byte code at the end of the
  state page's OOB (bytes 216–223):
  erased `FF…FF`, in use `FF FF FF FF FF FF 00 00`, discarding (4 bytes cleared), discarded (6),
  bad (all 0). Programming clears bits only, so each state follows from the one before without
  an erase; the daemon takes the code nearest to what it reads.
- A LEB's current PEB is the one in use with the highest update count (a discarding copy only
  where there is none). An image lies in its LEB's data from its start, an image of several LEBs
  (`0x0646`) in consecutive LEBs, and its header gives its size.

### The factory and the bootloader

- **Factory.** When `nac-emu` prepares a NAND image — whether newly created or pre-existing — it
  idempotently fills in whatever factory state is still missing on the raw partition, leaving
  existing boot records, hardware info keys, and secured data untouched:
  - **Boot records** ([`nac_iio::fcb`](../crates/nac-iio/src/fcb.rs)): four redundant i.MX6 GPMI
    Firmware Configuration Block (FCB) copies in PEBs `0..4` (Hamming(13,8)-protected, with the
    unit's 4 KiB + 224 B NAND geometry, 16-bit GF13 BCH layout, 1 metadata byte, and bootloader
    start pointing at PEB 8) and four empty Discovered Bad Block Table (DBBT) copies in PEBs
    `4..8`, each written only when all four PEBs of its search area are still erased (`0xFF`).
    This satisfies the image I/O service's boot-record sync at boot.
  - **Hardware info** (`0x0606`, LEB 3): written into the first erased usable PEB (PEB 16 on a
    fresh NAND, sequence 1), in use, byte for byte as the image I/O library writes it. If an
    existing NAND already holds `0x0606` or `0x0635`, provisioning merges any newly added factory
    keys without overwriting existing ones, and synchronises the user-configurable
    `MMS_VIDEO_ENABLED` (`0x8118`) key with the app's `usb_video` setting (`0x00` by default,
    matching the car; `0x01` when opted in), writing the updated container as the next LEB update
    and marking the superseded PEB discarded.
  - **Secured container** (`0x0636`, LEB 5, [`nac_iio::secured`](../crates/nac-iio/src/secured.rs)):
    an FLI image (version `[1, 0, 0, 0]`) carrying the 16-byte `LILI` header, the 256-slot key
    directory, and grouped coding objects (`0x01000000` group header and `'['`-tagged records
    with XOR checksums), written into the next erased usable PEB (PEB 17 on a fresh NAND,
    sequence 2) only when neither `0x0636` nor `0x0637` is already present.
- **Bootloader.** `nac-init` reads NBA's volume through the `nac-nand` driver's raw access to
  `/dev/mtd0` (pages and OOB without error correction), as the bootloader reads the chip: the
  newer copy of each pair of the cache table, by the generation in its header (counting on
  across `0xFFFF`), or the one there is. It writes the exchange data to a file in its own
  `/tmp`, hands it to the driver and deletes the file, before it starts the DSP's boot and the
  firmware: the files exist before any program of the firmware runs, as on the unit. Images the
  unit doesn't have are left out; the bootloader's own flash table (`iio_ff80`) too, as nothing
  in the root filesystem opens it.

The emulated unit's hardware info ([`factory::hwinfo`](../crates/nac-image/src/factory.rs)):

| Key | Value |
|---|---|
| `CONN_CONFIG` | byte 0 1 (as the other keys' format versions), board type 3 (Wave 2), sub-variant 0 (CSR 9300), crystal trim 0 (the board's default, 70) |
| `SSW_UIN` | `0D014E41435457494E01`: synthetic 20-character uppercase ASCII-hex UIN (`0D01` Wave 2 prefix + ASCII `"NACTWIN"` + `0x01`) |
| `SERIAL_NUMBER_DEVICE` | `NACTWIN000000001`: the machine id `4e41435457494e303030303030303031` |
| `BT_MACADDR`, `WIFI_MACADDR` | `02:4E:41:43:01:02`, locally administered, and `00:00:5E:00:53:10`, universal, from the block for documentation (RFC 7042; CSR's Wi-Fi SME refuses a locally administered address), each unicast in either byte order |
| `DIRANA_HERO_CONFIG` | version 2 (33 bytes): two antennas (phase diversity), `agc1`, `agc2`, `ab`, `co` 0, the GPIOs unused (`0xFF`: the tuner is polled) |
| `MMS_VIDEO_ENABLED` | `0` by default (matching the car: USB video indexing and playback off); set to `1` when the sidebar option `"USB video playback (off in the car)"` (`usb_video` in `settings.json`) is enabled |
| `DAB` | version 1, no DAB module (the emulator has none) |

Keys of hardware the emulator lacks (the TEF tuner, Apple authentication, the touchscreen
constants) are left out, as on a unit whose factory didn't write them.

The emulated unit's secured coding ([`factory::secured`](../crates/nac-image/src/factory.rs)):

| Key | Resource | Value |
|---|---|---|
| `0x88A0` | `ERG_OVIP_DME_BTEL_DAT_DG_BRAND_CFG_000` | `0x01`: Citroën (selects the `Essentiel` HMI universe and Citroën brand configuration) |
| `0x9080` | `ERG_OVIP_DBZ_BTEL_ATT_DG_ECRAN_SECOND_000` | `0x01`: secondary 12-inch instrument cluster display fitted |
| `0xB680` | `ERG_OVIP_DAT_DG_LUMINOSITY_DAYLIGHT` | `0x0F`: full-scale daylight luminance matching the reference car |
| `0xB681`, `0xB682` | `ERG_OVIP_DAT_DG_LUM_OFFSET_{DARKNESS,DAYLIGHT}` | `0x04` darkness (zero offset) and `0x02` daylight (`-2` under the display manager's 4-biased signed encoding) |

Vehicle-specific telecoding and calibration defaults (vehicle silhouette `E3W = 0x07` selecting
`carline_8` for the 7-seat C4 Grand Picasso II, `HWCONFIG` `0x0504BB…`, `VARIANTS` `0x04031D…`,
LVDS2 `768 × 400` / `384 × 400` cluster windows, 10-slot driving aids, voice triggers, steering
wheel `DVB = 0x0C`, and `DSH = 0x04` default ambiance) are installed via the public persistence
calibration archive (`nac_image::factory::coding`). Hardware-specific items whose controllers are
not yet emulated (multiplexed external CAN amplifier `BT6 = 0x02`, 360° panoramic camera, and
semi-automatic CityPark) stay at their off/unfitted defaults, and binary calibration blobs and
unit-unique identifiers are excluded.

### Checking it

On the console, `nac-init` names the images it handed over (`nac-init: exchange data:
iio_0636, iio_0606`); in the guest, `dmesg | grep nac-shm-access` shows the driver's take-over
and `ls -l /proc/oip/ssw/shm_access` the files. The hardware info and secured persistence
services log the containers they found through DLT.
