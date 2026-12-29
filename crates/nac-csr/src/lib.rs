//! The emulated Bluetooth and Wi-Fi chip of the Continental NAC head unit, a CSR9300.
//!
//! On a Wave 2 unit the chip is a CSR9300, a *Hydra* chip: its subsystems (curator, Wi-Fi,
//! Bluetooth) run their own firmware and offer services to the host through Qualcomm's Hydra
//! driver, over SDIO and a UART. The firmware's Bluetooth service drives the Bluetooth
//! subsystem through the driver's packet tap, `/dev/ptap`, running BCSP through a queue of the
//! Bluetooth service, with BCCMD and HCI on top. In the emulator the driver is our own set of
//! kernel modules under the firmware's module names (`emu/kernel/modules/csr`): its `hydra_core`
//! creates `/dev/ptap` and passes what programs do with it over a virtio serial port to the
//! host, where this crate is the chip (run by `nac-emu`):
//!
//! - [`ptap`]: the packet tap's requests and messages;
//! - [`hydra`]: the chip's services as the driver presents them, and their queues;
//! - [`bluetooth`]: the Bluetooth subsystem, a BlueCore behind BCSP;
//! - [`bcsp`], [`bccmd`], [`hci`]: the link, the core's command protocol, the controller;
//! - [`wifi`]: the Wi-Fi subsystem, UniFi, with the logic of its driver, which the guest relays;
//! - [`link`], [`runner`]: the chip on the host, serving the guest's driver over a virtio
//!   serial port.
//!
//! Everything but the runner's I/O is pure logic, tested on the host. See
//! `docs/bluetooth-wifi-chip.md` for what is known of the chip and how the firmware brings it up.

pub mod accmd;
pub mod bccmd;
pub mod bcsp;
pub mod bluetooth;
pub mod hci;
pub mod hydra;
pub mod link;
pub mod ptap;
pub mod runner;
pub mod wifi;

use bluetooth::Bluetooth;
use hydra::Hydra;

/// The Bluetooth subsystem's firmware build, which CSR controllers also report as their HCI
/// revision and LMP subversion: the build the firmware's patch for it names
/// (`CSR_4422XXXX_subsys2_patch0_fw000006EA.hcf`).
const BUILD: u16 = 0x06EA;

/// The chip's Bluetooth core, as BCCMD reports it.
pub const IDENTITY: bccmd::Identity = bccmd::Identity {
    build_id: BUILD,
    chip_version: 0x4422,
    chip_revision: 0x0022,
    interface_version: 1,
    // Not known from a unit: the revision again.
    analogue_version: 0x0022,
};

/// The chip's controller, as HCI reports it: Bluetooth 4.0, CSR's company id, BR/EDR with
/// Secure Simple Pairing and extended inquiry response, and LE.
pub const VERSION: hci::Version = hci::Version {
    hci_version: 6,
    hci_revision: BUILD,
    lmp_version: 6,
    manufacturer: 0x000A,
    lmp_subversion: BUILD,
    features: [0xFF, 0xFF, 0x8F, 0xFE, 0xDB, 0xFF, 0x5B, 0x87],
};

/// The chip, its Bluetooth controller at the public address `address` (most significant byte
/// first).
pub fn chip(address: [u8; 6]) -> Hydra {
    Hydra::new(Bluetooth::new(IDENTITY, address, VERSION))
}
