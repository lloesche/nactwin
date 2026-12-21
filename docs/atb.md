# Telematics box (ATB)

The telematics box ("ATB", "BTA" in PSA's documents) is a unit of its own in the car, with its own
modem and SIM. It places the emergency call (eCall) and the assistance call that the buttons in
the roof ask for (they are wired to the box, not to the head unit), and it is the head unit's
mobile data connection. The head unit only shows what the box tells it. A car may have no box;
the C4 Grand Picasso this project models has one (SOS and assistance buttons in the roof panel).

Everything below is from firmware 21.08.90.52 (the root filesystem, its registry of persistence
keys, and the disassembly of the programs named), checked against the emulated unit where noted.

## How the head unit sees the box

### Identity

The box attaches by USB as a network device. The head unit recognises it by the USB product
string and product id; the vendor id is never compared:

| Variant | Product string | Product id |
|---|---|---|
| ATB2 EU | `PSA PEUGEOT CITROEN` | `0201` |
| ATB3 EU, ATB3 RUS | `PSA PEUGEOT CITROEN` | `0102`, `0103` |
| ATB2 CN | `ATB2 Composite Gadget` | `ffff` |

Two places check it. The udev rule `80-ATB-COND-START.rules` matches a USB network interface by
`ATTRS{product}` and `ATTRS{idProduct}`, creates `/run/user/atb/atb_conditional_start` and starts
the box's pop-up application (`ovip-sys-conn-tbmmanager-app`, conditioned on that file); the CN
variant also starts `atb_up.sh`, which configures the link statically. The telematics box manager
(`TelematicBoxManagerSvc`, unit `ovip-core-conn-tbm`) has a udev listener thread that compares
udev's `ID_MODEL` and `ID_MODEL_ID` (the product string with underscores for spaces, and the
product id) with values from persistence (`ERG_OVIP_ATB2_EU_I_PRODUCT_VALUE`, …), defaulting to
the table above when persistence has none. The firmware's registry gives the box's vendor id as `114f` (`ERG_OVIP_TBM_VENDOR_ID_VALUE`), a
Wavecom/Sierra Wireless id; the real ATB2 EU announces manufacturer `SIERRA WIRELESS` and product
`PSA PEUGEOT CITROEN`, though the firmware checks only the product string and product id.

The head unit powers port 3 for the box when the kernel sets up the [USB hub](usb.md).
The emulated hub's feature controller exposes the interface class, subclass and protocol
(`ff/ff/ff`) that the [USB supervision driver](conti-devices.md#the-usb-supervision) matches.
The pop-up starts without waiting for the compositor and can fail if the Wayland socket is absent.
The unit's own recovery service restarts it, and the emulator preserves this behaviour.

Linux names a CDC Ethernet interface `usb0` (rather than `eth<n>`) when its MAC address is locally
administered; the firmware expects `usb0` (connman ignores `eth0` and `eth1`, and the connection
manager's fallback route names `usb0`).

### Link

The head unit is `192.168.193.2/24`, the box `192.168.193.1`, its gateway (the firmware's firewall
rules allow MQTT on port 1883 to both `192.168.193.2` and the legacy `172.31.254.254` address). On
the EU variants connman configures `usb0` by DHCP from the box; the connection manager makes the
box's connman service the default gateway when the box is present, finding the service by the
interface's MAC address, which it gets from the box manager.

### MQTT

The head unit runs the broker (mosquitto 1.2, MQTT 3.1, anonymous, port 1883); the box manager
connects to it at `localhost` and the box from `192.168.193.1` as client id `client-id` (clean
session, 30 s keep-alive). The topics, and how the box manager reads them:

| Topic | From | Payload |
|---|---|---|
| `atb/location` | box | XML `<xs:schema>` document carrying `<location>$GPRMC,…</location>` at ~1 Hz |
| `atb/telco/status` | box | XML `<xs:schema>` document carrying `<registration>`, `<data_chan_avail>`, `<access_type>` (`GPRS`, `EDGE`, `UMTS`, `HSPA`, `HSPA_PLUS`), `<data_chan_speed>` (floating point), `<voice_chan_avail>`, `<signal_strength>`, `<con_mode>` |
| `atb/state` | box | a decimal number (`strtol`): 0 means available, anything else busy. The manager's busy status is `value == 0` mapped to `ATB_BUSY_STATUS_AVAILABLE` |
| `atb/hmi_req` | box | a pop-up request (XML, below), passed on to the pop-up application |
| `atb/btel_sms` | box | an SMS to show |
| `btel/telco/con_req` | head unit | one byte: 1 to open the data channel (`connectToNetwork`), 0 to close it (`disconnectFromNetwork`); a binary or an ASCII digit depending on the box variant |
| `btel/hmi_ack` | head unit | the pop-up's fate (XML, below) |

In the car, the box publishes `atb/telco/status` followed by `atb/state` roughly twice a second,
prepending `atb/location` on every second cycle (~1 Hz), while the box manager replies with
`btel/telco/con_req 1` at the same cadence. The manager starts a timer at the box's first message
and counts the messages that keep coming ("4 periodic messages received"); when they stop it
reports the box absent and raises a diagnostic trouble code.

The manager needs both registration and channel availability to report a usable connection.
The connection screen maps signal strengths of 1–25, 26–50,
51–75 and 76–100 to one through four bars respectively. Other values give zero bars.

### Provisioning and connected services

The manager reads USB product identifiers and broker timers from persistence. Its MQTT topics
and D-Bus interface expose no SIM activation, service subscription or provisioning exchange.
The navigation software asks a separate D-Bus interface (`com.tomtom.connectedservice.Status`,
`GetStatusConnection`) for connected service status. A registered box with an open data channel
therefore says nothing about a particular service's entitlement or reachability.

### Pop-ups and calls

The box's pop-ups are generic: the head unit's pop-up application (`TelematicBoxManagerApplication`
with `libTelematicBoxManagerAL`) shows whatever the box sends, in three forms, the alert
(`CONNECT_0073`, text and a close button), the question (`CONNECT_0074`, two buttons) and the list
(`CONNECT_0075`). A request reads:

```xml
<?xml version="1.0" encoding="UTF-8"?>
<HmiRequest>
  <Type>Alert</Type>            <!-- Alert, Question or List -->
  <Id>1</Id>                    <!-- 1 to 100 -->
  <Order>New</Order>            <!-- New, Update or Delete -->
  <HmiContent>…</HmiContent>
</HmiRequest>
```

An alert's content is a set of labelled fields, each its own element: `ATBev_1000_Label_` followed
by `NatureOfCall`, `ContentInformation`, `AdviceSituation`, `AddInformation`, `OperatorName`,
`TypeOfEcall`, `RestrictionUse`, `CallEstablishedStatus` and `StartEndCall`: the vocabulary of an
emergency or assistance call. A question has `Question`, `ButtonFirst` and `ButtonSecond` (with
ids), a list `ListItem`s. The head unit answers on `btel/hmi_ack` with an `HmiResponse` naming
the pop-up's `Type` and `Id` and its `PopupStatus` (`DISPLAYED`, `FOCUSDISPLAYED`, `UPDATED`,
`DELAYED`, `TIMEOUT`, `END`, or an error), with the button or list item chosen.

So a call is the box's: a press of SOS or assistance makes the box busy (`atb/state` non-zero,
which also keeps the head unit's data off the box), and its progress is shown through alert
pop-ups, updated as the call proceeds and deleted when it ends. The firmware has no message for
the buttons themselves, and no third kind of call.

## In the emulator

The box is a host-side program ([`nac-atb`](../crates/nac-atb)), run by the machine
([`nac-emu`](../crates/nac-emu/src/atb.rs)) where the car has one. It reaches the emulated unit
through QEMU, on three loopback ports QEMU serves; it connects once QEMU answers on QMP, as a
client on the USB redirection before QEMU has finished starting makes it crash:

| Link | QEMU | The box |
|---|---|---|
| USB | `usb-redir` on the machine's xHCI controller ([USB](emulator.md#usb)), a chardev socket | the device at the far end of the USB redirection protocol (`nac-link::usbredir`): a CDC Ethernet (ECM) function with the ATB2 EU's identity (`114f:0201`, `SIERRA WIRELESS` / `PSA PEUGEOT CITROEN`), high speed ([`device`](../crates/nac-atb/src/device.rs)) |
| network | a `stream` netdev, joined by a hub to a user-mode network (slirp) set up as the box's side: `192.168.193.0/24`, the box `.1`, DHCP handing out `.2`, DNS at `.254` | frames between the USB function and the network, through its gate ([`network`](../crates/nac-atb/src/network.rs)) |
| MQTT | a port the user-mode network forwards to `192.168.193.2:1883` | an MQTT 3.1 client ([`mqtt`](../crates/nac-atb/src/mqtt.rs)) connecting as `client-id` with a 30 s keep-alive from the box's own address, as in the car |
| SSH | optional forward on `atb-net` to port 22 on the head unit (`192.168.193.2:22`, off by default at start; started/stopped at runtime via QMP `hostfwd_add`/`hostfwd_remove` in `nactwin`, or from startup via `nac-boot --ssh-port`/`--ssh-lan`; binds `127.0.0.1` unless LAN exposure is enabled) | established TCP replies from port 22 pass the box's gate; guest-initiated connections remain refused |

Because the box's network link uses a QEMU hub between two host-side backends with no guest PCI
NIC (the machine always passes `-nic none`), QEMU emits a harmless `hub 0 with no nics` warning at
startup when the box is present.

The user-mode network is the box's mobile network: the host's internet. It also answers a few
services on the link itself, and hands any other connection to an address in its subnet
(the box's included) to the host's loopback interface, where the emulator's control ports and
whatever else runs on the PC listen. So the box classifies every frame the head unit sends
([`Gate`](../crates/nac-atb/src/network.rs)):

| Traffic | Passes |
|---|---|
| ARP; DHCP (to the broadcast address or the box); DNS to the DNS address, port 53; ping to the box; the head unit's side of the forwarded MQTT (port 1883) and SSH (port 22) connections (never a new connection) | always |
| anything else into the link's subnet; private, shared (`100.64/10`), loopback, link-local, broadcast, multicast and reserved addresses, so no LAN around the PC and not the PC itself; other protocols, VLAN-tagged and IPv6 frames | never |
| everything else: public addresses, the internet | while the head unit has the data channel open and no call is in progress |

The user-mode network requires distinct host, DHCP, and DNS addresses, so DNS is at `.254` rather
than at the box's `.1`. The machine has no other network: the unit's Ethernet isn't connected in
the car, and the emulator gives it none.

The box's behaviour ([`telematics`](../crates/nac-atb/src/telematics.rs)) models the real box's
registered GPRS modem (`signal_strength` 14, `data_chan_speed` 13.672 kbit/s, `voice_chan_avail` 1,
`con_mode` 1): every 500 ms it publishes `atb/telco/status` (wrapped in `<xs:schema>`) followed by
`atb/state`, prepending `atb/location` (an `<xs:schema>`-wrapped `$GPRMC` sentence with a valid
`A`/`A` fix generated from the emulated GPS location and host UTC clock) on every second tick
(1 Hz). It follows the head unit's data-channel requests and places the calls its buttons ask for.
It answers a data-channel request immediately only when it changes something; an unchanged request
is answered by the next periodic status. The box ignores a malformed request and leaves the
channel as it was. Data requires registration, an open request and no active call.

A call is simulated: holding SOS or assistance for 2 s starts the call live while still held
(releasing sooner cancels). A pop-up says the call is being connected, a few seconds later that it
is established, and it ends when its button is pressed again (or after 90 s); the texts say that no
call is placed. A call continues during broker outages. When the broker returns, the box clears
any alert it sent for a call that ended while disconnected, then shows the current stage of
any call still in progress. No call leaves the PC.

What the box does is logged to `atb.log` in the machine's run folder: USB attach and detach,
broker sessions, changes of the data channel, calls, the head unit's answers to pop-ups.

### In the apps

- `nac-boot --atb absent` starts a car without a box (default: present). Without a box, the head
  unit has no external IP link and forwarded SSH is unavailable.
- `nactwin --no-atb` likewise (disabling SSH forwarding and greying out **Expose SSH on LAN** /
  **Start SSH forwarding** in the sidebar);
  with the box, the cockpit shows its overhead roof panel above the
  cluster (`overhead.json`), with the assistance button on the left and the red SOS button on the
  right; both caps press inward and go to the box, with backlights and the recessed SOS indicator
  lit while ignition is on.

### Verified on the emulator

- The box enumerates on the xHCI controller (`114f:0201`, manufacturer `SIERRA WIRELESS`, product
  `PSA PEUGEOT CITROEN`); `cdc_ether` binds it as `usb0` with the box's MAC.
- The firmware's udev rule accepts it (`/run/user/atb/atb_conditional_start` appears).
- connman configures `usb0` by DHCP: `192.168.193.2/24`, default route via `192.168.193.1`.
- The box connects from `192.168.193.1` to the head unit's broker as `client-id` (clean session,
  30 s keep-alive), publishes `<xs:schema>`-wrapped `atb/telco/status` (`GPRS`, `13.672`, signal
  `14`, `voice_chan_avail`, `con_mode`) followed by `atb/state 0` at 2 Hz and `atb/location`
  (`$GPRMC` `A`/`A` from the emulated GPS fix) at 1 Hz, and the box manager opens the data channel
  with `btel/telco/con_req 1` at the same ~2 Hz cadence without a reply storm.
- DHCP and the MQTT session pass the gate; the session holds while the gate refuses everything
  else into the subnet.
- With the USB controller present the USB manager (`usbmgr`) no longer has its loop of failures,
  and is no longer masked.

### Open questions

- The real box's USB function (ECM is assumed; NCM or RNDIS would work as well for the head
  unit) and its own MAC addresses.
- Whether the box's `signal_strength` (`13`–`14` in the car) reaches the connection screen
  without scaling.
- The exact texts and field use of the real box's call pop-ups.
