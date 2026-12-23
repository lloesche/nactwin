//! Command-line flag parser shared by tools that configure and launch an emulated machine
//! (`nac-boot`, `nac-check`).
//!
//! Parsing all machine flags in one place ensures that new firmware, daemon, payload or QEMU
//! options work identically in every emulator CLI without duplicating defaults or validation.

use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener};
use std::path::PathBuf;

use nac_image::boot::{DIRANA_DAEMON_PATH, GNSS_DAEMON_PATH, LVDS_DAEMON_PATH, VUC_DAEMON_PATH};
use nac_image::bootloader::{BootMode, RunReason};
use nac_vuc::config::{VucConfig, Watchdog};

use crate::{Emmc, Gpu, GuestFile, MachineConfig, Ports, QEMU_PROGRAM, QemuBackend, Sound, Update};

/// Help text for the machine options shared by `nac-boot` and `nac-check`.
pub const SHARED_FLAGS_HELP: &str = "\
  --payload <guest>=<host>   install a host file in the guest at every boot, mode 0755
                             (repeatable), e.g. /usr/lib/libwlxs-sw-output.so=target/.../x.so
  --vucd <file>              the emulated vehicle controller (nac-vucd) to install
  --lvdsd <file>             the emulated LVDS back-channel (nac-lvdsd) to install
  --gnssd <file>             the emulated GNSS receiver (nac-gnssd) to install
  --diranad <file>           the emulated Dirana3, AM/FM tuners and audio DSP (nac-diranad),
                             to install
  --qemu <path>              QEMU executable (default: qemu-system-x86_64, or
                             qemu-system-aarch64 on an arm64 host)
  --maps <maps.img>          give the unit maps: the map image of a map update
                             (`nac-unpack maps`)
  --atb present|absent       whether the car has a telematics box (default present); its log
                             is atb.log in the run folder
  --usb-otg present|absent   whether the host's USB devices are on the unit's OTG port, where the
                             firmware has an iPhone switch USB roles for wired CarPlay; needs a
                             host on the gadget port that carries it out (default absent)
  --run-reason <reason>      why the unit starts, by the bootloader's name (default
                             wakeup-can: woken by the car), e.g. restart-user
  --watchdog <reset|log>     what the emulated VUC does when the unit's lifesign stops: reset
                             the unit, as the real one does (the default), or only log it
                             (for test boots on a loaded host, where a starved guest may miss
                             its watchdog)
  --gpu <auto|virgl|software>
                             graphics mode: host-GPU 3D acceleration via virglrenderer with
                             automatic software fallback (default: auto), forced virgl, or
                             software rendering only
  --cpus <n>                 virtual CPUs, 1 to 8 (default: 8, or as many as the host has,
                             but at least 4)
  --memory <MiB>             (default 5120)";

/// Accumulated machine configuration flags parsed from command-line arguments.
#[derive(Debug, Default)]
pub struct MachineFlags {
    kernel: Option<PathBuf>,
    init: Option<PathBuf>,
    qemu_arm: Option<PathBuf>,
    rootfs: Option<PathBuf>,
    nand: Option<PathBuf>,
    run_dir: Option<PathBuf>,
    share: Option<PathBuf>,
    emmc_image: Option<PathBuf>,
    maps: Option<PathBuf>,
    tsw: Option<PathBuf>,
    update_system: Option<PathBuf>,
    medium: Option<PathBuf>,
    resources: Option<PathBuf>,
    device_key: Option<PathBuf>,
    backend: Option<QemuBackend>,
    payload: Vec<GuestFile>,
    atb: Option<bool>,
    usb_otg: bool,
    boot_mode: Option<BootMode>,
    run_reason: Option<RunReason>,
    vuc: VucConfig,
    sound: Option<Sound>,
    gpu: Option<Gpu>,
    cpus: Option<u32>,
    memory: Option<u32>,
    /// Optional startup SSH forward port (`--ssh-port`).
    ssh_port: Option<u16>,
    /// Whether the forwarded SSH port listens on `0.0.0.0` instead of `127.0.0.1` (`--ssh-lan`).
    ssh_lan: bool,
    /// Fixed ports in the order: shell, QMP, VNC, serial, VUC, touch, position, radio, mfi,
    /// USB gadget.
    fixed_ports: [Option<u16>; 10],
}

impl MachineFlags {
    /// Whether `flag` is a per-instance machine flag owned by `nac-boot` (storage paths, fixed
    /// ports, forced boot mode, audio output, host share) rather than a shared emulator option
    /// accepted by tools like `nac-check` that manage an isolated temporary machine directory.
    pub fn is_instance_flag(flag: &str) -> bool {
        matches!(
            flag,
            "--nand"
                | "--run-dir"
                | "--share"
                | "--emmc"
                | "--device-key"
                | "--boot-mode"
                | "--sound"
                | "--shell-port"
                | "--qmp-port"
                | "--vnc-port"
                | "--serial-port"
                | "--vuc-port"
                | "--touch-port"
                | "--position-port"
                | "--radio-port"
                | "--mfi-port"
                | "--usb-gadget-port"
                | "--ssh-port"
                | "--ssh-lan"
        )
    }

    /// Parses `flag` (consuming its value from `args`) if it is a shared machine option (the
    /// required firmware/update inputs plus the flags listed in [`SHARED_FLAGS_HELP`]).
    ///
    /// Returns `Ok(true)` if the flag was handled, `Ok(false)` if `flag` is not a shared machine
    /// flag, or `Err` with a user-facing message if its value is missing or invalid.
    pub fn take_shared(
        &mut self,
        flag: &str,
        args: &mut impl Iterator<Item = String>,
    ) -> Result<bool, String> {
        let mut next = || args.next().ok_or_else(|| format!("{flag} needs a value"));
        match flag {
            "--kernel" => self.kernel = Some(PathBuf::from(next()?)),
            "--init" => self.init = Some(PathBuf::from(next()?)),
            "--qemu-arm" => self.qemu_arm = Some(PathBuf::from(next()?)),
            "--rootfs" => self.rootfs = Some(PathBuf::from(next()?)),
            "--maps" => self.maps = Some(PathBuf::from(next()?)),
            "--tsw" => self.tsw = Some(PathBuf::from(next()?)),
            "--update-system" => self.update_system = Some(PathBuf::from(next()?)),
            "--medium" => self.medium = Some(PathBuf::from(next()?)),
            "--resources" => self.resources = Some(PathBuf::from(next()?)),
            "--qemu" => self.backend = Some(QemuBackend::new(next()?)),
            "--payload" => {
                let value = next()?;
                let (guest, host) =
                    value.split_once('=').ok_or_else(|| format!("--payload {value}: no '='"))?;
                let file = GuestFile::from_host(guest, host, 0o755)
                    .map_err(|err| format!("--payload {value}: {err}"))?;
                self.payload.push(file);
            }
            "--vucd" => self.push_daemon(flag, VUC_DAEMON_PATH, &next()?)?,
            "--lvdsd" => self.push_daemon(flag, LVDS_DAEMON_PATH, &next()?)?,
            "--gnssd" => self.push_daemon(flag, GNSS_DAEMON_PATH, &next()?)?,
            "--diranad" => self.push_daemon(flag, DIRANA_DAEMON_PATH, &next()?)?,
            "--atb" => {
                self.atb = Some(presence(flag, &next()?)?);
            }
            "--usb-otg" => self.usb_otg = presence(flag, &next()?)?,
            "--watchdog" => {
                let value = next()?;
                self.vuc.watchdog = Watchdog::from_name(&value)
                    .ok_or_else(|| format!("--watchdog {value}: reset or log"))?;
            }
            "--run-reason" => {
                let value = next()?;
                self.run_reason = Some(value.parse().map_err(|err| format!("--run-reason {err}"))?);
            }
            "--gpu" => {
                let value = next()?;
                self.gpu = Some(value.parse().map_err(|err| format!("--gpu {err}"))?);
            }
            "--cpus" => self.cpus = Some(number(flag, &next()?)?),
            "--memory" => self.memory = Some(number(flag, &next()?)?),
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// Parses `flag` (consuming its value from `args`) if it is any known machine flag (shared or
    /// per-instance). Used by `nac-boot`.
    pub fn take(
        &mut self,
        flag: &str,
        args: &mut impl Iterator<Item = String>,
    ) -> Result<bool, String> {
        if self.take_shared(flag, args)? {
            return Ok(true);
        }
        let mut next = || args.next().ok_or_else(|| format!("{flag} needs a value"));
        match flag {
            "--nand" => self.nand = Some(PathBuf::from(next()?)),
            "--run-dir" => self.run_dir = Some(PathBuf::from(next()?)),
            "--share" => self.share = Some(PathBuf::from(next()?)),
            "--emmc" => self.emmc_image = Some(PathBuf::from(next()?)),
            "--device-key" => self.device_key = Some(PathBuf::from(next()?)),
            "--boot-mode" => {
                let value = next()?;
                self.boot_mode = Some(value.parse().map_err(|err| format!("--boot-mode {err}"))?);
            }
            "--sound" => {
                let value = next()?;
                self.sound = Some(match value.as_str() {
                    "none" => Sound::Silent,
                    "host" => Sound::Host,
                    _ => return Err(format!("--sound {value}: none or host")),
                });
            }
            "--shell-port" => self.fixed_ports[0] = Some(number(flag, &next()?)?),
            "--qmp-port" => self.fixed_ports[1] = Some(number(flag, &next()?)?),
            "--vnc-port" => self.fixed_ports[2] = Some(number(flag, &next()?)?),
            "--serial-port" => self.fixed_ports[3] = Some(number(flag, &next()?)?),
            "--vuc-port" => self.fixed_ports[4] = Some(number(flag, &next()?)?),
            "--touch-port" => self.fixed_ports[5] = Some(number(flag, &next()?)?),
            "--position-port" => self.fixed_ports[6] = Some(number(flag, &next()?)?),
            "--radio-port" => self.fixed_ports[7] = Some(number(flag, &next()?)?),
            "--mfi-port" => self.fixed_ports[8] = Some(number(flag, &next()?)?),
            "--usb-gadget-port" => self.fixed_ports[9] = Some(number(flag, &next()?)?),
            "--ssh-port" => self.ssh_port = Some(number(flag, &next()?)?),
            "--ssh-lan" => self.ssh_lan = true,
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn push_daemon(&mut self, flag: &str, guest_path: &str, host_path: &str) -> Result<(), String> {
        let file = GuestFile::from_host(guest_path, host_path, 0o755)
            .map_err(|err| format!("{flag} {host_path}: {err}"))?;
        self.payload.push(file);
        Ok(())
    }

    /// Finalises the parsed flags into `(MachineConfig, QemuBackend)` requiring `--nand` (used by
    /// `nac-boot`).
    pub fn into_config(mut self) -> Result<(MachineConfig, QemuBackend), String> {
        let Some(nand) = self.nand.take() else {
            return Err("--nand is required".into());
        };
        let run_dir = self
            .run_dir
            .take()
            .or_else(|| nand.parent().map(PathBuf::from))
            .unwrap_or_else(|| PathBuf::from("."));
        self.finish(nand, run_dir)
    }

    /// Finalises the parsed flags into `(MachineConfig, QemuBackend)` without requiring `--nand`
    /// (used by tools such as `nac-check` that relocate `nand`, `emmc`, `device_key` and `run_dir`
    /// into a fresh temporary machine directory before calling [`crate::Machine::start`]).
    pub fn into_config_unplaced(self) -> Result<(MachineConfig, QemuBackend), String> {
        self.finish(PathBuf::new(), PathBuf::new())
    }

    fn finish(
        self,
        nand: PathBuf,
        run_dir: PathBuf,
    ) -> Result<(MachineConfig, QemuBackend), String> {
        let missing: Vec<&str> = [
            ("--kernel", self.kernel.is_none()),
            ("--init", self.init.is_none()),
            ("--qemu-arm", self.qemu_arm.is_none()),
            ("--rootfs", self.rootfs.is_none()),
            ("--tsw", self.tsw.is_none()),
            ("--update-system", self.update_system.is_none()),
            ("--medium", self.medium.is_none()),
            ("--resources", self.resources.is_none()),
        ]
        .into_iter()
        .filter_map(|(flag, is_missing)| is_missing.then_some(flag))
        .collect();
        if !missing.is_empty() {
            let verb = if missing.len() == 1 { "is" } else { "are" };
            return Err(format!("{} {verb} required", missing.join(", ")));
        }
        let kernel = self.kernel.expect("checked above");
        let init = self.init.expect("checked above");
        let qemu_arm = self.qemu_arm.expect("checked above");
        let rootfs = self.rootfs.expect("checked above");
        let update = Update {
            test_software: self.tsw.expect("checked above"),
            system: self.update_system.expect("checked above"),
            medium: self.medium.expect("checked above"),
            resources: self.resources.expect("checked above"),
        };
        let mut config = MachineConfig::new(kernel, init, qemu_arm, rootfs, nand, update, run_dir);
        config.payload = self.payload;
        config.share = self.share;
        config.atb = self.atb.unwrap_or(config.atb);
        config.usb_otg = self.usb_otg;
        config.boot_mode = self.boot_mode;
        config.run_reason = self.run_reason.unwrap_or(config.run_reason);
        config.device_key = self.device_key.unwrap_or(config.device_key);
        config.vuc = self.vuc;
        config.sound = self.sound.unwrap_or(config.sound);
        config.gpu = self.gpu.unwrap_or(config.gpu);
        if let Some(image) = self.emmc_image {
            config.emmc = Emmc::new(image);
        }
        config.emmc.maps = self.maps;
        config.cpus = self.cpus.unwrap_or(config.cpus);
        config.memory_mib = self.memory.unwrap_or(config.memory_mib);
        if self.fixed_ports.iter().any(Option::is_some) {
            let free = Ports::free().map_err(|err| format!("finding free ports: {err}"))?;
            let [shell, qmp, vnc, serial, vuc, touch, position, radio, mfi, usb_gadget] =
                self.fixed_ports;
            config.ports = Some(Ports {
                shell: shell.unwrap_or(free.shell),
                qmp: qmp.unwrap_or(free.qmp),
                vnc: vnc.unwrap_or(free.vnc),
                serial: serial.unwrap_or(free.serial),
                vuc: vuc.unwrap_or(free.vuc),
                touch: touch.unwrap_or(free.touch),
                position: position.unwrap_or(free.position),
                radio: radio.unwrap_or(free.radio),
                mfi: mfi.unwrap_or(free.mfi),
                usb_gadget: usb_gadget.unwrap_or(free.usb_gadget),
            });
        }
        if self.ssh_port.is_some() || self.ssh_lan {
            let port = match self.ssh_port {
                Some(port) => port,
                None => TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
                    .and_then(|listener| listener.local_addr())
                    .map(|addr| addr.port())
                    .map_err(|err| format!("finding a free SSH port: {err}"))?,
            };
            let bind = if self.ssh_lan { Ipv4Addr::UNSPECIFIED } else { Ipv4Addr::LOCALHOST };
            config.ssh_forward = Some(SocketAddr::V4(SocketAddrV4::new(bind, port)));
        }
        let backend = self.backend.unwrap_or_else(|| QemuBackend::new(QEMU_PROGRAM));
        Ok((config, backend))
    }
}

/// Parses the value of a flag for a part the machine has or doesn't have.
fn presence(flag: &str, value: &str) -> Result<bool, String> {
    match value {
        "present" => Ok(true),
        "absent" => Ok(false),
        _ => Err(format!("{flag} {value}: present or absent")),
    }
}

/// Parses a flag's numeric value.
fn number<T: std::str::FromStr>(flag: &str, value: &str) -> Result<T, String> {
    value.parse().map_err(|_| format!("{flag} {value}: not a valid number"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_args() -> Vec<String> {
        [
            "--kernel",
            "bzImage",
            "--init",
            "nac-init",
            "--qemu-arm",
            "qemu-arm",
            "--rootfs",
            "rootfs.fsn",
            "--tsw",
            "tsw.fsn",
            "--update-system",
            "update-system.tar",
            "--medium",
            "medium.img",
            "--resources",
            "rct.tar.gz",
        ]
        .map(str::to_owned)
        .to_vec()
    }

    #[test]
    fn parses_shared_machine_flags_and_leaves_unknown_flags_for_the_caller() {
        let mut flags = MachineFlags::default();
        let mut args = base_args();
        args.extend(
            [
                "--watchdog",
                "log",
                "--atb",
                "absent",
                "--boot-mode",
                "update",
                "--run-reason",
                "restart-user",
                "--sound",
                "host",
                "--gpu",
                "software",
                "--qemu-arm",
                "/opt/qemu-arm",
                "--qemu",
                "/opt/qemu-system-x86_64",
                "--cpus",
                "6",
                "--memory",
                "1024",
                "--ssh-port",
                "2222",
                "--ssh-lan",
                "--custom",
            ]
            .map(str::to_owned),
        );
        let mut iter = args.into_iter();
        let mut extras = Vec::new();
        while let Some(flag) = iter.next() {
            if !flags.take(&flag, &mut iter).unwrap() {
                extras.push(flag);
            }
        }
        assert_eq!(extras, ["--custom"]);
        let (config, backend) = flags.into_config_unplaced().unwrap();
        assert_eq!(config.vuc.watchdog, Watchdog::Log);
        assert!(!config.atb);
        assert_eq!(config.boot_mode, Some(BootMode::Update));
        assert_eq!(config.run_reason, RunReason::RestartUser);
        assert_eq!(config.sound, Sound::Host);
        assert_eq!(config.gpu, Gpu::Software);
        assert_eq!(config.qemu_arm, PathBuf::from("/opt/qemu-arm"));
        assert_eq!(config.cpus, 6);
        assert_eq!(config.memory_mib, 1024);
        assert_eq!(
            config.ssh_forward,
            Some(SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 2222)))
        );
        assert_eq!(backend, QemuBackend::new("/opt/qemu-system-x86_64"));
    }

    #[test]
    fn defaults_to_the_hosts_qemu() {
        let mut flags = MachineFlags::default();
        let mut iter = base_args().into_iter();
        while let Some(flag) = iter.next() {
            assert!(flags.take(&flag, &mut iter).unwrap());
        }
        let (config, backend) = flags.into_config_unplaced().unwrap();
        assert_eq!(config.memory_mib, crate::DEFAULT_MEMORY_MIB);
        assert_eq!(config.ssh_forward, None);
        assert!(SHARED_FLAGS_HELP.contains(&format!("default {}", crate::DEFAULT_MEMORY_MIB)));
        assert_eq!(backend, QemuBackend::new(QEMU_PROGRAM));
        assert!(SHARED_FLAGS_HELP.contains(QEMU_PROGRAM));
    }

    #[test]
    fn requires_qemu_arm() {
        let mut flags = MachineFlags::default();
        let mut args = base_args();
        let pos = args.iter().position(|arg| arg == "--qemu-arm").unwrap();
        args.drain(pos..pos + 2);
        let mut iter = args.into_iter();
        while let Some(flag) = iter.next() {
            assert!(flags.take(&flag, &mut iter).unwrap());
        }
        let err = flags.into_config_unplaced().unwrap_err();
        assert_eq!(err, "--qemu-arm is required");
    }

    #[test]
    fn requires_nand_for_nac_boot_and_rejects_bad_flag_values() {
        let mut flags = MachineFlags::default();
        let mut iter = base_args().into_iter();
        while let Some(flag) = iter.next() {
            assert!(flags.take(&flag, &mut iter).unwrap());
        }
        let err = flags.into_config().unwrap_err();
        assert_eq!(err, "--nand is required");

        let mut bad = MachineFlags::default();
        assert!(bad.take("--watchdog", &mut ["ignore".to_owned()].into_iter()).is_err());
        assert!(bad.take("--atb", &mut ["maybe".to_owned()].into_iter()).is_err());
        assert!(bad.take("--gpu", &mut ["vulkan".to_owned()].into_iter()).is_err());
        assert!(bad.take("--cpus", &mut ["abc".to_owned()].into_iter()).is_err());
    }
}
