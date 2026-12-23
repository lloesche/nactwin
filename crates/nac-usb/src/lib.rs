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
//! thin `ShellExecuteExW` (`"runas"`) FFI layer without running the app itself as administrator.
//! Other platforms currently compile and run with [`UnsupportedBackend`].

mod backend;
#[cfg(windows)]
mod windows;

pub use backend::{
    ActionOutcome, AttachedEndpoint, BackendStatus, BridgeStatus, CarPlay, DeviceIdentity,
    HostDevice, SecurityNotice, SetupAction, ShareState, UnsupportedBackend, UsbBackend,
    default_backend,
};
