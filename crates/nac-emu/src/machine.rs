//! The emulated machine: what it is made of, and its QEMU command line.
//!
//! The boot contract with the guest (`nac-init`, constants in [`nac_image::boot`]):
//! - the kernel boots the initramfs (`nac-init` as `/init`, the payload below `/payload`);
//! - virtio disks, told apart by serial: the firmware's root filesystem image (read-only) and
//!   the emulated NAND, created as erased flash; where the machine has an eMMC, its image,
//!   created blank, and the datastore seed (read-only), see [`Emmc`];
//! - the system console on the first serial port (ttyAMA0, which the guest also knows by the
//!   unit's name for its debug UART, ttymxc0), served on a TCP port and logged to a file; a root
//!   shell for tools on a virtio console (hvc0); the VUC link and the touch link on virtio
//!   serial ports named [`VUC_PORT_NAME`] and [`LVDS_PORT_NAME`]; the project folder as a 9p
//!   share where available;
//! - one virtio-gpu framebuffer of [`DISPLAY_SIZE`] holding both NAC outputs side by side;
//! - the USB host controller ([`crate::usb`]) and, where the car has one, the telematics box on
//!   it ([`crate::atb`]).

use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener};
use std::path::PathBuf;

use nac_image::boot::{
    LVDS_PORT_NAME, NAND_DISK_SERIAL, ROOTFS_DISK_SERIAL, SHARE_TAG, VUC_PORT_NAME,
};

use crate::atb::{self, AtbPorts};
use crate::emmc::{self, Emmc, EmmcPaths};
use crate::initramfs::GuestFile;
use crate::usb;

/// Both 800×480 NAC outputs side by side: the touchscreen at x = 0, the cluster feed at x = 800.
pub const DISPLAY_SIZE: (u32, u32) = (1600, 480);

/// The kernel command line; `nac-init` needs no parameters. As on the unit, the kernel keeps its
/// oops records on the NAND's second partition (`mtdoops.mtddev=1`), and UBI writes a fastmap
/// to the NAND, attaching from it at the next boot (`ubi.fm_autoconvert=1`).
pub const KERNEL_COMMAND_LINE: &str = "console=ttyAMA0 loglevel=6 printk.devkmsg=on net.ifnames=0 \
                                        systemd.show_status=0 mtdoops.mtddev=1 ubi.fm_autoconvert=1";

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
}

impl Ports {
    /// Each port with what it serves, e.g. for error messages.
    pub fn named(self) -> [(u16, &'static str); 6] {
        [
            (self.shell, "shell"),
            (self.qmp, "QMP"),
            (self.vnc, "VNC"),
            (self.serial, "serial console"),
            (self.vuc, "VUC link"),
            (self.touch, "touch link"),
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
    /// The firmware's decrypted root filesystem image (`rootfs.fsn`), used read-only.
    pub rootfs: PathBuf,
    /// The emulated NAND's image: the unit's chip, created as erased flash if missing (see
    /// [`nac_image::nand`]).
    pub nand: PathBuf,
    /// The emulated eMMC with the firmware's datastore, if the machine has one.
    pub emmc: Option<Emmc>,
    /// Whether the car has a telematics box (ATB): its own SIM for emergency and assistance
    /// calls and the head unit's mobile data. Most cars of the unit's time have one.
    pub atb: bool,
    /// Files installed into the guest's root filesystem at every boot.
    pub payload: Vec<GuestFile>,
    /// Folder shared live with the guest at `/mnt/host` (needs a QEMU with 9p support).
    pub share: Option<PathBuf>,
    /// Where the machine's working files go: the initramfs, the logs and QEMU's pid file.
    pub run_dir: PathBuf,
    /// CPU cores, 1 to [`MAX_CPUS`]; by default the unit's [`UNIT_CPUS`]. Each core is emulated
    /// on a host thread of its own (QEMU's multi-threaded TCG); the firmware runs on more cores
    /// as well.
    pub cpus: u32,
    pub memory_mib: u32,
    /// Fixed ports, or `None` (the default) for free ones chosen at every start; the started
    /// machine's [`Machine::endpoints`](crate::Machine::endpoints) gives the ports in use.
    pub ports: Option<Ports>,
    /// Appended to [`KERNEL_COMMAND_LINE`].
    pub kernel_args: Vec<String>,
    /// Appended to the QEMU command line.
    pub qemu_args: Vec<String>,
    /// Start with the CPUs stopped, so clients can attach before the guest runs (e.g. to see
    /// the console from its first byte); [`Machine::resume`](crate::Machine::resume) starts them.
    pub paused: bool,
}

impl MachineConfig {
    /// A configuration with the defaults: the unit's NAND, no eMMC, a telematics box,
    /// [`UNIT_CPUS`] CPUs, 2 GiB RAM, free ports, no payload and no share.
    pub fn new(
        kernel: impl Into<PathBuf>,
        init: impl Into<PathBuf>,
        rootfs: impl Into<PathBuf>,
        nand: impl Into<PathBuf>,
        run_dir: impl Into<PathBuf>,
    ) -> Self {
        Self {
            kernel: kernel.into(),
            init: init.into(),
            rootfs: rootfs.into(),
            nand: nand.into(),
            emmc: None,
            atb: true,
            payload: Vec::new(),
            share: None,
            run_dir: run_dir.into(),
            cpus: UNIT_CPUS,
            memory_mib: 2048,
            ports: None,
            kernel_args: Vec::new(),
            qemu_args: Vec::new(),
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
}

/// Host paths as the QEMU process sees them (see [`crate::QemuBackend::qemu_path`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct QemuPaths {
    pub kernel: String,
    pub initramfs: String,
    pub rootfs: String,
    pub nand: String,
    pub emmc: Option<EmmcPaths>,
    pub serial_log: String,
    pub pid_file: String,
    pub share: Option<String>,
}

/// The QEMU command line (without the executable); `atb_ports` are the telematics box's links
/// where the machine has one.
pub(crate) fn qemu_args(
    config: &MachineConfig,
    ports: Ports,
    atb_ports: Option<AtbPorts>,
    paths: &QemuPaths,
) -> Result<Vec<String>, String> {
    if !(1..=MAX_CPUS).contains(&config.cpus) {
        return Err(format!("{} CPUs: the machine has 1 to {MAX_CPUS}", config.cpus));
    }
    let vnc_display = ports
        .vnc
        .checked_sub(VNC_BASE_PORT)
        .ok_or_else(|| format!("VNC port {} is below {VNC_BASE_PORT}", ports.vnc))?;
    let mut append = KERNEL_COMMAND_LINE.to_owned();
    for arg in &config.kernel_args {
        append.push(' ');
        append.push_str(arg);
    }
    let (width, height) = DISPLAY_SIZE;
    let opt = escape_option;

    let mut args: Vec<String> = [
        "-M",
        "virt,highmem=off",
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
        "-display",
        "none",
        "-monitor",
        "none",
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
        // display, VNC and QMP
        "-device",
        &format!("virtio-gpu-pci,xres={width},yres={height}"),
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
    .map(str::to_owned)
    .into();

    if let Some(emmc) = &paths.emmc {
        args.extend(emmc::qemu_args(&opt(&emmc.image), &opt(&emmc.datastore)));
    }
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

/// QEMU option values separate with commas; a literal comma is doubled.
fn escape_option(value: &str) -> String {
    value.replace(',', ",,")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths() -> QemuPaths {
        QemuPaths {
            kernel: "/k/zImage".into(),
            initramfs: "/run/initramfs.cpio".into(),
            rootfs: "/fw/rootfs,1.fsn".into(),
            nand: "/nand.img".into(),
            emmc: None,
            serial_log: "/run/serial.log".into(),
            pid_file: "/run/qemu.pid".into(),
            share: None,
        }
    }

    const PORTS: Ports =
        Ports { shell: 4544, qmp: 4545, vnc: 5910, serial: 4546, vuc: 4547, touch: 4548 };

    fn config() -> MachineConfig {
        MachineConfig::new("k", "i", "r", "n", "run")
    }

    /// The value following `flag`, for each occurrence.
    fn values<'a>(args: &'a [String], flag: &str) -> Vec<&'a str> {
        args.windows(2).filter(|w| w[0] == flag).map(|w| w[1].as_str()).collect()
    }

    #[test]
    fn boots_the_kernel_with_the_initramfs() {
        let args = qemu_args(&config(), PORTS, None, &paths()).unwrap();
        assert_eq!(values(&args, "-kernel"), ["/k/zImage"]);
        assert_eq!(values(&args, "-initrd"), ["/run/initramfs.cpio"]);
        assert_eq!(values(&args, "-append"), [KERNEL_COMMAND_LINE]);
        assert_eq!(values(&args, "-smp"), ["4"]);
        assert_eq!(values(&args, "-accel"), ["tcg,thread=multi"]);
        assert_eq!(values(&args, "-pidfile"), ["/run/qemu.pid"]);
    }

    #[test]
    fn cpus_stay_within_what_the_interrupt_controller_serves() {
        let mut config = config();
        for cpus in [1, MAX_CPUS] {
            config.cpus = cpus;
            assert_eq!(
                values(&qemu_args(&config, PORTS, None, &paths()).unwrap(), "-smp"),
                [cpus.to_string()]
            );
        }
        for cpus in [0, MAX_CPUS + 1] {
            config.cpus = cpus;
            assert!(qemu_args(&config, PORTS, None, &paths()).is_err());
        }
    }

    #[test]
    fn disks_carry_the_serials_nac_init_looks_for_and_escaped_paths() {
        let args = qemu_args(&config(), PORTS, None, &paths()).unwrap();
        let drives = values(&args, "-drive");
        assert_eq!(drives[0], "if=none,id=rootfs,format=raw,readonly=on,file=/fw/rootfs,,1.fsn");
        assert!(values(&args, "-device").contains(&"virtio-blk-pci,drive=nand,serial=nac-nand"));
    }

    #[test]
    fn attaches_an_emmc_only_where_the_machine_has_one() {
        let has_emmc = |args: &[String]| values(args, "-device").iter().any(|d| d.contains("emmc"));
        assert!(!has_emmc(&qemu_args(&config(), PORTS, None, &paths()).unwrap()));

        let emmc = EmmcPaths { image: "/m/emmc,1.img".into(), datastore: "/fw/ds.tar".into() };
        let args =
            qemu_args(&config(), PORTS, None, &QemuPaths { emmc: Some(emmc), ..paths() }).unwrap();
        assert!(has_emmc(&args));
        assert!(
            values(&args, "-drive").contains(&"if=none,id=emmc,format=raw,file=/m/emmc,,1.img")
        );
    }

    #[test]
    fn serves_its_ports() {
        let config = config();
        let args = qemu_args(&config, PORTS, None, &paths()).unwrap();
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

        let low_vnc = Ports { vnc: 5000, ..PORTS };
        assert!(qemu_args(&config, low_vnc, None, &paths()).is_err());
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
        let args = qemu_args(&config(), PORTS, None, &paths()).unwrap();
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
        let without = qemu_args(&config(), PORTS, None, &paths()).unwrap();
        assert!(values(&without, "-netdev").is_empty());
        assert!(!values(&without, "-device").iter().any(|d| d.starts_with("virtio-net")));
    }

    #[test]
    fn has_a_usb_controller_and_the_telematics_box_where_given_its_links() {
        let devices = |atb| qemu_args(&config(), PORTS, atb, &paths()).unwrap();
        let without = devices(None);
        assert!(values(&without, "-device").contains(&"qemu-xhci,id=usb"));
        assert!(!values(&without, "-device").iter().any(|d| d.starts_with("usb-redir")));
        let ports = AtbPorts { usb: 4601, network: 4602, mqtt: 4603 };
        let with = devices(Some(ports));
        assert!(values(&with, "-device").iter().any(|d| d.starts_with("usb-redir")));
    }

    #[test]
    fn starts_paused_only_when_asked() {
        let mut config = config();
        assert!(!qemu_args(&config, PORTS, None, &paths()).unwrap().contains(&"-S".to_owned()));
        config.paused = true;
        assert!(qemu_args(&config, PORTS, None, &paths()).unwrap().contains(&"-S".to_owned()));
    }

    #[test]
    fn shares_a_folder_and_passes_extra_arguments_only_when_asked() {
        let mut config = config();
        assert!(values(&qemu_args(&config, PORTS, None, &paths()).unwrap(), "-fsdev").is_empty());

        config.kernel_args.push("systemd.log_level=debug".into());
        config.qemu_args.extend(["-S".to_owned()]);
        let paths = QemuPaths { share: Some("/repo".into()), ..paths() };
        let args = qemu_args(&config, PORTS, None, &paths).unwrap();
        assert_eq!(values(&args, "-fsdev"), ["local,id=share,path=/repo,security_model=none"]);
        assert!(values(&args, "-append")[0].ends_with(" systemd.log_level=debug"));
        assert_eq!(args.last().unwrap(), "-S");
    }
}
