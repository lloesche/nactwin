//! The emulation overlay: every change the emulator makes to the firmware's root filesystem.
//!
//! The pristine root filesystem stays untouched in its own UBI volume; the guest's init
//! (`nac-init`) mounts it under an overlayfs and materialises [`overlay`] into the writable
//! layer at every boot. Each change is documented here with the reason it is needed.
//!
//! Most changes are files of our own. Where a firmware file needs a small change, the edit is
//! applied to the pristine file at every boot, so the result follows the firmware, and a file
//! that no longer looks as expected is reported instead of being edited blindly.
//!
//! What the emulator does outside the filesystem (mounting `/run` and `/tmp` before the
//! firmware's `early-init`, providing the NAND volumes, installing the host's payload such as
//! the display output plugin) is `nac-init`'s job.

use std::io;
use std::path::{Path, PathBuf};

use crate::boot::SHARE_TAG;
use crate::layout::{Attr, Layout};

/// systemd's directory for local units and enablement links.
const UNITS: &str = "etc/systemd/system";

/// The firmware's EFS is an eCryptfs mount whose key is sealed by the i.MX CAAM, which the
/// emulator lacks: its units are masked and `public/efs` on the persistence volume is a plain
/// directory instead (see [`crate::Partition::PERSIST`]).
const MASKED_UNITS: [&str; 3] = [
    r"Data-mnt\x2dwt-public-efs.mount",
    r"Data-mnt\x2dwt-public-efs.service",
    "keyprovider.service",
];

/// A login on the system console for humans. The HMI targets never pull in `getty.target`, so
/// this hangs off `local-fs.target`.
const CONSOLE_SERVICE: &str = "\
[Unit]
Description=nac-emu login on the system console
DefaultDependencies=no
After=local-fs.target
[Service]
ExecStart=/sbin/agetty -L 115200 ttyAMA0 vt102
Restart=always
[Install]
WantedBy=local-fs.target
";

/// A root shell on the virtio console hvc0, a channel nothing else writes to, for tools
/// (`emu/nacsh.py`).
const SHELL_SERVICE: &str = "\
[Unit]
Description=nac-emu root shell on the tool channel (hvc0)
DefaultDependencies=no
After=local-fs.target
[Service]
ExecStart=/bin/sh
StandardInput=tty-force
StandardOutput=tty
StandardError=tty
TTYPath=/dev/hvc0
Restart=always
[Install]
WantedBy=local-fs.target
";

/// The project folder, shared live over virtio-9p where the host's QEMU supports it. Nothing
/// depends on it; without a share the mount is skipped.
fn host_share_mount() -> String {
    format!(
        "\
[Unit]
Description=nac-emu project folder from the host
DefaultDependencies=no
ConditionPathExistsGlob=/sys/bus/virtio/drivers/9pnet_virtio/virtio*
[Mount]
What={SHARE_TAG}
Where=/mnt/host
Type=9p
Options=trans=virtio,version=9p2000.L,msize=262144
[Install]
WantedBy=local-fs.target
"
    )
}

/// The compositor's unit drop-in, which waits for the Vivante GPU (`/dev/galcore`).
const WAYLAND_DROP_IN: &str = "etc/systemd/system/wayland.service.d/wayland-patch.conf";
/// The compositor's settings.
const COMPOSITOR_CONF: &str = "etc/wayland/compositor.conf";

/// Both NAC outputs on the one virtio-gpu framebuffer (1600×480): output 0 (touchscreen) on its
/// left half, output 1 (cluster map feed) on its right half, side by side in the compositor's
/// global space as well. The background is the welcome screen from the root filesystem (its
/// `wallpaper.png` is fully transparent).
const COMPOSITOR_OUTPUTS: &str = "
# nac-emu: both outputs on one framebuffer, side by side
output-0-viewport = 0, 0, 800, 480
output-1-viewport = 800, 0, 800, 480
output-1-origin = 800, 0
output-1-geometry = 160, 90
background = /usr/share/wayland/welcome_CI.png
";

/// A firmware file the emulation can't apply its changes to.
#[derive(Debug, thiserror::Error)]
pub enum EmulationError {
    #[error("reading {path:?} from the root filesystem")]
    Read { path: PathBuf, source: io::Error },
    #[error("{path}: {problem}")]
    Unexpected { path: &'static str, problem: &'static str },
}

/// The emulation's changes to the root filesystem at `rootfs` — the pristine tree, which edits
/// of firmware files start from — relative to its root.
pub fn overlay(rootfs: &Path) -> Result<Layout, EmulationError> {
    let pristine = |path: &'static str| {
        std::fs::read_to_string(rootfs.join(path))
            .map_err(|source| EmulationError::Read { path: path.into(), source })
    };
    let file = Attr::root(0o644);
    let mut layout = Layout::new()
        // The compositor composites in software: no GPU to wait for, and the software output
        // plugin (from nac-init's payload) driving both outputs.
        .file(WAYLAND_DROP_IN, without_gpu_wait(&pristine(WAYLAND_DROP_IN)?)?, file.clone())
        .file(COMPOSITOR_CONF, software_outputs(&pristine(COMPOSITOR_CONF)?)?, file.clone())
        // Root login without a password: the firmware's own "open" variant of the account
        // database, which the unit itself switches to for development access.
        .symlink("etc/passwd", "/etc/passwd-user-access-rights-inactive")
        .file(format!("{UNITS}/nac-emu-console.service"), CONSOLE_SERVICE, file.clone())
        .file(format!("{UNITS}/nac-emu-shell.service"), SHELL_SERVICE, file.clone())
        .file(format!("{UNITS}/mnt-host.mount"), host_share_mount(), file.clone())
        .dir("mnt/host", Attr::root(0o755))
        // Lets scripts and services tell that they run emulated.
        .file("etc/nac-emu", "nac-emu\n", file);
    for masked in MASKED_UNITS {
        layout = layout.symlink(format!("{UNITS}/{masked}"), "/dev/null");
    }
    for wanted in ["nac-emu-console.service", "nac-emu-shell.service", "mnt-host.mount"] {
        layout = layout.symlink(
            format!("{UNITS}/local-fs.target.wants/{wanted}"),
            format!("/{UNITS}/{wanted}"),
        );
    }
    Ok(layout)
}

/// The compositor unit waits for `/dev/galcore` and fails without it: keep only the fbdev
/// permissions of its preparation step and drop everything else about the GPU.
fn without_gpu_wait(drop_in: &str) -> Result<String, EmulationError> {
    const FBDEV_PERMISSIONS: &str =
        r#"ExecStartPre=/bin/sh -c "/bin/chown root:video /dev/fb0 && /bin/chmod g+rw /dev/fb0""#;
    let mut edited = String::new();
    for line in drop_in.lines() {
        if !line.contains("galcore") {
            edited.push_str(line);
        } else if line.starts_with("ExecStartPre=") {
            edited.push_str(FBDEV_PERMISSIONS);
        } else if line.starts_with("ExecStartPost=") || line.starts_with('#') {
            continue;
        } else {
            return Err(EmulationError::Unexpected {
                path: WAYLAND_DROP_IN,
                problem: "an unknown line refers to the GPU",
            });
        }
        edited.push('\n');
    }
    Ok(edited)
}

/// Software compositing (`sw-output` instead of `viv-output`) on two outputs sharing the
/// framebuffer, arranged by [`COMPOSITOR_OUTPUTS`].
fn software_outputs(conf: &str) -> Result<String, EmulationError> {
    let unexpected = |problem| EmulationError::Unexpected { path: COMPOSITOR_CONF, problem };
    let (mut plugin, mut fb) = (false, false);
    let mut edited = String::new();
    for line in conf.lines() {
        let key = line.split('=').next().unwrap_or_default().trim();
        if key == "plugin" && line.contains("viv-output") {
            edited.push_str(&line.replace("viv-output", "sw-output"));
            plugin = true;
        } else if key == "fb" {
            edited.push_str("fb = /dev/fb0, /dev/fb0");
            fb = true;
        } else {
            edited.push_str(line);
        }
        edited.push('\n');
    }
    match (plugin, fb) {
        (false, _) => Err(unexpected("no plugin line loading viv-output")),
        (_, false) => Err(unexpected("no fb line")),
        _ => Ok(edited + COMPOSITOR_OUTPUTS),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::layout::Node;

    const DROP_IN: &str = "[Service]\n\
                           # wait for /dev/galcore\n\
                           ExecStartPre=/bin/sh -c \"poll /dev/galcore; chown /dev/fb0\"\n\
                           ExecStartPost=/bin/ls -l /dev/galcore\n\
                           Nice=-5\n";
    const CONF: &str = "fb = /dev/fb0\n# comment\nplugin = ivi, viv-output, xkb\n";

    /// A root filesystem holding the firmware files the overlay edits, in their expected shape.
    fn overlay() -> Layout {
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        let call = CALLS.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("nac-emulation-{}-{call}", std::process::id()));
        for (path, text) in [(WAYLAND_DROP_IN, DROP_IN), (COMPOSITOR_CONF, CONF)] {
            let path = dir.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        let layout = super::overlay(&dir);
        std::fs::remove_dir_all(dir).unwrap();
        layout.unwrap()
    }

    fn node(layout: &Layout, path: impl AsRef<Path>) -> Option<Node> {
        layout.iter().find(|(p, ..)| *p == path.as_ref()).map(|(_, node, _)| node.clone())
    }

    #[test]
    fn the_compositor_no_longer_waits_for_the_gpu() {
        let edited = without_gpu_wait(DROP_IN).unwrap();
        assert!(!edited.contains("galcore"), "{edited}");
        assert!(edited.starts_with("[Service]\nExecStartPre=/bin/sh -c \"/bin/chown root:video"));
        assert!(edited.ends_with("Nice=-5\n"));
        assert!(without_gpu_wait("Environment=GPU=/dev/galcore\n").is_err());
    }

    #[test]
    fn the_compositor_drives_both_outputs_in_software() {
        let edited = software_outputs(CONF).unwrap();
        assert!(edited.starts_with("fb = /dev/fb0, /dev/fb0\n# comment\nplugin = ivi, sw-output"));
        assert!(edited.ends_with(COMPOSITOR_OUTPUTS));
        assert!(software_outputs("fb = /dev/fb0\nplugin = ivi\n").is_err());
        assert!(software_outputs("plugin = viv-output\n").is_err());
    }

    #[test]
    fn edits_start_from_the_pristine_files() {
        let Some(Node::File(conf)) = node(&overlay(), COMPOSITOR_CONF) else { panic!() };
        assert_eq!(String::from_utf8(conf).unwrap(), software_outputs(CONF).unwrap());
        let missing = super::overlay(Path::new("/nonexistent"));
        assert!(matches!(missing, Err(EmulationError::Read { .. })));
    }

    #[test]
    fn every_enabled_unit_is_provided() {
        let layout = overlay();
        let wants = Path::new(UNITS).join("local-fs.target.wants");
        for (path, link, _) in layout.iter().filter(|(p, ..)| p.parent() == Some(wants.as_path())) {
            let Node::Symlink(target) = link else { panic!("{path:?} is not a link") };
            let unit = target.strip_prefix("/").unwrap();
            assert!(matches!(node(&layout, unit), Some(Node::File(_))), "{unit:?} missing");
        }
    }

    #[test]
    fn efs_units_are_masked() {
        let layout = overlay();
        for unit in MASKED_UNITS {
            let link = node(&layout, format!("{UNITS}/{unit}"));
            assert_eq!(link, Some(Node::Symlink(PathBuf::from("/dev/null"))));
        }
    }

    #[test]
    fn the_overlay_resolves_with_root_ownership_only() {
        let accounts = crate::Accounts::parse("root::0:0::/:/bin/sh\n", "root:x:0:\n");
        assert!(overlay().resolve(&accounts).is_ok());
    }
}
