//! nactwin's desktop app: a virtual cockpit around the emulated Continental NAC head unit.
//!
//! - [`firmware`]: recognising dropped files and preparing a boot image (seam to `nac-firmware`).
//! - [`installed`]: what a machine has installed, and what its next boot does.
//! - [`machine`]: starting and watching the emulator (seam to `nac-emu`).
//! - [`bsi`]: simulated vehicle body controller (ignition, doors, lock, power save, bus sleep).
//! - [`car`]: the car around a running machine: its place and its radio's surroundings.
//! - [`carplay`]: the user's own key and certificate for the unit's Apple authentication chip.
//! - [`session`]: the way from dropped files to a running head unit.
//! - [`route`]: driving the simulated car along a recorded route.
//! - [`net`]: connections to the emulator's servers that keep themselves up.
//! - [`os`]: host operating system calls (console attachment, opening folders).
//! - [`vnc`]: the viewer for the emulator's display (both head-unit outputs).
//! - [`vuc`]: the live host session on the VUC link (controls, cluster state, watchdog).
//! - [`console`]: the terminal on the head unit's serial console, shown on the cockpit's laptop.
//! - [`dashboard`]: the cockpit, drawn from its artwork: cluster, console with touchscreen,
//!   steering wheel, and a laptop on the serial console.
//! - [`events`]: typed input from every control.
//! - [`logging`]: persistent per-run app logs in the data folder, teed with stderr.
//! - [`settings`]: the user's settings file (`settings.json`), edited by the sidebar and saved
//!   atomically.
//! - [`activity`]: the emulated devices' activity, as lights in the status bar.
//! - [`usb`]: passing physical host USB devices through to the running machine.
//! - [`ssh`]: runtime SSH port forwarding to the rooted head unit over QMP.
//! - [`app`]: the window that ties them together.

pub mod activity;
pub mod app;
pub mod bsi;
pub mod car;
pub mod carplay;
pub mod cli;
pub mod console;
pub mod dashboard;
pub(crate) mod display;
pub mod events;
pub mod firmware;
pub(crate) mod fsutil;
mod http;
mod hvac;
pub mod installed;
mod location;
pub mod logging;
pub mod machine;
pub mod net;
pub mod os;
pub mod route;
pub mod screenshot;
pub mod session;
pub mod settings;
pub(crate) mod sidebar;
pub mod ssh;
pub(crate) mod ui;
pub mod usb;
pub mod vnc;
pub mod vuc;
mod weather;

// Only enables features (see Cargo.toml).
#[cfg(target_os = "linux")]
use winit as _;

/// An error and its causes on one line, `error: cause: cause`, for the user.
pub(crate) fn error_chain(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}

#[cfg(test)]
mod tests {
    #[test]
    fn errors_are_described_with_their_causes() {
        let error = crate::firmware::FirmwareError::Io {
            path: "fw.tar".into(),
            source: std::io::Error::new(std::io::ErrorKind::NotFound, "no such file"),
        };
        assert_eq!(super::error_chain(&error), "fw.tar: no such file");
    }
}
