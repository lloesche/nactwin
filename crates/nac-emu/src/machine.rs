//! The emulated machine: what it is made of, and its QEMU command line.
//!
//! The boot contract with the guest (`nac-init`, constants in [`nac_image::boot`]):
//! - the kernel boots the initramfs (`nac-init` as `/init`, the payload below `/payload`);
//! - virtio disks, told apart by serial: the production root filesystem image (read-only) and
//!   the emulated NAND, created as erased flash; where the machine has an eMMC, its image,
//!   created blank, and, where it has maps, the map image (read-only), see [`Emmc`]; where it
//!   has the rest of the firmware update, the test software's root filesystem image, the update
//!   system seed and the update medium (all read-only), see [`Update`];
//! - the system console on the first serial port (ttyAMA0, which the guest also knows by the
//!   unit's name for its debug UART, ttymxc0), served on a TCP port and logged to a file; a root
//!   shell for tools on a virtio console (hvc0); the VUC link, the touch link, the position
//!   link and the radio link on virtio serial ports named [`VUC_PORT_NAME`],
//!   [`LVDS_PORT_NAME`], [`POSITION_PORT_NAME`] and [`RADIO_PORT_NAME`]; the project folder as
//!   a 9p share where available;
//! - the SoC's master key as a fw_cfg item, created at random once per machine (see
//!   [`crate::device_key`]);
//! - one 2D virtio-gpu framebuffer of [`DISPLAY_SIZE`] holding both NAC outputs side by side,
//!   paired with a 3D `virtio-gpu-gl-pci` render node when host-GPU acceleration is active (see
//!   [`crate::gpu`]);
//! - the USB host controller ([`crate::usb`]) and, where the car has one, the telematics box on
//!   it ([`crate::atb`]);
//! - a virtio sound device carrying the unit's sound output, see [`crate::sound`];
//! - the Bluetooth and Wi-Fi chip's link, a virtio serial port to the chip on the host
//!   ([`crate::csr`], added by each start).

use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener};
use std::path::PathBuf;

use nac_image::boot::{
    LVDS_PORT_NAME, NAND_DISK_SERIAL, POSITION_PORT_NAME, RADIO_PORT_NAME, ROOTFS_DISK_SERIAL,
    SHARE_TAG, TSW_DISK_SERIAL, UPDATE_MEDIUM_DISK_SERIAL, UPDATE_SYSTEM_DISK_SERIAL,
    VUC_PORT_NAME,
};
use nac_image::bootloader::{Boot, BootMode, RunReason};
use nac_vuc::config::VucConfig;

use crate::atb::{self, AtbPorts};
use crate::device_key;
use crate::emmc::{Emmc, EmmcPaths};
use crate::gpu::{self, Gpu, Renderer};
use crate::initramfs::GuestFile;
use crate::sound::{self, AudioDriver, Sound};
use crate::usb;

/// Both 800×480 NAC outputs side by side: the touchscreen at x = 0, the cluster feed at x = 800.
pub const DISPLAY_SIZE: (u32, u32) = (1600, 480);

/// The kernel command line before the bootloader's parameters (see
/// [`nac_image::bootloader`], which also bring UBI's fastmap, `ubi.fm_autoconvert`). As on the
/// unit, the kernel keeps its oops records on the NAND's second partition (`mtdoops.mtddev=1`).
pub const KERNEL_COMMAND_LINE: &str = "console=ttyAMA0 loglevel=6 printk.devkmsg=on net.ifnames=0 \
                                        systemd.show_status=0 mtdoops.mtddev=1";

/// QEMU's generic ARM board, with its memory below 4 GiB as a 32-bit system has it.
const MACHINE: &str = "virt,highmem=off";

/// The most CPUs the machine can have: the interrupt controller of QEMU's `virt` board, a GICv2,
/// serves at most eight.
pub const MAX_CPUS: u32 = 8;

/// The unit's CPU cores (an i.MX6 Quad): the default, so the firmware sees the machine it was
/// built for.
pub const UNIT_CPUS: u32 = 4;

/// QEMU serves VNC display `n` on this port plus `n`.
pub const VNC_BASE_PORT: u16 = 5900;

/// TCP ports on the loopback interface.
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
}

impl Ports {
    /// Each port with what it serves, e.g. for error messages.
    pub fn named(self) -> [(u16, &'static str); 8] {
        [
            (self.shell, "shell"),
            (self.qmp, "QMP"),
            (self.vnc, "VNC"),
            (self.serial, "serial console"),
            (self.vuc, "VUC link"),
            (self.touch, "touch link"),
            (self.position, "position link"),
            (self.radio, "radio link"),
        ]
    }

    /// Ports nothing listens on now, as the system hands them out (VNC's at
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
        })
    }
}

/// Everything a machine is started from. Paths are on the host running `nac-emu`.
#[derive(Debug, Clone)]
pub struct MachineConfig {
    /// The guest kernel (zImage).
    pub kernel: PathBuf,
    /// The `nac-init` binary.
    pub init: PathBuf,
    /// The firmware's decrypted production root filesystem image (`rootfs.fsn`), used read-only.
    pub rootfs: PathBuf,
    /// The emulated NAND's image: the unit's chip, created as erased flash if missing (see
    /// [`nac_image::nand`]).
    pub nand: PathBuf,
    /// The SoC's master key, which seals the unit's keys (see [`crate::device_key`]); created at
    /// random if missing, and kept.
    pub device_key: PathBuf,
    /// The emulated eMMC, which the update sets up; by default `emmc.img` next to the NAND
    /// image.
    pub emmc: Emmc,
    /// Whether the car has a telematics box (ATB): its own SIM for emergency and assistance
    /// calls and the head unit's mobile data. Most cars of the unit's time have one.
    pub atb: bool,
    /// The rest of the firmware update: what the unit installs and runs besides the production
    /// system. The host as the unit's bootloader starts the update when the unit needs one.
    pub update: Update,
    /// The emulated vehicle controller's settings, e.g. whether its watchdog resets the unit.
    pub vuc: VucConfig,
    /// Files installed into the guest's root filesystem at every boot.
    pub payload: Vec<GuestFile>,
    /// Folder shared live with the guest at `/mnt/host` (needs a QEMU with 9p support).
    pub share: Option<PathBuf>,
    /// Where the machine's working files go: the initramfs, the device tree, the logs and QEMU's
    /// pid file.
    pub run_dir: PathBuf,
    /// CPU cores, 1 to [`MAX_CPUS`]; by default the unit's [`UNIT_CPUS`]. Each core is emulated
    /// on a host thread of its own (QEMU's multi-threaded TCG); the firmware runs on more cores
    /// as well.
    pub cpus: u32,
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
    /// Appended to the QEMU command line.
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
    /// (`device-key.bin`) next to it, a telematics box, [`UNIT_CPUS`] CPUs, 2 GiB RAM, free ports,
    /// no payload, no share, no sound and [`Gpu::Auto`] graphics.
    pub fn new(
        kernel: impl Into<PathBuf>,
        init: impl Into<PathBuf>,
        rootfs: impl Into<PathBuf>,
        nand: impl Into<PathBuf>,
        update: Update,
        run_dir: impl Into<PathBuf>,
    ) -> Self {
        let nand = nand.into();
        Self {
            kernel: kernel.into(),
            init: init.into(),
            rootfs: rootfs.into(),
            device_key: nand.with_file_name("device-key.bin"),
            emmc: Emmc::new(nand.with_file_name("emmc.img")),
            nand,
            atb: true,
            update,
            vuc: VucConfig::default(),
            payload: Vec::new(),
            share: None,
            run_dir: run_dir.into(),
            cpus: UNIT_CPUS,
            memory_mib: 2048,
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
            serial_log: self.run_dir.join("serial.log"),
            vuc: local(ports.vuc),
            touch: local(ports.touch),
            position: local(ports.position),
            radio: local(ports.radio),
        }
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

    /// The board's device tree, as QEMU makes it.
    pub(crate) fn board_tree_path(&self) -> PathBuf {
        self.run_dir.join("board.dtb")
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
}

/// Host paths as the QEMU process sees them (see [`crate::QemuBackend::qemu_path`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct QemuPaths {
    pub kernel: String,
    pub initramfs: String,
    /// The board's device tree as QEMU makes it (see [`device_tree_dump_args`]).
    pub board_tree: String,
    /// The device tree the machine boots with: the board's with the bootloader's additions.
    pub device_tree: String,
    pub rootfs: String,
    pub nand: String,
    pub device_key: String,
    pub emmc: EmmcPaths,
    pub update: UpdatePaths,
    pub serial_log: String,
    pub pid_file: String,
    pub share: Option<String>,
}

/// The arguments that make the board and boot it, for a start that boots `boot`: its device
/// tree follows from them.
fn board_args(
    config: &MachineConfig,
    boot: Boot,
    paths: &QemuPaths,
    machine: &str,
    renderer: Renderer,
) -> Result<Vec<String>, String> {
    if !(1..=MAX_CPUS).contains(&config.cpus) {
        return Err(format!("{} CPUs: the machine has 1 to {MAX_CPUS}", config.cpus));
    }
    let mut append = KERNEL_COMMAND_LINE.to_owned();
    for arg in boot.parameters() {
        append.push(' ');
        append.push_str(&arg);
    }
    if let Some(arg) = gpu::kernel_arg(renderer) {
        append.push(' ');
        append.push_str(arg);
    }
    for arg in &config.kernel_args {
        append.push(' ');
        append.push_str(arg);
    }
    Ok([
        "-M",
        machine,
        "-cpu",
        "cortex-a15",
        // one host thread per emulated core (QEMU's default for this guest on common hosts;
        // stated, so a host where it isn't says so instead of running the cores in turn)
        "-accel",
        "tcg,thread=multi",
        "-smp",
        &config.cpus.to_string(),
        "-m",
        &config.memory_mib.to_string(),
        "-kernel",
        &paths.kernel,
        "-initrd",
        &paths.initramfs,
        "-append",
        &append,
    ]
    .map(str::to_owned)
    .into())
}

/// The QEMU command line that writes the board's device tree, as QEMU makes it for this
/// configuration, to `out` (a path as QEMU sees it) and exits: the tree the unit's bootloader
/// stand-in adds its properties to.
pub(crate) fn device_tree_dump_args(
    config: &MachineConfig,
    boot: Boot,
    paths: &QemuPaths,
    out: &str,
    renderer: Renderer,
) -> Result<Vec<String>, String> {
    let mut args = board_args(
        config,
        boot,
        paths,
        &format!("{MACHINE},dumpdtb={}", escape_option(out)),
        renderer,
    )?;
    args.extend(["-display", "none", "-monitor", "none"].map(str::to_owned));
    Ok(args)
}

/// The QEMU command line (without the executable) for a start that boots `boot`; `atb_ports`
/// are the telematics box's links where the machine has one, `audio_driver` plays the sound and
/// `renderer` selects the virtio-gpu setup (the sound and GPU devices are on PCI, so only the
/// kernel command line depends on `renderer`). The guest's restarts end QEMU (`-no-reboot`): each
/// start goes through the host, as the unit's goes through its bootloader.
pub(crate) fn qemu_args(
    config: &MachineConfig,
    boot: Boot,
    ports: Ports,
    atb_ports: Option<AtbPorts>,
    paths: &QemuPaths,
    audio_driver: AudioDriver,
    renderer: Renderer,
) -> Result<Vec<String>, String> {
    let vnc_display = ports
        .vnc
        .checked_sub(VNC_BASE_PORT)
        .ok_or_else(|| format!("VNC port {} is below {VNC_BASE_PORT}", ports.vnc))?;
    let opt = escape_option;

    let mut args = board_args(config, boot, paths, MACHINE, renderer)?;
    args.extend(["-dtb", &paths.device_tree].map(str::to_owned));
    args.extend(gpu::qemu_args(renderer, DISPLAY_SIZE));
    args.extend(
        [
            "-monitor",
            "none",
            "-nic",
            "none",
            "-no-reboot",
            "-pidfile",
            &paths.pid_file,
            // system console: ttyAMA0 served on a port and logged to a file
            "-chardev",
            &format!(
                "socket,id=console,host=127.0.0.1,port={},server=on,wait=off,logfile={}",
                ports.serial,
                opt(&paths.serial_log)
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
            // disks
            "-drive",
            &format!("if=none,id=rootfs,format=raw,readonly=on,file={}", opt(&paths.rootfs)),
            "-device",
            &format!("virtio-blk-pci,drive=rootfs,serial={ROOTFS_DISK_SERIAL}"),
            "-drive",
            &format!("if=none,id=nand,format=raw,file={}", opt(&paths.nand)),
            "-device",
            &format!("virtio-blk-pci,drive=nand,serial={NAND_DISK_SERIAL}"),
            // entropy. No Ethernet: the unit's isn't connected in the car, and a user-mode network
            // would hand the guest's connections into its subnet to the host's loopback interface.
            "-device",
            "virtio-rng-pci",
        ]
        .map(str::to_owned),
    );

    args.extend(sound::qemu_args(audio_driver));
    args.extend(device_key::qemu_args(&opt(&paths.device_key)));
    args.extend(paths.emmc.qemu_args(opt));
    args.extend(paths.update.qemu_args(opt));
    args.extend(usb::qemu_args());
    if let Some(atb_ports) = atb_ports {
        args.extend(atb::qemu_args(atb_ports));
    }
    if config.paused {
        args.push("-S".into());
    }
    if let Some(share) = &paths.share {
        args.extend([
            "-fsdev".into(),
            format!("local,id=share,path={},security_model=none", opt(share)),
            "-device".into(),
            format!("virtio-9p-pci,fsdev=share,mount_tag={SHARE_TAG}"),
        ]);
    }
    args.extend(config.qemu_args.iter().cloned());
    Ok(args)
}

/// The QEMU arguments attaching `file` (escaped as an option value) read-only as the virtio disk
/// `id` with the serial `serial`.
pub(crate) fn read_only_disk(id: &str, file: &str, serial: &str) -> [String; 4] {
    [
        "-drive".to_owned(),
        format!("if=none,id={id},format=raw,readonly=on,file={file}"),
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
    pub(crate) fn qemu_paths<E>(
        &self,
        qemu_path: impl Fn(&std::path::Path) -> Result<String, E>,
    ) -> Result<UpdatePaths, E> {
        Ok(UpdatePaths {
            test_software: qemu_path(&self.test_software)?,
            system: qemu_path(&self.system)?,
            medium: qemu_path(&self.medium)?,
        })
    }
}

/// An [`Update`]'s files as the QEMU process sees them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UpdatePaths {
    pub test_software: String,
    pub system: String,
    pub medium: String,
}

impl UpdatePaths {
    fn qemu_args(&self, escape: impl Fn(&str) -> String) -> Vec<String> {
        [
            read_only_disk("tsw", &escape(&self.test_software), TSW_DISK_SERIAL),
            read_only_disk("update", &escape(&self.system), UPDATE_SYSTEM_DISK_SERIAL),
            read_only_disk("medium", &escape(&self.medium), UPDATE_MEDIUM_DISK_SERIAL),
        ]
        .concat()
    }
}

/// QEMU option values separate with commas; a literal comma is doubled.
fn escape_option(value: &str) -> String {
    value.replace(',', ",,")
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    fn paths() -> QemuPaths {
        QemuPaths {
            kernel: "/k/zImage".into(),
            initramfs: "/run/initramfs.cpio".into(),
            board_tree: "/run/board.dtb".into(),
            device_tree: "/run/device-tree.dtb".into(),
            rootfs: "/fw/rootfs,1.fsn".into(),
            nand: "/nand.img".into(),
            device_key: "/m/device-key,1.bin".into(),
            emmc: EmmcPaths { image: "/m/emmc,1.img".into(), maps: None },
            update: UpdatePaths {
                test_software: "/fw/tsw.fsn".into(),
                system: "/fw/update,1.tar".into(),
                medium: "/fw/medium.img".into(),
            },
            serial_log: "/run/serial.log".into(),
            pid_file: "/run/qemu.pid".into(),
            share: None,
        }
    }

    const PORTS: Ports = Ports {
        shell: 4544,
        qmp: 4545,
        vnc: 5910,
        serial: 4546,
        vuc: 4547,
        touch: 4548,
        position: 4549,
        radio: 4550,
    };

    fn config() -> MachineConfig {
        let update = Update {
            test_software: "t".into(),
            system: "s".into(),
            medium: "m".into(),
            resources: "rct".into(),
        };
        MachineConfig::new("k", "i", "r", "n", update, "run")
    }

    /// The value following `flag`, for each occurrence.
    fn values<'a>(args: &'a [String], flag: &str) -> Vec<&'a str> {
        args.windows(2).filter(|w| w[0] == flag).map(|w| w[1].as_str()).collect()
    }

    fn default_args(config: &MachineConfig) -> Result<Vec<String>, String> {
        qemu_args(
            config,
            Boot::default(),
            PORTS,
            None,
            &paths(),
            AudioDriver::None,
            Renderer::Software,
        )
    }

    #[test]
    fn boots_the_kernel_with_the_initramfs() {
        let args = default_args(&config()).unwrap();
        assert_eq!(values(&args, "-kernel"), ["/k/zImage"]);
        assert_eq!(values(&args, "-initrd"), ["/run/initramfs.cpio"]);
        let expected = format!("{KERNEL_COMMAND_LINE} {}", Boot::default().parameters().join(" "));
        assert_eq!(values(&args, "-append"), [expected]);
        assert_eq!(values(&args, "-smp"), ["4"]);
        assert_eq!(values(&args, "-dtb"), ["/run/device-tree.dtb"]);
        assert!(args.contains(&"-no-reboot".to_owned()), "each start goes through the host");
        assert_eq!(values(&args, "-M"), ["virt,highmem=off"]);
        assert_eq!(values(&args, "-accel"), ["tcg,thread=multi"]);
        assert_eq!(values(&args, "-pidfile"), ["/run/qemu.pid"]);
    }

    #[test]
    fn the_device_tree_comes_from_the_same_board() {
        let config = config();
        let boot = Boot { mode: BootMode::Update, ..Boot::default() };
        let dump = device_tree_dump_args(&config, boot, &paths(), "/run/x,y.dtb", Renderer::Virgl)
            .unwrap();
        let args =
            qemu_args(&config, boot, PORTS, None, &paths(), AudioDriver::None, Renderer::Virgl)
                .unwrap();
        assert_eq!(values(&dump, "-M"), ["virt,highmem=off,dumpdtb=/run/x,,y.dtb"]);
        for flag in ["-cpu", "-smp", "-m", "-kernel", "-initrd", "-append"] {
            assert_eq!(values(&dump, flag), values(&args, flag), "{flag}");
        }
        assert!(values(&dump, "-dtb").is_empty() && values(&dump, "-chardev").is_empty());
    }

    #[test]
    fn cpus_stay_within_what_the_interrupt_controller_serves() {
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
        assert_eq!(config().device_key, Path::new("device-key.bin"));
        let config = MachineConfig::new("k", "i", "r", "/m/nand.img", config().update, "run");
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

        let low_vnc = Ports { vnc: 5000, ..PORTS };
        assert!(
            qemu_args(
                &config,
                Boot::default(),
                low_vnc,
                None,
                &paths(),
                AudioDriver::None,
                Renderer::Software,
            )
            .is_err()
        );
    }

    #[test]
    fn plays_the_sound_through_the_given_audio_driver() {
        let args = qemu_args(
            &config(),
            Boot::default(),
            PORTS,
            None,
            &paths(),
            AudioDriver::DirectSound,
            Renderer::Software,
        )
        .unwrap();
        assert!(values(&args, "-audiodev").contains(&"dsound,id=nac-sound"));
        assert!(
            values(&args, "-device").contains(&"virtio-sound-pci,audiodev=nac-sound,streams=9")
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
        let args = default_args(&config()).unwrap();
        let console =
            values(&args, "-chardev").into_iter().find(|c| c.contains("id=console")).unwrap();
        assert_eq!(
            console,
            "socket,id=console,host=127.0.0.1,port=4546,server=on,wait=off,\
             logfile=/run/serial.log"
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
            PORTS,
            Some(AtbPorts { usb: 4601, network: 4602, mqtt: 4603 }),
            &paths(),
            AudioDriver::None,
            Renderer::Software,
        )
        .unwrap();
        assert_eq!(values(&with_atb, "-nic"), ["none"]);
        assert!(!values(&with_atb, "-device").iter().any(|d| d.starts_with("virtio-net")));
    }

    #[test]
    fn has_a_usb_controller_and_the_telematics_box_where_given_its_links() {
        let devices = |atb| {
            qemu_args(
                &config(),
                Boot::default(),
                PORTS,
                atb,
                &paths(),
                AudioDriver::None,
                Renderer::Software,
            )
            .unwrap()
        };
        let without = devices(None);
        assert!(values(&without, "-device").contains(&"qemu-xhci,id=usb"));
        assert!(!values(&without, "-device").iter().any(|d| d.starts_with("usb-redir")));
        let ports = AtbPorts { usb: 4601, network: 4602, mqtt: 4603 };
        let with = devices(Some(ports));
        assert!(values(&with, "-device").iter().any(|d| d.starts_with("usb-redir")));
    }

    #[test]
    fn selects_the_given_gpu_renderer_and_defaults_config_to_auto() {
        let config = config();
        assert_eq!(config.gpu, Gpu::Auto);
        let virgl_args = qemu_args(
            &config,
            Boot::default(),
            PORTS,
            None,
            &paths(),
            AudioDriver::None,
            Renderer::Virgl,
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
        let mut config = config();
        assert!(!default_args(&config).unwrap().contains(&"-S".to_owned()));
        config.paused = true;
        assert!(default_args(&config).unwrap().contains(&"-S".to_owned()));
    }

    #[test]
    fn shares_a_folder_and_passes_extra_arguments_only_when_asked() {
        let mut config = config();
        assert!(values(&default_args(&config).unwrap(), "-fsdev").is_empty());

        config.kernel_args.push("systemd.log_level=debug".into());
        config.qemu_args.extend(["-S".to_owned()]);
        let paths = QemuPaths { share: Some("/repo".into()), ..paths() };
        let args = qemu_args(
            &config,
            Boot::default(),
            PORTS,
            None,
            &paths,
            AudioDriver::None,
            Renderer::Virgl,
        )
        .unwrap();
        assert_eq!(values(&args, "-fsdev"), ["local,id=share,path=/repo,security_model=none"]);
        assert!(values(&args, "-append")[0].ends_with(" systemd.log_level=debug"));
        assert_eq!(args.last().unwrap(), "-S");
    }
}
