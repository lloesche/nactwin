//! The boot contract between the host, which starts the machine (`nac-emu`), and the guest's
//! init (`nac-init`).
//!
//! The host boots the kernel with an initramfs holding `nac-init` as `/init` and the payload
//! below [`PAYLOAD_DIR`], and attaches virtio disks told apart by their serials: the root
//! filesystem image and the NAND always, the eMMC and its datastore seed together where the
//! machine has an eMMC. A new NAND disk is an image of erased flash (see [`crate::nand`]); a new
//! eMMC disk is blank: every byte is zero.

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

/// The name of the virtio serial port carrying the position link (where the car is, see the
/// `nac-gnss` crate) to the emulated GNSS receiver in the guest.
pub const POSITION_PORT_NAME: &str = "nac-position";

/// Where the payload installs the emulated GNSS receiver, `nac-gnssd`, which the emulation
/// overlay's `nac-emu-gnss.service` runs.
pub const GNSS_DAEMON_PATH: &str = "/usr/lib/nac-emu/gnssd";

/// Where the payload installs the emulated hardware's power-on programs: the state the unit's
/// peripherals are in when its first program runs. `nac-init` runs each (in name order, in the
/// firmware's root filesystem with `/dev`, `/proc`, `/sys`, `/run` and `/tmp` mounted) before
/// it starts the firmware, and waits up to ten seconds for it to exit; one that takes longer is
/// killed. A program sets its peripheral's initial state (e.g. its GPIO levels: the GPIO driver
/// keeps a level after its writer closes) and exits; what keeps emulating the peripheral is a
/// systemd service of the emulation overlay. A failure is logged, and the firmware starts
/// without it.
pub const POWER_ON_DIR: &str = "/usr/lib/nac-emu/power-on";

/// Where the payload installs `nac-imageio`, the emulator's stand-in for the factory and the
/// bootloader around the image I/O service, which the emulation overlay's units run.
pub const IMAGEIO_PATH: &str = "/usr/lib/nac-emu/imageio";
