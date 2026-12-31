# Sound

How the head unit makes sound, as firmware 21.08.90.52 sees it, and how the emulator stands in
for it. Sources: the board's device tree (in the bootloader fragments of the update), the
firmware's kernel modules for its sound drivers, its ALSA and PulseAudio configuration, and the
audio services' units and configuration files.

## On the unit

The i.MX6 has five digital audio interfaces in use. All of them lead to the **Dirana3**, an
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

Besides these, udev's settle step (`systemd-udev-settle.service`, its `ovip-sys-udev-settle.sh`)
loads the kernel's loopback card, `snd-aloop` (`Loopback`, a module), so it comes after the
interfaces' cards. Nothing in the firmware's ALSA or PulseAudio configuration names it.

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
  `hfc` also serves Siri and calls in CarPlay: it opens the microphone and the loudspeakers
  (`soundbluetooth`), and exchanges the sound with CarPlay's service over the ALSA plug-in devices
  `synchroloop-0` (from the phone) and `synchroloop-1` (to it).
  Before it starts them, it has the Bluetooth chip run the clock of that interface, and gives up if
  the chip doesn't confirm it. The emulated chip answers that audio control plane
  ([`bluetooth-wifi-chip.md`](bluetooth-wifi-chip.md#the-emulated-audio-control-plane-accmd)),
  so `hfc` opens the microphone and `synchroloop` paths for CarPlay Siri and calls.
- **CarPlay and Android Auto alternate audio** (`libCarPlayAL` / `conn_DigitalIPodOut` and
  `libAndroidAutoAppLogic.so`) plays navigation prompts and alerts (`AltAudio`, `SRC_DIPO_ALT`)
  on `hw:imxspdif,0` (`S/PDIF PCM Playback dit-hifi-0`, stereo `S16_LE`, routed to Dirana3 S/PDIF
  input 21).
- The **AudioManager** (`media-audiomanager.service`, GENIVI) routes the sources through two
  plug-ins: PulseAudio's, and the DSP's (`libavPluginRoutingDirana.so`), which talks to the
  Dirana3 over I²C (bus described by the device tree's `i2c-config` node) once `avDiranaBoot.exe`
  (started by `early-init`) has booted the DSP and reported it on `/dev/dirana_boot.pipe`.

## In the emulator

The **sound cards** are a guest kernel driver of ours, `nac-audio`, built into the guest kernel
([`nac-audio.patch`](../emu/kernel/nac-audio.patch) adds it to the kernel's sound drivers; `make
kernel` builds it, see [emulator.md](emulator.md)). It presents the `imxesai`, `soundbluetooth`,
`soundtexttospee`, `soundsoundgener`, and `imxspdif` cards with the names, devices and stream
capabilities listed above, so the firmware's configuration finds them unchanged (`imxspdif`
exposes stereo `S16_LE` at the standard 8–48 kHz rates and the i.MX PCM DMA buffer limits; the
unit's `fsl-spdif` driver also lists 12 and 24 kHz and 20/24-bit formats).

The driver is built in under the unit's ESAI card's module name, `snd-imxesai-sdmamux`. It
presents every card itself, without the separate ASoC modules the firmware also requests.

The loopback card is the guest kernel's own `snd-aloop`, a module as on the unit, which the
firmware loads the same way; it comes after the emulated cards, as card 5 (the firmware's
configuration names cards by their ids, never by number).

What the firmware plays leaves the machine through **virtio sound devices** (QEMU's
`virtio-sound-pci`, sharing one `audiodev`), which the driver uses like the unit's audio DMA:

- upstream QEMU caps a single `virtio-sound-pci` device at 10 streams (at most 5 playback), so
  [`nac_emu::sound`](../crates/nac-emu/src/sound.rs) attaches two devices: a primary 9-stream
  device carrying `imxesai` 0 and 1, Bluetooth, speech, and sound generator playback on streams
  0 to 4 plus microphone capture on stream 5, and a secondary 1-stream device carrying S/PDIF
  (`hw:imxspdif,0`) playback on its stream 0 (gain index 5);
- the driver hands the device the periods of about the next 40 ms (4 to 32 of them, and no more than
  the stream's buffer has), as QEMU looks for sound every 10 ms and the speech output's periods are
  only 1.5 ms long; QEMU completes each as its audio system plays it, which advances the stream by
  one period; within a period the driver reports the position by the time since the last completion,
  as PulseAudio times its writes by it (periods shorter than 10 ms return several at a time, and the
  position moves in such steps). The streams thus run at the host's pace, like DMA at the
  interface's frame clock, whether the sound reaches speakers or not;
- QEMU mixes the streams into one output, the part of the DSP's job that matters for listening;
- **the microphone** (`hw:soundsoundgener,1` capture, opened by speech recognition via
  `/etc/asound.conf`'s `pcm.voice` route plugin, and by `hfc`) runs on a timer at exactly the
  stream's rate. `hfc` takes it as its clock: with each 10 ms from the microphone it passes on the
  next 10 ms for the loudspeakers, whose buffer has only 40 ms. The host's sound comes from the
  virtio sound device's first capture stream (stream 5), in bursts (30 ms at a time from
  DirectSound), so the driver queues it with a reserve of 40 ms, which delays it by about as much
  as that and a period. If the host falls behind by more, the stream has silence until the reserve
  is there again; what the host has recorded too much is dropped;
- **whose microphone it is**: the host's is used when enabled via
  `/sys/class/misc/nac_mic/enabled`, and only while the guest capture stream is actively running:
  stream 5 is stopped and released immediately when capture stops, closes, or is muted, so the
  host's microphone stays closed while the unit is idle or muted. When muted, the stream has
  silence. `pcm.voice` reads channel 0 at its recorded level: the firmware's ALSA library is built
  without floating point and counts route gains in sixteenths, so the `16` of
  `ttable { 0.0 16 }` is 100 %, not a 16-fold gain. The driver therefore passes the level through:
  it averages the host's stereo capture onto channel 0 and silences the other channels. Writing raw
  16 kHz mono `S16_LE` PCM to `/dev/nac_mic` feeds deterministic test audio into the same capture
  stream (immediately pausing host capture while queued and restoring it when drained); reading
  `/dev/nac_mic` reports live capture state transitions (`'1'`/`'0'`) to `nac-vucd` so the app can
  display a live microphone indicator;
- **the ASRC's clock settings**, `capture_inclk` and `capture_outclk` in
  `/sys/devices/soc0/soc.1/2000000.aips-bus/2000000.spba-bus/asrc_p2p.4`, take a number and give it
  back. `hfc` chooses the recording clocks there before it opens the microphone, and opens no sound
  device if it can't; speech recognition and Android Auto know the files too. Nothing is converted,
  so the values have no effect;
- other capture streams (the DSP's returns, Bluetooth) and the ASRC front end's playback run on a
  timer in the driver: capture delivers silence.

Where the sound goes is the machine's choice ([`Sound`](../crates/nac-emu/src/sound.rs)): the
`nactwin` app plays it on the PC's default output device and (when "Use this PC's microphone" is
enabled, default on) captures from the PC's default input device only while the guest opens
`hw:soundsoundgener,1` capture (QEMU's `dsound` driver on Windows, PulseAudio on Linux, CoreAudio
on macOS); `nac-boot` keeps it silent unless given `--sound host` and leaves `/sys/class/misc/nac_mic/enabled`
off (`0`) until enabled over the VUC link (`mic on`), so headless test machines stay quiet and
never open the host microphone. A silent machine still clocks its streams (QEMU's `none` driver
plays at the real pace).

The **audio DSP** is the Dirana3, emulated with its AM/FM tuners as a component of its own
([dirana.md](dirana.md)): `avDiranaBoot` boots it (reset and handshake GPIOs, RAM patches and
configuration tables over I²C, its firmware version read back) and reports it on
`/dev/dirana_boot.pipe`, and the AudioManager's Dirana plugin configures it. The emulated DSP
follows volume, mute, and input routing for all five DSP channels (primary, secondary 1,
secondary 2, navigation, and phone; [`nac_dirana::dsp`](../crates/nac-dirana/src/dsp.rs)):

- `nac-diranad` computes a calibrated Q15 gain (`0`–`32768`) for each of the six `nac-audio`
  playback streams from whichever DSP channel(s) currently select that stream's input (`0` when
  no channel selects it, `1.0` at the unit's maximum volume, calibrated to match the radio's
  `1 / 0.0630` reference on main/secondary channels and `1 / 0.2559` on navigation/phone) and
  writes them to `/sys/module/snd_imxesai_sdmamux/parameters/gain`.
- `nac-audio` defaults all six gains to unity (`32768`) so tests and units run without
  `nac-diranad` play at full scale; once `nac-diranad` starts, it writes the chip's reset state
  (silent) until the firmware configures the DSP.
- Each playback stream owns a shadow ring allocated once at its maximum buffer size; virtio
  transfers point into the shadow ring instead of the mapped ALSA ring. ALSA's `.ack` callback
  scales newly written frames from the ALSA ring into the shadow ring (covering both `writei`
  and `mmap` + `SYNC_PTR` via `SNDRV_PCM_INFO_EXPLICIT_SYNC`), and a gain change starts a 10 ms
  linear ramp after a ~10 ms safety margin (counting the period now playing, so with periods
  longer than 10 ms the margin is what is left of that period and a mute can take up to one
  period to start) and rescales the rest of the shadow ring without clicking or adding playback
  latency. Silence written directly by the ALSA core, and data from programs that never move
  `appl_ptr`, reach the shadow ring only when their period is next returned: up to one buffer
  late.
- Primary-channel attenuation for CarPlay spoken directions is modelled via Dirana3 Y-memory
  words `0x00f4_4088` and `0x00f4_4089` (`Vol_ChanGainPFL`/`PFR`, averaged relative to their
  `636` boot value, since both `nac-audio` and `nac-broadcast` apply one scalar gain per stream),
  so radio and main media duck during directions while `imxspdif,0` stays at its own volume. The
  values are what the firmware writes in the emulator; the loudness in a car was not measured. Tone,
  balance, fader, loudness, and other ducking paths are not modelled yet. The radio, whose sound
  reaches the DSP straight from the tuner on the unit, plays on the host at the primary channel's
  mute, volume, and attenuation ([broadcast.md](broadcast.md)).

## Checking it

In the guest:

```sh
cat /proc/asound/cards /proc/asound/pcm
cat /proc/asound/imxesai/pcm0p/sub0/hw_params    # PulseAudio's stream: S16_LE, 2 ch, 48000
cat /proc/asound/imxesai/pcm0p/sub0/status       # hw_ptr advances at 48000 frames a second
aplay -D hw:soundbluetooth,0 -r 8000 -c 1 -f S16_LE some.wav
```

Each device plays or records one stream at a time, on the unit as in the emulator: ALSA refuses a
second program with "busy" (or lets it wait, if it opened the device blocking) until the first
closes it.

[`nac-sound-test`](../guest/crates/nac-sound-test) checks the streams the firmware uses: that a
second open is refused, that the first still runs at its pace, with long periods and with
short ones, and that the stream works again
after a close. It plays silence, and skips streams the unit's programs hold. It also writes test
audio to `/dev/nac_mic` and expects it back sample for sample, from the driver and from
`pcm.voice` as the firmware's `arecord` records it. Install it with
`nac-boot --payload /usr/bin/nac-sound-test=<target>/x86_64-unknown-linux-musl/release/nac-sound-test`
and run `nac-sound-test` in the guest's root shell.
