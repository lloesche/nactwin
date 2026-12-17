//! The boot contract between the host, which starts the machine (`nac-emu`), and the guest's
//! init (`nac-init`).
//!
//! The host boots the kernel with an initramfs holding `nac-init` as `/init` and the payload
//! below [`PAYLOAD_DIR`], and attaches two virtio disks told apart by their serials. A new NAND
//! disk is erased flash: every byte is [`ERASED`](crate::flash::ERASED).

/// Serial of the read-only disk holding the firmware's root filesystem image (`rootfs.fsn`).
pub const ROOTFS_DISK_SERIAL: &str = "nac-rootfs";

/// Serial of the disk that is the emulated NAND.
pub const NAND_DISK_SERIAL: &str = "nac-nand";

/// The initramfs folder whose tree is installed into the guest's root filesystem at every
/// boot (`payload/usr/lib/x.so` → `/usr/lib/x.so`).
pub const PAYLOAD_DIR: &str = "payload";

/// The 9p mount tag of the folder the host may share live with the guest (at `/mnt/host`).
pub const SHARE_TAG: &str = "host";
