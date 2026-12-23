//! The boot contract between the host, which starts the machine (`nac-emu`), and the guest's
//! init (`nac-init`).
//!
//! The host boots the kernel with an initramfs holding `nac-init` as `/init` and the payload
//! below [`PAYLOAD_DIR`], and attaches virtio disks told apart by their serials: the production
//! root filesystem image and the NAND always, the rest of the firmware update where the machine
//! has it (the test software's root filesystem image, the update system seed and the update
//! medium), and the map image where it has maps. A new NAND disk is an image of erased flash
//! (see [`crate::nand`]).
//!
//! The eMMC is no virtio disk but an MMC device, as on the unit (see [`crate::emmc`]): the
//! kernel names it `mmcblk1` and its partitions `mmcblk1p<n>` itself. A new one is blank: every
//! byte is zero. The SoC's master key is a fw_cfg item,
//! [`DEVICE_KEY_FW_CFG_NAME`].

/// Serial of the read-only disk holding the production system's root filesystem image
/// (`rootfs.fsn`).
pub const ROOTFS_DISK_SERIAL: &str = "nac-rootfs";

/// Serial of the read-only disk holding the test software's root filesystem image (`tsw.fsn`).
pub const TSW_DISK_SERIAL: &str = "nac-tsw";

/// Serial of the read-only disk holding the update system seed: the update system's
/// initramfs, as a tar archive (see [`crate::update`]).
pub const UPDATE_SYSTEM_DISK_SERIAL: &str = "nac-update";

/// Serial of the disk that is the emulated NAND.
pub const NAND_DISK_SERIAL: &str = "nac-nand";

/// Serial of the read-only disk holding the map image: the navigation folder with a map
/// update installed, as an ext2 filesystem (see [`crate::maps`]).
pub const MAPS_DISK_SERIAL: &str = "nac-maps";

/// Serial of the read-only disk holding the update medium: the update's steps for the update
/// system and their files, an ext2 image (see [`crate::medium`]).
pub const UPDATE_MEDIUM_DISK_SERIAL: &str = "nac-medium";

/// The Ethernet address of the factory link's network device (a virtio NIC the host attaches
/// in a factory loading start), by which the update system names it as the unit names its
/// USB gadget link, `usb0`.
pub const FACTORY_LINK_MAC: &str = "52:54:00:fa:c7:04";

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

/// Where the host puts the emulated vehicle controller's settings (see `nac_vuc::config`), which
/// `nac-vucd` reads at its start.
pub const VUC_CONFIG_PATH: &str = "/usr/lib/nac-emu/vucd.conf";

/// The name of the virtio serial port carrying the touch link (the fingers on the touchscreen,
/// see the `nac-lvds` crate) to the emulated LVDS back-channel in the guest.
pub const LVDS_PORT_NAME: &str = "nac-lvds";

/// The name of the virtio serial port carrying the chip link between the emulated Bluetooth and
/// Wi-Fi chip's driver in the guest (`hydra_core`, joined to the port by `nac-csrd`) and the
/// chip on the host (the `nac-csr` crate).
pub const CSR_PORT_NAME: &str = "nac-csr";

/// Where the payload installs the emulated LVDS back-channel, `nac-lvdsd`, which the emulation
/// overlay's `nac-emu-lvds.service` runs.
pub const LVDS_DAEMON_PATH: &str = "/usr/lib/nac-emu/lvdsd";

/// The name of the virtio serial port carrying the position link (where the car is, see the
/// `nac-gnss` crate) to the emulated GNSS receiver in the guest.
pub const POSITION_PORT_NAME: &str = "nac-position";

/// Where the payload installs the emulated GNSS receiver, `nac-gnssd`, which the emulation
/// overlay's `nac-emu-gnss.service` runs.
pub const GNSS_DAEMON_PATH: &str = "/usr/lib/nac-emu/gnssd";

/// Where the payload installs the Bluetooth and Wi-Fi chip's link daemon, `nac-csrd`, which the
/// emulation overlay's `nac-emu-csr.service` runs.
pub const CSR_DAEMON_PATH: &str = "/usr/lib/nac-emu/csrd";

/// Where the payload installs the Bluetooth and Wi-Fi chip's link, a kernel module that
/// `nac-emu-csr.service` loads before it runs `nac-csrd` (see `emu/kernel/modules/csr`).
pub const CSR_LINK_MODULE_PATH: &str = "/usr/lib/nac-emu/nac_csr_link.ko";

/// Where the payload installs the emulated hardware's power-on programs: the state the unit's
/// peripherals are in when its first program runs. `nac-init` runs each (in name order, in the
/// firmware's root filesystem with `/dev`, `/proc`, `/sys`, `/run` and `/tmp` mounted) before
/// it starts the firmware, and waits up to ten seconds for it to exit; one that takes longer is
/// killed. A program sets its peripheral's initial state (e.g. its GPIO levels: the GPIO driver
/// keeps a level after its writer closes) and exits; what keeps emulating the peripheral is a
/// systemd service of the emulation overlay. A failure is logged, and the firmware starts
/// without it.
pub const POWER_ON_DIR: &str = "/usr/lib/nac-emu/power-on";

/// The name of the virtio serial port carrying the gadget link (the unit's USB gadget while the
/// unit is a USB device, see `nac_link::gadget_link`) between the guest's virtual device
/// controller, joined to the port by `nac-usbd`, and the gadget's USB host.
pub const USB_GADGET_PORT_NAME: &str = "nac-usb-gadget";

/// Where the payload installs the USB device role's daemon, `nac-usbd`, which the emulation
/// overlay's `nac-emu-usb.service` runs.
pub const USB_DAEMON_PATH: &str = "/usr/lib/nac-emu/usbd";

/// The name of the virtio serial port carrying the radio link (the stations on air where the
/// car is, and what the tuners are on, see the `nac-dirana` crate) to the emulated Dirana3 in
/// the guest.
pub const RADIO_PORT_NAME: &str = "nac-radio";

/// Where the payload installs the emulated Dirana3 (AM/FM tuners and audio DSP), `nac-diranad`,
/// which the emulation overlay's `nac-emu-dirana.service` runs.
pub const DIRANA_DAEMON_PATH: &str = "/usr/lib/nac-emu/diranad";

/// The name of the virtio serial port carrying the chip link between the guest's daemon for the
/// Apple authentication chip and the chip on the host (see the `nac-mfi` crate).
pub const MFI_PORT_NAME: &str = "nac-mfi";

/// Where the payload installs the Apple authentication chip's daemon, `nac-mfid`, which the
/// emulation overlay's `nac-emu-mfi.service` runs.
pub const MFI_DAEMON_PATH: &str = "/usr/lib/nac-emu/mfid";

/// The fw_cfg item holding the SoC's master key: the 32-byte one-time-programmable key from
/// which the CAAM derives the keys that seal blobs. The guest kernel's emulated CAAM
/// (`emu/kernel/caam-blob.patch`) reads it at boot; the firmware never does, as it never reads
/// the fuses on the unit (root could, through `/dev/mem`).
pub const DEVICE_KEY_FW_CFG_NAME: &str = "opt/nactwin/caam-otpmk";

/// The size of the SoC's master key.
pub const DEVICE_KEY_SIZE: usize = 32;
