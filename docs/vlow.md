# Low-voltage detector

The head unit learns that its supply is failing milliseconds before the power is gone, from a
supply monitor on its board. The firmware uses that time to keep a page of emergency data on
flash and to tell its lifecycle manager. In the emulator the detector is the guest kernel's
`vlow_handler` driver, and the host's power supply drives it.

## On the unit

From the root filesystem of firmware 21.08.90.52 (disassembly of the driver and its users):

| Part | What it does |
|---|---|
| `vlow_handler.ko` ("i.MX NAND V-Low Driver", loaded by `modules-load.d/a-vlow.conf`) | a platform driver (`fsl,imx-vlowhandler`) with two GPIOs from the device tree (`vlow-gpio1`, `vlow-gpio2`, each with its polarity); presents `/dev/vlow`, misc minor 254 |
| `liboip-ssw-pers-vlow-sync.so.0` | the VLow library: sets the device up, maps its page, and runs a thread that waits for its events |
| `ssw_pers_pccl_vlow_svc` (`vlow-container-svc-daemon.service`) | the persistence's VLow container: keys of the persistence's *emergency* storage (`pcl-plugin-vlow.so`, the `emergency` plugin of `pclCustomLibConfigFile.cfg`) kept in that page |
| `vlow-svc-recovery` | its `OnFailure=` recovery: deletes the emergency data and restarts the container |
| `ssw_pers_phmVlow_CheckFlushIssues_svc` (`vlow-check-flush-issues.service`) | compares a key of the emergency storage with one of the ordinary storage across lifecycles: whether the page was committed at the last power loss |
| NodeStateManager, `DispMgrDaemon` | react to the session `PlatformSupplySession`, which the VLow library sets on undervoltage |

### The device

`/dev/vlow` holds one flash page of emergency data, written to the next free page of one of two
eraseblocks (PEBs) of an MTD device: the *active* one; the other *stands by*. The first pages
of each eraseblock (three, as the library asks) are never written. User space maps a buffer of
the page's size and fills it; the driver keeps its own copy, the page it writes.

Every request is `_IOWR(0, n, …)` and reports this status back (seven 32-bit words):

| Offset | Field |
|---|---|
| 0 | the request's result: 0, 1 (`UPDATE`: nothing changed), −1 (failed) |
| 4 | a replacement request: 1 when an eraseblock is full, 4 when both are |
| 8 | 1 while the supply is low |
| 12, 16 | the standby and the active eraseblock |
| 20, 24 | pages written in the active and the standby eraseblock |

| Request | Number | What it does |
|---|---|---|
| `INIT` | `0xc0380000` (56 bytes) | takes the MTD device's number (offset 32), the two eraseblocks (36, 40) and the reserved pages (48); finds the last written page of each (the highest page that isn't erased) and makes the one with room active; loads the last page written, in either, as the page and the mapping (all `0xff` if there is none); reports the page size (44), the pages per eraseblock (52) and the interface version `0x02000000` (28) |
| `UPDATE` | `0xc01c0001` | takes the mapping as the page if it differs |
| `COMMIT` | `0xc01c0002` | writes a changed page to the next free page of the active eraseblock and reads it back; on failure tries the next page, up to 100 times. Filling the active eraseblock requests its replacement (1); it hands over to the standby one only at the next commit, if that one is empty. With both full nothing is written, and a request is made (4) unless one is pending |
| `STATUS` | `0xc01c0003` | reports the status |
| `REPLACE` | `0xc0240004` (36 bytes) | puts a new, erased eraseblock (offset 28) in the standby one's place, which it reports (32) |
| `EXIT` | `0xc01c0005` | releases the device |

Any request but `INIT` fails with `EAGAIN` before it. Closing the device doesn't release it: an
`INIT` while it is set up (a restarted container) takes it over as it is, its result −1, and the
mapping starts out as the page again, the data of the last `UPDATE`. The mapping starts at offset 0 and is at
most the page's size. A read takes exactly one byte and blocks until the supply changes (an
event, each time it goes low and each time it comes back); `poll` reports the event as
readable. On the unit the interrupt of either GPIO wakes a real-time thread that records the
change and wakes the readers; with the module parameter `vlowcommit=1` it first commits the page
itself. The firmware's NAND driver also stops other writes while the supply is low.

### The firmware's side

The container opens the library's buffer at its start (`vlowSync_bufferOpen`): the library
attaches to NBA, the block manager of the NAND's raw partition (`/dev/mtd0`), creates its two
images there (IDs `0x061b` and `0x061c`) and looks up their eraseblocks, sends `INIT` for MTD
device 0 with those eraseblocks and three reserved pages, maps the page, and keeps a 4-byte
signature at its start: the container's buffer is the rest. Each change of a key is an `UPDATE`
from the library's thread. That thread waits on the device: at an event it asks for the status,
tells NodeStateManager over D-Bus when the supply changed
(`SetSessionState("PlatformSupplySession", "oip-ssw-vlow-daemon.service", 1, 2)` while it is
low, `… 1)` once it is back), and handles a replacement request (deleting and re-creating the
full image, then `REPLACE`). It sends `COMMIT` and `EXIT` only when it stops.

So what survives a power loss is what the driver commits at undervoltage. The firmware checks
that it does: at every start `vlow-check-flush-issues` compares a key it wrote in the last
lifecycle to the emergency storage with one in the ordinary storage, and blames a difference
on the "kernel NAND driver". The driver's parameter defaults to off, so the units' kernel
command line must set it.

## In the emulator

| Part | Where | What |
|---|---|---|
| device | the guest kernel's `vlow_handler` driver ([`emu/kernel/nac-vlow.patch`](../emu/kernel/nac-vlow.patch), `CONFIG_MTD_NAC_VLOW`) | `/dev/vlow` as above: the same minor, requests, structures, mapping, events and flash layout, on any MTD device. Its supply line is the device's attribute `supply` (`/sys/class/misc/vlow/supply`: `normal` or `low`); a change wakes the readers once the device is set up, as the unit's interrupt does, committing the page first at undervoltage: its `vlowcommit` parameter (`vlow_handler.vlowcommit`) is on by default, as the units run it |
| line | `nac-vucd` ([`vlow`](../guest/crates/nac-vucd/src/vlow.rs)) | sets the line from the vehicle's supply, which the host reports over the VUC link: `supply low`, `supply normal` ([vuc.md](vuc.md)). The detector is no part of the VUC: the link carries the vehicle's state, and the supply is part of it |
| supply | the host | the `nactwin` app when the power goes without a shutdown (see below); any client of the VUC link, e.g. `supply low` typed into `nac-boot`'s VUC port |

The device is a kernel driver, not a CUSE device like the VUC's: CUSE has no `mmap`, which the
library needs. Unlike the unit's driver it checks what user space passes, failing with `EINVAL`:
the eraseblocks of `INIT` and `REPLACE` must be on the device and must not be the other one in
use, the reserved pages fewer than an eraseblock's, the mapping shared. It copies the requests
rather than reading user memory directly, delivers each event to one read, and an unknown
request fails with `ENOTTY` instead of succeeding.

The firmware's library finds what it needs: NBA runs on the emulated NAND's raw partition,
`/dev/mtd0` ([nand.md](nand.md)), so the VLow container creates its images (`0x061b`, `0x061c`)
there at its first start, and the library sends `INIT` for MTD device 0 with their eraseblocks.

### When the power goes

In the car, a shutdown (the ignition off) ends with the VUC switching the unit off: the supply
input stays, and the detector reports nothing. A power loss without one (the battery
disconnected, a collapsing supply) is undervoltage first, the power gone milliseconds later.
The `nactwin` app reports it ([`nac_vuc::host::supply_fails`](../crates/nac-vuc/src/host.rs),
the app's [machine](../crates/nactwin/src/machine/qemu.rs)):

- a STOP whose shutdown doesn't end in the VUC's `power off`, or a stop at once, sends
  `supply low` and waits a hold-up (2 s, for the emulated firmware to tell its lifecycle
  manager) before the power is cut;
- only on a link the VUC has greeted: one that doesn't answer gets no hold-up either;
- the wait is cut short like a fast shutdown, through `Abort` (it closes the link) instead of a
  plain sleep, and an app that closes (`Drop`) doesn't wait at all.

### Testing the device

[`nac-vlow-test`](../guest/crates/nac-vlow-test) drives the device as the firmware's library does,
on a spare MTD device whose first three eraseblocks it erases: set-up and its checks, the
mapping, updates and commits, a second `INIT`, undervoltage and its events (it sets the line
itself), filling both eraseblocks and replacing one, and a mapping that outlives `EXIT`. It is
built with the guest code (`make guest`); give it to a machine with
`nac-boot --payload /usr/bin/nac-vlow-test=<target>/armv7-unknown-linux-musleabi/release/nac-vlow-test`,
and in the guest:

```sh
tr '\000' '\377' < /dev/zero | head -c 4423680 > /tmp/vlow.img   # 16 erased eraseblocks, with OOB
losetup /dev/loop0 /tmp/vlow.img
echo /dev/loop0,4096,224,64,16 > /sys/module/nac_nand/parameters/medium   # a second NAND chip
nac-vlow-test $(sed -n 's/^mtd\([0-9]*\):.*"nac-nand.1"/\1/p' /proc/mtd)
```
