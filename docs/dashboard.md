# Virtual dashboard: what to recreate

The emulator's front end recreates the cockpit of a German (left-hand-drive) C4 Grand Picasso II
(2017) with a NAC Wave 2: the panoramic cluster, the touchscreen with its surrounding keys, and the
steering wheel. Reference photos are kept locally in `data/reference/dashboard-photos/` (not
in the repository).

Each control is wired to the unit that really owns it. Only the head unit runs emulated
firmware; the cluster and the vehicle are simulated by the dashboard itself.

## Artwork

The cockpit is drawn from vector artwork commissioned for this project after photos of the
car (`crates/nactwin/assets/cockpit`, which describes the files). One 16∶9 scene of
2688 × 1512 units holds the whole cockpit; the head unit's START/STOP button and volume knob,
and the steering wheel's fourteen controls, come with a pose per state (pressed, a rocker
tilted either way, a roller or the knob released or pushed in eight phases of its ridges).

The app reads the artwork once, renders runs of static layers into images at the window's
pixel scale (anti-aliased, with the artwork's gradients) and draws, between them, the current
pose of each control; a frame is a handful of textured rectangles. The scene is fitted into the
window uniformly and centred, and the pointer is mapped back into the scene. A press captures
its control until released (or the window loses focus); the hit areas are the artwork's own:
outlines for the wheel's controls (a rocker's one outline split at its middle), an ellipse for
START/STOP and the knob (its inner 69 % pushes, its rim turns), boxes for the panel keys.
Rollers and the knob advance their ridges one phase per step turned. The capacitive keys glow
faintly while touched.

Where the car has a telematics box (the default; see [atb.md](atb.md)), its roof panel is drawn
above the cluster: the red SOS button and the assistance button, wired in the car to the box,
not to the head unit. A press goes to the emulated box, which places a simulated call; the
button of a call in progress is lit. The panel's artwork is a placeholder
(`overhead.json`) until the roof panel is drawn from photos.

The artwork's cluster shows example readings from the photos (temperature, radio station,
clock, speed, gear, fuel, trip and odometer, warning lamps). With the ignition on, the cluster's
display and modelled layers light up: the app preserves each layer's units, icons and scale bars
while replacing the ten lettering path ranges from `crates/nactwin/assets/fonts/Cluster-layout.json`
with live text fitted in the bundled SIL OFL 1.1 fonts (`Cluster260-Regular.ttf` for figures and
gear, `Questrial-Regular.ttf` for audio labels). Speed, speed-tape graduations, gear, outside
temperature, trip and odometer use the same `nac_vuc::can::Vehicle` model and parked defaults as
the emulated VUC (with ignition synchronized over the VUC link); audio/radio/media/phone, clock,
speed limit and optional turn-by-turn guidance appear as the head unit transmits them over CAN
([cluster.md](cluster.md)). Unmodelled warning lamps and gauges stay hidden, and switching the
ignition off leaves the whole cluster dark.

## Displays

### Panoramic cluster (12", upper)

A separate ECU that composes its own picture:

| Area | Content | Source in the emulator |
|---|---|---|
| left (driver side) | speed (digital; the analog dial belongs to the cluster's other view), speed-tape graduations, gear (`P`/`R`/`N`/`D`), speed-limit sign, warning and assistance icons | speed, scale numbers (derived from speed) and gear from `nac_vuc::can::Vehicle` rendered in `Cluster260-Regular.ttf`; speed-limit sign decoded from head-unit CAN `0x1e9` (`nac-cluster`, [cluster.md](cluster.md)); warning lamps unmodelled |
| top bar | outside temperature (vehicle), audio/radio/media/phone source, clock | outside temperature from `nac_vuc::can::Vehicle` (`Cluster260-Regular.ttf`); audio/phone (`0x328` USDT, `Questrial-Regular.ttf` with `cl-radio`'s vector antenna/`FM` emblem for broadcast radio) and clock (`0x39b`, `Cluster260-Regular.ttf`) decoded from `/dev/vuc_can` via the VUC link (`nac-cluster`, [cluster.md](cluster.md)) |
| bottom strip | trip distance, odometer, fuel gauge and warning icons | trip and odometer from `nac_vuc::can::Vehicle` (`Cluster260-Regular.ttf`); fuel gauge and warning icons unmodelled |
| right | navigation map | the NAC's second LVDS output (800×480), rendered by `CClusterDisplayController` / GenKit `CMapViewer2AdapterCluster`; optional CAN turn-by-turn guidance (`--cluster-guidance`, off by default) when no LVDS2 picture is shown |

Whether and how large the map is shown is the cluster's decision: it requests display modes
(`ORDRE_FIELD_NAV_FULL`, `FULL_SCREEN`) as vehicle signals, which reach the NAC through the
VUC and `CClusterDisplay::onSensorUpdate`. The dashboard plays that role.

### Touchscreen (7", lower)

The NAC's first LVDS output, 800×480. Touching it with the mouse is a finger on the screen: the
app sends it over the machine's touch link to the emulated LVDS back-channel, which reports it
on the driver's input devices as the real screen does ([lvds.md](lvds.md)).

## Panel keys around the touchscreen

Right-hand-drive cars mirror the whole cockpit — steering wheel, cluster and panel — so every
control keeps its place relative to the driver. The German (left-hand-drive) layout:

| Position | Keys |
|---|---|
| far left (driver side) | START/STOP: vehicle, not the NAC; the ignition powers the head unit (see below) |
| left column | front demist and rear demist (top), climate (fan/temperature), navigation, media/audio |
| right column | phone, applications, vehicle settings |
| far right | power/volume knob (press = on/off/mute, turn = volume) |
| above the screen | hazard switch: vehicle, not the NAC |

START/STOP switches the ignition, and with it the head unit, as in the car: switched on, the unit
boots its installed firmware (or the one dropped next), once per switching on; switched off, it
shuts down. As on the unit, the VUC reports the ignition going off: the firmware switches its screens
off and shuts down, and then the power is cut — once the firmware acknowledges, or after a time
limit ([vuc.md](vuc.md)); the app flushes the guest's filesystems before it stops the emulator.
The cockpit shows the unit's screens until the power is cut. While the unit is off or hasn't
switched its outputs on, its screens are dark; the app's own messages are in its sidebar.

Holding START/STOP for three seconds after its press has switched the ignition off cuts the
power, as disconnecting the battery would: a switch-off in progress ends there, and the firmware
only sees its supply's voltage drop ([vlow.md](vlow.md#when-the-power-goes)) before the emulator
stops. This is the emulator's way out of a unit that doesn't shut down; the car's button does
nothing like it.

Panel keys and the knob reach the NAC through the VUC's key channel, `/dev/vuc_key` (the HMI)
and `/dev/vuc_key2` (the audio system adapter: volume, mute, standby): key events with the key's
HNet code and the kind of press, and rotary steps. The app sends its head-unit controls to the
emulated VUC ([vuc.md](vuc.md)); the key a control maps to is our reading of the panel, and the
VUC's long-press timing an assumption **(verify on the unit)**.

## Steering wheel

Two control pods with buttons and four scroll wheels (positions from the reference photo):

| Pod | Controls | Probable owner |
|---|---|---|
| left, upper | speed limiter / cruise control: `+`, `−`, pause/resume, LIMIT/CRUISE selector wheel, MEM | engine ECU (not emulated, dashboard only) |
| left, lower | driver-assistance key, MODE wheel, display/brightness key | cluster (dashboard) |
| right, upper | voice control, volume `+`/`−` with wheel, LIST | NAC |
| right, lower | SRC (source), wheel (skip/scroll), phone accept/hang up | NAC |

The `+`/`−` on each upper pod are one rocker, pressed at either end; the keys of the lower pods
run along the pod's slanted outer edge.

The NAC-bound controls arrive like the panel keys: CAN → VUC → SPI → `/dev/vuc_key*`. Which
wheel does what and which pod controls the cluster menus still need confirming on the real unit
(a capture of `/dev/vuc_key` after rooting).

## Serial console

A laptop in front of the steering wheel's lower half shows the head unit's debug UART, as if it were
plugged in with a serial cable: boot messages and a root shell. A click on its screen gives it
the keyboard (a frame marks it), a press elsewhere in the cockpit takes it away; the mouse
wheel scrolls back, a drag selects for copying. The app's "Serial console" button (or
`--console`) enlarges it over the cockpit.

## What is installed

Like the unit in the car, the emulated one keeps what is installed on it: the firmware, the
maps and the unit license. The app's head unit has a folder of its own in the data folder
(`nactwin-data/machines/default`): the NAND and eMMC images, and `installed.json`, the record of
what is installed, with a copy of the unit license. The record names the update packages (media
and version, and where they were installed from; a license by its content); what the app prepared
of them (the decrypted root filesystem images, the update system seed, the update medium and the
persistence's resource package) is in the firmware cache
(`nactwin-data/firmware/<media>`). So START boots the installed firmware from the cache, without
the packages.

A firmware or map update dropped onto the window is an update: it is prepared and installed at the
next start. The record names it once the machine has started with it: the unit installs the
firmware as it boots, and an interrupted install is redone at the next start (once the emulator
runs the update's own update system, it is recorded when that has finished). The cache of the
firmware it replaced is removed then. A package of what is installed changes nothing. As on the
unit, an older firmware than the installed one is refused unless its update allows downgrades
(see [firmware-update.md](firmware-update.md#downgrades)); map updates aren't checked.

Where the cache no longer holds what the boot needs prepared (deleted, or made by another version
of the app) and the package isn't where it was installed from, the sidebar asks for the package:
nothing half-prepared is booted. A package whose prepared form is in the cache is never asked
for. The status bar's files show what is installed, and in amber an update waiting for the next
start.

Earlier versions of the app kept one machine folder per firmware version
(`machines/21.08.90.52_NAC_r0`). Where `machines/default` doesn't exist yet, the most recently
used of those becomes it, so the unit keeps its state; dropping its firmware update once records
what is installed. The sidebar names the other old folders with their size: they are no longer
used, and deleting them frees the space (the app doesn't delete them itself).

## Where the car is

The car is parked at a place of the user's: `nactwin-data/settings.json` names it,

```json
{ "place": { "latitude": 50.1109, "longitude": 8.6821, "altitude": 112 }, "radio_sound": true }
```

(this example is the default, a car park in Frankfurt am Main), and `--place <lat>,<lon>`
overrides it for a run. The emulated GNSS receiver reports it, and the radio receives what is on
air there from the transmitter catalogue in `nactwin-data/broadcast/transmitters.tsv`
(`nac-broadcast import` makes it); the station the radio is on plays from its live stream on the
PC's default output device, at the unit's volume ([broadcast.md](broadcast.md));
`"radio_sound": false` or `--radio-sound off` keeps the radio quiet, `--radio-sound <file.wav>`
records it, and `--quiet` silences the unit's own sound cards too.

## Activity lights

The status bar has a light for each emulated device the running machine has, like a disk's LEDs:
two dots and a label. The green dot glows when data comes from the unit (read from storage, or
sent by the unit over a link), the amber one when data goes to it (written, or sent to the unit),
and both fade within 0.4 s. A tooltip shows each way's rate and total.

| Light | Device | Counted by |
|---|---|---|
| NAND | the NAND drive (UBI: the root filesystem and the unit's state) | QEMU's block statistics (`query-blockstats` over QMP, every 250 ms): requests and bytes |
| eMMC | the eMMC drive, where the machine has one | the same |
| VUC | the VUC link ([vuc.md](vuc.md)) | the app's connections to it, counted together: the controls' while the ignition is on, then the switch-off's: messages and bytes |
| Touch | the touch link ([lvds.md](lvds.md)) | the app's touch link (the same link client as the controls'): messages and bytes |
| ATB | the telematics box ([atb.md](atb.md)): USB, its network, MQTT | the box's links: packets, frames and bytes each |
| UART | the serial console | the app's console link: bytes |

The links count as they go (an atomic add, nothing else); a monitor thread reads the counts every
100 ms and wakes the window only when one changed, so an idle machine costs no frames. Another
thread asks QEMU for the drives' statistics, so a slow answer doesn't hold up the links. Frames
come quickly only while a light fades; once the counts stand still, one more frame at the end
of the rate window shows the rates falling to nothing.

## Vehicle state the dashboard simulates

Ignition/wake, speed, gear, reverse (rear camera and park assist), outside temperature,
climate state, lights/brightness, plus the cluster's display-mode requests. These go to the
NAC as the vehicle signals it expects from the VUC.
