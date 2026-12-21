# Firmware updates: format, cryptography and verification

Applies to firmware `21.08.90.52_NAC-r0` for `NAC_EUR_WAVE2` units (media ID `001315031666020829`) and
the TomTom map update `map-eur 28.0.0`. The platform is a Yocto-built Linux with opkg-style `.ipk`
packages; "OVIP" is PSA's name for it (Open Vehicle Infotainment Platform).

## Media layout

An update is a tree `SWL/<media ID>/` on a USB stick:

| File | Role |
|---|---|
| `UpdateInfo.xml` | Update type, version and ECU compatibility. Covered by no hash or signature, and read by nothing on the unit (it's for PC-side tools). |
| `MediaHeader/MediaVersion.ini` | S/MIME **signed** (detached, RSA-2048/SHA-256 over CRLF-canonical text). Holds `HashListChecksum` (SHA-256 of `HashList.ini`) and where to find the license key. |
| `HashList.ini` | SHA-256 of every payload and of `FirmwareList.ini`. |
| `Firmware/FirmwareList.ini` | Hardware/project allow-lists and the install script (`INSTALL_FRAGMENT`, `INSTALL_LARGE_NBX`, `DELETE_IMAGE`, `PROCESS_PACKAGES_LIST`, …). |
| `Certificates/PSA-OVIP-CS-G1.crt` + CRLs | Intermediate CA "PSA – OVIP – Code signing – G1", issued by "PSA Peugeot Citroen – Vehicle Certification Authority – G1". The root is not on the media. |
| `*.FRG`, `*.fsn*`, `*.tar.gz`, `*.ipk` | S/MIME **EnvelopedData**: AES-256-CBC, content key RSA-wrapped to `CN=enc-key, O=PSA Peugeot Citroen`. Not individually signed. |

Large images are split into ~142 MB parts (`rootfs.fsn`, `rootfs.fsn01`, …), each in its own
envelope.

Payload contents once decrypted:

- `rootfs.fsn` (374 MB) and `tsw.fsn` (41 MB) are raw UBIFS images: the main system and a smaller
  fast-boot system (audio, radio, Bluetooth) of the same build.
- `.FRG` files are fragments in a `ZZZZ` container: bootloaders (two board revisions), kernels,
  DSP/DAB/GPS firmware, and the vehicle microcontroller's firmware (`Vuc.s` in `4010214`).
- `*-app-data*.tar.gz` are plain gzip tarballs: HMI resources and display universes, radio and
  speech data. The update's script unpacks them onto the eMMC's datastore partitions
  (`INSTALL_TAR_FROM_FILE /mnt/mmc_ovip …`), with paths relative to the mount point; one
  (`efs-app-data-resource`) holds certificates for the NAND's persistence partition instead.

### Encoding details

What a reader of the media has to cope with (implemented in `crates/nac-firmware`):

- The update tarball holds `UpdateInfo.xml` and the `SWL/<media ID>/` tree, with members in no
  particular order: `UpdateInfo.xml` comes last, and split parts appear as e.g. `rootfs.fsn01`,
  `rootfs.fsn03`, `rootfs.fsn02`, `rootfs.fsn`. Parts are numbered with two digits after the
  first part's name.
- Not every payload of encrypted media is encrypted: `FirmwareList.ini`, `Packages.gz` and
  `installList.inst` are plain; the `.ipk` packages and all images are enveloped. Enveloped files
  start with a MIME header (`Content-Type: application/x-pkcs7-mime; smime-type=enveloped-data`)
  followed by base64 in 64-character lines.
- The EnvelopedData has a single key-transport recipient (RSA PKCS #1 v1.5, identified by issuer
  and serial number of the `enc-key` certificate) and AES-256-CBC content with PKCS #7 padding.
  The large outer elements use fixed 4-byte length fields (`0x84 …`): valid BER but not DER, so
  strict DER decoders reject the files. The content is one primitive `[0]` octet string.
- `MediaVersion.ini` is CRLF text; its signed part is the bare INI text, without MIME part
  headers. `HashList.ini` has one section per file, `[$(MEDIA_ROOT)/SWL/<media ID>/<path>]` with
  `Hash = <SHA-256>`; a split payload has a single entry, under its first part's name. The map
  media's list also has an entry for the directory `Data/data-pkg/NAV/MAP/`.

### Decryption keys

Each firmware version encrypts to its own `enc-key`. Off the unit, the keys of most published
versions are collected in
[psa-nac-firmware-reverse-engineering](https://github.com/ludwig-v/psa-nac-firmware-reverse-engineering)
as `Firmware_Keys/<directory>/<version>.key` (PEM, PKCS #1). The directory is the ECU type from
`UpdateInfo.xml` without a `NAC_EUR_` prefix (`NAC_EUR_WAVE2` → `WAVE2`; `NAC_CN_WAVE2` stays),
and the version gets a dash before the build number and loses the `_NAC` infix
(`21.08.90.52_NAC-r0` → `21.08.90-52-r0`).

`nac-unpack` (`crates/nac-firmware`) lists a package's contents and extracts the verified root
filesystem images (the production system's and the test software's), the update system seed or
the update medium (see [emulator.md](emulator.md#the-firmware-update)), downloading the key if
asked to; from a map update it builds the emulator's map image (see
[emulator.md](emulator.md#maps)):

```sh
nac-unpack info <update.tar>
nac-unpack rootfs <update.tar> --fetch-key --out rootfs.ubifs
nac-unpack rootfs <update.tar> --key <key.pem> --out rootfs.ubifs
nac-unpack rootfs <update.tar> --license <license.key> --device-key <ovip_rsa_2048.key> --out rootfs.ubifs
nac-unpack tsw <update.tar> --fetch-key --out tsw.ubifs
nac-unpack update-system <update.tar> --fetch-key --out update-system.tar
nac-unpack medium <update.tar> --fetch-key --out medium.img
nac-unpack maps <map-update.tar> --out maps.img
```

`update-system` extracts the update system: the initramfs of the update's kernel image
`swl-kernel.nbx` (see below), as a tar archive of its root. `medium` makes the update medium,
an ext2 image: the steps of `FirmwareList.ini`'s update scripts that work with files
(`INSTALL_TAR_FROM_FILE`, `DELETE_FILE`, `DELETE_FOLDER`, `CREATE_LOCAL_REPO`, `INSTALL_PACKAGE`,
`DROP_LOCAL_REPO`, `REMOVE_PACKAGE`), each fragment's script chosen by the emulated unit's
codes, with the tarballs they unpack and the repositories' indexes (`Packages.gz`) and the
packages they install. One of the packages carries the persistence's resources,
`PSA_NAC_WAVE2_ALL_ResourceInstallation.tar.gz`, a GENIVI persistence administrator package
(`resource/{public,groups,apps}/…/resourceconfiguration.json` and the default data as JSON)
that its `postinst` installs with `persadmin_tool` (see
[emulator.md](emulator.md#the-firmware-update)).

### Kernel images

The fragments `1010101` and `1010102` carry the kernels (`SECURE_INSTALL_KERNELS /kernel.nbx
/swl-kernel.nbx`), `101010a` the test software's (`tsw-kernel.nbx`). A decrypted fragment is a
preamble (its install commands and a table of its files) followed by NBX images, the format the
unit's raw NAND block manager (NBA) stores. Each image is a whole number of 4 KiB pages and ends
with a 64-byte trailer:

| Offset | Size | Field |
|---|---|---|
| 0 | 4 | magic `0x55AA55AA` (little-endian) |
| 6 | 2 | image id, as the bootloader knows it: `0x630` `kernel.nbx`, `0x60B` `swl-kernel.nbx`, `0x60A` `tsw-kernel.nbx` |
| 8 | 4 | the image's size, trailer included |

so the images are found from the fragment's end, trailer by trailer. A kernel image combines
the kernel with its initramfs: a 64-byte header (the magic `0x87147AB9` at 0x18, the number of
sections at 0x1C), then a 64-byte descriptor per section:

| Offset | Size | Field |
|---|---|---|
| 0x00 | 8 | where the bootloader loads it: start |
| 0x08 | 8 | end |
| 0x10 | 8 | where it is in the image |
| 0x18 | 24 | name, e.g. `kernel (compressed)`, `earlyaudio-dynamic`, `core-image-swl` |
| 0x30 | 4 | kind: `0x10` kernel (a zImage), `0x20` initramfs (an lzop-compressed cpio archive in the kernel's "new ASCII" format; one per image) |

## Trust chain

```
PSA root "Vehicle CA G1"                 (on the unit, factory-provisioned)
└─ "PSA – OVIP – Code signing – G1"      (on the media, valid until 2060)
   └─ "Continental / NAC / 1"            (signing leaf, valid 2023-11-08 … 2026-11-08)
      └─ signs MediaVersion.ini → HashListChecksum → HashList.ini → SHA-256 of each payload
```

Integrity comes from the signature chain, confidentiality from the envelopes. They are independent:
a decryption key does not allow building media the unit accepts — that would need the code-signing
private key.

The chain can be checked with OpenSSL (`openssl smime -verify -CAfile <CS-G1 cert> -partial_chain
-purpose any -no_check_time`); changing a single byte breaks it.

### License key

`license_<UIN>_<media ID>.key` is signed by "Continental / NAC / 1" and wraps an EnvelopedData
encrypted to the individual unit's device certificate ("PSA – OVIP – Embedded component – G1").
Only that unit can open it; inside is the `enc-key` material for the media version. The unit
stores the decrypted key as `encryption_<…>_<n>.key` in its persistence partition.

### Map updates

The TomTom map media use the same signed `MediaVersion.ini` → `HashList.ini` chain but no
encryption or license. Their script (`DataList.ini`) has the navigation install the map
packages itself: `LOAD_ECU_BLOCK com.tomtom.swl.IMapModuleLoader /com/tomtom/swl 3 …/NAV/MAP/`
hands the folder to GenKit over D-Bus, after `REMOVE_PACKAGE 0x0 map-*`; then
`PROCESS_PACKAGES_LIST` installs the media's `.ipk` with opkg (a `file://` repository on the
media). That `.ipk` is a plain package whose `preinst` script runs as root; its files are the
map's version markers in the navigation folder (`/media/datastore/nav/eur-28.0.0`,
`map_date_2024-10-28_eur`), which the HMI's application installer reads.

A `.ttpkg` (TomTom content package) is:

| Part | Content |
|---|---|
| `_unprot_` | magic |
| parameter block | the unprotected parameters: `version=CS-V1.0` |
| 8 bytes | a field the emulator doesn't need |
| frames | the rest: each frame a 32-byte digest and up to 100 KiB of content |

A parameter block is a count and a length (32-bit little-endian) and that many NUL-terminated
`key=value` strings. The frames' content starts with the protected parameters
(`package=<id>_<version>_<arch>`, e.g. `01580a3f-…_1_arm`), followed by a plain GNU tar archive:
the map's databases below `<package>_data/<region>/` (NDS SQLite databases, TomTom's `.dat`
and `.ttd` files, points of interest, speech grammars, the map's `.meta` and its encrypted
content key `.meta.dct`), and at the archive's root `package.id` (the id), `files.sha256sum` (the
SHA-256 of every other file but its signature), `files.sha256sum.p7s` and an `.ipk` listing the
files. A large map is split into several packages of the same id (`…_0.ttpkg`, `…_1.ttpkg`,
…), each a complete archive of a part of the files.

GenKit (`CMapUpgradeController`, `CTomTomPackage`) verifies a package's certificate and the
signed file list, then unpacks the archives into its map folder (`map_base_path`,
`/media/datastore/nav/map`, on the eMMC's read-only datastore, which it remounts writable for
this) as `<id with only letters and digits>/`, writes `package.id` there and links
`map/current` to the folder holding the map's `.meta` file
(`…/<package>_data/Europe`); `poi_base_path` is `map/current/POIs`. At its start it leases the
installed map from NavKit's content provisioning, creating an initial lease where there is none.
The map's `.dct` content key is checked against the unit's identity (`libDRM`).

## How the unit verifies an update

The trust anchors come from `/usr/lib/ssl/openssl.cnf`, pointing into the factory-provisioned EFS
partition (`/Data/mnt-wt/public/efs`): the PSA root (`SecurityFwkInstaller/ca/psaRootCACert.pem`),
a CRL directory, the device certificate and its private key
(`SecurityFwkInstaller/keys/ovip_rsa_2048.key`, a plain file on flash).

Media validation, `SwlProdValidateMedia` in `libswlprodext.so`:

1. `dlsGetCodeSigningCertAndCA` reads `MediaVersion.ini` (`SMIME_read_CMS`), requires the signer's
   CN to contain `Continental / NAC /` (or `/ RCC /`), and tries each non-CRL file in
   `Certificates/` as the intermediate until one chains to the on-device PSA root.
2. CRLs are imported and `secVerifySignature` (`libsecuUtils.so`) checks the signature.
3. `HashListChecksum` is compared with SHA-256(`HashList.ini`).
4. If no decryption key is stored yet, the license is opened: from the media
   (`LocalEncryptionKeyLocation`, with `$(MEDIAROOT)`, `$(mediaVersion)`, `$(uin)`) or from PSA's
   server (`ServerEncryptionKeyURL`, client-certificate TLS). Media without license tags (maps) are
   not encrypted.

Per item, `swl-manager` looks up its hash, decrypts it if it's an envelope (re-joining split
parts), and checks the SHA-256 — **of the decrypted plaintext**, so modified ciphertext or split
parts are detected. Every software element needs a hash entry; a missing `HashList.ini` is an
error. The check fails closed.

Certificate checks use the unit's "secure time" and forgive only *not yet valid* errors (for
certificates and CRLs), not *expired*. The signing leaf of this media expired on 2026-11-08, so a
unit with a correct clock now refuses this update.

### Downgrades

`swl-manager` compares the media's firmware version with the installed one (four release numbers,
`21.08.90.52`) and refuses an older firmware ("Downgrade NOT allowed") unless the update's install
script, the `[OrderingScript]` of `Firmware/FirmwareList.ini`, lists `ALLOW_DOWNGRADES`;
the same version needs `ALLOW_SAMEGRADES`. 21.08.90.52's script allows samegrades only. The
`nactwin` app refuses a dropped firmware update the same way (`UpdatePackage::allows_downgrades`
reads the script).

## Security notes

- **No logic flaw found in the verification path.** Signature → PSA root → `HashList.ini` →
  SHA-256 of the plaintext of every item, enforced before installation. Public decryption keys
  don't weaken integrity.
- **Parsing before the signature check** is limited to the S/MIME container and the certificates
  and CRLs from the media (OpenSSL 1.0.1u). Known later OpenSSL 1.0.x issues in that code are
  denial-of-service or over-reads. `UpdateInfo.xml` is never parsed on the unit; USB sticks are
  mounted read-only (vfat, `showexec`).
- **Hash-then-use for plaintext items.** Encrypted items are decrypted to a local file that is both
  hashed and installed. Plaintext items (the map `.ipk`, `Packages.gz`, `.ttpkg`) are hashed on the
  stick and later re-read from it by `opkg` (a `file://` repository on the media, no opkg signature
  checking) and GenKit, after `swl-manager` drops the page cache. A storage device that returns
  different data on the second read could therefore substitute a package. Unverified on hardware.
- **CRLs are downloaded without TLS verification** (`pkim_ctmDownloadFileFromURL` without a CA
  file). CRLs are signed, so this only allows withholding or replaying them.
- **Root access.** With the update path closed, root access relies on a kernel bug:
  [open-my-nac](https://github.com/ludwig-v/open-my-nac) exploits an unpatched `usbserial` overflow
  (kernel 3.10.17-rt12 ships `usbserial.ko`/`pl2303.ko`). The root filesystem is not signed, so
  changes persist; bootloader and kernel are signed.

## Related work

- [ludwig-v/psa-nac-firmware-reverse-engineering](https://github.com/ludwig-v/psa-nac-firmware-reverse-engineering):
  per-version decryption keys and scripts to decrypt the media and mount the root filesystem.
- [ludwig-v/open-my-nac](https://github.com/ludwig-v/open-my-nac): root access over USB with an
  ESP32-S3.
