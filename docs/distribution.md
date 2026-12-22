# What is in the executable

`make` produces one file, `nactwin.exe` (or `nactwin`). It embeds the emulator's runtime folder,
which it unpacks on first start. This page lists every file in it with its origin and licence, as
a basis for publishing the executable. It describes what `make release` builds: `make` lets
`local.mk` replace parts of the runtime (its kernel, QEMU, Mesa and others) with files from
elsewhere, `make release` refuses that.

**Nothing in it comes from the vehicle's firmware or another proprietary source.** The build needs
no firmware ([External files](emulator.md#external-files)), and everything is built from this
repository or from files that [`manifest.json`](../crates/nac-fetch/manifest.json) pins. Some
files have the names of firmware files because the firmware looks for them there; they are our
own. What the emulator needs of the firmware, it takes at run time from the update package the
user supplies.

## Built from this repository

| File in the runtime folder | What it is | Licence |
|---|---|---|
| (the program) | `nactwin` and its crates, the cockpit artwork, the coding catalogue (our descriptions of the firmware's keys) | MIT; other parts [below](#in-the-program) |
| `nac-init`, `nac-vucd`, `nac-lvdsd`, `nac-gnssd`, `nac-diranad`, `payload/usr/lib/nac-emu/csrd` | the guest's init and hardware daemons, static, with musl (MIT) and Rust crates (MIT, Apache-2.0 or BSD-3-Clause) | MIT |
| `payload/usr/lib/libEGL.so.1` | [`soft-gpu`](../guest/crates/soft-gpu), in place of Vivante's | MIT |
| `payload/usr/lib/libwlxs-sw-output.so` | [`sw-output`](../guest/crates/sw-output) | MIT |
| `payload/usr/lib/cinemo/libNmeVideoSoftShm.so` | [`soft-video`](../guest/crates/soft-video) | MIT |
| `payload/lib/modules/3.10.17.…-rt12/extra/`: `csr_sdio_mmc.ko`, `hydra_core.ko`, `hydra_proxy.ko`, `hydra_sdio.ko`, `oska.ko`, `uart.ko`, `unifi_sdio.ko`; `…/kernel/drivers/btrecovery/btrecovery.ko` | our drivers of the emulated Bluetooth and Wi-Fi chip ([`emu/kernel/modules/csr`](../emu/kernel/modules/csr)), under the names and in the folder the firmware's scripts load Qualcomm's from. `hydra_core` and `unifi_sdio` relay to the emulated chip, `uart` takes the chip's serial line, the others only stand in for theirs | GPL-2.0-only |
| `payload/usr/lib/nac-emu/nac_csr_link.ko` | their link to the host | GPL-2.0-only |

The three libraries link against the firmware's libraries, by name only: the build has stand-ins
made from lists of symbol names ([`firmware-stubs`](../guest/crates/firmware-stubs)).

## Built from other projects' sources

| File in the runtime folder | Source | Licence |
|---|---|---|
| `kernel`, `payload/lib/modules/6.6.165/` but for the next line | Linux 6.6.165 with the patches of [`emu/kernel`](../emu/kernel) | GPL-2.0-only |
| `payload/lib/modules/6.6.165/extra/cryptodev.ko` | cryptodev-linux 1.14, patched | GPL-2.0-or-later |
| `qemu-arm` | QEMU 11.2.0 with the patches of [`emu/qemu-arm`](../emu/qemu-arm); static, with the build system's glibc and GLib (LGPL-2.1-or-later), PCRE2 (BSD-3-Clause) and zlib-ng (Zlib) | GPL-2.0-only |
| `payload/usr/bin/sshd`, `sftp-server`, `ssh-keygen`, `payload/usr/lib/nac-emu/ssh/sshd-session` | OpenSSH 9.9p2, static, with musl (MIT) | BSD-style, `licenses/openssh/LICENCE` |
| `payload/usr/lib/libGLESv1_CM.so.1`, `libGLESv2.so.2`, `payload/usr/lib/soft-gpu/`: `libEGL_mesa.so.1`, `libgallium-24.3.4.so`, `libglapi.so.0` | Mesa 24.3.4, patched, and libdrm 2.4.124; with Zig's libc++ and compiler runtime (Apache-2.0 WITH LLVM-exception; MIT) | MIT |

## QEMU for Windows

Only in the Windows executable, in `qemu/`: files of the installer that
[qemu.weilnetz.de](https://qemu.weilnetz.de/w64/) publishes, unchanged.

- `qemu-system-x86_64.exe`: QEMU, GPL-2.0-only (`COPYING`, `COPYING.LIB`).
- `share/bios-256k.bin`, `share/vgabios-virtio.bin`: SeaBIOS, LGPL-3.0-only.
  `share/efi-virtio.rom`: iPXE, GPL-2.0-or-later.
  `share/linuxboot_dma.bin`, `share/kvmvapic.bin`, `share/keymaps/`: QEMU.
- `licenses/angle/LICENSE`: ANGLE's licence, from its repository.
- The DLLs, which come from MSYS2's CLANG64 packages. The licences are those the packages state
  for all they contain; a library alone may have a more permissive one.

| Package | Files | Licence |
|---|---|---|
| angleproject | `libEGL.dll`, `libEGL_vulkan_secondaries.dll`, `libGLESv1_CM.dll`, `libGLESv2.dll`, `libGLESv2_vulkan_secondaries.dll`, `libGLESv2_with_capture.dll`, `libVkICD_mock_icd.dll`, `libfeature_support.dll`, `libvk_swiftshader.dll` | BSD-3-Clause |
| aom | `libaom.dll` | BSD-2-Clause |
| atk | `libatk-1.0-0.dll` | LGPL-2.1-or-later |
| brltty | `brlapi-0.8.dll` | LGPL-2.1-or-later |
| brotli | `libbrotlicommon.dll`, `libbrotlidec.dll`, `libbrotlienc.dll` | MIT |
| bzip2 | `libbz2-1.dll` | its own (BSD-style) |
| cairo | `libcairo-2.dll`, `libcairo-gobject-2.dll` | LGPL-2.1-or-later OR MPL-1.1 |
| capstone | `libcapstone.dll` | BSD-3-Clause |
| curl | `libcurl-4.dll` | MIT |
| cyrus-sasl | `libsasl2-3.dll` | its own (BSD-style) |
| dav1d | `libdav1d-7.dll` | BSD-2-Clause |
| db | `libdb-6.2.dll` | AGPL-3.0-or-later |
| dtc | `libfdt-1.dll` | GPL-2.0-or-later |
| expat | `libexpat-1.dll` | MIT |
| fontconfig | `libfontconfig-1.dll` | its own (MIT-style) |
| freetype | `libfreetype-6.dll` | GPL-2.0-or-later OR FTL |
| fribidi | `libfribidi-0.dll` | LGPL-2.1-or-later |
| gdk-pixbuf2 | `libgdk_pixbuf-2.0-0.dll` | LGPL-2.1-or-later |
| gettext-runtime | `libintl-8.dll` | GPL-3.0-or-later AND LGPL-2.1-or-later |
| glib2 | `libgio-2.0-0.dll`, `libglib-2.0-0.dll`, `libgmodule-2.0-0.dll`, `libgobject-2.0-0.dll` | LGPL-2.1-or-later |
| gmp | `libgmp-10.dll` | LGPL-3.0-or-later AND GPL-2.0-or-later |
| gnutls | `libgnutls-30.dll` | GPL-3.0-or-later and LGPL-2.1-or-later |
| graphite2 | `libgraphite2.dll` | LGPL-2.1-or-later |
| gst-plugins-base | `libgstapp-1.0-0.dll` | LGPL-2.1-or-later |
| gstreamer | `libgstbase-1.0-0.dll`, `libgstreamer-1.0-0.dll` | LGPL-2.1-or-later |
| gtk3 | `libgdk-3-0.dll`, `libgtk-3-0.dll` | LGPL-2.1-or-later |
| harfbuzz | `libharfbuzz-0.dll` | MIT |
| highway | `libhwy.dll` | Apache-2.0 |
| jack2 | `libjack64.dll` | GPL-2.0-or-later AND LGPL-2.1-or-later |
| jbigkit | `libjbig-0.dll` | GPL-2.0 |
| jsoncpp | `libjsoncpp-27.dll` | MIT |
| lcms2 | `liblcms2-2.dll` | MIT AND GPL-3.0-or-later |
| lerc | `libLerc.dll` | Apache-2.0 |
| libavif | `libavif-16.dll` | BSD-2-Clause |
| libc++-runtime | `libc++.dll` | Apache-2.0 WITH LLVM-exception |
| libcacard | `libcacard-0.dll` | LGPL-2.1-or-later |
| libdatrie | `libdatrie-1.dll` | LGPL |
| libdeflate | `libdeflate.dll` | MIT |
| libepoxy | `libepoxy-0.dll` | MIT |
| libffi | `libffi-8.dll` | MIT |
| libiconv | `libiconv-2.dll` | LGPL-2.1-or-later |
| libidn2 | `libidn2-0.dll` | GPL-2.0-or-later and LGPL-3.0-or-later |
| libjpeg-turbo | `libjpeg-8.dll` | its own (BSD-style) |
| libjxl | `libjxl.dll`, `libjxl_cms.dll` | BSD-3-Clause |
| libnfs | `libnfs-16.dll` | BSD-2-Clause AND LGPL-2.1-or-later AND GPL-3.0-or-later |
| libpng | `libpng16-16.dll` | its own (libpng) |
| libpsl | `libpsl-5.dll` | MIT |
| libslirp | `libslirp-0.dll` | BSD-3-Clause |
| libssh | `libssh.dll` | LGPL-2.1-or-later |
| libssh2 | `libssh2-1.dll` | BSD-3-Clause |
| libsystre | `libsystre-0.dll` | BSD-2-Clause |
| libtasn1 | `libtasn1-6.dll` | GPL-3.0-or-later AND LGPL-2.1-or-later |
| libthai | `libthai-0.dll` | LGPL-2.1-or-later |
| libtiff | `libtiff-6.dll` | MIT |
| libtre | `libtre-5.dll` | BSD |
| libu2f-emu | `libu2f-emu-0.dll` | GPL-2.0-or-later |
| libunistring | `libunistring-5.dll` | LGPL-3.0-or-later OR GPL-3.0-or-later |
| libusb | `libusb-1.0.dll` | LGPL-2.1 |
| libwebp | `libsharpyuv-0.dll`, `libwebp-7.dll`, `libwebpdemux-2.dll` | BSD-3-Clause |
| libwinpthread | `libwinpthread-1.dll` | MIT AND BSD-3-Clause |
| libyuv | `libyuv.dll` | BSD-3-Clause |
| lz4 | `liblz4.dll` | BSD-2-Clause AND GPL-2.0-or-later |
| lzo2 | `liblzo2-2.dll` | GPL-2.0-or-later |
| ncurses | `libncursesw6.dll` | MIT |
| nettle | `libhogweed-7.dll`, `libnettle-9.dll` | GPL-2.0-or-later and LGPL-3.0-or-later |
| nspr | `libnspr4.dll`, `libplc4.dll`, `libplds4.dll` | MPL-2.0 |
| nss | `nss3.dll`, `nssutil3.dll` | MPL-2.0 |
| openssl | `libcrypto-4-x64.dll`, `libssl-4-x64.dll` | Apache-2.0 |
| opus | `libopus-0.dll` | BSD-3-Clause |
| orc | `liborc-0.4-0.dll` | its own (BSD-style) |
| p11-kit | `libp11-kit-0.dll` | BSD-3-Clause |
| pango | `libpango-1.0-0.dll`, `libpangocairo-1.0-0.dll`, `libpangoft2-1.0-0.dll`, `libpangowin32-1.0-0.dll` | LGPL-2.1 |
| pcre2 | `libpcre2-8-0.dll` | BSD-3-Clause |
| pixman | `libpixman-1-0.dll` | MIT |
| rav1e | `librav1e.dll` | BSD-2-Clause |
| sdl2-compat | `SDL2.dll` | Zlib |
| sdl2-image | `SDL2_image.dll` | Zlib |
| sdl3 | `SDL3.dll` | Zlib |
| snappy | `libsnappy.dll` | BSD-3-Clause |
| spice | `libspice-server-1.dll` | LGPL-2.1-or-later |
| svt-av1 | `libSvtAv1Enc-4.dll` | BSD-3-Clause-Clear |
| usbredir | `libusbredirparser-1.dll` | GPL-2.0-or-later AND LGPL-2.1-or-later |
| virglrenderer | `libvirglrenderer-1.dll` | MIT |
| xz | `liblzma-5.dll` | 0BSD AND LGPL-2.1-or-later AND GPL-2.0-or-later |
| zlib | `libz-1.dll`, `zlib1.dll` | Zlib |
| zstd | `libzstd.dll` | BSD-3-Clause OR GPL-2.0-or-later |

## In the program

| Part | Licence |
|---|---|
| Rust crates | permissive (MIT, Apache-2.0, BSD, ISC, Zlib, Unicode-3.0, CDLA-Permissive-2.0), but for Symphonia, the radio's decoder, and `option-ext`: MPL-2.0 |
| fonts of the user interface (from egui) | OFL-1.1, Ubuntu font licence, MIT |
| the cluster's fonts, Science Gothic and Questrial | OFL-1.1 |
| FM transmitters, from German Wikipedia (also `licenses/transmitters/`) | CC BY-SA 4.0 |
| radio streams, from radio-browser.info | public domain |

## What is missing for publishing

The runtime carries the licence texts of QEMU, ANGLE, OpenSSH and the transmitter data only. To
publish the executable, these are still needed:

1. The source of the GPL and LGPL parts, or a written offer of it: the kernel with our patches and
   modules, cryptodev-linux, both QEMUs, the firmware of `qemu/share/`, and the DLLs under the
   GPL and LGPL. For what `make` builds, that is this repository at the released version and the
   pinned archives. For the DLLs, the source packages of the versions in the installer have to be
   found.
2. The licence texts and copyright notices of everything else: Linux, cryptodev-linux, Mesa,
   libdrm, musl, glibc, GLib, PCRE2, zlib-ng, LLVM's libraries, SeaBIOS, iPXE, every DLL, the Rust
   crates and the fonts, and this project's own `LICENSE`.
3. A check of `libdb-6.2.dll` (Berkeley DB): its AGPL-3.0 can't be combined with QEMU's
   GPL-2.0-only files. QEMU loads it through JACK (`libjack64.dll`), so leaving it out needs a
   QEMU built without JACK. GPL-3.0 and LGPL-3.0 libraries next to QEMU need the same check.
4. A decision about trademarks: the artwork shows Citroën's name and chevrons on the cockpit's
   start screen, and names such as "Citroën" and "Continental" appear in the program.
