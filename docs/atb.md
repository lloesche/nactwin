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
the table above when persistence has none. The firmware's registry gives the box's vendor id as
`114f` (`ERG_OVIP_TBM_VENDOR_ID_VALUE`), a Wavecom/Sierra Wireless id, which nothing checks.

The head unit powers port 3 for the box when the kernel sets up the [USB hub](usb.md).
The emulated hub's feature controller exposes the interface class, subclass and protocol
(`ff/ff/ff`) that the [USB supervision driver](conti-devices.md#the-usb-supervision) matches.
The pop-up starts without waiting for the compositor and can fail if the Wayland socket is absent.
The unit's own recovery service restarts it, and the emulator preserves this behaviour.

Linux names a CDC Ethernet interface `usb0` (rather than `eth<n>`) when its MAC address is locally
administered; the firmware expects `usb0` (connman ignores `eth0` and `eth1`, and the connection
manager's fallback route names `usb0`).

### Link

The head unit is `172.31.254.254/24`, the box `172.31.254.253`, its gateway. On the EU variants
connman configures `usb0` by DHCP from the box; the connection manager makes the box's connman
service the default gateway when the box is present, finding the service by the interface's MAC
address, which it gets from the box manager.

### MQTT

The head unit runs the broker (mosquitto 1.2, MQTT 3.1, anonymous, port 1883); the box manager
connects to it at `localhost` and the box from its side of the link. The topics, and how the box
manager reads them:

| Topic | From | Payload |
|---|---|---|
| `atb/state` | box | a decimal number (`strtol`): 0 means available, anything else busy. The manager's busy status is `value == 0` mapped to `ATB_BUSY_STATUS_AVAILABLE` |
| `atb/telco/status` | box | tagged values found by `indexOf`: `<registration>` and `<data_chan_avail>` (integers), `<access_type>` (a name: `GPRS`, `EDGE`, `UMTS`, `HSPA`, `HSPA_PLUS`), `<data_chan_speed>` (floating point), `<signal_strength>` (integer) |
| `atb/hmi_req` | box | a pop-up request (XML, below), passed on to the pop-up application |
| `atb/btel_sms` | box | an SMS to show |
| `btel/telco/con_req` | head unit | one byte: 1 to open the data channel (`connectToNetwork`), 0 to close it (`disconnectFromNetwork`); a binary or an ASCII digit depending on the box variant |
| `btel/hmi_ack` | head unit | the pop-up's fate (XML, below) |

The manager starts a timer at the box's first message and counts the messages that keep coming
("4 periodic messages received"); when they stop it reports the box absent and raises a
diagnostic trouble code. The box therefore repeats its state and status every few seconds.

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
| USB | `usb-redir` on the machine's xHCI controller ([USB](emulator.md#usb)), a chardev socket | the device at the far end of the USB redirection protocol ([`usbredir`](../crates/nac-atb/src/usbredir.rs)): a CDC Ethernet (ECM) function with the ATB2 EU's identity, high speed ([`device`](../crates/nac-atb/src/device.rs)) |
| network | a `stream` netdev, joined by a hub to a user-mode network (slirp) set up as the box's side: `172.31.254.0/24`, the box `.253`, DHCP handing out `.254`, DNS at `.252` | frames between the USB function and the network, through its gate ([`network`](../crates/nac-atb/src/network.rs)) |
| MQTT | a port the user-mode network forwards to `172.31.254.254:1883` | an MQTT 3.1 client ([`mqtt`](../crates/nac-atb/src/mqtt.rs)) whose connection arrives from the box's own address, as in the car |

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
| ARP; DHCP (to the broadcast address or the box); DNS to the DNS address, port 53; ping to the box; the head unit's side of the MQTT connection the box opened (from port 1883, never a new connection) | always |
| anything else into the link's subnet; private, shared (`100.64/10`), loopback, link-local, broadcast, multicast and reserved addresses, so no LAN around the PC and not the PC itself; other protocols, VLAN-tagged and IPv6 frames | never |
| everything else: public addresses, the internet | while the head unit has the data channel open and no call is in progress |

The user-mode network keeps its own address for itself, so DNS is at `.252` rather than at the
box's `.253`. The machine has no other network: the unit's Ethernet isn't connected in the car,
and the emulator gives it none.

The box's behaviour ([`telematics`](../crates/nac-atb/src/telematics.rs)) is a registered 3G
(HSPA) modem with good reception: it publishes its state and network status every 5 s, follows
the head unit's data-channel requests, and places the calls its buttons ask for. It answers a
data-channel request only when it changes something, at once with its status; a request that
changes nothing is answered by the next periodic status. The box ignores a malformed request
and leaves the channel as it was. Data requires registration, an open request and no active call.

A call is simulated. A pop-up says the call is being connected, a few seconds later that it is
established, and it ends when its button is pressed again (or after 90 s); the texts say that no
call is placed. A call continues during broker outages. When the broker returns, the box clears
any alert it sent for a call that ended while disconnected, then shows the current stage of
any call still in progress. No call leaves the PC.

What the box does is logged to `atb.log` in the machine's run folder: USB attach and detach,
broker sessions, changes of the data channel, calls, the head unit's answers to pop-ups.

### In the apps

- `nac-boot --atb absent` starts a car without a box (default: present).
- `nactwin --no-atb` likewise; with the box, the cockpit shows its overhead roof panel above the
  cluster (`overhead.json`), with the assistance button on the left and the red SOS button on the
  right; both caps press inward and go to the box, with backlights and the recessed SOS indicator
  lit while ignition is on.

### Verified on the emulator

- The box enumerates on the xHCI controller; `cdc_ether` binds it as `usb0` with the box's MAC.
- The firmware's udev rule accepts it (`/run/user/atb/atb_conditional_start` appears).
- connman configures `usb0` by DHCP: `172.31.254.254/24`, default route via `172.31.254.253`.
- The box connects to the head unit's broker over the link, and the box manager publishes
  `btel/telco/con_req` to it.
- DHCP and the MQTT session pass the gate; the session holds while the gate refuses everything
  else into the subnet.
- With the USB controller present the USB manager (`usbmgr`) no longer has its loop of failures,
  and is no longer masked.

### Open questions

- The real box's USB function (ECM is assumed; NCM or RNDIS would work as well for the head
  unit) and its own MAC addresses.
- The units of `data_chan_speed` (kbit/s assumed) and whether the box's signal strength reaches
  the connection screen without scaling.
- The exact texts and field use of the real box's call pop-ups.
- Whether the box manager's stream of `btel/telco/con_req 0` (close) requests, many a second
  when every request was answered with the box's full status, stops now that unchanged requests
  go unanswered: not yet observed (the box manager hasn't yet run long enough on the emulated
  unit under its CPU load).
