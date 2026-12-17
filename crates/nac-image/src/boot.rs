//! The boot contract between the host, which starts the machine (`nac-emu`), and the guest's
//! init (`nac-init`).
//!
//! The host boots the kernel with an initramfs holding `nac-init` as `/init` and the payload
//! below [`PAYLOAD_DIR`], and attaches virtio disks told apart by their serials: the root
//! filesystem image and the NAND always, the eMMC and its datastore seed together where the
//! machine has an eMMC. A new NAND disk is erased flash: every byte is
//! [`ERASED`](crate::flash::ERASED); a new eMMC disk is blank: every byte is zero.

/// Serial of the read-only disk holding the firmware's root filesystem image (`rootfs.fsn`).
pub const ROOTFS_DISK_SERIAL: &str = "nac-rootfs";

/// Serial of the disk that is the emulated NAND.
pub const NAND_DISK_SERIAL: &str = "nac-nand";

/// Serial of the disk that is the emulated eMMC (see [`crate::emmc`]).
pub const EMMC_DISK_SERIAL: &str = "nac-emmc";

/// Serial of the read-only disk holding the datastore seed: a tar archive of the files the
/// update installs onto the eMMC, by their path on the unit (see [`crate::datastore`]).
pub const DATASTORE_DISK_SERIAL: &str = "nac-datastore";

/// The initramfs folder whose tree is installed into the guest's root filesystem at every
/// boot (`payload/usr/lib/x.so` → `/usr/lib/x.so`).
pub const PAYLOAD_DIR: &str = "payload";

/// The 9p mount tag of the folder the host may share live with the guest (at `/mnt/host`).
pub const SHARE_TAG: &str = "host";

/// The name of the virtio serial port carrying the VUC link (the vehicle's state, see the
/// `nac-vuc` crate) to the emulated vehicle controller in the guest.
pub const VUC_PORT_NAME: &str = "nac-vuc";

/// Where the payload installs the emulated vehicle controller, `nac-vucd`, which the emulation
/// overlay's `nac-emu-vuc.service` runs.
pub const VUC_DAEMON_PATH: &str = "/usr/lib/nac-emu/vucd";

/// The name of the virtio serial port carrying the touch link (the fingers on the touchscreen,
/// see the `nac-lvds` crate) to the emulated LVDS back-channel in the guest.
pub const LVDS_PORT_NAME: &str = "nac-lvds";

/// Where the payload installs the emulated LVDS back-channel, `nac-lvdsd`, which the emulation
/// overlay's `nac-emu-lvds.service` runs.
pub const LVDS_DAEMON_PATH: &str = "/usr/lib/nac-emu/lvdsd";
