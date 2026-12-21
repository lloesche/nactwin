//! The QEMU board of the host's architecture: everything about the machine that depends on it.
//!
//! The guest runs natively on the host's CPU, so it has the host's architecture, and with it come
//! QEMU's program, its board, the console's UART and the device tree the board starts from. The
//! devices on the board are the same PCI, virtio and USB ones everywhere and are described in
//! [`crate::machine`]. Which hypervisor accelerates the machine depends on the host's operating
//! system instead, see [`HostAccel`].

use crate::accel::HostAccel;
use crate::fdt::{DeviceTree, Node};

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
}

impl Board {
    /// This host's board.
    pub const HOST: Self = Self::X86_64;

    /// QEMU's x86-64 PCIe board with its 16550 UART.
    pub const X86_64: Self =
        Self { qemu_program: "qemu-system-x86_64", machine: "q35", console: "ttyS0" };

    /// The QEMU arguments selecting the board and the host's own CPU, accelerated by `accel`.
    pub fn qemu_args(self, accel: HostAccel) -> [String; 6] {
        ["-M", self.machine, "-cpu", "host", "-accel", accel.qemu_name()].map(str::to_owned)
    }

    /// The kernel parameter putting the system console on the board's first serial port.
    pub fn console_parameter(self) -> String {
        format!("console={}", self.console)
    }

    /// The device tree describing the board's own hardware, which
    /// [`boot_tree`](crate::device_tree::boot_tree) completes for a start. `q35` describes its
    /// hardware through ACPI, so its tree has only the cell sizes that driver overlays such as
    /// `nac-nand` rely on.
    pub fn device_tree(self) -> DeviceTree {
        let mut root = Node::default();
        root.set_property("#address-cells", 1u32.to_be_bytes().to_vec());
        root.set_property("#size-cells", 1u32.to_be_bytes().to_vec());
        DeviceTree::new(root)
    }
}
