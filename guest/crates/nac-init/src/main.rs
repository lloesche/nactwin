//! nac-init: PID 1 of the emulator's initramfs.
//!
//! The host gives the machine the firmware's production root filesystem image (a read-only
//! disk), a "NAND" disk, created as erased flash, an eMMC, created blank, and where the machine
//! has the rest of the firmware update, the test software's root filesystem image, the update
//! system seed and the update medium (read-only disks). The host plays the bootloader (see
//! [`nac_image::bootloader`]): it chooses the system a start boots, and its kernel parameters say
//! which. Here, at every boot:
//!
//! 1. have the kernel's `nac-nand` driver present the NAND disk as the unit's NAND, with its
//!    partitions (the firmware's raw partition first), check that the UBI partition holds erased
//!    flash or UBI for the root filesystem image's geometry, and attach UBI, which formats erased
//!    flash; read the images the bootloader leaves the kernel from the raw partition, for
//!    every start (see [`preload`]);
//! 2. lay out the UBI volumes (see [`nac_image::volumes`]): remove those the layout doesn't
//!    define and create the overlay volume (the writable layer) where missing;
//! 3. in an update start, install each root filesystem image into its volume where the volume
//!    doesn't hold it, as the update does (see [`nac_image::update`]), create the firmware's
//!    writable partitions where missing (`ubi0_17`, `ubi0_60`) with their initial contents where
//!    missing, unpack the update system into a tmpfs, apply its emulation overlay and the
//!    payload, and start its own init, as the update kernel starts its initramfs;
//! 4. in a normal start, give the writable partitions what they miss of their initial
//!    contents, name the map image's disk where the machine has maps (see [`maps`]), take back
//!    from the overlay's writable layer what an earlier boot's emulation overlay and payload
//!    installed and this boot's no longer declare (see [`nac_image::manifest`]), mount the
//!    production root filesystem read-only under an overlayfs, apply the emulation overlay and
//!    the host's payload into it, remount the overlay read-only (matching the real unit's
//!    read-only UBIFS root while allowing `remount,rw` and `remount,ro` afterwards), switch into
//!    it, power on the emulated hardware, start the DSP's boot and run the firmware's init, as the
//!    unit's kernel initramfs does (see [`handover`]).
//!
//! Progress goes to the console, where the system each start boots is announced; a fatal error
//! stops the boot with a message instead of letting the kernel panic and reboot.

mod disk;
mod emmc;
mod handover;
mod maps;
mod nand;
mod payload;
mod preload;
mod rootfs;
mod sys;
mod ubi;
mod update;

use std::error::Error;
use std::fs;
use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

use nac_image::boot::{NAND_DISK_SERIAL, PAYLOAD_DIR, ROOTFS_DISK_SERIAL, TSW_DISK_SERIAL};
use nac_image::bootloader::CommandLine;
use nac_image::flash::{Eraseblock, Geometry, UBIFS_SUPERBLOCK_SIZE};
use nac_image::manifest::{Manifest, Origin, Record};
use nac_image::materialize::{Directory, Policy, Report};
use nac_image::nand::Chip;
use nac_image::update::ANNOUNCEMENT;
use nac_image::volumes::{self, Size};
use nac_image::{Accounts, Layout, Partition, emulation};

use crate::handover::Handover;
use crate::nand::Partitions;
use crate::ubi::{Ubi, Volume};

/// Logs a line to the console.
#[macro_export]
macro_rules! log {
    ($($arg:tt)*) => { eprintln!("nac-init: {}", format_args!($($arg)*)) };
}

/// Mount points inside the initramfs.
const LOWER: &str = "/lower";
const STATE: &str = "/state";

/// The record, beside the writable layer, of what the emulation overlay and the payload
/// installed into it (a [`Manifest`]).
const INSTALLED: &str = "installed.manifest";
const NEW_ROOT: &str = "/newroot";
const SCRATCH: &str = "/volume";
/// The exchange data on its way to the kernel (in the initramfs' `/tmp`).
const EXCHANGE_SCRATCH: &str = "/tmp/exchange-data";

fn main() {
    let started = Instant::now();
    let handover = match boot() {
        Ok(handover) => handover,
        Err(err) => halt(err.as_ref()),
    };
    log!("prepared in {:.1}s", started.elapsed().as_secs_f32());
    halt(&handover::start_firmware(&handover));
}

/// Checks the start the kernel command line asks for, prepares the machine for its system and
/// switches to that system's root.
fn boot() -> Result<Handover, Box<dyn Error>> {
    handover::mount_filesystems().context("mounting the initramfs' filesystems")?;
    let line = fs::read_to_string("/proc/cmdline").context("reading /proc/cmdline")?;
    let handover = Handover::of(&CommandLine::new(line))?;
    let system = handover.system;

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
    // The bootloader's part: what it reads from the raw partition before the kernel starts.
    let raw = Path::new(nand::RAW_DEVICE);
    if let Err(err) = preload::preload(raw, chip.nba_layout(), Path::new(EXCHANGE_SCRATCH)) {
        log!("exchange data: reading the NAND's images failed: {err}");
    }

    remove_undefined_volumes(&ubi).context("removing volumes of an earlier layout")?;
    let overlay = ensure_volume(&ubi, volumes::OVERLAY)?;
    let state = Path::new(STATE);
    mount_ubifs(&overlay, state, 0).context("mounting the overlay volume")?;

    let mut image = rootfs::Image::open(&rootfs_disk, volumes::PRODUCTION_ROOT)
        .context(format!("reading the rootfs image on {}", rootfs_disk.display()))?;
    let production = if system.is_update_system() {
        // The update system's start installs the firmware's images, as the update does.
        let production = install_production(&ubi, &mut image, state)?;
        install_test_software(&ubi, state)?;
        production
    } else {
        image.installed(&ubi, state)?.ok_or(
            "the production root filesystem isn't installed: an update installs it, which the \
             bootloader starts",
        )?
    };

    // The production system's accounts give the writable partitions their owners.
    mount_ubifs(&production, Path::new(LOWER), sys::MS_RDONLY)
        .context("mounting the production root filesystem")?;
    let accounts = Accounts::from_rootfs(LOWER).context("reading the firmware's accounts")?;
    let payload_dir = Path::new("/").join(PAYLOAD_DIR);
    let update = system.is_update_system();
    let mut install_language = false;
    let mut check_language = |mount: &Path| match emulation::language_pending(&payload_dir, mount) {
        Ok(pending) => install_language = pending,
        Err(err) => log!("cannot check the language calibration: {err}"),
    };
    for partition in Partition::ALL {
        let check = (!update && partition.volume_id == Partition::PERSIST.volume_id)
            .then_some(&mut check_language);
        provision(&ubi, partition, &accounts, check)
            .context(format!("preparing the {} partition", partition.name))?;
    }
    maps::prepare().context("preparing the map image")?;

    if update {
        sys::umount(state, false).context("unmounting the overlay volume")?;
        prepare_update_system().context("preparing the update system")?
    } else {
        prepare_production(state, &accounts, install_language)
            .context("preparing the production system")?
    }
    eprintln!("{ANNOUNCEMENT}{}", system.name());
    handover::register_binfmt().context("registering qemu-arm with binfmt_misc")?;
    handover::switch_root(Path::new(NEW_ROOT), Path::new("/init"), &payload_dir)
        .context("switching to the new root")?;
    Ok(handover)
}

/// Installs the production root filesystem image into its volume where the volume doesn't hold
/// it. A new image starts with an empty writable layer: its changes were made against the
/// previous one.
fn install_production(
    ubi: &Ubi,
    image: &mut rootfs::Image,
    state: &Path,
) -> Result<Volume, Box<dyn Error>> {
    if let Some(volume) = image.installed(ubi, state)? {
        log!("rootfs: installed ({})", image.stamp());
        return Ok(volume);
    }
    log!("rootfs: not installed, incomplete or another image: installing");
    clear_writable_layer(state).context("clearing the overlay's writable layer")?;
    Ok(image.install(ubi, state).context("copying the root filesystem image into the NAND")?)
}

/// Installs the test software's root filesystem image, where the machine has one, where its
/// volume doesn't hold it.
fn install_test_software(ubi: &Ubi, state: &Path) -> Result<(), Box<dyn Error>> {
    let Some(disk) = disk::find_optional(TSW_DISK_SERIAL)? else { return Ok(()) };
    let mut image = rootfs::Image::open(&disk, volumes::TEST_SOFTWARE_ROOT)
        .context(format!("reading the test software's image on {}", disk.display()))?;
    if image.installed(ubi, state)?.is_none() {
        image.install(ubi, state).context("copying the test software's image into the NAND")?;
    }
    Ok(())
}

/// Prepares the update system in [`NEW_ROOT`]: the production root filesystem unmounted, as
/// the update's steps expect it, the update system unpacked into a tmpfs, its emulation overlay
/// and the payload (the emulated components among it) applied.
fn prepare_update_system() -> Result<(), Box<dyn Error>> {
    sys::umount(Path::new(LOWER), false).context("unmounting the production root filesystem")?;
    let root = Path::new(NEW_ROOT);
    fs::create_dir_all(root)?;
    sys::mount("tmpfs", root, Some("tmpfs"), 0, Some("mode=0755")).context("mounting its tmpfs")?;
    update::unpack_system(root).context("unpacking it")?;
    let accounts = Accounts::from_rootfs(root).context("reading its accounts")?;
    let overlay = emulation::update_system::overlay(root)?;
    let payload =
        payload::layout(&Path::new("/").join(PAYLOAD_DIR)).context("reading the payload")?;
    let mut tree = Directory::new(root);
    report("update system overlay", &overlay.materialize(&accounts, &mut tree, Policy::Enforce)?);
    report("payload", &payload.materialize(&accounts, &mut tree, Policy::Enforce)?);
    sys::sync();
    Ok(())
}

/// Prepares the production system in [`NEW_ROOT`]: the overlayfs of the production root
/// filesystem (mounted at [`LOWER`]) and the writable layer in `state`, with the emulation
/// overlay and the payload applied.
fn prepare_production(
    state: &Path,
    accounts: &Accounts,
    install_language: bool,
) -> Result<(), Box<dyn Error>> {
    for dir in ["upper", "work"] {
        fs::create_dir_all(state.join(dir)).context(format!("creating {STATE}/{dir}"))?;
    }
    let overlay = emulation::overlay(Path::new(LOWER), install_language)?;
    let payload_dir = Path::new("/").join(PAYLOAD_DIR);
    let payload = payload::layout(&payload_dir).context("reading the payload")?;
    retract_stale(state, [&overlay, &payload])
        .context("taking back what earlier boots installed into the writable layer")?;
    sys::sync();

    let root = Path::new(NEW_ROOT);
    fs::create_dir_all(root).context(format!("creating {NEW_ROOT}"))?;
    // Disable overlayfs xino so 64-bit kernels do not shift layer numbers into the upper 32 bits
    // of st_ino, which would overflow 32-bit ino_t in the firmware's EGLIBC 2.11 userland.
    let layers = format!("lowerdir={LOWER},upperdir={STATE}/upper,workdir={STATE}/work,xino=off");
    sys::mount("overlay", root, Some("overlay"), 0, Some(&layers))
        .context("mounting the overlay root")?;
    let mut tree = Directory::new(root);
    report("emulation overlay", &overlay.materialize(accounts, &mut tree, Policy::Enforce)?);
    report("payload", &payload.materialize(accounts, &mut tree, Policy::Enforce)?);

    // The NAND itself is write-through (see emu/kernel/), but UBIFS keeps file data in the page
    // cache until writeback. Make this boot's preparation durable now, and have later changes
    // written back within seconds rather than the kernel's default half minute, so a machine
    // stopped without a sync (a power cut) loses little.
    sys::sync();
    fs::write("/proc/sys/vm/dirty_expire_centisecs", "300")
        .and_then(|()| fs::write("/proc/sys/vm/dirty_writeback_centisecs", "100"))
        .context("shortening the writeback delay")?;
    // Match the real unit, which mounts `/` as read-only UBIFS: remount the overlay read-only
    // before handover while nothing holds files open on it, keeping the writable upper layer
    // attached so `mount -o remount,rw /` and `remount,ro /` work afterwards.
    sys::mount("", root, None, sys::MS_REMOUNT | sys::MS_RDONLY, None)
        .context("remounting the overlay root read-only")?;
    Ok(())
}

fn read_geometry(disk: &Path) -> io::Result<Geometry> {
    let mut superblock = vec![0; UBIFS_SUPERBLOCK_SIZE];
    io::Read::read_exact(&mut fs::File::open(disk)?, &mut superblock)?;
    Geometry::of_ubifs_image(&superblock).map_err(nand::invalid)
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
    // On the unit the UBI module attaches the partition when the kernel's initramfs loads it
    // (`ubi.mtd=2`). Here UBI is built in and starts before the NAND has its disk, so the
    // kernel's attach finds no partition and this one attaches it; a kernel that found it
    // (with a NAND present at boot) has done so already.
    let ubi = match Ubi::attached(mtd).context("checking for UBI attached by the kernel")? {
        Some(ubi) => ubi,
        None => Ubi::attach(mtd).context(format!("attaching UBI to mtd{}", mtd.index))?,
    };
    log!("UBI attached to mtd{}, {} MiB free", mtd.index, ubi.available()? >> 20);
    Ok(ubi)
}

/// The volume of the layout, created when missing.
fn ensure_volume(ubi: &Ubi, volume: volumes::Volume) -> Result<Volume, Box<dyn Error>> {
    let (id, name) = (volume.id, volume.name);
    if let Some(volume) = ubi.volume(id)? {
        return Ok(volume);
    }
    let Size::Bytes(bytes) = volume.size else {
        return Err(format!("the {name} volume is made by installing its image").into());
    };
    if ubi.available()? < bytes {
        return Err(
            format!("no room on the NAND for the {name} volume: use a larger NAND image").into()
        );
    }
    log!("creating volume ubi0_{id} {name:?} ({} MiB)", bytes >> 20);
    Ok(ubi.create_volume(id, name, bytes).context(format!("creating ubi0_{id}"))?)
}

/// Removes the volumes the layout doesn't define, left by an earlier one.
fn remove_undefined_volumes(ubi: &Ubi) -> io::Result<()> {
    for id in ubi.volume_ids()? {
        if !volumes::is_defined(id) {
            log!("removing volume ubi0_{id}, which the layout no longer has");
            ubi.remove_volume(id)?;
        }
    }
    Ok(())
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

/// Gives a writable partition of the firmware its volume, seeds any missing initial entries and
/// enforces its emulator-owned entries (such as the static firewall rules on `rwdata`) at every
/// boot, while leaving firmware- and user-owned files intact. Inspects it before unmounting to
/// avoid another mount during boot.
fn provision(
    ubi: &Ubi,
    partition: Partition,
    accounts: &Accounts,
    inspect: Option<impl FnOnce(&Path)>,
) -> Result<(), Box<dyn Error>> {
    let volume = volumes::ALL
        .into_iter()
        .find(|volume| volume.id == partition.volume_id)
        .ok_or_else(|| format!("the layout has no volume for the {} partition", partition.name))?;
    let volume = ensure_volume(ubi, volume)?;
    let scratch = Path::new(SCRATCH);
    // An empty volume gets a fresh UBIFS on its first mount.
    mount_ubifs(&volume, scratch, 0)?;
    let layout = partition.materialize(accounts, &mut Directory::new(scratch));
    if layout.is_ok()
        && let Some(inspect) = inspect
    {
        inspect(scratch);
    }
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
