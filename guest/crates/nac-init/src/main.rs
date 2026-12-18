//! nac-init: PID 1 of the emulator's initramfs.
//!
//! The host gives the machine the firmware's root filesystem image (a read-only disk), a "NAND"
//! disk, an image of the unit's chip created as erased flash, and where the unit has its
//! datastore, an "eMMC" disk, created blank, with the datastore's seed (a read-only disk);
//! everything else happens here, at every boot:
//!
//! 1. have the kernel's `nac-nand` driver present the NAND disk as the unit's NAND, with its
//!    partitions (the firmware's raw partition first), check that the UBI partition holds erased
//!    flash or UBI for the root filesystem image's geometry, and attach UBI, which formats erased
//!    flash;
//! 2. create the UBI volumes where missing: `overlay` (the writable layer), `rootfs` (a copy of
//!    the image, refreshed when the image changes) and the firmware's writable partitions under
//!    the ids it mounts them by (`ubi0_17`, `ubi0_60`), with their initial contents where
//!    missing;
//! 3. partition the eMMC and fill its datastore where that hasn't been done, and give its
//!    devices the unit's names (see [`emmc`]);
//! 4. take back from the overlay's writable layer what an earlier boot's emulation overlay and
//!    payload installed and this boot's no longer declare (see [`nac_image::manifest`]), mount
//!    the rootfs read-only under an overlayfs, apply the emulation overlay and the host's payload
//!    into it;
//! 5. switch into it and run the firmware's init, as `/sbin/init` would on the unit.
//!
//! Progress goes to the console; a fatal error stops the boot with a message instead of
//! letting the kernel panic and reboot.

mod disk;
mod emmc;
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

use nac_image::boot::{NAND_DISK_SERIAL, PAYLOAD_DIR, ROOTFS_DISK_SERIAL};
use nac_image::flash::{Eraseblock, Geometry, UBIFS_SUPERBLOCK_SIZE};
use nac_image::manifest::{Manifest, Origin, Record};
use nac_image::materialize::{Directory, Policy, Report};
use nac_image::nand::Chip;
use nac_image::{Accounts, Layout, Partition, emulation};

use crate::nand::Partitions;
use crate::ubi::{Ubi, Volume};

/// Logs a line to the console.
#[macro_export]
macro_rules! log {
    ($($arg:tt)*) => { eprintln!("nac-init: {}", format_args!($($arg)*)) };
}

/// The writable layer of the root filesystem: `upper/` and `work/` of the overlayfs, and the
/// stamp of the image in the rootfs volume.
const OVERLAY_VOLUME: (u32, &str, u64) = (1, "overlay", 256 << 20);
/// Sizes of the firmware's writable partitions.
const PARTITIONS: [(Partition, u64); 2] =
    [(Partition::PERSIST, 64 << 20), (Partition::RW_DATA, 128 << 20)];

/// Mount points inside the initramfs.
const LOWER: &str = "/lower";
const STATE: &str = "/state";

/// The record, beside the writable layer, of what the emulation overlay and the payload
/// installed into it (a [`Manifest`]).
const INSTALLED: &str = "installed.manifest";
const NEW_ROOT: &str = "/newroot";
const SCRATCH: &str = "/volume";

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

    let rootfs_disk = disk::find_disk(ROOTFS_DISK_SERIAL, Duration::from_secs(5))?;
    let nand_disk = disk::find_disk(NAND_DISK_SERIAL, Duration::from_secs(5))?;
    let chip = nand::chip(&nand_disk)
        .context(format!("reading the NAND image on {}", nand_disk.display()))?;
    log!(
        "NAND {}: {} MiB, {}+{} byte pages, {} KiB eraseblocks",
        nand_disk.display(),
        chip.size() >> 20,
        chip.page,
        chip.oob,
        chip.eraseblock() >> 10
    );
    let geometry = read_geometry(&rootfs_disk)
        .context(format!("reading the rootfs image's geometry from {}", rootfs_disk.display()))?;
    if geometry != chip.geometry() {
        return Err(format!(
            "the rootfs image on {} was made for {} byte pages and {} KiB eraseblocks, not the NAND's",
            rootfs_disk.display(),
            geometry.page,
            geometry.eraseblock >> 10
        )
        .into());
    }

    let ubi = attach_nand(&nand_disk, chip)?;

    let (id, name, bytes) = OVERLAY_VOLUME;
    let overlay = ensure_volume(&ubi, id, name, bytes)?;
    let state = Path::new(STATE);
    mount_ubifs(&overlay, state, 0).context("mounting the overlay volume")?;

    let mut image = rootfs::Image::open(&rootfs_disk)
        .context(format!("reading the rootfs image on {}", rootfs_disk.display()))?;
    let stamp_file = state.join("rootfs.stamp");
    let rootfs = match image.installed(&ubi, &stamp_file)? {
        Some(volume) => {
            log!("rootfs: up to date ({})", image.stamp());
            volume
        }
        None => {
            log!("rootfs: not installed, incomplete or another image: installing");
            // The writable layer's changes were made against the previous image.
            clear_writable_layer(state).context("clearing the overlay's writable layer")?;
            image
                .install(&ubi, &stamp_file)
                .context("copying the root filesystem image into the NAND")?
        }
    };
    for dir in ["upper", "work"] {
        fs::create_dir_all(state.join(dir)).context(format!("creating {STATE}/{dir}"))?;
    }
    mount_ubifs(&rootfs, Path::new(LOWER), sys::MS_RDONLY).context("mounting the rootfs volume")?;
    let accounts = Accounts::from_rootfs(LOWER).context("reading the firmware's accounts")?;

    for (partition, bytes) in PARTITIONS {
        provision(&ubi, partition, bytes, &accounts)
            .context(format!("preparing the {} partition", partition.name))?;
    }
    emmc::prepare(Path::new(LOWER)).context("preparing the eMMC")?;

    let overlay = emulation::overlay(Path::new(LOWER))?;
    let payload_dir = Path::new("/").join(PAYLOAD_DIR);
    let payload = payload::layout(&payload_dir).context("reading the payload")?;
    retract_stale(state, [&overlay, &payload])
        .context("taking back what earlier boots installed into the writable layer")?;
    sys::sync();

    let root = Path::new(NEW_ROOT);
    fs::create_dir_all(root).context(format!("creating {NEW_ROOT}"))?;
    let layers = format!("lowerdir={LOWER},upperdir={STATE}/upper,workdir={STATE}/work");
    sys::mount("overlay", root, Some("overlay"), 0, Some(&layers))
        .context("mounting the overlay root")?;
    let mut tree = Directory::new(root);
    report("emulation overlay", &overlay.materialize(&accounts, &mut tree, Policy::Enforce)?);
    report("payload", &payload.materialize(&accounts, &mut tree, Policy::Enforce)?);

    // early-init starts D-Bus before systemd, which would then mount fresh tmpfs over /run and
    // /tmp and hide the bus socket and pid file. systemd keeps existing mounts.
    sys::mount("tmpfs", &root.join("run"), Some("tmpfs"), nosuid_nodev(), Some("mode=0755"))
        .and_then(|()| {
            let tmp = root.join("tmp");
            sys::mount("tmpfs", &tmp, Some("tmpfs"), sys::MS_STRICTATIME, Some("mode=1777"))
        })
        .context("mounting /run and /tmp")?;

    // The NAND itself is write-through (see emu/kernel/), but UBIFS keeps file data in the page
    // cache until writeback. Make this boot's preparation durable now, and have later changes
    // written back within seconds rather than the kernel's default half minute, so a machine
    // stopped without a sync (a power cut) loses little.
    sys::sync();
    fs::write("/proc/sys/vm/dirty_expire_centisecs", "300")
        .and_then(|()| fs::write("/proc/sys/vm/dirty_writeback_centisecs", "100"))
        .context("shortening the writeback delay")?;

    switch_root(root, &payload_dir).context("switching to the new root")?;
    Ok(())
}

fn read_geometry(disk: &Path) -> io::Result<Geometry> {
    let mut superblock = vec![0; UBIFS_SUPERBLOCK_SIZE];
    io::Read::read_exact(&mut fs::File::open(disk)?, &mut superblock)?;
    Geometry::of_ubifs_image(&superblock).map_err(nand::invalid)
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

/// Presents the NAND disk as the unit's NAND, checks what its UBI partition holds and attaches
/// UBI to it.
fn attach_nand(disk: &Path, chip: Chip) -> Result<Ubi, Box<dyn Error>> {
    let partitions = Partitions::attach(disk, chip).context("presenting the NAND (nac-nand)")?;
    log!("NAND partitions: {partitions}");
    let mtd = partitions.ubi()?;
    let content = mtd.survey(chip.geometry()).context(format!(
        "checking the NAND's UBI partition mtd{} (delete the NAND image to start afresh)",
        mtd.index
    ))?;
    if content == Eraseblock::Erased {
        log!("UBI partition is erased flash ({} MiB): UBI formats it", mtd.size >> 20);
    }
    let ubi = Ubi::attach(mtd).context(format!("attaching UBI to mtd{}", mtd.index))?;
    log!("UBI attached to mtd{}, {} MiB free", mtd.index, ubi.available()? >> 20);
    Ok(ubi)
}

/// The volume `id`, created when missing.
fn ensure_volume(ubi: &Ubi, id: u32, name: &str, bytes: u64) -> Result<Volume, Box<dyn Error>> {
    if let Some(volume) = ubi.volume(id)? {
        return Ok(volume);
    }
    if ubi.available()? < bytes {
        return Err(format!("no room on the NAND for the {name} volume").into());
    }
    log!("creating volume ubi0_{id} {name:?} ({} MiB)", bytes >> 20);
    Ok(ubi.create_volume(id, name, bytes).context(format!("creating ubi0_{id}"))?)
}

/// Empties the overlay's `upper/` and `work/`.
fn clear_writable_layer(state: &Path) -> io::Result<()> {
    for dir in ["upper", "work"] {
        let dir = state.join(dir);
        if fs::read_dir(&dir).is_ok_and(|mut entries| entries.next().is_some()) {
            log!("rootfs: new image, clearing {}", dir.display());
        }
        match fs::remove_dir_all(&dir) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err),
            _ => {}
        }
    }
    sys::sync();
    Ok(())
}

/// Gives a writable partition of the firmware its volume, and the initial contents that are
/// missing: at every boot, so an interrupted first fill is completed. What the firmware made of
/// them stays as it is.
fn provision(
    ubi: &Ubi,
    partition: Partition,
    bytes: u64,
    accounts: &Accounts,
) -> Result<(), Box<dyn Error>> {
    let volume = ensure_volume(ubi, partition.volume_id, partition.name, bytes)?;
    let scratch = Path::new(SCRATCH);
    // An empty volume gets a fresh UBIFS on its first mount.
    mount_ubifs(&volume, scratch, 0)?;
    let layout = partition.layout().materialize(
        accounts,
        &mut Directory::new(scratch),
        Policy::CreateMissing,
    );
    let layout = match (layout, sys::umount(scratch, false)) {
        // Neither error is lost.
        (Err(err), Err(umount)) => {
            return Err(format!("{err}; unmounting {SCRATCH} also failed: {umount}").into());
        }
        (layout, unmounted) => {
            unmounted.context(format!("unmounting {SCRATCH}"))?;
            layout?
        }
    };
    report(partition.name, &layout);
    Ok(())
}

/// Takes back from the writable layer below `state` what the layouts applied at the last boot
/// installed and `layouts` no longer declare, and records what they declare now in
/// [`INSTALLED`], before they are applied (see [`nac_image::manifest`]). Works on the layer
/// itself: the overlayfs isn't mounted yet.
fn retract_stale<'a>(
    state: &Path,
    layouts: impl IntoIterator<Item = &'a Layout>,
) -> Result<(), Box<dyn Error>> {
    let (current, unrecordable) = Manifest::of(layouts);
    for path in unrecordable {
        log!("emulation: /{} can't be recorded, so it won't be taken back", path.display());
    }
    let record = Record::load(state.join(INSTALLED))?;
    match record.origin() {
        Origin::Recorded => {}
        Origin::Legacy => log!("emulation: no record of what was installed, using the legacy one"),
        Origin::Unreadable(err) => log!("{INSTALLED} unreadable ({err}), using the legacy record"),
    }
    for path in record.reconcile(&current, &mut Directory::new(state.join("upper")))? {
        log!("emulation: /{} (Removed)", path.display());
    }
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
fn switch_root(root: &Path, payload_dir: &Path) -> io::Result<()> {
    // Free the initramfs' memory; the running binary stays mapped until the exec.
    let _ = fs::remove_file("/init");
    let _ = fs::remove_dir_all(payload_dir);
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
