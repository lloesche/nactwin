# NAND

The head unit keeps its root filesystem and all its persistent state on a raw NAND. The
firmware uses it in two ways: through UBI, like any embedded Linux system, and directly, through
its own block manager for a raw partition. The emulated NAND is the same chip, partitioned the
same way, so both work unchanged.

## On the unit

From firmware 21.08.90.52: the device tree in its bootloader images (fragments `1010107` and
`1010108`, which install the bootloader images `0x601` and `0x60D`), the bootloader's command
line, the firmware's NBA daemon and library (disassembly), the early boot's initramfs (fragment
`101010a`) and the root filesystem's units.

### The chip

| | |
|---|---|
| page | 4096 bytes, with 224 bytes of out-of-band data (OOB) |
| eraseblock | 64 pages, 256 KiB |
| size | 4096 eraseblocks, 1 GiB (the partitions below end at exactly 1 GiB) |
| controller | the i.MX6's GPMI with its BCH ECC engine |

NBA checks that the MTD device has 224 OOB bytes and refuses any other. The controller's BCH
geometry follows from the page: 512-byte chunks, the strongest even correction that fits the
OOB besides the metadata (16 bits per chunk, 13-bit Galois field: 208 bytes of parity), one
metadata byte (the device tree sets the controller's metadata size option); that leaves the
last 15 bytes of the OOB free, outside the ECC, and they are exactly what NBA uses.

### Partitions

The device tree's node `/soc/gpmi-nand@00112000` lists the partitions (`compatible =
"fsl,imx6q-gpmi-nand"`, `ofpart` creates them, in this order):

| MTD | Label | Offset | Size | Holds |
|---|---|---|---|---|
| `mtd0` | `nba` | 0 | 24 MiB (96 eraseblocks) | the boot ROM's structures and the bootloader (the first 8 eraseblocks), and NBA's volume: the images of the image I/O service (kernels, the persistence's emergency data, …) |
| `mtd1` | `oops` | 24 MiB | 8 MiB | the kernel's oops records (`mtdoops.mtddev=1` on the bootloader's command line) |
| `mtd2` | `ubi` | 32 MiB | 992 MiB | UBI: the root filesystems (the bootloader boots `root=ubi0_50` or `ubi0_51`), the persistence (`ubi0_17`) and the system state (`ubi0_60`); `ubifs-load.service` waits for `dev-mtd2.device` |

The bootloader reads NBA's volume itself (its strings name an "Nba boot volume" and an "Nba user
volume" and NBA's mapping calls), so the kernels it boots are NBA images, installed by the
update's `INSTALL_NBX_FILE` and `SECURE_INSTALL_KERNELS` commands.

### NBA

The NAND block access (`ssw-persistence-nba.service`, `/usr/bin/ssw_pers_nba_svc`, its client
library `libssw-nba.so.1`) is a flash translation layer of its own on `/dev/mtd0`: logical
eraseblocks (LEBs) mapped onto the partition's eraseblocks (PEBs), wear levelling, relocation,
bad block handling. Clients talk to the daemon over POSIX message queues (`/ssw_nba_request`,
`/ssw_nba_reply`) and files below `/tmp/nba`; it writes the partition's layout to
`/tmp/nba/partition_info`.

At its start it:

1. reads the 40-byte property `volume` of the partition node,
   `/proc/device-tree/soc/gpmi-nand@00112000/partition@0/volume`, as ten words in the CPU's
   (little-endian) byte order: a version that must read `0x01000000` (the cell `<1>`), the number
   of volumes, then per volume its first PEB, PEBs, first LEB and LEBs. The unit's: one volume,
   PEBs 8 to 95 (88), 60 LEBs. A volume may hold at most 23 LEBs fewer than its PEBs, and the
   volumes must cover their PEB range exactly. Without the property it falls back to built-in
   tables for 64 or 128 pages per eraseblock;
2. opens `/dev/mtd0` (its unit's `ExecStartPre=` gives it to the group `dev_mtd0` first) and
   reads its geometry (`MEMGETINFO`): it must have 224 OOB bytes;
3. scans the volume's eraseblocks: their headers and the block states in the OOB.

Its access to the flash:

| What | How |
|---|---|
| page data | `pread64`/`pwrite64` in the normal (ECC) mode; ECC statistics (`ECCGETSTATS`) before and after each read tell corrected bit flips and uncorrectable pages |
| block states | an 8-byte code at the end of the OOB of a block's state page, its first data page (see [imageio.md](imageio.md#nba-on-flash)), in raw mode (`MTDFILEMODE` raw, `MEMWRITEOOB`/`MEMREADOOB` of all 224 bytes, the others 0xFF); the header's page is read the same way, and its OOB stays 0xFF |
| bad blocks | `MEMGETBADBLOCK`; it marks failing blocks bad itself and switches to read-only mode with too many |
| erasing | `MEMERASE` |

### Who uses NBA

- the persistence's VLow container (`vlow-container-svc-daemon.service`, see [vlow.md](vlow.md)):
  creates the images `0x061b` and `0x061c` and has the low-voltage driver write its emergency
  page to their eraseblocks of MTD device 0;
- the image I/O service (`iio-starter.service`): the images of the update's fragments;
- the bootloader, which reads the kernels from it.

### Accounts

The firmware's account files define everything the NAND's services need, in each of their
variants (`/etc/group` links to `group-user-access-rights-inactive`, where every id is 0): the
users `persNba` and `persVlow` (the services' `User=`), the group `dev_mtd0` (its members:
`persNba`, `persVlow`, `persErly`, `persHwi`, `persScrd`), `persNba` and `dev_vlow` (member
`persVlow`). The unit gets them from its root filesystem as is, and so does the emulator:
nothing creates them at run time. With access rights inactive every one of these ids is 0, so
`/dev/mtd0` and `/dev/vlow` list as `root root` after the units' `chown` to `dev_mtd0` and
`dev_vlow`, on the unit as in the emulator. The udev rule `11-restrict.rules` also names
`dev_vlow` as the device's owner, a user no account file defines.

## In the emulator

| Part | Where | What |
|---|---|---|
| chip and image | [`nac-image::nand`](../crates/nac-image/src/nand.rs) | the unit's geometry; the image format: the pages' data, their OOB, a descriptor (format and geometry) |
| image on the host | [`nac-emu`](../crates/nac-emu/src/nand.rs) | created when missing as a new unit's (erased flash, data and OOB all 0xFF) and idempotently provisioned on every prepare with the raw partition's boot records (FCB/DBBT), hardware info, and secured coding container ([`nac-image::factory`](../crates/nac-image/src/factory.rs)); an existing image of another format is refused before QEMU starts |
| driver | the guest kernel's `nac-nand` ([`emu/kernel/nac-nand.patch`](../emu/kernel/nac-nand.patch), `CONFIG_MTD_NAC_NAND`) | presents the disk as a NAND with OOB, and adds the unit's device tree node at boot |
| partitions | the device tree overlay `nac-nand.dtso` in the patch | the unit's node path, partitions and `volume` property; only the compatible string is ours (`nactwin,nand`) |
| attaching | [`nac-init`](../guest/crates/nac-init/src/nand.rs) | names the disk and its geometry to the driver, checks that `mtd0` is `nba`, attaches UBI to `ubi` (on the unit the UBI module does, by the bootloader's `ubi.mtd=2`, when the kernel's initramfs loads it; the emulator's built-in UBI starts before the NAND has its disk, and `nac-init` takes over an attach the kernel did) |
| oops records | the kernel's `mtdoops`, `mtdoops.mtddev=1` as on the unit | |

### The driver

`nac-nand` is an MTD device driver over a block device, like the kernel's `block2mtd`, but a NAND
rather than RAM: type `MTD_NANDFLASH`, 4096-byte pages with 224 OOB bytes, ECC strength 16 per
512 bytes and the 15 free OOB bytes in its OOB layout, as the unit's controller presents its
chip. Its rules are flash's:

- erasing sets an eraseblock's data and OOB to 0xFF; programming only clears bits; data is
  programmed in whole pages;
- raw OOB access (`MTD_OPS_RAW`) reads and programs all 224 bytes; ECC-mode OOB writes alone
  reach the 15 free bytes only, and the automatic layout presents just those. With page data,
  ECC mode transfers only the metadata byte, the first, as the unit's controller does: a read
  gives it and 0xFF for the rest of the OOB, a write programs it alone (if given). The parity
  has no place on the disk: the medium keeps what was written, so nothing needs correcting;
- a block whose first OOB byte isn't 0xFF in its first or second page is bad (the unit's driver
  scans the second page too); erasing it fails, marking one erases it and clears those bytes;
- reads report no bit flips, so the ECC statistics stay at zero but for the bad blocks (counted
  at attach for a chip without partitions, by the MTD core for partitions);
- every erase and program is on the disk before it completes (written through the block
  device's page cache), and writes and erases are serialised against all accesses, as on flash:
  UBI and UBIFS rely on that order to survive a power cut, which stopping the emulator is.
  Concurrent reads share the block device's page cache without serialising against each other,
  and backing page reads wait uninterruptibly, as a real NAND controller's I/O does, so a pending
  fatal signal (such as during shutdown or a thread crash) cannot abort an MTD operation with
  `-EINTR` and switch UBI read-only.

The device tree overlay is built into the kernel and applied when the driver initialises, so
`/proc/device-tree/soc/gpmi-nand@00112000` exists from boot, as the unit's bootloader provides it.
`nac-init` then writes `<disk>,4096,224,64,4096` to `/sys/module/nac_nand/parameters/medium`;
the driver registers the chip with that node and its partitions in the order of their offsets,
as the unit's kernel creates them from its tree: `mtd0` `nba`, `mtd1` `oops`, `mtd2` `ubi` (an
overlay's node lists its children in reverse, so the kernel's own `ofpart` parser would number
them backwards). Further disks written to the parameter become plain chips without partitions,
`nac-nand.1` on, for tests (see [vlow.md](vlow.md#testing-the-device)).

### The image

```text
[ data: 262144 pages × 4096 bytes ][ OOB: 262144 × 224 bytes ][ descriptor: 4096 bytes ]
```

1080 MiB in all. The descriptor holds a magic (`NACNAND`), the format version (1) and the
geometry; `nac-init` reads the geometry from it and checks it against the root filesystem
image's (UBIFS records the page and eraseblock it was made for). Data and OOB are apart so
page data stays aligned on the disk.

The emulator's earlier NAND images (1 GiB of data, no OOB, UBI over the whole disk) can't be
carried over: UBI there starts at the chip's first eraseblock, where the unit's raw partition
is, and its volumes can't move to the UBI partition in place. `nac-emu` recognises such an image
and refuses to start with that reason; deleting the image gives a factory-fresh NAND (the eMMC
image next to it can stay).

### Raw partition and NBA

NBA (`ssw-persistence-nba.service`) starts on the erased partition, sets up its volume and keeps
it across boots; the VLow container (`vlow-container-svc-daemon.service`) creates its images
`0x061b` and `0x061c` there through the image I/O library at its first start, and runs. A new unit's raw partition holds the bootloader and the images the factory installed; the
emulator's holds the i.MX6 boot records (FCB/DBBT), hardware info, and secured coding container,
which the host idempotently fills in when it prepares a NAND image (see [imageio.md](imageio.md)),
and no bootloader or kernel, as its kernel comes from the host.

The flush check (`vlow-check-flush-issues.service`) still fails: it reads and writes the keys
`ERG_APP1_TEST_VLOW_*`, which the firmware's registry
(`/usr/share/ovip/Si/OIP_PSA_NAC_WAVE2_ALL_ERG_EmbRegistryIDs.csv`) lists but the emulator's
persistence stores don't define yet (see the emulator's status), so it can't initialise its
keys, whatever the NAND holds.

UBI keeps a fastmap, as on the unit (`CONFIG_MTD_UBI_FASTMAP`, `ubi.fm_autoconvert` among the
bootloader's parameters, see [boot.md](boot.md)): a snapshot of its eraseblock map in eraseblocks near the start
of the UBI partition, written when UBI is detached and while it runs, so an attach reads that
map instead of scanning every eraseblock. It takes eraseblocks of its own and changes where UBI
places and how it wears its blocks, as on the unit; a UBI partition made without it (the
emulator's earlier kernel) is converted at its next attach.
