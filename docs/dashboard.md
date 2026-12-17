# Virtual dashboard: what to recreate

The emulator's front end recreates the cockpit of a German (left-hand-drive) C4 Grand Picasso II
(2017) with a NAC Wave 2: the panoramic cluster, the touchscreen with its surrounding keys, and the
steering wheel. Reference photos are kept locally in `data/reference/dashboard-photos/` (not
in the repository).

Each control is wired to the unit that really owns it. Only the head unit runs emulated
firmware; the cluster and the vehicle are simulated by the dashboard itself.

## Displays

### Panoramic cluster (12", upper)

A separate ECU that composes its own picture:

| Area | Content | Source in the emulator |
|---|---|---|
| left (driver side) | speed (digital; the analog dial belongs to the cluster's other view, not drawn), gear (P/R/N/D), warning and assistance icons | drawn by the dashboard from the simulated vehicle state |
| top bar | outside temperature, audio source/station, phone, time | drawn by the dashboard from data the NAC sends (`CRadioClusterDisplayAdaptor`, guidance sync) **(verify the transport)** |
| right | navigation map | the NAC's second LVDS output (800×480), rendered by `CClusterDisplayController` / GenKit `CMapViewer2AdapterCluster` |

Whether and how large the map is shown is the cluster's decision: it requests display modes
(`ORDRE_FIELD_NAV_FULL`, `FULL_SCREEN`) as vehicle signals, which reach the NAC through the
VUC and `CClusterDisplay::onSensorUpdate`. The dashboard plays that role.

### Touchscreen (7", lower)

The NAC's first LVDS output, 800×480, with touch fed back as the "Continental Local/Global
Gestures" input devices.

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
boots the loaded firmware (or the one dropped next), once per switching on; switched off, it shuts
down. As on the unit, the VUC reports the ignition going off: the firmware switches its screens
off and shuts down, and then the power is cut — once the firmware acknowledges, or after a time
limit ([vuc.md](vuc.md)); the app flushes the guest's filesystems before it stops the emulator.
The cockpit shows the unit's screens until the power is cut. While the unit is off or hasn't
switched its outputs on, its screens are dark; the app's own messages are in its sidebar.

Panel keys and the knob reach the NAC via the VUC as "Continental Keys" events and rotary
events (`AudioSystemAdapter::handleRotaryEvent`). Codes and routing **(verify on the unit)**.

## Steering wheel

Two control pods with buttons and four scroll wheels (positions from the reference photo):

| Pod | Controls | Probable owner |
|---|---|---|
| left, upper | speed limiter / cruise control: `+`, `−`, pause/resume, LIMIT/CRUISE selector wheel, MEM | engine ECU (not emulated, dashboard only) |
| left, lower | driver-assistance key, MODE wheel, display/brightness key | cluster (dashboard) |
| right, upper | voice control, volume `+`/`−` with wheel, LIST | NAC |
| right, lower | SRC (source), wheel (skip/scroll), phone accept/hang up | NAC |

The cockpit draws the wheel from outlines traced off a straight-on photo of it: rim, openings,
spokes, satin trim, airbag cover, pod housings, every key and roller. The `+`/`−` on each upper
pod are one rocker, pressed at either end; the keys of the lower pods run along the pod's
slanted outer edge. The emblem is left neutral.

The NAC-bound controls arrive like the panel keys: CAN → VUC → SPI → `/dev/vuc_key*` and the
"Continental Keys" input device. Exact key codes, which wheel does what, and which pod
controls the cluster menus still need confirming on the real unit (`evtest` on
`/dev/input/keys0` and a capture of `/dev/vuc_key` after rooting).

## Vehicle state the dashboard simulates

Ignition/wake, speed, gear, reverse (rear camera and park assist), outside temperature,
climate state, lights/brightness, plus the cluster's display-mode requests. These go to the
NAC as the vehicle signals it expects from the VUC.
