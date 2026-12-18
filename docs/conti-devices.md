# Continental's kernel devices

The unit's kernel (Linux 3.10.17-rt12, i.MX BSP) has three devices of Continental's built in that
the firmware uses and a stock kernel lacks: the kernel trace buffer, the telematics box's USB
supervision and the watchdog proxy. The emulator's kernel has them as drivers of ours, each in a
patch of its own, the same devices with the same behaviour as far as the firmware can tell.

Everything below is from the unit's kernel image (its symbols, its disassembly, its configuration
and the device tree of the update's boot fragments) and from the root filesystem of firmware
21.08.90.52.

| Device | Unit (`CONFIG_…`) | Emulator | Used by |
|---|---|---|---|
| `/dev/conti_kmod_tracing` | `CONTI_DLT_TRACING` | [`conti-kmod-tracing.patch`](../emu/kernel/conti-kmod-tracing.patch), `drivers/char/conti_kmod_tracing.c` | `rtprouter` (its kernel trace thread) |
| `/dev/conti_usbdiag` | `USB_CONTIDIAG` | [`conti-usbdiag.patch`](../emu/kernel/conti-usbdiag.patch), `drivers/usb/misc/conti_usbdiag.c` | `TelematicBoxManagerSvc` (`DTCDriverObserver`), the sensor framework's `libUsbPlugIn` |
| `/dev/watchdog` | `CONTI_WATCHDOG_PROXY` | [`conti-watchdog.patch`](../emu/kernel/conti-watchdog.patch), `drivers/watchdog/conti_wdog.c`; the VUC's side in `nac-vucd` | systemd (`RuntimeWatchdogSec=10`), `libssw-IWatchdog` |

The firmware's udev rules give the devices their access: `conti_kmod_tracing` and
`conti_usbdiag` to the group `stdOVIP` (0660, `12-restrict-ovip.rules`), the watchdog's `disable`
attribute to the user `lcnsm` (0660, `11-restrict.rules`, matching the platform driver
`conti-wdog-proxy`).

## The kernel trace buffer

Continental's kernel code writes printk-like lines with `kmod_printk()`, `kmod_vprintk()` and
`kmod_trace_internal_l()` (exported) into a buffer of 1 MiB; the firmware's trace router reads
`/dev/conti_kmod_tracing` (class `conti_kmod_tracing`, a dynamic major, minor 0) and forwards the
lines to its logs. On the unit the USB supervision traces there; the VUC link driver `ntw.ko`
and the USB diagnosis module do too.

- **Lines.** `[<sec>.<fraction>:cp <cpu>:th <pid><func>:<line>:]<message>\n`: the seconds since
  boot (`%5lu`), the fraction to `timeprecision` digits (6), the CPU and the process, each while
  switched on (they are), the caller when it named itself (`kmod_trace_internal_l`). The message
  keeps its printk level (`\x016…`): the unit formats the whole format string. A message passes
  if its level is at most `debuglevel` (6) and, while a filter is set, if it starts with one of
  the filter's prefixes (up to five, nine characters each) and is longer.
- **Reads** return what the buffer holds, up to the size asked for, as a byte stream; they block
  while it is empty, and a non-blocking reader reads 0 bytes. There is no `poll`. When the buffer
  is full the oldest bytes make room.
- **Writes** of up to 100 bytes are commands, `key=value` separated by `;`, answered with lines
  in the buffer: `debuglevel=1..7` (anything else sets 6 and fails),
  `timestamp`/`processorid`/`processpid=on|off`, `debugfilter=a|b|…` or `off`, `flushbuffer`.
  The unit's `timeprecision` takes no value: with one it fails and changes nothing, without it
  resets the precision to 6 and fails. A failing command ends the list; the write returns its
  offset, or `-EINVAL` for the first.
- **Boot parameters** `kmod_tracelevel=` and `kmod_tracefilter=`. The unit registers them
  without the `=`, so there the value never arrives and the level is always 6; the emulator's
  take it.

The emulator's driver differs only where the unit's has faults: a write longer than 100 bytes
overflows the unit's stack buffer, and its timestamps come from the boot CPU's clock (here the
local one).

`rtprouter` opens the device in a loop and reads it; without the driver it retried about seven
times a second.

## The USB supervision

The telematics box (ATB, see [atb.md](atb.md)) hangs off the unit's USB host behind an SMSC
USB2530 hub (`0424:2530`), whose port 3 carries the box and whose GPIOs switch that port's power.
The supervision watches the box and tells the firmware, which raises diagnostic trouble codes
(DTCs); the firmware tells it the vehicle's state for the box.

**Watching USB.** The driver takes the USB monitor's hooks (`usb_mon_register`, the hooks
`usbmon` uses; the unit has `usbmon` as a module, never loaded) and marks every bus monitored,
including buses added later. A completed `GET_DESCRIPTOR` (`80 06`) to a device whose product id
is `01xx`, `02xx` or `ffff` is an ATB being
enumerated; every failed transfer of one counts as an error.

**Enumeration.** A new box is added to the supervised devices (a product id `01xx` or `ffff` is
built for high speed, `02xx` for full speed) and has 2 s to be configured with every interface
bound to a driver. If it is:

| Speed | DTCs |
|---|---|
| high, at most 3 enumerations | `FULL_SPEED` absent, `LINK_DISABLED` absent |
| full, a full-speed box (≤ 3) or a high-speed one (≤ 6) | a high-speed box: `FULL_SPEED` present and its warning; `LINK_DISABLED` absent |

and the enumeration count starts over. If it isn't, the port's power is cycled. A box enumerated
again after more than 3 (full speed) or 6 (high speed) cycles is switched off for good:
`LINK_DISABLED` present and its warning. With no box at all 15 s after the start, the same
(vendor and product 0). A high-speed box at its third enumeration is to be held at full speed
(the i.MX host port's `PFSC` bit).

**Monitoring.** The box's vendor interface (class, subclass, protocol `ff`) binds to the driver
(`usbdiag_conti`) if it has an interrupt IN and a bulk OUT endpoint and the box is supervised
and enumerating or configured. Once configured, the box reports on the interrupt endpoint at least
once a second, at least 6 bytes, bit 0 of the first set while it is connected; a report missed is
a communication loss, and the port's power is cycled. The vehicle's CAN state goes to the box on
the bulk endpoint as `ff 00` (CAN on) or `ff 01` (off), when the firmware sends it and after
every enumeration. The same vendor interface on the hub (`0424:2530`) binds too: the driver sets
up the box's port (over-current detection and port power as general purpose I/O, registers
`3c28`, `0831`, `3c08`, `0932`, `0936` through vendor requests 3 and 4) and switches the power
(`0936`: `08` on, `f7` off, 100 ms each).

**Error rate.** Every second: 100 errors a second or more raise the `ERROR_RATE` warning (cleared
below 50); 1000 a second cycle the power of every box being enumerated or configured.

**The device** (`/dev/conti_usbdiag`, class `conti_usbdiag`, a dynamic major):

- *read*: a byte stream of messages from a 1 KiB buffer, blocking while it is empty unless the
  file is non-blocking (0 bytes then); no `poll`.

  | Message | Bytes |
  |---|---|
  | DTC | `02 <id> <state> <vid> <pid>` (16-bit little endian; state 0 absent, 1 present) |
  | warning | `01 <id> <vid> <pid> <port>` (port 32-bit little endian) |

  Ids: 0 `DEV_STATE`, 1 `ERROR_RATE`, 2 `FULL_SPEED`, 3 `LINK_DISABLED`. The unit's kernel
  names `DEV_STATE` but never sends it: a box coming or going shows as the DTCs above.
- *write*: 1 to 10 bytes, a command `00 <command> <value>`:

  | Command | Value | Result |
  |---|---|---|
  | 0 CAN state | 1 on, 0 off | the length; sent to the configured boxes |
  | 1 full speed | 1 hold, 0 release | `-EFAULT` |
  | 4 engine crank | 0, 1 (`libUsbPlugIn` writes `00 04 v`) | the length |
  | 5 over-current | 0 power off, 1 on | the length; 0xf00 while the power is being cycled; `-EFAULT` before the hub is set up |
  | 6 port power | 0 off, 1 on, 2 off and on | `-EFAULT` |
  | 8 enumeration count | 0 to 7 | `-EFAULT` |

  Anything else, or a write shorter than 3 bytes, `-EFAULT`; longer than 10, `-EINVAL`. (The
  unit returns `-EFAULT` for commands 1, 6 and 8 even when it carries them out.)

The debugfs file `usb/conti_usbdiag/conf` takes `m 1\n`/`m 0\n` (the supervision on and off) and
`t 1\n`/`t 0\n` (its traces on and off).

**In the emulator.** The emulated box (`nac-atb`, product `0201`, high speed) is a CDC Ethernet
device without the vendor interface, and there is no hub. So the box is discovered and
supervised through its enumeration (2 s later: configured at high speed, `FULL_SPEED` and
`LINK_DISABLED` absent), but nothing binds to monitor its reports or take the CAN state, and
power cycles and full speed are traced (to the kernel trace buffer), not carried out: without
a hub the box's power and supervision state stay as they are. The unit's driver keeps its
counts (references to the box's `usb_device`, the URBs it never frees) in ways that are only safe
for a box that binds; the emulator's holds a reference while it knows the box and lets go when
USB removes it, and a box whose power it cut waits in a state of its own until USB reports it
gone or enumerates it again.

## The watchdog proxy

The unit's watchdog is its vehicle controller (VUC). The SoC shows it that it is alive with a
lifesign line, toggled every second by a kernel timer (`CONFIG_CONTI_HEARTBEAT_PULSE=1000`), and
tells it how far it got on two state lines. In the unit's device tree (`contiwdog`,
`compatible = "conti,watchdog"`): lifesign GPIO5_4, State1 GPIO5_0, State2 GPIO5_5 (GPIO5_6 and
GPIO5_9 for states 3 and 4, unused), `states = [00 01]`: `KERNEL_STARTED` with both lines low,
`BASE_RUNNING` with State1 high.

- **`/dev/watchdog`**, misc minor 130, a single opener (`-EBUSY` otherwise). Opening it switches
  the state to `BASE_RUNNING` and starts the observation; from then on a keepalive
  (`WDIOC_KEEPALIVE`, or `WDIOC_SETTIMEOUT` with 1–60 s) must come within the timeout (initially
  the parameter `conti_wdog.timeout`, 3 s), or the kernel stops toggling the lifesign for good.
  Closing doesn't stop the observation, and there is no magic close. `WDIOC_GETSUPPORT` reports
  the identity `conti watchdog proxy` with `KEEPALIVEPING` and `SETTIMEOUT`,
  `WDIOC_GETSTATUS` and `GETBOOTSTATUS` 0; anything else (`WDIOC_SETOPTIONS` too) `-ENOTTY`, and
  there is no `write`. systemd sets the timeout to 10 s, logs that it failed to enable the
  watchdog (`SETOPTIONS`), and keeps it alive.
- **Attributes** of the platform device `conti-wdog-proxy` (`/sys/class/misc/watchdog/device`):
  `disable` (`1` stops the lifesign, anything else lets it run) and
  `timestamp` (`<sec>sec+<nsec>nsec`, `CLOCK_MONOTONIC`, the lifesign's last rising edge).
  `libssw-IWatchdog` uses both: the lifecycle manager and the recovery have the VUC reset the
  unit by disabling the lifesign; the CAN plug-in relates the timestamp to the
  VUC's clock.

**In the emulator.** The lines are the SoC's GPIOs at the unit's numbers ([gpio.md](gpio.md)):
the driver takes GPIO5_4, GPIO5_0 and GPIO5_5 through a lookup table (the machine's device tree
has no `contiwdog` node; the driver registers its platform device itself) and drives them as
outputs. The emulated VUC (`nac-vucd`) holds the other end of the wire
([`GpioWire`](../guest/crates/guest-daemon/src/gpio.rs)) and watches them
([`nac_vuc::lifesign`](../crates/nac-vuc/src/lifesign.rs)) from the first edge: when the lifesign
stays still for 10 s it resets the machine at once (`reboot(2)` without sync, a reset line
pulled), saying so in the kernel log first. It leaves a unit it has asked to shut down alone.
Unlike the real VUC it runs on the SoC it watches, so a starved guest could hold it up past
edges it then never sees: before it resets, it reads the `timestamp` attribute and compares it
with the kernel's monotonic clock, and a lifesign that rose within the 10 s keeps the unit
running.

With it the emulated unit does what the real one does when its recovery gives up: the recovery
processes of services that keep failing (in the emulator, those of absent hardware, e.g.
`navkit`, the radio, the display manager, the software loading manager) escalate until the
lifecycle's recovery stops the lifesign, and the VUC resets the unit. The emulation overlay's
`no_restart_apps = recovery.exe` (see [vuc.md](vuc.md#ignition)) doesn't cover this path. On a
loaded host this happened about six minutes after each boot. On a starved guest systemd also
missed its keepalive (10 s without a ping, while services were timing out and dumping core),
and the unit reset 30 s to 150 s after boot.

The reset can be switched off for test boots on a loaded host (`nac-boot --watchdog log`, the
app's "Watchdog resets the unit", see [vuc.md](vuc.md#the-watchdog)): the VUC then logs and
reports what it would have done and carries on. The kernel's watchdog, the lifesign and the
state lines behave the same either way.

The 10 s are the real VUC's: its application (in the firmware update) samples the lifesign
every 400 ms and resets the SoC after 25 equal samples in a row. The `disable` attribute starts as root's (0644) rather than everyone's: the
kernel no longer creates world-writable attributes; the firmware's udev rule makes it 0660.
