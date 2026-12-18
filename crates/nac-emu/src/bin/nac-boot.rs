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

use nac_emu::{
    Emmc, End, Gpu, GuestFile, Machine, MachineConfig, Ports, QemuBackend, Sound, Update,
    VucConfig, Watchdog,
};
use nac_image::boot::{DIRANA_DAEMON_PATH, GNSS_DAEMON_PATH, LVDS_DAEMON_PATH, VUC_DAEMON_PATH};

const USAGE: &str = "\
usage: nac-boot --kernel <zImage> --init <nac-init> --rootfs <rootfs.fsn> --nand <nand.img>
         --tsw <tsw.fsn> --update-system <seed.tar> --medium <medium.img>
         --resources <rct.tar.gz> [options]

The firmware update, besides the production root filesystem image: the test software's root
filesystem image (`nac-unpack tsw`), the update system (`nac-unpack update-system`), the update
medium (`nac-unpack medium`), from which the update system installs the datastore and the
packages, and the persistence's resource package (`nac-unpack resources`), which the factory
installs on a new unit. The host, as the unit's bootloader, starts the factory loading, the
update or the production system as the unit needs.

  --run-dir <dir>            working files: initramfs, qemu.pid, the start's serial.log and
                             qemu.log, the four starts' before as serial.1.log, … (default:
                             the NAND image's folder)
  --payload <guest>=<host>   install a host file in the guest at every boot, mode 0755
                             (repeatable), e.g. /usr/lib/libwlxs-sw-output.so=target/.../x.so
  --vucd <file>              the emulated vehicle controller (nac-vucd) to install
  --lvdsd <file>             the emulated LVDS back-channel (nac-lvdsd) to install
  --gnssd <file>             the emulated GNSS receiver (nac-gnssd) to install
  --diranad <file>           the emulated Dirana3, AM/FM tuners and audio DSP (nac-diranad),
                             to install
  --share <dir>              share a folder live at /mnt/host (needs a QEMU with 9p)
  --qemu <path>              QEMU executable (default: qemu-system-arm)
  --wsl <distro>             run qemu-system-arm in WSL instead
  --emmc <emmc.img>          the eMMC image (default: emmc.img next to the NAND image)
  --device-key <file>        the SoC's master key, which seals the unit's keys; created at
                             random if missing (default: device-key.bin next to the NAND image)
  --maps <maps.img>          give the unit maps: the map image of a map update
                             (`nac-unpack maps`)
  --atb present|absent       whether the car has a telematics box (default present); its log
                             is atb.log in the run folder
  --boot-mode <mode>         force the system every start boots: normal, update (the update
                             system), factory-load (the factory's initial loading) or
                             test-software (the factory test software); by default the host
                             chooses as the unit's bootloader would
  --run-reason <reason>      why the unit starts, by the bootloader's name (default
                             wakeup-can: woken by the car), e.g. restart-user
  --watchdog <reset|log>     what the emulated VUC does when the unit's lifesign stops: reset
                             the unit, as the real one does (the default), or only log it
                             (for test boots on a loaded host, where a starved guest may miss
                             its watchdog)
  --sound <none|host>        where the unit's sound goes: nowhere (default) or the host's
                             default output device
  --gpu <auto|virgl|software>
                             graphics mode: host-GPU 3D acceleration via virglrenderer with
                             automatic software fallback (default: auto), forced virgl, or
                             software rendering only
  --cpus <n>                 CPU cores, 1 to 8 (default 4, as the unit)
  --memory <MiB>             (default 2048)
  --shell-port <port>, --qmp-port <port>, --vnc-port <port>, --serial-port <port>,
  --vuc-port <port>, --touch-port <port>, --position-port <port>, --radio-port <port>
                             fixed ports (default: free ones, printed at the start;
                             the VNC port must be 5900 or above)

The serial port carries the system console (the unit's debug UART): attach with any raw TCP
client, e.g. `ncat 127.0.0.1 <port>`, one at a time. Everything it prints is also in serial.log.
The VUC port carries the vehicle's state to the emulated vehicle controller (a line protocol,
see the nac-vuc crate), e.g. `ignition off` to switch the unit off as the car does, or
`supply low` for a failing supply (the unit's low-voltage detector reports undervoltage). The
touch port carries the fingers on the touchscreen to the emulated LVDS back-channel (a line
protocol, see the nac-lvds crate), e.g. `touch 0:400,240` and then `touch` for a tap. The
position port tells the emulated GNSS receiver where the car is (a line protocol, see the
nac-gnss crate), e.g. `fix 48.1374 11.5755 519 0 0`; without it the car is parked in Frankfurt.
The radio port tells the emulated Dirana3 what is on air (a line protocol, see the nac-dirana
crate); `nac-broadcast serve` feeds it and the position port from a place, and plays the
station the radio is on.";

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
    if let Some(pid) = machine.pid() {
        println!("nac-boot: QEMU running (pid {pid})");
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

    match machine.wait()? {
        End::Exited(status) => {
            println!("nac-boot: QEMU exited ({status})");
            Ok(())
        }
        End::Failed(reason) => Err(reason.into()),
    }
}

fn parse_args(args: Vec<String>) -> Result<(MachineConfig, QemuBackend), Box<dyn Error>> {
    let mut args = args.into_iter();
    let (mut kernel, mut init, mut rootfs, mut nand, mut run_dir) = (None, None, None, None, None);
    let mut backend = QemuBackend::Native { qemu_path: "qemu-system-arm".into() };
    let mut payload = Vec::new();
    let mut share = None;
    let mut atb = true;
    let (mut boot_mode, mut run_reason) = (None, Default::default());
    let (mut emmc_image, mut maps) = (None, None);
    let (mut tsw, mut update_system, mut medium, mut resources) = (None, None, None, None);
    let (mut cpus, mut memory) = (None, None);
    let mut device_key = None;
    let mut vuc = VucConfig::default();
    let mut sound = Sound::Silent;
    let mut gpu = Gpu::Auto;
    // Ports given on the command line: shell, QMP, VNC, serial console, VUC link, touch link,
    // position link, radio link.
    let mut fixed_ports: [Option<u16>; 8] = [None; 8];

    while let Some(flag) = args.next() {
        let value = args.next().ok_or_else(|| format!("{flag} needs a value\n{USAGE}"))?;
        match flag.as_str() {
            "--kernel" => kernel = Some(PathBuf::from(value)),
            "--init" => init = Some(PathBuf::from(value)),
            "--rootfs" => rootfs = Some(PathBuf::from(value)),
            "--nand" => nand = Some(PathBuf::from(value)),
            "--run-dir" => run_dir = Some(PathBuf::from(value)),
            "--share" => share = Some(PathBuf::from(value)),
            "--emmc" => emmc_image = Some(PathBuf::from(value)),
            "--maps" => maps = Some(PathBuf::from(value)),
            "--tsw" => tsw = Some(PathBuf::from(value)),
            "--update-system" => update_system = Some(PathBuf::from(value)),
            "--medium" => medium = Some(PathBuf::from(value)),
            "--resources" => resources = Some(PathBuf::from(value)),
            "--device-key" => device_key = Some(PathBuf::from(value)),
            "--qemu" => backend = QemuBackend::Native { qemu_path: value.into() },
            "--wsl" => backend = QemuBackend::Wsl { distro: value },
            "--payload" => {
                let (guest, host) =
                    value.split_once('=').ok_or_else(|| format!("--payload {value}: no '='"))?;
                let file = GuestFile::from_host(guest, host, 0o755)
                    .map_err(|err| format!("--payload {value}: {err}"))?;
                payload.push(file);
            }
            "--vucd" => {
                let file = GuestFile::from_host(VUC_DAEMON_PATH, &value, 0o755)
                    .map_err(|err| format!("--vucd {value}: {err}"))?;
                payload.push(file);
            }
            "--lvdsd" => {
                let file = GuestFile::from_host(LVDS_DAEMON_PATH, &value, 0o755)
                    .map_err(|err| format!("--lvdsd {value}: {err}"))?;
                payload.push(file);
            }
            "--gnssd" => {
                let file = GuestFile::from_host(GNSS_DAEMON_PATH, &value, 0o755)
                    .map_err(|err| format!("--gnssd {value}: {err}"))?;
                payload.push(file);
            }
            "--diranad" => {
                let file = GuestFile::from_host(DIRANA_DAEMON_PATH, &value, 0o755)
                    .map_err(|err| format!("--diranad {value}: {err}"))?;
                payload.push(file);
            }
            "--atb" => {
                atb = match value.as_str() {
                    "present" => true,
                    "absent" => false,
                    _ => return Err(format!("--atb {value}: present or absent\n{USAGE}").into()),
                }
            }
            "--watchdog" => {
                vuc.watchdog = Watchdog::from_name(&value)
                    .ok_or_else(|| format!("--watchdog {value}: reset or log\n{USAGE}"))?;
            }
            "--boot-mode" => {
                boot_mode = Some(value.parse().map_err(|err| format!("--boot-mode {err}"))?)
            }
            "--run-reason" => {
                run_reason = value.parse().map_err(|err| format!("--run-reason {err}"))?;
            }
            "--sound" => {
                sound = match value.as_str() {
                    "none" => Sound::Silent,
                    "host" => Sound::Host,
                    _ => return Err(format!("--sound {value}: none or host\n{USAGE}").into()),
                }
            }
            "--gpu" => {
                gpu = value.parse().map_err(|err| format!("--gpu {err}\n{USAGE}"))?;
            }
            "--cpus" => cpus = Some(number(&flag, &value)?),
            "--memory" => memory = Some(number(&flag, &value)?),
            "--shell-port" => fixed_ports[0] = Some(number(&flag, &value)?),
            "--qmp-port" => fixed_ports[1] = Some(number(&flag, &value)?),
            "--vnc-port" => fixed_ports[2] = Some(number(&flag, &value)?),
            "--serial-port" => fixed_ports[3] = Some(number(&flag, &value)?),
            "--vuc-port" => fixed_ports[4] = Some(number(&flag, &value)?),
            "--touch-port" => fixed_ports[5] = Some(number(&flag, &value)?),
            "--position-port" => fixed_ports[6] = Some(number(&flag, &value)?),
            "--radio-port" => fixed_ports[7] = Some(number(&flag, &value)?),
            _ => return Err(format!("unexpected argument {flag:?}\n{USAGE}").into()),
        }
    }

    let (Some(kernel), Some(init), Some(rootfs), Some(nand)) = (kernel, init, rootfs, nand) else {
        return Err(format!("--kernel, --init, --rootfs and --nand are required\n{USAGE}").into());
    };
    let (Some(test_software), Some(system), Some(medium), Some(resources)) =
        (tsw, update_system, medium, resources)
    else {
        let flags = "--tsw, --update-system, --medium and --resources";
        return Err(format!("{flags} are required\n{USAGE}").into());
    };
    let update = Update { test_software, system, medium, resources };
    let run_dir =
        run_dir.or_else(|| nand.parent().map(PathBuf::from)).unwrap_or_else(|| PathBuf::from("."));
    let mut config = MachineConfig::new(kernel, init, rootfs, nand, update, run_dir);
    config.payload = payload;
    config.atb = atb;
    config.boot_mode = boot_mode;
    config.run_reason = run_reason;
    config.device_key = device_key.unwrap_or(config.device_key);
    config.vuc = vuc;
    config.sound = sound;
    config.gpu = gpu;
    if let Some(image) = emmc_image {
        config.emmc = Emmc::new(image);
    }
    config.emmc.maps = maps;
    config.cpus = cpus.unwrap_or(config.cpus);
    config.memory_mib = memory.unwrap_or(config.memory_mib);
    if fixed_ports.iter().any(Option::is_some) {
        // Ports not given are free ones, picked now.
        let free = Ports::free()?;
        let [shell, qmp, vnc, serial, vuc, touch, position, radio] = fixed_ports;
        config.ports = Some(Ports {
            shell: shell.unwrap_or(free.shell),
            qmp: qmp.unwrap_or(free.qmp),
            vnc: vnc.unwrap_or(free.vnc),
            serial: serial.unwrap_or(free.serial),
            vuc: vuc.unwrap_or(free.vuc),
            touch: touch.unwrap_or(free.touch),
            position: position.unwrap_or(free.position),
            radio: radio.unwrap_or(free.radio),
        });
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

/// A flag's numeric value.
fn number<T: std::str::FromStr>(flag: &str, value: &str) -> Result<T, String> {
    value.parse().map_err(|_| format!("{flag} {value}: not a valid number"))
}
