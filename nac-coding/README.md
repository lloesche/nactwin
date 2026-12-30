# nac-coding

Changes the coding of a real NAC head unit from a PC: which functions it offers and what it takes
the car to have, as a workshop's diagnostic tool does. For example, it shows the web portal's icon
(`BZ3` and `EHT`) or switches CarPlay on (`DZR`). It works over SSH, with a text interface or on the
command line.

> **At your own risk.** A wrong coding can switch off functions of the head unit or the car. There is
> no warranty, and nobody repairs it for you. Use this only on your own car, parked, with the
> ignition on and a charged battery, and with no diagnostic tool connected. Don't switch the
> ignition off and don't leave the unit's network until the program is done.

It takes a NAC Wave 2 with firmware **21.08.90.52**, and refuses any other. The unit must let `root`
in over SSH without a password. The PC needs OpenSSH's `ssh`, which Windows, macOS and Linux
usually have.

## Building

Install [Rust](https://rustup.rs) and GNU make, then in this folder:

```sh
rustup target add armv7-unknown-linux-musleabi
make
```

This prints the program's path. On Windows, use an MSYS2 UCRT64 shell with GCC, where `make` is
`mingw32-make`. `make test` runs the tests, `make check` also checks formatting and lints.

## Using it

Connect the PC to the unit's network and start `nac-coding`. Choose the unit's address, a topic, a
setting and its new value. `c` reads the unit's flash and shows all changes on one page; typing `yes`
makes them.

| Network | Address of the unit |
|---|---|
| The unit's own hotspot | `172.31.254.1` |
| An open-my-nac board's | `192.168.4.2` |

`--host` and `--port` name any other. With a command, the program does the same without the text
interface; the address is then the hotspot's unless `--host` says otherwise:

```sh
nac-coding list                       # all settings with their values
nac-coding get BZ3 DUP                # some in detail
nac-coding set BZ3=on "DUP=Trip 1"    # change some, after a confirmation
nac-coding backup                     # only make a backup; keep it private
nac-coding restore <backup>           # put a backup's coding back
```

The first connection to an address remembers the unit's SSH key. If another unit answers there
later, `ssh` refuses it until you remove the old key: `ssh-keygen -R <address>`, or
`ssh-keygen -R "[<address>]:<port>"` for a port other than 22.

A setting is its PSA code or its full name, a value one of those shown, or raw: `0x` and hex digits.
`--yes` skips the question.

The unit uses most settings only after its next real start: switch the ignition off, lock the car,
and leave it until the screens have been dark for some minutes. The web portal's icon (`BZ3` and
`EHT`) follows within a minute: the program has the unit restart the service that shows it.

## Safeguards

- **Backup.** Before a run's first change, a new folder in `nac-coding-backups`, in the folder the
  program was started in, gets two files. `coding.txt` has all of the coding as text; `restore` puts
  it back, with the same checks as any change. `flash.bin` is no full backup, but may help an expert
  to recover a unit: it is the data of the raw NBA partition, which has the coding among other
  things, without its OOB bytes. Don't write it back by hand. Without both files nothing is changed,
  unless you say `--no-backup`. The folder also gets a log of every change. **Keep it private:** the
  image has the unit's identifiers.
- **No silent changes.** The unit stores its coding twice: in the zones that this program writes,
  and as single settings, which the unit's programs use. Writing a zone sets all of its settings. So
  before every change the program reads the flash, also with `--no-backup`, and refuses if the two
  copies differ in a zone to be written. If the flash lacks one of them, the unit was never fully
  coded, and the change needs `--dangerous`; the confirmation says so.
- **`--dangerous`.** Only comfort features whose values are known can be changed just like that. All
  others can mess something up: the car's brand and body, screens, cameras, driving aids, climate
  control, Wi-Fi, legal notices, anything not fully understood. They are shown with the reason, and
  need this option. So do values without a known meaning. The open ones are listed in
  [`review.rs`](crates/nac-coding/src/review.rs).
- **Known units only.** The unit's own tables must describe the coding as the program knows it.
- **Changes are finished on the unit.** A small program is copied into the unit's memory and
  removed at the end. Only if the connection fails after copying it and before starting it, it stays
  in the unit's `/tmp`, unused, until the unit's next real start. It gets the whole change at once
  and finishes it even if the connection breaks: it writes through the firmware's own coding
  service, only if all old values are still the expected ones, and reads the new ones back. This
  check asks the coding service; whether both stored copies agree is seen only before the next
  change.
- **No diagnosis mode left on.** The unit takes changes only in its diagnosis mode. If that is on
  already, a diagnostic tool is connected or a change was cut off, and nothing is written. The
  program switches it off after every change, and tells you what to do if that doesn't work. The
  exception is a connection lost during a change: then the program can't know the result. Connect
  again and look at the settings. If the program says at a change that the unit is in diagnosis
  mode, switch the ignition off and lock the car until the screen has been dark for five minutes.

## How it is made

| Folder | |
|---|---|
| [`crates/nac-coding`](crates/nac-coding) | The program for the PC. The settings' names and values come from the emulator's catalogue ([coding reference](../docs/coding-reference.md)), their places from the unit's tables |
| [`crates/nac-coding-agent`](crates/nac-coding-agent) | The program for the unit, static ARMv7. It talks to the coding service over D-Bus |
| [`crates/nac-coding-link`](crates/nac-coding-link) | What both share: the coding's zones, and their requests and answers |

`cargo build` works too, but gives a program without the one for the unit, which can't connect.
