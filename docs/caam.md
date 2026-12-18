# CAAM key sealing

The i.MX6's CAAM (Cryptographic Acceleration and Assurance Module) seals keys into *blobs*: it
encrypts and authenticates them with a key it derives from the SoC's one-time-programmable
master key (OTPMK), fused into each chip and readable by no software. A blob therefore opens
only on the chip that made it. The NAC seals the key of its encrypted file
store (EFS), which holds the unit's certificates and device keys on the NAND's persistence
volume.

## On the unit

From the root filesystem of firmware 21.08.90.52 (disassembly of `keyProvider`, `caam_blob.ko`,
`caamalg.ko` and `ecryptfs.ko`):

- **`caam_blob.ko`** (Continental's, loaded at boot by `/etc/modules-load.d/oip-ssw.conf` with
  `caam`, `caamalg` and `caamrng`) has the CAAM make a fresh 256-bit key at every load and seal
  it as a *black-key* blob with a fixed 16-byte key modifier (`0f 0e … 01 00`): 80 bytes, the
  CAAM's layout of a 32-byte blob key encrypted with the key derived from the OTPMK, the key
  encrypted with the blob key, and a 16-byte MAC. It publishes the blob as the read-only
  parameter `/sys/module/caam_blob/parameters/DataEncryptionKeyBlob`: 40 unsigned shorts,
  separated by commas.
- **`caamalg.ko`** registers the cipher `cbc(aes_blob)` (`cbc-aes-blob-caam`), whose key is such
  a blob: the CAAM unseals it into secure memory and encrypts with it, so the plain key never
  reaches the kernel's memory.
- **`keyProvider`** (`keyprovider.service`, `Type=notify`, as the user `Key`, uid 0) reads the
  persistence key `ERG_OIP_SECURITY_CRYPTOKEY` (85 bytes: `01 01 00 6c 50` and the blob). Its
  resource configuration (installed by the factory) puts it in the secured storage, which the
  secured persistence service keeps in the NAND's raw partition (NBA). A factory-fresh unit has
  none: then it reads the 40 values of `DataEncryptionKeyBlob` (`fscanf("%d,")`), stores them
  as the new key, reads them back and compares. So the unit's file store key is made by
  its CAAM at the first boot and kept, sealed, in persistence; the blobs of later boots are
  ignored. It then adds an eCryptfs auth token to root's user keyring (`add_key("user",
  "0b00000e00000000", …)`): a private-key token (type 1) whose key module (`pki_type`) is
  `blob_key`, whose signature field is the string `blob_key` too, and whose data is the blob.
  It notifies systemd and exits; any failure is an exit status of 100–110.
- **`ecryptfs.ko`** carries Continental's extension of `keystore.c`: for a private-key token of
  type `blob_key`, the file key (FEK) is wrapped and unwrapped in the kernel with
  `cbc(aes_blob)` keyed with the token's data, zero IV, instead of by the `ecryptfsd` daemon.
  The file header is a standard tag 1 packet (version 3, RSA cipher code). The key id written
  there is the signature field decoded as hex the way eCryptfs does (`blob_key` → `0b 00 00 0e
  00 00 00 00`), which is why the mount option names `0b00000e00000000`.
- **The mount.** `Data-mnt\x2dwt-public-efs.service` creates `/Data/mnt-wt/public/.efs`;
  `Data-mnt\x2dwt-public-efs.mount` (requiring `keyprovider.service`) mounts it at
  `/Data/mnt-wt/public/efs` with `ecryptfs_sig=0b00000e00000000, ecryptfs_cipher=aes,
  ecryptfs_key_bytes=32, ecryptfs_mount_auth_tok_only`. The EFS's users (`efsValidator` in
  `ovip-core-ssw-security-efsv.service`, `ssw_efsck`, the secured persistence daemon) work on
  it.
- **The key-id check (`ssw_efsck`).** `keyProvider` allocates the auth token from uninitialised
  heap memory and copies only the short `"blob_key"` string into the fixed-length signature field,
  leaving the field's tail uninitialised. Both the unit's kernel and upstream Linux eCryptfs decode
  all 16 characters of that field as hex pairs without stopping at the NUL byte, so on starts where
  the uninitialised tail happens to hold bytes that parse as non-zero hex (as on a fresh unit's
  first start, which seals a new key), newly written EFS files receive a tag-1 key id whose
  trailing bytes differ from `0b 00 00 0e 00 00 00 00` even though their file key is wrapped with
  the store's blob. `ssw_efsck.service` runs in `lazy.target` on the lower files under
  `/Data/mnt-wt/public/.efs`, rewrites any mismatched key id in place to `0b00000e00000000`, and
  exits with the count of repaired files; in production its recovery (`recovery@ssw_efsck:1`)
  restarts the unit once so later opens find the repaired files cleanly.

A unit's blobs open only with its own OTPMK: the emulator can't read the EFS of a real unit,
and its own blobs mean nothing to a real one.

## In the emulator

The persistence client's keystore plugin also uses the sealed key through `/dev/crypto`.
The unit assigns cipher 108 to `cbc(aes_blob)`. The
[cryptodev patch](../emu/kernel/modules/cryptodev/source.patch)
replaces upstream's TLS 1.1 cipher at that number and allows the 80-byte blob through to the
same CAAM driver that serves eCryptfs.

The key sealing path has three parts:

| Part | Where | What it does |
|---|---|---|
| master key | [`nac-emu::device_key`](../crates/nac-emu/src/device_key.rs) | 32 random bytes per machine, made at its first start and kept in `device-key.bin` next to its NAND image; given to QEMU as the fw_cfg item `opt/nactwin/caam-otpmk` ([`nac-image::boot`](../crates/nac-image/src/boot.rs)) |
| CAAM | [`emu/kernel/caam-blob.patch`](../emu/kernel/caam-blob.patch): `drivers/crypto/nac-caam/caam_blob.c`, built in | reads the master key from the machine's fw_cfg device at boot (the firmware never reads it, as it never reads the fuses on the unit; root could, through `/dev/mem`) and provides `caam_blob.DataEncryptionKeyBlob` and the cipher `aes_blob` as on the unit |
| eCryptfs | [`emu/kernel/ecryptfs-blob-key.patch`](../emu/kernel/ecryptfs-blob-key.patch) | the unit's `blob_key` extension of `keystore.c`, on Linux 6.6's eCryptfs |

The firmware's services run unchanged: `keyProvider` seals the file store key of a fresh
emulated unit at its first boot and stores the blob in persistence, later boots unseal it, and
the EFS mounts. The emulator keeps eCryptfs's signature decoding as shipped, so a fresh unit can
hit `keyProvider`'s uninitialised signature tail and see `ssw_efsck` repair the lower files and
restart the node once, as on the unit. Deleting the NAND image makes a factory-fresh unit with the
same SoC: it seals a new key. Deleting `device-key.bin` is a new SoC: the old blob no longer opens,
as on the unit whose CAAM was replaced.

The blob keeps the CAAM's size and layout for a 32-byte key; its primitives are our own, since
the CAAM's derivation from the OTPMK isn't public (and wouldn't help without a unit's OTPMK):

| Bytes | Content |
|---|---|
| 0..32 | a random single-use blob key, AES-256 (two ECB blocks) with the key-encryption key |
| 32..64 | the sealed key, AES-256 (two ECB blocks) with the blob key |
| 64..80 | HMAC-SHA256 with the MAC key over the key modifier and bytes 0..64, truncated |

The key-encryption and MAC keys are HMAC-SHA256 of the key modifier and a label, keyed with the
master key; the master key itself isn't kept after boot. The driver makes its blob when the
parameter is first read rather than at load, so the key comes from a seeded random generator.

## Status

- **Verified** on the emulator: the driver reads the master key and registers `aes_blob`;
  `DataEncryptionKeyBlob` shows a new blob at every boot; with the token `keyProvider` builds
  (same layout, from that parameter) eCryptfs mounts with the unit's options, writes files whose
  header is the unit's tag 1 packet (key id `0b00000e00000000`, a 32-byte wrapped key) and whose
  content is encrypted, and reads them back after a reboot from the stored blob; a blob with
  one bit changed is refused (`-EBADMSG`), and the file then can't be opened.
- **A fresh unit, through the factory's initial loading, the update and its first starts**
  (with the factory and update stand-ins, [The firmware update](emulator.md#the-firmware-update)):
  - In the factory start `keyProvider` exits 103, as it must: the factory installs the
    persistence's resource tables (`keyprovider` among them) only later in that start.
  - In the update start it fails twice more (103, its resource table not yet reinstalled by the
    update system) and succeeds at the recovery's third start: it seals the key, stores it, and
    the EFS mounts. The update's EFS step (`efs-app-data-resource` into `efs/androidauto`) and the
    rest of the update complete.
  - In the update system the EFS is mounted on first access (`Data-mnt\x2dwt-public-efs.automount`,
    unmounted again after 5 minutes unused), and every mount starts `keyProvider` again. A mount
    that fails answers the access with `ENODEV` (`EHOSTDOWN` when systemd can't even queue it).
    The update's EFS step deletes `efs/androidauto` as `swl-manager` does: a folder it can't look
    at is left, not an error (see
    [`emulation::update_system`](../crates/nac-image/src/emulation/update_system.rs)).
  - In the first production start, on a machine still loaded by its first start's work, it
    reads the key but misses its 10 s start timeout, like other services of that start; the EFS
    stays unmounted until the next start.
  - From the second production start on, it exits 0 at once and the EFS mounts; `efsValidator`
    exits 0, `pkim` takes its bus name (`com.contiautomotive.security.deviceCertificateControl`),
    and none of them is restarted by the recovery.
- **NANDs prepared while these units were masked** get them back: the emulation overlay
  removes the masks it installed then and no longer declares (`nac-image::manifest`).
- **The EFS's content** comes from two places on a unit. The update installs only Android Auto
  certificates (`efs-app-data-resource`, unpacked at `/` by the update script after deleting
  `efs/androidauto`), through the mounted EFS. Everything else — the unit's device certificate
  and private key, the CA store (`SecurityFwkInstaller/ca/…`) and CRLs that `pkim` reads — is
  provisioned per unit at the factory (with backups on the eMMC, `ovip/ssw/efsValidator/*.tar.gz`)
  and isn't in the firmware or the update.
