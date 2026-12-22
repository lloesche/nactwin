//! How QEMU is invoked natively on the host.

use std::fs::File;
use std::io;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use crate::os;

/// The host's QEMU executable, by default [`QEMU_PROGRAM`](crate::QEMU_PROGRAM) from `PATH`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QemuBackend {
    pub qemu_path: PathBuf,
}

impl QemuBackend {
    /// Targets the QEMU executable at `qemu_path`.
    pub fn new(qemu_path: impl Into<PathBuf>) -> Self {
        Self { qemu_path: qemu_path.into() }
    }

    /// The command that runs QEMU with `args`.
    pub fn command(&self, args: &[String]) -> Command {
        let mut command = os::background_command(&self.qemu_path);
        command.args(args);
        command
    }

    /// Runs QEMU with `args`, tied to this process, its output going to `log`.
    pub(crate) fn run(&self, args: &[String], log: &File) -> io::Result<(Child, os::KillOnExit)> {
        let mut child = self
            .command(args)
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log.try_clone()?)
            .spawn()?;
        let kill_on_exit = os::KillOnExit::new(&child).inspect_err(|_| {
            let _ = child.kill();
            let _ = child.wait();
        })?;
        Ok((child, kill_on_exit))
    }

    /// Whether this QEMU has a device, e.g. `virtio-9p-pci` (not every build has 9p).
    pub fn has_device(&self, device: &str) -> io::Result<bool> {
        const MAX_DEVICE_HELP_BYTES: u64 = 1024 * 1024;
        let listing = self.probe_stdout(
            &["-device", "help"],
            MAX_DEVICE_HELP_BYTES,
            Duration::from_secs(20),
            "QEMU didn't list its devices",
        )?;
        Ok(listing.lines().any(|line| line.starts_with(&format!("name \"{device}\""))))
    }

    /// Runs a short-lived QEMU query command (`args`), returning its stdout (lossily decoded and
    /// capped at `max_bytes`) within `timeout`. Ensures the child is reaped and the reader thread
    /// is joined on every exit path.
    pub(crate) fn probe_stdout(
        &self,
        args: &[&str],
        max_bytes: u64,
        timeout: Duration,
        timeout_message: &str,
    ) -> io::Result<String> {
        struct ReapGuard {
            child: std::process::Child,
            reaped: bool,
        }
        impl Drop for ReapGuard {
            fn drop(&mut self) {
                if !self.reaped {
                    let _ = self.child.kill();
                    let _ = self.child.wait();
                }
            }
        }

        let owned: Vec<String> = args.iter().map(|&arg| arg.to_owned()).collect();
        let mut child = self
            .command(&owned)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let stdout = child.stdout.take().expect("piped");
        let mut guard = ReapGuard { child, reaped: false };
        // Read on a thread with a byte cap so a hanging or noisy binary cannot block or OOM us.
        let reader = std::thread::spawn(move || {
            let mut bytes = Vec::new();
            io::Read::read_to_end(&mut io::Read::take(stdout, max_bytes), &mut bytes)
                .map(|_| String::from_utf8_lossy(&bytes).into_owned())
        });
        let deadline = Instant::now() + timeout;
        let wait_result = loop {
            match guard.child.try_wait() {
                Ok(Some(status)) => {
                    guard.reaped = true;
                    break Ok(status);
                }
                Ok(None) => {}
                Err(err) => break Err(err),
            }
            if Instant::now() > deadline {
                break Err(io::Error::new(io::ErrorKind::TimedOut, timeout_message));
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        // Reap before joining the reader so the pipe closes even on error or timeout.
        drop(guard);
        let listing = reader.join().map_err(|_| io::Error::other("QEMU probe reader panicked"))?;
        let status = wait_result?;
        let listing = listing?;
        if !status.success() {
            return Err(io::Error::other(format!("QEMU {} failed ({status})", args.join(" "))));
        }
        Ok(listing)
    }
}
