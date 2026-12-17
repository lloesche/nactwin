//! The emulated eMMC: partitioned, formatted and filled with the firmware's datastore at the
//! first boot, and known by the unit's device names at every boot.
//!
//! The host attaches the eMMC as a disk that starts blank, and the datastore seed as a
//! read-only disk (see `nac_image::emmc` and `nac_image::datastore`). Here, before the firmware
//! runs:
//!
//! 1. a blank eMMC gets its partition table; one with another table stops the boot;
//! 2. the eMMC and its partitions get the unit's names in `/dev` (`mmcblk1p2` → `vdc2`), so the
//!    firmware's `early-init-emmc.sh` checks and mounts them itself, as on the unit;
//! 3. each datastore partition that doesn't record the seed's stamp is brought up to it
//!    ([`Plan`]): the read-only one is made afresh and filled, the read-write one gets the
//!    seed's entries it lacks (what the firmware made of it stays), after a filesystem where it
//!    has none. Filesystems come from the firmware's own `mke2fs`.
//!
//! A partition's stamp is written last, once its entries are on the disk: an interrupted fill
//! is redone at the next boot. Entries go onto the read-write datastore under a temporary name
//! first, so one cut off halfway isn't taken for a complete one.

use std::collections::HashSet;
use std::error::Error;
use std::fs::{self, File};
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::os::unix::fs::{FileExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use nac_image::boot::{DATASTORE_DISK_SERIAL, EMMC_DISK_SERIAL};
use nac_image::datastore::{STAMP_FILE, partition_of};
use nac_image::emmc::{self, EXT_SUPERBLOCK_END, Found, Partition, SECTOR, Table};
use nac_image::stamp::Stamp;

use crate::disk::{self, find_disk};
use crate::{Context, log, sys};

/// Where the datastore partitions are mounted while they are prepared: at their mount points
/// below this folder.
const STAGING: &str = "/emmc";

/// How long the kernel may take to present a new partition.
const PARTITION_TIMEOUT: Duration = Duration::from_secs(2);

/// Suffix of an entry being written onto the read-write datastore.
const PARTIAL: &str = ".nac-emu-partial";

/// What a datastore partition needs at this boot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Plan {
    /// It records the seed's stamp: nothing.
    Current,
    /// A new filesystem with all of its entries: the read-only datastore is the update's alone.
    Replace,
    /// The entries it lacks, after a filesystem if it has none (`format`).
    Complete { format: bool },
}

/// Prepares the eMMC, if the machine has one, using the firmware's tools below `firmware`
/// (its pristine root filesystem).
pub fn prepare(firmware: &Path) -> Result<(), Box<dyn Error>> {
    // The kernel has probed every disk before it runs init: no need to wait for one.
    let disk = match find_disk(EMMC_DISK_SERIAL, Duration::ZERO) {
        Ok(disk) => disk,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            log!("no eMMC: the firmware's datastore is missing");
            return Ok(());
        }
        Err(err) => return Err(err.into()),
    };
    let seed = find_disk(DATASTORE_DISK_SERIAL, Duration::ZERO)
        .context("finding the datastore seed, which comes with the eMMC")?;

    let table = ensure_partitioned(&disk).context(format!(
        "partitioning the eMMC {} (delete the eMMC image to start afresh)",
        disk.display()
    ))?;
    let partitions =
        name_devices(&disk, &table).context("naming the eMMC's devices as on the unit")?;

    let stamp = Stamp::of(&mut File::open(&seed)?).context("reading the datastore seed")?;
    let mut work = Vec::new();
    for (partition, device) in partitions.into_iter().filter(|(p, _)| p.root().is_some()) {
        let plan = plan(partition, &device, stamp)
            .context(format!("checking {}", partition.device_name()))?;
        if plan != Plan::Current {
            work.push((partition, device, plan));
        }
    }
    if work.is_empty() {
        log!("datastore: up to date ({stamp})");
        return Ok(());
    }
    fill(firmware, &seed, stamp, &work).context("filling the datastore")?;
    Ok(())
}

/// Gives a blank eMMC its partition table, and returns the table.
fn ensure_partitioned(disk: &Path) -> Result<Table, Box<dyn Error>> {
    let mut device = File::options().read(true).write(true).open(disk)?;
    let table = Table::for_disk(device.seek(SeekFrom::End(0))?)?;
    let mut first_sector = [0; SECTOR as usize];
    device.read_exact_at(&mut first_sector, 0)?;
    if table.inspect(&first_sector)? == Found::Blank {
        log!("eMMC {} is blank: partitioning it ({table})", disk.display());
        device.write_all_at(&table.mbr(), 0)?;
        device.sync_all()?;
        disk::reread_partitions(&device)?;
    }
    Ok(table)
}

/// Links the unit's device names to the eMMC's disk and partitions (`/dev/mmcblk1` → `vdc`,
/// `/dev/mmcblk1p2` → `vdc2`, …), and returns the partitions' devices.
fn name_devices(disk: &Path, table: &Table) -> io::Result<Vec<(Partition, PathBuf)>> {
    let link = |name: String, target: &Path| {
        let target =
            target.file_name().ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        symlink(target, Path::new("/dev").join(name))
    };
    link(emmc::DEVICE.to_owned(), disk)?;
    table
        .partitions()
        .map(|(partition, _)| {
            let device = disk::partition(disk, partition.number, PARTITION_TIMEOUT)?;
            link(partition.device_name(), &device)?;
            Ok((partition, device))
        })
        .collect()
}

fn plan(partition: Partition, device: &Path, stamp: Stamp) -> io::Result<Plan> {
    let formatted = holds_filesystem(device)?;
    Ok(if formatted && records(partition, device, stamp)? {
        Plan::Current
    } else if partition.read_only() {
        Plan::Replace
    } else {
        Plan::Complete { format: !formatted }
    })
}

/// Whether `device` holds an ext filesystem.
fn holds_filesystem(device: &Path) -> io::Result<bool> {
    let mut head = vec![0; EXT_SUPERBLOCK_END];
    File::open(device)?.read_exact(&mut head)?;
    Ok(emmc::holds_ext_filesystem(&head))
}

/// Whether the partition on `device` records `stamp`: it was filled from that seed completely.
fn records(partition: Partition, device: &Path, stamp: Stamp) -> io::Result<bool> {
    let mounted = Mounted::new(partition, device, sys::MS_RDONLY)?;
    let recorded = match fs::read_to_string(mounted.root.join(STAMP_FILE)) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => String::new(),
        recorded => recorded?,
    };
    mounted.unmount()?;
    Ok(stamp.matches(&recorded))
}

/// Carries out the plans: filesystems first, then the seed's entries onto the partitions
/// being filled, then each one's stamp.
fn fill(
    firmware: &Path,
    seed: &Path,
    stamp: Stamp,
    work: &[(Partition, PathBuf, Plan)],
) -> Result<(), Box<dyn Error>> {
    let started = Instant::now();
    for (partition, device, plan) in work {
        if matches!(plan, Plan::Replace | Plan::Complete { format: true }) {
            log!("{}: making a filesystem", partition.device_name());
            make_filesystem(firmware, device)?;
        }
    }
    let formatted = Instant::now();

    let mut targets = work
        .iter()
        .map(|(partition, device, plan)| Target::mount(*partition, device, *plan))
        .collect::<io::Result<Vec<_>>>()?;
    log!("datastore: installing the seed onto {}", names(&targets));
    let seed = BufReader::with_capacity(1 << 20, File::open(seed)?);
    let installed = unpack(seed, &mut targets)?;
    let unpacked = Instant::now();
    sys::sync();
    for target in targets {
        fs::write(target.mounted.root.join(STAMP_FILE), format!("{stamp}\n"))?;
        sys::sync();
        target.mounted.unmount()?;
    }
    log!(
        "datastore: {installed} entries installed in {:.0}s (filesystems {:.0}s, unpacking \
         {:.0}s, writing back {:.0}s)",
        started.elapsed().as_secs_f32(),
        (formatted - started).as_secs_f32(),
        (unpacked - formatted).as_secs_f32(),
        unpacked.elapsed().as_secs_f32()
    );
    Ok(())
}

fn names(targets: &[Target]) -> String {
    let names: Vec<_> = targets.iter().map(|t| t.mounted.partition.device_name()).collect();
    names.join(", ")
}

/// Makes an ext filesystem on `device` with the firmware's `mke2fs` (BusyBox's, which makes
/// ext2; the firmware mounts it as ext4, which reads it), run from the root filesystem at
/// `firmware` through its own dynamic loader.
fn make_filesystem(firmware: &Path, device: &Path) -> io::Result<()> {
    let libraries = format!("{0}/lib:{0}/usr/lib", firmware.display());
    let status = Command::new(firmware.join("lib/ld-linux.so.3"))
        .arg("--library-path")
        .arg(libraries)
        .arg(firmware.join("bin/busybox"))
        .arg("mke2fs")
        .arg(device)
        .stdout(Stdio::null())
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!("mke2fs {} failed ({status})", device.display())))
    }
}

/// Unpacks the seed's entries onto the partitions they belong to, where those are `targets`;
/// entries of other partitions are skipped. Returns the number of entries installed.
fn unpack(seed: impl Read, targets: &mut [Target]) -> io::Result<u64> {
    let mut archive = tar::Archive::new(seed);
    archive.set_preserve_permissions(true);
    archive.set_preserve_ownerships(true);
    let mut installed = 0;
    for entry in archive.entries()? {
        let mut entry = entry?;
        let path = String::from_utf8_lossy(&entry.path_bytes()).into_owned();
        let (partition, rest) = partition_of(&path).ok_or_else(|| {
            invalid(format!("the seed's entry {path} is on no datastore partition"))
        })?;
        if let Some(target) = targets.iter_mut().find(|t| t.mounted.partition == partition)
            && target.install(&mut entry, rest)?
        {
            installed += 1;
        }
    }
    Ok(installed)
}

/// A datastore partition being filled, mounted at its mount point below [`STAGING`].
struct Target {
    mounted: Mounted,
    /// Whether entries that exist are kept ([`Plan::Complete`]) rather than replaced.
    complete: bool,
    /// Directories below the root known to be inside the partition.
    inside: HashSet<PathBuf>,
}

impl Target {
    fn mount(partition: Partition, device: &Path, plan: Plan) -> io::Result<Self> {
        let mounted = Mounted::new(partition, device, 0)?;
        let inside = HashSet::from([mounted.root.clone()]);
        Ok(Self { mounted, complete: matches!(plan, Plan::Complete { .. }), inside })
    }

    /// Installs an entry at `path` relative to the partition's root. Returns whether it was
    /// installed: entries the partition has already are kept where it is completed.
    fn install<R: Read>(&mut self, entry: &mut tar::Entry<'_, R>, path: &str) -> io::Result<bool> {
        if path.is_empty() {
            return Ok(false); // the partition's root
        }
        let destination = self.mounted.root.join(path);
        let parent = destination.parent().expect("below the root");
        self.ensure_inside(parent)?;
        if self.complete {
            match fs::symlink_metadata(&destination) {
                Ok(_) => return Ok(false),
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Err(err) => {
                    log!(
                        "{}: keeping /{path} as it is: {err}",
                        self.mounted.partition.device_name()
                    );
                    return Ok(false);
                }
            }
        }
        match entry.header().entry_type() {
            tar::EntryType::Directory => {
                entry.unpack(&destination)?;
                self.inside.insert(destination);
            }
            tar::EntryType::Link => {
                let source = self.link_source(entry)?;
                self.place(&destination, |at| fs::hard_link(&source, at))?;
            }
            _ => self.place(&destination, |at| entry.unpack(at).map(drop))?,
        }
        Ok(true)
    }

    /// The file a hard link entry shares its data with, which must be on this partition.
    fn link_source<R: Read>(&mut self, entry: &tar::Entry<'_, R>) -> io::Result<PathBuf> {
        let name = entry.link_name_bytes().ok_or_else(|| invalid("a hard link without target"))?;
        let name = String::from_utf8_lossy(&name).into_owned();
        match partition_of(&name) {
            Some((partition, path)) if partition == self.mounted.partition && !path.is_empty() => {
                let source = self.mounted.root.join(path);
                self.ensure_inside(source.parent().expect("below the root"))?;
                Ok(source)
            }
            _ => Err(invalid(format!("a hard link to {name}, off its partition"))),
        }
    }

    /// Creates an entry at `destination` with `create`: where the partition is completed,
    /// under a temporary name renamed into place, so that only a complete entry exists.
    fn place(
        &self,
        destination: &Path,
        create: impl FnOnce(&Path) -> io::Result<()>,
    ) -> io::Result<()> {
        if !self.complete {
            return create(destination);
        }
        let mut partial = destination.as_os_str().to_owned();
        partial.push(PARTIAL);
        let partial = PathBuf::from(partial);
        match fs::remove_file(&partial) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err),
            _ => {}
        }
        create(&partial)?;
        fs::rename(&partial, destination)
    }

    /// Makes `dir` exist, checking that it is inside the partition: a link in the seed must
    /// not lead its entries onto another partition, or out of the eMMC.
    fn ensure_inside(&mut self, dir: &Path) -> io::Result<()> {
        if self.inside.contains(dir) {
            return Ok(());
        }
        let mut existing = dir;
        while fs::symlink_metadata(existing).is_err() {
            existing = existing.parent().expect("the root exists");
        }
        let check = |dir: &Path| {
            if fs::canonicalize(dir)?.starts_with(&self.mounted.root) {
                Ok(())
            } else {
                Err(invalid(format!("{} leads off its partition", dir.display())))
            }
        };
        check(existing)?;
        fs::create_dir_all(dir)?;
        check(dir)?;
        self.inside.insert(dir.to_owned());
        Ok(())
    }
}

/// A datastore partition mounted at its mount point below [`STAGING`].
struct Mounted {
    partition: Partition,
    root: PathBuf,
}

impl Mounted {
    fn new(partition: Partition, device: &Path, flags: libc::c_ulong) -> io::Result<Self> {
        let root = Path::new(STAGING).join(partition.root().expect("datastores are filesystems"));
        fs::create_dir_all(&root)?;
        sys::mount(&device.to_string_lossy(), &root, Some("ext4"), flags, None)?;
        Ok(Self { partition, root })
    }

    fn unmount(self) -> io::Result<()> {
        sys::umount(&self.root, false)
    }
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}
