//! Boots the emulated head unit and keeps it running until QEMU exits.
//!
//! ```text
//! nac-boot --kernel <kernel> --init <nac-init> --qemu-arm <qemu-arm> --rootfs <rootfs.fsn> --nand <nand.img> [options]
//! ```
//!
//! See `usage()` (`--help`) for the options.

use std::error::Error;
use std::process::ExitCode;
use std::time::Duration;

use nac_emu::cli::{MachineFlags, SHARED_FLAGS_HELP};
use nac_emu::{End, Machine, MachineConfig, QemuBackend};

fn usage() -> String {
    format!(
        "\
usage: nac-boot --kernel <kernel> --init <nac-init> --qemu-arm <qemu-arm> --rootfs <rootfs.fsn>
         --nand <nand.img> --tsw <tsw.fsn> --update-system <seed.tar> --medium <medium.img>
         --resources <rct.tar.gz> [options]

The firmware update, besides the production root filesystem image: the test software's root
filesystem image (`nac-unpack tsw`), the update system (`nac-unpack update-system`), the update
medium (`nac-unpack medium`), from which the update system installs the datastore and the
packages, and the persistence's resource package (`nac-unpack resources`), which the factory
installs on a new unit. The host, as the unit's bootloader, starts the factory loading, the
update or the production system as the unit needs.

{SHARED_FLAGS_HELP}
  --run-dir <dir>            working files: initramfs, qemu.pid, the start's serial.log and
                             qemu.log, the four starts' before as serial.1.log, … (default:
                             the NAND image's folder)
  --share <dir>              share a folder live at /mnt/host (needs a QEMU with 9p)
  --emmc <emmc.img>          the eMMC image (default: emmc.img next to the NAND image)
  --device-key <file>        the SoC's master key, which seals the unit's keys; created at
                             random if missing (default: device-key.bin next to the NAND image)
  --boot-mode <mode>         force the system every start boots: normal, update (the update
                             system), factory-load (the factory's initial loading) or
                             test-software (the factory test software); by default the host
                             chooses as the unit's bootloader would
  --sound <none|host>        where the unit's sound goes: nowhere (default) or the host's
                             default output device
  --shell-port <port>, --qmp-port <port>, --vnc-port <port>, --serial-port <port>,
  --vuc-port <port>, --touch-port <port>, --position-port <port>, --radio-port <port>,
  --mfi-port <port>, --usb-gadget-port <port>
                             fixed ports (default: free ones on 127.0.0.1, printed at the
                             start; the VNC port must be 5900 or above)
  --ssh-port <port>          forward the rooted unit's SSH port from startup on 127.0.0.1:<port>
                             (not forwarded unless requested; requires --atb present)
  --ssh-lan                  forward SSH on all interfaces (0.0.0.0) instead of 127.0.0.1 only
                             (picks a free port if --ssh-port is omitted); warning: the rooted
                             unit accepts root login with no password

The serial port carries the system console (the unit's debug UART): attach with any raw TCP
client, e.g. `ncat 127.0.0.1 <port>`, one at a time. Everything it prints is also in serial.log.
The VUC port carries the vehicle's state to the emulated vehicle controller (a line protocol,
see the nac-vuc crate), e.g. `ignition off` to switch the unit off as the car does, or
`supply low` for a failing supply (the unit's low-voltage detector reports undervoltage). The
touch port carries the fingers on the touchscreen to the emulated LVDS back-channel (a line
protocol, see the nac-lvds crate), e.g. `touch 0:400,240` and then `touch` for a tap. The
position port tells the emulated GNSS receiver where the car is (a line protocol, see the
nac-gnss crate), e.g. `fix 48.1374 11.5755 519 0 0`; without it the car is parked in Hamburg.
The radio port tells the emulated Dirana3 what is on air (a line protocol, see the nac-dirana
crate); `nac-broadcast serve` feeds it and the position port from a place, and plays the
station the radio is on. The mfi port is where `nac-mfi` connects an Apple authentication chip
with your own key and certificate; without it the unit has none. The gadget port is the USB host
of the unit's gadget while the unit is a USB device, for wired CarPlay (--usb-otg present, see
docs/usb.md)."
    )
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|arg| matches!(arg.as_str(), "-h" | "--help")) {
        println!("{}", usage());
        return ExitCode::SUCCESS;
    }
    match run(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("nac-boot: {err}");
            let mut source = err.source();
            while let Some(cause) = source {
                eprintln!("  caused by: {cause}");
                source = cause.source();
            }
            ExitCode::FAILURE
        }
    }
}

fn run(args: Vec<String>) -> Result<(), Box<dyn Error>> {
    let (config, backend) = parse_args(args)?;
    let mut machine = Machine::start(&config, &backend, &nac_link::Stop::default())?;
    machine.connect_qmp(Duration::from_secs(30))?;

    let endpoints = machine.endpoints();
    if let Some(pid) = machine.pid() {
        println!("nac-boot: QEMU running (pid {pid}, {})", machine.accel());
    }
    if let Some(reason) = machine.gpu_fallback() {
        println!("nac-boot: using software graphics ({reason})");
    }
    println!("  shell   {}  (emu/nacsh.py --port {})", endpoints.shell, endpoints.shell.port());
    println!("  QMP     {}", endpoints.qmp);
    println!("  VNC     {}", endpoints.vnc);
    println!("  console {}  (log {})", endpoints.serial, endpoints.serial_log.display());
    println!("  VUC     {}", endpoints.vuc);
    println!("  touch   {}", endpoints.touch);
    println!("  position {}", endpoints.position);
    println!("  radio   {}", endpoints.radio);
    println!("  mfi     {}", endpoints.mfi);
    println!("  gadget  {}", endpoints.usb_gadget);
    if let Some(ssh) = endpoints.ssh {
        let lan = if ssh.ip().is_unspecified() { ", exposed on LAN" } else { "" };
        println!("  SSH     {ssh}  (ssh root@127.0.0.1 -p {}{lan})", ssh.port());
    }

    match machine.wait()? {
        End::Exited(status) => {
            println!("nac-boot: QEMU exited ({status})");
            Ok(())
        }
        End::Failed(reason) => Err(reason.into()),
    }
}

fn parse_args(args: Vec<String>) -> Result<(MachineConfig, QemuBackend), Box<dyn Error>> {
    let mut iter = args.into_iter();
    let mut flags = MachineFlags::default();
    while let Some(flag) = iter.next() {
        if !flags.take(&flag, &mut iter).map_err(|err| format!("{err}\n{}", usage()))? {
            return Err(format!("unexpected argument {flag:?}\n{}", usage()).into());
        }
    }
    let (mut config, backend) = flags.into_config().map_err(|err| format!("{err}\n{}", usage()))?;
    if let Some(share) = config.share.take() {
        if backend.has_device("virtio-9p-pci")? {
            config.share = Some(share);
        } else {
            eprintln!("nac-boot: this QEMU has no 9p support; not sharing {}", share.display());
        }
    }
    Ok((config, backend))
}
