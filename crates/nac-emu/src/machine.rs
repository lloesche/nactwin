//! The emulated machine: what it is made of, and its QEMU command line.
//!
//! The boot contract with the guest (`nac-init`, constants in [`nac_image::boot`]):
//! - the kernel boots the initramfs (`nac-init` as `/init`, the payload below `/payload`);
//! - virtio disks, told apart by serial: the production root filesystem image (read-only) and
//!   the emulated NAND, created as erased flash; where the machine has an eMMC, its image,
//!   created blank, and, where it has maps, the map image (read-only), see [`Emmc`]; where it
//!   has the rest of the firmware update, the test software's root filesystem image, the update
//!   system seed and the update medium (all read-only), see [`Update`];
//! - the system console on the board's first serial port (which the guest also knows by the
//!   unit's name for its debug UART, ttymxc0), served on a TCP port and logged to a file; a root
//!   shell for tools on a virtio console (hvc0); the VUC link, the touch link, the position
//!   link and the radio link on virtio serial ports named [`VUC_PORT_NAME`],
//!   [`LVDS_PORT_NAME`], [`POSITION_PORT_NAME`], [`RADIO_PORT_NAME`] and
//!   [`USB_GADGET_PORT_NAME`]; the project folder as
//!   a 9p share where available;
//! - the SoC's master key as a fw_cfg item, created at random once per machine (see
//!   [`crate::device_key`]);
//! - one 2D virtio-gpu framebuffer of [`DISPLAY_SIZE`] holding both NAC outputs side by side,
//!   paired with a 3D `virtio-gpu-gl-pci` render node when host-GPU acceleration is active (see
//!   [`crate::gpu`]);
//! - the USB host controllers: the primary xHCI controller (`usb.0`, carrying the telematics box
//!   on port 1 where the car has one, [`crate::atb`], and host USB passthrough) and a dedicated
//!   onboard-hub xHCI controller (`usb-onboard.0`, Bus 3) carrying the emulated Microchip USB4604
//!   hub and Hub Feature Controller ([`crate::usb`], [`nac_usb_hub`]);
//! - a virtio sound device carrying the unit's sound output, see [`crate::sound`];
//! - the Bluetooth and Wi-Fi chip's link, a virtio serial port to the chip on the host
//!   ([`crate::csr`], added by each start).

use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use nac_image::boot::{
    LVDS_PORT_NAME, MFI_PORT_NAME, NAND_DISK_SERIAL, POSITION_PORT_NAME, RADIO_PORT_NAME,
    ROOTFS_DISK_SERIAL, SHARE_TAG, TSW_DISK_SERIAL, UPDATE_MEDIUM_DISK_SERIAL,
    UPDATE_SYSTEM_DISK_SERIAL, USB_GADGET_PORT_NAME, VUC_PORT_NAME,
};
use nac_image::bootloader::{Boot, BootMode, RunReason};
use nac_usb_hub::HubLinks;
use nac_vuc::config::VucConfig;

use crate::accel::HostAccel;
use crate::atb::{self, AtbPorts};
use crate::board::Board;
use crate::device_key;
use crate::emmc::Emmc;
use crate::gpu::{self, Gpu, Renderer};
use crate::initramfs::GuestFile;
use crate::sound::{self, AudioDriver, Sound};
use crate::usb;

/// Both 800×480 NAC outputs side by side: the touchscreen at x = 0, the cluster feed at x = 800.
pub const DISPLAY_SIZE: (u32, u32) = (1600, 480);

/// The kernel's parameters after the board's console and before the bootloader's (see
/// [`nac_image::bootloader`], which also bring UBI's fastmap, `ubi.fm_autoconvert`). As on the
/// unit, the kernel keeps its oops records on the NAND's second partition (`mtdoops.mtddev=1`).
/// Select the plain monochrome Citroën logo observed on the unit via the bootloader's
/// `scrID` parameter.
const KERNEL_PARAMETERS: &str = "loglevel=6 printk.devkmsg=on net.ifnames=0 \
    systemd.show_status=0 mtdoops.mtddev=1 scrID=screen1";

/// Builds the full kernel command line for `board`, `boot`, `renderer` and any extra arguments.
fn kernel_command_line(board: Board, boot: Boot, renderer: Renderer, extra: &[String]) -> String {
    let mut append = format!("{} {KERNEL_PARAMETERS}", board.console_parameter());
    for arg in boot.parameters() {
        append.push(' ');
        append.push_str(&arg);
    }
    if let Some(arg) = gpu::kernel_arg(renderer) {
        append.push(' ');
        append.push_str(arg);
    }
    for arg in extra {
        append.push(' ');
        append.push_str(arg);
    }
    append
}

/// The most CPUs the machine can have (matches `CONFIG_NR_CPUS=8` in `emu/kernel/nac-common.config`),
/// and what it gets on a host that has them. The unit has [`UNIT_CPUS`], but translating its
/// programs costs so much that as many here leave a boot no reserve: services miss their start
/// timeouts, the unit restarts itself or the cluster's map stays away.
pub const MAX_CPUS: u32 = 8;

/// The unit's CPU cores (an i.MX6 Quad), and the fewest the machine gets by default.
pub const UNIT_CPUS: u32 = 4;

/// The host's logical processors this program may use.
pub fn host_cpus() -> u32 {
    static COUNT: LazyLock<u32> = LazyLock::new(|| {
        let count = std::thread::available_parallelism().map_or(1, usize::from);
        u32::try_from(count).unwrap_or(u32::MAX)
    });
    *COUNT
}

/// The machine's CPUs on a host with `host` logical processors.
fn default_cpus(host: u32) -> u32 {
    host.clamp(UNIT_CPUS, MAX_CPUS)
}

/// Default guest RAM in MiB (5 GiB): the unit's 2 GB plus the emulation's overhead.
pub const DEFAULT_MEMORY_MIB: u32 = 5120;

/// QEMU serves VNC display `n` on this port plus `n`.
pub const VNC_BASE_PORT: u16 = 5900;

/// TCP ports the machine serves (all on `127.0.0.1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ports {
    /// Root shell on the guest's virtio console (`emu/nacsh.py`).
    pub shell: u16,
    /// QMP, QEMU's control protocol (screenshots, input, shutdown).
    pub qmp: u16,
    /// VNC view of the display; [`VNC_BASE_PORT`] or above.
    pub vnc: u16,
    /// The system console (the unit's debug UART), as a raw byte stream: what a serial cable
    /// to the unit would carry. One client at a time.
    pub serial: u16,
    /// The VUC link: the vehicle's state for the emulated vehicle controller (the `nac-vuc`
    /// crate's protocol). One client at a time.
    pub vuc: u16,
    /// The touch link: the fingers on the touchscreen for the emulated LVDS back-channel (the
    /// `nac-lvds` crate's protocol). One client at a time.
    pub touch: u16,
    /// The position link: where the car is, for the emulated GNSS receiver (the `nac-gnss`
    /// crate's protocol). One client at a time.
    pub position: u16,
    /// The radio link: what is on air where the car is, for the emulated Dirana3's tuners (the
    /// `nac-dirana` crate's protocol). One client at a time.
    pub radio: u16,
    /// The chip link: the Apple authentication chip, which the host connects here if the user has
    /// an identity for it (the `nac-mfi` crate's protocol). One client at a time.
    pub mfi: u16,
    /// The gadget link: the unit's USB gadget while the unit is a USB device, for the gadget's
    /// USB host (`nac_link::gadget_link`). One client at a time.
    pub usb_gadget: u16,
}

impl Ports {
    /// Each port with what it serves, e.g. for error messages.
    pub fn named(self) -> [(u16, &'static str); 10] {
        [
            (self.shell, "shell"),
            (self.qmp, "QMP"),
            (self.vnc, "VNC"),
            (self.serial, "serial console"),
            (self.vuc, "VUC link"),
            (self.touch, "touch link"),
            (self.position, "position link"),
            (self.radio, "radio link"),
            (self.mfi, "authentication chip link"),
            (self.usb_gadget, "USB gadget link"),
        ]
    }

    /// Ports nothing listens on now on `127.0.0.1`, as the system hands them out (VNC's at
    /// [`VNC_BASE_PORT`] or above). They are free when QEMU binds them moments later unless
    /// another program takes one in between, which makes QEMU fail to start with the reason in
    /// its log.
    pub fn free() -> io::Result<Self> {
        // Every port handed out stays held until all are picked, so they differ.
        let mut held = Vec::new();
        let mut take = |min: u16| loop {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
            let port = listener.local_addr()?.port();
            held.push(listener);
            if port >= min {
                return io::Result::Ok(port);
            }
        };
        Ok(Self {
            shell: take(0)?,
            qmp: take(0)?,
            vnc: take(VNC_BASE_PORT)?,
            serial: take(0)?,
            vuc: take(0)?,
            touch: take(0)?,
            position: take(0)?,
            radio: take(0)?,
            mfi: take(0)?,
            usb_gadget: take(0)?,
        })
    }
}

/// Everything a machine is started from. Paths are on the host running `nac-emu`.
#[derive(Debug, Clone)]
pub struct MachineConfig {
    /// The guest kernel's image.
    pub kernel: PathBuf,
    /// The `nac-init` binary.
    pub init: PathBuf,
    /// The static-pie `qemu-arm` interpreter embedded into `/qemu-arm` in the initramfs.
    pub qemu_arm: PathBuf,
    /// The firmware's decrypted production root filesystem image (`rootfs.fsn`), used read-only.
    pub rootfs: PathBuf,
    /// The emulated NAND's image: the unit's chip, created as erased flash if missing (see
    /// [`nac_image::nand`]), or a QCOW2 overlay when [`nand_base`](Self::nand_base) is set.
    pub nand: PathBuf,
    /// When set, [`nand`](Self::nand) is a QCOW2 copy-on-write overlay backed read-only by this
    /// raw NAND image.
    pub nand_base: Option<PathBuf>,
    /// The SoC's master key, which seals the unit's keys (see [`crate::device_key`]); created at
    /// random if missing, and kept.
    pub device_key: PathBuf,
    /// The emulated eMMC, which the update sets up; by default `emmc.img` next to the NAND
    /// image.
    pub emmc: Emmc,
    /// Whether the car has a telematics box (ATB): its own SIM for emergency and assistance
    /// calls and the head unit's mobile data. Most cars of the unit's time have one.
    pub atb: bool,
    /// The car's emulated GPS location reported by the telematics box on `atb/location`
    /// (defaults to [`nac_atb::Fix::PARKED`], matching `nac-gnss`).
    pub atb_location: nac_atb::Fix,
    /// Whether the ports for the host's USB devices stand for the unit's OTG port, on which the
    /// firmware has an iPhone switch USB roles for wired CarPlay. That needs a host that carries it
    /// out ([`Ports::usb_gadget`], docs/usb.md); off by default.
    pub usb_otg: bool,
    /// Optional host address forwarded to the rooted unit's SSH port from startup (over the
    /// telematics box's link; ignored when [`Self::atb`] is `false`). `None` by default so nothing
    /// is forwarded automatically at start; `nactwin` adds and removes forwards at runtime through
    /// QMP instead.
    pub ssh_forward: Option<SocketAddr>,
    /// The rest of the firmware update: what the unit installs and runs besides the production
    /// system. The host as the unit's bootloader starts the update when the unit needs one.
    pub update: Update,
    /// The emulated vehicle controller's settings, e.g. whether its watchdog resets the unit.
    pub vuc: VucConfig,
    /// Vehicle coding overrides for the next calibration installation.
    pub coding: nac_image::factory::Coding,
    /// Initial virtual Wi-Fi network configuration (off by default; live-adjustable via
    /// [`Machine::wifi`](crate::Machine::wifi)).
    pub wifi: nac_csr::wifi::Network,
    /// Files installed into the guest's root filesystem at every boot.
    pub payload: Vec<GuestFile>,
    /// Folder shared live with the guest at `/mnt/host` (needs a QEMU with 9p support).
    pub share: Option<PathBuf>,
    /// Where the machine's working files go: the initramfs, the device tree, the logs and QEMU's
    /// pid file.
    pub run_dir: PathBuf,
    /// Virtual CPUs, from 1 to [`MAX_CPUS`]; by default as many as the host has, but at least
    /// [`UNIT_CPUS`]. Each vCPU runs on a host thread.
    pub cpus: u32,
    /// Guest RAM in MiB; defaults to [`DEFAULT_MEMORY_MIB`].
    pub memory_mib: u32,
    /// Fixed ports, or `None` (the default) for free ones chosen at every start; the started
    /// machine's [`Machine::endpoints`](crate::Machine::endpoints) gives the ports in use.
    pub ports: Option<Ports>,
    /// The system every start boots, where it is forced; by default the host, as the unit's
    /// bootloader, chooses at every start (see [`crate::bootloader`]).
    pub boot_mode: Option<BootMode>,
    /// Why the unit starts, as the bootloader tells the firmware.
    pub run_reason: RunReason,
    /// Appended to the kernel command line, after the bootloader's parameters.
    pub kernel_args: Vec<String>,
    /// Appended to the QEMU command line. On a board whose device tree QEMU dumps before the
    /// first start (arm64), arguments that change the board, its CPUs or its memory don't reach
    /// that tree: use [`Self::cpus`] and [`Self::memory_mib`].
    pub qemu_args: Vec<String>,
    /// Where the unit's sound goes.
    pub sound: Sound,
    /// How the machine's graphics are rendered (`auto` by default: host GPU when available,
    /// software fallback otherwise).
    pub gpu: Gpu,
    /// Start with the CPUs stopped, so clients can attach before the guest runs (e.g. to see
    /// the console from its first byte); [`Machine::resume`](crate::Machine::resume) starts them.
    pub paused: bool,
}

impl MachineConfig {
    /// A configuration with the defaults: the unit's NAND, its eMMC and the master key
    /// (`device-key.bin`) next to it, a telematics box, up to [`MAX_CPUS`] virtual CPUs,
    /// [`DEFAULT_MEMORY_MIB`] MiB RAM, free ports,
    /// no payload, no share, no sound and [`Gpu::Auto`] graphics.
    pub fn new(
        kernel: impl Into<PathBuf>,
        init: impl Into<PathBuf>,
        qemu_arm: impl Into<PathBuf>,
        rootfs: impl Into<PathBuf>,
        nand: impl Into<PathBuf>,
        update: Update,
        run_dir: impl Into<PathBuf>,
    ) -> Self {
        let nand = nand.into();
        Self {
            kernel: kernel.into(),
            init: init.into(),
            qemu_arm: qemu_arm.into(),
            rootfs: rootfs.into(),
            device_key: nand.with_file_name("device-key.bin"),
            emmc: Emmc::new(nand.with_file_name("emmc.img")),
            nand,
            nand_base: None,
            atb: true,
            atb_location: nac_atb::Fix::PARKED,
            usb_otg: false,
            ssh_forward: None,
            update,
            vuc: VucConfig::default(),
            coding: Default::default(),
            wifi: nac_csr::wifi::Network::default(),
            payload: Vec::new(),
            share: None,
            run_dir: run_dir.into(),
            cpus: default_cpus(host_cpus()),
            memory_mib: DEFAULT_MEMORY_MIB,
            ports: None,
            boot_mode: None,
            run_reason: RunReason::default(),
            kernel_args: Vec::new(),
            qemu_args: Vec::new(),
            sound: Sound::Silent,
            gpu: Gpu::Auto,
            paused: false,
        }
    }

    /// The addresses a machine started on `ports` serves.
    pub(crate) fn endpoints(&self, ports: Ports) -> Endpoints {
        let local = |port| SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port));
        Endpoints {
            shell: local(ports.shell),
            qmp: local(ports.qmp),
            vnc: local(ports.vnc),
            serial: local(ports.serial),
            serial_log: self.serial_log_path(),
            vuc: local(ports.vuc),
            touch: local(ports.touch),
            position: local(ports.position),
            radio: local(ports.radio),
            mfi: local(ports.mfi),
            usb_gadget: local(ports.usb_gadget),
            ssh: self.atb.then_some(self.ssh_forward).flatten(),
        }
    }

    pub(crate) fn serial_log_path(&self) -> PathBuf {
        self.run_dir.join("serial.log")
    }

    pub(crate) fn initramfs_path(&self) -> PathBuf {
        self.run_dir.join("initramfs.cpio")
    }

    pub(crate) fn pid_file_path(&self) -> PathBuf {
        self.run_dir.join("qemu.pid")
    }

    /// The telematics box's log.
    pub(crate) fn atb_log_path(&self) -> PathBuf {
        self.run_dir.join("atb.log")
    }

    /// The Bluetooth and Wi-Fi chip's log: what the firmware does with the chip.
    pub(crate) fn csr_log_path(&self) -> PathBuf {
        self.run_dir.join("csr.log")
    }

    /// The factory station's log.
    pub(crate) fn factory_log_path(&self) -> PathBuf {
        self.run_dir.join("factory.log")
    }

    /// The board's own device tree, where QEMU dumps it (see [`device_tree_dump_args`]).
    pub(crate) fn board_tree_path(&self) -> PathBuf {
        self.run_dir.join("board-tree.dtb")
    }

    /// The device tree the machine boots with.
    pub(crate) fn device_tree_path(&self) -> PathBuf {
        self.run_dir.join("device-tree.dtb")
    }
}

/// Where to reach a running machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoints {
    pub shell: SocketAddr,
    pub qmp: SocketAddr,
    pub vnc: SocketAddr,
    /// The system console: a raw TCP stream to and from the guest's serial port.
    pub serial: SocketAddr,
    /// Everything the system console printed since the start (kernel, nac-init, systemd, the
    /// console login), on the host, whether a client was attached or not.
    pub serial_log: PathBuf,
    /// The VUC link (see [`Ports::vuc`]).
    pub vuc: SocketAddr,
    /// The touch link (see [`Ports::touch`]).
    pub touch: SocketAddr,
    /// The position link (see [`Ports::position`]).
    pub position: SocketAddr,
    /// The radio link (see [`Ports::radio`]).
    pub radio: SocketAddr,
    /// The Apple authentication chip's link (see [`Ports::mfi`]).
    pub mfi: SocketAddr,
    /// The gadget link (see [`Ports::usb_gadget`]).
    pub usb_gadget: SocketAddr,
    /// The rooted unit's SSH/SFTP port forwarded from startup over the telematics box's link
    /// (`None` unless [`MachineConfig::ssh_forward`] was set and [`MachineConfig::atb`] is true).
    pub ssh: Option<SocketAddr>,
}

/// What the host runs a launch with, passed into [`qemu_args`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LaunchBackends {
    pub board: Board,
    pub accel: HostAccel,
    pub audio_driver: AudioDriver,
    pub renderer: Renderer,
}

/// Host-side loopback links for the machine's USB devices (the onboard hub and optional ATB).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct UsbLinks {
    pub hub: HubLinks,
    pub atb: Option<AtbPorts>,
}

/// The arguments that make the board. Its device tree follows from them.
fn board_args(
    config: &MachineConfig,
    board: Board,
    accel: HostAccel,
) -> Result<Vec<String>, String> {
    if !(1..=MAX_CPUS).contains(&config.cpus) {
        return Err(format!("{} CPUs: the machine has 1 to {MAX_CPUS}", config.cpus));
    }
    let mut args = Vec::from(board.qemu_args(accel));
    args.extend([
        "-smp".into(),
        config.cpus.to_string(),
        "-m".into(),
        config.memory_mib.to_string(),
    ]);
    Ok(args)
}

/// The QEMU command line that writes the device tree of `board`, as the machine has it under
/// `accel`, to [`MachineConfig::board_tree_path`] and exits, without running a guest.
pub(crate) fn device_tree_dump_args(
    config: &MachineConfig,
    board: Board,
    accel: HostAccel,
) -> Result<Vec<String>, String> {
    let mut args = board_args(config, board, accel)?;
    // A second `-machine` adds to the options of the first.
    args.extend([
        "-machine".into(),
        format!("dumpdtb={}", escape_path(&config.board_tree_path())),
        "-nodefaults".into(),
        "-display".into(),
        "none".into(),
    ]);
    Ok(args)
}

/// The machine's part of the QEMU command line for a start that boots `boot`, which
/// [`crate::start`] completes with the start's own links; `usb_links`
/// carries the onboard USB4604 hub and HFC ports and the telematics box's links where the machine
/// has one, and `backends` selects the board, the hypervisor accelerator, sound driver and
/// virtio-gpu setup. The guest's restarts end QEMU (`-no-reboot`): each start goes through the
/// host, as the unit's goes through its bootloader.
pub(crate) fn qemu_args(
    config: &MachineConfig,
    boot: Boot,
    paused: bool,
    ports: Ports,
    usb_links: UsbLinks,
    backends: LaunchBackends,
) -> Result<Vec<String>, String> {
    let vnc_display = ports
        .vnc
        .checked_sub(VNC_BASE_PORT)
        .ok_or_else(|| format!("VNC port {} is below {VNC_BASE_PORT}", ports.vnc))?;
    let path_str = |path: &Path| path.to_string_lossy().into_owned();
    let append = kernel_command_line(backends.board, boot, backends.renderer, &config.kernel_args);

    let mut args = board_args(config, backends.board, backends.accel)?;
    args.extend([
        "-kernel".into(),
        path_str(&config.kernel),
        "-initrd".into(),
        path_str(&config.initramfs_path()),
        "-append".into(),
        append,
        "-dtb".into(),
        path_str(&config.device_tree_path()),
    ]);
    args.extend(gpu::qemu_args(backends.renderer, DISPLAY_SIZE));
    args.extend(
        [
            "-monitor",
            "none",
            "-nic",
            "none",
            "-no-reboot",
            "-pidfile",
            &path_str(&config.pid_file_path()),
            // system console (the board's first serial port) served on a port and logged
            "-chardev",
            &format!(
                "socket,id=console,host=127.0.0.1,port={},server=on,wait=off,logfile={}",
                ports.serial,
                escape_path(&config.serial_log_path())
            ),
            "-serial",
            "chardev:console",
            // VNC and QMP
            "-vnc",
            &format!("127.0.0.1:{vnc_display}"),
            "-qmp",
            &format!("tcp:127.0.0.1:{},server=on,wait=off", ports.qmp),
            // tool channel: a root shell on hvc0
            "-chardev",
            &format!("socket,id=shell,host=127.0.0.1,port={},server=on,wait=off", ports.shell),
            "-device",
            "virtio-serial-pci",
            "-device",
            "virtconsole,chardev=shell",
            // the VUC link: a named port for the emulated vehicle controller
            "-chardev",
            &format!("socket,id=vuc,host=127.0.0.1,port={},server=on,wait=off", ports.vuc),
            "-device",
            &format!("virtserialport,chardev=vuc,name={VUC_PORT_NAME}"),
            // the touch link: a named port for the emulated LVDS back-channel
            "-chardev",
            &format!("socket,id=touch,host=127.0.0.1,port={},server=on,wait=off", ports.touch),
            "-device",
            &format!("virtserialport,chardev=touch,name={LVDS_PORT_NAME}"),
            // the position link: a named port for the emulated GNSS receiver
            "-chardev",
            &format!(
                "socket,id=position,host=127.0.0.1,port={},server=on,wait=off",
                ports.position
            ),
            "-device",
            &format!("virtserialport,chardev=position,name={POSITION_PORT_NAME}"),
            // the radio link: a named port for the emulated Dirana3
            "-chardev",
            &format!("socket,id=radio,host=127.0.0.1,port={},server=on,wait=off", ports.radio),
            "-device",
            &format!("virtserialport,chardev=radio,name={RADIO_PORT_NAME}"),
            // the chip link: a named port for the Apple authentication chip
            "-chardev",
            &format!("socket,id=mfi,host=127.0.0.1,port={},server=on,wait=off", ports.mfi),
            "-device",
            &format!("virtserialport,chardev=mfi,name={MFI_PORT_NAME}"),
            // the gadget link: a named port for the unit's USB device role
            "-chardev",
            &format!(
                "socket,id=usb-gadget,host=127.0.0.1,port={},server=on,wait=off",
                ports.usb_gadget
            ),
            "-device",
            &format!("virtserialport,chardev=usb-gadget,name={USB_GADGET_PORT_NAME}"),
        ]
        .map(str::to_owned),
    );
    // disks
    let nand_drive = if config.nand_base.is_some() {
        format!(
            "if=none,id=nand,format=qcow2,cache=writethrough,file={}",
            escape_path(&config.nand)
        )
    } else {
        format!("if=none,id=nand,format=raw,file={}", escape_path(&config.nand))
    };
    args.extend(read_only_disk("rootfs", &config.rootfs, ROOTFS_DISK_SERIAL));
    args.extend(
        [
            "-drive",
            &nand_drive,
            "-device",
            &format!("virtio-blk-pci,drive=nand,serial={NAND_DISK_SERIAL}"),
            // entropy. No Ethernet: the unit's isn't connected in the car, and a user-mode network
            // would hand the guest's connections into its subnet to the host's loopback interface.
            "-device",
            "virtio-rng-pci",
        ]
        .map(str::to_owned),
    );

    args.extend(sound::qemu_args(backends.audio_driver));
    args.extend(device_key::qemu_args(&config.device_key));
    args.extend(config.emmc.qemu_args());
    args.extend(config.update.qemu_args());
    args.extend(usb::qemu_args(usb_links.hub));
    if let Some(atb_ports) = usb_links.atb {
        args.extend(atb::qemu_args(atb_ports, config.ssh_forward));
    }
    if paused {
        args.push("-S".into());
    }
    if let Some(share) = &config.share {
        args.extend([
            "-fsdev".into(),
            format!("local,id=share,path={},security_model=none", escape_path(share)),
            "-device".into(),
            format!("virtio-9p-pci,fsdev=share,mount_tag={SHARE_TAG}"),
        ]);
    }
    args.extend(config.qemu_args.iter().cloned());
    Ok(args)
}

/// The QEMU arguments attaching `file` read-only as the virtio disk `id` with the serial `serial`.
pub(crate) fn read_only_disk(id: &str, file: &Path, serial: &str) -> [String; 4] {
    [
        "-drive".to_owned(),
        format!("if=none,id={id},format=raw,readonly=on,file={}", escape_path(file)),
        "-device".to_owned(),
        format!("virtio-blk-pci,drive={id},serial={serial}"),
    ]
}

/// The rest of a firmware update: the test software's root filesystem image (`nac-firmware`'s
/// `extract_test_software`), the update system seed (`extract_update_system`), which the
/// machine boots to complete an update, and the update medium (`extract_medium`), the update's
/// steps the update system runs (the datastore onto the eMMC, the packages, the persistence's
/// resources among them).
#[derive(Debug, Clone)]
pub struct Update {
    pub test_software: PathBuf,
    pub system: PathBuf,
    pub medium: PathBuf,
    /// The persistence's resource package, which the factory installs on a new unit (see
    /// [`crate::bootloader`]).
    pub resources: PathBuf,
}

impl Update {
    fn qemu_args(&self) -> Vec<String> {
        [
            read_only_disk("tsw", &self.test_software, TSW_DISK_SERIAL),
            read_only_disk("update", &self.system, UPDATE_SYSTEM_DISK_SERIAL),
            read_only_disk("medium", &self.medium, UPDATE_MEDIUM_DISK_SERIAL),
        ]
        .concat()
    }
}

/// Escapes a host path for QEMU comma-separated option values (literal commas are doubled).
pub(crate) fn escape_path(path: &Path) -> String {
    path.to_string_lossy().replace(',', ",,")
}

#[cfg(test)]
pub(crate) mod tests {
    use std::path::Path;

    use super::*;

    pub(crate) const PORTS: Ports = Ports {
        shell: 4544,
        qmp: 4545,
        vnc: 5910,
        serial: 4546,
        vuc: 4547,
        touch: 4548,
        position: 4549,
        radio: 4550,
        mfi: 4551,
        usb_gadget: 4555,
    };

    pub(crate) fn config() -> MachineConfig {
        let update = Update {
            test_software: "/fw/tsw.fsn".into(),
            system: "/fw/update,1.tar".into(),
            medium: "/fw/medium.img".into(),
            resources: "/fw/rct.tar.gz".into(),
        };
        let mut config = MachineConfig::new(
            "/k/bzImage",
            "/i/nac-init",
            "/q/qemu-arm",
            "/fw/rootfs,1.fsn",
            "/nand.img",
            update,
            "/run",
        );
        config.device_key = "/m/device-key,1.bin".into();
        config.emmc.image = "/m/emmc,1.img".into();
        config.cpus = MAX_CPUS; // whatever this host has
        config
    }

    /// Checks a command line against its recording `testdata/<name>.args`: one argument a line,
    /// paths with forward slashes on every host.
    pub(crate) fn assert_recorded(args: Result<Vec<String>, String>, name: &str) {
        let file = format!("{}/src/testdata/{name}.args", env!("CARGO_MANIFEST_DIR"));
        let recording = std::fs::read_to_string(&file).unwrap();
        let mut recorded = recording.lines();
        let args: Vec<_> = args.unwrap().iter().map(|arg| arg.replace('\\', "/")).collect();
        let mut actual = args.iter().map(String::as_str);
        for line in 1.. {
            let (recorded, actual) = (recorded.next(), actual.next());
            assert_eq!(
                actual, recorded,
                "{file}:{line}: the command line (left) differs from its recording (right). If \
                 the change is intended, edit the file to match: it has one argument a line."
            );
            if recorded.is_none() {
                break;
            }
        }
    }

    /// The value following `flag`, for each occurrence.
    fn values<'a>(args: &'a [String], flag: &str) -> Vec<&'a str> {
        args.windows(2).filter(|w| w[0] == flag).map(|w| w[1].as_str()).collect()
    }

    pub(crate) const SOFTWARE: LaunchBackends = LaunchBackends {
        board: Board::X86_64,
        accel: HostAccel::Whpx,
        audio_driver: AudioDriver::None,
        renderer: Renderer::Software,
    };
    pub(crate) const HUB_LINKS: HubLinks = HubLinks {
        hub: SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 4551)),
        hfc: SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 4552)),
    };
    const NO_ATB: UsbLinks = UsbLinks { hub: HUB_LINKS, atb: None };

    fn default_args(config: &MachineConfig) -> Result<Vec<String>, String> {
        qemu_args(config, Boot::default(), false, PORTS, NO_ATB, SOFTWARE)
    }

    #[test]
    fn boots_the_kernel_with_the_initramfs() {
        let config = config();
        let args = default_args(&config).unwrap();
        assert_eq!(values(&args, "-kernel"), ["/k/bzImage"]);
        assert_eq!(values(&args, "-initrd"), [config.initramfs_path().to_string_lossy()]);
        let bootloader = Boot::default().parameters().join(" ");
        let expected = format!("console=ttyS0 {KERNEL_PARAMETERS} {bootloader}");
        assert_eq!(values(&args, "-append"), [expected]);
        assert_eq!(values(&args, "-smp"), ["8"]);
        assert_eq!(values(&args, "-m"), [DEFAULT_MEMORY_MIB.to_string()]);
        assert_eq!(values(&args, "-dtb"), [config.device_tree_path().to_string_lossy()]);
        assert!(args.contains(&"-no-reboot".to_owned()), "each start goes through the host");
        assert_eq!(values(&args, "-M"), ["q35"]);
        assert_eq!(values(&args, "-cpu"), ["host"]);
        assert_eq!(values(&args, "-accel"), ["whpx"]);
        assert_eq!(values(&args, "-pidfile"), [config.pid_file_path().to_string_lossy()]);
    }

    #[test]
    fn the_machine_gets_the_hosts_processors_within_limits() {
        assert_eq!([2, 4, 6, 8, 24].map(default_cpus), [4, 4, 6, 8, 8]);
    }

    #[test]
    fn cpus_stay_within_the_configured_limit() {
        let mut config = config();
        for cpus in [1, MAX_CPUS] {
            config.cpus = cpus;
            assert_eq!(values(&default_args(&config).unwrap(), "-smp"), [cpus.to_string()]);
        }
        for cpus in [0, MAX_CPUS + 1] {
            config.cpus = cpus;
            assert!(default_args(&config).is_err());
        }
    }

    #[test]
    fn disks_carry_the_serials_nac_init_looks_for_and_escaped_paths() {
        let args = default_args(&config()).unwrap();
        let drives = values(&args, "-drive");
        assert_eq!(drives[0], "if=none,id=rootfs,format=raw,readonly=on,file=/fw/rootfs,,1.fsn");
        assert!(values(&args, "-device").contains(&"virtio-blk-pci,drive=nand,serial=nac-nand"));
    }

    #[test]
    fn hands_the_guest_the_machines_master_key() {
        let args = default_args(&config()).unwrap();
        assert_eq!(
            values(&args, "-fw_cfg"),
            ["name=opt/nactwin/caam-otpmk,file=/m/device-key,,1.bin"]
        );
        let default_key = MachineConfig::new("k", "i", "q", "r", "n", config().update, "run");
        assert_eq!(default_key.device_key, Path::new("device-key.bin"));
        let config = MachineConfig::new("k", "i", "q", "r", "/m/nand.img", config().update, "run");
        assert_eq!(config.device_key, Path::new("/m/device-key.bin"));
    }

    #[test]
    fn attaches_the_emmc_and_the_rest_of_the_update_read_only() {
        let args = default_args(&config()).unwrap();
        let drives = values(&args, "-drive");
        assert!(drives.contains(&"if=none,id=emmc,format=raw,file=/m/emmc,,1.img"));
        assert!(drives.contains(&"if=none,id=tsw,format=raw,readonly=on,file=/fw/tsw.fsn"));
        assert!(
            drives.contains(&"if=none,id=update,format=raw,readonly=on,file=/fw/update,,1.tar")
        );
        let devices = values(&args, "-device");
        assert!(devices.iter().any(|device| device.starts_with("emmc,drive=emmc")));
        assert!(devices.contains(&"virtio-blk-pci,drive=tsw,serial=nac-tsw"));
        assert!(devices.contains(&"virtio-blk-pci,drive=update,serial=nac-update"));
        assert!(devices.contains(&"virtio-blk-pci,drive=medium,serial=nac-medium"));
    }

    #[test]
    fn serves_its_ports() {
        let config = config();
        let args = default_args(&config).unwrap();
        assert_eq!(values(&args, "-vnc"), ["127.0.0.1:10"]);
        assert_eq!(values(&args, "-qmp"), ["tcp:127.0.0.1:4545,server=on,wait=off"]);
        assert!(values(&args, "-chardev").iter().any(|c| c.contains("port=4544")));
        assert!(
            values(&args, "-chardev")
                .contains(&"socket,id=vuc,host=127.0.0.1,port=4547,server=on,wait=off")
        );
        assert!(values(&args, "-device").contains(&"virtserialport,chardev=vuc,name=nac-vuc"));
        assert!(
            values(&args, "-chardev")
                .contains(&"socket,id=touch,host=127.0.0.1,port=4548,server=on,wait=off")
        );
        assert!(values(&args, "-device").contains(&"virtserialport,chardev=touch,name=nac-lvds"));
        assert_eq!(config.endpoints(PORTS).vnc.port(), 5910);
        assert_eq!(config.endpoints(PORTS).serial.port(), 4546);
        assert_eq!(config.endpoints(PORTS).vuc.port(), 4547);
        assert_eq!(config.endpoints(PORTS).touch.port(), 4548);
        assert!(
            values(&args, "-device").contains(&"virtserialport,chardev=position,name=nac-position")
        );
        assert_eq!(config.endpoints(PORTS).position.port(), 4549);
        assert!(values(&args, "-device").contains(&"virtserialport,chardev=radio,name=nac-radio"));
        assert_eq!(config.endpoints(PORTS).radio.port(), 4550);
        assert_eq!(config.endpoints(PORTS).ssh, None);
        let mut with_ssh = config.clone();
        let ssh_local = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 4551));
        with_ssh.ssh_forward = Some(ssh_local);
        assert_eq!(with_ssh.endpoints(PORTS).ssh, Some(ssh_local));
        let mut lan = config.clone();
        let ssh_lan = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 4551));
        lan.ssh_forward = Some(ssh_lan);
        assert_eq!(lan.endpoints(PORTS).ssh, Some(ssh_lan));
        let mut no_atb = with_ssh;
        no_atb.atb = false;
        assert_eq!(no_atb.endpoints(PORTS).ssh, None);

        let low_vnc = Ports { vnc: 5000, ..PORTS };
        assert!(qemu_args(&config, Boot::default(), false, low_vnc, NO_ATB, SOFTWARE).is_err());
    }

    #[test]
    fn plays_the_sound_through_the_given_audio_driver() {
        let args = qemu_args(
            &config(),
            Boot::default(),
            false,
            PORTS,
            NO_ATB,
            LaunchBackends { audio_driver: AudioDriver::DirectSound, ..SOFTWARE },
        )
        .unwrap();
        assert!(values(&args, "-audiodev").contains(&"dsound,id=nac-sound"));
        assert!(
            values(&args, "-device").contains(&"virtio-sound-pci,audiodev=nac-sound,streams=9")
        );
        assert!(
            values(&args, "-device").contains(&"virtio-sound-pci,audiodev=nac-sound,streams=1")
        );
    }

    #[test]
    fn free_ports_differ_and_can_be_listened_on() {
        let ports = Ports::free().unwrap();
        let numbers = ports.named().map(|(port, _)| port);
        for (i, port) in numbers.iter().enumerate() {
            assert!(!numbers[i + 1..].contains(port), "{ports:?}");
        }
        assert!(ports.vnc >= VNC_BASE_PORT, "{ports:?}");
    }

    #[test]
    fn the_console_is_served_and_logged_without_waiting_for_a_client() {
        let config = config();
        let args = default_args(&config).unwrap();
        let console =
            values(&args, "-chardev").into_iter().find(|c| c.contains("id=console")).unwrap();
        assert_eq!(
            console,
            format!(
                "socket,id=console,host=127.0.0.1,port=4546,server=on,wait=off,logfile={}",
                config.serial_log_path().to_string_lossy()
            )
        );
        assert_eq!(values(&args, "-serial"), ["chardev:console"]);
    }

    #[test]
    fn has_no_network_but_the_telematics_boxs() {
        let without = default_args(&config()).unwrap();
        assert_eq!(values(&without, "-nic"), ["none"]);
        assert!(values(&without, "-netdev").is_empty());
        assert!(!values(&without, "-device").iter().any(|d| d.starts_with("virtio-net")));

        let with_atb = qemu_args(
            &config(),
            Boot::default(),
            false,
            PORTS,
            UsbLinks {
                hub: HUB_LINKS,
                atb: Some(AtbPorts { usb: 4601, network: 4602, mqtt: 4603 }),
            },
            SOFTWARE,
        )
        .unwrap();
        assert_eq!(values(&with_atb, "-nic"), ["none"]);
        assert!(!values(&with_atb, "-device").iter().any(|d| d.starts_with("virtio-net")));
    }

    #[test]
    fn has_a_usb_controller_onboard_hub_and_optional_telematics_box_in_order() {
        let args = |atb| {
            qemu_args(
                &config(),
                Boot::default(),
                false,
                PORTS,
                UsbLinks { hub: HUB_LINKS, atb },
                SOFTWARE,
            )
            .unwrap()
        };
        let without = args(None);
        let without_devs = values(&without, "-device");
        assert!(without_devs.contains(&"qemu-xhci,id=usb,p2=5,p3=4,addr=0x18"));
        assert!(without_devs.contains(&"qemu-xhci,id=usb-onboard,p2=2,p3=1,addr=0x19"));
        assert_eq!(
            without_devs.iter().copied().filter(|d| d.starts_with("usb-redir")).collect::<Vec<_>>(),
            [
                "usb-redir,chardev=usb-hub,bus=usb-onboard.0,port=1,id=usb-hub",
                "usb-redir,chardev=usb-hub-hfc,bus=usb-onboard.0,port=2,id=usb-hub-hfc",
            ]
        );
        let ports = AtbPorts { usb: 4601, network: 4602, mqtt: 4603 };
        let with = args(Some(ports));
        let with_devs = values(&with, "-device");
        assert_eq!(
            with_devs.iter().copied().filter(|d| d.starts_with("usb-redir")).collect::<Vec<_>>(),
            [
                "usb-redir,chardev=usb-hub,bus=usb-onboard.0,port=1,id=usb-hub",
                "usb-redir,chardev=usb-hub-hfc,bus=usb-onboard.0,port=2,id=usb-hub-hfc",
                "usb-redir,chardev=atb-usb,bus=usb.0,port=1,id=atb",
            ]
        );
    }

    #[test]
    fn selects_the_given_gpu_renderer_and_defaults_config_to_auto() {
        let config = config();
        assert_eq!(config.gpu, Gpu::Auto);
        let virgl_args = qemu_args(
            &config,
            Boot::default(),
            false,
            PORTS,
            NO_ATB,
            LaunchBackends { renderer: Renderer::Virgl, ..SOFTWARE },
        )
        .unwrap();
        assert_eq!(values(&virgl_args, "-display"), ["egl-headless"]);
        assert!(values(&virgl_args, "-device").contains(&"virtio-gpu-pci,xres=1600,yres=480"));
        assert!(
            values(&virgl_args, "-device")
                .contains(&"virtio-gpu-gl-pci,max_outputs=1,xres=640,yres=480")
        );
        assert!(
            values(&virgl_args, "-append")[0].ends_with(&format!(" {}", gpu::KERNEL_ARG_VIRGL))
        );

        let sw_args = default_args(&config).unwrap();
        assert_eq!(values(&sw_args, "-display"), ["none"]);
        assert!(values(&sw_args, "-device").contains(&"virtio-gpu-pci,xres=1600,yres=480"));
        assert!(!values(&sw_args, "-device").iter().any(|d| d.starts_with("virtio-gpu-gl-pci")));
        assert!(!values(&sw_args, "-append")[0].contains(gpu::KERNEL_ARG_VIRGL));
    }

    #[test]
    fn starts_paused_only_when_asked() {
        let config = config();
        assert!(
            !qemu_args(&config, Boot::default(), false, PORTS, NO_ATB, SOFTWARE)
                .unwrap()
                .contains(&"-S".to_owned())
        );
        assert!(
            qemu_args(&config, Boot::default(), true, PORTS, NO_ATB, SOFTWARE)
                .unwrap()
                .contains(&"-S".to_owned())
        );
    }

    #[test]
    fn shares_a_folder_and_passes_extra_arguments_only_when_asked() {
        let mut config = config();
        assert!(values(&default_args(&config).unwrap(), "-fsdev").is_empty());

        config.kernel_args.push("systemd.log_level=debug".into());
        config.qemu_args.extend(["-S".to_owned()]);
        config.share = Some("/repo".into());
        let args = qemu_args(
            &config,
            Boot::default(),
            false,
            PORTS,
            NO_ATB,
            LaunchBackends { renderer: Renderer::Virgl, ..SOFTWARE },
        )
        .unwrap();
        assert_eq!(values(&args, "-fsdev"), ["local,id=share,path=/repo,security_model=none"]);
        assert!(values(&args, "-append")[0].ends_with(" systemd.log_level=debug"));
        assert_eq!(args.last().unwrap(), "-S");
    }

    #[test]
    fn selects_kvm_accelerator_and_shared_devices_on_q35() {
        let kvm_args = qemu_args(
            &config(),
            Boot::default(),
            false,
            PORTS,
            NO_ATB,
            LaunchBackends { accel: HostAccel::Kvm, renderer: Renderer::Virgl, ..SOFTWARE },
        )
        .unwrap();
        assert_eq!(values(&kvm_args, "-M"), ["q35"]);
        assert_eq!(values(&kvm_args, "-cpu"), ["host"]);
        assert_eq!(values(&kvm_args, "-accel"), ["kvm"]);
        assert!(values(&kvm_args, "-append")[0].starts_with("console=ttyS0 "));
        assert!(values(&kvm_args, "-append")[0].contains("nac.gpu=virgl"));
        let devices = values(&kvm_args, "-device");
        assert!(devices.contains(&"virtio-blk-pci,drive=rootfs,serial=nac-rootfs"));
        assert!(devices.contains(&"virtio-blk-pci,drive=nand,serial=nac-nand"));
        assert!(devices.contains(&"emmc,drive=emmc,bus=pcie.0/mmc1/sd-bus"));
    }
}
