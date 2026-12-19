//! What a start's guest said on its system console that the host acts on, read from the console
//! log as it grows: the system `nac-init` announces, the update system's and the factory
//! loader's success or failure, and how the kernel ended, a restart or a power-off.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::PathBuf;

use nac_image::update::{COMPLETE, FAILED, System};

/// The kernel's last line when the guest restarts, and when it powers off.
const KERNEL_RESTART: &str = "reboot: Restarting system";
const KERNEL_POWER_OFF: &str = "reboot: Power down";

/// How a start's kernel ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ending {
    Restart,
    PowerOff,
}

/// What a start's console said so far.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Said {
    /// The system `nac-init` announced.
    pub system: Option<System>,
    /// The update system completed the update's steps ([`COMPLETE`]).
    pub update_complete: bool,
    /// What failed during the update, from the script or its systemd unit.
    pub update_failed: Option<String>,
    /// `ups-loader` ran the factory's script ([`nac_factory::SUCCESS`]).
    pub factory_succeeded: bool,
    /// A command of the factory's script failed ([`nac_factory::FAILED`]).
    pub factory_failed: bool,
    /// Whether nac-vucd announced a watchdog reset on the console.
    pub vuc_reset: bool,
    /// The kernel's last words.
    pub ending: Option<Ending>,
}

impl Said {
    fn take(&mut self, line: &str) {
        if let Some(system) = System::announced(line) {
            self.system = Some(system);
        }
        self.update_complete |= line.contains(COMPLETE);
        let kernel = kernel_message(line);
        if let Some((_, what)) = line.split_once(FAILED) {
            self.update_failed = Some(what.trim_end().to_owned());
        } else if self.update_failed.is_none()
            && kernel == Some("systemd[1]: Unit nac-emu-update.service entered failed state.")
        {
            // Kernel output on the same UART can interrupt the script's failure marker.
            self.update_failed = Some("nac-emu-update.service failed (see the console)".into());
        }
        self.factory_succeeded |= line.contains(nac_factory::SUCCESS);
        self.factory_failed |= line.contains(nac_factory::FAILED);
        self.vuc_reset |= announces_vuc_reset(kernel.unwrap_or(line));
        if line.contains(KERNEL_RESTART) {
            self.ending = Some(Ending::Restart);
        } else if line.contains(KERNEL_POWER_OFF) {
            self.ending = Some(Ending::PowerOff);
        }
    }
}

fn kernel_message(line: &str) -> Option<&str> {
    let (stamp, text) = line.strip_prefix('[')?.split_once("] ")?;
    let (seconds, fraction) = stamp.trim_start().split_once('.')?;
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    (digits(seconds) && digits(fraction)).then_some(text.trim_end())
}

fn announces_vuc_reset(message: &str) -> bool {
    message.starts_with("nac-vucd: ") && message.trim_end().ends_with(": resetting the SoC")
}

/// Follows one start's console log (QEMU writes it afresh at every start).
#[derive(Debug)]
pub struct ConsoleWatch {
    log: PathBuf,
    /// How far the log has been read.
    offset: u64,
    /// The last line, while it isn't complete.
    partial: Vec<u8>,
    said: Said,
}

impl ConsoleWatch {
    pub fn new(log: impl Into<PathBuf>) -> Self {
        Self { log: log.into(), offset: 0, partial: Vec::new(), said: Said::default() }
    }

    /// What the console said, after reading what the log gained since the last call. A log
    /// that doesn't exist yet has said nothing.
    pub fn said(&mut self) -> io::Result<Said> {
        let mut log = match File::open(&self.log) {
            Ok(log) => log,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(self.said.clone()),
            Err(err) => return Err(err),
        };
        let len = log.metadata()?.len();
        log.seek(SeekFrom::Start(self.offset))?;
        let mut added = Vec::new();
        log.take(len.saturating_sub(self.offset)).read_to_end(&mut added)?;
        self.offset += added.len() as u64;
        self.partial.extend(added);
        let complete = self.partial.iter().rposition(|&byte| byte == b'\n').map_or(0, |at| at + 1);
        for line in self.partial[..complete].split(|&byte| byte == b'\n') {
            self.said.take(&String::from_utf8_lossy(line));
        }
        self.partial.drain(..complete);
        Ok(self.said.clone())
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use nac_image::update::ANNOUNCEMENT;

    use super::*;

    #[test]
    fn a_kernel_message_can_split_the_update_failure_marker() {
        let mut said = Said::default();
        said.take("update[7]: nac-emu: the updat[  22.50] systemd[1]: process exited");
        said.take("e failed: remove example");
        said.take("[  22.51] systemd[1]: Unit other.service entered failed state.");
        said.take("other[7]: systemd[1]: Unit nac-emu-update.service entered failed state.");
        assert_eq!(said.update_failed, None);

        let failure = "[  22.52] systemd[1]: Unit nac-emu-update.service entered failed state.\r";
        said.take(failure);
        assert_eq!(
            said.update_failed.as_deref(),
            Some("nac-emu-update.service failed (see the console)")
        );

        said.take(&format!("{FAILED}remove example"));
        said.take(failure);
        assert_eq!(said.update_failed.as_deref(), Some("remove example"));
    }

    #[test]
    fn only_a_reset_announcement_confirms_a_vuc_reset() {
        let mut said = Said::default();
        said.take("conti-wdog-proxy: keepalive missed: the lifesign stops");
        said.take("nac-vucd: timeout: the VUC would reset the SoC now");
        said.take("another device: resetting the SoC");
        said.take("other: nac-vucd: timeout: resetting the SoC");
        said.take("other[7] nac-vucd: timeout: resetting the SoC");
        said.take("[other] nac-vucd: timeout: resetting the SoC");
        said.take("[ 42.x] nac-vucd: timeout: resetting the SoC");
        assert!(!said.vuc_reset);

        assert!(announces_vuc_reset("nac-vucd: timeout: resetting the SoC"));
        said.take("[ 42.0] nac-vucd: timeout: resetting the SoC\r");
        said.take(KERNEL_RESTART);
        assert!(said.vuc_reset);
    }

    #[test]
    fn follows_the_log_line_by_line() {
        let dir = std::env::temp_dir().join(format!("nac-emu-console-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("serial.log");
        let mut watch = ConsoleWatch::new(&path);
        assert_eq!(watch.said().unwrap(), Said::default(), "no log yet");

        let mut log = File::create(&path).unwrap();
        write!(log, "[ 1.0] kernel\r\n{ANNOUNCEMENT}{}", System::Update.name()).unwrap();
        assert_eq!(watch.said().unwrap().system, None, "the line isn't complete");
        write!(log, "\r\n{COMPLETE}\r\n[ 9.0] {KERNEL_RESTART}\r\n").unwrap();
        let said = watch.said().unwrap();
        assert_eq!(said.system, Some(System::Update));
        assert!(said.update_complete && !said.factory_succeeded);
        assert_eq!(said.ending, Some(Ending::Restart));
        write!(log, "{}\r\n[ 12.0] {KERNEL_POWER_OFF}\r\n", nac_factory::SUCCESS).unwrap();
        let said = watch.said().unwrap();
        assert!(said.factory_succeeded && !said.factory_failed);
        assert_eq!(said.ending, Some(Ending::PowerOff));
        write!(log, "{FAILED}unpack /mnt/mmc_ovip x.tar.gz\r\n{}\r\n", nac_factory::FAILED)
            .unwrap();
        let said = watch.said().unwrap();
        assert_eq!(said.update_failed.as_deref(), Some("unpack /mnt/mmc_ovip x.tar.gz"));
        assert!(said.factory_failed);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
