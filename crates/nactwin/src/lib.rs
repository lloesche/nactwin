//! nactwin's desktop app: a virtual cockpit around the emulated Continental NAC head unit.
//!
//! - [`firmware`]: recognising dropped files and preparing a boot image (seam to `nac-firmware`).
//! - [`machine`]: starting and watching the emulator (seam to `nac-emu`).
//! - [`session`]: the way from dropped files to a running head unit.
//! - [`vnc`]: the viewer for the emulator's display (both head-unit outputs).
//! - [`dashboard`]: the cockpit, drawn: cluster, console with touchscreen, steering wheel.
//! - [`events`]: typed input from every control.
//! - [`app`]: the window that ties them together.

pub mod app;
pub mod cli;
pub mod dashboard;
pub mod events;
pub mod firmware;
pub mod machine;
pub mod screenshot;
pub mod session;
pub mod vnc;

// Only enables features (see Cargo.toml).
#[cfg(target_os = "linux")]
use winit as _;
