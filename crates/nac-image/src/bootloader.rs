//! The unit's bootloader as the firmware sees it: which system it boots, and the kernel
//! parameters it hands that system.
//!
//! The bootloader (`BL V11.2`, image `0x601` of the update's `1010107_EU_BL_0x` fragments) works
//! out a 32-bit *boot information* word from its sources (strapping inputs, a value the last
//! run left for it, the early persistence's operating mode), picks the kernel image and root
//! filesystem from the word's startup mode, and appends to the kernel command line, in this
//! order: `root=` (where the image mounts one), `run_rsn=` and `boot_inf=` (the word's start
//! reason and the word itself), `systemd.unit=`, and `img_inf_raw=` (the images it booted). The
//! firmware reads them from `/proc/cmdline`: the kernel's initramfs mounts the last `root=`,
//! `libprodDiranaDomainCfg` (the DSP's boot) the hardware sample in `boot_inf=`, `libgph` (GPS)
//! the start reason, `swl-manager` and the test software's diagnosis the image list.
//!
//! The emulator's host plays the bootloader ([`Boot::parameters`]); its guest init reads the
//! parameters back as the firmware does ([`CommandLine`]) and checks that they ask for the
//! system the machine holds. See `docs/boot.md`.

use std::fmt;
use std::str::FromStr;

/// Which system a start boots: the bootloader's startup modes the emulator offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BootMode {
    /// The vehicle system: the main kernel and root filesystem.
    #[default]
    Normal,
    /// The update system ("SWL", software loading): its own kernel and initramfs, no root
    /// filesystem.
    Update,
    /// The factory test software ("TSW"): its own kernel and root filesystem.
    TestSoftware,
    /// The factory's initial loading: the update system, started for the factory load (the
    /// startup mode the early persistence's operating mode `FACTORY` forces).
    FactoryLoad,
}

impl BootMode {
    /// The startup mode the bootloader boots this system in.
    pub fn startup_mode(self) -> StartupMode {
        match self {
            Self::Normal => StartupMode::None,
            Self::Update => StartupMode::ForcedSwl,
            Self::TestSoftware => StartupMode::ForcedTsw,
            Self::FactoryLoad => StartupMode::ForcedFactload,
        }
    }

    /// The image id of the kernel the bootloader starts.
    pub fn kernel_image(self) -> u16 {
        match self {
            Self::Normal => image::KERNEL,
            Self::Update | Self::FactoryLoad => image::SWL_KERNEL,
            Self::TestSoftware => image::TSW_KERNEL,
        }
    }

    /// The volume the bootloader names in `root=`, if the system mounts one.
    pub fn root(self) -> Option<&'static str> {
        match self {
            Self::Normal => Some(PRODUCTION_ROOT),
            Self::Update | Self::FactoryLoad => None,
            Self::TestSoftware => Some(TEST_SOFTWARE_ROOT),
        }
    }

    /// The systemd target the bootloader names (`systemd.unit=`), from its rule table: the
    /// factory load's, `default.target` otherwise (the transport operating mode's target aside,
    /// which the emulator doesn't have).
    pub fn systemd_unit(self) -> &'static str {
        match self {
            Self::FactoryLoad => "oip-cpi-usbboot.target",
            _ => "default.target",
        }
    }
}

impl BootMode {
    const NAMES: [(Self, &'static str); 4] = [
        (Self::Normal, "normal"),
        (Self::Update, "update"),
        (Self::TestSoftware, "test-software"),
        (Self::FactoryLoad, "factory-load"),
    ];
}

/// The name the command line takes (`normal`, `update`, `test-software`, `factory-load`).
impl fmt::Display for BootMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (_, name) = Self::NAMES.iter().find(|(mode, _)| mode == self).expect("every mode");
        f.write_str(name)
    }
}

impl FromStr for BootMode {
    type Err = String;

    fn from_str(name: &str) -> Result<Self, String> {
        Self::NAMES.iter().find(|(_, known)| *known == name).map(|&(mode, _)| mode).ok_or_else(
            || format!("{name:?}: boot modes are normal, update, test-software and factory-load"),
        )
    }
}

/// The root filesystem `root=` names in a normal start.
pub const PRODUCTION_ROOT: &str = "ubi0_51";
/// The root filesystem `root=` names in a test software start.
pub const TEST_SOFTWARE_ROOT: &str = "ubi0_50";

/// The parameters the board configuration (`HWCONFIG`) attaches, as the bootloader's default
/// configuration has them: no IP autoconfiguration, the root filesystem type and read-only
/// mount, UBI on the NAND's third partition (with fastmap conversion), the CAAM crypto engine,
/// systemd's D-Bus address for the units started before D-Bus has its socket in `/var`, and
/// `use_calibration`.
pub const BOARD_PARAMETERS: &str = "ip=off rootfstype=ubifs ro ubi.fm_autoconvert ubi.mtd=2 caam \
     systemd.setenv=DBUS_SYSTEM_BUS_ADDRESS=unix:path=/run/dbus/system_bus_socket use_calibration";

/// The unit's device tree root `model` property (both board revisions').
pub const BOARD_MODEL: &str = "Continental NAC CN/EU Quad Variant";

/// The unit's device tree root `compatible` list (both board revisions'), most specific first.
pub const BOARD_COMPATIBLE: &[&str] = &["fsl,imx6q-wave2", "fsl,imx6q-ovip", "fsl,imx6q"];

/// Image ids of the unit's image I/O, as the bootloader and `img_inf_raw=` name them.
pub mod image {
    /// The bootloader.
    pub const BOOTLOADER: u16 = 0x601;
    /// The main kernel, `kernel.nbx`, with its initramfs that boots the DSP early.
    pub const KERNEL: u16 = 0x630;
    /// The update system's kernel, `swl-kernel.nbx`.
    pub const SWL_KERNEL: u16 = 0x60b;
    /// The test software's kernel, `tsw-kernel.nbx`.
    pub const TSW_KERNEL: u16 = 0x60a;
}

/// The startup mode: bits 24–27 of the boot information. Anything but `None` is forced by a
/// strapping input, the last run or the operating mode in the early persistence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartupMode {
    None = 0,
    ForcedSwl = 1,
    ForcedTsw = 2,
    ForcedFactload = 3,
    ForcedTswImage = 4,
}

impl StartupMode {
    fn from_bits(bits: u32) -> Option<Self> {
        Some(match bits {
            0 => Self::None,
            1 => Self::ForcedSwl,
            2 => Self::ForcedTsw,
            3 => Self::ForcedFactload,
            4 => Self::ForcedTswImage,
            _ => return None,
        })
    }
}

/// Why the unit started: bits 8–15 of the boot information, `run_rsn=` on the command line.
/// The names are the bootloader's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RunReason {
    None = 0,
    /// Woken by the vehicle's network: the car is unlocked or the ignition switched on.
    #[default]
    WakeupCan = 1,
    WakeupMediaEject = 2,
    WakeupMediaInsert = 3,
    WakeupHevac = 4,
    WakeupPhone = 5,
    WakeupPowerOnButton = 6,
    StartupFstp = 7,
    StartupStp = 8,
    RestartSwRequest = 9,
    RestartInternalHealth = 10,
    RestartExternalHealth = 11,
    RestartUnexpected = 12,
    RestartUser = 13,
}

impl RunReason {
    const ALL: [(Self, &'static str); 14] = [
        (Self::None, "NONE"),
        (Self::WakeupCan, "WAKEUP_CAN"),
        (Self::WakeupMediaEject, "WAKEUP_MEDIA_EJECT"),
        (Self::WakeupMediaInsert, "WAKEUP_MEDIA_INSERT"),
        (Self::WakeupHevac, "WAKEUP_HEVAC"),
        (Self::WakeupPhone, "WAKEUP_PHONE"),
        (Self::WakeupPowerOnButton, "WAKEUP_PWRON_BUTTON"),
        (Self::StartupFstp, "STARTUP_FSTP"),
        (Self::StartupStp, "STARTUP_STP"),
        (Self::RestartSwRequest, "RESTART_SW_REQUEST"),
        (Self::RestartInternalHealth, "RESTART_INT_HEALTH"),
        (Self::RestartExternalHealth, "RESTART_EXT_HEALTH"),
        (Self::RestartUnexpected, "RESTART_UNEXPECTED"),
        (Self::RestartUser, "RESTART_USER"),
    ];

    fn from_bits(bits: u32) -> Option<Self> {
        Self::ALL.iter().find(|(reason, _)| *reason as u32 == bits).map(|&(reason, _)| reason)
    }

    /// The bootloader's name of the reason.
    pub fn name(self) -> &'static str {
        Self::ALL[self as usize].1
    }
}

impl FromStr for RunReason {
    type Err = String;

    /// The bootloader's name, case and `-`/`_` aside (`wakeup-can`, `RESTART_USER`).
    fn from_str(name: &str) -> Result<Self, String> {
        let wanted = name.to_ascii_uppercase().replace('-', "_");
        Self::ALL.iter().find(|(_, known)| *known == wanted).map(|&(reason, _)| reason).ok_or_else(
            || {
                let known: Vec<&str> = Self::ALL.iter().map(|(_, name)| *name).collect();
                format!("{name:?}: run reasons are {}", known.join(", "))
            },
        )
    }
}

/// The hardware sample, bits 20–23 of the boot information: the third of the word's eight hex
/// digits, which is where `libprodDiranaDomainCfg` reads it. It knows the uppercase digits
/// only: `0`–`3` C0, `4`–`7` C1, `8`, `9`, `A`, `B` C2, `C`–`F` and anything else the D sample
/// (the series hardware). The bootloader prints lowercase, so `a` and `b` read as D too.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HardwareSample {
    C0,
    C1,
    C2,
    D,
}

impl HardwareSample {
    fn of_digit(digit: u8) -> Self {
        match digit {
            b'0'..=b'3' => Self::C0,
            b'4'..=b'7' => Self::C1,
            b'8' | b'9' | b'A' | b'B' => Self::C2,
            _ => Self::D,
        }
    }
}

/// The bootloader's boot information word, `boot_inf=x…` on the command line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BootInfo(pub u32);

impl BootInfo {
    /// Bits 28–31: set on the units, so that the word has its eight hex digits and the
    /// hardware sample its place among them. Their meaning isn't known; one is what the
    /// emulated unit carries.
    const BOARD: u32 = 0x1000_0000;
    /// Bits 20–23 for the series hardware.
    const SERIES_SAMPLE: u32 = 0x00d0_0000;

    /// The word for a series unit started in `mode` for `reason`.
    pub fn new(mode: StartupMode, reason: RunReason) -> Self {
        Self(Self::BOARD | Self::SERIES_SAMPLE | ((mode as u32) << 24) | ((reason as u32) << 8))
    }

    /// The startup mode, if the word holds a known one.
    pub fn startup_mode(self) -> Option<StartupMode> {
        StartupMode::from_bits((self.0 >> 24) & 0xf)
    }

    /// The start reason, if the word holds a known one.
    pub fn run_reason(self) -> Option<RunReason> {
        RunReason::from_bits((self.0 >> 8) & 0xff)
    }

    /// The hardware sample, read as `libprodDiranaDomainCfg` reads it.
    pub fn hardware_sample(self) -> HardwareSample {
        HardwareSample::of_digit(self.to_string().as_bytes().get(2).copied().unwrap_or(0))
    }
}

/// The bootloader's own format: lowercase hex without leading zeros.
impl fmt::Display for BootInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:x}", self.0)
    }
}

/// A start of the emulated unit, as its bootloader sets it up.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Boot {
    pub mode: BootMode,
    pub reason: RunReason,
}

impl Boot {
    /// The boot information word of this start.
    pub fn info(self) -> BootInfo {
        BootInfo::new(self.mode.startup_mode(), self.reason)
    }

    /// The parameters the bootloader appends to the kernel command line, in its order.
    pub fn parameters(self) -> Vec<String> {
        let info = self.info();
        let mut parameters: Vec<String> =
            self.mode.root().map(|root| format!("root={root}")).into_iter().collect();
        parameters.extend([
            format!("run_rsn={}", self.reason as u32),
            format!("boot_inf=x{info}"),
            format!("systemd.unit={}", self.mode.systemd_unit()),
        ]);
        parameters.extend(BOARD_PARAMETERS.split_ascii_whitespace().map(str::to_owned));
        parameters.push(format!(
            "img_inf_raw={},0;{},0",
            image::BOOTLOADER,
            self.mode.kernel_image()
        ));
        parameters
    }

    /// The properties the bootloader adds to the device tree's `/chosen`, by name, as stored
    /// (strings with their NUL). The exchange data's `exchg-data-toc` is left out: it points
    /// at memory the bootloader fills.
    pub fn chosen(self) -> Vec<(&'static str, Vec<u8>)> {
        let mut secure_boot = SecureBoot::CLOSED_TRUSTED.to_string().into_bytes();
        secure_boot.push(0);
        vec![("secure-boot_info", secure_boot)]
    }
}

/// The secure boot (HAB) status the bootloader reports in `/chosen/secure-boot_info`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SecureBoot {
    /// 0xf0 success, 0x33 failure.
    pub status: u8,
    /// 0xcc closed (fused for secure boot), 0xf0 open.
    pub config: u8,
    /// 0x99 trusted, 0xaa secure, 0x66 not secure.
    pub state: u8,
}

impl SecureBoot {
    /// A series unit: closed, its images verified.
    pub const CLOSED_TRUSTED: Self = Self { status: 0xf0, config: 0xcc, state: 0x99 };
}

/// The property's text, as the bootloader writes it.
impl fmt::Display for SecureBoot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { status, config, state } = self;
        write!(
            f,
            "HAB_EVT_CFGSTS:{config:02x}{state:02x}\nHAB: Status: 0x{status:02x}, \
             Configuration: 0x{config:02x}, HAB State: 0x{state:02x}"
        )
    }
}

/// The kernel command line, read as the firmware reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandLine {
    line: String,
}

impl CommandLine {
    pub fn new(line: impl Into<String>) -> Self {
        Self { line: line.into() }
    }

    /// The value of the last `name=` parameter.
    fn value(&self, name: &str) -> Option<&str> {
        self.line.split_ascii_whitespace().rev().find_map(|parameter| {
            parameter.strip_prefix(name).and_then(|rest| rest.strip_prefix('='))
        })
    }

    /// The root filesystem: the last `root=`, which the unit's initramfs mounts.
    pub fn root(&self) -> Option<&str> {
        self.value("root")
    }

    /// The init to start in the root filesystem: `init=`, by default `/sbin/init`.
    pub fn init(&self) -> &str {
        self.value("init").unwrap_or("/sbin/init")
    }

    /// The boot information, if `boot_inf=x…` holds one.
    pub fn boot_info(&self) -> Option<BootInfo> {
        let hex = self.value("boot_inf")?.strip_prefix('x')?;
        u32::from_str_radix(hex, 16).ok().map(BootInfo)
    }

    /// The system the bootloader started: from the boot information's startup mode, and only
    /// where `root=` is the one the bootloader gives that system.
    pub fn boot_mode(&self) -> Option<BootMode> {
        let mode = match self.boot_info()?.startup_mode()? {
            StartupMode::None => BootMode::Normal,
            StartupMode::ForcedSwl => BootMode::Update,
            StartupMode::ForcedTsw => BootMode::TestSoftware,
            StartupMode::ForcedFactload => BootMode::FactoryLoad,
            StartupMode::ForcedTswImage => return None,
        };
        (self.root() == mode.root()).then_some(mode)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_normal_start_gets_the_bootloaders_parameters_in_its_order() {
        let boot = Boot { mode: BootMode::Normal, reason: RunReason::WakeupCan };
        assert_eq!(
            boot.parameters(),
            [
                "root=ubi0_51",
                "run_rsn=1",
                "boot_inf=x10d00100",
                "systemd.unit=default.target",
                "ip=off",
                "rootfstype=ubifs",
                "ro",
                "ubi.fm_autoconvert",
                "ubi.mtd=2",
                "caam",
                "systemd.setenv=DBUS_SYSTEM_BUS_ADDRESS=unix:path=/run/dbus/system_bus_socket",
                "use_calibration",
                "img_inf_raw=1537,0;1584,0",
            ]
        );
    }

    #[test]
    fn the_mode_selects_kernel_root_and_startup_mode() {
        let update = Boot { mode: BootMode::Update, reason: RunReason::RestartSwRequest };
        let parameters = update.parameters();
        assert!(!parameters.iter().any(|p| p.starts_with("root=")), "the update system has none");
        assert!(parameters.contains(&"run_rsn=9".to_owned()));
        assert!(parameters.contains(&"img_inf_raw=1537,0;1547,0".to_owned()));
        assert_eq!(update.info().startup_mode(), Some(StartupMode::ForcedSwl));

        let factory = Boot { mode: BootMode::FactoryLoad, reason: RunReason::None };
        let parameters = factory.parameters();
        assert!(!parameters.iter().any(|p| p.starts_with("root=")), "the update system's kernel");
        assert!(parameters.contains(&"systemd.unit=oip-cpi-usbboot.target".to_owned()));
        assert!(parameters.contains(&"img_inf_raw=1537,0;1547,0".to_owned()));
        assert_eq!(factory.info().startup_mode(), Some(StartupMode::ForcedFactload));

        let test = Boot { mode: BootMode::TestSoftware, reason: RunReason::None };
        assert_eq!(test.parameters()[0], "root=ubi0_50");
        assert_eq!(test.info().startup_mode(), Some(StartupMode::ForcedTsw));
        assert!(test.parameters().contains(&"img_inf_raw=1537,0;1546,0".to_owned()));
    }

    #[test]
    fn the_word_reads_back_as_the_firmware_reads_it() {
        let info = Boot::default().info();
        assert_eq!(info.to_string().len(), 8);
        assert_eq!(info.hardware_sample(), HardwareSample::D);
        assert_eq!(info.run_reason(), Some(RunReason::WakeupCan));
        assert_eq!(info.startup_mode(), Some(StartupMode::None));
        // Where the third digit falls depends on the word's length.
        assert_eq!(BootInfo(0x0040_0100).hardware_sample(), HardwareSample::C0);
        assert_eq!(BootInfo(0x1040_0100).hardware_sample(), HardwareSample::C1);
        assert_eq!(BootInfo(0x10).hardware_sample(), HardwareSample::D);
        assert_eq!(BootInfo(0x1080_0100).hardware_sample(), HardwareSample::C2);
        // The bootloader's lowercase digits are outside the library's ranges.
        assert_eq!(BootInfo(0x10a0_0100).hardware_sample(), HardwareSample::D);
    }

    #[test]
    fn the_command_line_is_read_as_the_unit_reads_it() {
        let mut line = String::from("console=ttyAMA0 root=/dev/vda ");
        line.push_str(&Boot::default().parameters().join(" "));
        let line = CommandLine::new(line);
        assert_eq!(line.root(), Some("ubi0_51"), "the last root=");
        assert_eq!(line.init(), "/sbin/init");
        assert_eq!(line.boot_info(), Some(Boot::default().info()));
        assert_eq!(line.boot_mode(), Some(BootMode::Normal));

        let line = CommandLine::new("init=/bin/sh rootwait boot_inf=xzz\n");
        assert_eq!(line.root(), None, "rootwait isn't root=");
        assert_eq!(line.init(), "/bin/sh");
        assert_eq!(line.boot_info(), None);
        assert_eq!(line.boot_mode(), None);
    }

    #[test]
    fn every_mode_reads_back_from_its_parameters() {
        for (mode, _) in BootMode::NAMES {
            let parameters = Boot { mode, reason: RunReason::None }.parameters().join(" ");
            assert_eq!(CommandLine::new(parameters.as_str()).boot_mode(), Some(mode));
        }
        let mismatched = format!("{} root=ubi0_50", Boot::default().parameters().join(" "));
        assert_eq!(CommandLine::new(mismatched).boot_mode(), None, "root= of another system");
    }

    #[test]
    fn the_secure_boot_status_reads_as_the_bootloader_writes_it() {
        assert_eq!(
            SecureBoot::CLOSED_TRUSTED.to_string(),
            "HAB_EVT_CFGSTS:cc99\nHAB: Status: 0xf0, Configuration: 0xcc, HAB State: 0x99"
        );
        let chosen = Boot::default().chosen();
        let (name, value) = &chosen[0];
        assert_eq!(*name, "secure-boot_info");
        assert_eq!(value.last(), Some(&0), "a string property ends in its NUL");
    }

    #[test]
    fn names_parse_as_the_cli_takes_them() {
        assert_eq!("test-software".parse(), Ok(BootMode::TestSoftware));
        for (mode, name) in BootMode::NAMES {
            assert_eq!(mode.to_string(), name);
            assert_eq!(name.parse(), Ok(mode));
        }
        assert!("swl".parse::<BootMode>().is_err());
        assert_eq!("restart-user".parse(), Ok(RunReason::RestartUser));
        assert_eq!("WAKEUP_CAN".parse(), Ok(RunReason::WakeupCan));
        assert!("ignition".parse::<RunReason>().is_err());
        for (reason, name) in RunReason::ALL {
            assert_eq!(reason.name(), name);
            assert_eq!(RunReason::from_bits(reason as u32), Some(reason));
        }
    }
}
