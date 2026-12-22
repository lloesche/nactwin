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
| `vuc_key3` | 0x05 | unused by stock firmware (`ntw.ko` channel `0x33`) | the same key frames, readable without stealing from `vuc_key` or `vuc_key2` |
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
`vuc_blu`, `vuc_err`, `vuc_sel`, `vuc_pro`, `vuc_dabserv`, `vuc_ecnr`, `vuc_usbvbus`,
`vuc_amp`, `vuc_lcevent`) and a `vuc_sim` device.

### `vuc_sys`: the lifecycle

NodeStateManager opens `/dev/vuc_sys` read-write once, at its start, and never again. A thread
reads it in a loop, one frame per `read` of up to 251 bytes; it ignores frames shorter than three
bytes. The full bidirectional protocol is implemented in
[`nac-vuc`'s `sys` module](../crates/nac-vuc/src/sys.rs).

From the VUC (`byte 0 = 0x01`):

| Frame | Meaning | The firmware |
|---|---|---|
| `01 02 01` | `AppMode::Shutdown` | waits up to 70 s for `FullyOperational`, stores last user context, stops shutdown groups (up to 88 s), unmounts writable filesystems (up to 9.9 s), acknowledges with `c1 03 01` |
| `01 02 02` | `AppMode::UserOn` | sets `ProductLcSession = 32`, starts HMI applications, switches LVDS display on, acknowledges with `c1 03 02` |
| `01 02 03` | `AppMode::VisualOff` | sets `ProductLcSession = 48`, blanks screens and mutes audio while applications stay in memory, acknowledges with `c1 03 03` |
| `01 02 30` | `AppMode::SoftwareLoading` | enters update mode (`ProductLcSession = 80`), acknowledges with `c1 03 30` |
| `01 04 <flags>` | diagnosis session | updates `DiagnosisSessionType` (`flags & 0x38`) |
| `01 07 00` | emergency shutdown (with SPY) | runs the emergency shutdown script (21.7 s limit), acknowledges with `c1 08` |
| `01 0b <byte>` | system pop-up | `bit 7` opens (`1`) or closes (`0`) pop-up id `1..=7` (`1` `MODE_ECO`, `2` `PHONE_ECO`, `3` `PHONE_STOP`, `4` `PHONECOM_ONGOING`, `5` `PERTE_COM_OR_INTERNAL_ERROR`, `6` `OVER_TEMP`, `7` `INFO_DIAG_STATUS`); updates `PopupLcSession` |
| `01 10 <bits>` | degraded communication | updates `FMUXComLostState` (`bit 0`) and `HDCComLostState` (`bits 1..2`) |
| `01 11 00` | fast shutdown (without SPY) | shuts down the display, runs the fast shutdown script (11.7 s limit), acknowledges with `c1 12` |

From the firmware (`byte 0 = 0xc1`):

| Frame | Meaning |
|---|---|
| `c1 00 00 00 00 00` | lifecycle manager ready (sent right after opening `/dev/vuc_sys`) |
| `c1 03 <mode>` | reached the requested `AppMode` |
| `c1 05 02` / `c1 05 01` | phone call active / inactive |
| `c1 08` | emergency shutdown (with SPY) completed |
| `c1 0c <°C>` | SoC temperature from its thermal zone (every 30 s below 50 °C, 5 s at 50–69 °C, 1 s at 70 °C+; see [thermal.md](thermal.md)) |
| `c1 0e 01` / `c1 0e 00` | software-loading uninterruptible critical section start / end |
| `c1 0f 01` | HMI is ready to display system pop-ups |
| `c1 12` | fast shutdown (without SPY) completed |

Without a mode the lifecycle stays at its start (`ProductLcSession` 1), and the application
framework tells every HMI application to stop.

### `vuc_key`, `vuc_key2`, `vuc_key3`: keys

The VUC reads the panel's keys and the steering wheel's (over CAN) and reports each event on the
key channel; `ntw.ko` fans every channel `0x05` frame out identically to `/dev/vuc_key` (the HMI
master), `/dev/vuc_key2` (the audio system adapter), and `/dev/vuc_key3` (unused by stock firmware,
so external tools and apps can observe keys without stealing frames from either firmware reader).
Both firmware readers would take an input device `/dev/input/keys0` instead, which nothing in this
firmware creates; the audio adapter acts only on frames whose byte 0 is 5. Neither writes.

| Frame | Meaning |
|---|---|
| `05 01 <key> <press>` | a key: its HNet code (the firmware's `EHnetFlux`: 0x01 navigation, 0x03 media, 0x0c/0x0d the wheel's volume, 0x1b mute, 0x1d standby, 0x24 menu, … — all in [`nac_vuc::keys`](../crates/nac-vuc/src/keys.rs)) and the kind of press (`EPressType`: `0x00` `P`, `0x01` `SUP`, `0x02` `MP`, `0x03` `RP`, `0x05` `SP`, `0x06` `LP`, `0x07` `VLP`, `0x08` `VVLP`, `0x09` release, `0x0a` `SMP`, `0x0b` `MPR`, `0x0c` `LPALL`, `0x0d` `LPW`, `0x0e` `VLPW`, `0x0f` `VVLPW`, `0x10` `VSP`) |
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
| `02 03 <time: 4 bytes BE> <id> <length> <data>` | the same with the VUC's 32-bit big-endian millisecond timestamp (used for live `0x0E6` wheel ticks and `0x0F6` reverse gear so dead reckoning receives monotonic sample timestamps) |
| `02 0a <time: 4 bytes LE>` | the VUC's 32-bit little-endian millisecond clock, sent once before the first timestamped driving burst so the plug-in translates `02 03` timestamps onto the SoC's monotonic clock |
| `02 06`–`02 0c` | temperatures, supply voltage, USB and GNSS errors, the telecoded hardware information |
| type with bit 7 | a frame is missing from the bus: its sensors become absent |
| `42 <op> <id> <length> <data>` | (firmware) a frame for the bus; `42 0d` the plug-in stops |

The sensor framework decodes each frame as a big-endian 64-bit value (bit 0 the top bit of byte
0) into signals it keeps until they change; it expects no repetition for static vehicle state. The
host BSI samples local time once a second while the bus is awake. It sends the same
`0x276` payload directly to the cluster and over the VUC link as `clock <hex>`. The VUC
forwards it once the CAN plug-in is ready and drops ticks while powered off. Standalone
`nac-boot` without a host BSI receives no clock broadcasts.

When the head unit sets the time, the BSI reads the latest valid eight-byte `0x39b`
and saves the requested difference from PC local time in whole minutes. A daylight
saving change on the PC therefore shifts the car clock too. The BSI ignores
repeats and differences of one minute or less because the frames omit seconds.
**Reset clock to PC time** in the sidebar clears that adjustment.

The BSI sends the filtered outside temperature (`T_EXT_FILT`) in byte 6 of `0x0F6`.
The Wave 2 sensor framework maps this to signal 330, starting at bit 48 with a width of 8.
The [PSA comfort CAN database](https://github.com/krivospitsky/PSA-CANbus-reverse-engineering/blob/master/can_confort.dbc)
identifies its offset and describes the conversion in the signal comment. Each step is half a
degree above −40 °C. For example, −7 °C gives 66. The dashboard supplies whole degrees from
[Open-Meteo](../README.md#dashboard-network-requests) for the GPS position rounded to 0.1°
(about 10 km) or uses the fixed setting. The cluster shares the BSI's reading.
The VUC sends it on CAN when the plug-in opens and whenever it changes.
With the default coding, the media and climate screens show
the cabin setpoints. Neither screen shows the outside reading.

The frames the emulated VUC sends:

| Id | Signals |
|---|---|
| 0x036 | the body controller (`COMMANDES_BSI`): night (`ETAT_JN`, bit 26), display blackout (`BLACK_PANEL`, bit 27), brightness (`LUMINOSITE`, bits 28–31), life phase (`PHASE_VIE`, bits 37–39: 0 standby, 1 normal, 2 switch-to-standby, 3 wakeup, 4 com-off), media shutoff request (`DMD_EXTINCTION_MEDIA`, bit 48), facade ON/OFF button toggle (`CDE_M_A_RADIO`, bit 54) and its inhibit flag (bit 55) |
| 0x0F6 | slow BSI data (`DONNEES_BSI_LENTES`): ignition (`ETAT_PRINCIP_SEV`, bits 3–4: 0 off, 1 on, 2 starter, 3 undefined), coolant temperature (`TEAU`, 8–15), odometer (`KM_TOTAL`, 16–39, 0.1 km), outside temperature (`T_EXT_FILT`, 48–55), reverse gear (`ETAT_MA`, bit 56) |
| 0x236 | electrical network (`INFOS_BSI_236`): power save (`ETAT_RESEAU_ELEC`, bits 0–3: 0 normal, 1 or 2 power save / energy economy mode active) |
| 0x0B6 | engine RPM (bits 0–15, 0.125 rpm), speed (`VITV`, bits 16–31, 0.01 km/h), accelerator pedal (bits 48–55, 0.5 %), speed valid (bit 56) |
| 0x10B | steering-wheel angle (bits 0–15, signed `i16` two's complement, 0.1°/LSB) and calibration valid flag (bit 31) |
| 0x128 | the cluster's lamps: selected gear nibble (bits 8–11), lights, indicators, parking brake (`FRPK`, bit 30) |
| 0x161 | fuel tank level (bits 24–31, 0–100 %, `0xFF` invalid) |
| 0x221 | onboard computer instant data: consumption inhibit (bit 0, `0` = valid), range inhibit (bit 1, `0` = valid), instant consumption (bits 8–23, 0.1 L/100 km, `0xFFFF` invalid below 30 km/h), fuel range (bits 24–39, 0–2000 km), remaining distance (bits 40–55, `0xFFFF` unused) |
| 0x2A1 | onboard computer Trip 1: average speed (bits 0–7, 0–250 km/h, `0xFF` invalid), distance (bits 8–23, 0–50 000 km), average consumption (bits 24–39, 0.1 L/100 km, `0xFFFF` invalid) |
| 0x261 | onboard computer Trip 2 (same bit layout as `0x2A1`) |
| 0x3E1 | Stop & Start eco timer: hours (bits 0–1, 0–3), minutes (bits 2–7, 0–59), seconds (bits 8–13, 0–59), availability `DISPO_FCT_STT_HY` (bits 24–25, `1` = ready) |
| 0x227 | driving aid indicators for parking (bits 0–1), blind spot (22–23), high beam (27), Stop & Start (28–29) and lane keeping (34–35) |
| 0x268 | traction control indicator (bits 45–46) |
| 0x260 | units available at bit 0, language at bits 1–5, vehicle settings available at bit 13 and the current choices |
| 0x350 | front A/C, AUTO profile, MONO, left and right setpoints, air intake, fan and vents |
| 0x3D0 | rear climate enabled (bits 30–31, 1 on and 2 off) |
| 0x361 | vehicle settings menu available at bit 0 and a flag for each fitted row |
| 0x276 | the body controller's local date and time (1 Hz): 24-hour format (bit 0: 1 = 24 h, 0 = 12 h), year − 2000 (bits 1–7, 0–125), flashing flag (bit 11), month (bits 12–15, 1–12), day (bits 18–23, 1–31), hour (bits 27–31, 0–23), minute (bits 34–39, 0–59) |
| 0x2D7 | the instrument cluster's LVDS2 display mode (`NoVideo`, `FullScreen`, `PopUp`, `Window`) at bits 4–5 and theme change acknowledgement at bit 2 |
| 0x2E7 | the eight themes the cluster supports, one byte per theme (1 for available) |
| 0x217 | the cluster's current theme in byte 7, initially 3 (blue) |
| 0x0E6 | rear wheel tick counters for dead reckoning: RL fault (bit 8, `0` = valid), RL ticks (bits 9–23, mod 32 767), RR fault (bit 24, `0` = valid), RR ticks (bits 25–39, mod 32 767) |
| 0x3F0 | engine RPM (bits 0–15, 0.125 rpm), brake switch (bit 38) |

Until the host sends driving telemetry, the emulated VUC omits the extended frames and sends
`0x0B6`, `0x128`, `0x0E6`, and `0x3F0` of a parked car. The app sends it ten times a second while the
ignition is on, standing or not: when the wheel ticks pause and return, the navigation's dead
reckoning starts from the last place it drove at, and the map jumps there until GNSS corrects it.
With driving telemetry, the VUC also emits `02 07 <u8>` (12 V supply voltage, `0x2b9`) on
`/dev/vuc_can` and forwards `0x1A9` so the host BSI resets Trip 1 or Trip 2 on momentary rising
edges of bit 6 (`0x016`) or bit 7 (`0x017`) sent by `DriveApplication`.

Rear wheel tick distance uses the firmware's own formula `DPP = D × π / TICKS_REVOLUTION` from the
coded diameter and pulses per revolution (`ERG_OVIP_ATT_DG_WHEEL_DIAMETER = 019D`,
`ERG_OVIP_ATT_DG_TICKS_REVOLUTION = 30`), alongside the car's coded track width
(`ERG_OVIP_ATT_DG_VHL_WIDTH = 0626`), keeping host wheel-tick distance aligned with the guest
wheel-speed service and avoiding a zero-division `NaN` when those keys are left unset.

#### Signals to verify on the car

Bit layouts above are observed in Wave 2 firmware `21.08.90.52` (`SensorFramework`, `libCanPlugIn.so`,
`DriveApplication`, `parkaid`, `libsns.so`, `libaccessLomo.so`). The following scalings and value
meanings are provisional and remain `(verify on the car)`:

| Frame / Key | Signal | Provisional emulator encoding |
|---|---|---|
| `0x0B6` / `0x3F0` | Engine RPM (`0x123` / `0x127`, 16 b) | `0.125 rpm/LSB` (`raw = rpm × 8`) `(verify on the car)` |
| `0x0B6` | Accelerator pedal (`0x124`, 8 b) | `0.5 %/LSB` (`0..=200`) `(verify on the car)` |
| `0x10B` | Steering angle (`0x144`, `i16`) & valid (`0x145`, 1 b) | `0.1°/LSB`, `+` left / CCW, `1` = calibrated `(verify on the car)` |
| `0x128` | Selected gear nibble (`0x17b`, 4 b) | `0=P, 1=R, 2=N, 4..9=D1..D6, 10..15=M1..M6` `(verify on the car)` |
| `0x3F0` | Brake switch (`0x12a`, 1 b) | `1` = pressed `(verify on the car)` |
| `02 07 <u8>` | 12 V supply voltage (`0x2b9`, 8 b) | `0.1 V/LSB` (`142` = 14.2 V, `124` = 12.4 V) `(verify on the car)` |
| `ERG_OVIP_ATT_DG_WHEEL_DIAMETER` | Coded wheel diameter (`0x019D` = `413`) | Exact physical unit/meaning of `413` is unclear; used directly in `DPP = D × π / TICKS_REVOLUTION` `(verify on the car)` |

### Climate controls

The head unit sends momentary commands on 0x364. The climate controller
applies a single press per rising edge and saves confirmed changes between
drives. A fresh car has both zones at 21.5 with A/C, AUTO NORMAL and rear
climate enabled. MONO copies the driver setting to the passenger zone.
Adjusting the passenger side unlinks the zones. Fan adjustments start from
the middle of the scale in AUTO. Pressing AUTO restores automatic fan speed
and distribution. This models the controls only. It does not simulate heat flow.

### Driving aids

The unit sends momentary button presses on 0x1A9 (blind spot at bit 26, high
beam at 28, parking at 29, Stop & Start at 48) and 0x329 (lane keeping at bit 3,
traction control at 31). The BSI toggles each aid once per rising edge and
returns the indicator state. A value of one means enabled for blind spot and
high beam, disabled for the other four. Cluster commands share 0x1A9 but use
separate bits.

The car starts with parking, blind spot and traction control on, high beam
assist and lane keeping off. The app remembers these choices under
`driving_aids` in `settings.json`. Stop & Start turns on at every ignition.

### Cluster themes

The NAC's menu coding determines which supported themes the touchscreen offers.
When the driver selects one or switches profiles, the NAC sends its one-based
index in byte 0 of 0x2E9. The next 0x1A9 confirms the change when bits 49–50
hold 3. An idle command discards the startup index. The cluster reports the new
index on 0x217 and pulses bit 2 of 0x2D7 while keeping the video mode unchanged.
The NAC manages the individual profiles. The VUC sends a confirmed change to
the host as `cluster-theme <index>`. The host saves that index as `cluster_theme`
in `settings.json` and restores it on the next VUC greeting. A new car starts
with theme 3 (blue).

### Vehicle settings

The unit groups the fitted options into driving lights, access, comfort and
safety. Coding determines their labels and order. The DSF vehicle setting
enables the rows inside those categories. The BSI advertises the
twelve fitted rows on 0x361 and their values on 0x260. A user edit arrives
on 0x15B with bit 13 set. The startup language frames leave that bit clear.
The BSI confirms changes on 0x260 and the app saves them as `vehicle_settings`
in `settings.json`. [The row table](../crates/nac-vuc/src/can/settings.rs)
pairs the input and output bits, which differ for four options.

### Display language

The body controller (BSI) remembers the car's language. In the app, the language picker
beside Place saves it as `language` in `settings.json`. The default is `"german"`. The
head unit transmits language on 0x15B with the same bit layout. Even during startup it
can briefly assert availability. The car ignores the language fields because its coding gives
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
only the language switches and coding keys for the touchscreen status bar clock,
date and time menu, GPS sync, time zone, cluster LVDS2 video and CAN navigation guidance.
Berlin (UTC+1) is the initial zone until the user chooses one. Summer time is a separate
setting. The administrator adds missing configurable defaults
before the window manager and UI start. Existing choices and factory defaults remain intact.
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
| devices | `nac-vucd`, a guest daemon ([`guest/crates/nac-vucd`](../guest/crates/nac-vucd)) | serves every device in the table above but `vuc_lvds` (its user is a kernel module) with CUSE: real character devices, one frame per read and per write, blocking reads, `poll`, the driver's access rights (a udev rule of the overlay; the unit's `inactive` account database the emulator uses runs every service as root anyway); started by `nac-emu-vuc.service` before NodeStateManager and every regular service, which it reports ready to once the devices exist, and notified once full startup finishes by `nac-emu-operational.service` ([`nac-image::emulation`](../crates/nac-image/src/emulation/lifecycle.rs)) |
| the bus | the kernel, [`emu/kernel/vuc-bus.patch`](../emu/kernel/vuc-bus.patch) | the bus `vuc` and its driver `vuc_rtp` with `sync_state`, which `nac-vucd` sets to 1 once it serves the channels: the VUC is that daemon, so the link is synchronised |
| behaviour | [`nac_vuc::controller`](../crates/nac-vuc/src/controller.rs) and a module per channel | the lifecycle; keys into key frames; the vehicle into CAN frames; the answers to the firmware's requests |
| the vehicle | the host, over the **VUC link** | a virtio serial port (`nac-vuc`) served by QEMU on a loopback TCP port, carrying a line protocol ([`nac_vuc::protocol`](../crates/nac-vuc/src/protocol.rs)) |

The daemon is a static Rust binary (musl), like `nac-init`: it shares nothing with the firmware's
processes. It logs frames and messages except periodic clock broadcasts
(`journalctl -u nac-emu-vuc`). Examples include `/dev/vuc_tra > 470301` for a
frame the firmware wrote, `/dev/vuc_tra < 0703…` for one the VUC sent.

What the emulated VUC does on each channel:

| Channel | The emulated VUC |
|---|---|
| `vuc_sys` | asks for the application mode the ignition implies (see [Ignition](#ignition)) |
| `vuc_key`, `vuc_key2`, `vuc_key3` | sends the host's keys and turns to all three, classifying raw down/up edges at the real VUC's 50 ms scan thresholds: `P` (0) on down (with `SUP` [1] < 600 ms same key, `SMP` [0x0a] < 100 ms other key); live while held `MP` (2) at 600 ms, `RP` (3) every 150 ms from 600 ms, `LPW` (0x0d) at 2 s, `VLPW` (0x0e) at 4 s, `VVLPW` (0x0f) at 8 s; on release `VSP` (0x10) < 600 ms, `SP` (5) < 2 s, `LP` (6) 2–4 s, `VLP` (7) 4–8 s, `VVLP` (8) ≥ 8 s, `LPALL` (0x0c) ≥ 2 s, `Release` (9) always, and `MPR` (0x0b) ≥ 600 ms. Pressing `wheel-volume-up` and `wheel-volume-down` within 100 ms synthesizes `wheel-mute`. Both VUC-owned special holds act on release: `drive` `VLP`/`VVLP` or `menu` `VLP` requests a manual SEM spy (`07 04 01` on `vuc_tra`), and `phone` `VVLP` or `source` `VLP` triggers a VUC user reset of the SoC (logged and ignored while already powered off). A host that goes away releases the keys it held |
| `vuc_can` | once the plug-in announces itself, and whenever the vehicle changes, sends the state frames above: parked with the ignition on, standing, not in reverse, parking brake on, lights off, daylight, 20 °C before an outside sensor reading, 10 000 km; plus the car's local date and time on `0x276` every second (24-hour format, supplied by the host BSI). Encodings the firmware doesn't show (the ignition state's values, the temperatures' offsets) follow PSA practice. Outgoing frames the firmware writes (`op` 1 standard and `op` 2 segmented USDT) are forwarded to the host as `can <id> <hex>` ([cluster.md](cluster.md)) |
| `vuc_aud`, `vuc_engsnd`, `vuc_rad` | confirms every request |
| `vuc_swl` | reports its versions (1.0.0.0, the emulator's own) and refuses updates (`09 2a 00`): a VUC update fails at once, cleanly |
| `vuc_tra` | completes the timestamp synchronisation with its clock (milliseconds since it started), accepts the trace configuration, and emits `07 04 01` (`CREATE_MANUAL_SPY`) on release of `drive` `VLP`/`VVLP` or `menu` `VLP`; sends no log lines or values |
| `vuc_dia` | takes the diagnosis manager's announcement and fault codes; there is no tester |
| `vuc_canspy`, `vuc_spy`, `vuc_dab`, `rtp_error`, `rtp_trace` | stays silent: timestamped CAN traffic is not mirrored to `vuc_canspy`, no link frames to trace, no DAB module, no link errors; statistics would come after 1000 messages of a link the emulator doesn't have |

Only standard climate, driving aid and vehicle settings commands on a ready bus reach the BSI.
Before readiness and for diagnostic transmissions these commands remain raw `wrote can`
telemetry. The `can-shutdown` event clears held buttons across a bus restart.

Frames the VUC takes without an answer go to the host (`wrote <device> <hex>`).

### The VUC link

Text lines, one message each; both sides start with `hello 1` and ignore what they don't know.
The host sends:

| Line | Meaning |
|---|---|
| `outside-temperature <degrees>` | the BSI outside sensor in whole °C (−40 to 87), e.g. `outside-temperature -5` |
| `language <name>` | the car's display language, e.g. `language german` |
| `climate <hex> on/off` | front climate frame (eight bytes) and rear switch |
| `aids <beam> <lane> <parking> <blind-spot> <traction> <stop-start>` | BSI driving aid states, each `on` or `off` |
| `driving <speed> <gear> <handbrake> <odometer> <rpm> <accel> <brake> <steering> <rl> <rr> <fuel> <instant> <range> <t1-dist> <t1-spd> <t1-conso> <t2-dist> <t2-spd> <t2-conso> <stt> <vbat>` | live driving telemetry, wheel ticks, steering, fuel, OBC trips, STT timer, and 12 V supply (`-` for unavailable instant/average fields) |
| `settings <hex>` | the vehicle settings fields of CAN `0x260`, with the units and language bits clear |
| `clock <hex>` | the host BSI's local date and time (eight bytes for CAN `0x276`) |
| `cluster-theme <index>` | the last confirmed cluster theme, 1 through 8 |
| `cluster-display <mode>` | the cluster's LVDS2 display mode (`off`, `full`, `popup`, `window`), sent on CAN `0x2d7` |
| `bsi <phase> <ignition> <shutdown-media> <economy> <radio-toggle>` | atomic BSI comfort-CAN snapshot sent on initial VUC link synchronization |
| `ignition <off\|on\|starter\|undefined>` | `ETAT_PRINCIP_SEV` in CAN `0x0F6` |
| `phase <standby\|normal\|switch-to-standby\|wakeup\|com-off>` | `PHASE_VIE` in CAN `0x036` |
| `shutdown-media <on\|off>` | `DMD_EXTINCTION_MEDIA` in CAN `0x036` bit 48 |
| `black-panel <on\|off>` | `BLACK_PANEL` display blackout request in CAN `0x036` bit 27 |
| `economy <off\|on\|secondary>` | `ETAT_RESEAU_ELEC` in CAN `0x236` bits 0–3 |
| `radio-toggle <on\|off>` | `CDE_M_A_RADIO` level in CAN `0x036` bit 54 (flipped on each power/volume knob press) |
| `option shutdown-media-evo <on\|off>` | VUC telecoding `OPTION_SHUTDOWN_MEDIA_EVO` (default off) |
| `fast-shutdown` | asks the VUC for a fast shutdown without SPY (`01 11`, 12 s) |
| `supply low`, `supply normal` | the supply voltage, for the board's [low-voltage detector](vlow.md) rather than the VUC |
| `mic <on\|off>` | enables or mutes host microphone capture on `/sys/class/misc/nac_mic/enabled` ([sound.md](sound.md)) |
| `key <key> down`, `key <key> up` | a key went down or up: `key wheel-volume-up down`; the names are in [`nac_vuc::keys::Key`](../crates/nac-vuc/src/keys.rs) |
| `turn <rotary> <steps>` | a rotary encoder turned, positive clockwise: `turn volume -2` (`volume`, `wheel-audio`, `wheel-menu`, `wheel-volume`) |

The VUC answers `hello 1` with `hello 1`, plus its current `mode <mode>` once past booting (after
`soc_ready`) or `mode visual-off` if host BSI signals already placed a booting unit into a silent
pre-wake. It reports boot-target changes (`mode visual-off` / `mode user-on`) as soon as BSI signals
select them, the mode it asks the SoC for (`mode user-on`), the modes the firmware reaches
(`reached visual-off`), `operational` once startup completes its full operational target (replayed
on reconnection), `mic capturing` / `mic idle` while the guest actively captures from the host
microphone (replayed on reconnection while active), system pop-ups it opens or closes (`popup mode-eco open`), outgoing CAN
frames transmitted by the head unit (`can 328 30`), unhandled frames the firmware wrote
(`wrote sys c10c2d`), and, at the end of a shutdown, `power off`. Any raw TCP client can drive
it (`nac-boot` prints the port):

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
phase standby
mode shutdown
power off
```

The dashboard app is one such host; a bridge to a real car's CAN bus could be another. The app
keeps the VUC link open for the whole time the head unit is running (including visual-off and
after-run), sending BSI CAN updates as well as the cockpit's keys and wheels
([`nac_vuc::controls`](../crates/nac-vuc/src/controls.rs)).

### Ignition

Power management is split across two separate components, matching the car:

1. **The car's BSI** ([`nactwin::bsi`](../crates/nactwin/src/bsi.rs) on the host): owns ignition
   (`START/STOP`), driver's door open/close, central locking, the 30-minute cumulative engine-off
   power-save budget, and the BSI bus-sleep delay (inferred / emulator choice: 180 s
   unlocked, 60 s once centrally locked; 1 s `wakeup` and `switch-to-standby` pulses). It shares
   [`nac_vuc::can::Vehicle`](../crates/nac-vuc/src/can.rs) with the instrument cluster and
   translates vehicle events into comfort-CAN signals (`PHASE_VIE`, `ETAT_PRINCIP_SEV`,
   `DMD_EXTINCTION_MEDIA`, `CDE_M_A_RADIO`, `ETAT_RESEAU_ELEC`). It does not read the head unit's
   application mode.
2. **The head unit's VUC** ([`nac_vuc::power`](../crates/nac-vuc/src/power/mod.rs)): implements the
   VUC's power state machine purely from those BSI CAN signals, the SoC's `OS_BASE_RUNNING` state
   line, and `/dev/vuc_sys` reports, keeping received CAN signals separate from internal network
   timers so the VUC never fabricates a CAN signal the BSI did not send:

- **Boot and silent wake:** waking a parked car by opening the driver's door or unlocking starts
  the head unit with ignition off (`target_on = false`), booting silently into `VisualOff`;
  pressing the power/volume knob while parked flips `CDE_M_A_RADIO` in the BSI snapshot
  (`target_on = true`) to boot into `UserOn`; switching ignition on boots into `UserOn`. Once the
  SoC's state lines report `OS_BASE_RUNNING`, the 10 s `SOC_READY_TIMEOUT` starts; expiry resets
  the SoC (or logs under `--watchdog log`, as the lifesign does). When `c1 00` arrives, the VUC
  requests `UserOn` (`01 02 02`) or `VisualOff` (`01 02 03`) with a 10 s acknowledgement limit
  (expiry resets the SoC, or logs under `--watchdog log`). If `PHASE_VIE = standby` arrives during
  `Booting`, the VUC waits while booting and enters normal shutdown once `c1 00` arrives.
- **Ignition off (`ETAT_PRINCIP_SEV` → `0`):**
  - By default, **`OPTION_SHUTDOWN_MEDIA_EVO` is off**, matching the car this emulation follows
    (radio off at ignition off): the VUC moves straight to `VisualOff` (`01 02 03`).
  - With **`OPTION_SHUTDOWN_MEDIA_EVO` on** (persisted in `settings.json` as `shutdown_media_evo`
    and synced over the VUC link from the sidebar's Settings section), the unit stays in `UserOn`
    until a rising edge on `DMD_EXTINCTION_MEDIA` (driver's door opened or central lock; latched
    until the next ignition on), power save, or the simulated BSI's 3-minute bus sleep
    timer moves it to `VisualOff` / `Shutdown` (emulator limit: the VUC's CAN keep-awake request
    to the BSI is not yet identified, so the BSI sleeps after 3 minutes unlocked / 1 minute locked
    regardless of the head unit's mode, capping both after-run and ignition-off knob playback to 3
    minutes; the 30-minute cumulative power-save budget is therefore normally tested via the
    sidebar's **Power save** control or across multiple parked wakes).
  - Emulator choice: ignition-off and `CDE_M_A_RADIO` toggle edges arriving mid-transition
    (`UserOnEntering` / `VisualOffEntering`) are buffered until the target mode is reached.
- **Power/volume knob (`CDE_M_A_RADIO`):** with ignition off and the bus awake, pressing the knob
  flips `CDE_M_A_RADIO` and toggles between `VisualOff` and `UserOn` (as noted above, ignition-off
  playback is capped by the simulated BSI's 3-minute sleep timer because no VUC-to-BSI CAN
  keep-awake signal is modelled yet). With ignition on, the VUC ignores `CDE_M_A_RADIO` for power
  transitions and forwards the key event on `vuc_key`/`vuc_key2`/`vuc_key3` (mute/standby in Linux).
- **Power save (`ETAT_RESEAU_ELEC` = `1` or `2`, the BSI's energy economy mode):** the BSI enters
  power save after 30 cumulative minutes with the ignition off and the bus awake. Switching
  the ignition on clears it and resets the timer. The sidebar can also toggle it for testing. In
  `UserOn`, the VUC waits for `c1 0f 01` (HMI ready, up to 30 s), shows `MODE_ECO` (`01 0b 81`) for
  7 s, closes it (`01 0b 01`), and enters `VisualOff`. Pressing the power knob in `VisualOff`
  during power save briefly enters `UserOn`, shows the 7 s `MODE_ECO` pop-up, and drops back to
  `VisualOff`. Clearing power save cancels the HMI wait and closes any open `MODE_ECO` pop-up.
- **BSI sleep (normal shutdown):** after ignition off (or a parked door/unlock/knob wake), the BSI
  runs its sleep delay (inferred / emulator choice: 180 s unlocked, 60 s locked), then broadcasts
  `PHASE_VIE = switch-to-standby` (2) for 1 s (emulator choice; 15 s internal VUC silence
  fallback) followed by `PHASE_VIE = standby` (0). The VUC sends `AppMode::Shutdown` (`01 02 01`)
  with the 100 s down timer and 13 s LVDS-down window (plus a 180 s standby watchdog that resets
  the SoC, or logs under `--watchdog log`). Once both `c1 03 01` and the 13 s window complete, it
  emits `power off` and the host stops QEMU cleanly. If normal shutdown times out at 100 s, the VUC
  escalates to fast shutdown (`01 11`, 12 s) before emitting `power off`.
- **Closing the app window:** closing `nactwin` while a machine is running chooses the
  lightest safe shutdown for the unit's current state, keeping the window open with `"switching off
  (close again to force)"` until QEMU stops:
  - **Once fully operational (`operational` received):** sends ignition off, `shutdown-media on`,
    and `phase standby` (`VisualOff` → normal shutdown `01 02 01`, ~15–18 s), flushing all
    persistence to flash and cleanly unmounting UBIFS/ecryptfs; the VUC's 100 s → fast (`01 11`,
    12 s) escalation and the host's `supply low` fallback still bound hangs.
  - **During early boot (after the first mode, before `operational`):** uses fast shutdown without
    SPY (`01 11`, 12 s limit, acknowledged by `c1 12`) so early closes stay quick instead of
    waiting on the firmware's full-operational boot sync.
  - **Before the first mode or during factory/update:** cuts power directly (`supply low` where
    `nac-vucd` is up, then `stop()`), since no user state exists yet.
  - **Second close click:** forces an immediate kill (`force_stop()`) and closes the window at
    once.
- **Hard power cut:** clicking **Disconnect battery** in the sidebar's **Vehicle** section cuts
  12 V power immediately with no shutdown; the firmware sees undervoltage first
  ([vlow.md](vlow.md#when-the-power-goes)), then QEMU stops, and **Reconnect battery** restores
  parked `Standby` for a normal cold start. (Emergency shutdown `01 07` is decoded in `sys.rs` for
  protocol completeness, but nothing in the emulator triggers it.)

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
the machine starts (`/usr/lib/nac-emu/vucd.conf`, read by `nac-vucd` at its start): `watchdog
reset` (the default) or `watchdog log`. The same watchdog
policy applies to the power state machine's timeout resets (10 s `SOC_READY_TIMEOUT` after
`OS_BASE_RUNNING`, 10 s `MODE_ACK_TIMEOUT`, and 180 s standby watchdog). With `log` the VUC logs
what it would have done (in the journal and on the console), tells the host `watchdog logged` and
carries on, watching anew from the next edge. `nac-boot --watchdog <reset|log>` sets it; in the app
it is the sidebar's "Watchdog resets the unit" (on by default), which applies from the next start,
and the app shows a notice when the watchdog fires or would have.
