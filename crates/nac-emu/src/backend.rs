//! Where QEMU runs: natively on the host, or inside WSL on Windows.

use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::os;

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
                let mut command = os::background_command(qemu_path);
                command.args(args);
                command
            }
            Self::Wsl { distro } => {
                let mut command = os::background_command("wsl");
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
                let output = os::background_command("wsl")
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

    /// Kills the QEMU that wrote `pid_file` if it still runs, and returns whether it did. Its
    /// process id is as this backend numbers processes: inside the distribution for WSL. A
    /// process of another program that has since been given the number is left alone.
    pub(crate) fn kill_qemu(&self, pid_file: &os::PidFile) -> io::Result<bool> {
        match self {
            Self::Native { .. } => os::kill_qemu(pid_file),
            Self::Wsl { distro } => {
                let pid = pid_file.pid.to_string();
                // The pid and path are the script's arguments, so nothing needs quoting.
                let args = ["sh", "-c", KILL_QEMU_SCRIPT, "sh", &pid, &pid_file.path];
                match wsl(distro, &args)?.status.code() {
                    Some(0) => Ok(true),
                    Some(1) => Ok(false),
                    _ => Err(io::Error::other(format!("killing QEMU (pid {pid}) in WSL failed"))),
                }
            }
        }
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

/// Kills process `$1` if it is the QEMU that wrote pid file `$2`: its program is a
/// `qemu-system*` and its command line has `-pidfile $2` (as [`os::writes_pid_file`] checks on
/// Linux). Checking and killing in one go leaves the number no time to change hands. Exits 0
/// when killed, 1 when there is no such QEMU, 2 when the kill failed. One line, as it passes
/// through `wsl.exe`'s command line.
const KILL_QEMU_SCRIPT: &str = "\
    tr '\\0' '\\n' < \"/proc/$1/cmdline\" | { \
        IFS= read -r program || exit 1; \
        case ${program##*/} in qemu-system*) ;; *) exit 1 ;; esac; \
        option=; \
        while IFS= read -r arg; do \
            if [ \"$option\" = -pidfile ] && [ \"$arg\" = \"$2\" ]; then \
                kill -KILL \"$1\" && exit 0; \
                exit 2; \
            fi; \
            option=$arg; \
        done; \
        exit 1; \
    }";

/// Runs a command in WSL distribution `distro`, for its output.
fn wsl(distro: &str, args: &[&str]) -> io::Result<std::process::Output> {
    os::background_command("wsl")
        .args(["-d", distro, "--exec"])
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
}
