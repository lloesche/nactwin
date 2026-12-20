# Touchscreen LVDS back-channel

The 7" touchscreen hangs on the head unit's first LVDS output (see [hardware.md](hardware.md)).
Besides the picture, the cable carries a UART link both ways: the head unit sends the display its
settings (brightness, mode, lifecycle phase, defect handling), and the display answers with its
state, its defects and, every 10 ms, the fingers on its panel. Continental's kernel module
`lvds_ts.ko` ("LVDS Touch Screen Driver") runs the link. The unit loads it before systemd
starts (`early-init.sh` runs the module loader, `modules-load.d/ovip-ssw.conf` lists it). It
gives the firmware:

- `/dev/lvds_ts`, a misc device to drive the display;
- three input devices for the touches.

Touch therefore travels the same link as the display's control, and the emulator provides both
as one component.

All of the following comes from the root filesystem of firmware 21.08.90.52: disassembly of
`lvds_ts.ko`, the compositor `winston`, `DispMgrDaemon` and `libNodeStateMachine.so`, plus their
configuration.

## Touch on the unit

### The display's frames

Every 10 ms the display sends an *Info_Tactile* frame. Info_Tactile takes ten of the twenty
5 ms slots of the driver's message schedule (`CalculateTTR_InfoTactile`). A frame carries:

- up to five contacts, each in a fixed finger slot for as long as it touches (a 51-byte frame;
  a single-touch display sends a 12-byte frame with one contact);
- per contact, 12-bit coordinates in an 800 × 800 space spanning the panel, `y` counted from
  the bottom;
- 800 and 4095 mark a coordinate as invalid.

The touch simulation's default resolution is 800 × 800 as well (`guTouchSimDisplayXResolution`
and `guTouchSimDisplayYResolution`).

### The input devices

`lvds_touchscreen_init` registers three devices: "Continental Local Gestures", "Continental
Global Gestures" and "Continental Handwriting". Each has:

- `input_mt_init_slots(dev, 5, INPUT_MT_POINTER | INPUT_MT_DROP_UNUSED)`;
- `ABS_MT_POSITION_X` and `ABS_MT_POSITION_Y` of `0..=799`;
- no `phys`, an all-zero id and no parent device.

From the pointer flag, the input core adds:

- `EV_SYN`, `EV_KEY`, `EV_ABS`;
- `BTN_TOUCH` and `BTN_TOOL_FINGER` up to `BTN_TOOL_QUINTTAP`;
- `ABS_X` and `ABS_Y` of `0..=799`, `ABS_MT_SLOT` of `0..=4` and `ABS_MT_TRACKING_ID`;
- `INPUT_PROP_POINTER`. `INPUT_PROP_DIRECT` is not set.

udev links the devices by name (`60-persistent-touchscreen.rules`) to `/dev/input/localgestures0`,
`globalgestures0` and `handwriting0`. Their nodes belong to group `plugdev`, mode 0660
(`11-restrict.rules`).

### From frame to events

What `SendCoordsToKernelInputCore` does with each frame:

- **Valid contacts.** A contact counts while the driver manages touch commands
  (`manageTouchScreenCommands == 1`), which it stops doing when the display is switched off.
  Its position is reported as `x` and `800 - y`.
- **Handwriting** gets every frame at once.
- **Look-ahead.** Each frame also enters a ten-frame look-ahead. The frame leaving it goes to one
  of the gesture devices, 90 ms late. The device is chosen when a touch begins and kept until a
  frame without contacts:
  - **Global Gestures** if a frame of the look-ahead has three fingers or more;
  - **Local Gestures** otherwise.
- **Reporting.** A device reports the whole frame:
  - every finger slot, with `ABS_MT_SLOT`, the slot state (a new tracking id, or -1) and the
    position;
  - `input_mt_sync_frame`, whose pointer emulation sends `BTN_TOUCH`, the finger-count tools,
    and `ABS_X`/`ABS_Y` of the oldest contact;
  - `input_mt_report_finger_count`;
  - `SYN_REPORT`.

### Who reads the devices

- **Compositor.** `winston` opens the devices named in `/etc/wayland/compositor.conf`, with its
  udev plugin removed:
  - `input[1] = /dev/input/localgestures0` is seat 1, the HMI's: its Qt clients run with
    `WL_SEAT_FILTER=1`;
  - `input[2] = /dev/input/handwriting0` is seat 2, phone projection (`oip-pi-androidauto-service`
    sets `WL_SEAT_FILTER=2`);
  - `ignore-evdev` lists `globalgestures0` and `keys0`.
  It reads the devices through `mtdev`. At a device's first event it maps the device's full
  `ABS_MT_POSITION` range onto the box of all its outputs: a position `v` lands at
  `v · (size - 1) / 799` on a box of `size` pixels. An `input-transform[<device>]` setting, which
  the firmware doesn't use, replaces that mapping. The unit's compositor has one output, the
  touchscreen.
- **HMI.** `HMIInternalApplication` opens `/dev/input/globalgestures0` itself.

### The `/dev/lvds_ts` device

- **Registration.** It is a misc device with a dynamic minor. `12-restrict-ovip.rules` gives it
  to group `stdOVIP`, mode 0660, which is the display manager's group.
- **Read, poll and write.** Read returns nothing and poll finds nothing. Writes are touch
  simulation commands:
  - `b,<n>`: only simulated touches count;
  - `c,1,<x>,<y>`: the simulation's resolution;
  - `d,<s>,<x>,<y>`: one finger, through the frame path;
  - `e,…`: five fingers, through the frame path;
  - `a,…`: reported at once, bypassing the look-ahead: on Handwriting slot by slot, each slot
    followed by its own report, then on Global Gestures (three fingers or more) or Local
    Gestures.
  The numbers go into the frame as they are, with `y` counted from the bottom as from the
  display. The resolution only bounds them, so a resolution above 800 lets through positions
  the display never reports (`d,1,900,900` comes out at `y = 800 - 900`). The diagnosis service
  `DiagSvcTsw` writes `d` commands.
- **Ioctls.** The ioctls are `'t'` commands. Many of their numbers don't encode how the argument
  is passed. Some pass a value directly under an `_IOW` number, some `_IOW` getters write back,
  and one copy of 3600 bytes sits under a 4-byte number.

Users of the ioctls:

- **Display manager** (`DispMgrDaemon`, `ovip-core-ssw-display-manager.service`, systemd watchdog
  9 s):
  - at start, it checks that the driver is alive;
  - it then sets the brightness, lifecycle phase, defect storing, communication-off, MUX
    supervision and EMI calibration;
  - three threads block in supervision ioctls: display defects, missing display answers, and
    line faults;
  - a watchdog thread reads the scheduler timer tick every second and gives the driver up
    for dead if it stops advancing.
- **Lifecycle manager** (NodeStateManager, `SendLVDS_Command`):
  - display mode 1 (on) and 2 (off);
  - supply degradation on and off;
  - at shutdown, "display power off". That last command also ends touch reporting.
- **Trace tools** (`lvdstraceapp`, `FilterSetterLVTR`): read the driver's trace ring and error
  array and set trace filters.

Not touch, but also over the link: the driver passes display diagnosis between the display and
the VUC (`/dev/vuc_lvds`, a gateway to the INC sockets `/var/run/INC/LVDS.*`) and reads `/dev/vuc_dia`.

## In the emulator

The component has three parts, each replaceable on its own:

| Part | Where | What |
|---|---|---|
| devices | `nac-lvdsd`, a guest daemon ([`guest/crates/nac-lvdsd`](../guest/crates/nac-lvdsd)) | creates `/dev/lvds_ts` with CUSE and the three input devices with uinput, under the driver's names and with its capabilities, and the touch link's port; started by `nac-emu-lvds.service` after udev and before the lifecycle manager, the compositor and the display manager ([`nac-image::emulation`](../crates/nac-image/src/emulation/lvds.rs)), it reports ready once udev has linked the input devices |
| behaviour | [`nac-lvds`](../crates/nac-lvds) | the display's panel scanned every 10 ms ([`panel`](../crates/nac-lvds/src/panel.rs)), the driver's touch path ([`touch`](../crates/nac-lvds/src/touch.rs)), `/dev/lvds_ts` answering as the driver of a connected, healthy display ([`device`](../crates/nac-lvds/src/device.rs)) |
| the finger | the host, over the **touch link** | a virtio serial port (`nac-lvds`) served by QEMU on a loopback TCP port, carrying a line protocol ([`nac_lvds::protocol`](../crates/nac-lvds/src/protocol.rs)) |

With the back-channel present, the display manager and the LVDS tracer run; they are no longer
masked (see [Failures](emulator.md#failures)).

### Touch

**Events.** The touch path produces the events a client of the real devices reads. It applies
the driver's rules and the input core's filtering:

- unchanged values are dropped;
- `ABS_MT_SLOT` is sent only before a slot that changes.

The daemon writes these events to the uinput devices, so the compositor reads the same stream it
reads on the unit, 90 ms gesture delay included.

**Scanning.** The panel is scanned while a finger touches and until the look-ahead has drained;
then the daemon idles. A tap that begins and ends between two scans is still reported, in one
frame.

**Mapping.** The host sends output pixels. The panel reports each pixel at the middle of the
device values the compositor maps onto it, in its 800 × 800 space with `y` counted from the
bottom, as the display does; the driver turns `y` back. Every pixel round-trips through the
driver and the compositor, and every reported position stays within `0..=799`: the panel's `y`
is never 0, which the driver would report as 800.

**The compositor's outputs.** The emulated compositor runs with a single Wayland output covering
the touchscreen's left half (`0, 0, 800, 480`) of the 1600×480 `/dev/fb0` framebuffer, matching
the unit's single-output compositor so touch devices map directly onto the touchscreen without an
`input-transform` override. The navigation engine (`GenKit`) renders the cluster's LVDS2 feed
directly into the right half (`800, 0, 800, 480`) of `/dev/fb0` through `soft-gpu`'s Vivante
fbdev-EGL entry points.

**Unknown.** The firmware doesn't reveal the display's own touch calibration. The emulated panel
is linear and spans the screen exactly. A real panel may differ by its calibration.

### `/dev/lvds_ts`

**Device.** The device asks the kernel for unrestricted ioctls and moves each command's data as
the driver does.

**Getters** return the values of a healthy unit:

- driver alive;
- link up and first connection made;
- no line faults, no defects, info-tactile OK;
- the lifecycle state, which is 3 after "display power off".

**Watchdog.** The driver's monotonic timer fires every 5 ms. The counter starts at zero
on the first expiry and wraps at `INT_MAX`. The driver publishes the full counter. The
firmware reduces it modulo 20 only to look up the message to send in the schedule.
The emulator derives the same counter from monotonic elapsed time. The table position
repeats every 100 ms. If the driver returned that position, the display manager
could see the same value after one second and on all ten retries five seconds apart. The display
manager would then stop feeding its own service watchdog.

**Supervision waits.** They block until interrupted: a healthy display never changes their state.

**Setters.** Settings for the display are kept and logged (`journalctl -u nac-emu-lvds`). Display
mode (`sleep`, `on`, `off`) and display power (`on`, `off`) are forwarded over the touch link so
the host keeps the cockpit's touchscreen dark while the panel is off (e.g. during a silent
`VisualOff` pre-wake) and replayed on reconnect. "Display power" on and off also starts and stops
touch reporting, as in the driver. The simulation commands work as on the unit.

**Unknown commands** get `EPERM`, the driver's answer while the link is up.

**Not emulated:** the display-diagnosis gateway to the VUC (`/dev/vuc_lvds`, `/dev/vuc_dia`),
whose VUC channels the emulated VUC doesn't serve, and the i.MX6 serializer/deserializer UART
`/dev/ttymxc4` (omitted like the Bluetooth/Wi-Fi chip's `/dev/ttymxc1`, see
[bluetooth-wifi-chip.md](bluetooth-wifi-chip.md)); the display manager logs one open error on
startup and exits that helper thread without affecting display output.

### The touch link

Text lines, one message each. Both sides start with `hello 2`: the host when it connects, the
guest when it starts and in answer to the host's. Immediately after `hello 2` and whenever the
firmware changes display mode or power, the guest sends an atomic
`display <unset|sleep|on|off> <on|off>` snapshot (mode, then power). The host sends the fingers on
the screen whenever they change, in output pixels:

```text
$ ncat 127.0.0.1 <touch port>
hello 2
hello 2
display on on
touch 0:400,240
touch 0:410,240
touch
```

`touch` with no fingers lifts them all. A host that goes away (the connection to the touch port
closes) lifts its fingers too, as a hand leaving the screen does: nothing stays pressed, and the
display's scanning comes to rest.

The dashboard app is one such host. Touching the cockpit's screen with the mouse is one finger.
The app sends touches only once the guest has greeted it, so touches made while the unit boots
are lost, as they are on a unit whose driver isn't loaded yet. They are never played back later.
