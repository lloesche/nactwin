# Dirana3: AM/FM tuner and audio DSP

The NAC's radio front end is not a tuner chip of its own: it is the NXP **Dirana3** (SAF775x),
one chip that holds the unit's two AM/FM tuners and its audio DSP. The i.MX talks to it over
I2C, with two GPIOs (reset and handshake). The firmware boots it (`avDiranaBoot`), the AM/FM
core (`brsCore`, unit `brs-amfmcore`) drives its tuners, and the audio manager its DSP.
(`/dev/spidev2.1`, which `brsCore` also names, is the DAB module's link, on units with DAB: a part
of its own.)

From the root filesystem of firmware 21.08.90.52: strings and disassembly of `brsCore`,
`avDiranaBoot.exe`, `libavDiranaCom.so`, `libprodDiranaDomainCfg.so`,
`libAvDriverDirana3FW72.so`, `libav-i2c-d3-hs.so` and `libssw-i2c.so`, and their traffic with
the emulated chip.

## On the unit

### Wiring

| Line | i.MX side | Use |
|---|---|---|
| I2C | bus 2 (`/dev/i2c-2`), address `0x1c` | everything: one `I2C_RDWR` per access, write of an address, then data or a read after a repeated start |
| GPIO4 of the Dirana | GPIO 203 (bank 7, line 11), input | the chip's handshake: high while it can take a message, low while busy, low for good with an error code to read when it has failed. The high-speed I2C library waits for it before each message; the boot program waits for its rising edge after reset and after each boot step |
| reset | GPIO 74, output | the boot program pulses it before booting the chip |

The firmware finds the bus in the board's device tree, node `/i2c-config` ([i2c.md](i2c.md)):
the Dirana3 is its devices 0 and 1 (written as 0, read as 1). The high-speed I2C library
(`libav-i2c-d3-hs`) picks the handshake line by the board name: 203 on a board named
`DPCA MRN EVO` (the NAC's project), another line elsewhere.

### Boot

`avDiranaBoot` runs from before the root filesystem's `early-init` (which moves it into its
control group) and creates `/dev/dirana_boot.pipe`, linked to `/run/audio/dirana_boot.pipe`. Its
configuration (`libprodDiranaDomainCfg`) reads the hardware sample from the kernel command line
(`boot_inf=x…`, as the bootloader passes it: its third hex digit, `C`–`F` for a D sample) and the
radio and audio variant from the hardware-info registry. Then:

1. reset (GPIO 74), the boot commands and RAM patches (`e1…`, `ee…`, `ea…` messages, a few
   thousand), the firmware versions read back (`e2`, 19 bytes: ARM core, three radio DSPs, two
   audio DSPs);
2. the audio DSP: the driver library for the reported audio DSP firmware
   (`libAvDriverDirana3FW72` for 0.7) writes its tables;
3. early audio: topology, filters, and the primary tuner to a first station.

Each user of the chip (the AM/FM core, the sound generator, the audio manager) then writes a
request with its own pipe's name into the boot pipe and waits up to 20 s for the answer; the AM/FM
core carries on without one.

### Addresses

The first byte of a message tells what it addresses:

| First byte | Address | |
|---|---|---|
| `00`–`1f`, `60`–`7f` | tuner 1 and tuner 2 registers | write: MODE (tuning action in bits 6–4, band in bits 2–0: 0 FM, 2–4 AM bands, 7 off), FREQ (FM in 10 kHz, AM in kHz), TUNER, … Read from `00`: status and RDS (below); identification at `13` (3 bytes: type 4 = Dirana3, variant, software) |
| `e0`, register | a tuner register, read back | |
| other `20`–`df` | audio registers | |
| `e1`–`ef` | chip control | boot commands and patches; `e2` firmware versions, `e3` processing status |
| `f0`–`ff` + 2 bytes | DSP memories | coefficients and tables |

A tuner's read registers, from its base: status (quality read status in bits 7–5: 5 for FM, 7
for AM once measured; RDS data waiting, bit 4; stereo, bit 3), level (16 + 2 × dBµV, 0.5 dB/LSB
from −8 dBµV), ultrasonic noise, multipath, frequency offset, IF bandwidth, modulation, RDS status
(data available, synchronised), RDS blocks A–D (big-endian), RDS block errors (two bits a block).
The AM/FM core searches by tuning frequency after frequency and judging each by these; it reads RDS
by polling the status for "data waiting", then the 19 bytes.

MODE's tuning actions are preset, search, AF update, jump and check. With an **AF update** (3) the
tuner samples another frequency for a few milliseconds and returns to its own, which plays on. The
quality registers then hold the sample, with quality read status 7. The AM/FM core polls for that
status for up to 12 ms, and expects its own frequency's (4 or 5) again after it. It compares a
programme's alternative frequencies this way, every quarter of a minute or so.

## In the emulator

One component, `nac-dirana`, replaceable as a whole:

| Part | Where | What |
|---|---|---|
| board | [`nac_dirana::board`](../crates/nac-dirana/src/board.rs) | bus 2, address `0x1c`; the chip's lines, the board's `dirana-ready` and `dirana-reset` ([`nac-gpio`](../crates/nac-gpio)) |
| chip | [`nac_dirana::chip`](../crates/nac-dirana/src/chip.rs) | an [`nac_i2c::Device`](../crates/nac-i2c/src/bus.rs) with the address map above: identification and firmware versions as the firmware expects them (ARM 5.2, audio DSPs 0.7), registers and memories (24-bit X and 16-bit Y words) read back as written at any address, busy after each control message, no answer while held in reset and a fresh start after it |
| tuners | [`nac_dirana::radio`](../crates/nac-dirana/src/radio.rs), [`rds`](../crates/nac-dirana/src/rds.rs), [`stations`](../crates/nac-dirana/src/stations.rs) | reception at the tuned frequency from the stations on air, each with its level at the antenna: the strongest within the capture range wins, the others and the noise floor interfere; quality, stereo and RDS follow its signal-to-noise ratio; RDS groups (programme service name and alternative frequencies 0A, radio text 2A, traffic information 3A and 8A) at the station rate, 11.4 a second ([broadcast.md](broadcast.md) has the model) |
| DSP | [`nac_dirana::dsp`](../crates/nac-dirana/src/dsp.rs) | input routing, mute, and volume of all five DSP channels (primary, secondary 1, secondary 2, navigation, phone), read from the audio registers and memories the audio driver writes |
| radio link | [`nac_dirana::link`](../crates/nac-dirana/src/link.rs), the virtio serial port `nac-radio` | the host puts the stations on air where the car is; the chip reports its tuners and the primary channel |
| daemon | `nac-diranad` ([`guest/crates/nac-diranad`](../guest/crates/nac-diranad)), `nac-emu-dirana.service` ([`nac-image::emulation`](../crates/nac-image/src/emulation/dirana.rs)) | hosts I2C bus 2 (`/dev/nac-i2c-2` of the guest kernel's `nac-i2c`, [i2c.md](i2c.md)) with the chip on it, follows the SoC's reset line, and drives GPIO4 on the GPIO wire ([gpio.md](gpio.md)) as the chip model says, under one lock with the model's state: high from power-on (a power-on program), low as each control message's transfer returns and high right after, low while the SoC holds the reset line low |

The firmware's `avDiranaBoot` is started by `nac-init` as by the unit's initramfs, and the
bootloader's `boot_inf` is on the kernel command line ([boot.md](boot.md)). The daemon starts
early in systemd's boot; until it hosts the bus, the boot program's transfers fail and it tries
again.

The busy pulse has no width, and needs none: the boot program's DSP library watches GPIO4 from
a thread of its own, which sets the line's sysfs `edge` to rising and waits in `poll` on its
`value` file, then reads the level; the kernel's edge notification stays pending until that file
is read, so an edge that was over before the thread is back in `poll` still ends its next wait
at once (and the level it then reads is high, as the chip is ready).

### Stations

What is on air comes from the host over the radio link: the stations at the car's place, worked
out from real transmitters, updated as the car moves ([broadcast.md](broadcast.md)). Without a
host the chip receives a built-in test list ([`stations`](../crates/nac-dirana/src/stations.rs):
five FM stations with RDS between 87.6 and 104.3 MHz and one on medium wave, all at 50 dBµV); a
list in the guest at `/etc/nac-emu-radio-stations` replaces it (read when the daemon starts), one
station a line, in the form the radio link carries them too (level and multipath optional):

```text
# frequency level multipath | PI   | PTY | name    | radio text                           | AF
87.6        50    5         | F201 | 10  | TWIN FM | nactwin - a digital twin of the NAC  | 99.9
1440
```

`journalctl -u nac-emu-dirana` shows resets, where the stations come from and each tuner's
frequency as it changes, with the name of the station it decodes.

### FM station list and seek

The radio's **List** shows what the firmware has found so far. To start a full scan, open
**Options → Radio stations**, select FM and tap the circular arrow. The scan uses both tuners.
At Hamburg's centre (53.5503, 9.9920) their combined trace covers the band in 100 kHz steps,
with one tuner moving on while the other stays on a station. The first tuner returns to the
programme playing after the sweep. The second also tries alternative frequencies from RDS,
so its trace alone need not look like a sweep.

The firmware decides what to list. Compare the screen with the transmitter levels from
[`nac-broadcast at`](broadcast.md#using-it) and the two tuners in the journal. Several transmitters
can share a frequency or a programme. A high level alone can come from an adjacent channel, and
the name in the journal says what the tuner can decode. The firmware still has to collect the
four name segments from RDS groups of type 0A. A list entry can show just a frequency at first.

In Hamburg, seeking up from 87.5 MHz stops at NDR 2 (87.6), then Bremen 2 (88.3). Selecting
NDR 2 from the list tunes it again. Seeking down wraps to the top of the band and stops at
DKULTUR (107.7). The full scan lists, among others, Dlf (88.7), N-JOY (94.2), ENERGY (97.1)
and ByteFM (104.0). At 89.1 the list shows DKULTUR even though the transmitter sends Dlf Kult.
Both 89.1 and 107.7 carry PI `D220`, suggesting that the firmware keeps the name it first
decodes for that PI.

### Status

- `avDiranaBoot` boots the emulated chip completely (reset, boot commands and patches, firmware
  check, audio DSP tables, early audio on tuner 1) and serves its pipe.
- The AudioManager runs and configures the DSP through its Dirana plugin. Its unit gives it 10 s
  to take its bus name, which it does only once the DSP has booted: on an emulator under heavy
  load the first start can miss that, and systemd's restart succeeds.
- `brsCore` runs: it opens the chip through the high-speed library, sets up both tuners, reports
  its system ready and keeps its station list with the second tuner: it finds the list's
  stations by their quality and RDS, then checks them in turn. It stays up (more than 10 minutes
  under a guest load of 25–35). (Before the bus host, on a CUSE i2c-dev with several round trips
  per transfer, its tuner thread's request queue overflowed after a few minutes under load and it
  crashed.)
- The [factory image](imageio.md) supplies the radio's hardware description
  (`DIRANA_HERO_CONFIG`). On a provisioned unit the AM/FM core writes the tuner's mute
  in the DSP's memory on a seek.
- Audio: the chip has no audio path of its own; `nac-diranad` forwards the per-stream gains
  derived from the DSP's channels (including primary-channel front gain attenuation during
  CarPlay spoken directions) to the sound driver, which scales each playback stream before QEMU
  mixes it ([sound.md](sound.md)). The first tuner's station plays from its live stream on the
  host, as the tuner's mute and the primary channel's source, mute, volume, and attenuation say
  ([broadcast.md](broadcast.md)).
- `nac-diranad` runs in the root CPU cgroup (`ControlGroup=cpu:/`, `Nice=-10`; see
  [emulator.md](emulator.md)) so the firmware's LUC boot cgroup policy cannot starve the I2C bus
  host behind `brsCore`, and defers tuner logging and host-link reports until after each I2C
  transfer is answered.
