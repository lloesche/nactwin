# Vehicle controller (VUC)

The VUC is a microcontroller on the head unit's main board, between the car's CAN bus and Linux
(see [hardware.md](hardware.md)). It tells the firmware what the vehicle does — ignition, keys,
signals — and switches the unit's power. The firmware reaches it over SPI through Continental's
`ntw.ko`, which presents one character device per channel, `/dev/vuc_<channel>`.

## The link and its channels

`ntw.ko` runs one link to the VUC (Continental's RTP protocol over SPI) and multiplexes logical
channels over it. Each channel is a character device: a read returns one frame, a write sends
one, at most 1019 bytes (2052 on the spy channel). Byte 0 of every frame names the channel in its
low six bits; frames from the VUC carry the bare channel number, frames the firmware writes set
bit 6 (`0x40 | channel`; the lifecycle manager writes `0xc0 | channel`). Byte 1 is the message
type, the rest its parameters. The driver routes what the firmware writes by byte 0, not by the
device: the software loader reports a fault code on the diagnosis channel through `/dev/vuc_swl`.

The driver's devices are group `stdOVIP`, mode 0660 (the firmware's udev rules): most of their
users run as `stdOVIPuser`. It also registers a bus `vuc` whose driver `vuc_rtp` tells, in its
attribute `sync_state`, whether the link is synchronised (`1`).

From the root filesystem of firmware 21.08.90.52 (strings and disassembly of the users):

| Device | Channel | Used by | What it carries |
|---|---|---|---|
| `vuc_sys` | 0x01 | NodeStateManager (`libNodeStateMachine.so`) | the lifecycle, see below |
| `vuc_can` | 0x02 | the sensor framework's `libCanPlugIn.so` | the vehicle's CAN frames |
| `vuc_key` | 0x05 | the HMI master (`libHMIMasterLib`'s `CommandReader`) | panel and steering-wheel keys, rotary encoders |
| `vuc_key2` | 0x05 | AudioSystemAdapter | the same key frames (volume, mute, standby) |
| `vuc_tra` | 0x07 | the SEM daemon (`sem_dm_server`) | the VUC's trace and error memory |
| `vuc_swl` | 0x09 | MotherboardLoader | software loading of the VUC |
| `vuc_engsnd` | 0x0b | SoundGenerator | engine sound on/off |
| `vuc_dia` | 0x10 | `diagMgrProcess`; `lvds_ts.ko` (display faults) | diagnosis |
| `vuc_aud` | 0x21 | AudioSystemAdapter | parking-beep volume, mute state |
| `vuc_rad` | 0x22 | RadioApp | the power supplies' switching frequency |
| `vuc_dab` | 0x25 | the RTP router (`rtprouter.cfg`) | the DAB module's data, forwarded over UDP |
| `vuc_spy` | 0x26 | `rtp_tracer` (a debugging tool nothing starts) | the driver's trace of every link frame |
| `vuc_canspy` | 0x27 | the SEM daemon | the driver's copy of the CAN channel's traffic |
| `vuc_lvds` | 0x0f | `lvds_ts.ko` | the displays' back-channel |
| `rtp_error`, `rtp_trace` | — | the RTP router | the link's errors and statistics (the driver's own) |

`ntw.ko` registers further channels nothing in the root filesystem opens (`vuc_test`, `vuc_pers`,
`vuc_blu`, `vuc_err`, `vuc_sel`, `vuc_pro`, `vuc_dabserv`, `vuc_ecnr`, `vuc_key3`, `vuc_usbvbus`,
`vuc_amp`, `vuc_lcevent`) and a `vuc_sim` device.

### `vuc_sys`: the lifecycle

NodeStateManager opens `/dev/vuc_sys` read-write once, at its start, and never again. A thread
reads it in a loop, one frame per `read` of up to 251 bytes; it ignores frames shorter than three
bytes. The frames are listed in [`nac-vuc`'s `sys` module](../crates/nac-vuc/src/sys.rs); the
one that matters is the **application mode** (type 2) the VUC asks for:

| Mode | Code | The firmware |
|---|---|---|
| shutdown | 1 | stops its applications, runs its shutdown scripts (unmounting the writable filesystems), acknowledges with `c1 03 01` and waits for the power to go |
| user-on | 2 | runs fully: the session `ProductLcSession` becomes 32 (user on), the application framework starts the HMI applications (`APS_START`), the backlight goes on |
| visual-off | 3 | switches screens and sound off, applications keep running |
| software loading | `0x30` | update mode |

It acknowledges every mode it reaches with `c1 03 <mode>`. Without a mode the lifecycle stays at
its start (`ProductLcSession` 1), and the application framework tells every HMI application to
stop.

A unit asked to shut down before it is *fully operational* waits up to 70 s for that first.

NodeStateManager also reports the SoC's temperature to the VUC (`c1 0c <°C>`, every 30 s while
below 50 °C); it reads it from the i.MX thermal driver, not from the VUC (see
[thermal.md](thermal.md)). The emulated VUC takes the reports without an answer.

### `vuc_key`, `vuc_key2`: keys

The VUC reads the panel's keys and the steering wheel's (over CAN) and reports each event on the
key channel; the HMI master and the audio system adapter each read it through a device of their
own (both would take an input device `/dev/input/keys0` instead, which nothing in this firmware
creates; the audio adapter acts only on frames whose byte 0 is 5). Neither writes.

| Frame | Meaning |
|---|---|
| `05 01 <key> <press>` | a key: its HNet code (the firmware's `EHnetFlux`: 0x01 navigation, 0x03 media, 0x0c/0x0d the wheel's volume, 0x1b mute, 0x1d standby, 0x24 menu, … — all in [`nac_vuc::keys`](../crates/nac-vuc/src/keys.rs)) and the kind of press (`EPressType`: 0 press, 5 short, 6 long, 9 release, …) |
| `05 02 <rotary> <steps>` | a rotary encoder (0 the panel's volume knob, 1–3 the wheel's thumbwheels) turned by a signed number of steps, positive clockwise |
| `05 00 <4 bytes>` | the keyboard is ready (logged only) |

The VUC classifies presses; the firmware times nothing. The HMI ignores keys until its first
start-up is done, wakes a dark screen with any key, and passes each to the applications that
registered that key and press type; the audio adapter changes the volume on a press of the
wheel's volume keys and on the volume knob.

### `vuc_can`: the vehicle's CAN frames

The sensor framework's plug-in opens the device, then waits (polling every 200 ms) until
`sync_state` reads `1`. It then announces itself (`42 00 00 00 00 01`) and reads frames:

| Frame | Meaning |
|---|---|
| `02 01 <id: 2 bytes> <length> <data>` | a CAN frame from the bus (also types 0, 2, 5, 0x0d–0x80); 104 ids are known to the plug-in |
| `02 03 <time: 4 bytes> <id> <length> <data>` | the same with the VUC's timestamp |
| `02 0a <time: 4 bytes>` | the VUC's clock, to convert timestamps |
| `02 06`–`02 0c` | temperatures, supply voltage, USB and GNSS errors, the telecoded hardware information |
| type with bit 7 | a frame is missing from the bus: its sensors become absent |
| `42 <op> <id> <length> <data>` | (firmware) a frame for the bus; `42 0d` the plug-in stops |

The sensor framework decodes each frame as a big-endian 64-bit value (bit 0 the top bit of byte
0) into signals it keeps until they change; it expects no repetition. The ones the emulated VUC
sends:

| Id | Signals |
|---|---|
| 0x036 | the body controller: night (ETAT_JN, bit 26), brightness (LUMINOSITE, bits 28–31), life phase (PHASE_VIE, bits 37–39) |
| 0x0F6 | ignition (ETAT_PRINCIP_SEV, bits 3–4), coolant temperature (TEAU, 8–15), odometer (KM_TOTAL, 16–39, 0.1 km), outside temperature (T_EXT_FILT, 48–55), reverse gear (ETAT_MA, bit 56) |
| 0x0B6 | speed (VITV, bits 16–31, 0.01 km/h) |
| 0x128 | the cluster's lamps: lights, indicators, parking brake (FRPK, bit 30) |
| 0x260 | the body controller's units and language, availability at bit 0 and language at bits 1–5 |
| 0x2D7 | the instrument cluster's LVDS2 display mode (`NoVideo`, `FullScreen`, `PopUp`, `Window`) at bits 4–5 |
| 0x0E6 | the rear wheels' tick counters (dead reckoning) |
| 0x3F0 | engine speed, brake switch |

### Display language

The body controller (BSI) remembers the car's language. In the app, the language picker
beside Place saves it as `language` in `settings.json`. The default is `"german"`. The
head unit transmits language on 0x15B with the same bit layout. Even during startup it
can briefly assert availability. The car ignores these frames because its coding gives
the BSI sole control over language. Codes 0, 1 and 2 mean French, English and German.
The remaining supported codes are in [`Language`](../crates/nac-vuc/src/can.rs).

The head unit filters the BSI's choice against its calibrated list of languages. The
calibration and the presence of the translation files are separate. On a unit with an
empty list the UI falls back to English. A valid BSI change updates the live display
and the active user's language in the unit's own settings. The keyboard can follow the
display language. Temperature, distance and date format have their own settings.

On a production boot, the initramfs checks the vehicle calibration package against the checksum
on the persistent volume. A changed or missing checksum adds a calibration phase
before the firmware starts its regular persistence clients. The administrator processes
only the 27 language descriptors and eight coding keys for cluster LVDS2 video and
CAN navigation guidance. It adds missing configurable defaults before the window
manager and UI start. Existing choices and factory defaults remain intact.
Under heavy host load a client finishing
its startup work can cost one five-second notification timeout during this phase.
The firmware starts even if the install fails, leaving the next boot to retry. Once
the checksum matches, the firmware boots with its original target and no calibration
services.

The picker offers only translations with an exact match between the UI's locale names
and the installed files. That leaves out `ja-JA.qm`, `kr-KR.qm`, `fa-FA.qm` and `il-IL.qm`.
The Chinese translation matches simplified Chinese. The datastore has no match for
traditional Chinese. With the standard read-only coding the unit takes the language
from the car and hides the language entry in its own Settings menu.

### `vuc_aud`, `vuc_engsnd`, `vuc_rad`: requests the VUC confirms

| Channel | The firmware writes | The VUC answers |
|---|---|---|
| `vuc_aud` | `61 01 <level> 00 00 00`: the parking beep's volume | `21 02 <level>` |
| `vuc_aud` | `61 04 <unmuted>`: the mute state (at start and when it changes) | nothing |
| `vuc_engsnd` | `4b 01 <on> 00`: engine sound on or off | `0b 02 <on>`; the generator blocks reading until it comes |
| `vuc_rad` | `62 01 <setting> 00`: the power supplies' frequency for the AM station tuned | `22 02 <setting>` once switched |

The VUC also reports the beep generator's state (`21 03 <state>`) while the parking assistance
beeps.

### `vuc_dia`: diagnosis

The diagnosis manager announces itself (`50 00 00 00 00 00`) and then answers the diagnostic
requests the VUC forwards from the car's tester (`10 01 <request>`, or in segments `10 04`), with
`50 02 <response>` (segments `50 05`). It reports its fault codes' states (`50 03 <dtc> <state>`)
and, when asked (`10 07`), the head unit's vehicle coding (`50 08 <47 bytes>`); the display
driver reports the displays' faults (`50 06 <8 bytes>`). Without a tester the VUC sends nothing.

### `vuc_swl`: software loading

MotherboardLoader asks for the VUC's versions at its start (`49 1a 00`); the VUC answers
`09 1a 00 <loader: 4 bytes> <application: 4 bytes>`. Without an answer the loader retries for
minutes and its D-Bus calls for the version stall its watchdog. An update asks for the VUC's
state (`49 29 05`, answered `09 2a <state>`: 3 or 4 let it go on), then erases (`49 21`), writes
S-record blocks with a CRC (`49 23 …`, each acknowledged) and checks (`49 25`).

### `vuc_tra`, `vuc_canspy`: the error memory

The SEM daemon opens both devices once, before its main loop, and serves them with `select`.
On `vuc_tra` it starts a timestamp synchronisation (`47 03 01`, answered `07 03 02 <4 bytes>
<time: 4 bytes>`, echoed `47 03 03 <time>`), subscribes to the VUC's 25 monitored values
(`47 05 …`), and sets the VUC's trace level and routing (`47 01 00 <level> <routing>`, answered
`07 01 01 00 <status> 00 00`). The VUC sends its log lines (`07 02`) and monitored values
(`07 06`), and can ask for a dump of the error memory (`07 04`). Silence is a valid answer to all
of it. `vuc_canspy` is filled by the driver itself, with a copy of the CAN channel's timestamped
traffic; the daemon keeps the last 1024 frames for its dumps.

### `vuc_spy`, `vuc_dab`, `rtp_error`, `rtp_trace`

`vuc_spy` is the driver's trace of every link frame, read only by `rtp_tracer`, a debugging tool.
The RTP router forwards `vuc_dab`'s frames to the DAB stack over UDP; it never writes. It reads
`rtp_error` (one link error per read; it restarts the link on one) and configures and prints
`rtp_trace` (`output=text`, `messageinterval=1000`: statistics after every 1000 messages).

## In the emulator

The emulated VUC has four parts, each replaceable on its own:

| Part | Where | What |
|---|---|---|
| devices | `nac-vucd`, a guest daemon ([`guest/crates/nac-vucd`](../guest/crates/nac-vucd)) | serves every device in the table above but `vuc_lvds` (its user is a kernel module) with CUSE: real character devices, one frame per read and per write, blocking reads, `poll`, the driver's access rights (a udev rule of the overlay; the unit's `inactive` account database the emulator uses runs every service as root anyway); started by `nac-emu-vuc.service` before NodeStateManager and every regular service, which it reports ready to once the devices exist ([`nac-image::emulation`](../crates/nac-image/src/emulation/lifecycle.rs)) |
| the bus | the kernel, [`emu/kernel/vuc-bus.patch`](../emu/kernel/vuc-bus.patch) | the bus `vuc` and its driver `vuc_rtp` with `sync_state`, which `nac-vucd` sets to 1 once it serves the channels: the VUC is that daemon, so the link is synchronised |
| behaviour | [`nac_vuc::controller`](../crates/nac-vuc/src/controller.rs) and a module per channel | the lifecycle; keys into key frames; the vehicle into CAN frames; the answers to the firmware's requests |
| the vehicle | the host, over the **VUC link** | a virtio serial port (`nac-vuc`) served by QEMU on a loopback TCP port, carrying a line protocol ([`nac_vuc::protocol`](../crates/nac-vuc/src/protocol.rs)) |

The daemon is a static Rust binary (musl), like `nac-init`: it shares nothing with the firmware's
processes. It logs every frame and message (`journalctl -u nac-emu-vuc`): `/dev/vuc_tra > 470301`
for a frame the firmware wrote, `/dev/vuc_tra < 0703…` for one the VUC sent.

What the emulated VUC does on each channel:

| Channel | The emulated VUC |
|---|---|
| `vuc_sys` | asks for the application mode the ignition implies (see [Ignition](#ignition)) |
| `vuc_key`, `vuc_key2` | sends the host's keys and turns to both. A key going down is a press (0); held for a second (an assumption: the firmware doesn't show the VUC's threshold) a long press (6); its release a short press (5), or after a long press a release (9). A host that goes away releases the keys it held |
| `vuc_can` | once the plug-in announces itself, and whenever the vehicle changes, sends the frames above: parked with the ignition on, standing, not in reverse, parking brake on, lights off, daylight, 20 °C, 10 000 km. Encodings the firmware doesn't show (the ignition state's values, the temperatures' offsets) follow PSA practice. Outgoing frames the firmware writes (`op` 1 standard and `op` 2 segmented USDT) are forwarded to the host as `can <id> <hex>` ([cluster.md](cluster.md)) |
| `vuc_aud`, `vuc_engsnd`, `vuc_rad` | confirms every request |
| `vuc_swl` | reports its versions (1.0.0.0, the emulator's own) and refuses updates (`09 2a 00`): a VUC update fails at once, cleanly |
| `vuc_tra` | completes the timestamp synchronisation with its clock (milliseconds since it started) and accepts the trace configuration; sends no log lines or values |
| `vuc_dia` | takes the diagnosis manager's announcement and fault codes; there is no tester |
| `vuc_canspy`, `vuc_spy`, `vuc_dab`, `rtp_error`, `rtp_trace` | stays silent: no timestamped CAN traffic to copy, no link frames to trace, no DAB module, no link errors; statistics would come after 1000 messages of a link the emulator doesn't have |

Frames the VUC takes without an answer go to the host (`wrote <device> <hex>`).

### The VUC link

Text lines, one message each; both sides start with `hello 1` and ignore what they don't know.
The host sends:

| Line | Meaning |
|---|---|
| `ignition on`, `ignition off` | the ignition was switched |
| `language <name>` | the car's display language, e.g. `language german` |
| `cluster-display <mode>` | the cluster's LVDS2 display mode (`off`, `full`, `popup`, `window`), sent on CAN `0x2d7` |
| `supply low`, `supply normal` | the supply voltage, for the board's [low-voltage detector](vlow.md) rather than the VUC |
| `key <key> down`, `key <key> up` | a key went down or up: `key wheel-volume-up down`; the names are in [`nac_vuc::keys::Key`](../crates/nac-vuc/src/keys.rs) |
| `turn <rotary> <steps>` | a rotary encoder turned, positive clockwise: `turn volume -2` (`volume`, `wheel-audio`, `wheel-menu`, `wheel-volume`) |

The VUC reports the mode it asks for (`mode user-on`), the modes the firmware reaches
(`reached visual-off`), outgoing CAN frames transmitted by the head unit (`can 328 30`), other
frames the firmware wrote (`wrote sys c10f01`) and, at the end of a shutdown, `power off`. Any
raw TCP client can drive it (`nac-boot` prints the port):

```text
$ ncat 127.0.0.1 <VUC port>
hello 1
hello 1
mode user-on
key menu down
key menu up
ignition off
mode visual-off
reached visual-off
mode shutdown
power off
```

The dashboard app is one such host; a bridge to a real car's CAN bus could be another. The app
sends its cockpit's keys and wheels while the ignition is on ([`nac_vuc::controls`](../crates/nac-vuc/src/controls.rs)):
the head unit's panel keys and volume knob, the steering wheel's right pod and its thumbwheels.
It closes that connection when the ignition goes off, as the switch-off needs the link. Vehicle
signals (speed, reverse gear, lights) will be further messages for the CAN channel.

### Ignition

- **Boot:** the ignition is on — it is what powers the unit — so the VUC asks for user-on from the
  start, with or without a host.
- **Off:** visual-off; once the firmware has reached it (at once), shutdown; once the firmware
  acknowledges the shutdown, `power off`, and the host cuts the power (it syncs the guest's
  filesystems and stops QEMU). Each step has a time limit (10 s, 20 s): today's emulated unit
  never becomes fully operational, so its shutdown would take two minutes and more, and its
  unmount script overruns its time, after which it doesn't acknowledge. The CAN channel reports
  the ignition off as well.
- **On again** before the power is cut: user-on.

The dashboard's START/STOP is the ignition: STOP switches it off over the link and waits for the
`power off` (at most 35 s) before it stops the machine; a machine without a running VUC is
stopped at once. Without that shutdown (it timed out, or START/STOP was held to cut the power:
[dashboard.md](dashboard.md)) the supply fails: the firmware sees the undervoltage first
([vlow.md](vlow.md#when-the-power-goes)), then the power goes.

The firmware's node health monitor restarts the whole unit when a service fails for good, as
the recovery handler asks it to; the emulation leaves its configuration as shipped (see
[Failures](emulator.md#failures)).

### The watchdog

The VUC is the head unit's watchdog: the kernel's watchdog proxy toggles a lifesign line for it
every second while user space keeps `/dev/watchdog` alive, and the VUC resets the SoC when the
lifesign stops (the firmware's recovery stops it on purpose to have the unit reset).
`nac-vucd` watches the lifesign on the SoC's GPIOs (driven by the guest kernel's driver), and
when it stays still for 10 s (as the real VUC, which samples it every 400 ms and resets after
25 equal samples), unless the VUC has asked the unit to shut down, it resets the
machine ([`nac_vuc::lifesign`](../crates/nac-vuc/src/lifesign.rs),
[conti-devices.md](conti-devices.md#the-watchdog-proxy)) and tells the host `watchdog reset`.

The reset can be switched off: the host gives the VUC its settings
([`nac_vuc::config`](../crates/nac-vuc/src/config.rs)) as a file it writes into the guest before
the machine starts (`/usr/lib/nac-emu/vucd.conf`, read by `nac-vucd` at its start), `watchdog
reset` (the default) or `watchdog log`. With `log` the VUC logs what it would have done, with the
state lines (`the lifesign stopped (base running): the VUC would reset the SoC now`, in the
journal and on the console), tells the host `watchdog logged` and carries on, watching anew from
the next edge. `nac-boot --watchdog <reset|log>` sets it; in the app it is the sidebar's
"Watchdog resets the unit" (on by default), which applies from the next start, and the app shows
a notice when the watchdog fires or would have.
