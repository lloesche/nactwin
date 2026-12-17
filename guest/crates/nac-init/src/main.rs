//! nac-init: PID 1 of the emulator's initramfs.
//!
//! The host gives the machine the firmware's root filesystem image (a read-only disk) and a
//! "NAND" disk; everything else happens here, at every boot:
//!
//! 1. expose the NAND disk as MTD (block2mtd, in the image's flash geometry); on first boot
//!    erase it, and attach UBI, which formats it;
//! 2. create the UBI volumes where missing: `overlay` (the writable layer), `rootfs` (a copy of
//!    the image, refreshed when the image changes) and the firmware's writable partitions under
//!    the ids it mounts them by (`ubi0_17`, `ubi0_60`), populated on first use;
//! 3. mount the rootfs read-only under an overlayfs, apply the emulation overlay and the host's
//!    payload into it;
//! 4. switch into it and run the firmware's init, as `/sbin/init` would on the unit.
//!
//! Progress goes to the console; a fatal error stops the boot with a message instead of
//! letting the kernel panic and reboot.

mod nand;
mod payload;
mod rootfs;
mod sys;
mod ubi;

use std::error::Error;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use nac_image::materialize::{Directory, Report};
use nac_image::{Accounts, Partition, emulation};

use crate::nand::{Geometry, Mtd};
use crate::ubi::{Ubi, Volume};

/// Logs a line to the console.
#[macro_export]
macro_rules! log {
    ($($arg:tt)*) => { eprintln!("nac-init: {}", format_args!($($arg)*)) };
}

/// Serials the host gives the virtio disks (see `nac-emu`).
const ROOTFS_DISK: &str = "nac-rootfs";
const NAND_DISK: &str = "nac-nand";
const MTD_NAME: &str = "nac-nand";

/// The writable layer of the root filesystem: `upper/` and `work/` of the overlayfs, and the
/// stamp of the image in the rootfs volume.
const OVERLAY_VOLUME: (u32, &str, u64) = (1, "overlay", 256 << 20);
/// Sizes of the firmware's writable partitions.
const PARTITIONS: [(Partition, u64); 2] =
    [(Partition::PERSIST, 64 << 20), (Partition::RW_DATA, 128 << 20)];

/// Mount points inside the initramfs.
const LOWER: &str = "/lower";
const STATE: &str = "/state";
const NEW_ROOT: &str = "/newroot";
const SCRATCH: &str = "/volume";
/// Guest files from the host.
const PAYLOAD: &str = "/payload";

/// The firmware's own init, started the way the unit's boot does it.
const FIRMWARE_INIT: &str = "/usr/bin/early-init";

fn main() {
    let started = Instant::now();
    if let Err(err) = boot() {
        halt(err.as_ref());
    }
    log!("prepared in {:.1}s, starting {FIRMWARE_INIT}", started.elapsed().as_secs_f32());
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let err = Command::new(FIRMWARE_INIT).args(args).exec();
    halt(&io::Error::other(format!("cannot run {FIRMWARE_INIT}: {err}")));
}

fn boot() -> Result<(), Box<dyn Error>> {
    mount_kernel_filesystems().context("mounting /proc, /sys and /dev")?;

    let rootfs_disk = nand::find_disk(ROOTFS_DISK, Duration::from_secs(5))?;
    let nand_disk = nand::find_disk(NAND_DISK, Duration::from_secs(5))?;
    let geometry = read_geometry(&rootfs_disk)
        .context(format!("reading the rootfs image's geometry from {}", rootfs_disk.display()))?;
    log!(
        "NAND {}: {} KiB eraseblocks, {} byte pages (from the rootfs image on {})",
        nand_disk.display(),
        geometry.eraseblock >> 10,
        geometry.page,
        rootfs_disk.display()
    );

    let ubi = attach_nand(&nand_disk, geometry).context("attaching the NAND")?;

    let (id, name, bytes) = OVERLAY_VOLUME;
    let (overlay, _) = ensure_volume(&ubi, id, name, bytes)?;
    let state = Path::new(STATE);
    mount_ubifs(&overlay, state, 0).context("mounting the overlay volume")?;
    for dir in ["upper", "work"] {
        fs::create_dir_all(state.join(dir)).context(format!("creating {STATE}/{dir}"))?;
    }

    let rootfs = rootfs::sync(&ubi, &rootfs_disk, &state.join("rootfs.stamp"))
        .context("copying the root filesystem image into the NAND")?;
    mount_ubifs(&rootfs, Path::new(LOWER), sys::MS_RDONLY).context("mounting the rootfs volume")?;
    let accounts = Accounts::from_rootfs(LOWER).context("reading the firmware's accounts")?;

    for (partition, bytes) in PARTITIONS {
        provision(&ubi, partition, bytes, &accounts)
            .context(format!("preparing the {} partition", partition.name))?;
    }

    let root = Path::new(NEW_ROOT);
    fs::create_dir_all(root).context(format!("creating {NEW_ROOT}"))?;
    let layers = format!("lowerdir={LOWER},upperdir={STATE}/upper,workdir={STATE}/work");
    sys::mount("overlay", root, Some("overlay"), 0, Some(&layers))
        .context("mounting the overlay root")?;
    let overlay = emulation::overlay(Path::new(LOWER))?;
    report("emulation overlay", &overlay.materialize(&accounts, &mut Directory::new(root))?);
    let payload = payload::layout(Path::new(PAYLOAD)).context("reading the payload")?;
    report("payload", &payload.materialize(&accounts, &mut Directory::new(root))?);

    // early-init starts D-Bus before systemd, which would then mount fresh tmpfs over /run and
    // /tmp and hide the bus socket and pid file. systemd keeps existing mounts.
    sys::mount("tmpfs", &root.join("run"), Some("tmpfs"), nosuid_nodev(), Some("mode=0755"))
        .and_then(|()| {
            let tmp = root.join("tmp");
            sys::mount("tmpfs", &tmp, Some("tmpfs"), sys::MS_STRICTATIME, Some("mode=1777"))
        })
        .context("mounting /run and /tmp")?;

    // The NAND's writes pass through the guest's page cache of its disk: make this boot's
    // preparation durable now, and have later writes reach the image within seconds rather
    // than the kernel's default half minute, so stopping the machine loses little.
    sys::sync();
    fs::write("/proc/sys/vm/dirty_expire_centisecs", "300")
        .and_then(|()| fs::write("/proc/sys/vm/dirty_writeback_centisecs", "100"))
        .context("shortening the writeback delay")?;

    switch_root(root).context("switching to the new root")?;
    Ok(())
}

fn read_geometry(disk: &Path) -> io::Result<Geometry> {
    let mut superblock = vec![0; 4096];
    io::Read::read_exact(&mut fs::File::open(disk)?, &mut superblock)?;
    Geometry::of_ubifs_image(&superblock)
}

fn mount_kernel_filesystems() -> io::Result<()> {
    let device_nodes = sys::MS_NOSUID;
    for (fstype, target, flags) in [
        ("proc", "/proc", nosuid_nodev()),
        ("sysfs", "/sys", nosuid_nodev()),
        ("devtmpfs", "/dev", device_nodes),
    ] {
        fs::create_dir_all(target)?;
        sys::mount(fstype, Path::new(target), Some(fstype), flags, None)?;
    }
    Ok(())
}

/// Exposes the NAND disk as MTD, erases it on first boot and attaches UBI.
fn attach_nand(disk: &Path, geometry: Geometry) -> Result<Ubi, Box<dyn Error>> {
    let blank = nand::is_blank(disk).context(format!("reading {}", disk.display()))?;
    let mtd = Mtd::attach(disk, MTD_NAME, geometry).context("setting up block2mtd")?;
    if blank {
        log!("NAND is new: erasing {} MiB", mtd.size >> 20);
        mtd.erase_all().context("erasing the NAND")?;
    }
    let ubi = Ubi::attach(&mtd).context(format!("attaching UBI to mtd{}", mtd.index))?;
    let leb = u64::from(geometry.eraseblock - 2 * geometry.page);
    if ubi.leb_size()? != leb {
        return Err(format!(
            "the NAND image was formatted for another flash geometry ({} byte LEBs, the rootfs \
             image needs {leb}): delete the NAND image to start afresh",
            ubi.leb_size()?
        )
        .into());
    }
    log!("UBI attached to mtd{}, {} MiB free", mtd.index, ubi.available()? >> 20);
    Ok(ubi)
}

/// The volume `id`, created when missing. Returns whether it was created.
fn ensure_volume(
    ubi: &Ubi,
    id: u32,
    name: &str,
    bytes: u64,
) -> Result<(Volume, bool), Box<dyn Error>> {
    if let Some(volume) = ubi.volume(id)? {
        return Ok((volume, false));
    }
    if ubi.available()? < bytes {
        return Err(
            format!("no room on the NAND for the {name} volume: use a larger NAND image").into()
        );
    }
    log!("creating volume ubi0_{id} {name:?} ({} MiB)", bytes >> 20);
    let volume = ubi.create_volume(id, name, bytes).context(format!("creating ubi0_{id}"))?;
    Ok((volume, true))
}

/// Gives a writable partition of the firmware its volume, with the initial layout on first use.
fn provision(
    ubi: &Ubi,
    partition: Partition,
    bytes: u64,
    accounts: &Accounts,
) -> Result<(), Box<dyn Error>> {
    let (volume, _) = ensure_volume(ubi, partition.volume_id, partition.name, bytes)?;
    let scratch = Path::new(SCRATCH);
    // An empty volume gets a fresh UBIFS on its first mount.
    mount_ubifs(&volume, scratch, 0)?;
    if fs::read_dir(scratch)?.next().is_none() {
        let layout = partition.layout().materialize(accounts, &mut Directory::new(scratch))?;
        report(partition.name, &layout);
    }
    sys::umount(scratch, false)?;
    Ok(())
}

fn mount_ubifs(volume: &Volume, target: &Path, flags: libc::c_ulong) -> io::Result<()> {
    fs::create_dir_all(target)?;
    let source = volume.device();
    sys::mount(&source.to_string_lossy(), target, Some("ubifs"), flags, None)
}

fn report(what: &str, report: &Report) {
    let modified: Vec<String> = report
        .modified()
        .map(|(path, change)| format!("/{} ({change:?})", path.display()))
        .collect();
    if modified.is_empty() {
        log!("{what}: up to date");
    } else {
        log!("{what}: {}", modified.join(", "));
    }
}

/// Makes `root` the root filesystem, like busybox's `switch_root`: the initramfs can't be
/// unmounted, so the new root is moved over it. `/dev` moves along; `/proc` and `/sys` are
/// left for the firmware to mount, as on the unit.
fn switch_root(root: &Path) -> io::Result<()> {
    // Free the initramfs' memory; the running binary stays mapped until the exec.
    let _ = fs::remove_file("/init");
    let _ = fs::remove_dir_all(PAYLOAD);
    sys::umount(Path::new("/proc"), true)?;
    sys::umount(Path::new("/sys"), true)?;
    sys::mount("/dev", &root.join("dev"), None, sys::MS_MOVE, None)?;
    std::env::set_current_dir(root)?;
    sys::mount(".", Path::new("/"), None, sys::MS_MOVE, None)?;
    sys::chroot(Path::new("."))?;
    std::env::set_current_dir("/")
}

/// An error with what was being done when it happened.
#[derive(Debug)]
struct Failed {
    what: String,
    source: Box<dyn Error>,
}

impl std::fmt::Display for Failed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.what)
    }
}

impl Error for Failed {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(self.source.as_ref())
    }
}

trait Context<T> {
    fn context(self, what: impl Into<String>) -> Result<T, Failed>;
}

impl<T, E: Into<Box<dyn Error>>> Context<T> for Result<T, E> {
    fn context(self, what: impl Into<String>) -> Result<T, Failed> {
        self.map_err(|err| Failed { what: what.into(), source: err.into() })
    }
}

fn nosuid_nodev() -> libc::c_ulong {
    sys::MS_NOSUID | sys::MS_NODEV
}

/// Stops the boot for good: PID 1 must not exit, and a kernel panic would reboot into the same
/// error.
fn halt(err: &dyn Error) -> ! {
    log!("FATAL: {err}");
    let mut source = err.source();
    while let Some(cause) = source {
        log!("  caused by: {cause}");
        source = cause.source();
    }
    log!("boot halted; fix the problem and restart the machine");
    loop {
        std::thread::sleep(Duration::from_secs(3600));
    }
}
