//! The QEMU board of the host's architecture: everything about the machine that depends on it.
//!
//! The guest runs natively on the host's CPU, so it has the host's architecture, and with it come
//! QEMU's program, its board, the console's UART and the device tree the board starts from. The
//! devices on the board are the same PCI, virtio and USB ones everywhere and are described in
//! [`crate::machine`]. Which hypervisor accelerates the machine depends on the host's operating
//! system instead, see [`HostAccel`].

use crate::accel::HostAccel;

/// The QEMU program that runs the machine on this host, without the platform's file extension.
pub const QEMU_PROGRAM: &str = Board::HOST.qemu_program;

/// A board and the names that go with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Board {
    qemu_program: &'static str,
    /// The board's name and options, as `-M` takes them.
    machine: &'static str,
    /// The first serial port's name in the guest's kernel.
    console: &'static str,
    pub base_tree: BaseTree,
}

/// Where the device tree that describes the board's own hardware comes from.
/// [`boot_tree`](crate::device_tree::boot_tree) completes it for a start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BaseTree {
    /// The board describes its hardware through ACPI: the tree is a bare root, see
    /// [`bare_root`](crate::device_tree::bare_root).
    BareRoot,
    /// QEMU makes the tree for the board as configured, and the kernel knows the hardware from it
    /// alone. `-dtb` replaces QEMU's tree, so QEMU first dumps it to complete.
    QemuDump,
}

impl Board {
    /// This host's board.
    pub const HOST: Self = if cfg!(target_arch = "aarch64") { Self::AARCH64 } else { Self::X86_64 };

    /// QEMU's x86-64 PCIe board with its 16550 UART.
    pub const X86_64: Self = Self {
        qemu_program: "qemu-system-x86_64",
        machine: "q35",
        console: "ttyS0",
        base_tree: BaseTree::BareRoot,
    };

    /// QEMU's arm64 board without a real model, with its PL011 UART. The interrupt controller is
    /// fixed to what Apple's hypervisor provides (a GICv3, with GICv2m for the PCI devices'
    /// interrupts), so the board doesn't vary with QEMU's defaults. The tree has no random seeds:
    /// they would be the dump's, not the start's.
    pub const AARCH64: Self = Self {
        qemu_program: "qemu-system-aarch64",
        machine: "virt,gic-version=3,msi=gicv2m,dtb-randomness=off",
        console: "ttyAMA0",
        base_tree: BaseTree::QemuDump,
    };

    /// The QEMU arguments selecting the board and the host's own CPU, accelerated by `accel`.
    pub fn qemu_args(self, accel: HostAccel) -> [String; 6] {
        ["-M", self.machine, "-cpu", "host", "-accel", accel.qemu_name()].map(str::to_owned)
    }

    /// The kernel parameter putting the system console on the board's first serial port.
    pub fn console_parameter(self) -> String {
        format!("console={}", self.console)
    }
}
