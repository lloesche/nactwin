# nactwin

A digital twin of the Continental NAC head unit (Wave 2, firmware 21.08.90.52): firmware
analysis, an emulator that boots the original software, and a portable "virtual
dashboard" app for running and modifying it with a fast edit-and-test loop. Start with
`README.md`; the topic documents are in `docs/`.

Machine- and person-specific instructions live in `CLAUDE.local.md` (not tracked).

## Repository map
- `docs/` — findings and design: firmware updates, hardware, connectivity, telematics box,
  emulator, winston output ABI, dashboard, coding reference.
- `crates/` — host-side Rust: `nac-firmware` (update packages, payload decryption), `nac-image`
  (the emulated unit's filesystems: writable partitions and the emulation overlay — the single
  place for every change to firmware files), `nac-emu` (QEMU machine, initramfs, QMP; CLI
  `nac-boot`), `nac-vuc` (the emulated vehicle controller: link protocol, device frames,
  behaviour), `nac-lvds` (the touchscreen's emulated LVDS back-channel: `/dev/lvds_ts`, the
  touch path, the touch link), `nac-cuse` and `nac-link` (what the emulated components share:
  the CUSE protocol, the host links' line framing), `nac-cluster` (the vehicle's instrument
  cluster: pure CAN decoders for audio, media, phone, navigation guidance, speed limit and clock),
  `nac-atb` (the emulated telematics box: USB redirection, CDC Ethernet device, MQTT behaviour),
  `nac-gnss` (the emulated positioning: the SiRF receiver's behaviour and protocol, the inertial
  sensors' motion, the position link), `nac-usb` (physical host USB device passthrough behind a
  cross-platform backend interface: on Windows `usbipd-win` + `usb-redir`, and WinUSB for iPhones),
  `nac-iphone` (wired CarPlay: the bridge between an iPhone and the unit's USB gadget), `nac-mfi`
  (the unit's Apple authentication chip, in software), `nac-files` (writing files atomically),
  `nac-ssh` (OpenSSH transport for PC tools talking to a unit), `nac-iphone` (the
  USB bridge between an iPhone and the unit's gadget for wired CarPlay), `nac-check` (the
  automated headless end-to-end lifecycle check from a fresh unit through factory loading, update
  and HMI hold), `nac-testbed` (headless test library booting throwaway QCOW2 overlays of a
  prepared read-only unit for fault and power-loss tests), `nac-fetch` (the build's downloads: every
  external file is pinned in its `manifest.json`, never fetched by a script) and `nactwin` (the
  dashboard app).
- `guest/` — Rust that runs inside the head unit: `no_std` shared libraries for ARMv7 soft-float
  EABI for the firmware's own EGLIBC 2.11 (`guest/.cargo/config.toml`,
  `guest/link/eglibc-2.11.ld` explains a loader quirk), linked with rust-lld against stand-ins for
  the firmware's libraries that `firmware-stubs` makes from lists of the symbols we use: the build
  needs no firmware. The static binaries use musl.
  `make guest` builds the libraries and the ARMv7 benchmark `nac-bench`
  (`armv7-unknown-linux-musleabi`). `make guest-native` builds the initramfs init `nac-init`,
  the daemons `nac-vucd` (vehicle controller), `nac-lvdsd` (LVDS back-channel), `nac-gnssd`
  (GNSS receiver), `nac-diranad` (Dirana3), `nac-csrd` (Bluetooth/Wi-Fi), `nac-mfid` (CarPlay chip)
  and `nac-usbd` (USB device role) with their shared
  `guest-daemon`, and the tests `nac-vlow-test` and `nac-gpio-test` for
  `x86_64-unknown-linux-musl` or `aarch64-unknown-linux-musl` (`GUEST_ARCH`).
- `emu/` — the guest kernel for x86-64 and arm64 (`emu/kernel/`: `build.sh`, run by `make kernel`;
  `nac-common.config` and one small config per architecture; the patches in the order of `series`, where every kernel change goes), the
  static `qemu-arm` interpreter (`emu/qemu-arm/`: `build.sh`, run by `make qemu-arm`; patches in
  `series`), static musl OpenSSH (`emu/openssh/`: `build.sh`, run by `make openssh`), the host's
  QEMU with only what the machine uses (`emu/qemu/`: `build.sh`, run by `make qemu`),
  guest shell (`nacsh.py`), screenshots.
- `nac-coding/` — a tool for real units, not part of the emulator: changes the coding over SSH. A
  Cargo workspace of its own with its own Makefile and `README.md`: `nac-coding` (PC: TUI, CLI,
  backup, safeguards), `nac-coding-agent` (static ARMv7 program that runs on the unit) and
  `nac-coding-link` (what they share). It takes the settings' names from `nac-image`. Every setting
  that is open without `--dangerous` is on the reviewed list in `review.rs`; when in doubt, it stays
  off it.

## Build and checks
- `make` builds the runnable app (`target/dist/nactwin`, the emulator runtime embedded: kernel,
  guest code, client graphics, QEMU), `make code` only host and guest code (release),
  `make test` runs all tests, `make check` is formatting + lints (`clippy -D warnings`, both
  workspaces) + tests — the gate before a merge.
  `make kernel` builds the guest kernel (in WSL on Windows), `make kernel-test` boots it as far as
  `nac-init` on an emulated CPU, `make qemu-arm` builds the
  patched static `qemu-arm` interpreter, `make openssh` builds the static musl OpenSSH
  binaries (`sshd`, `sshd-session`, `sftp-server`, `ssh-keygen`), `make run` boots the emulator,
  `make check-lifecycle` runs the automated end-to-end lifecycle check from a fresh unit through
  factory loading, update and production HMI hold (`NAC_CHECK_OUT`, `NAC_CHECK_BUDGET`,
  `NAC_CHECK_HOLD`, `NAC_CHECK_ARGS`), `make runtime` assembles the app's emulator runtime,
  `make release` is `make` without `local.mk`'s replacements of runtime parts, for publishing,
  `make mesa` builds the guest's Mesa, `make qemu` the host's QEMU (in WSL on Windows),
  `make download` fetches what `make` needs into
  git-ignored `vendor/` (targets fetch what they need by themselves),
  `make diagrams` re-renders `docs/diagrams/*.mmd` to SVG with a pinned `mermaid-cli` (keeping its
  downloads and browser cache under git-ignored `data/`).
  `GUEST_ARCH` (`x86_64` or `aarch64`, by default the host's) is the architecture of the kernel,
  init, daemons, `qemu-arm` and OpenSSH.
  `make` and `make run` fetch these parts and QEMU prebuilt where the workflow `parts.yml` has
  published them for the sources at hand (`release/`); `PREBUILT=no` builds everything.
  Machine settings (rootfs, NAND, QEMU, overrides) go in an untracked `local.mk` that the
  Makefile includes.
- In `nac-coding/`, `make` builds the complete tool, `make test` runs its tests and `make check` is its
  gate; the main Makefile has none of it.
- Release builds only. Checks scale with the change: small edits get their touched tests plus
  fmt/clippy; the full suite for substantial work.
- Emulator dev loop: the repository is shared live into the guest at `/mnt/host` (QEMU with 9p);
  build guest code on the host, restart the service in the guest (`emu/nacsh.py --port <shell port>
  -- '…'`; `nac-boot` prints the machine's ports), and check with `emu/screenshot.py` or
  `journalctl`. The unit's firewall rejects TCP 3490 even on loopback; to attach
  `dlt-receive -a localhost`, open loopback 3490 for the current boot via `nacsh`:
  `iptables -I INPUT -i lo -p tcp --dport 3490 -j ACCEPT && iptables -I OUTPUT -o lo -p tcp --sport 3490 -j ACCEPT`
  (disappears on the next boot).

## Code quality
- Repository code must be presentable: clean, well-structured modules, carefully designed
  interfaces, documented where the why isn't obvious. Throwaway experiments stay outside the
  repository.
- Unsafe Rust is confined to thin, documented FFI layers; pure logic lives in testable crates.

## Content rules
- Commit only our own work: code we wrote and our own descriptions. Never commit firmware files
  or their contents (binaries, libraries, configuration files, images), decompiled code, keys or
  licences. Docs may state the facts needed for interoperability (names, offsets, behaviour) in
  our own words. `data/`, `tmp/` and `target/` are git-ignored for this reason.
- Tracked files read as project documentation: no session-, machine- or person-specific wording
  or paths.

## Workflow
- Larger pieces of work are done by subagents on their own feature branch in a separate git
  worktree (own build directory, deleted when done).
- The main session reviews each branch and merges it into `main` squashed (one commit per
  branch, like an internal pull request).
- Before every push: run the `thermo-nuclear-code-quality-review` skill on what's about to be
  pushed and fix the valid findings. A push is a sign-off that the code meets the bar above.
- Commits are signed; no attribution lines (Co-Authored-By etc.) in commits or pull requests.

## Hardware note
On real units the NAND holds the root filesystem and all persistent state, and it is ageing: keep
write-heavy additions (logs, caches) on tmpfs or the eMMC's read-write partition.
