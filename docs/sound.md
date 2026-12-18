# Sound

How the head unit makes sound, as firmware 21.08.90.52 sees it, and how the emulator stands in
for it. Sources: the board's device tree (in the bootloader fragments of the update), the
firmware's kernel modules for its sound drivers, its ALSA and PulseAudio configuration, and the
audio services' units and configuration files.

## On the unit

The i.MX6 has four digital audio interfaces in use. All of them lead to the **Dirana3**, an
audio DSP on I²C (address `0x1c`), which mixes the sources, applies volume and sound settings and
drives the amplifier; the AM/FM tuner feeds it directly. Linux sees each interface as an ALSA
card:

| Card (`/proc/asound/…`) | Interface | Driver | Devices |
|---|---|---|---|
| `imxesai` | ESAI as a TDM link to the DSP | Continental's own (`snd-imxesai-sdmamux`) | 0, 1: playback; 2, 3: capture |
| `soundbluetooth` | SSI1 | ASoC: generic SSI card with a codec that only describes the DSP's port | 0: playback and capture |
| `soundtexttospee` | SSI2 | the same | 0: playback |
| `soundsoundgener` | SSI3, with the ASRC | the same, plus an ASRC front end | 0: playback and capture; 1: the ASRC front end |
| `imxspdif` | S/PDIF transmitter | ASoC (`imx-spdif`) | 0: playback |

The **ESAI card** is configured by the device tree (`esaisdmamux@02024000`): one transmit pin with
two 32-bit slots, two receive pins with four slots, 48 kHz frames, 16-bit samples, 48 samples
per period, buffers of up to 256 KiB. Its four ALSA interfaces:

| Device | Alias (`/home/root/.asoundrc`) | Direction | Rates | Used by |
|---|---|---|---|---|
| 0 | `primary` | playback, 1–2 channels | 8–48 kHz (the standard rates) | PulseAudio's sink, `module-alsa-sink device=hw:imxesai,0` |
| 1 | `cpmedia` | playback, 1–2 channels | 8–48 kHz | CarPlay media |
| 2 | `waveformrec` | capture, 1–2 channels | 48 kHz | the DSP's return (waveform recording) |
| 3 | `debug` | capture, 1–2 channels | 48 kHz | a debug return |

All of them: `S16_LE` only, periods of at least 192 bytes (48 frames in stereo, 96 in mono), 2 to
1365 periods, a whole number of them; no mixer controls (volume is the DSP's). The card is named
`imxesai` (driver and short name), long name `imxesai 0`; each PCM `imxesai PCM`.

The **SSI cards** are ASoC cards named after their device tree nodes (`sound_bluetooth`,
`sound_texttospeech`, `sound_soundgenerator_microphone`); ALSA derives the ids above from those
names (letters and digits, 15 at most) and ASoC cuts the driver name to 15 bytes. Their codec
(`fsl,generic-codec`) offers `S16_LE` at the rates its node lists: 8 and 16 kHz for Bluetooth,
48 kHz for the others; its channel limits are read from properties the device tree spells
differently (`-min` against the driver's `_min`), so they stay at its defaults, 1–2. The
speech codec lists no capture rates, so its capture stream exists but cannot be opened. Buffer
limits are those of the i.MX PCM DMA of that kernel (64 KiB, periods of 128 bytes to 64 KiB, 2 to
255 of them).

Who uses what (`/etc/asound.conf`, `.asoundrc`, the services' configurations):

- **PulseAudio** (`pulseaudio.service`, system instance) plays everything of the media and HMI
  world on `hw:imxesai,0` at 48 kHz; `ovip-core-audio-pulse-monitor` records the sink's monitor
  for the audio level display.
- **Sound generators**: `SoundGenerator` and the `AvSoundGen` instances play chimes, beeps and
  ringtones on `soundsoundgener` (`plughw:soundsoundgener,0`, 44.1 kHz through the plug); the
  waiting-message generator plays on `hw:soundbluetooth,0` at 8 kHz.
- **Telephony** (`hfc`) uses `soundbluetooth` for the phone's up- and downlink; speech and voice
  recognition use `soundtexttospee` and the microphone (`hw:soundsoundgener,1`).
- The **AudioManager** (`media-audiomanager.service`, GENIVI) routes the sources through two
  plug-ins: PulseAudio's, and the DSP's (`libavPluginRoutingDirana.so`), which talks to the
  Dirana3 over I²C (bus described by the device tree's `i2c-config` node) once `avDiranaBoot.exe`
  (started by `early-init`) has booted the DSP and reported it on `/dev/dirana_boot.pipe`.

## In the emulator

The **sound cards** are a guest kernel driver of ours, `nac-audio`, built into the guest kernel
([`nac-audio.patch`](../emu/kernel/nac-audio.patch) adds it to the kernel's sound drivers; `make
kernel` builds it, see [emulator.md](emulator.md)). It presents the `imxesai`, `soundbluetooth`, `soundtexttospee`
and `soundsoundgener` cards with the names, devices and stream capabilities listed above, so
the firmware's configuration finds them unchanged. The S/PDIF card, which nothing in the
firmware opens (its alias `cpalt` is used nowhere), is left out.

What the firmware plays leaves the machine through a **virtio sound device** (QEMU's
`virtio-sound-pci`), which the driver uses like the unit's audio DMA:

- each playback interface is a stream of the device: `imxesai` 0 and 1, the Bluetooth, speech
  and sound generator outputs are its streams 0 to 4 ([`nac_emu::sound`](../crates/nac-emu/src/sound.rs)
  gives the device nine streams; QEMU makes the first five playback streams);
- the driver hands the device up to four periods at a time; QEMU completes each as its audio
  system plays it, which advances the stream by one period; within a period the driver reports
  the position by the time since the last completion, as PulseAudio times its writes by it. The streams thus run at the host's
  pace, like DMA at the interface's frame clock, whether the sound reaches speakers or not;
- QEMU mixes the streams into one output, the part of the DSP's job that matters for listening;
- capture streams (the DSP's returns, the microphone) and the ASRC front end's playback run on a
  timer in the driver: capture delivers silence. The device's capture streams are never opened,
  so nothing on the host is recorded.

Where the sound goes is the machine's choice ([`Sound`](../crates/nac-emu/src/sound.rs)): the
`nactwin` app plays it on the PC's default output device (QEMU's `dsound` driver on Windows,
PulseAudio on Linux and in WSL, CoreAudio on macOS); `nac-boot` keeps it silent unless given
`--sound host`, so test machines stay quiet. A silent machine still clocks its streams (QEMU's
`none` driver plays at the real pace).

The **audio DSP** is not emulated: there is no I²C bus with a Dirana3 on it, so `avDiranaBoot`
never reports the DSP and the AudioManager would wait for it until systemd aborts it, again and
again. It stays masked as absent hardware
([`absent_hardware`](../crates/nac-image/src/emulation/absent_hardware.rs)); services that
need the AudioManager fail as on a unit whose DSP doesn't answer. The Dirana3 also holds the
AM/FM tuners; it is emulated as a component of its own, on the I2C bus host ([i2c.md](i2c.md)).
What it takes, as far as the audio side goes, is below.

### What emulating the DSP takes

Found so far (the firmware's DSP libraries, `avDiranaBoot.exe` run under QEMU's user mode, and
the bootloader):

- **Its interface.** I²C bus 2, address `0x1c` (the device tree's `i2c-config`, see
  [i2c.md](i2c.md)); the emulator has the bus. The DSP's memories are reached through a 3-byte
  address followed by the data: 3 bytes per word of X memory, 2 per word of Y memory, written as one
  message and read as a write of the address and a read of the data (`libAvDiranaUtils`'
  `CDiranaCom`); its registers likewise. The AudioManager's Dirana plugin and the boot both talk
  to it this way (`libavDiranaCom`, `libssw-i2c`).
- **Who boots it.** `avDiranaBoot.exe` resets the DSP through two GPIOs (reset and boot state,
  sysfs GPIO), loads its RAM patches and configuration tables (`libprodDiranaDomainCfg`) over I²C,
  and reports the booted DSP (its firmware version) on `/dev/dirana_boot.pipe`, to which the
  AudioManager's plugin and the sound generators register their own pipes. On the unit it is
  started by the fast-boot system before the main root filesystem's `early-init` (which links the
  pipe into `/run/audio` and moves the running process into its cgroup); the main root filesystem
  only carries `media-dirana-boot.sh` to start it from `early-init.conf`. The emulator boots the
  main system directly, so it has to start it the same way.
- **What it reads first.** The hardware variant from the image I/O service's shared memory
  (`/proc/oip/ssw/shm_access/iio_0603`, `iio_0606`, `iio_0636`, a `/proc` interface of
  Continental's kernel), and the hardware sample from the kernel command line's `boot_inf=`,
  which the unit's bootloader appends with `run_rsn=` (the start reason), `root=` and
  `img_inf_raw=`. The emulator's command line has none of them; without `boot_inf=` the boot
  crashes before its first I²C transfer.

So the DSP needs, besides its model on the bus: the bootloader's command line parameters, the
image I/O data, the SoC's GPIOs at the unit's numbers, and the start of `avDiranaBoot` that the
fast-boot system does on the unit.

## Checking it

In the guest:

```sh
cat /proc/asound/cards /proc/asound/pcm
cat /proc/asound/imxesai/pcm0p/sub0/hw_params    # PulseAudio's stream: S16_LE, 2 ch, 48000
cat /proc/asound/imxesai/pcm0p/sub0/status       # hw_ptr advances at 48000 frames a second
aplay -D hw:soundbluetooth,0 -r 8000 -c 1 -f S16_LE some.wav
```
