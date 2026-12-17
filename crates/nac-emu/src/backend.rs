//! Where QEMU runs: natively on the host, or inside WSL on Windows.

use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// How to run `qemu-system-arm`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QemuBackend {
    /// A QEMU executable on this host.
    Native { qemu_path: PathBuf },
    /// `qemu-system-arm` inside a WSL distribution (Windows only). Host paths are translated
    /// with `wslpath`; WSL forwards the machine's loopback ports to the host.
    Wsl { distro: String },
}

impl QemuBackend {
    /// The command that runs QEMU with `args`.
    pub fn command(&self, args: &[String]) -> Command {
        match self {
            Self::Native { qemu_path } => {
                let mut command = Command::new(qemu_path);
                command.args(args);
                command
            }
            Self::Wsl { distro } => {
                let mut command = Command::new("wsl");
                command.args(["-d", distro, "--exec", "qemu-system-arm"]).args(args);
                command
            }
        }
    }

    /// A host path as the QEMU process sees it.
    pub fn qemu_path(&self, path: &Path) -> io::Result<String> {
        let absolute = std::path::absolute(path)?;
        match self {
            Self::Native { .. } => Ok(absolute.to_string_lossy().into_owned()),
            Self::Wsl { distro } => {
                let output = Command::new("wsl")
                    .args(["-d", distro, "--exec", "wslpath", "-u"])
                    .arg(&absolute)
                    .stderr(Stdio::inherit())
                    .output()?;
                let translated = String::from_utf8_lossy(&output.stdout).trim().to_owned();
                if !output.status.success() || translated.is_empty() {
                    return Err(io::Error::other(format!(
                        "wslpath could not translate {}",
                        absolute.display()
                    )));
                }
                Ok(translated)
            }
        }
    }

    /// Kills process `pid` (as this backend numbers processes: inside the distribution for
    /// WSL) if it runs a QEMU, and returns whether it did. A process of another program that
    /// has since been given the number is left alone.
    pub(crate) fn kill_qemu(&self, pid: u32) -> io::Result<bool> {
        let Self::Wsl { distro } = self else {
            return crate::os::kill_qemu(pid);
        };
        let wsl = |args: &[&str]| {
            Command::new("wsl")
                .args(["-d", distro, "--exec"])
                .args(args)
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .output()
        };
        // `comm` holds the executable's name, cut to 15 characters: `qemu-system-arm`.
        let comm = wsl(&["cat", &format!("/proc/{pid}/comm")])?;
        if !comm.status.success()
            || !String::from_utf8_lossy(&comm.stdout).starts_with("qemu-system")
        {
            return Ok(false);
        }
        Ok(wsl(&["kill", "-KILL", &pid.to_string()])?.status.success())
    }

    /// Whether this QEMU has a device, e.g. `virtio-9p-pci` (not every build has 9p).
    pub fn has_device(&self, device: &str) -> io::Result<bool> {
        let mut child = self
            .command(&["-device".into(), "help".into()])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let mut stdout = child.stdout.take().expect("piped");
        // Read on a thread, so a QEMU that never finishes can't block the caller.
        let reader = std::thread::spawn(move || {
            let mut listing = String::new();
            io::Read::read_to_string(&mut stdout, &mut listing).map(|_| listing)
        });
        let deadline = Instant::now() + Duration::from_secs(20);
        while child.try_wait()?.is_none() {
            if Instant::now() > deadline {
                let _ = child.kill();
                let _ = child.wait();
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "QEMU didn't list its devices",
                ));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let listing = reader.join().expect("reader thread")?;
        Ok(listing.lines().any(|line| line.starts_with(&format!("name \"{device}\""))))
    }
}
