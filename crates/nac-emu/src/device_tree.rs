//! The machine's device tree, as the unit's bootloader hands it to the kernel.
//!
//! QEMU makes the `virt` board's device tree itself. The host, which plays the unit's bootloader,
//! has QEMU write the board's tree for this configuration (`-machine dumpdtb`, a run that makes
//! the board and exits), sets the unit's root `model` and `compatible` properties
//! ([`bootloader::BOARD_MODEL`], [`bootloader::BOARD_COMPATIBLE`]) and the bootloader's `/chosen`
//! properties ([`Boot::chosen`]), and boots with the result (`-dtb`). QEMU sets `/chosen`'s boot
//! arguments and initramfs again when it loads a given tree, so the two runs agree on everything
//! the board args decide.

use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use nac_image::bootloader::{self, Boot};
use nac_link::deadline::Deadline;

use crate::fdt::DeviceTree;

/// The board's tree with the unit's root identity (`model` and `compatible`) and the bootloader's
/// `/chosen` properties: the tree the machine boots with.
pub(crate) fn prepare(board: &[u8], boot: Boot) -> Result<Vec<u8>, String> {
    let mut tree = DeviceTree::parse(board).map_err(|err| err.to_string())?;
    // Our kernel's `nac-machine` descriptor matches `fsl,imx6q` solely for `/proc/cpuinfo`'s
    // `Hardware` line, with no board callbacks; QEMU's `virt` devices bind on their own nodes.
    tree.root.set_strings("model", &[bootloader::BOARD_MODEL]);
    tree.root.set_strings("compatible", bootloader::BOARD_COMPATIBLE);
    let chosen = tree.root.find_mut("/chosen").ok_or("the board's device tree has no /chosen")?;
    for (name, value) in boot.chosen() {
        chosen.set_property(name, value);
    }
    Ok(tree.to_bytes())
}

/// Removes a temporary sibling file on drop.
struct RemoveOnDrop(PathBuf);

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Runs the dump (`command`, made from [`crate::machine::device_tree_dump_args`]) within
/// `deadline` and reads the tree it wrote to `dump`. Kills the child process if `deadline`
/// expires or its [`Stop`](nac_link::Stop) is set.
pub(crate) fn dump(
    mut command: std::process::Command,
    dump: &Path,
    deadline: Deadline<'_>,
) -> io::Result<Vec<u8>> {
    deadline.check()?;
    let _ = fs::remove_file(dump);
    // Redirect stderr to a sibling file rather than a pipe: an undrained 4 KiB Windows pipe
    // would deadlock a chatty QEMU before `deadline.wait` returns, and an inherited write end on
    // a grandchild would hang a post-exit pipe read.
    let stderr_path = dump.with_extension("stderr");
    let _cleanup = RemoveOnDrop(stderr_path.clone());
    let stderr_file = File::create(&stderr_path)?;
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(stderr_file))
        .spawn()?;
    let status = match deadline.wait(&mut child) {
        Ok(status) => status,
        Err(err) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(err);
        }
    };
    if !status.success() {
        let mut stderr = Vec::new();
        if let Ok(mut file) = File::open(&stderr_path) {
            // Keep the tail of stderr (capped at 64 KiB) so the fatal error at the end is not
            // pushed out by earlier warnings.
            const MAX_STDERR: u64 = 64 * 1024;
            if let Ok(len) = file.metadata().map(|m| m.len())
                && len > MAX_STDERR
            {
                let _ = file.seek(SeekFrom::Start(len - MAX_STDERR));
            }
            let _ = file.take(MAX_STDERR).read_to_end(&mut stderr);
        }
        return Err(io::Error::other(format!(
            "QEMU couldn't write the board's device tree ({status}): {}",
            String::from_utf8_lossy(&stderr).trim()
        )));
    }
    fs::read(dump)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fdt::Node;

    #[test]
    fn the_prepared_tree_carries_the_units_identity_and_chosen_properties() {
        let board = DeviceTree {
            reservations: vec![],
            boot_cpu: 0,
            root: Node {
                name: String::new(),
                properties: vec![
                    ("#address-cells".into(), vec![0, 0, 0, 2]),
                    ("model".into(), b"linux,dummy-virt\0".to_vec()),
                    ("compatible".into(), b"linux,dummy-virt\0".to_vec()),
                ],
                children: vec![
                    Node {
                        name: "chosen".into(),
                        properties: vec![("bootargs".into(), b"console=ttyAMA0\0".to_vec())],
                        children: vec![],
                    },
                    Node {
                        name: "psci".into(),
                        properties: vec![("compatible".into(), b"arm,psci-1.0\0".to_vec())],
                        children: vec![],
                    },
                ],
            },
        };
        let tree = prepare(&board.to_bytes(), Boot::default()).unwrap();
        let mut tree = DeviceTree::parse(&tree).unwrap();
        assert_eq!(tree.root.property("model"), Some(&b"Continental NAC CN/EU Quad Variant\0"[..]));
        assert_eq!(
            tree.root.property("compatible"),
            Some(&b"fsl,imx6q-wave2\0fsl,imx6q-ovip\0fsl,imx6q\0"[..])
        );
        assert_eq!(tree.root.property("#address-cells"), Some(&[0, 0, 0, 2][..]));
        assert_eq!(tree.root.properties.len(), 3, "model and compatible replaced in place");
        assert_eq!(
            tree.root.find_mut("/psci").unwrap().property("compatible"),
            Some(&b"arm,psci-1.0\0"[..])
        );
        let chosen = tree.root.find_mut("/chosen").unwrap();
        assert_eq!(chosen.property("bootargs"), Some(&b"console=ttyAMA0\0"[..]));
        let info = chosen.property("secure-boot_info").unwrap();
        assert!(info.starts_with(b"HAB_EVT_CFGSTS:cc99\n"));
    }

    #[test]
    fn a_board_tree_without_chosen_or_with_malformed_bytes_is_refused() {
        let bare = DeviceTree { reservations: vec![], boot_cpu: 0, root: Node::default() };
        assert!(prepare(&bare.to_bytes(), Boot::default()).is_err());
        assert!(prepare(b"not a device tree", Boot::default()).is_err());
    }

    #[test]
    fn a_hanging_dump_is_killed_at_the_deadline_and_on_stop() {
        use std::process::Command;
        use std::thread;
        use std::time::{Duration, Instant};

        use nac_link::deadline::{Stop, stopped};

        let sleeper = || {
            if cfg!(windows) {
                let mut cmd = Command::new("ping");
                cmd.args(["-n", "30", "127.0.0.1"]);
                cmd
            } else {
                let mut cmd = Command::new("sleep");
                cmd.arg("30");
                cmd
            }
        };
        let path =
            std::env::temp_dir().join(format!("nac-emu-dtb-hang-{}.dtb", std::process::id()));

        let stop = Stop::default();
        let start = Instant::now();
        let err = dump(sleeper(), &path, Deadline::after(Duration::from_millis(150))).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(!stopped(&err));
        assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());

        let stopper = stop.clone();
        let trigger = thread::spawn(move || {
            thread::sleep(Duration::from_millis(50));
            stopper.stop();
        });
        let start = Instant::now();
        let err = dump(sleeper(), &path, Deadline::after(Duration::from_secs(30)).with_stop(&stop))
            .unwrap_err();
        assert!(stopped(&err), "expected stopped error, got {err:?}");
        assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());
        trigger.join().unwrap();
    }

    #[test]
    fn dump_reads_output_and_keeps_tail_of_large_stderr_without_deadlocking() {
        use std::process::Command;
        use std::time::Duration;

        let dir = std::env::temp_dir().join(format!("nac-emu-dtb-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("board.dtb");

        // 1. Happy path: reads the file written by the command.
        let writer = if cfg!(windows) {
            let mut cmd = Command::new("cmd");
            cmd.current_dir(&dir).args(["/C", "echo ok>board.dtb"]);
            cmd
        } else {
            let mut cmd = Command::new("sh");
            cmd.current_dir(&dir).args(["-c", "printf 'ok\\n' > board.dtb"]);
            cmd
        };
        let bytes = dump(writer, &path, Deadline::after(Duration::from_secs(5))).unwrap();
        assert!(String::from_utf8_lossy(&bytes).trim() == "ok");

        // 2. Non-zero exit emitting >64 KiB on stderr must not deadlock and must keep the tail.
        let chatty = if cfg!(windows) {
            let mut cmd = Command::new("cmd");
            cmd.args([
                "/C",
                "(echo HEAD_MARKER 1>&2 & for /L %i in (1,1,2000) do @echo 1234567890123456789012345678901234567890 1>&2 & echo TAIL_MARKER 1>&2) & exit /b 1",
            ]);
            cmd
        } else {
            let mut cmd = Command::new("sh");
            cmd.args([
                "-c",
                "echo HEAD_MARKER >&2; i=0; while [ $i -lt 2000 ]; do echo 1234567890123456789012345678901234567890 >&2; i=$((i+1)); done; echo TAIL_MARKER >&2; exit 1",
            ]);
            cmd
        };
        let err = dump(chatty, &path, Deadline::after(Duration::from_secs(10))).unwrap_err();
        let message = err.to_string();
        assert!(message.contains("TAIL_MARKER"), "expected stderr tail: {message}");
        assert!(!message.contains("HEAD_MARKER"), "expected head trimmed: {message}");
        assert!(message.len() <= 64 * 1024 + 256, "stderr should be capped: {}", message.len());
        assert!(!path.with_extension("stderr").exists(), "temp stderr file should be cleaned up");

        let _ = fs::remove_dir_all(&dir);
    }
}
