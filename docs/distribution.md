# What is in the executable

`make` produces one file, `nactwin.exe` (or `nactwin`). It embeds the emulator's runtime folder,
which it unpacks on first start. This page lists every file in it with its origin and licence, as
a basis for publishing the executable. It describes what `make release` builds: `make` lets
`local.mk` replace parts of the runtime (its kernel, QEMU, Mesa and others) with files from
elsewhere, `make release` refuses that. The [prebuilt parts](emulator.md#prebuilt-parts) it may
fetch are built by GitHub from exactly the same sources.

**Nothing in it comes from the vehicle's firmware or another proprietary source.** The build needs
no firmware ([External files](emulator.md#external-files)), and everything is built from this
repository or from files that [`manifest.json`](../crates/nac-fetch/manifest.json) pins, except for
the static libraries that `qemu-arm` (glibc, libgcc, GLib and zlib) and OpenSSH (musl) take from
the Linux system that builds them. Some files have the names of firmware files because the firmware
looks for them there; they are our own. What the emulator needs of the firmware, it takes at run
time from the update package the user supplies.

## Built from this repository

| File in the runtime folder | What it is | Licence |
|---|---|---|
| (the program) | `nactwin` and its crates, the cockpit artwork, the coding catalogue (our descriptions of the firmware's keys) | MIT; other parts [below](#in-the-program) |
| `nac-init`, `nac-vucd`, `nac-lvdsd`, `nac-gnssd`, `nac-diranad`, `payload/usr/lib/nac-emu/csrd`, `payload/usr/lib/nac-emu/mfid`, `payload/usr/lib/nac-emu/usbd` | the guest's init and hardware daemons, static, with musl (MIT) and Rust crates (MIT, Apache-2.0 or BSD-3-Clause) | MIT |
| `payload/usr/lib/libEGL.so.1` | [`soft-gpu`](../guest/crates/soft-gpu), in place of Vivante's | MIT |
| `payload/usr/lib/libwlxs-sw-output.so` | [`sw-output`](../guest/crates/sw-output) | MIT |
| `payload/usr/lib/cinemo/libNmeVideoSoftShm.so` | [`soft-video`](../guest/crates/soft-video) | MIT |
| `payload/usr/lib/cinemo/libNmeCarPlaySha256.so` | [`carplay-hash`](../guest/crates/carplay-hash), with Rust crates (MIT or Apache-2.0) | MIT |
| `payload/lib/modules/3.10.17.…-rt12/extra/`: `csr_sdio_mmc.ko`, `hydra_core.ko`, `hydra_proxy.ko`, `hydra_sdio.ko`, `oska.ko`, `uart.ko`, `unifi_sdio.ko`; `…/kernel/drivers/btrecovery/btrecovery.ko` | our drivers of the emulated Bluetooth and Wi-Fi chip ([`emu/kernel/modules/csr`](../emu/kernel/modules/csr)), under the names and in the folder the firmware's scripts load Qualcomm's from. `hydra_core` and `unifi_sdio` relay to the emulated chip, `uart` takes the chip's serial line, the others only stand in for theirs | GPL-2.0-only |
| `payload/usr/lib/nac-emu/nac_csr_link.ko` | their link to the host | GPL-2.0-only |

The four libraries link against the firmware's libraries, by name only: the build has stand-ins
made from lists of symbol names ([`firmware-stubs`](../guest/crates/firmware-stubs)).

## Built from other projects' sources

| File in the runtime folder | Source | Licence |
|---|---|---|
| `kernel`, `payload/lib/modules/6.6.165/` but for the next line | Linux 6.6.165 with the patches of [`emu/kernel`](../emu/kernel) | GPL-2.0-only |
| `payload/lib/modules/6.6.165/extra/cryptodev.ko` | cryptodev-linux 1.14, patched | GPL-2.0-or-later |
| `qemu-arm` | QEMU 11.2.0 with the patches of [`emu/qemu-arm`](../emu/qemu-arm); static, with the build system's glibc and GLib (LGPL-2.1-or-later), zlib (Zlib) and libgcc (GPL-3.0-or-later WITH GCC-exception-3.1) | GPL-2.0-only |
| `payload/usr/bin/sshd`, `sftp-server`, `ssh-keygen`, `payload/usr/lib/nac-emu/ssh/sshd-session` | OpenSSH 9.9p2, static, with musl (MIT) | BSD-style, `licenses/openssh/LICENCE` |
| `payload/usr/lib/libGLESv1_CM.so.1`, `libGLESv2.so.2`, `payload/usr/lib/soft-gpu/`: `libEGL_mesa.so.1`, `libgallium-24.3.4.so`, `libglapi.so.0` | Mesa 24.3.4, patched, and libdrm 2.4.124; with Zig's libc++ and compiler runtime (Apache-2.0 WITH LLVM-exception; MIT) | MIT |

## QEMU for Windows

In the Windows executable, in `qemu/`: QEMU 11.2.0 with only the parts the machine uses, built by
[`make qemu`](emulator.md#qemu). Its licence texts are in `qemu/COPYING`, `qemu/COPYING.LIB` and
`qemu/licenses/`.

| File in `qemu/` | Source | Licence |
|---|---|---|
| `qemu-system-x86_64.exe` | QEMU 11.2.0 with the changes of [`emu/qemu`](../emu/qemu) | GPL-2.0-only |
| linked into it | GLib 2.90.3, usbredir 0.15.0 (its parser) | LGPL-2.1-or-later |
| | proxy-libintl 0.5 | LGPL-2.0-or-later |
| | libslirp 4.9.8, PCRE2 10.50 | BSD-3-Clause |
| | libfdt, of dtc | GPL-2.0-or-later OR BSD-2-Clause |
| | pixman 0.46.4, virglrenderer 1.3.0 | MIT |
| | libpng 1.6.59 | libpng-2.0 |
| | zlib 1.4 | Zlib |
| | Zig's compiler runtime; mingw-w64's C runtime | MIT; its own (permissive) |
| `libepoxy-0.dll` | libepoxy 1.5.10 | MIT |
| `libEGL.dll`, `libGLESv2.dll` | ANGLE 2.1.r25748, MSYS2's package | BSD-3-Clause |
| `libc++.dll` | libc++ 23.1.8, MSYS2's package | Apache-2.0 WITH LLVM-exception |
| `zlib1.dll` | zlib 1.4, MSYS2's package | Zlib |
| `share/bios-256k.bin` | SeaBIOS, as QEMU's release has it | LGPL-3.0-only |
| `share/efi-virtio.rom` | iPXE, as QEMU's release has it | GPL-2.0-or-later |
| `share/linuxboot_dma.bin`, `share/kvmvapic.bin`, `share/keymaps/` | QEMU | GPL-2.0-only |

The sources of the GPL and LGPL parts are the archives that
[`manifest.json`](../crates/nac-fetch/manifest.json) pins, built with
[`emu/qemu`](../emu/qemu); QEMU's release also holds those of SeaBIOS and iPXE.

## QEMU for Linux

In the Linux executable, `qemu/` differs from the one for Windows in this:

| File in `qemu/` | Source | Licence |
|---|---|---|
| `qemu-system-x86_64` | as on Windows, but without GLib, PCRE2, usbredir and virglrenderer, which are in the files below, and without proxy-libintl and mingw-w64's C runtime | GPL-2.0-only |
| `lib/libglib-2.0.so.0`, `lib/libgmodule-2.0.so.0` | GLib 2.90.3 | LGPL-2.1-or-later |
| linked into GLib | PCRE2 10.50 | BSD-3-Clause |
| `lib/libepoxy.so.0` | libepoxy 1.5.10, in place of `libepoxy-0.dll` | MIT |
| `share/*.so` | QEMU's modules for sound, graphics and USB redirection | GPL-2.0-only |
| linked into the modules | usbredir 0.15.0 (its parser) | LGPL-2.1-or-later |
| | libdrm 2.4.124, pixman 0.46.4, virglrenderer 1.3.0 | MIT |

It has no ANGLE, libc++ or `zlib1.dll`. glibc, `libgbm`, `libEGL` and `libpulse` are the system's
and not in the executable. An executable built on arm64, which
isn't published, has no QEMU: it uses the system's.

## QEMU for macOS

In the Mac app, `qemu/` has QEMU 11.2.0 as `qemu-system-aarch64`, with GLib, usbredir, proxy-libintl,
libslirp, PCRE2, libfdt, pixman and libpng of the table for Windows linked into it, and of `share/`
only `efi-virtio.rom` and `keymaps/`. zlib and everything else is the system's.

## In the program

| Part | Licence |
|---|---|
| Rust crates | permissive (MIT, Apache-2.0, BSD, ISC, Zlib, Unicode-3.0, CDLA-Permissive-2.0), but for Symphonia, the radio's decoder, and `option-ext`: MPL-2.0 |
| fonts of the user interface (from egui) | OFL-1.1, Ubuntu font licence, MIT, Bitstream Vera licence |
| the font of the window's title bar on Wayland, Cantarell (from sctk-adwaita) | OFL-1.1 |
| on Windows, mingw-w64's C runtime and winpthreads | their own (permissive) |
| the route `crates/nactwin/assets/routes/hamburg-ring-2.gpx`, with OpenStreetMap data | ODbL 1.0; the sidebar names OpenStreetMap's contributors and the licence |
| the cluster's fonts, Science Gothic and Questrial | OFL-1.1 |
| FM transmitters, from German Wikipedia (also `licenses/transmitters/`) | CC BY-SA 4.0 |
| radio streams, from radio-browser.info | public domain |

## Publishing

[`release.yml`](../.github/workflows/release.yml) builds a download for each system, with
`make release` and [`release/pack-app.sh`](../release/pack-app.sh): `nactwin.exe`, the program for
Linux on x86-64, and `nactwin.app`. A push to `main` publishes them as the pre-release `latest`, in
place of the last. A tag `v<version>`, which has to be the version in `crates/nactwin/Cargo.toml`,
publishes them as a release of its own, with the sources beside them. Both wait for the checks of
[`ci.yml`](../.github/workflows/ci.yml).

**Licences.** Each download has a folder `licenses/`, on a Mac in the app's `Contents/Resources/`:

| In `licenses/` | Of what |
|---|---|
| `nactwin.txt` | the program: our own licence, every Rust crate, Rust's standard library, fonts, map data ([`app-licenses.py`](../release/app-licenses.py)) |
| `guest-linux-<arch>.txt`, `guest-code.txt`, `qemu-<system>-x86_64.txt` | the prebuilt parts, with what is linked into them, such as `qemu-arm`'s glibc and GLib ([`licenses.py`](../release/licenses.py)) |
| `qemu/`, `openssh/`, `transmitters/` | QEMU and its libraries, OpenSSH, the catalogue of FM transmitters |
| `SOURCES.txt` | where the sources are |

Some crates come without a licence text. They get the standard text of the licence they name, with
the authors they name.

**Sources.** The release has the complete sources of the GPL and LGPL programs beside the downloads,
as the archives the prebuilt parts were published with: the pinned releases, our patches, modules
and build scripts, and Ubuntu's source packages of the glibc, GLib and zlib linked into
`qemu-arm`. QEMU's release holds those of SeaBIOS and iPXE. The archive of QEMU for Linux also covers
the one for macOS. For the crates under the MPL, `nactwin.txt` has the address of each one's source.

**Trademarks.** The cockpit shows Citroën's name and chevrons, as the car does, and names such as
"Citroën" and "Continental" appear in the program. They stay, with the disclaimer in the
[README](../README.md#independent-project) and in the app's sidebar: an independent project, not
affiliated with their owners, whose names and logos it doesn't license.

## What is missing for publishing

Nothing that the licences ask for is known to be missing, but no lawyer has looked at it. Open are:

- **Signatures.** Neither Windows nor macOS knows the publisher, so both warn at the first start.
- **The Mac app has no icon**, and nobody has yet opened it as a download.
- **An executable from `make` alone**, without `pack-app.sh`, doesn't have all the texts: to pass one
  on, pack it.
