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
the smart key fob resting over the backup reader slot below START/STOP (`key-fob.json`,
`key-fob.svg`), and the steering wheel's fourteen controls come with a pose per state (pressed,
a rocker tilted either way, a roller or the knob released or pushed in eight phases of its ridges).

The app reads the artwork once, renders runs of static layers into images at the window's
pixel scale (anti-aliased, with the artwork's gradients) and draws, between them, the current
pose of each control; a frame is a handful of textured rectangles. The scene is fitted into the
window uniformly and centred, and the pointer is mapped back into the scene. A press captures
its control until released (or the window loses focus); the hit areas are the artwork's own:
outlines for the wheel's controls (a rocker's one outline split at its middle), an ellipse for
START/STOP and the knob (its inner 69 % pushes, its rim turns), boxes for the panel keys.
Rollers and the knob advance their ridges one phase per step turned; the volume knob moves as one
piece when pushed and rotates its power symbol cumulatively around its free or pushed pivot across
full turns, while START/STOP presses straight inward into its dark socket. The capacitive keys glow
faintly while touched.

Where the car has a telematics box (the default; see [atb.md](atb.md)), its commissioned roof
panel (`overhead.json`) is drawn centred above the cluster: the black assistance button on the
left and the red SOS button on the right, wired in the car to the box, not to the head unit. Both
caps press inward while held and forward raw down/up edges to the emulated box, which starts a
simulated call once held for two seconds (a brief press ends an active call). Whenever ignition is
on, the app draws the matching rest or pressed backlighting overlays over both buttons and lights
the SOS cap's recessed red status indicator.

The artwork's cluster shows example readings from the photos (temperature, radio station,
clock, speed, gear, fuel, trip and odometer, warning lamps). Interactive sessions start parked
and centrally locked with the upper panel dark (`--start` and `--vnc` open directly unlocked
with the ignition on and the lit cluster). Waking the sleeping car with the ignition off (unlocking
or opening the driver's door) first shows a 3 s Citroën welcome splash (`pre-start.json`
`welcomeOrder`: chrome double-chevrons, warm glow, and outlined `CITROËN` wordmark) over the plain
pre-start canvas (with passenger-airbag status, parking-brake lamp, and live trip/odometer), then
wipes the themed header bar across right-to-left with staggered bricks (1.2 s) into the pre-start
prompt (`pre-start.json`: equal frosted pedal and `START` medallions with separate `pre-start-text`
and *"Betätigung der Bremse + START drücken"*), replacing all normal cluster
layers and the LVDS2 navigation pane while leaving the lower touchscreen unchanged. Pressing
START/STOP (interrupting the splash if still running) plays the 2.05 s ignition reveal (fading out
the pre-start screen, sweeping its 10×10 mosaic bricks across the upper display, and fading in the
header, instruments, night backdrop and live readings) together with the 7.2 s ignition self-test
from `cluster-motion.json`: the left-bezel `STOP`/`SERVICE` lamps (`tell-tales` and `tell-service`),
top-left bulb-check row (`recipes.self-test`), and the remaining bottom-strip bulb-check layers in
`recipes.bulbs` (the proximity, seatbelt, alert-ring/glyph, and park-ring/glyph lamps plus the
amber fuel pump and red reserve block, suppressing duplicate normal lamps) extinguish at 3.3 s;
the bottom-left coolant lamp (`bulb-coolant`) extinguishes at 5.5 s; and the transparent lower-left
oil-level / service messages (`recipes.service`: *"Korrekter Ölstand"* and *"Wartung in 14300 km /
oder 6 Woche(n)"*) appear at 0.9 s and clear at 7.2 s while hiding the `km/h` speed unit
(`speed-unit`), cruise-control / speed-limiter indicator, and speed-limit sign. The service readings (oil level, distance and weeks until
service) are fixed for now.
`--start` and `--vnc` skip both the splash and the self-test and open directly on the steady lit
cluster. The app preserves each layer's units, icons and scale bars while replacing the ten
lettering path ranges
from `crates/nactwin/assets/fonts/Cluster-layout.json` with live text fitted in the bundled SIL
OFL 1.1 fonts (`Cluster260-Regular.ttf` for figures and gear, `Questrial-Regular.ttf` for audio
labels). Speed, speed-tape graduations, gear, outside temperature, trip and odometer use the same
`nac_vuc::can::Vehicle` model and parked defaults as the emulated VUC (with ignition synchronized
over the VUC link). The head unit sends audio/radio/media/phone, speed limit and optional
turn-by-turn guidance over CAN. The host BSI sends local time (`0x276`) directly to the cluster
and via the VUC to the head unit; the head unit asks the BSI to set the time with `0x39b`
([cluster.md](cluster.md)). The cluster emits four `cockpit.json` telltale/indicator layers from
live vehicle state across all lit views (including *Minimal* and *Dark* blackout): parking brake
(`cl-brake`, from `Vehicle.handbrake`), blind-spot monitoring (`cl-proximity`, from
`Vehicle.aids.blind_spot`), open driver's door (`cl-doors`, from `Bsi::driver_door_open`), and the
idle speed-limit circle (`cl-speed-limit`, when `Vehicle.settings.speed_advisor` is on and no
numeric limit from CAN `0x1e9` is displayed). Cruise control and the speed limiter replace
`cl-cruise` in place using `cluster-regulation.json` whenever the left-upper `LIMIT`/`0`/`CRUISE`
selector is moved off `0` (while keeping `cl-speed-limit` independent). The four unmodelled
indicator layers (`cl-dipped-beam`, `cl-seatbelt`, `cl-seating`, `cl-passenger`) stay off.

The sidebar's language selection updates the BSI immediately. The cluster reads the same
language the BSI sends to the head unit on CAN `0x260`, including on reconnect. German preserves
the original artwork outlines for the brake prompt, `START` medallion label (`pre-start-text`),
mode names, service messages and *Personal* widgets, while the *Navigation* waiting notice (*Nicht
kartographierter Bereich* / *Unmapped area*) is drawn in Questrial in every language. For English,
the cluster renders the brake prompt, `START` medallion label (`pre-start-text`), mode names and
service messages in Questrial and switches the trip and engine-temperature labels. English wording
is best effort, to be checked against a real English cluster. All other languages currently use
these English labels. The lamps and source abbreviations stay fixed. Media metadata, road names
and navigation video come from the head unit.

Turning the left-lower `MODE` scroll wheel opens the cluster's
right-hand drawer (*Anzeigen, Minimal, Personal, Navigation, Fahrhilfen*; 770 ms staggered brick
animation), moves the highlight bar with an interruptible 183 ms glide or 249 ms wrap, and switches
views with the 1.05 s 6×10 mosaic transition on push or after a 4 s idle timeout. In *Navigation*
when no live LVDS2 picture is shown, active CAN turn-by-turn guidance renders by default (disable
with `--no-cluster-guidance`), falling back to a plain dark field with the
unmapped-area notice (*Nicht kartographierter Bereich* in German, *Unmapped area* in English) when
idle; *Fahrhilfen* shows the full driving-assist road view; *Minimal* hides the speed-tape
graduations, left checkerboard and fuel gauge behind the plain dark left canvas and right-edge dark
mosaic wallpaper; *Anzeigen* shows the themed checkerboard, `Sofortinformationen` trip-computer card
(live range, instant consumption — `---` below 30 km/h — and Stop & Start eco timer, defaulting to
`440 km`, `--- L/100`, `00:00 min:s` when parked) and far-right vertical `tr/minx100` rev tape
(using the 0–5 000 RPM `rev-strip` clipped to `strips.rpm.clip` behind `anzeigen-pointer`; idling at
`875 RPM` when ignition is on and `0` when off). Likewise, the left-pane speed scale uses the
0–210 km/h `speed-strip` clipped to `strips.kmh.clip` behind the fixed red `speed-pointer`.
*Personal* splits the right pane into two `400 × 480` slots configured by CAN `0x2e9` (defaulting
to embedded LVDS2 `Window` *Navigation* on the left and the circular `0..7` `tr/min x1000`
*Drehzahlmesser* on the right before the first `0x2e9`, tracking live RPM with `875 RPM` idle when
ignition is on and `0` when off). Confirming a new pair fades the changed slots over 250 ms. Further
selections take effect when the current fade ends, using the latest pair. If the video
feed stops when removing *Navigation*, the last map texture stays visible until that fade ends.
A single hairline divides the slots. The layered instruments in `personal-widgets.json` retain
their colours across themes. A single background from `personal-background.json` spans both
slots, including *Leer*. Its dark field and sparse hatched tiles follow the theme and stay still
during a change.
The German labels use the original outlines. The other languages use the same lettering boxes
with English as the fallback. The fuel gauge
(`cl-fuel`) renders live fuel level from the simulated vehicle (defaulting to 70 % when parked) in
the four non-*Minimal* views and is hidden in *Minimal* and *Dark* blackout.

Drag the exposed part of the gear lever behind the steering wheel clockwise through
`P / R / N / D / M` or back the other way. The lever resists just past `D`. To enter `M`,
drag at least 88% of the way from `D` to `M` and hold for 320 ms, or pull farther past `M`.
A refused shift leaves the lever at the car's gear.
As in the car, the lever only moves while the car stands and the brake is pressed; between `D`
and `M` it moves freely.

The sidebar's *Autopilot* button hands the car to a driver who follows the route from where the car
is: both pedals are released, the lever goes to `D` if the car stands, and it sets off. That needs
the ignition on. Off, the car is yours; `P`, `R`, `N` and switching the ignition off end it, too. It
keeps to speed limits as people do: mostly closely, now and then up to 10 km/h slower or 20 faster,
never changing abruptly. *Hamburg loop* and a new destination put the car at the start of that route
and, with the ignition on, let it drive.

The sidebar's *Vehicle* section has a fuel slider and live telemetry. The accelerator and
brake control speed independently of steering. With the autopilot on, it keeps steering while
you use the pedals and takes back speed when both are released. Braking pauses cruise
control. Accelerating overrides it until you release the pedal. Odometer, Trip 1/2
(reset by the host BSI on CAN `0x1A9` pulses from `DriveApplication`), fuel level, and the slow
autonomy average stay with the car across unit sleep, stop, or restart for the app's lifetime, while
motion always returns to parked.
Pressing the display-blackout key toggles the BSI's CAN `0x036` `BLACK_PANEL` bit (blanking and
waking the 7" touchscreen cleanly through the firmware's `CBlackPanel` BSI request path) and
animates the cluster between its current view and the *Minimal* dark layout with the 1.05 s
6×10 mosaic transition. Pressing the left-lower ACC following-distance key cycles the target
gap (`Normal` → `Nah` → `Weit`), updating the *Fahrhilfen* road view (with the `Abstandsregelung`
banner), the *Personal* driving-aids widget, or a temporary 4 s right-half split callout over
*Navigation* and other views. Switching the ignition off returns the upper panel straight to the pre-start prompt
(without replaying the Citroën welcome splash) while the comfort CAN bus stays awake; once the bus
enters standby or power is cut, the upper panel goes dark.

The cluster also follows the head unit's active colour theme (`nac_vuc::can::ClusterTheme`). When
preparing a firmware medium, `nac-image` reads each theme's defining touchscreen colours (top-bar
fill, accent colour, and backdrop colour) from the update medium once and caches them beside the
prepared medium image, without shipping theme tables or per-theme cluster artwork. One perceptual
(OKLCH) recolouring rule derives the full cluster palette from those three colours: dark top-bar
themes render a near-black header with an opaque bottom accent stripe while coloured top-bar themes
tint the full header; themes with a chromatic touchscreen backdrop tint the left gauge canvas while
keeping the right pane neutral dark charcoal, and themes with a near-black backdrop keep both halves
dark. Tell-tales, warning lamps (including the ignition self-test's `tell-tales`, `tell-service`,
`recipes.self-test`, `recipes.bulbs`, and transparent white `recipes.service`), the Citroën welcome
emblem, the fuel gauge, graduations, live lettering, and the LVDS2 navigation video stay invariant.
Changing themes while the cluster is lit invalidates only
the themed cluster sprites and replays the 1.05 s 6×10 mosaic brick wipe. Themes 1–4 match real-car
observations; themes 5–8 and recolouring of the pre-start backdrop (`pre-background`) are
**inferred** from the same rule. When no local firmware package is loaded (such as `--vnc` attach
mode), the cluster falls back to the cockpit artwork's built-in blue palette.

## Displays

### Panoramic cluster (12", upper)

A separate ECU that composes its own picture:

| Area | Content | Source in the emulator |
|---|---|---|
| left (driver side) | speed (digital; the analog dial belongs to the cluster's other view), speed-tape graduations, gear (`P`/`R`/`N`/`D`), speed-limit sign, warning and assistance icons | speed, scale numbers (derived from speed) and gear from `nac_vuc::can::Vehicle` rendered in `Cluster260-Regular.ttf`; numeric speed-limit sign decoded from head-unit CAN `0x1e9` (`nac-cluster`, [cluster.md](cluster.md)), falling back to the idle `---` sign (`cl-speed-limit`) when `Vehicle.settings.speed_advisor` is enabled; unmodelled dipped-beam and cruise indicators stay off |
| top bar | outside temperature (vehicle), audio/radio/media/phone source, clock | outside temperature from `nac_vuc::can::Vehicle` (`Cluster260-Regular.ttf`); audio/phone (`0x328` USDT, `Questrial-Regular.ttf` with `cl-radio`'s vector antenna/`FM` emblem for broadcast radio, showing the station name without frequency when RDS PS / DAB text is present) decoded from `/dev/vuc_can` via the VUC link, clock (`Cluster260-Regular.ttf`) from BSI `0x276` (`nac-cluster`, [cluster.md](cluster.md)); unmodelled seatbelt, rear-seat and airbag indicators stay off |
| bottom strip | trip distance, odometer, fuel gauge and warning icons | trip and odometer from `nac_vuc::can::Vehicle` (`Cluster260-Regular.ttf`); fuel gauge (`cl-fuel`) shown as fixed artwork in all views except *Minimal* and *Dark* blackout; parking brake (`cl-brake`, `Vehicle.handbrake`), blind-spot monitoring (`cl-proximity`, `Vehicle.aids.blind_spot`), and open driver's door (`cl-doors`, `Bsi::driver_door_open`) driven by live vehicle state |
| right | navigation map | the NAC's second LVDS output (800×480), rendered directly by `GenKit` via Vivante fbdev-EGL into the second half of `/dev/fb0`; CAN turn-by-turn guidance is shown by default when no live LVDS2 picture is present (`--no-cluster-guidance` to disable) |

Whether and how large the map is shown is the cluster's decision: it requests display modes
(`NoVideo`, `FullScreen`, `PopUp`, `Window`) over CAN `0x2d7` (`cluster-display` on the VUC link,
[vuc.md](vuc.md)), which reach the NAC through the VUC. The dashboard drives that mode from the
cluster's active view (`FullScreen` in lit *Navigation*, `Window` in lit *Personal* when either
slot is configured for *Navigation*, and `NoVideo` otherwise).

### Touchscreen (7", lower)

The NAC's first LVDS output, 800×480. Touching it with the mouse is a finger on the screen: the
app sends it over the machine's touch link to the emulated LVDS back-channel, which reports it
on the driver's input devices as the real screen does ([lvds.md](lvds.md)).

## Panel keys around the touchscreen

Right-hand-drive cars mirror the whole cockpit — steering wheel, cluster and panel — so every
control keeps its place relative to the driver. The German (left-hand-drive) layout:

| Position | Keys |
|---|---|
| far left (driver side) | START/STOP: vehicle, not the NAC; the ignition powers the head unit (see below). Below it rests the smart key fob over the backup reader slot: **Lock** and **Unlock** drive the BSI's central lock (the boot button and mechanical key release are visual only) |
| left column | front demist and rear demist (top), climate (fan/temperature), navigation, media/audio |
| right column | phone, applications, vehicle settings |
| far right | power/volume knob (press = on/off/mute, turn = volume) |
| above the screen | hazard switch: vehicle, not the NAC |

START/STOP drives the simulated BSI's ignition ([`nactwin::bsi`](../crates/nactwin/src/bsi.rs)). As
in the car, it starts only with the brake pressed and does nothing without; stopping needs no brake.
The pedals move whether the ignition is on or not:
interactive sessions start parked and locked (bus asleep, unit off, screens dark) while `--start`
opens with the car unlocked and ignition on. Clicking **Unlock** on the key fob wakes the BSI and
boots the unit silently in `VisualOff` (upper panel on the pre-start prompt, touchscreen dark) so
pressing START/STOP afterwards brings up the live HMI in roughly a second once pre-wake completes;
clicking **Lock** with the ignition off locks the car, asserts `DMD_EXTINCTION_MEDIA`, and sleeps
the bus through the BSI lock-sleep delay (1 minute), while clicking **Lock** with the ignition on
does nothing, as on the car. Switched on directly, START/STOP unlocks and boots the installed
firmware (or the one dropped next) and lights the cluster; switched off, the upper panel returns to
the pre-start prompt while the car stays awake
(going dark once the bus sleeps or power is cut) and the BSI reports `ETAT_PRINCIP_SEV = 0` over the
VUC link. By default (`OPTION_SHUTDOWN_MEDIA_EVO` off, matching the car this emulation follows,
where the radio goes off at ignition off), the VUC moves the head unit straight to `VisualOff`
(screens blank, audio muted, Linux still running in memory) while the BSI keeps the comfort CAN
bus awake for its sleep delay (inferred / emulator choice: 3 minutes unlocked, 1 minute once
centrally locked). Switching START/STOP back on before the bus sleeps resumes instantaneously
without rebooting; once the BSI sleep timer expires (or **Sleep bus now** is clicked in the
sidebar), the BSI sends `PHASE_VIE = switch-to-standby` (1 s, emulator choice) then `standby`, the
VUC runs the normal shutdown (`01 02 01`, 100 s + 13 s LVDS down), and the app flushes guest
storage and stops QEMU once `power off` arrives ([vuc.md](vuc.md#ignition)). While the unit is off
or hasn't switched its outputs on, its screens are dark; the app's own messages are in its
sidebar.

Holding START/STOP while parked does nothing further: in the real 2017 C4 Grand Picasso II, a
~3 s hold is only an emergency engine shutoff while moving without the brake pedal or neutral
(verify on the car), and never cuts 12 V battery power to the head unit. To cut power without a
shutdown (for example to recover a hung unit or simulate pulling the battery terminal), use
**Disconnect battery** in the sidebar's **Vehicle** section.

Pressing the power/volume knob flips `CDE_M_A_RADIO` in CAN `0x036`: with the
ignition on it reaches Linux on `/dev/vuc_key*` (mute/standby); while parked and asleep it wakes
the bus and boots the unit into `UserOn`; with the ignition off and the bus awake it toggles the
head unit between `VisualOff` and `UserOn` (or shows the 7 s power-save pop-up and returns to
`VisualOff` while power save is active). Emulator limit: because the real VUC's CAN
keep-awake request to the BSI is not yet identified, the simulated BSI still sleeps the bus after
3 minutes unlocked (1 minute locked), capping both after-run and ignition-off knob playback at 3
minutes.

Closing the app window while a machine is running asks the VUC for its real fast shutdown without
SPY (`01 11`, 12 s limit) and waits for `power off` before flushing guest storage and stopping
QEMU. Clicking close a second time cuts the power immediately.

Panel keys and the knob reach the NAC through the VUC's key channel, `/dev/vuc_key` (the HMI)
and `/dev/vuc_key2` (the audio system adapter: volume, mute, standby): key events with the key's
HNet code and the kind of press, and rotary steps. The app sends raw down/up edges to the
emulated VUC, which classifies press durations live at the real VUC firmware's 50 ms scan
thresholds ([vuc.md](vuc.md)).

## Vehicle controls (sidebar)

The sidebar's **Vehicle** section exposes the car-owned BSI inputs (all backed by the same
`nac_vuc::can::Vehicle` state shared with the cluster and VUC):

- **Driver's door open**: opening the door while parked wakes the bus and boots the unit silently
  into `VisualOff`; opening it with the ignition off while awake asserts `DMD_EXTINCTION_MEDIA` on
  CAN `0x036` (latched until the next ignition on, ending radio after-run when
  `OPTION_SHUTDOWN_MEDIA_EVO` is enabled).
- **Central lock**: mirrors the cockpit key fob's lock state; locking with the ignition off asserts
  `DMD_EXTINCTION_MEDIA` and shortens the BSI bus sleep delay from 3 minutes to 1 minute (inferred
  / emulator choice), while locking is unavailable with the ignition on; unlocking while parked
  wakes the bus and boots silently into `VisualOff`.
- **Power save** (`ETAT_RESEAU_ELEC` in CAN `0x236`) activates after 30 cumulative minutes
  with the ignition off and the bus awake. Bus sleep pauses the timer. Switching on the ignition
  clears power save and resets the timer. Toggle here to enter or clear it immediately for testing.
- **Sleep bus now**: shown while ignition is off and the bus is awake alongside the remaining
  sleep countdown, triggering `PHASE_VIE = switch-to-standby -> standby` at once.
- **Disconnect battery** / **Reconnect battery**: cuts 12 V power immediately with no shutdown
  (as disconnecting the car battery does; the firmware only sees its supply voltage drop before
  QEMU stops, and unsaved state may be lost). While disconnected, all electrical vehicle controls
  are inert and the button flips to **Reconnect battery** alongside a **"Battery disconnected"**
  notice in the sidebar and status bar; reconnecting restores parked `Standby` so the car and head
  unit can cold-start normally. Disabled when attached to an external emulator via `--vnc`.

## Steering wheel

Drag the rim to steer up to 558° in either direction (3.1 turns lock to lock). Turn clockwise
to steer right. At a standstill the car keeps the angle where you let go. The buttons move
with the wheel. To keep them upright between drags, clear **Steering wheel turns with the car**
in the sidebar. This saved preference changes only the drawing. Grabbing the rim always
starts from the car's actual steering angle.

Two control pods with buttons, two rockers, three continuous detent scroll wheels and one
three-position latching selector (positions and behaviour from the car):

| Pod | Controls | Owner |
|---|---|---|
| left, upper | speed limiter / cruise control: `+`/`−` rocker, `\|\|` pause/resume, `LIMIT`/`0`/`CRUISE` 3-position latching switch (plus push), `MEM` | engine ECU (simulated in `Bsi::regulation`: `LIMIT` 30–180 km/h and `CRUISE` 40–180 km/h, `±1 km/h` short press / `±5 km/h` hold, `\|\|` pause/resume, `MEM` memorized speeds; rendered on the cluster via `cluster-regulation.json`) |
| left, lower | ACC following-distance button, `MODE` scroll wheel (turn + push), display blackout ("Dark") button | ACC distance: cluster (cycles `Normal` → `Nah` → `Weit` across *Fahrhilfen*, *Personal*, and the 4 s split overlay); `MODE` wheel drives the cluster's view drawer and mosaic transitions; blackout: vehicle BSI (toggles CAN `0x036` `BLACK_PANEL` to blank/wake the 7" touchscreen and plays the cluster's 1.05 s mosaic transition to/from *Minimal*) |
| right, upper | voice command (`wheel-voice`), `+`/`−` volume rocker (`wheel-volume-up`/`wheel-volume-down` — sole wheel volume control), stored-stations scroll wheel (`wheel-audio` + push `wheel-audio-ok` for `SPEICHER RADIO`), `LIST` (`wheel-list`) | NAC |
| right, lower | `SRC` (`wheel-source`), source-selection scroll wheel (`wheel-menu` + push `wheel-menu-ok`, active while the `SRC` list is open), phone (`wheel-phone`) | NAC |

The `+`/`−` on each upper pod are one rocker, pressed at either end; the keys of the lower pods
run along the pod's slanted outer edge. On all four thumbwheels, scrolling the mouse wheel or
dragging vertically past the drag threshold turns the wheel (or steps the clamped `LIMIT`/`0`/
`CRUISE` latch), while clicking without dragging or scrolling pushes it inward (`push-*` pose while
held over the control, emitting its push key on mouse-up inside the control; scrolling while held
or releasing outside cancels the push).

The NAC-bound controls arrive like the panel keys: CAN → VUC → SPI → `/dev/vuc_key*`.

## Serial console

A laptop in front of the steering wheel's lower half shows the head unit's debug UART, as if it were
plugged in with a serial cable: boot messages and a root shell. A click on its screen gives it
the keyboard (a frame marks it), a press elsewhere in the cockpit takes it away; the mouse
wheel scrolls back, a drag selects for copying. The app's "Serial console" button
enlarges it over the cockpit; `--console` does so as soon as the unit starts.

Click the top bezel to fold the laptop down and reveal the pedals. Click the thin lower edge to open
it again. At the first start it is closed; the app remembers its position in `settings.json`
(`laptop_closed`). The console keeps running with the lid closed. Press the accelerator or brake and
drag up to increase pressure, down to ease off. Letting go holds the setting. Pressing the other
pedal releases the first. Below 20% the brake eases into a soft stop at 8% for creeping. Pull
farther down to release it. The left and right paddles request one downshift and upshift per pull.
Only their exposed parts respond. The picture follows your foot even when the limiter reduces engine
power. With both pedals released it shows automatic acceleration and braking. Covering the window or
losing focus ends a drag and keeps the selected pressure.

## Standalone app (`make dist`)

`make dist` builds a single portable `nactwin.exe` (or `nactwin`) with the emulator's runtime
folder embedded as a compressed archive. The embedded runtime carries the x86-64 guest kernel
(`kernel`), its kernel modules and index under `payload/`, `nac-init`, the static `qemu-arm`
interpreter, the emulated components' guest daemons and graphics libraries, and QEMU, which `make`
builds with only the parts the machine uses, with its libraries, licences, boot ROMs and keymaps
(see [emulator.md](emulator.md#qemu)).

Copied to a clean folder on Windows with no `make` or WSL installed, `nactwin.exe` unpacks its
embedded runtime once into `nactwin-data/runtime/<id>` beside the executable and boots the
head unit's x86-64 VM under WHPX (or KVM on Linux). If host hardware virtualization is missing
or disabled, the app logs and displays the platform setup hint in the sidebar on startup and
when starting the head unit (on Windows, enabling the Windows Hypervisor Platform optional
feature and restarting).

## Data folder

Everything the app writes is in one folder: the unpacked runtime, the prepared firmware and its
keys, the emulated unit's storage, the settings and the logs. These documents call it
`nactwin-data`.

- **By default** it is `nactwin-data` beside the executable, on every platform.
- **As a Mac app bundle** (`nactwin.app`) the app uses `~/Library/Application Support/nactwin`.
  Files added inside the bundle would break its signature, and macOS may run a downloaded app from a
  read-only copy. The same program outside a bundle keeps its data beside itself.
- **If the executable's folder can't be written**, it is the platform's folder for application data:
  `%LOCALAPPDATA%\nactwin\data` on Windows, `~/.local/share/nactwin` on Linux, and the folder above
  on a Mac.
- **`--data-dir <dir>`** takes precedence over all of these.

To remove everything, quit the app and delete that folder and the executable or the app. In the
Mac's Finder, Go > Go to Folder opens the path above.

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

A CarPlay key and certificate of the user's own, dropped onto the window, go into the data folder
(`nactwin-data/carplay`) for the unit's authentication chip ([carplay-chip.md](carplay-chip.md)).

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

## Settings

The button at the top of the right sidebar collapses it to a thin strip. Press `<`
to expand it again. Below 1024 logical points the sidebar starts collapsed to make room for the
cockpit. Expanding it at that width keeps it open in narrow windows for the rest of the run
unless collapsed again. Resizing alone never changes the saved preference.

User settings that outlive a run live in `nactwin-data/settings.json`. The sidebar edits them and
saves the file atomically (writing a temporary file in the same folder and renaming it into place);
it can also be edited by hand. Missing keys keep the unit's defaults, and unknown keys are reported
as an error so typos aren't silently ignored.

```json
{
  "place": {
    "latitude": 50.1109,
    "longitude": 8.6821,
    "altitude": 112
  },
  "language": "german",
  "radio_sound": true,
  "road_traffic": true,
  "watchdog": "reset",
  "clock_offset_minutes": 0,
  "shutdown_media_evo": false,
  "expose_ssh_lan": false
}
```

| Key | Default | Meaning | One-run override |
|---|---|---|---|
| `show_sidebar` | `false` | Show the sidebar at 1024 points or wider. Only the sidebar button changes this setting. | — |
| `real_weather` | `true` | Fetch the outside temperature for the GPS position. | — |
| `fixed_temperature` | `20` | Outside temperature in °C with real weather off or before the first reading (−40 to 87). | — |
| `place` | Hamburg loop | Saved GPS position for free driving (without it the car starts on the bundled 70.5 km Hamburg loop). | `--place <lat>,<lon>` |
| `place_city` | omitted | Estimated city shown with an IP-based GPS position. | — |
| `geocode_url` | omitted | Optional Nominatim-compatible address lookup base URL. | — |
| `route_url` | omitted | Optional OSRM-compatible car routing base URL. | — |
| `language` | `"german"` | Display language shared by the cluster and the head unit. Choose it in the sidebar. | — |
| `radio_sound` | `true` | Play the tuned station's live stream on the PC's default output device at the unit's volume ([broadcast.md](broadcast.md)) | `--radio-sound speakers\|off\|<file.wav>` |
| `road_traffic` | `true` | Simulated traffic around Hamburg, which the NDR stations and Deutschlandfunk report over RDS-TMC ([broadcast.md](broadcast.md#simulated-traffic)); `false`: clear roads | — |
| `watchdog` | `"reset"` | What the emulated VUC does when the unit's lifesign stops or a VUC power timeout expires: `"reset"` resets the unit as in the car, `"log"` only reports it | `--watchdog reset\|log` |
| `clock_offset_minutes` | `0` | Car clock adjustment relative to PC local time. The head unit sets it via `0x39b`. Use **Reset clock to PC time** in the sidebar to clear it. | — |
| `shutdown_media_evo` | `false` | VUC option `OPTION_SHUTDOWN_MEDIA_EVO`: keeps the head unit in `UserOn` after ignition off until the driver's door opens, the car locks, power save activates, or the simulated BSI's 3-minute bus sleep timer expires (emulator limit: the VUC's CAN keep-awake request to the BSI is not yet identified; applies immediately over the VUC link) | — |
| `expose_ssh_lan` | `false` | When **Start SSH forwarding** is pressed in the sidebar, bind the forwarded SSH port on all interfaces (`0.0.0.0`) instead of `127.0.0.1` only. Nothing is forwarded automatically at start; forwarding starts and stops at runtime over QMP without restarting the head unit. Warning: the rooted unit accepts root login with no password. Unavailable (and greyed out in the sidebar) under `--no-atb`. | — |

Without a saved `place` or `--place`, the car starts at the beginning of the bundled 70.5 km
Hamburg loop (`Ring 2, A 1, A 7, Elbtunnel, Elbchaussee`), which the autopilot drives lap after
lap. The sidebar combines **Place / Start** with an optional **Destination**, both confirmed with
Enter: entering a place alone parks the car there for free driving, entering a destination fetches
a car route and puts the car at its start, and **Hamburg loop** returns to the bundled loop. A
restarted or woken head unit finds the car where it stands. The radio uses the local stations from
the bundled transmitter catalogue or `nactwin-data/broadcast/transmitters.tsv` if present.
A new place or **Hamburg loop** clears the city.

**Real weather** fetches the outside temperature from [Open-Meteo](https://open-meteo.com/)
every 15 minutes while the head unit runs, for the GPS position rounded to 0.1° (about 10 km).
The sidebar identifies the fixed value while the unit is not running and until a reading
arrives. If a refresh fails, the last reading for that place stays in use.

**Use my IP-based location** makes one HTTPS request to `ipwho.is` only when clicked. The
service estimates your city and coordinates from your public IP address. The app saves the
city and GPS position rounded to 0.1° at sea level for the next start and later boots.
A failed lookup leaves the position and active route alone. **Hamburg loop** restores the default
Hamburg loop. See [Dashboard network requests](../README.md#dashboard-network-requests).

Command-line overrides apply only to the current run and are never saved back to `settings.json`;
`--quiet` silences the unit's own sound cards for that run too. Changes to `place`, `radio_sound`,
and `watchdog` apply from the next start; `language` and `shutdown_media_evo` apply immediately
over the live VUC link, `road_traffic` immediately over the radio link, and `expose_ssh_lan`
applies the next time **Start SSH forwarding** is pressed.

## Logs

The log says where the simulated car drives, a typed address included, and stays on this computer.
The app writes its `log` output (UTC timestamps, level, module) synchronously both to stderr (for
terminal runs) and to one unbuffered file per run in `nactwin-data/logs/`, named by UTC start time
(`nactwin-YYYY-MM-DD_HH-MM-SSZ.log`). Panics are logged to the same file before the default panic
hook runs, and writing directly without a background queue keeps the last lines before an abort or
kill. Because `env_logger` writes through a pipe target, stderr output is plain text without ANSI
colours (keeping the log file free of escape sequences). Only the last 10 runs are kept, and each
file is capped at 4 MiB (once full, a truncation notice is written and further entries go to stderr
only).

The emulator's own logs (QEMU, the serial console, emulated components) stay in the machine's run
folder (`nactwin-data/machines/default/run/`). The sidebar's **App logs** and **Machine logs**
buttons open either folder in the file manager.

## Activity lights

The status bar has a light for each emulated device the running machine has, like a disk's LEDs:
two dots and a label. The green dot glows when data comes from the unit (read from storage, or
sent by the unit over a link), the amber one when data goes to it (written, or sent to the unit),
and both fade within 0.4 s. A tooltip shows each way's rate and total.

| Light | Device | Counted by |
|---|---|---|
| NAND | the NAND drive (UBI: the root filesystem and the unit's state) | QEMU's block statistics (`query-blockstats` over QMP, every 250 ms): requests and bytes |
| eMMC | the eMMC drive, where the machine has one | the same |
| VUC | the VUC link ([vuc.md](vuc.md)) | the app's connections to it, counted together: the controls' while the unit runs, then the fast shutdown's: messages and bytes |
| Touch | the touch link ([lvds.md](lvds.md)) | the app's touch link (the same link client as the controls'): messages and bytes |
| ATB | the telematics box ([atb.md](atb.md)): USB, its network, MQTT | the box's links: packets, frames and bytes each |
| UART | the serial console | the app's console link: bytes |

The links count as they go (an atomic add, nothing else); a monitor thread reads the counts every
100 ms and wakes the window only when one changed, so an idle machine costs no frames. Another
thread asks QEMU for the drives' statistics, so a slow answer doesn't hold up the links. Frames
come quickly only while a light fades; once the counts stand still, one more frame at the end
of the rate window shows the rates falling to nothing.

## Vehicle state the dashboard simulates

Ignition/wake, driver's door, central lock, power save, BSI after-run sleep, speed, gear,
reverse (rear camera and park assist), outside temperature, climate state, lights/brightness, plus
the cluster's display-mode requests. These go to the NAC as the vehicle signals it expects from
the VUC.
