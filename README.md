# nactwin

A digital twin of the Continental NAC head unit.

The NAC is the infotainment head unit of many Peugeot, Citroën, DS and Opel cars from the late
2010s; this project starts from a Wave 2 unit in a 2017 Citroën C4 Grand Picasso. nactwin documents
what's inside and builds the tooling to run and modify the original software on a desk.

The virtual dashboard boots the original update packages in an emulator. You can use both
screens, the steering-wheel and panel buttons and the vehicle signals, with a fast edit-and-test
loop for custom changes. See [Architecture](docs/architecture.md) for diagrams of how
nactwin compares with the real car, how each hardware part is emulated, and what runs where.

## About this project

nactwin exists because I wanted a development environment for the entertainment system in my own
car. That is still its main purpose. If it's useful to anyone else, great, and contributions are
welcome.

The cockpit was recreated with AI from photos of that car, so there is only this one model: a
left-hand-drive Citroën C4 Grand Picasso II with an automatic gearbox. I have no others to go by.

## Independent project

nactwin is an independent hobby and research project. It is not affiliated with or endorsed by
Citroën, Stellantis, Continental or TomTom. You need your own firmware update file to run the head
unit, and a map update file for its navigation.

The MIT license covers our code and drawings, with the [exceptions listed below](#license).
The names and logos shown belong to their respective owners. This project does not license them.

## Documentation

| Document | Contents |
|---|---|
| [Architecture](docs/architecture.md) | Diagrams and overview: real car vs. nactwin, the process layer stack, emulated components, boot and VUC lifecycle, what runs where |
| [Firmware updates](docs/firmware-update.md) | Media format, encryption and signing, how the unit verifies updates, security notes |
| [Hardware](docs/hardware.md) | SoC, memory, storage, how buttons, touch, displays and vehicle signals reach Linux |
| [Boot chain](docs/boot.md) | The bootloader's choice of system and its kernel parameters, the kernel's initramfs and the early audio, the test software; how the emulator boots the same way |
| [GPIOs](docs/gpio.md) | The SoC's GPIO lines as the firmware numbers them, and the emulated peripherals' end of them |
| [Connectivity](docs/connectivity.md) | Telematics box, Wi-Fi, online services, TLS trust |
| [Emulator](docs/emulator.md) | Design, how to run it, status and roadmap |
| [What is in the executable](docs/distribution.md) | Every file `make` embeds in `nactwin`, with origin and licence, and how the downloads are published |
| [User mode](docs/usermode.md) | How the firmware's ARMv7 processes run under `qemu-arm` in a hypervisor-accelerated virtual machine |
| [I2C buses](docs/i2c.md) | The unit's I2C devices as the firmware reaches them, and the emulator's buses for emulated devices |
| [Sound](docs/sound.md) | The unit's sound cards and audio DSP, and the emulated sound cards playing on the PC |
| [Broadcast](docs/broadcast.md) | What the radio receives where the car is: real transmitters, their reception, RDS, the stations' live streams |
| [Bluetooth and Wi-Fi chip](docs/bluetooth-wifi-chip.md) | The CSR9300, its driver and bring-up, the firmware's Bluetooth stack, and the emulated chip |
| [Vehicle controller](docs/vuc.md) | The VUC's channels to the firmware, the lifecycle, and the emulated VUC with its link to the vehicle |
| [Instrument cluster](docs/cluster.md) | How the panoramic cluster displays radio, media, phone, navigation guidance, speed limit and time from the head unit and the BSI |
| [NAND](docs/nand.md) | The raw NAND: geometry, partitions, the firmware's block manager NBA, and the emulated chip |
| [Image I/O](docs/imageio.md) | The firmware's images on raw flash: the hardware info, the bootloader's exchange data, `/proc/oip/ssw/shm_access` |
| [Low-voltage detector](docs/vlow.md) | `/dev/vlow`: undervoltage and the persistence's emergency page, on the unit and in the emulator |
| [CAAM key sealing](docs/caam.md) | How the unit seals its encrypted file store's key with the i.MX CAAM, and the emulated CAAM |
| [Compositor output ABI](docs/winston-output-abi.md) | The interface between the Wayland compositor and its display output plugin |
| [GPU acceleration](docs/gpu-acceleration.md) | Host GPU rendering over `virgl`, Windows ANGLE bundling, readback stall fix and measured frame times |
| [Apple authentication chip](docs/carplay-chip.md) | The chip the firmware needs for CarPlay, and the emulated one for the user's own key and certificate |
| [Telematics box](docs/atb.md) | How the head unit sees the ATB (USB identity, link, MQTT topics, call pop-ups), and the emulated box |
| [USB](docs/usb.md) | The unit's emulated onboard USB 2.0 hub and passing physical host USB devices from Windows to the emulated unit without replacing Windows drivers |
| [Virtual dashboard](docs/dashboard.md) | What the front end recreates and which unit owns each control |
| [Coding reference](docs/coding-reference.md) | The unit's secured and editable vehicle coding keys, grouped by topic |
| [nac-coding](nac-coding/README.md) | The tool that changes a real unit's coding over SSH: how to use it, its safeguards |

## Repository

| Path | Contents |
|---|---|
| `crates/` | Host-side Rust: `nac-firmware` reads update packages and decrypts their payloads (CLI `nac-unpack`); `nac-image` describes the emulated unit's filesystems; `nac-emu` runs it in QEMU (CLI `nac-boot`); `nac-check` runs an automated end-to-end lifecycle check from a fresh unit through factory loading, update and HMI hold; `nac-testbed` is a headless test library that boots throwaway QCOW2 overlays of a prepared read-only unit for fault and power-loss tests; `nac-vuc`, `nac-cluster`, `nac-lvds`, `nac-atb`, `nac-gnss`, `nac-dirana`, `nac-mfi`, `nac-usb-hub` and `nac-usb` are emulated and host-bridged components (the vehicle controller, the instrument cluster, the touchscreen's LVDS back-channel, the telematics box, the positioning hardware, the tuners and audio DSP, the Apple authentication chip, the onboard USB 2.0 hub, physical USB passthrough); `nac-broadcast` is what is on air around the car (CLI `nac-broadcast`); `nac-ssh` is the OpenSSH transport for PC tools talking to a unit; `nac-fetch` fetches the external files the build needs, as its `manifest.json` pins them; `nactwin` is the virtual dashboard app |
| `guest/` | Rust that runs inside the head unit: `no_std` libraries for its ARMv7 soft-float userland, the emulator's initramfs init, guest daemons, and standalone test/benchmark tools (`nac-bench`) |
| `emu/` | Emulator: the guest kernel's build for x86-64 and arm64 (`make kernel`, `emu/kernel/nac-common.config`, patches and drivers), the static `qemu-arm` interpreter build (`emu/qemu-arm/`, `make qemu-arm`), and guest tools |
| `nac-coding/` | A tool of its own for real units, with its own workspace and Makefile: changes the coding from a PC over SSH (`crates/nac-coding` for the PC, `crates/nac-coding-agent` for the unit, `crates/nac-coding-link` for both) |

## Installing

Download nactwin from the [releases](https://github.com/lloesche/nactwin/releases):

| System | File |
|---|---|
| Windows 10 or later, x86-64 | `nactwin-<version>-windows-x86_64.zip` |
| macOS 15 or later, Apple silicon | `nactwin-<version>-macos-aarch64.zip` |
| Linux, x86-64 | `nactwin-<version>-linux-x86_64.tar.xz` |

"Latest build" is the newest state of the project, rebuilt with every change. "Prebuilt parts" isn't
the app, but what `make` downloads.

You also need two update files of your own for the NAC, both `.tar` archives. They aren't included and
can't be downloaded here:

- the **firmware**, without which nothing runs;
- the **maps**, without which the navigation stays empty, on the touchscreen and in the instrument
  cluster. Everything else works without them.

**Windows**

1. Unpack the zip into a folder of its own: the app keeps its data beside `nactwin.exe`.
2. In *Turn Windows features on or off*, enable *Windows Hypervisor Platform* and restart.
3. Start `nactwin.exe`. It isn't signed, so Windows may warn: click *More info*, then *Run anyway*.

**Mac**

1. Unpack the zip and move `nactwin.app` to Applications.
2. Open it. macOS blocks the app when you first open it, because it isn't notarised by Apple. Click
   *Done*, not *Move to Trash*.
3. To allow it, open System Settings > Privacy & Security within an hour, click *Open Anyway* under
   Security and enter your login password. A Mac managed by a company may not allow it.

**Linux**

Unpack the archive and start `nactwin`. It needs glibc 2.39 or later, ALSA's library
(`libasound.so.2`) and access to `/dev/kvm`.

Then drop both files onto the window. As in the car, press the brake and START/STOP: click the brake
pedal, then the button. The first start installs the firmware, which takes a while. For it, the app
fetches the published key of your firmware's version from
[psa-nac-firmware-reverse-engineering](https://github.com/ludwig-v/psa-nac-firmware-reverse-engineering),
unless you drop a key as well.

**What isn't done yet**

- On the Mac, 3D such as the navigation's map is slow: it is drawn without the graphics card.
- Nobody has run it on Linux with a real unit's firmware so far.

## Building

`make` builds the app and downloads the rest, QEMU and what runs in the emulated machine, prebuilt
for exactly the sources at hand. The result is one file: `target/dist/nactwin.exe`
(`target/dist/nactwin` on Linux). `target/release/` is cargo's working folder. `make` needs no
firmware. First it checks for what it can't fetch by itself and names all that is missing with the
commands that install it: Rust, Git, some packages on Linux, and GCC on Windows (in an MSYS2 UCRT64
shell, where `make` is `mingw32-make`).

A part that isn't published for these sources, for example because you changed its files, is built
here. That takes more Linux packages, and on Windows WSL. `make prebuilt` builds every part, and
`make PREBUILT=no` the app with them ([Prebuilt parts](docs/emulator.md#prebuilt-parts)).

On Apple silicon Macs, `make` works with Apple's command line tools.

```sh
make          # the dashboard app, ready to run: target/dist/nactwin, runtime embedded
make download # only fetch what make needs into vendor/ (make does it by itself)
make code     # build host and guest code only (release)
make test     # run all tests
make check    # formatting, lints and tests
make run             # boot the emulator (settings in local.mk, see docs/emulator.md)
make check-lifecycle # automated headless lifecycle check from factory load to HMI hold
make release         # make for publishing: refuses parts of the runtime replaced in local.mk
make radio-data      # refresh the bundled transmitter catalogue, attribution and stream table
make qemu            # build the QEMU that runs the machine; make does it too
make diagrams        # re-render docs/diagrams/*.mmd to SVG (needs Node/npx; caches under data/)
```

Sources and tools of other projects are pinned, checked and, like the parts, kept in `vendor/`
([External files](docs/emulator.md#external-files)). Machine-specific settings go in an untracked
`local.mk`, which the Makefile includes. Firmware, keys and anything derived from them are not part of this
repository; [what is in the executable](docs/distribution.md) lists what is.

The dashboard app is `nactwin` (`nactwin --help`): drop the firmware and map update packages onto
the executable or its window, then press the brake and START/STOP as in the car (or start it with
`--start`): the head unit powers on, the firmware is decrypted and booted in the emulator, and the
cockpit shows its two outputs. By default STOP blanks the screens and mutes audio. Before the bus
sleeps, START resumes the session. The power/volume knob can also resume it unless power save is
active. The app's own messages appear in the sidebar. `make` bundles the emulator runtime in the
portable executable. The app keeps its data in `nactwin-data` alongside it, or as a Mac app bundle
in `~/Library/Application Support/nactwin` ([Data folder](docs/dashboard.md#data-folder), also on
how to remove everything). Like the car, the unit keeps what is installed on it: once the firmware
(and maps) are installed, START boots them without the packages, and a package dropped later is an
update, installed at the next start. A fresh unit goes through factory loading and update before the
first production boot. Later starts reuse the NAND and eMMC. A laptop in the cockpit shows the debug
UART's boot messages and provides a root shell. See [docs/emulator.md](docs/emulator.md) for the
runtime and `--vnc` to show an emulator started separately.

### Dashboard network requests

**Use my IP-based location** asks [IPWhois](https://ipwhois.io/) once per click for an
approximate GPS position based on your public IP address. The app saves the city and coordinates
rounded to 0.1° in `settings.json` for the next start and later boots. Set a position manually
or choose **Hamburg loop** to return to Hamburg. The app never runs the lookup automatically.

**Real weather** is on by default for local machines. While the head unit runs, the app fetches
the outside temperature from [Open-Meteo](https://open-meteo.com/) every 15 minutes for the GPS
position rounded to 0.1° (about 10 km). It makes no weather requests
while the unit is not running.
The outside temperature uses its current air temperature at two metres, rounded to whole
degrees Celsius. If a request fails, the app keeps the last reading for that place in memory
or uses the fixed temperature (initially 20 °C). Turn off **Real weather** in the sidebar
to set a fixed temperature and stop further weather requests. External machines use the
fixed value. If settings cannot be read, weather requests stay off until you switch them
back on or fix the settings file.

With radio sound enabled, the app also connects to the tuned station's
[live stream](docs/broadcast.md).

**Place / Start** and **Destination** only query the network when you press Enter in them, or switch
the autopilot on after changing them (never while typing):
[Nominatim](https://nominatim.openstreetmap.org/) receives the entered address text and [FOSSGIS
OSRM](https://routing.openstreetmap.de/) receives the start and destination coordinates, both
rate-limited to ≤ 1 request/s with an identifying `User-Agent` and local caching. Both service base
URLs can be overridden in `settings.json` (`geocode_url`, `route_url`). Report OpenStreetMap data
errors at [openstreetmap.org/fixthemap](https://www.openstreetmap.org/fixthemap).

### Vehicle coding

Open **Vehicle coding** in the sidebar after starting a local unit to browse or search its
firmware's coding keys by topic group, readable name, PSA code, or hex identifier. Switches use
checkboxes, documented choices use dropdowns with a raw-hex fallback, and other values use a byte
or fixed-length hex editor. Hover any key for its description, value meanings, and whether it comes
from the car's secured coding or the firmware default. Changes apply on the next boot. **Reset to
my car** restores the car's settings; **Firmware factory defaults** restores the values supplied by
the update. Both ask for confirmation and keep the unit's data and profiles. See
[docs/coding-reference.md](docs/coding-reference.md) for the complete key table.

## Related work

- [psa-nac-firmware-reverse-engineering](https://github.com/ludwig-v/psa-nac-firmware-reverse-engineering):
  decryption keys, update-media scripts, and public NAC telecoding zone reference used as
  background when documenting the unit's coding keys
- [open-my-nac](https://github.com/ludwig-v/open-my-nac): root access over USB

## License

[MIT](LICENSE), except:

- the Linux kernel patches in `emu/kernel/*.patch`, which are GPL-2.0-only like the kernel they
  change;
- the QEMU patches in `emu/qemu-arm/*.patch` and `emu/qemu/*.patch`, which are GPL-2.0-or-later;
- the bundled cluster fonts in `crates/nactwin/assets/fonts/` (`Cluster260-Regular.ttf` from
  Science Gothic and `Questrial-Regular.ttf`), which are licensed under the SIL Open Font
  License 1.1 (see their `OFL.txt` files);
- the bundled FM transmitter catalogue in
  `crates/nac-broadcast/data/transmitters/transmitters.tsv`, which is adapted from German
  Wikipedia articles on transmitter sites and licensed under
  [CC BY-SA 4.0](crates/nac-broadcast/data/transmitters/LICENSE) (see
  [ATTRIBUTION.md](crates/nac-broadcast/data/transmitters/ATTRIBUTION.md));
- the route `crates/nactwin/assets/routes/hamburg-ring-2.gpx`, which holds data
  © [OpenStreetMap](https://www.openstreetmap.org/copyright) contributors and is licensed under
  the [Open Database License 1.0](https://opendatacommons.org/licenses/odbl/1-0/) (ODbL).

IP location estimates by [IPWhois](https://ipwhois.io/terms) via `ipwho.is`.

Weather data by [Open-Meteo](https://open-meteo.com/) under
[CC BY 4.0](https://creativecommons.org/licenses/by/4.0/). The
[free API](https://open-meteo.com/en/terms) is for non-commercial use.

The bundled stream table in `crates/nac-broadcast/data/streams.tsv` holds factual live stream
URLs prefetched from [radio-browser.info](https://www.radio-browser.info/) (whose accumulated
directory metadata is dedicated to the public domain; see
[crates/nac-broadcast/data/README.md](crates/nac-broadcast/data/README.md)).
`make bench` fetches unmodified EEMBC CoreMark v1.02 at build time (Apache-2.0 plus the CoreMark Acceptable Use Agreement; CoreMark® is a registered
trademark of EEMBC), which is not committed to this repository.
