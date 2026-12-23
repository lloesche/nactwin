//! The emulation overlay: every change the emulator makes to the firmware's root filesystems.
//!
//! The production root filesystem stays as the update left it in its UBI volume (see
//! [`crate::volumes`]); the guest's init (`nac-init`) mounts it read-only under an overlayfs and
//! materialises [`overlay`] into the writable layer at every boot. Each change is documented here
//! with the reason it is needed. A change dropped from the overlay is taken back from the writable
//! layer at the next boot, where it is still as installed (see [`crate::manifest`]): a unit it no
//! longer needs, such as the system console login of early versions, is simply left out.
//!
//! Most changes are files of our own. Where a firmware file needs a small change, the edit is
//! applied to the pristine file at every boot, so the result follows the firmware, and a file
//! that no longer looks as expected is reported instead of being edited blindly.
//!
//! The update system, booted to complete an update, gets its own, smaller set of changes:
//! [`update_system::overlay`].
//!
//! What the emulator does outside the filesystem (mounting `/run` and `/tmp` before the
//! firmware's `early-init`, providing the NAND volumes and the eMMC's datastore, installing the
//! host's payload such as the display output plugin) is `nac-init`'s job.

mod connectivity;
mod dirana;
mod language;
mod lifecycle;
mod lvds;
mod maps;
mod media;
mod mfi;
mod positioning;
mod splash;
mod ssh;
pub mod update_system;
pub mod usb;

pub use language::{LANGUAGE_ARCHIVE, language_pending};

use std::io;
use std::path::{Path, PathBuf};

use crate::boot::SHARE_TAG;
use crate::layout::{Attr, Layout};

/// systemd's directory for local units and enablement links.
const UNITS: &str = "etc/systemd/system";
/// Nice value for emulated hardware daemon units so LUC's cgroup policy cannot starve them.
const HARDWARE_NICE: i32 = -10;

/// The systemd unit of an emulated hardware component: starts outside systemd's default
/// dependencies, ordered by `order` (`Before=`/`After=` lines), in the root CPU cgroup at
/// elevated priority ([`HARDWARE_NICE`]), with `service` as the rest of its `[Service]` section.
///
/// The firmware's LUC boot cgroup policy puts boot-critical services into `cpu:/luc` (10,000
/// shares, nice -4 to -9) and cuts the default `cpu:/system` cgroup to 4 shares (a 2,500:1 ratio)
/// until the system goes idle. On the real unit these peripherals are separate silicon that never
/// waits on the SoC's scheduler; keeping their guest daemons out of `cpu:/system` prevents
/// priority inversion when a `cpu:/luc` service blocks on an I2C, VUC, LVDS or chip-link
/// transfer.
fn hardware_unit(description: &str, order: &str, service: &str) -> String {
    format!(
        "\
[Unit]
Description={description}
DefaultDependencies=no
{order}[Service]
ControlGroup=cpu:/
Nice={HARDWARE_NICE}
{service}"
    )
}

/// The unit of an emulated part's guest daemon, `exec`: a [`hardware_unit`] that tells systemd
/// when it is ready (`Type=notify`), and is restarted on failure a second apart so a part that
/// can't come up doesn't spin.
fn daemon_unit(description: &str, order: &str, exec: &str) -> String {
    hardware_unit(
        description,
        order,
        &format!("Type=notify\nExecStart={exec}\nRestart=on-failure\nRestartSec=1\n"),
    )
}

/// Allows non-root firmware clients (such as HMI and navigation services running as
/// `stdOVIPuser`) to open the virtio-gpu DRM render node when host-GPU acceleration is active,
/// and `/dev/fb0` when `GenKit` presents LVDS2 frames via fbdev-EGL.
const DRM_UDEV_RULE: &str = "etc/udev/rules.d/60-nac-emu-drm.rules";
const DRM_ACCESS: &str = "\
# nac-emu: allow client graphics (soft-gpu / Mesa virgl and fbdev-EGL LVDS2) to open GPU/fb nodes
SUBSYSTEM==\"drm\", KERNEL==\"renderD*\", MODE=\"0666\"
SUBSYSTEM==\"graphics\", KERNEL==\"fb0\", MODE=\"0666\"
";

/// The unit's debug console is its first UART, `ttymxc0`: the firmware's debug target starts a
/// getty there (`serial-getty@ttymxc0.service`, 20 s after boot) and some tools write to it. The
/// emulated board's first UART is `ttyS0` on x86-64 and `ttyAMA0` on arm64; udev gives it the
/// unit's name as well, so the firmware's console services work unchanged.
const CONSOLE_UDEV_RULE: &str = "etc/udev/rules.d/60-nac-emu-console.rules";
const CONSOLE_ALIAS: &str = "\
# nac-emu: the emulated board's system console is the unit's debug UART
SUBSYSTEM==\"tty\", KERNEL==\"ttyS0|ttyAMA0\", SYMLINK+=\"ttymxc0\"
";

/// The firmware's template for serial consoles; its `ttymxc0` instance is the debug console.
const SERIAL_GETTY: &str = "lib/systemd/system/serial-getty@.service";
const CONSOLE_GETTY: &str = "serial-getty@ttymxc0.service";

/// The debug console's getty logs root in right away, where the unit asks for a login. It
/// starts as on the unit, from the firmware's debug timer; the kernel's and systemd's messages
/// come before it anyway. (Starting it earlier from `local-fs.target`, like the units below,
/// would need it without default dependencies: a target is ordered after the units it wants, and
/// those are ordered after `basic.target`, a cycle systemd breaks by dropping `local-fs.target`.)
/// The line is local (`-L`, no carrier detect, as a three-wire UART has none), so other programs
/// can open it too, such as the firmware's `ft3_dlt2uart.sh`. getty's last argument sets `TERM`
/// for the login: the terminal of the virtual dashboard, which emulates an xterm.
const CONSOLE_GETTY_DROP_IN: &str = "\
[Unit]
After=dev-ttymxc0.device
[Service]
ExecStart=
ExecStart=-/sbin/getty -L -n -l /usr/lib/nac-emu/autologin 115200 %I xterm
";

/// The console getty's login program: the firmware's `login`, told that root is authenticated.
/// (BusyBox's getty passes no arguments a login program could use for this.)
const AUTOLOGIN: &str = "\
#!/bin/sh
exec /bin/login -f root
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
/// The firmware's memory sysctl file (`vm.lowmem_reserve_ratio` and `fs.mqueue.msgsize_max`).
const MEMORY_SYSCTL: &str = "etc/sysctl.d/00-memory.conf";

/// The touchscreen output on the left half of the 1600×480 virtio-gpu framebuffer. The right
/// half `(800, 0, 800, 480)` belongs to the cluster LVDS2 feed, which `GenKit` writes directly
/// via Vivante fbdev-EGL (`soft-gpu`) without going through the Wayland compositor. Leave
/// the background to the firmware so the HMI controls the welcome screen.
const COMPOSITOR_OUTPUTS: &str = "
# nac-emu: touchscreen on the left half of /dev/fb0; right half is LVDS2 (fbdev-EGL)
output-0-viewport = 0, 0, 800, 480
";

/// A firmware file the emulation can't apply its changes to.
#[derive(Debug, thiserror::Error)]
pub enum EmulationError {
    #[error("reading {path:?} from the root filesystem")]
    Read { path: PathBuf, source: io::Error },
    #[error("repacking {path}")]
    Splash { path: &'static str, source: lzo1x::lzop::FileError },
    #[error("{path}: {problem}")]
    Unexpected { path: &'static str, problem: &'static str },
}

/// Reads a pristine text file relative to `rootfs`, attributing any I/O error to `path`.
pub(super) fn read_pristine(rootfs: &Path, path: &'static str) -> Result<String, EmulationError> {
    std::fs::read_to_string(rootfs.join(path))
        .map_err(|source| EmulationError::Read { path: path.into(), source })
}

/// The emulation's changes to the root filesystem at `rootfs` — the pristine tree, which edits
/// of firmware files start from — relative to its root.
/// A pending language calibration adds a one-boot phase before the normal startup.
pub fn overlay(rootfs: &Path, install_language: bool) -> Result<Layout, EmulationError> {
    let pristine = |path: &'static str| read_pristine(rootfs, path);
    let file = Attr::root(0o644);
    let mut layout = Layout::new()
        .file(splash::SCREEN, splash::for_framebuffer(rootfs)?, file.clone())
        // The compositor composites in software: no GPU to wait for, and the software output
        // plugin (from nac-init's payload) driving the touchscreen output.
        .file(WAYLAND_DROP_IN, without_gpu_wait(&pristine(WAYLAND_DROP_IN)?)?, file.clone())
        .file(COMPOSITOR_CONF, software_outputs(&pristine(COMPOSITOR_CONF)?)?, file.clone())
        // CarPlay's and Android Auto's picture: software decoding and Wayland-SHM presentation
        // in the Cinemo media engine. CarPlay signs what the authentication chip expects.
        .file(
            media::CINEMO_CLASSES,
            media::sha256_carplay(&media::software_video(&pristine(media::CINEMO_CLASSES)?)?)?,
            file.clone(),
        )
        // Drop the ARM32 zone reserve ratio so x86-64 keeps the kernel's own defaults.
        .file(MEMORY_SYSCTL, without_arm_lowmem_reserve(&pristine(MEMORY_SYSCTL)?)?, file.clone())
        // Root login without a password: the firmware's own "open" variant of the account
        // database, which the unit itself switches to for development access.
        .symlink("etc/passwd", format!("/{}", crate::accounts::PASSWD_INACTIVE))
        .file(CONSOLE_UDEV_RULE, CONSOLE_ALIAS, file.clone())
        .file(DRM_UDEV_RULE, DRM_ACCESS, file.clone())
        .file(
            format!("{UNITS}/{CONSOLE_GETTY}.d/nac-emu.conf"),
            CONSOLE_GETTY_DROP_IN,
            file.clone(),
        )
        .file("usr/lib/nac-emu/autologin", AUTOLOGIN, Attr::root(0o755))
        .file(format!("{UNITS}/nac-emu-shell.service"), SHELL_SERVICE, file.clone())
        .file(format!("{UNITS}/mnt-host.mount"), host_share_mount(), file.clone())
        .dir("mnt/host", Attr::root(0o755))
        // Lets scripts and services tell that they run emulated.
        .file("etc/nac-emu", "nac-emu\n", file);
    for wanted in ["nac-emu-shell.service", "mnt-host.mount"] {
        layout = layout.symlink(
            format!("{UNITS}/local-fs.target.wants/{wanted}"),
            format!("/{UNITS}/{wanted}"),
        );
    }
    // The vehicle controller and the lifecycle manager.
    layout = lifecycle::overlay(layout);
    layout = lifecycle::operational_overlay(layout);
    // The touchscreen's LVDS back-channel: /dev/lvds_ts and the touch input devices.
    layout = lvds::overlay(layout);
    if install_language {
        layout = language::overlay(layout);
    }
    // The GNSS receiver at the far end of its wires, and the inertial sensors' motion.
    layout = positioning::overlay(layout);
    // The Dirana3 (AM/FM tuners, audio DSP) on its I2C bus.
    layout = dirana::overlay(layout);
    // The Apple authentication chip on its I2C bus.
    layout = mfi::overlay(layout, &pristine(mfi::MMS_CONF)?)?;
    // The Bluetooth and Wi-Fi chip's link to the host.
    layout = connectivity::overlay(layout);
    // The cable of the unit's USB gadget.
    layout = usb::overlay(layout);
    // Rooted SSH/SFTP daemon, persistent host key preparation, terminfo and ConnMan filter.
    layout = ssh::overlay(layout, rootfs)?;
    // The map image, where the machine has one.
    layout = maps::overlay(layout, maps::Placement::Production);
    if !rootfs.join(SERIAL_GETTY).is_file() {
        return Err(EmulationError::Unexpected {
            path: SERIAL_GETTY,
            problem: "missing: the debug console's getty comes from it",
        });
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

/// Software compositing (`sw-output` instead of `viv-output`) on the touchscreen's single
/// Wayland output, arranged by [`COMPOSITOR_OUTPUTS`]. The cluster LVDS2 feed uses the other
/// half of `/dev/fb0` directly via fbdev-EGL.
fn software_outputs(conf: &str) -> Result<String, EmulationError> {
    let unexpected = |problem| EmulationError::Unexpected { path: COMPOSITOR_CONF, problem };
    let (mut plugin, mut fb) = (false, false);
    let mut edited = String::new();
    for line in conf.lines() {
        let (key, _) = line.split_once('=').unwrap_or((line, ""));
        let key = key.trim();
        if key == "plugin" && line.contains("viv-output") {
            edited.push_str(&line.replace("viv-output", "sw-output"));
            plugin = true;
        } else {
            if key == "fb" {
                fb = true;
            }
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

/// Drop `vm.lowmem_reserve_ratio` from [`MEMORY_SYSCTL`] so the guest kernel keeps its own
/// compiled-in zone defaults (`256 32 0` on x86-64 without `CONFIG_ZONE_DMA`).
///
/// The firmware sets `4 1` for 32-bit ARM (`Normal` + `HighMem`). On x86-64 q35, RAM above
/// 2 GiB sits above the PCI hole in `Normal` while 0–2 GiB is `DMA32`, so ratio `4` locks away a
/// quarter of `Normal` (~494 MiB on a 4 GiB VM) inside `DMA32`. Editing `00-memory.conf` directly
/// rather than adding a later `sysctl.d` drop-in also avoids systemd 204's first-wins parser
/// ignoring later assignments and works on any architecture or `CONFIG_ZONE_DMA` setting.
fn without_arm_lowmem_reserve(conf: &str) -> Result<String, EmulationError> {
    let mut removed = false;
    let mut edited = String::new();
    for line in conf.lines() {
        let key = line.split_once('=').map(|(k, _)| k.trim());
        if key == Some("vm.lowmem_reserve_ratio") {
            removed = true;
            continue;
        }
        edited.push_str(line);
        edited.push('\n');
    }
    if !removed {
        return Err(EmulationError::Unexpected {
            path: MEMORY_SYSCTL,
            problem: "no vm.lowmem_reserve_ratio line",
        });
    }
    Ok(edited)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::layout::Node;

    #[test]
    fn a_daemon_unit_is_ordered_ready_on_notify_and_restarted() {
        let unit = daemon_unit("a part", "Before=b.service\n", "/usr/lib/nac-emu/partd");
        assert_eq!(
            unit,
            "[Unit]\nDescription=a part\nDefaultDependencies=no\nBefore=b.service\n\
             [Service]\nControlGroup=cpu:/\nNice=-10\nType=notify\n\
             ExecStart=/usr/lib/nac-emu/partd\nRestart=on-failure\nRestartSec=1\n"
        );
    }

    #[test]
    fn every_hardware_daemon_runs_in_the_root_cpu_cgroup_at_elevated_priority() {
        let non_hardware = [
            "nac-emu-shell.service",
            "nac-emu-maps.service",
            language::INSTALLER,
            lifecycle::OPERATIONAL_UNIT,
        ];
        let layout = overlay();
        let mut checked = Vec::new();
        for (path, node, _) in layout.iter() {
            let Some(name) = path.strip_prefix(UNITS).ok().and_then(|p| p.to_str()) else {
                continue;
            };
            if !name.starts_with("nac-emu-")
                || !name.ends_with(".service")
                || non_hardware.contains(&name)
            {
                continue;
            }
            let Node::File(bytes) = node else {
                panic!("{name} is not a regular file");
            };
            let text = String::from_utf8(bytes.clone()).unwrap();
            assert!(text.contains("[Service]\nControlGroup=cpu:/\nNice=-10\n"), "{name}:\n{text}");
            checked.push(name.to_owned());
        }
        checked.sort();
        assert_eq!(
            checked,
            [
                "nac-emu-csr.service",
                "nac-emu-dirana.service",
                "nac-emu-gnss.service",
                "nac-emu-lvds.service",
                "nac-emu-mfi.service",
                "nac-emu-usb.service",
                "nac-emu-vuc.service",
            ]
        );
    }

    const DROP_IN: &str = "[Service]\n\
                           # wait for /dev/galcore\n\
                           ExecStartPre=/bin/sh -c \"poll /dev/galcore; chown /dev/fb0\"\n\
                           ExecStartPost=/bin/ls -l /dev/galcore\n\
                           Nice=-5\n";
    const CONF: &str = "fb = /dev/fb0\n# comment\ninput[1] = /dev/input/localgestures0\n\
                        plugin = ivi, viv-output, xkb\n";
    const MEMORY_CONF: &str = "# Copyright (C) 2014 Continental Automotive Systems, Inc.\n\
                               vm.lowmem_reserve_ratio = 4 1\n\
                               fs.mqueue.msgsize_max = 32768\n";

    /// The firmware files the overlay starts from, in their expected shape.
    const FIRMWARE: [(&str, &str); 10] = [
        (WAYLAND_DROP_IN, DROP_IN),
        (COMPOSITOR_CONF, CONF),
        (media::CINEMO_CLASSES, media::SAMPLE_CLASSES),
        (mfi::MMS_CONF, mfi::SAMPLE_CONF),
        (MEMORY_SYSCTL, MEMORY_CONF),
        (SERIAL_GETTY, "[Unit]\n"),
        (ssh::CONNMAN_SERVICE, ssh::SAMPLE_CONNMAN),
        (crate::accounts::PASSWD_INACTIVE, ssh::SAMPLE_PASSWD),
        (crate::accounts::GROUP_INACTIVE, ssh::SAMPLE_GROUP),
        (ssh::PROFILE, ssh::SAMPLE_PROFILE),
    ];

    /// The overlay for a root filesystem holding `files`.
    fn overlay_of(
        files: &[(&str, &str)],
        install_language: bool,
    ) -> Result<Layout, EmulationError> {
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        let call = CALLS.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("nac-emulation-{}-{call}", std::process::id()));
        for (path, text) in files {
            let path = dir.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        splash::write_sample(&dir);
        let layout = super::overlay(&dir, install_language);
        std::fs::remove_dir_all(dir).unwrap();
        layout
    }

    fn overlay() -> Layout {
        overlay_of(&FIRMWARE, false).unwrap()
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
    fn the_compositor_drives_only_the_touchscreen_output_in_software() {
        let edited = software_outputs(CONF).unwrap();
        assert!(edited.starts_with(
            "fb = /dev/fb0\n# comment\ninput[1] = /dev/input/localgestures0\n\
             plugin = ivi, sw-output"
        ));
        assert!(edited.ends_with(COMPOSITOR_OUTPUTS));
        assert!(!edited.contains("output-1-"));
        assert!(software_outputs("fb = /dev/fb0\nplugin = ivi\n").is_err());
        assert!(software_outputs("plugin = viv-output\n").is_err());
    }

    #[test]
    fn the_compositor_preserves_the_commented_background() {
        let edited = software_outputs(&format!("{CONF}#background = wallpaper.png\n")).unwrap();
        assert!(edited.contains("#background = wallpaper.png\n"));
        assert!(!edited.lines().any(|line| line.trim_start().starts_with("background")));
    }

    #[test]
    fn memory_sysctl_drops_arm_lowmem_reserve_and_keeps_other_settings() {
        let input = "# comment mentioning vm.lowmem_reserve_ratio = 4 1\n\
                     vm.lowmem_reserve_ratio = 4 1\n\
                     fs.mqueue.msgsize_max = 32768\n";
        let edited = without_arm_lowmem_reserve(input).unwrap();
        assert_eq!(
            edited,
            "# comment mentioning vm.lowmem_reserve_ratio = 4 1\n\
             fs.mqueue.msgsize_max = 32768\n"
        );
        assert!(matches!(
            without_arm_lowmem_reserve("fs.mqueue.msgsize_max = 32768\n"),
            Err(EmulationError::Unexpected { path: MEMORY_SYSCTL, .. })
        ));
    }

    #[test]
    fn edits_start_from_the_pristine_files() {
        let layout = overlay();
        let Some(Node::File(conf)) = node(&layout, COMPOSITOR_CONF) else { panic!() };
        assert_eq!(String::from_utf8(conf).unwrap(), software_outputs(CONF).unwrap());
        let Some(Node::File(cinemo)) = node(&layout, media::CINEMO_CLASSES) else { panic!() };
        assert_eq!(
            String::from_utf8(cinemo).unwrap(),
            media::sha256_carplay(&media::software_video(media::SAMPLE_CLASSES).unwrap()).unwrap()
        );
        let Some(Node::File(sysctl)) = node(&layout, MEMORY_SYSCTL) else { panic!() };
        assert_eq!(
            String::from_utf8(sysctl).unwrap(),
            without_arm_lowmem_reserve(MEMORY_CONF).unwrap()
        );
        let missing = super::overlay(Path::new("/nonexistent"), false);
        assert!(matches!(missing, Err(EmulationError::Read { .. })));
    }

    #[test]
    fn only_a_calibration_boot_overrides_the_startup_target() {
        let normal = overlay();
        let install = overlay_of(&FIRMWARE, true).unwrap();
        for path in [
            &format!("{UNITS}/default.target"),
            &format!("{UNITS}/{}", language::STARTER),
            &format!("{UNITS}/{}", language::INSTALLER),
            language::PROGRAM,
        ] {
            assert!(node(&normal, path).is_none());
            assert!(matches!(node(&install, path), Some(Node::File(_))));
        }
    }

    #[test]
    fn every_enabled_unit_is_provided() {
        let layout = overlay();
        let wants = Path::new(UNITS).join("local-fs.target.wants");
        for (path, link, _) in layout.iter().filter(|(p, ..)| p.parent() == Some(wants.as_path())) {
            let Node::Symlink(target) = link else { panic!("{path:?} is not a link") };
            let unit = target.strip_prefix("/").unwrap();
            let Some(Node::File(text)) = node(&layout, unit) else { panic!("{unit:?} missing") };
            // `local-fs.target` is ordered after what it wants: anything with default
            // dependencies (after `basic.target`) would make a cycle.
            let text = String::from_utf8(text).unwrap();
            assert!(text.contains("DefaultDependencies=no"), "{unit:?} would make a cycle");
        }
    }

    #[test]
    fn the_debug_console_is_the_system_console_with_a_root_login() {
        let layout = overlay();
        let Some(Node::File(rule)) = node(&layout, CONSOLE_UDEV_RULE) else { panic!() };
        let rule = String::from_utf8(rule).unwrap();
        assert!(rule.contains(r#"KERNEL=="ttyS0|ttyAMA0", SYMLINK+="ttymxc0""#));
        let drop_in = Path::new(UNITS).join(format!("{CONSOLE_GETTY}.d/nac-emu.conf"));
        let Some(Node::File(drop_in)) = node(&layout, drop_in) else { panic!() };
        let drop_in = String::from_utf8(drop_in).unwrap();
        assert!(
            drop_in
                .contains("ExecStart=\nExecStart=-/sbin/getty -L -n -l /usr/lib/nac-emu/autologin")
        );
        let autologin = layout.iter().find(|(p, ..)| *p == Path::new("usr/lib/nac-emu/autologin"));
        assert_eq!(autologin.unwrap().2.mode, 0o755);
    }

    #[test]
    fn drm_render_nodes_are_accessible_to_non_root_clients() {
        let layout = overlay();
        let Some(Node::File(drm)) = node(&layout, DRM_UDEV_RULE) else { panic!() };
        let drm = String::from_utf8(drm).unwrap();
        assert!(drm.contains(r#"KERNEL=="renderD*", MODE="0666""#));
        assert!(drm.contains(r#"KERNEL=="fb0", MODE="0666""#));
    }

    #[test]
    fn a_firmware_without_the_serial_getty_is_reported() {
        let files: Vec<_> =
            FIRMWARE.into_iter().filter(|&(path, _)| path != SERIAL_GETTY).collect();
        let result = overlay_of(&files, false);
        assert!(matches!(result, Err(EmulationError::Unexpected { path: SERIAL_GETTY, .. })));
    }

    /// The firmware handles failures as shipped: no unit masked, the node health monitor's
    /// settings (which node restarts it grants) untouched.
    #[test]
    fn failures_are_handled_by_the_firmware_as_shipped() {
        let layout = overlay();
        let null = Node::Symlink(PathBuf::from("/dev/null"));
        assert!(layout.iter().all(|(_, node, _)| *node != null));
        assert_eq!(node(&layout, "etc/node-health-monitor.conf"), None);
    }

    /// The legacy record (what the overlay installed before records were kept) is well-formed,
    /// and the console unit retired before records were kept is no longer declared, so the
    /// record takes it back (retracting removes only entries no longer declared, see
    /// `manifest`'s tests).
    #[test]
    fn the_legacy_record_takes_back_what_the_overlay_no_longer_declares() {
        let _ = crate::manifest::Manifest::legacy();
        let console = format!("{UNITS}/nac-emu-console.service");
        assert_eq!(node(&overlay(), &console), None);
    }

    #[test]
    fn the_overlay_resolves_with_root_ownership_only() {
        let accounts = crate::Accounts::parse("root::0:0::/:/bin/sh\n", "root:x:0:\n");
        assert!(overlay().resolve(&accounts).is_ok());
    }
}
