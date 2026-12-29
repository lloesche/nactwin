# Apple authentication chip

For CarPlay, an iPhone asks the head unit to prove itself: for a certificate, and for a signature
over a challenge with the certificate's private key. On the unit both are in an authentication
coprocessor from Apple. The emulator has such a chip in software, for a user who has a key and a
certificate of their own.

With such a chip, the unit's own CarPlay runs in the emulator with an iPhone on a Windows PC
([usb.md](usb.md)). The chip is the part of it described here.

From the root filesystem of firmware 21.08.90.52 (`libiap.so`, `ipod-player`,
`conn_DigitalIPodOut`, `libNmeCarPlay.so`) and its traffic with the emulated chip. What is only
concluded from these is marked as inferred.

## Using it

nactwin takes two files, dropped onto its window like the others:

- the private key, PKCS#8 (DER): EC P-256, or RSA with 1024 bits;
- the certificate for it, PKCS#7 (DER), at most 1920 bytes.

They have to be the user's own; nactwin comes with none. It recognises them by their content and
keeps them in its data folder (`nactwin-data/carplay`). The head unit has a chip with them from its
next start. Without them it has no chip. If the two don't belong together the app says so and keeps
what it had: a file that doesn't fit the other half, dropped or stored, replaces nothing.

The key stays on the PC and never enters the emulated unit, which only gets signatures. It appears
in no log and no message.

The key is stored unencrypted, as the file was. On Linux and macOS only the user may read it; beyond
that it is as well protected as the folder it is in.

## On the unit

`/etc/mms.conf` sets the chip up for the multimedia service: `ipod_auth=onboard`,
`ipod_auth_device=/dev/spidev1.0` and `ipod_cp_gpio_reset=9`. `libiap` takes a device with `spi` in
its name for the chip's SPI port, and any other for an I2C bus with the chip at address 0x10. The
board's device tree has an unidentified device at that address on bus 3 ([i2c.md](i2c.md)), which
may be the same chip (inferred).

### Registers

On I2C, `libiap` addresses the chip with `ioctl(I2C_SLAVE)` and then uses plain `write` and `read`
calls: a write selects a register and may carry data for it, and a read is a transfer of its own,
so the chip has to keep the selected register.

| Register | Content |
|---|---|
| `00` | versions (device, firmware, protocol major and minor), then the device number, 4 bytes, and the error code. `libiap` reads 10 bytes at the start and checks only that the device number isn't `ffffffff` |
| `10` | written 1: sign the challenge. Read: `10` once the signature is there. `libiap` waits 500 ms, then looks up to five times, 100 ms apart |
| `11`, `12` | the signature's length (2 bytes, big-endian), the signature |
| `20`, `21` | the challenge's length (2 bytes), the challenge; written together, from `20` on |
| `30`, `31` … | the certificate's length (2 bytes, 1 to 1920), the certificate in pages of 128 bytes, a register each |

Reset: `libiap` holds GPIO 9 low for 10 ms and waits 100 ms after it. `ipod-player` reads the
certificate as it starts and keeps it.

### The two generations

| | Older | Newer |
|---|---|---|
| Protocol major | 2 | 3 |
| Key | RSA, 1024 bits | EC P-256 |
| Signature | 128 bytes, PKCS#1 v1.5 | 64 bytes, `r` and `s` |
| Challenge | a SHA-1 digest, 20 bytes | a SHA-256 digest, 32 bytes |

The firmware asks for signatures in two places:

- **iAP2** (`libiap`): the phone's challenge goes to the chip and the signature back, at whatever
  lengths the phone and the chip give. No version is checked, so both generations fit.
- **MFi-SAP**, when the CarPlay session starts (`/auth-setup`, `libNmeCarPlay`): the library makes
  the challenge itself, always the SHA-1 digest of the two public keys of the key exchange, 20
  bytes. That is what the older generation signs. For the newer one the phone probably expects the
  SHA-256 digest and refuses the signature (inferred, not tried with a phone), so there the emulator
  [deviates from the unit](#sha-256-in-mfi-sap-a-deviation-from-the-unit).

## In the emulator

One component, `nac-mfi`, replaceable as a whole or by its parts:

| Part | Where | What |
|---|---|---|
| board | [`nac_mfi::board`](../crates/nac-mfi/src/board.rs) | bus 3, address 0x10, the reset line `mfi-reset` ([gpio.md](gpio.md)) |
| overlay | [`nac-image::emulation`](../crates/nac-image/src/emulation/mfi.rs) | `ipod_auth_device=/dev/i2c-3` in `/etc/mms.conf`; `nac-emu-mfi.service` |
| daemon | [`nac-mfid`](../guest/crates/nac-mfid) | hosts the bus in the guest and passes each transfer and the reset line's level on to the host. Without a chip there, transfers fail with `ENXIO` as on an empty bus. Restarted, it finds the chip again |
| chip link | [`nac_mfi::link`](../crates/nac-mfi/src/link.rs), the virtio serial port `nac-mfi` | text lines, one for each transfer and one for its answer |
| host | [`nac_mfi::host`](../crates/nac-mfi/src/host.rs) | connects any `Chip`, a device on the bus with a reset line: the one in software, or later a real one on an adapter |
| chip | [`nac_mfi::software`](../crates/nac-mfi/src/software) | the registers above over the user's key and certificate; the generation follows from the key |

The software chip signs any digest its key can sign, the 20 bytes of MFi-SAP included, which a real
chip of the newer generation may refuse. For RSA it pads the challenge without naming a digest
algorithm (inferred). The versions it reports are those the generations are known by; the firmware
doesn't look at them.

`I2C_SLAVE` is one of the requests our `qemu-arm` patches pass on ([usermode.md](usermode.md)).

### SHA-256 in MFi-SAP: a deviation from the unit

With an EC identity, CarPlay in the emulator has the chip sign the SHA-256 digest of the two public
keys (the unit's, then the phone's), 32 bytes. The unit's own software can't do that: it would send
the SHA-1 digest to such a chip too.

[`carplay-hash`](../guest/crates/carplay-hash) does it, a small library of ours,
`/usr/lib/cinemo/libNmeCarPlaySha256.so`. The emulation overlay enters it for the class
`CinemoCarPlay` in `/usr/lib/cinemo/cinemo_classes.xml`, in place of `NmeCarPlay`
([`nac-image::emulation`](../crates/nac-image/src/emulation/media.rs)). When `conn_DigitalIPodOut`
creates its first object of that class, the library loads the firmware's `libNmeCarPlay.so` and
passes this and every later creation on to it. Before the first, it redirects one call in the
process's memory, the one at 0x5a868 that has the digest signed (function 0x5a650). The file stays
as it is.

- **Only in the file it was made for:** `libNmeCarPlay.so` of firmware 21.08.90.52, recognised by the
  file's SHA-256. The code in memory must also match the file. Otherwise it changes nothing and
  logs that once.
- **Only for the newer generation:** at each signature it reads the chip's versions. Unless the
  protocol major is 3, the library's signing function gets what the firmware passed, so with an RSA
  identity the result is the unit's. By then `ipod-player` is done with the chip (inferred from the
  order of the two steps), so the two don't get in each other's way.
- **In a buffer of its own:** the firmware's has 20 bytes, and the initialisation vector for the
  encryption of the signature follows directly.

It logs to the journal as `carplay-hash:`, under the name of the program.

## Checking it

`nac-mfi <address> <key> <certificate>` connects a chip to an emulator started with `nac-boot`, which
prints the address. In the guest, `nac-mfi-test <folder>` (installed with
`--payload /usr/bin/nac-mfi-test=…`) resets the chip and makes `libiap`'s accesses: it reads the
certificate and has a challenge of 32 bytes and one of 20 signed, and writes all of them into the
folder. With an EC key, OpenSSL checks a signature once `r` and `s` are in DER form:

```sh
openssl pkcs7 -inform DER -in certificate.p7b -print_certs | openssl x509 -pubkey -noout > public.pem
r=$(xxd -p -c 32 -l 32 signature-32.bin) s=$(xxd -p -c 32 -s 32 signature-32.bin)
printf 'asn1=SEQUENCE:rs\n[rs]\nr=INTEGER:0x%s\ns=INTEGER:0x%s\n' $r $s > signature.cnf
openssl asn1parse -genconf signature.cnf -noout -out signature.der
openssl pkeyutl -verify -pubin -inkey public.pem -in challenge-32.bin -sigfile signature.der
```

With `journalctl | grep carplay-hash` the guest says what became of the signing step: when the
CarPlay program makes its first CarPlay object, that the library was changed or left as it is, and at
each signature with an EC identity, that the chip signs a SHA-256 digest. That a phone accepts it is
untested.
