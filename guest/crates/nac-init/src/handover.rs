//! Handing the machine to the firmware, as the unit's kernel initramfs does.
//!
//! On the unit the bootloader starts the main kernel with an initramfs of its own (the update's
//! `kernel.nbx`, "earlyaudio"). Its init mounts `/dev`, `/proc`, `/sys` and tmpfs on `/tmp`,
//! `/run` and `/dev/shm`, starts the DSP's boot (`avDiranaBoot.exe`, which stays running), mounts
//! the root filesystem the last `root=` names, moves its mounts into it and switches to `init=`
//! (by default `/sbin/init`, the firmware's `early-init`). The firmware relies on what it left:
//! `early-init` starts D-Bus before systemd mounts anything, moves `avDiranaBoot` into its
//! control group and links the DSP's pipe `/dev/dirana_boot.pipe` into `/run/audio`.
//!
//! `nac-init` does the same, in the same mounts and with the script's plain mount options, with
//! two differences that follow from the emulator having the firmware's root filesystem but not
//! the kernel's initramfs: the DSP's boot is the root filesystem's `avDiranaBoot.exe` (the same
//! file as the initramfs'), started once the root is switched to; and before it, the emulated
//! hardware powers on: every program the payload installs in [`POWER_ON_DIR`] runs (see there).

use std::fs;
use std::io;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::thread;
use std::time::{Duration, Instant};

use nac_image::boot::POWER_ON_DIR;
use nac_image::bootloader::{BootMode, CommandLine};
use nac_image::update::System;

use crate::{log, sys};

/// The update system's init, which the update kernel starts from its initramfs.
const UPDATE_SYSTEM_INIT: &str = "/init";

/// The DSP's boot, as the unit's initramfs starts it.
const EARLY_AUDIO: &str = "/usr/bin/avDiranaBoot.exe";
const EARLY_AUDIO_ARGS: [&str; 8] =
    ["-t", "DIRANA3", "-p", "/dev/dirana_boot.pipe", "-r", "32000", "-d", "500"];

/// How long a power-on program may take before the boot goes on without it.
const POWER_ON_DEADLINE: Duration = Duration::from_secs(10);

/// The tmpfs mounts of the initramfs, and the file each gets to tell the firmware who mounted
/// it. The script also moves `/dev/shm` on its own after `/dev`; it has gone along with `/dev`
/// by then.
const TMPFS: [(&str, Option<&str>); 3] =
    [("/tmp", Some("tmp")), ("/run", Some("run")), ("/dev/shm", None)];

/// What the start hands the firmware: the system the bootloader started, checked against what
/// this machine holds.
#[derive(Debug)]
pub struct Handover {
    /// The system the start boots.
    pub system: System,
    /// The program that replaces `nac-init`: for the vehicle system `init=`, by default
    /// `/sbin/init`; for the update system its initramfs' `/init`, which the update kernel
    /// starts.
    init: String,
}

impl Handover {
    /// The handover the kernel command line asks for. The machine holds the vehicle system and
    /// the update system (for an update and for the factory's initial loading); the test
    /// software's start is refused.
    pub fn of(line: &CommandLine) -> Result<Self, String> {
        match line.boot_mode() {
            Some(BootMode::Normal) => {
                Ok(Self { system: System::Production, init: line.init().to_owned() })
            }
            Some(BootMode::Update) => {
                Ok(Self { system: System::Update, init: UPDATE_SYSTEM_INIT.to_owned() })
            }
            // The update system too, which the bootloader starts into another target.
            Some(BootMode::FactoryLoad) => {
                Ok(Self { system: System::FactoryLoading, init: UPDATE_SYSTEM_INIT.to_owned() })
            }
            Some(mode) => Err(format!("{mode} start: the emulator doesn't start that system")),
            None => Err("the command line names no start (root=, boot_inf=)".to_owned()),
        }
    }
}

/// Mounts the initramfs' filesystems: `/proc`, `/sys`, `/dev`, then tmpfs on `/tmp`, `/run` and
/// `/dev/shm` (the semaphores'), marked as the unit's initramfs marks them.
pub fn mount_filesystems() -> io::Result<()> {
    for (fstype, target) in [("proc", "/proc"), ("sysfs", "/sys"), ("devtmpfs", "/dev")] {
        fs::create_dir_all(target)?;
        sys::mount(fstype, Path::new(target), Some(fstype), 0, None)?;
    }
    for (target, marker) in TMPFS {
        fs::create_dir_all(target)?;
        sys::mount("tmpfs", Path::new(target), Some("tmpfs"), 0, None)?;
        if let Some(marker) = marker {
            fs::write(Path::new(target).join("mounted_by_initramfs"), format!("{marker}\n"))?;
        }
    }
    Ok(())
}

/// Makes `root` the root filesystem, like busybox's `switch_root` after the unit's initramfs
/// moved its mounts into it: `/tmp`, `/sys`, `/proc`, `/dev` (with `/dev/shm`) and `/run` move
/// along. The initramfs' `init` and payload folder are freed; the running binary stays mapped
/// until the exec.
pub fn switch_root(root: &Path, init: &Path, payload_dir: &Path) -> io::Result<()> {
    let _ = fs::remove_file(init);
    let _ = fs::remove_dir_all(payload_dir);
    for mount in ["/tmp", "/sys", "/proc", "/dev", "/run"] {
        let target = root.join(mount.trim_start_matches('/'));
        sys::mount(mount, &target, None, sys::MS_MOVE, None)?;
    }
    fs::write(root.join("tmp/moved_tmp_dir"), "\n")?;
    fs::write(root.join("run/moved_run_dir"), "\n")?;
    std::env::set_current_dir(root)?;
    sys::mount(".", Path::new("/"), None, sys::MS_MOVE, None)?;
    sys::chroot(Path::new("."))?;
    std::env::set_current_dir("/")
}

/// Starts the firmware in the switched-to root: powers on the emulated hardware, starts the
/// DSP's boot as the main kernel's initramfs does, and replaces this process with the
/// firmware's init. Returns only if that fails.
pub fn start_firmware(handover: &Handover) -> io::Error {
    power_on();
    // The update kernel's initramfs is the update system itself, without the early audio.
    if handover.system == System::Production {
        start_early_audio();
    }
    let init = &handover.init;
    log!("starting {init}");
    // As switch_root starts it: no arguments; the kernel's environment is inherited.
    let err = Command::new(init).exec();
    io::Error::other(format!("cannot run {init}: {err}"))
}

/// Runs the programs of [`POWER_ON_DIR`] in name order, each to its end or to
/// [`POWER_ON_DEADLINE`]. A peripheral that doesn't come up leaves the unit booting without it.
fn power_on() {
    let mut programs: Vec<PathBuf> = match fs::read_dir(POWER_ON_DIR) {
        Ok(entries) => entries.filter_map(|entry| entry.ok().map(|entry| entry.path())).collect(),
        Err(err) if err.kind() == io::ErrorKind::NotFound => return,
        Err(err) => {
            log!("power-on: {POWER_ON_DIR}: {err}");
            return;
        }
    };
    programs.sort();
    for program in programs {
        let name = program.display();
        match Command::new(&program).spawn().and_then(finish_in_time) {
            Ok(Some(status)) if status.success() => log!("power-on: {name} is up"),
            Ok(Some(status)) => log!("power-on: {name} failed ({status})"),
            Ok(None) => log!("power-on: {name} took longer than {POWER_ON_DEADLINE:?}: stopped"),
            Err(err) => log!("power-on: cannot run {name}: {err}"),
        }
    }
}

/// Waits for `child` up to [`POWER_ON_DEADLINE`]; kills it after that (`None`).
fn finish_in_time(mut child: Child) -> io::Result<Option<std::process::ExitStatus>> {
    let started = Instant::now();
    while started.elapsed() < POWER_ON_DEADLINE {
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status));
        }
        thread::sleep(Duration::from_millis(20));
    }
    child.kill()?;
    child.wait()?;
    Ok(None)
}

/// Starts the DSP's boot in the background, as the unit's initramfs does.
fn start_early_audio() {
    let started = fs::create_dir_all("/tmp/audio")
        .and_then(|()| Command::new(EARLY_AUDIO).args(EARLY_AUDIO_ARGS).spawn());
    match started {
        Ok(child) => log!("early audio: {EARLY_AUDIO} started (pid {})", child.id()),
        Err(err) => log!("early audio: cannot start {EARLY_AUDIO}: {err}"),
    }
}
