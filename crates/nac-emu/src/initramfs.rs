//! The machine's initramfs: `nac-init` as `/init`, the static `qemu-arm` interpreter at
//! `/qemu-arm`, and the payload of guest files `nac-init` installs into the firmware's root
//! filesystem at every boot.

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::Path;

use nac_image::boot::{
    DIRANA_DAEMON_PATH, GNSS_DAEMON_PATH, LVDS_DAEMON_PATH, PAYLOAD_DIR, VUC_CONFIG_PATH,
    VUC_DAEMON_PATH,
};
use nac_image::emulation::usb::{OTG_LINK, OTG_UDEV_RULE};

use crate::{Context, Error, MachineConfig, bootloader, cpio};

/// A file for the guest's root filesystem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestFile {
    /// Absolute path in the guest, e.g. `/usr/lib/libwlxs-sw-output.so`.
    pub path: String,
    pub contents: Vec<u8>,
    /// Permission bits.
    pub mode: u32,
}

impl GuestFile {
    pub fn new(path: impl Into<String>, contents: impl Into<Vec<u8>>, mode: u32) -> Self {
        Self { path: path.into(), contents: contents.into(), mode }
    }

    /// A file read from the host.
    pub fn from_host(
        path: impl Into<String>,
        host: impl AsRef<Path>,
        mode: u32,
    ) -> io::Result<Self> {
        Ok(Self::new(path, std::fs::read(host)?, mode))
    }

    /// The path's components below `/`, if it is a plain absolute path.
    fn components(&self) -> io::Result<Vec<&str>> {
        let relative = self.path.strip_prefix('/').unwrap_or_default();
        let parts: Vec<&str> = relative.split('/').collect();
        if parts.iter().any(|p| matches!(*p, "" | "." | "..")) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{:?} is not a plain absolute guest path", self.path),
            ));
        }
        Ok(parts)
    }
}

/// Write the payload for this boot after the bootloader has chosen its system.
pub(crate) fn write(config: &MachineConfig, choice: &bootloader::Choice) -> Result<(), Error> {
    let init = fs::read(&config.init).context(|| format!("reading {}", config.init.display()))?;
    let qemu_arm =
        fs::read(&config.qemu_arm).context(|| format!("reading {}", config.qemu_arm.display()))?;
    let payload = payload(config, choice.firmware_installed);
    let initramfs =
        build(&init, &qemu_arm, &payload).map_err(|err| Error::Config(err.to_string()))?;
    let initramfs_path = config.initramfs_path();
    fs::write(&initramfs_path, initramfs)
        .context(|| format!("writing {}", initramfs_path.display()))
}

/// The guest files of this boot: the configured ones, and those that carry the machine's settings.
fn payload(config: &MachineConfig, firmware_installed: bool) -> Vec<GuestFile> {
    let mut payload = config.payload.clone();
    if firmware_installed {
        payload.push(GuestFile::new(
            nac_image::emulation::update_system::FIRMWARE_INSTALLED,
            [],
            0o644,
        ));
    }
    if config.usb_otg {
        payload.push(GuestFile::new(OTG_UDEV_RULE, OTG_LINK, 0o644));
    }
    payload.push(GuestFile::new(VUC_CONFIG_PATH, config.vuc.text().into_bytes(), 0o644));
    payload
}

/// Collects guest payload files from a runtime folder: everything under `runtime_dir/payload/`
/// (mapped to `/<relative>`) plus any present guest daemons (`nac-vucd`, `nac-lvdsd`, `nac-gnssd`,
/// `nac-diranad`), all installed with mode `0755`.
pub fn collect_runtime_payload(runtime_dir: &Path) -> io::Result<Vec<GuestFile>> {
    let mut files = Vec::new();
    let root = runtime_dir.join("payload");
    if root.is_dir() {
        collect_dir(&root, &root, &mut files)?;
    }
    for (daemon, guest) in [
        ("nac-vucd", VUC_DAEMON_PATH),
        ("nac-lvdsd", LVDS_DAEMON_PATH),
        ("nac-gnssd", GNSS_DAEMON_PATH),
        ("nac-diranad", DIRANA_DAEMON_PATH),
    ] {
        let host = runtime_dir.join(daemon);
        if host.is_file() {
            files.push(GuestFile::from_host(guest, &host, 0o755)?);
        }
    }
    Ok(files)
}

fn collect_dir(root: &Path, dir: &Path, files: &mut Vec<GuestFile>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            collect_dir(root, &path, files)?;
        } else {
            let relative = path.strip_prefix(root).expect("below the payload root");
            let guest: Vec<_> =
                relative.components().map(|c| c.as_os_str().to_string_lossy()).collect();
            files.push(GuestFile::from_host(format!("/{}", guest.join("/")), &path, 0o755)?);
        }
    }
    Ok(())
}

/// Builds the initramfs image (an uncompressed newc cpio archive), embedding `init` at `/init`,
/// the static user-mode interpreter `qemu_arm` at `/qemu-arm` (registered with `binfmt_misc` by
/// `nac-init` before `switch_root`), and `payload` under `/payload`.
pub fn build(init: &[u8], qemu_arm: &[u8], payload: &[GuestFile]) -> io::Result<Vec<u8>> {
    let mut cpio = cpio::Writer::new();
    // The kernel opens /dev/console as init's stdin, stdout and stderr before running it.
    cpio.dir("dev", 0o755)
        .char_device("dev/console", 0o600, 5, 1)
        .file("init", 0o755, init)
        .file("qemu-arm", 0o755, qemu_arm);

    let mut dirs = BTreeSet::new();
    let mut files = Vec::new();
    for file in payload {
        let parts = file.components()?;
        for depth in 0..parts.len() {
            dirs.insert([PAYLOAD_DIR].iter().chain(&parts[..depth]).copied().collect::<Vec<_>>());
        }
        files.push((format!("{PAYLOAD_DIR}/{}", parts.join("/")), file));
    }
    // Vectors of components sort parents first.
    for dir in dirs {
        cpio.dir(&dir.join("/"), 0o755);
    }
    for (name, file) in files {
        cpio.file(&name, file.mode, &file.contents);
    }
    Ok(cpio.finish())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_otg_port_is_installed_only_where_the_machine_has_it() {
        let mut config = crate::machine::tests::config();
        let has_port = |config: &MachineConfig| {
            payload(config, false).iter().any(|file| file.path == OTG_UDEV_RULE)
        };
        assert!(!has_port(&config), "it is off by default");
        config.usb_otg = true;
        assert!(has_port(&config));
    }

    /// Names in archive order, from the raw bytes (the cpio tests check the format itself).
    fn names(archive: &[u8]) -> Vec<String> {
        let text = String::from_utf8_lossy(archive);
        text.split("070701")
            .skip(1)
            .map(|entry| entry[104..].split('\0').next().unwrap().to_owned())
            .collect()
    }

    #[test]
    fn carries_init_qemu_arm_console_and_payload_with_parents() {
        let payload = [
            GuestFile::new("/usr/lib/libplugin.so", b"so".to_vec(), 0o755),
            GuestFile::new("/usr/lib/other.so", b"so".to_vec(), 0o644),
            GuestFile::new("/etc/x.conf", b"x".to_vec(), 0o644),
        ];
        let names = names(&build(b"elf", b"qemu", &payload).unwrap());
        assert_eq!(
            names,
            [
                "dev",
                "dev/console",
                "init",
                "qemu-arm",
                "payload",
                "payload/etc",
                "payload/usr",
                "payload/usr/lib",
                "payload/usr/lib/libplugin.so",
                "payload/usr/lib/other.so",
                "payload/etc/x.conf",
                "TRAILER!!!",
            ]
        );
    }

    #[test]
    fn rejects_paths_that_are_not_plain_and_absolute() {
        for path in ["usr/lib/x", "/usr/../etc/x", "/usr//x", "/"] {
            let file = GuestFile::new(path, Vec::new(), 0o644);
            assert!(build(b"", b"qemu", &[file]).is_err(), "{path}");
        }
    }
}
