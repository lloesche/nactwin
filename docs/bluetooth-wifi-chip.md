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
  with the transport's usual channels: BCCMD (2), HQ (3), HCI commands and events (5), ACL (6),
  SCO (7);
- on top, Synergy bootstraps the core with BCCMD, drives Bluetooth with HCI, and controls the
  audio subsystem's DSP manager (DSPM) with ACCMD over HCI vendor-specific commands and events.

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
| the bus | SDIO and the UART | the chip link `nac_csr_link.ko` (ours, loaded at boot and never unloaded) and [`nac-csrd`](../guest/crates/nac-csrd) (`nac-emu-csr.service`): the link's device `/dev/nac-csr-link` gives the functions' frames one per read and takes the chip's one per write, checking each (a kind the chip sends, its length); `nac_csr_link.ko` also provides the persistent SDIO host rescan `/sys/devices/platform/sdhci-esdhc-imx.0/scan` (which finds nothing new) and the chip's UART `/dev/ttymxc1` (a sink tty that accepts `load_hydra_extra.sh`'s `ldattach` at 2 Mbit/s 8E1 and `uart.ko`'s line discipline 19, and stays registered across Hydra driver unloads during power-down recovery); the daemon joins the link to the virtio serial port `nac-csr`, whole frames at a time, dropping the functions' frames while no host is connected |
| reset and ready lines | GPIOs | `nac-csrd` holds the chip's end ([GPIOs](gpio.md)): the ready line follows the reset line, the chip being up as soon as it is out of reset |
| `uart.ko` | the UART host interface, line discipline 19 | line discipline 19, which takes the line and drops what arrives |
| `btrecovery.ko` | pulses the chip's supply | `/sys/devices/btrecovery/value`, kept: the emulated chip is always ready |
| `oska`, `csr_sdio_mmc`, `hydra_sdio`, `hydra_proxy` | the rest of the driver | modules that load (with the parameters the scripts pass) and unload |
| `modprobe tun` | loads `tun.ko` | `tun` is built into the kernel; the module index made with it lets `modprobe` find it |
| `unifi_sdio.ko` | the Wi-Fi driver | `/dev/unifi0` and `/dev/unifiudi0`, relayed like the packet tap: their opens, writes and closes go to the chip, the chip's reads come back one per read; their ioctls, the interfaces' wireless extensions and reads of `/proc/driver/unifi0` are calls the chip answers (a status and bytes); the network interfaces are registered and unregistered as the chip says (`unifi0` starts with carrier off until associated), Ethernet frames travel both ways (`NAC_CSR_WIFI_TRANSMIT`/`RECEIVE`) and carrier/WEXT events arrive via `NAC_CSR_WIFI_EVENT`. Calls wait for the chip briefly (wireless extensions half a second: the kernel holds its network lock meanwhile) and fail when it has gone |
| Wi-Fi | UniFi on SDIO | [`wifi`](../crates/nac-csr/src/wifi): the driver's router (the SME's primitives), its ioctls, wireless extensions, proc file, HIP/MIB chip state, and a single optional virtual 2.4 GHz access point (`station.rs`, `wpa.rs`) bridged to QEMU's loopback-only slirp network on `192.168.194.0/24` |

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
logic, its router, WEXT scan/association state, WPA2-PSK 4-way handshake and UniFi state live in
[`nac-csr`'s `wifi`](../crates/nac-csr/src/wifi), pure logic tested on the host. The frames share
the chip link (kinds 16–27, [`link.rs`](../crates/nac-csr/src/link.rs)): `NAC_CSR_WIFI_TRANSMIT`
(25) and `NAC_CSR_WIFI_RECEIVE` (26) carry `unifi0` Ethernet frames, and `NAC_CSR_WIFI_EVENT` (27)
delivers carrier changes (`netif_carrier_on`/`off`) and pointer-free rtnetlink wireless events
(`SIOCGIWSCAN`, `SIOCGIWAP`). The interfaces have wireless extensions: the kernel gets them from
`nac-wext.patch`, which lets a driver outside the kernel tree select them.

By default the virtual air is empty (matching a car parked out of Wi-Fi range): the chip comes up
as the SME asks, reporting the Wi-Fi subsystem's ROM build (`0x666C`) and patch (`0x2C39`), keeps
the MIB it is given and answers what the firmware's ROM would for the variables the SME reads at
start (`chip.rs`), adds and removes virtual interfaces and confirms MLME requests; scans find
nobody and `unifi0` stays `NO-CARRIER`.

When the user enables the single virtual Wi-Fi network in the `nactwin` sidebar (persisted in
`settings.json`, SSID `"nactwin"` by default, either Open or WPA2-PSK):

- **Scanning & association:** `SIOCGIWRANGE` advertises 2.4 GHz channels 1–13 and WPA/WPA2
  TKIP/CCMP capabilities (without hardware 4-way offload so `wpa_supplicant` runs the real 4-way
  handshake). `SIOCSIWSCAN` emits `SIOCGIWSCAN`, and `SIOCGIWSCAN` encodes the virtual AP in exact
  32-bit ARM `struct iw_event` layout (with a 22-byte RSN IE when WPA2 is selected).
- **WPA2-PSK 4-way handshake (`wpa.rs`):** After `SIOCSIWESSID`/`SIOCSIWAP` association, the host
  runs a real IEEE 802.11i 4-way handshake (`PBKDF2-HMAC-SHA1`, `PRF-384`, `HMAC-SHA1-128`, RFC
  3394 AES-128 Key Wrap) over `unifi0` EAPOL (`0x888E`). A wrong passphrase fails M2/4 MIC
  verification and tears down the association just as a real AP does; only EAPOL frames pass until
  the handshake completes and opens the controlled port.
- **Data plane:** Authorized `unifi0` Ethernet frames are bridged over a dedicated loopback-only
  (`127.0.0.1`) QEMU `stream` + `user` (slirp) hub (`hubid=1`, `192.168.194.0/24`, gateway
  `192.168.194.1`, DHCP start `192.168.194.2`, DNS `192.168.194.3`, IPv6 off, zero wildcard binds),
  disjoint from both the ATB (`192.168.193.0/24`) and the car's `unifi1` hotspot (`172.31.254.0/24`).
  Outgoing frames pass the shared slirp traffic gate (`nac_link::gate::Policy`, also used by the
  telematics box): ARP, DHCP, DNS, gateway ping and public internet traffic pass, while private
  LANs, link-local ranges and host loopback ports (including `192.168.194.1`) are refused.
- **Live dropout:** Turning the sidebar toggle off (or changing SSID/security/passphrase) while
  associated immediately closes the controlled port, drops carrier (`netif_carrier_off`), and emits
  a zero-BSSID `SIOCGIWAP` event so `wpa_supplicant`, `connmand` and `ConnectionManager` observe
  network loss immediately.

What the firmware does with it, from a booted unit: `csr_powerup` powers the chip up and loads the
whole driver; once the connectivity manager enables the Wi-Fi, `wifimgr` starts the SME, which
takes the chip on and adds `unifi0` (the station) and `unifi1` (the P2P device), and scans. When
the hotspot is enabled (D-Bus `ApEnable`), `wifimgr` starts `hostapd` (CSR's, which talks to the
SME's shim socket `/var/run/wpa_supplicant/csrap`) and has the BSS started on `unifi1`
(`172.31.254.1/24` with `dnsmasq` DHCP); no emulated passenger client joins the hotspot yet.
The services' stores, `wifimgr`'s hotspot configuration (`/Data/mnt-wt/wifi/defaultData`) and
its node folder are the firmware update's, as on a unit: the update installs every
application's resource table and default data.

## The emulated audio control plane (ACCMD)

The chip's audio subsystem (Kalimba / DSPM) is controlled over the existing Bluetooth BCSP link
([`accmd.rs`](../crates/nac-csr/src/accmd.rs)); `btsvc_main_9300` does not open a separate Hydra
service for it.

1. **Relay enable:** At startup `btsvc_main_9300` sends `BCCMD SETREQ` for varid `0x487E`
   (`ACCMD_RELAY_ENABLE`, payload `[1]` to enable or `[0]` to disable) on BCSP channel 2. The
   chip replies with `GETRESP` (`status = 0`) on channel 2 and sends a chip-initiated HQ
   indication (`GETREQ`, varid `0x0804`, payload `[ready]`) on BCSP channel 3. The host answers
   the HQ indication on channel 3 (accepted silently) and then considers the audio control path
   active.
2. **ACCMD framing:** Requests travel on BCSP channel 5 as HCI vendor-specific commands (`0xFC00`)
   whose first parameter byte carries vendor channel 21 and fragment flags (`0x40 | 21` first,
   `21` middle, `0x80 | 21` last, or `0xC0 | 21` for a single-fragment message), followed by
   three little-endian 16-bit header words (`opid`, `payload_len_bytes`, `seq_no`) and 16-bit
   argument words. Fragments are reassembled until the last fragment arrives; no HCI Command
   Complete is sent, and every complete message receives exactly one HCI Vendor-Specific Event
   (`0xFF`) carrying `0xC0 | 21`, response `opid`, `payload_len_bytes`, echoed `seq_no`, `status`
   (`0` for OK, `1` for failed), and any result words. A malformed complete message is answered
   with `0x4003 [1]`. The service also understands a chip-initiated indication (`0x0010`, an
   unsolicited message from an operator), which our emulator never sends.
3. **Handles and state:** Stream source IDs carry bit `0x2000`, stream sink IDs carry `0xA000`,
   and operator IDs are `0x4000 | (slot << 6)` so the service's operator-terminal arithmetic
   (`opid + terminal + 0x2000` for outputs, `+ 0xA000` for inputs) stays disjoint from stream
   endpoints. Open handles are tracked until closed or reset; any request naming a closed or
   unknown handle fails with `status = 1`.
4. **Control plane only:** No audio samples pass through the emulated chip. For CarPlay voice
   (Siri / calls), the actual audio travels over the i.MX6's ALSA and `synchroloop` paths once
   the chip confirms the PCM interface clock. Streams that would carry audio through the chip
   itself (Bluetooth music streaming, Bluetooth HFP calls) are accepted on the control plane but
   carry no audio; each `STREAM_CONNECT` is logged to `csr.log` with a note that it carries no
   audio.

Operations supported by `btsvc_main_9300`'s DSPM layer (source of truth: the service's request
builders and response parsers):

| Request (`opid`) | Request words | Reply (`opid`, words) | Used by |
|---|---|---|---|
| `0x0001` `STREAM_GET_SOURCE` | `[type, instance, channel]` | `0x4001 [status, cpid]` | Opening an audio source endpoint (e.g. PCM for CarPlay voice, SCO/L2CAP for BT audio) |
| `0x0002` `STREAM_GET_SINK` | `[type, instance, channel]` | `0x4002 [status, cpid]` | Opening an audio sink endpoint |
| `0x0003` `STREAM_CLOSE_SOURCE` | `[cpid]` | `0x4003 [status]` | Closing a source endpoint (`cpid & 0xA000 == 0x2000`) |
| `0x0004` `STREAM_CLOSE_SINK` | `[cpid]` | `0x4003 [status]` | Closing a sink endpoint (`cpid & 0xA000 == 0xA000`) |
| `0x0005` `STREAM_CONFIGURE` | `[cpid, key, val_lo, val_hi]` | `0x4003 [status]` | Configuring endpoint parameters (sample rate, master clock, slot format) |
| `0x0006` `STREAM_SYNC` | `[cpid1, cpid2]` | `0x4003 [status]` | Synchronising two endpoints (`cpid2 = 0` unsynchronises) |
| `0x0007` `STREAM_CONNECT` | `[src_id, dst_id]` | `0x4004 [status, cid]` | Connecting a source (or operator output terminal) to a sink (or operator input terminal) |
| `0x0008` `STREAM_DISCONNECT` | `[cid]` | `0x4003 [status]` | Disconnecting an active stream connection |
| `0x000A` `OPERATOR_CREATE` | `[capability_id]` | `0x4006 [status, opid]` | Creating a DSP operator (called at startup with capability `0`) |
| `0x000B` `OPERATOR_DESTROY` | `[count, opid_1, …]` | `0x4007 [status]` | Destroying one or more operators |
| `0x000C` `OPERATOR_MESSAGE` | `[opid, msg_words…]` | `0x4008 [status, skipped_word, response_words…]` (a bare `[status]` is safe; the emulator returns `[0]`) | Sending a control message to an operator |
| `0x000D` `OPERATOR_START` | `[count, opid_1, …]` | `0x4009 [status]` | Starting one or more operators |
| `0x000E` `OPERATOR_STOP` | `[count, opid_1, …]` | `0x400A [status]` | Stopping one or more operators |
| `0x000F` `OPERATOR_RESET` | `[count, opid_1, …]` | `0x400B [status]` | Resetting one or more operators |

## Open

- **Wi-Fi configuration layers**: the real driver passes the SME the MIB files of the Wi-Fi
  subsystem's configuration layers that the Hydra driver cached (`MibFileFetchInd`); the
  emulated chip has none cached and confirms the fetch empty, so the SME keeps its defaults.
- **Hotspot (`unifi1`) client**: `hostapd` and `dnsmasq` start on `unifi1` (`172.31.254.1/24`),
  but no virtual passenger client joins it yet.
- **Bluetooth address**: the firmware writes one into the subsystem's configuration layer, which
  the real chip reads through the driver's file server; the emulated chip takes the hardware
  info's instead.
- **Audio data plane**: the audio subsystem's control plane (ACCMD) is emulated so CarPlay voice
  (Siri / calls) opens the microphone and `synchroloop` paths, but no audio samples pass through
  the chip itself (Bluetooth music streaming and Bluetooth calls carry no sound).
