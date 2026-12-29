//! Physical USB device passthrough from the host to the emulated Continental NAC head unit.
//!
//! On the real unit, phones and USB memory sticks plug into the i.MX6's USB host ports behind
//! Continental's hub driver, where `usbmgr` watches them through udev and libusb. In the emulator,
//! the machine exposes a `qemu-xhci` controller on bus `usb.0` (`nac_emu::usb::BUS`).
//!
//! Callers use only the platform-neutral [`UsbBackend`] and [`AttachedEndpoint`] interface:
//! listing host devices, sharing or unsharing them, running optional host setup or firewall
//! actions, and opening an attached device as a loopback `usb-redir` TCP endpoint for QEMU.
//!
//! On Windows, [`default_backend`] bridges devices served by `usbipd-win` over loopback USB/IP
//! v1.1.1 into QEMU's `usb-redir` v0.7 protocol, and invokes one-shot privileged actions through a
//! thin `ShellExecuteExW` (`"runas"`) FFI layer; the app the user works with has no administrator
//! rights. The setup of an iPhone is such an action too, done by the program itself, started once
//! more for that alone ([`elevated_main`]).
//! iPhones that are set up for CarPlay go another way there, through Windows' own WinUSB driver.
//! Other platforms currently compile and run with [`UnsupportedBackend`].

use std::ffi::OsString;
use std::process::ExitCode;

mod backend;
#[cfg(windows)]
mod windows;

pub use backend::{
    ActionOutcome, AttachError, AttachedEndpoint, BackendStatus, BridgeStatus, CarPlay,
    DeviceIdentity, DeviceSetup, HostDevice, SecurityNotice, SetupAction, ShareState,
    UnsupportedBackend, UsbBackend, default_backend,
};

/// Does what the program was started for if its `arguments` are those of a setup step that the
/// backend has started as an administrator: the exit code then, else `None`. A program that uses
/// this crate calls it first of all.
pub fn elevated_main(arguments: impl Iterator<Item = OsString>) -> Option<ExitCode> {
    #[cfg(windows)]
    {
        let arguments: Vec<_> =
            arguments.map(|argument| argument.to_string_lossy().into_owned()).collect();
        windows::iphone::elevated_main(&arguments)
    }
    #[cfg(not(windows))]
    {
        drop(arguments);
        None
    }
}
