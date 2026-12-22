# I2C buses

The head unit's I2C devices as its firmware reaches them, and the emulator's buses for them.

## On the unit

The i.MX6 has four I2C controllers; the firmware's user space reaches devices on them through
Linux's i2c-dev (`/dev/i2c-<n>`, `ioctl(I2C_RDWR)`), with Continental's `libssw-i2c`. That library
finds each device in the device tree's `i2c-config` node (read through
`/proc/device-tree/i2c-config`): `i2c-config-info` names the board ("DPCA MRN EVO v1.0"), and
each `i2c-config-data@<n>` entry gives a device number the firmware uses (`device`), its bus
(`busname`) and its 7-bit address (`deviceid`), two entries per device:

| Device numbers | Bus | Address | Device |
|---|---|---|---|
| 0, 1 | `/dev/i2c-2` | `0x1c` | the Dirana3 audio DSP and AM/FM tuners (the board's node `dirana3@1c`; see [dirana.md](dirana.md)) |
| 0x18, 0x19 | `/dev/i2c-2` | `0x0b` | not identified |
| 0x39, 0x3a | `/dev/i2c-2` | `0x17` | not identified |
| 0x0c, 0x0d | `/dev/i2c-2` | `0x64` | not identified |
| 0x29, 0x2a | `/dev/i2c-0` | `0x68` | the gyroscope, ST A3G4250D (see [positioning.md](positioning.md)) |
| 0x2f, 0x30 | `/dev/i2c-0` | `0x18` | the accelerometer (part unknown; see [positioning.md](positioning.md)) |
| 0x14, 0x15 | `/dev/i2c-1` | `0x21` | the ADV7182 video decoder (rear camera) |
| 0x31, 0x32 | `/dev/i2c-1` | `0x2d` | the USB hub (`ovipusbhub@2d`) |
| 0x1b, 0x1c | `/dev/i2c-3` | `0x10` | not identified; perhaps the Apple authentication chip (see [carplay-chip.md](carplay-chip.md)) |

A transfer is a combined write-then-read (`i2cSendReceive`: the register or memory address, a
repeated start, the data), a plain write, or a plain read; the library opens the bus for every
transfer.

## In the emulator

The guest kernel's [`nac-i2c`](../emu/kernel/nac-i2c.patch) driver gives the machine the
unit's four buses, numbered and named as on the unit (`21a0000.i2c` … `21f8000.i2c`), and adds the
unit's `i2c-config` node to the live device tree as an overlay, so the firmware finds its devices
where the unit has them. [`nac-i2c.patch`](../emu/kernel/nac-i2c.patch) adds the driver to the
kernel's I2C drivers; it needs `CONFIG_OF_OVERLAY` ([`nac-common.config`](../emu/kernel/nac-common.config)).

The node describes each device by the properties the firmware's I2C library reads, all nine of
which it requires per entry: the device number, the bus, the address and the transfer timeout
(1100 ms for every device on the unit), and the library's "unused" values for the GPIO, address
size, trigger level, interrupt and flags, which the unit's node holds as well. The unit's own
node carries nothing else.

The devices on a bus are emulated in user space: a program opens the bus's device host,
`/dev/nac-i2c-<bus>`, reads each transfer the firmware makes and writes back the answer.
[`nac-i2c`](../crates/nac-i2c) (the crate) holds the records and a `Bus` that hands each message
to the emulated device at its address:

- a transfer, as read: `seq: u32, count: u16, reserved: u16`, then per message
  `addr: u16, flags: u16, len: u16, reserved: u16`, followed for a write by its bytes (little-endian;
  `flags` are Linux's `I2C_M_*`);
- the answer, as written: `seq: u32, status: u32` (0, or a positive errno that fails the transfer:
  `ENXIO` where no device acknowledges), followed by the bytes of every read message.

The contract a device model works to:

- **One transfer at a time, per bus.** A read of the device host returns the next transfer
  (blocking, or `EAGAIN` with `O_NONBLOCK`; `poll` says when one waits), with a buffer of at
  least `MAX_RECORD` bytes; the host answers it with one write before the next arrives. The
  firmware's thread waits meanwhile, as it waits for the wire, so the device's own time (a DSP
  busy loading, say) is simply the time it takes to answer.
- **Answers are checked.** A success carries exactly the bytes the transfer reads (none for a
  write), a failure none; the kernel refuses anything else with `EINVAL`, and an answer to a
  transfer that is no longer waiting with `ESRCH`. Reads that take their length from the device
  (SMBus block reads, `I2C_M_RECV_LEN`) aren't supported.
- **A second per transfer.** A host that takes longer fails the transfer with `ETIMEDOUT`; one
  that closes the device host fails it with `ENXIO`, as does a bus nobody hosts: the firmware's
  transfers fail as on a unit whose device doesn't answer. One host per bus.

[`Bus`](../crates/nac-i2c/src/bus.rs) gives a device model the wire's view: each message of a
transfer in order (a repeated start between them), then a stop for every device the transfer
reached; a device that refuses a message ends the transfer with a NACK.

Emulated so far: the gyroscope (0x68) and the accelerometer (0x18) on bus 0, hosted by the GNSS
receiver's daemon `nac-gnssd` ([positioning.md](positioning.md)), the Dirana3 on bus 2 (audio
DSP and tuners), hosted by `nac-diranad` ([dirana.md](dirana.md)), and the Apple authentication chip
(0x10) on bus 3, hosted by `nac-mfid` for the chip on the host
([carplay-chip.md](carplay-chip.md)).
Checked in a booted guest: `/dev/i2c-0` … `3` and `/proc/device-tree/i2c-config` exist; a write and
a read on `/dev/i2c-2` reach a host on `/dev/nac-i2c-2` as records and fail with `ENXIO` when it
answers so; a transfer on a bus without a host fails with `ENXIO` at once.
