//! UBI on the emulated NAND: attaching, volumes and volume updates, through the kernel's UBI
//! ioctls (`include/uapi/mtd/ubi-user.h`) and sysfs.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::PathBuf;

use crate::nand::{Mtd, read_number};
use crate::sys::{self, IoW};

const UBI_CTRL: &str = "/dev/ubi_ctrl";
const MAX_VOLUME_NAME: usize = 127;

#[repr(C)]
struct AttachRequest {
    ubi_num: i32,
    mtd_num: i32,
    vid_hdr_offset: i32,
    max_beb_per1024: i16,
    disable_fm: i8,
    padding: [i8; 9],
}

#[repr(C, packed)]
struct MkvolRequest {
    vol_id: i32,
    alignment: i32,
    bytes: i64,
    vol_type: i8,
    flags: u8,
    name_len: i16,
    padding: [i8; 4],
    name: [u8; MAX_VOLUME_NAME + 1],
}

const UBI_IOCATT: IoW<AttachRequest> = IoW::new(b'o', 64);
const UBI_IOCMKVOL: IoW<MkvolRequest> = IoW::new(b'o', 0);
const UBI_IOCRMVOL: IoW<i32> = IoW::new(b'o', 1);
const UBI_IOCVOLUP: IoW<i64> = IoW::new(b'O', 0);
const UBI_DYNAMIC_VOLUME: i8 = 3;

// The request numbers of `include/uapi/mtd/ubi-user.h`, which also prove the structures' sizes.
const _: () = assert!(UBI_IOCATT.number() == 0x4018_6f40);
const _: () = assert!(UBI_IOCMKVOL.number() == 0x4098_6f00);
const _: () = assert!(UBI_IOCRMVOL.number() == 0x4004_6f01);
const _: () = assert!(UBI_IOCVOLUP.number() == 0x4008_4f00);

/// An attached UBI device.
#[derive(Debug, Clone, Copy)]
pub struct Ubi {
    num: u32,
}

/// A volume of a UBI device.
#[derive(Debug, Clone)]
pub struct Volume {
    pub ubi: u32,
    pub id: u32,
    /// Usable size.
    pub bytes: u64,
}

impl Ubi {
    /// Attaches `mtd` as UBI device 0. UBI formats an erased (all 0xFF) device by itself.
    pub fn attach(mtd: &Mtd) -> io::Result<Self> {
        let ubi = Self { num: 0 };
        let request = AttachRequest {
            ubi_num: ubi.num as i32,
            mtd_num: mtd.index as i32,
            vid_hdr_offset: 0, // UBI's default: the second page
            max_beb_per1024: 0,
            disable_fm: 0,
            padding: [0; 9],
        };
        sys::ioctl_write(&File::open(UBI_CTRL)?, UBI_IOCATT, &request)?;
        Ok(ubi)
    }

    /// UBI device 0, if the kernel has attached it to `mtd` already: `ubi.mtd=` on the command
    /// line attaches the device when UBI starts, if it exists by then.
    pub fn attached(mtd: &Mtd) -> io::Result<Option<Self>> {
        let ubi = Self { num: 0 };
        match fs::read_to_string(ubi.sysfs().join("mtd_num")) {
            Ok(num) if num.trim() == mtd.index.to_string() => Ok(Some(ubi)),
            Ok(num) => Err(io::Error::other(format!(
                "ubi0 is attached to mtd{} instead of mtd{}",
                num.trim(),
                mtd.index
            ))),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err),
        }
    }

    /// Size of a logical eraseblock, the unit volumes are allocated in.
    fn leb_size(&self) -> io::Result<u64> {
        read_number(&self.sysfs().join("eraseblock_size"))
    }

    /// Bytes not yet allocated to any volume.
    pub fn available(&self) -> io::Result<u64> {
        Ok(read_number(&self.sysfs().join("avail_eraseblocks"))? * self.leb_size()?)
    }

    pub fn volume(&self, id: u32) -> io::Result<Option<Volume>> {
        let dir = volume_sysfs(self.num, id);
        if !dir.exists() {
            return Ok(None);
        }
        let bytes =
            read_number(&dir.join("reserved_ebs"))? * read_number(&dir.join("usable_eb_size"))?;
        Ok(Some(Volume { ubi: self.num, id, bytes }))
    }

    /// The ids of the device's volumes.
    pub fn volume_ids(&self) -> io::Result<Vec<u32>> {
        let prefix = format!("ubi{}_", self.num);
        let mut ids = Vec::new();
        for entry in fs::read_dir("/sys/class/ubi")? {
            let name = entry?.file_name();
            if let Some(id) = name.to_str().and_then(|name| name.strip_prefix(&prefix)) {
                ids.push(id.parse().map_err(|_| io::Error::other(format!("volume {id:?}")))?);
            }
        }
        Ok(ids)
    }

    /// Creates a dynamic volume of at least `bytes`.
    pub fn create_volume(&self, id: u32, name: &str, bytes: u64) -> io::Result<Volume> {
        if name.len() > MAX_VOLUME_NAME {
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        }
        let mut request = MkvolRequest {
            vol_id: id as i32,
            alignment: 1,
            bytes: bytes as i64,
            vol_type: UBI_DYNAMIC_VOLUME,
            flags: 0,
            name_len: name.len() as i16,
            padding: [0; 4],
            name: [0; MAX_VOLUME_NAME + 1],
        };
        request.name[..name.len()].copy_from_slice(name.as_bytes());
        sys::ioctl_write(&File::open(self.device())?, UBI_IOCMKVOL, &request)?;
        self.volume(id)?.ok_or_else(|| io::Error::other(format!("volume {id} didn't appear")))
    }

    pub fn remove_volume(&self, id: u32) -> io::Result<()> {
        sys::ioctl_write(&File::open(self.device())?, UBI_IOCRMVOL, &(id as i32))?;
        Ok(())
    }

    fn device(&self) -> PathBuf {
        PathBuf::from(format!("/dev/ubi{}", self.num))
    }

    fn sysfs(&self) -> PathBuf {
        PathBuf::from(format!("/sys/class/ubi/ubi{}", self.num))
    }
}

/// The sysfs folder of volume `id` of UBI device `ubi`.
fn volume_sysfs(ubi: u32, id: u32) -> PathBuf {
    PathBuf::from(format!("/sys/class/ubi/ubi{ubi}_{id}"))
}

impl Volume {
    /// The source to mount it from, as the firmware names it (`/dev/ubi0_17`).
    pub fn device(&self) -> PathBuf {
        PathBuf::from(format!("/dev/ubi{}_{}", self.ubi, self.id))
    }

    /// Replaces the volume's contents with `len` bytes from `image`. UBI marks the volume as
    /// being updated until the last byte is written, so an interrupted update is detectable.
    pub fn write_image(
        &self,
        image: &mut impl Read,
        len: u64,
        mut progress: impl FnMut(u64),
    ) -> io::Result<()> {
        let mut device = File::options().write(true).open(self.device())?;
        sys::ioctl_write(&device, UBI_IOCVOLUP, &(len as i64))?;
        let mut buffer = vec![0; 1 << 20];
        let mut written = 0;
        while written < len {
            let chunk = buffer.len().min((len - written) as usize);
            image.read_exact(&mut buffer[..chunk])?;
            device.write_all(&buffer[..chunk])?;
            written += chunk as u64;
            progress(written);
        }
        Ok(())
    }

    /// Whether a volume update was interrupted.
    pub fn interrupted_update(&self) -> io::Result<bool> {
        let dir = volume_sysfs(self.ubi, self.id);
        Ok(read_number(&dir.join("upd_marker"))? != 0 || read_number(&dir.join("corrupted"))? != 0)
    }
}
