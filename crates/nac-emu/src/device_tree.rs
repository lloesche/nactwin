//! The machine's device tree, as the unit's bootloader hands it to the kernel.
//!
//! [`boot_tree`] completes the board's own tree ([`BaseTree`]) with the unit's root
//! `model` and `compatible` properties ([`bootloader::BOARD_MODEL`],
//! [`bootloader::BOARD_COMPATIBLE`]) and the bootloader's `/chosen` properties
//! ([`Boot::chosen`]); QEMU passes it to the kernel via `-dtb`.

use std::fs::{self, File};
use std::io;
use std::process::{Child, ExitStatus};

use nac_image::bootloader::{self, Boot};
use nac_link::deadline::{Deadline, Stop};

use crate::accel::HostAccel;
use crate::board::{BaseTree, Board};
use crate::fdt::{DeviceTree, Node};
use crate::machine::{MachineConfig, device_tree_dump_args};
use crate::{Context, Error, QEMU_START_TIMEOUT, QemuBackend};

/// The tree that describes `board`'s own hardware, as the machine has it under `accel`. It is the
/// same for all of the machine's starts.
pub(crate) fn base_tree(
    config: &MachineConfig,
    backend: &QemuBackend,
    board: Board,
    accel: HostAccel,
    stop: &Stop,
) -> Result<DeviceTree, Error> {
    match board.base_tree {
        BaseTree::BareRoot => Ok(bare_root()),
        BaseTree::QemuDump => {
            let args = device_tree_dump_args(config, board, accel).map_err(Error::Config)?;
            dump(config, backend, &args, stop)
        }
    }
}

/// Has QEMU write the board's tree as `args` say, and reads it.
fn dump(
    config: &MachineConfig,
    backend: &QemuBackend,
    args: &[String],
    stop: &Stop,
) -> Result<DeviceTree, Error> {
    let file = config.board_tree_path();
    let log_path = file.with_extension("log");
    let log = File::create(&log_path).context(|| format!("creating {}", log_path.display()))?;
    let (mut child, _kill_on_exit) =
        backend.run(args, &log).context(|| format!("starting QEMU ({backend:?})"))?;
    let deadline = Deadline::after(QEMU_START_TIMEOUT).with_stop(stop);
    let status = wait_or_kill(&mut child, deadline)
        .context(|| "waiting for QEMU to write the board's device tree".into())?;
    if !status.success() {
        return Err(Error::Exited { status, log: log_path });
    }
    fs::read(&file)
        .and_then(|blob| DeviceTree::parse(&blob).map_err(io::Error::other))
        .context(|| format!("reading {}", file.display()))
}

/// Waits for `child` to exit, and ends it if it doesn't before `deadline`.
fn wait_or_kill(child: &mut Child, deadline: Deadline<'_>) -> io::Result<ExitStatus> {
    deadline.wait(child).inspect_err(|_| {
        let _ = child.kill();
        let _ = child.wait();
    })
}

/// The base tree of a board whose hardware the kernel knows from elsewhere: only the cell sizes
/// that driver overlays such as `nac-nand` rely on.
pub(crate) fn bare_root() -> DeviceTree {
    let mut root = Node::default();
    root.set_property("#address-cells", 1u32.to_be_bytes().to_vec());
    root.set_property("#size-cells", 1u32.to_be_bytes().to_vec());
    DeviceTree::new(root)
}

/// The tree a start that boots `boot` hands to the kernel, made from its board's own, `base`.
pub(crate) fn boot_tree(mut base: DeviceTree, boot: Boot) -> Vec<u8> {
    base.root.set_strings("model", &[bootloader::BOARD_MODEL]);
    base.root.set_strings("compatible", bootloader::BOARD_COMPATIBLE);
    let chosen = base.root.child_or_new("chosen");
    for (name, value) in boot.chosen() {
        chosen.set_property(name, value);
    }
    base.to_bytes()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::process::{Command, Stdio};
    use std::time::Duration;

    use super::*;
    use crate::machine::tests::{assert_recorded, config};

    #[test]
    fn the_command_line_dumping_the_arm64_boards_tree_is_as_recorded() {
        let args = device_tree_dump_args(&config(), Board::AARCH64, HostAccel::Hvf);
        assert_recorded(args, "aarch64-device-tree-dump");
    }

    /// Leaves the tree in the folder `NAC_RUN_DIR`, for a kernel to boot with.
    #[test]
    #[ignore = "needs an arm64 host's hypervisor and the QEMU program NAC_QEMU"]
    fn qemu_dumps_its_arm64_boards_tree_for_the_unit() {
        let variable = |name| PathBuf::from(std::env::var_os(name).expect(name));
        let mut config = config();
        config.run_dir = variable("NAC_RUN_DIR");
        fs::create_dir_all(&config.run_dir).unwrap();
        let backend = QemuBackend::new(variable("NAC_QEMU"));
        let accel = crate::accel::resolve_usermode_accel(&backend).unwrap();
        let base = base_tree(&config, &backend, Board::AARCH64, accel, &Stop::default()).unwrap();

        let blob = boot_tree(base, Boot::default());
        fs::write(config.device_tree_path(), &blob).unwrap();
        // The kernel takes no tree above 2 MiB, and QEMU doubles the size of the one it loads.
        assert!(blob.len() < 1 << 20, "{} bytes", blob.len());
        let mut tree = DeviceTree::parse(&blob).unwrap();
        for node in ["/cpus/cpu@3", "/intc@8000000", "/pcie@10000000", "/pl011@9000000"] {
            assert!(tree.root.find_mut(node).is_some(), "no {node}");
        }
        let model = tree.root.property("model").unwrap();
        println!("{} bytes: {}", blob.len(), String::from_utf8_lossy(&model[..model.len() - 1]));
    }

    #[test]
    fn a_dump_that_hangs_is_ended_at_the_deadline() {
        let mut command = if cfg!(windows) {
            let mut command = Command::new("ping");
            command.args(["-n", "60", "127.0.0.1"]);
            command
        } else {
            let mut command = Command::new("sleep");
            command.arg("60");
            command
        };
        let mut child = command.stdout(Stdio::null()).spawn().unwrap();
        let deadline = Deadline::after(Duration::from_millis(100));
        let err = wait_or_kill(&mut child, deadline).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(child.try_wait().unwrap().is_some());
    }

    #[test]
    fn the_boot_tree_carries_the_units_identity_and_chosen_properties() {
        let blob = boot_tree(bare_root(), Boot::default());
        let mut tree = DeviceTree::parse(&blob).unwrap();
        assert_eq!(tree.root.property("#address-cells"), Some(&[0, 0, 0, 1][..]));
        assert_eq!(tree.root.property("#size-cells"), Some(&[0, 0, 0, 1][..]));
        assert_eq!(tree.root.property("model"), Some(&b"Continental NAC CN/EU Quad Variant\0"[..]));
        assert_eq!(
            tree.root.property("compatible"),
            Some(&b"fsl,imx6q-wave2\0fsl,imx6q-ovip\0fsl,imx6q\0"[..])
        );
        let chosen = tree.root.find_mut("/chosen").unwrap();
        let info = chosen.property("secure-boot_info").unwrap();
        assert!(info.starts_with(b"HAB_EVT_CFGSTS:cc99\n"));
    }

    /// A tree like the one QEMU makes for its `virt` board.
    #[test]
    fn the_boot_tree_keeps_the_boards_own_hardware() {
        let mut board = DeviceTree::new(Node::default());
        board.reservations.push((0x4000_0000, 0x1000));
        let root = &mut board.root;
        root.set_property("interrupt-parent", vec![0, 0, 0x80, 2]);
        root.set_property("#size-cells", vec![0, 0, 0, 2]);
        root.set_strings("model", &["linux,dummy-virt"]);
        root.set_strings("compatible", &["linux,dummy-virt"]);
        root.child_or_new("chosen").set_strings("stdout-path", &["/pl011@9000000"]);
        root.child_or_new("intc@8000000").set_property("phandle", vec![0, 0, 0x80, 2]);

        let blob = boot_tree(board.clone(), Boot::default());
        let tree = DeviceTree::parse(&blob).unwrap();
        assert_eq!(tree.reservations, board.reservations);
        let names = |tree: &DeviceTree| -> Vec<String> {
            tree.root.properties.iter().map(|(name, _)| name.clone()).collect()
        };
        assert_eq!(names(&tree), names(&board), "the identity is replaced in place");
        assert_eq!(tree.root.property("model"), Some(&b"Continental NAC CN/EU Quad Variant\0"[..]));
        assert_eq!(tree.root.property("#size-cells"), Some(&[0, 0, 0, 2][..]));
        let [chosen, interrupts] = &tree.root.children[..] else { panic!("{tree:?}") };
        assert_eq!(chosen.property("stdout-path"), Some(&b"/pl011@9000000\0"[..]));
        assert!(chosen.property("secure-boot_info").is_some());
        assert_eq!(interrupts, &board.root.children[1]);
    }
}
