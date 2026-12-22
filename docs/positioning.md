# Positioning

The navigation positions the car with a GNSS receiver and dead reckoning: a gyroscope, beside an
accelerometer, and the wheel ticks from the vehicle bus. This document covers what the firmware
(21.08.90.52) expects of that hardware and how the emulator provides it.

## On the unit

From the board's device tree (both revisions), the kernel modules `positioning.ko` and
`pps_gpio_irq.ko`, and the firmware's positioning libraries.

### The parts

| Part | Connection | Driver, device | Firmware user |
|---|---|---|---|
| GNSS receiver, CSR SiRFstarV (reports itself as a GSD5xp build) | UART3, `/dev/ttymxc2` (the device tree's `/positioning/gps/uart`), SiRF binary at 115200 baud | the i.MX UART driver | `libgnssAccessLib_engine` in the sensor framework |
| its control lines | GPIOs, through `/sys/class/gpio`: ON_OFF out (GPIO 69, bank 3 line 5), reset out (77), boot mode out (72), WAKEUP in (94) | gpiolib | `libgph` (GNSS power handling), project `WAVE2` from `/etc/gph/gph.cfg` |
| its time pulse | GPIO3_31 (95), falling edge | `pps_gpio_irq.ko`: misc device `/dev/pps_timestamp` | `libgnssAccessLib_engine` |
| gyroscope, ST A3G4250D | I2C1 (`/dev/i2c-0`), address 0x68; supply on GPIO 53 (bank 2 line 21) | `positioning.ko`: character device `/dev/gyro` | `libgyro3d` (plugin `libgyro3dPlugIn`) |
| accelerometer | I2C1, address 0x18 | none | none: the sensor framework looks for `libaccel3dPlugIn.so`, which the firmware doesn't ship |
| wheel ticks, speed | vehicle CAN through the VUC, `/dev/vuc_can` | `ntw.ko` | `libCanPlugIn` in the sensor framework |

The receiver's supply comes from the board while the unit is on: `libgph` switches it (GPIO 55,
power status on 57) only for another project's board (`SGM358`).

### The device tree

`/positioning` describes the parts for user space, which reads it from `/proc/device-tree`:
`gps` names the receiver's UART; `gyro` (compatible `gyro`) and `acc` give their bus
(`i2c-bus`, `/dev/i2c-0`), address, number of axes, type, mounting (`orientation`, a matrix of
signed unit rows between the vehicle's axes and the sensor's: gyroscope `0,+1,0;+1,0,0;0,0,-1`,
accelerometer `+1,0,0;0,-1,0;0,0,-1`) and, for the gyroscope, its supply's GPIO
(`pwr-gpio-user-space`: bank 2, line 21). `/pps_timestamp` (compatible
`conti,pps-timestamp`) names the time pulse's line and edge (`pps-gpio`, `gpio_edge` = 2,
falling).

### `/dev/gyro`

`positioning.ko` reads the `gyro` node at load (`modules-load.d/ovip-nav.conf` loads it), adds an
I2C client named `gyro` on adapter *n* of `i2c-bus` (its last digit) and gives it a character
device of class `gyro`, root's alone:

- `ioctl(fd, reg << 8 | len, buf)` reads `len` bytes (up to 32) from register `reg`: one byte
  with an SMBus byte read, more with an I2C block read; it returns `len`. `libgyro3d` sets the
  register's auto-increment bit itself for reads of more than one byte.
- `write(fd, {reg, values…}, n)` writes `n - 1` bytes (`n` from 2 to 33) from register `reg`.
- The client's attribute `whoami` is the WHO_AM_I register's raw byte.

At probe it requests GPIO 53 (`PWR_PIN`), drives it high, exports it to user space and waits
100 ms. `libgyro3d` checks WHO_AM_I (0xD3), writes and reads back the control, threshold and
FIFO registers, and reads the FIFO every 100 ms (the samples of a 100 ms period). When a bus
transfer fails, the library attempts to power-cycle the sensor through GPIO 53, but in firmware
21.08.90.52 that recovery path is broken in `libgyro3d` itself: its initialisation creates the
sysfs GPIO helper for GPIO 53 without ever opening the GPIO directory, so recovery attempts to
open `value` against an invalid directory descriptor (`-1`), fails immediately with `EBADF`
before touching sysfs, and leaves the gyroscope permanently failed. Keeping the sensor's I2C
bus responsive avoids entering that recovery path.

### `/dev/pps_timestamp`

`pps_gpio_irq.ko` takes the monotonic clock's time at each pulse and counts the pulses:

- `read` of 16 bytes or more: the last pulse's time in milliseconds and the pulse count, two
  64-bit words; a shorter read fails with `EPERM`.
- `poll` is readable once after each pulse.
- `ioctl(fd, 1, &u32)` gives 8.

### The receiver and its protocol

The GNSS library reads its settings from `$GNSS_DIR/cfg/gnss.cfg` (`GNSS_DIR=/etc/pos` in the
sensor framework's unit); the firmware ships none, so its defaults apply: receiver type SiRF,
protocol SiRF binary (OSP), 115200 baud, and the messages it expects every second
(`EXPECTED_GPS_MESSAGE` 0x6000): MID 67 SID 1 (navigation data) and MID 67 SID 16 (satellite
data), SiRFstarV's multi-constellation output. It also parses the older MID 41 and MID 4, the
software version (MID 6), acknowledgements (MID 11, 12) and the location technology status
(MID 78 SID 17); NMEA and u-blox's UBX are other configurations' protocols.

Bring-up, as `libgph` and the library do it:

1. `libgph` reads WAKEUP (low: asleep) and, on a cold start, pulses reset (77 high, then low);
   it raises ON_OFF (69) and polls WAKEUP every few milliseconds until the receiver is up. Cold
   or warm comes from the start reason on the kernel command line (`run_rsn`, which `libgph`
   reads from `/proc/cmdline`): after a restart (`run_rsn=1`) it is a warm start, without the
   reset pulse.
2. The library opens `/dev/pps_timestamp` and the UART, waits for the first message, detects
   the protocol and checks that the expected messages arrive each second.
3. It polls the software version (MID 132), disables SiRF's extended ephemeris (MID 232), polls
   the location technology status (MID 222 SID 17, answered with MID 78 SID 17) and, when the
   satellite systems setting (`ERG_OVIP_NAV_POS_GNSS_SAT_SYSTEMS`) asks for it, configures them
   (MID 222 SID 16).

Each epoch's data is stamped with the last time pulse. The library hands the solution to the sensor framework's GNSS plugin, whose
`SensNavIPC` sends it to the navigation's clients on POSIX message queues (`/GNSSMq<n>`; the
inertial and wheel tick data on `/SNSMq<n>`), one pair per client that registers over D-Bus: the
navigation (`NavKitApp`, through `libNavClientCommon`'s GENIVI-style `libgnss` and `libsns`) and
the positioning logger (`gposlog`).

### Dead reckoning's other inputs

The sensor framework's CAN plugin reads the vehicle signals from `/dev/vuc_can` (see
[vuc.md](vuc.md)); the framework derives the vehicle speed and wheel ticks from them and sends
the ticks on the `SNSMq` queues with the gyroscope's samples. Without signals from the VUC the
navigation has the GNSS solution and the gyroscope only.

## In the emulator

| Part | Where | What |
|---|---|---|
| hardware | the guest kernel's `nac-positioning` drivers ([`emu/kernel/nac-positioning.patch`](../emu/kernel/nac-positioning.patch)), on the emulated SoC's GPIO controller ([gpio.md](gpio.md)) and I2C buses ([i2c.md](i2c.md)) | `/dev/gyro` and `/dev/pps_timestamp` as the unit's drivers give them, the receiver's UART, and the `/positioning` node |
| the receiver and the sensors | `nac-gnssd`, a guest daemon ([`guest/crates/nac-gnssd`](../guest/crates/nac-gnssd)), behaviour in [`nac_gnss`](../crates/nac-gnss) | follows the receiver's control lines, talks SiRF binary on the UART, pulses its time pulse; is the gyroscope and the accelerometer on I2C bus 0, which feel the car's motion |
| the car | the host, over the **position link** | where the car is: a virtio serial port carrying a line protocol ([`nac_gnss::protocol`](../crates/nac-gnss/src/protocol.rs)) |

### The kernel's part

The drivers are built in. The gyroscope and time pulse drivers keep their stock names,
`positioning` and `pps_gpio_irq`, so kmod can resolve them. A built-in overlay adds their nodes to
QEMU's at boot (`board.c`, `positioning.dtso`): `/positioning` as on the unit, and the node of
the emulated UART. The GPIO lines are the emulated SoC's GPIO controller's (`nac-gpio`,
[gpio.md](gpio.md)), numbered and labelled as on the unit; the I2C buses are `nac-i2c`'s
([i2c.md](i2c.md)), whose devices are emulated in user space.

- **`/dev/gyro`** (`positioning.c`): the unit's driver's interface, as described above: a client on
  I2C bus 0 whose transfers go through the kernel's I2C core to the bus's device host, as the
  unit's driver's go to the wire, with the gyroscope's supply on GPIO 53.
- **`/dev/pps_timestamp`** (`pps_gpio_irq.c`): the unit's interface on GPIO3_31, falling edge.
  The unit's driver takes the line and the edge from the device tree's `/pps_timestamp` node,
  which nothing else reads; the emulated GPIO banks have no device tree nodes for it to refer
  to, so the board code (`board.c`) registers the device and names its line in a GPIO lookup
  table by the bank's label (`20a4000.gpio`), and the emulated tree has no `/pps_timestamp`.
- **The receiver's UART** (`gnss.c`): UART3 as a tty named `ttymxc2`, and `/dev/nac-gnss`, the
  receiver's end: reading gives the bytes the SoC sends, writing sends bytes to the SoC.

The modules-load file that names `positioning` and `pps_gpio_irq` finds no modules to load: the
drivers are there from boot, as the unit's modules are once loaded.

### The receiver

`nac-gnssd` is the module ([`nac_gnss::receiver`](../crates/nac-gnss/src/receiver.rs)):

- **Power:** reset held keeps it in reset; released, it starts hibernating (or in its boot
  loader, with the boot line high); each ON_OFF rising edge toggles hibernation and full power.
  WAKEUP is high at full power. It starts with the unit, hibernating. Its lines are the board's
  (`nac_gpio::UNIT_LINES`: `gnss-reset`, `gnss-on-off`, `gnss-boot`, `gnss-wakeup`,
  `gnss-pps`): it follows the SoC's levels on `/dev/nac-gpio`, each change in order, and drives
  its own there.
- **Output:** at full power, a time pulse at the start of every UTC second and, 120 ms later,
  that second's MID 67 SID 1 and SID 16: the position, GPS time (week, time of week, 18 leap
  seconds), UTC, a Kalman filter solution with four or more satellites, its errors and DOPs,
  and twelve GPS and GLONASS satellites turning slowly with the time of day
  ([`message`](../crates/nac-gnss/src/message.rs), [`sky`](../crates/nac-gnss/src/sky.rs)).
  Without satellites (`blind`) it reports an invalid solution and none in view.
- **Commands:** the software version answers MID 132 (the emulated receiver names itself: the
  firmware only records the answer, and the unit's receiver's version isn't known); the
  location technology poll (MID 222 SID 17) is answered with GPS and GLONASS; every other
  command is acknowledged (MID 11, with its sub-id from MID 210 on). The output stays as it is:
  the firmware sets message rates (MID 166) only for its debug messages, and asks for none.
- **Inertial sensors:** it hosts I2C bus 0 (`/dev/nac-i2c-0`) with register models of the
  A3G4250D at 0x68 (control and threshold registers, a 32-sample FIFO in bypass, FIFO and
  stream modes sampled at the output data rate, auto-increment, the FIFO's wrap from OUT_Z_H to
  OUT_X_L) and of an accelerometer at 0x18 with the LIS3DH register map
  ([`sensors`](../crates/nac-gnss/src/sensors.rs)). The unit's accelerometer part isn't known
  and nothing in the firmware talks to it; the model answers as an ST part would. From one fix
  to the next it derives the yaw rate (from the course) and the acceleration along and across
  the car and maps them through the mountings the device tree gives (as the firmware reads
  them) onto the sensors' axes ([`motion`](../crates/nac-gnss/src/motion.rs)); at rest the
  gyroscope reads zero and the accelerometer 1 g up. Standing, the course means nothing. Under
  a hidden sky (`blind`) the sensors keep feeling the car's live motion, as the dead reckoning
  needs in a tunnel.
- **Timing:** a timetable on the steady clock, aligned to UTC seconds
  ([`schedule`](../crates/nac-gnss/src/schedule.rs)); after a stall the late epoch still
  comes, and missed seconds aren't made up for. UTC is anchored to the steady clock at startup and
  re-anchored from the host's `time` message on the position link so firmware `stime()` updates to
  the guest's local-time wall clock never shift GPS UTC.

It is started by `nac-emu-gnss.service` before the sensor framework
([`nac-image::emulation`](../crates/nac-image/src/emulation/positioning.rs)), in the root CPU
cgroup at elevated priority (`ControlGroup=cpu:/`, `Nice=-10`) so the firmware's LUC boot cgroup
policy cannot starve the sensor bus, and logs the module's power states, the SoC's levels on the
module's lines and the SoC's commands (`journalctl -u nac-emu-gnss`).

### The position link

Text lines; both sides start with `hello 1`. The host sends `time <seconds> <milliseconds>` (its
true UTC wall clock since the Unix epoch, on greet and every 10 s), `fix <lat> <lon> <alt> <speed>
<course>` (degrees, metres above sea level, m/s, degrees from north) whenever the car moves under
an open sky, or `blind <lat> <lon> <alt> <speed> <course>` inside tunnels (suppressing the SiRF
GNSS fix and reporting 0 satellites while UTC time and the I2C gyroscope/accelerometer keep
tracking live motion); the guest reports the module's state (`receiver running`). Without a host the car is parked at Hamburg's Jungfernstieg
(`Fix::PARKED`); a host that goes away leaves the car parked where it was (zeroing speed and
inertial readings). Any raw TCP client can drive
it (`nac-boot` prints the port):

```text
$ ncat 127.0.0.1 <position port>
hello 1
hello 1
receiver running
fix 48.1374000 11.5755000 519.00 13.90 90.00
```

This is the seam for the dashboard app to drive the car: `nactwin`'s unified vehicle dynamics
model streams live fixes over [`nac_gnss::host::PositionLink`](../crates/nac-gnss/src/host.rs)
and updates the radio's surroundings from the car's position ([broadcast.md](broadcast.md),
throttled by distance) using the same motion state that drives CAN speed and rear wheel ticks,
while `nac-gnssd` derives the gyroscope and accelerometer readings from the fix stream. (Because
`Fix.speed` is unsigned scalar ground speed, reverse turns derive the exact gyro yaw sign while
accelerometer x/y signs follow scalar speed; Wave 2 firmware does not ship `libaccel3dPlugIn`.)
`PositionLink` tells the receiver the host's UTC time and the fix whenever it greets, sends the
fix when the car moves, and repeats both at least every 10 s; `nac-broadcast serve --position`
does the same for a machine started otherwise, and drives a straight route with `--drive-to`.

### On a booted machine

The receiver comes up as on the unit. `libgph` wakes it: with the emulator's start reason 1 a
warm start, so without the reset pulse, which shows on a cold start. The library detects SiRF
binary, reads the version, opens the time pulse and gets every expected message each second;
the GNSS plugin reports the receiver available with a 3D fix in Frankfurt, 11 of 12 satellites
used, PDOP 1.4, the solution stamped by the time pulse. The gyroscope's part passes the gyro
library's WHO_AM_I check, the gyro plugin reports it available and samples it every 100 ms; a
route fed over the position link turns it (a 2°/s turn reads about 2000 mdps on the sensor's z
axis). The navigation's clients register for the GNSS and sensor data; while `NavKitApp`
crashes and is restarted, the queues of its earlier instances fill and the sensor framework
logs a failed send for every message to them, many a second.

To follow a boot in the firmware's DLT log, these of its messages mark the steps: `gpsWakeUp`
(the wake-up), `receive all required messages` (the expected messages), `extern Timepulse` (the
first time-pulse timestamp), `GNSS status changed to` and `Status gyroscope changed to` (the
plugins' states); they are quoted as search markers only.

Not modelled: the accelerometer's part (unknown), the gyroscope's supply switching (the line is
there, the part stays powered), the UART's line speed (bytes pass at any speed), and the
receiver's acquisition time (it has its fix at once, as after a hot start).
