# GPIOs

## On the unit

The i.MX6 has seven GPIO banks of 32 lines. The unit's kernel (`gpio-mxc`) numbers GPIOn_m as
(n − 1) × 32 + m and labels each bank by its registers' address, `209c000.gpio` (GPIO1) to
`20b4000.gpio` (GPIO7). The firmware uses the lines two ways:

- kernel drivers take them from the device tree: the low-voltage detector (`vlow-gpio1`
  GPIO2_31, `vlow-gpio2` GPIO5_9), the watchdog proxy (lifesign GPIO5_4, states GPIO5_0 and
  GPIO5_5), the VUC link's message request (GPIO4_5), the GNSS pulse per second (GPIO3_31), the
  displays' LVDS lines, the USB hub's port power and notification, the camera decoder's power
  and reset;
- programs export them through sysfs (`/sys/class/gpio/export`, `gpio<number>/direction`,
  `value`, `edge`), e.g. `avDiranaBoot` the DSP's reset (74, GPIO3_10) and ready line (203,
  GPIO7_11), the GPS library its receiver's wake-up line.

[`nac_gpio::UNIT_LINES`](../crates/nac-gpio/src/lib.rs) names the board's lines, after the device
tree's properties and the firmware's use.

## In the emulator

The guest kernel's driver [`nac-gpio`](../emu/kernel/nac-gpio.patch) (`CONFIG_GPIO_NAC`, with
`CONFIG_GPIO_SYSFS`) gives the machine the same seven banks at the same numbers and labels.
Line names are left out on purpose: sysfs exports a named line under its name instead of
`gpio<number>`, where the firmware wouldn't find it.

Each line is a wire with two drivers: the SoC's level while it is an output, otherwise the
level the peripheral on the other end drives (low until it sets one). A change of that level on
an input fires the line's interrupt for the edges asked for, so sysfs `edge` with `poll()` works
as on the unit.

The emulated peripherals hold the other end: the device `/dev/nac-gpio`, which carries records
of four bytes both ways ([`nac_gpio::Record`](../crates/nac-gpio/src/lib.rs)):

| Byte | |
|---|---|
| 0–1 | the line's number, little-endian |
| 2 | flags: `0x01` high, `0x02` the SoC drives it, `0x04` a user on the SoC's side holds it (exported, or requested by a kernel driver), `0x80` part of a snapshot |
| 3 | zero |

- **Reading** gives every line's state (a snapshot), then every change of a line on the SoC's
  side, in order, as it happens: a direction, a driven level, an export. Each reader gets all of
  them; one that falls 1024 changes behind gets a new snapshot instead, its records marked, so
  it knows it missed some. `poll()` tells when there is something to read.
- **Writing** sets the levels the peripherals drive, a record per line with flags `0x01` (high)
  or `0` (low).

A guest daemon uses it through [`guest_daemon::GpioWire`](../guest/crates/guest-daemon/src/gpio.rs).
One peripheral drives a line: of two writers of the same line, the last one wins. The driver
keeps a level after its writer closes the device, so a peripheral that must be in a state before
the firmware starts (the DSP's ready line is high before `avDiranaBoot` resets the chip) sets
its lines from a power-on program (see [boot.md](boot.md#in-the-emulator)), and its service
takes over later.

### Checking it

[`nac-gpio-test`](../guest/crates/nac-gpio-test) checks both ends of a free line (by default
GPIO1_2): the snapshot a new reader gets, export, an output's level on the wire, an input
driven from the wire, a falling edge waking `poll()` on sysfs `value`, and unexport. Install it
with `nac-boot --payload /usr/bin/nac-gpio-test=<target>/armv7-unknown-linux-musleabi/release/nac-gpio-test`
and run it in the guest's root shell:

```sh
nac-gpio-test            # or: nac-gpio-test GPIO6_2
```
