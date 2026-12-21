//! Host PC microphone enable and live capture status for the guest sound driver (`nac-audio`).
//!
//! The emulated microphone (`hw:soundsoundgener,1`) is gated in `emu/kernel/nac-audio.patch` via
//! the `/dev/nac_mic` misc device:
//! - writing `1` / `0` to `/sys/class/misc/nac_mic/enabled` enables or disables forwarding the
//!   host's microphone while the guest captures (`0` feeds silence and never opens the host mic);
//! - reading `/dev/nac_mic` blocks until the capture state changes and yields `b'1'` while the
//!   host microphone is open or `b'0'` when closed.

use std::fs::{self, File};
use std::io::{self, Read};
use std::thread;

use guest_daemon::log;

/// Sysfs attribute controlling whether `hw:soundsoundgener,1` forwards the host microphone.
const ENABLED: &str = "/sys/class/misc/nac_mic/enabled";
/// Misc device whose reads block until host microphone capture state changes (`'1'` or `'0'`).
const DEVICE: &str = "/dev/nac_mic";

/// Enables or disables host PC microphone capture in `nac-audio`.
pub fn set_enabled(enabled: bool) -> io::Result<()> {
    fs::write(ENABLED, if enabled { "1" } else { "0" })
}

/// Watches `/dev/nac_mic` on a background thread and reports capture-state changes to `on_change`.
pub fn watch(on_change: impl Fn(bool) + Send + 'static) -> io::Result<()> {
    let mut file = File::open(DEVICE)?;
    thread::Builder::new().name("mic".to_owned()).spawn(move || {
        let mut buf = [0u8; 1];
        loop {
            match file.read(&mut buf) {
                Ok(0) => break,
                Ok(_) => on_change(buf[0] == b'1'),
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => {
                    log!("watching {DEVICE}: {err}");
                    break;
                }
            }
        }
    })?;
    Ok(())
}
