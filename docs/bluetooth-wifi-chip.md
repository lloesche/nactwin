# Bluetooth and Wi-Fi chip

The unit's Bluetooth and Wi-Fi come from one chip, a CSR9300 (CSR, later Qualcomm). In the
emulator the chip runs on the host (the [`nac-csr`](../crates/nac-csr) crate, run by `nac-emu`)
and its driver in the guest is a set of our kernel modules under the names of Qualcomm's
([`emu/kernel/modules/csr`](../emu/kernel/modules/csr)), which the firmware's own scripts load:
the firmware powers the chip up and drives it unchanged, its Bluetooth through the packet tap and
its Wi-Fi through the UniFi driver. The firmware takes the chip's path only on a board it
recognises, as the emulated unit's hardware info has it (a Wave 2).

## On the unit

### The chip

The CSR9300 is a *Hydra* chip: several subsystems, each with its own processor and firmware,
offer *services* to the host. The firmware ships their patches and configurations in
`/lib/firmware`, named by chip and subsystem (`CSR_4422XXXX_subsys<n>_patch0_fw<build>.hcf`,
`…_subsys<n>_config<layer>.hcf`): subsystem 0 is the *curator*, which manages the chip, 1 the
Wi-Fi (UniFi), 2 Bluetooth, 3 audio. Board-specific configuration layers sit in `wave2/`,
`gwm/`, `sgm/` and `csr_default/`.

The host talks to the chip over SDIO (the i.MX6's eSDHC, `mmc0`) and over the second UART,
`/dev/ttymxc1`, at 2 Mbit/s with even parity, which carries a second host interface. A reset
line and a ready line are GPIOs whose numbers, like the board type and the crystal trim, come
from the board's hardware information (HWI). A Continental module, `btrecovery.ko`, can pulse
the chip's supply when the ready line stays low.

### Its driver

Qualcomm's Hydra driver, as kernel modules for the firmware's 3.10 kernel
(`/lib/modules/3.10.17…/extra`):

| Module | Role |
|---|---|
| `oska.ko` | the driver's OS abstraction |
| `csr_sdio_mmc.ko`, `hydra_sdio.ko` | the SDIO host interface |
| `hydra_core.ko` | the core: service manager, firmware file server (it feeds the `.hcf` files to the chip), and the packet tap `/dev/ptap` |
| `uart.ko` | the UART host interface, a line discipline (19) the scripts attach with `ldattach -8e1s 2000000 19 <tty>` |
| `hydra_proxy.ko` | offers the chip's services to user space through the packet tap |
| `unifi_sdio.ko` | the Wi-Fi driver: `/dev/unifi0`, `/dev/unifiudi0`, network interfaces `unifi0` and `unifi1`, `/proc/driver/unifi0` |

### Bring-up

`csr_powerup.service` runs `csr_chip_power -c all -x on`, which:

1. reads the HWI (`ssw_ergUserReadData`): board type, the two GPIOs, crystal trim, MAC address;
2. writes `/var/tmp/csr_chip_reset.conf` (`CSR_9300=TRUE`, the reset pins) for the services'
   environment, copies the board's configuration layers to `/var/tmp` and writes the Bluetooth
   address and crystal trim into them, and the Wi-Fi MAC address to
   `/Data/mnt-wt/wifi/node/mac.txt`;
3. exports the GPIOs (`export_gpio.sh`), loads the driver (`load_hydra.sh <reset pin>`), runs
   `csr_chip_power.sh` (reset high, wait for the ready line, rescan the SDIO card) and loads the
   rest of the driver (`load_hydra_extra.sh 2000000 <tty>`). A failing step fails the unit.

On a Wave 2 board the reset line is GPIO 51 (GPIO2_19), the ready line GPIO 21 (GPIO1_21), the
UART `/dev/ttymxc1`. `csr_chip_power.sh` pulses the supply through `btrecovery` (up to eleven
times) while the ready line stays low, then rescans the SDIO host: through
`/sys/class/mmc_host/mmc0/device/scan` on a kernel whose minor version is 10 or more, else
through `/sys/devices/platform/sdhci-esdhc-imx.0/scan`.

Without readable HWI the board counts as the development board (SDB): if a USB serial adapter
`/dev/ttyUSB0` is present, the chip hangs on it, without reset or ready lines (`CSR_9300=TRUE`,
the default configuration layers, `load_hydra_extra.sh 2000000 /dev/ttyUSB0`); otherwise
`csr_chip_power` falls back to an older single-chip Bluetooth setup (reset pin 72, no CSR9300).

`csr_powerdown.path` watches `/tmp/DEAD.chip`, which the services write when the chip fails:
`csr_powerdown.service` stops both services, unloads the driver (`unload_hydra.sh`) and has
them started again.

### Bluetooth

`bluetooth.service` runs `btsvc_main` (after `nvmconverter` and `modprobe tun`, for Bluetooth
networking), which sees `CSR_9300=TRUE` and executes `btsvc_main_9300`: CSR's Synergy BT stack
6.2.7 in user space, no BlueZ. It reaches the Bluetooth subsystem through `/dev/ptap` with
Qualcomm's service driver library, linked in:

- it registers a service driver for class `0x0100`, is told the Bluetooth service's id, enables
  the service, creates one queue pair (connection `0x1000`) and keeps fifty 256-byte buffers
  queued for the chip's data;
- through that queue runs BCSP, the BlueCore serial protocol (SLIP framing, reliable channels),
  with the transport's usual channels: BCCMD (2), HCI commands and events (5), ACL (6), SCO (7);
- on top, Synergy bootstraps the core with BCCMD and then drives it with HCI.

The packet tap's requests and messages, as the library speaks them, are in
[`ptap.rs`](../crates/nac-csr/src/ptap.rs). The Bluetooth service also owns the D-Bus name
`com.contiautomotive.Bluetooth.MgrService`, which the HMI's connectivity applications use, and
has a 20 s watchdog.

### Wi-Fi

`wifi.service` runs `wifimgr`, which starts `unifi_helper` (CSR's Synergy Wi-Fi SME in user
space, on `/dev/unifi0`), `wpa_supplicant` (CSR's build, `libwpactrl-9300`), `hostapd` and
`dnsmasq` for the unit's hotspot on `unifi1`, and drives ConnMan (`connman.service`, which it
wants) for client connections. When the chip doesn't answer it writes `/tmp/wifi_DEAD.chip`
and `/tmp/DEAD.chip`, which power-cycles the chip for both services.

`wifimgr` starts in its initial state and waits: the Wi-Fi comes on when the HMI's connectivity
manager asks for it (the D-Bus method `Enable` of `com.contiautomotive.WIFI.MgrService`, object
`/com/contiautomotive/WIFI/WIFIObject`). Then it reads the Wi-Fi address from
`/Data/mnt-wt/wifi/node/mac.txt` (which `csr_chip_power` writes from the HWI) and starts the SME
with it (`unifi_helper --wifi-address <mac> --wifi-on --wifi-add-interface ff:ff:ff:ff:ff:ff`),
retrying every few seconds until the network interface is up; it checks it with `iwconfig unifi0`
(wireless extensions) and greps `/proc/driver/unifi0` for the versions. The SME refuses an
address that is locally administered (it accepts a universal one, or all `FF`s): the unit's
Wi-Fi address must be a universal one. `wifimgr`'s
debug log goes to DLT when `/Data/mnt-wt/wifi/node/wifimgr_debug.conf` enables it: its second line
is `WIFI <mask>`, its first the CRC-32 (zlib's) of the second, line break included.

The driver, CSR's UniFi driver 7.1.12 (`unifi_sdio.ko`, with its symbols and debug information),
and its SME talk through `/dev/unifi0`:

- **Opening**: the SME opens the device, says its build type (`UNIFI_BUILD_TYPE`) and from then on
  writes Synergy primitives, one per write, and reads the driver's, one per read.
- **Primitives**: each starts with the transport's header (the class, the source and destination
  queues, 16 bits each, little-endian) and the event header (type, class, destination, source),
  then its fields in order (16- and 32-bit little-endian, byte arrays behind their lengths,
  NUL-terminated strings). The router control's class is `0x0401`: requests `0x00`–`0x21` from
  the SME, confirms and indications from `0x8000`; the router's (`0x0400`) carries data packets,
  the SME's own (`0x0404`) what the driver asks the SME for its wireless extensions. Class
  `0x0453` is a fast path for HIP requests: the transport's header, then the packed signal and its
  bulk data. A read starts with the driver's log header (four 32-bit words: the whole length, a
  timestamp, a direction, the primitive's length).
- **HIP signals**, which the SME packs itself and the driver passes to the chip (`HipReq`) and back
  (`HipInd`): the signal id, the receiver's and the sender's process ids, two bulk data references
  (slot and length), then the fields, enumerations as 16 bits. The MIB travels as bulk data: a
  list of entries (PSID and length, 16 bits each, then the encoded indexes and value, padded to
  an even length); values are encoded as CSR's MIB code does (`CsrWifiMibEncode…`).
- **ioctls** (all `'u'`): `GET_UDI_ENABLE` `0x80047501`, `SET_UDI_ENABLE` `0x40047502`, `GET_MIB`
  `0xc0047503`, `SET_MIB` `0x40047504`, `CFG` `0xc0047505`, `PUTEST` `0xc0047506`, `BUILD_TYPE`
  `0xc0017507`, `SET_DEBUG` `0x7511`, `INIT_HW` `0x80017513`, `INIT_NETDEV` `0x40067514`,
  `GET_INIT_STATUS` `0x80047515`, `SET_UDI_LOG_MASK` `0x800c7518`, `SME_PRESENT` `0x40047519`,
  `CFG_PERIOD_TRAFFIC` `0x40047521`, `CFG_UAPSD_TRAFFIC` `0x40017522`, `SOFTMAC_CFG` `0xc0047530`.

The SME's start, as it runs against the emulated chip:

1. `MibFileFetchReq`: the driver passes each configuration layer's MIB file that the Hydra driver
   cached for the Wi-Fi service (`MibFileFetchInd`), then `MibFileFetchCfm`, successful even
   when there is none;
2. `WifiOnReq` with the driver's own settings (MIB entries of PSIDs `0xE000`–`0xE008`): the
   driver starts the chip's Wi-Fi service and reports the versions (`WifiOnInd`: chip, firmware
   build, HIP versions, the driver's build);
3. MLME-GET of the chip's capabilities and limits (firmware patch build, basic, extended and HT
   capabilities, MCS, RSN capabilities, coexistence, watchdog, power, RTS threshold, receive
   rates; without them the SME gives up at start-up, its MIB read failing), an MLME-SET, two
   MLME-RESETs, `WifiOnRes` (the driver answers `WifiOnCfm`);
4. power mode, MLME-POWERMGT, MLME-CONFIG-CHANNELS, then `InterfaceAddReq` for the station
   (tag 0, the Wi-Fi address) and the P2P device (tag 2, a locally administered address derived
   from it): the driver registers a network interface for each, named `unifi0`, `unifi1`, ... in
   that order;
5. probe request templates and an autonomous scan, which the chip confirms and, finding nobody,
   ends.

## In the emulator

| Piece | On the unit | In the emulator |
|---|---|---|
| Chip | CSR9300 | [`nac-csr`](../crates/nac-csr), on the host: the Hydra service manager with the Bluetooth subsystem (BCSP link, BCCMD, an HCI controller). `nac-emu` runs it with every start of the machine, on a virtio serial port named `nac-csr`, connects it again (started afresh) if the link breaks, and logs to `csr.log` in the run folder. Its Bluetooth address is the hardware info's (`BT_MACADDR`) |
| Driver | Hydra kernel modules for the firmware's 3.10 kernel | our modules for the emulator's kernel, under the same names, installed at the paths the scripts load them from (`emu/kernel/modules/csr/install`), so the scripts run unchanged |
| `hydra_core.ko` | service manager, file server, `/dev/ptap` | creates `/dev/ptap` when it loads and relays it to the chip: opens, requests and closes go to the host as frames ([`link.rs`](../crates/nac-csr/src/link.rs)), the chip's messages come back one read each; loading resets the chip, and when the chip goes, the opens' reads fail |
| the bus | SDIO and the UART | the chip link `nac_csr_link.ko` (ours, loaded at boot and never unloaded) and [`nac-csrd`](../guest/crates/nac-csrd) (`nac-emu-csr.service`): the link's device `/dev/nac-csr-link` gives the functions' frames one per read and takes the chip's one per write, checking each (a kind the chip sends, its length); `nac_csr_link.ko` also provides the persistent SDIO host rescan `/sys/devices/platform/sdhci-esdhc-imx.0/scan` (which finds nothing new and stays registered when the Hydra driver unloads during power-down recovery); the daemon joins the link to the virtio serial port `nac-csr`, whole frames at a time, dropping the functions' frames while no host is connected |
| reset and ready lines | GPIOs | `nac-csrd` holds the chip's end ([GPIOs](gpio.md)): the ready line follows the reset line, the chip being up as soon as it is out of reset |
| `uart.ko` | the UART host interface, line discipline 19 | line discipline 19, which takes the line and drops what arrives |
| `btrecovery.ko` | pulses the chip's supply | `/sys/devices/btrecovery/value`, kept: the emulated chip is always ready |
| `oska`, `csr_sdio_mmc`, `hydra_sdio`, `hydra_proxy` | the rest of the driver | modules that load (with the parameters the scripts pass) and unload |
| `modprobe tun` | loads `tun.ko` | `tun` is built into the kernel; the module index made with it lets `modprobe` find it |
| `unifi_sdio.ko` | the Wi-Fi driver | `/dev/unifi0` and `/dev/unifiudi0`, relayed like the packet tap: their opens, writes and closes go to the chip, the chip's reads come back one per read; their ioctls, the interfaces' wireless extensions and reads of `/proc/driver/unifi0` are calls the chip answers (a status and bytes); the network interfaces are registered and unregistered as the chip says. Calls wait for the chip briefly (wireless extensions half a second: the kernel holds its network lock meanwhile) and fail when it has gone |
| Wi-Fi | UniFi on SDIO | [`wifi`](../crates/nac-csr/src/wifi): the driver's router (the SME's primitives), its ioctls, wireless extensions and proc file, and an idle chip (HIP signals, the MIB) |

Why the chip is on the host and the driver thin: the chip's whole protocol (the packet tap, BCSP,
BCCMD, HCI) is pure Rust, tested on the host, and a chip on the host could later pass through
the PC's own Bluetooth; the kernel side is only what the firmware needs to see as the driver.
Why a daemon carries the frames: the kernel can't read or write a virtio serial port itself
(its file operations have no iterator variants, which `kernel_read` and `kernel_write` need
since Linux 5.10), so the chip link queues the frames on its device and `nac-csrd` moves them.
Why the link is a module of its own: the firmware unloads the driver to power-cycle the chip,
and a link that comes and goes with it would lose frames half-way and hold the unload up. The
link stays; the functions (`hydra_core`, `unifi_sdio`) register with it for their kinds of
frames and come and go. Whatever ends the chip's side (the daemon stopping, the host's chip
starting afresh, which it says first whenever it connects) is passed to the functions, which
end what their opens had with it.

How the stack takes the core on, as its transport manager (Synergy's TM BlueCore, over CSR's
`abcsp`) does it and the emulated core answers:

1. the BCSP link establishment; the stack's manager then waits up to 5 s for the core's first
   event, which a booted core sends unasked: a Command Complete for no command (opcode 0);
2. BCCMD reads of the core's analogue version (`0x2836`) and build id (`0x2819`), which picks
   the bootstrap: some forty persistent store keys set over BCCMD, then a warm reset;
3. after the warm reset the stack restarts its end of the link and allows half a second for the
   establishment: a core that is still Shy when the host's SYNC arrives sends its own SYNC
   again at once, so both ends leave Shy together (the host ignores what isn't establishment
   until it is through, and its next CONF would come a quarter of a second later);
4. the ready event again, the same BCCMD reads, then the stack's HCI initialisation: reset,
   versions, buffer sizes, the local name (`System_Name`), class, extended inquiry response,
   scan modes.

The chip's Bluetooth controller is idle and alone: Bluetooth 4.0, CSR's company id, the build
of the subsystem's patch (`0x06EA`), the unit's address. It keeps what the stack
configures (name, class, scan modes: the unit is discoverable when the stack makes it so), its
inquiries find nobody and its pages time out: no phone is in range or paired. The commands
that would reach the air are where a bridge to the host's Bluetooth would plug in.

## The emulated Wi-Fi

The chip's Wi-Fi follows the Bluetooth side's split: `unifi_sdio` only relays, and the driver's
logic, its router and an idle UniFi are [`nac-csr`'s `wifi`](../crates/nac-csr/src/wifi), pure
logic tested on the host. The frames share the chip link (kinds from 16, [`link.rs`](../crates/nac-csr/src/link.rs));
two more kinds are reserved for the interfaces' Ethernet frames, both ways, for a later data path.
The interfaces have wireless extensions: the kernel gets them from `nac-wext.patch`, which lets
a driver outside the kernel tree select them.

The chip is idle and alone. It comes up as the SME asks, reporting the Wi-Fi subsystem's ROM build
(`0x666C`) and patch (`0x2C39`), keeps the MIB it is given and answers what the firmware's ROM
would for the variables the SME reads at start (the values are a single-stream 802.11n chip's:
`chip.rs`), adds and removes virtual interfaces and confirms the MLME requests a station and an
access point make; its scans find nobody, and the hotspot starts with nobody joining. The
interfaces' wireless extensions answer as an unassociated interface does: `iwconfig` shows
`IEEE 802.11abgn`, no ESSID, and `wifimgr`'s liveness check passes.

What the firmware does with it, from a booted unit: `csr_powerup` powers the chip up and loads the
whole driver; once the connectivity manager enables the Wi-Fi, `wifimgr` starts the SME, which
takes the chip on and adds `unifi0` (the station) and `unifi1` (the P2P device), and scans. When
the hotspot is enabled (D-Bus `ApEnable`), `wifimgr` starts `hostapd` (CSR's, which talks to the
SME's shim socket `/var/run/wpa_supplicant/csrap`) and has the BSS started: the SME validates the
configuration against the firmware's rates and ciphers, adds a virtual interface, sets the MIB,
starts the BSS on `unifi1` (MLME-START, the beacon template, queues, the group key), subscribes to
EAPOL frames (the router's `MaPacketSubscribeReq`) and sends its first frames; `wifimgr` gives
`unifi1` `172.31.254.1/24` and starts `dnsmasq`, which serves DHCP on it. Nobody joins.
The services' stores, `wifimgr`'s hotspot configuration (`/Data/mnt-wt/wifi/defaultData`) and
its node folder are the firmware update's, as on a unit: the update installs every
application's resource table and default data.

## Open

- **The chip's UART**: the Wave 2's `/dev/ttymxc1` doesn't exist in the emulator; `ldattach`
  fails on it and the power-up goes on (the emulated chip needs no second host interface). The
  display serializer's `/dev/ttymxc4` is omitted for the same reason ([lvds.md](lvds.md)).
- **Wi-Fi configuration layers**: the real driver passes the SME the MIB files of the Wi-Fi
  subsystem's configuration layers that the Hydra driver cached (`MibFileFetchInd`); the
  emulated chip has none cached and confirms the fetch empty, so the SME keeps its defaults.
- **Wi-Fi data path**: frames sent on the interfaces go nowhere and none arrive; the link's
  reserved kinds are where a bridge to the host's network would plug in.
- **Bluetooth address**: the firmware writes one into the subsystem's configuration layer, which
  the real chip reads through the driver's file server; the emulated chip takes the hardware
  info's instead.
- **Audio**: the chip's audio subsystem (calls, music streaming) is not modelled.
