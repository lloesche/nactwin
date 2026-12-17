//! Boots the emulated head unit and keeps it running until QEMU exits.
//!
//! ```text
//! nac-boot --kernel <zImage> --init <nac-init> --rootfs <rootfs.fsn> --nand <nand.img> [options]
//! ```
//!
//! See `USAGE` for the options.

use std::error::Error;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use nac_emu::{GuestFile, Machine, MachineConfig, QemuBackend};

const USAGE: &str = "\
usage: nac-boot --kernel <zImage> --init <nac-init> --rootfs <rootfs.fsn> --nand <nand.img> [options]

  --run-dir <dir>            working files: initramfs, serial.log, qemu.log, qemu.pid
                             (default: the NAND image's folder)
  --payload <guest>=<host>   install a host file in the guest at every boot, mode 0755
                             (repeatable), e.g. /usr/lib/libwlxs-sw-output.so=target/.../x.so
  --share <dir>              share a folder live at /mnt/host (needs a QEMU with 9p)
  --qemu <path>              QEMU executable (default: qemu-system-arm)
  --wsl <distro>             run qemu-system-arm in WSL instead
  --nand-size <MiB>          size of a new NAND image (default 1024)
  --cpus <n>, --memory <MiB> (default 4, 2048)
  --shell-port <port>, --qmp-port <port>, --vnc-port <port>, --serial-port <port>
                             (default 4444, 4445, 5900, 4446)

The serial port carries the system console (the unit's debug UART): attach with any raw TCP
client, e.g. `ncat 127.0.0.1 4446`, one at a time. Everything it prints is also in serial.log.";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|arg| matches!(arg.as_str(), "-h" | "--help")) {
        println!("{USAGE}");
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
    let mut machine = Machine::start(&config, &backend)?;
    machine.connect_qmp(Duration::from_secs(30))?;

    let endpoints = machine.endpoints();
    println!("nac-boot: QEMU running (pid {})", machine.pid());
    println!("  shell   {}  (emu/nacsh.py --port {})", endpoints.shell, endpoints.shell.port());
    println!("  QMP     {}", endpoints.qmp);
    println!("  VNC     {}", endpoints.vnc);
    println!("  console {}  (log {})", endpoints.serial, endpoints.serial_log.display());

    let status = machine.wait()?;
    println!("nac-boot: QEMU exited ({status})");
    Ok(())
}

fn parse_args(args: Vec<String>) -> Result<(MachineConfig, QemuBackend), Box<dyn Error>> {
    let mut args = args.into_iter();
    let (mut kernel, mut init, mut rootfs, mut nand, mut run_dir) = (None, None, None, None, None);
    let mut backend = QemuBackend::Native { qemu_path: "qemu-system-arm".into() };
    let mut payload = Vec::new();
    let mut share = None;
    let mut numbers: Vec<(String, u64)> = Vec::new();

    while let Some(flag) = args.next() {
        let value = args.next().ok_or_else(|| format!("{flag} needs a value\n{USAGE}"))?;
        match flag.as_str() {
            "--kernel" => kernel = Some(PathBuf::from(value)),
            "--init" => init = Some(PathBuf::from(value)),
            "--rootfs" => rootfs = Some(PathBuf::from(value)),
            "--nand" => nand = Some(PathBuf::from(value)),
            "--run-dir" => run_dir = Some(PathBuf::from(value)),
            "--share" => share = Some(PathBuf::from(value)),
            "--qemu" => backend = QemuBackend::Native { qemu_path: value.into() },
            "--wsl" => backend = QemuBackend::Wsl { distro: value },
            "--payload" => {
                let (guest, host) =
                    value.split_once('=').ok_or_else(|| format!("--payload {value}: no '='"))?;
                let file = GuestFile::from_host(guest, host, 0o755)
                    .map_err(|err| format!("--payload {value}: {err}"))?;
                payload.push(file);
            }
            "--nand-size" | "--cpus" | "--memory" | "--shell-port" | "--qmp-port"
            | "--vnc-port" | "--serial-port" => {
                let number = value.parse().map_err(|_| format!("{flag} {value}: not a number"))?;
                numbers.push((flag, number));
            }
            _ => return Err(format!("unexpected argument {flag:?}\n{USAGE}").into()),
        }
    }

    let (Some(kernel), Some(init), Some(rootfs), Some(nand)) = (kernel, init, rootfs, nand) else {
        return Err(format!("--kernel, --init, --rootfs and --nand are required\n{USAGE}").into());
    };
    let run_dir =
        run_dir.or_else(|| nand.parent().map(PathBuf::from)).unwrap_or_else(|| PathBuf::from("."));
    let mut config = MachineConfig::new(kernel, init, rootfs, nand, run_dir);
    config.payload = payload;
    for (flag, number) in numbers {
        let port = || u16::try_from(number).map_err(|_| format!("{flag} {number}: not a port"));
        match flag.as_str() {
            "--nand-size" => config.nand_size = number << 20,
            "--cpus" => config.cpus = number.try_into()?,
            "--memory" => config.memory_mib = number.try_into()?,
            "--shell-port" => config.ports.shell = port()?,
            "--qmp-port" => config.ports.qmp = port()?,
            "--vnc-port" => config.ports.vnc = port()?,
            _ => config.ports.serial = port()?,
        }
    }
    if let Some(share) = share {
        if backend.has_device("virtio-9p-pci")? {
            config.share = Some(share);
        } else {
            eprintln!("nac-boot: this QEMU has no 9p support; not sharing {}", share.display());
        }
    }
    Ok((config, backend))
}
