//! The low-voltage detector (`/dev/vlow`), its supply line and the MTD device under it, as thin
//! wrappers of their system calls. The structures and request numbers are the firmware's (see
//! `docs/vlow.md`).

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::ops::{Deref, DerefMut};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::time::Duration;

/// What every request reports back.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Status {
    pub result: i32,
    pub replace_request: u32,
    pub vlow: u32,
    pub standby_peb: u32,
    pub active_peb: u32,
    pub active_pages: u32,
    pub standby_pages: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Init {
    pub status: Status,
    pub version: u32,
    pub mtd: u32,
    pub peb: [u32; 2],
    pub page_size: u32,
    pub reserved_pages: u32,
    pub pages_per_block: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Replace {
    pub status: Status,
    pub new_peb: u32,
    pub old_peb: u32,
}

/// `_IOWR(0, nr, T)`.
const fn iowr<T>(nr: u32) -> u32 {
    (3 << 30) | ((size_of::<T>() as u32) << 16) | nr
}

const INIT: u32 = iowr::<Init>(0);
const UPDATE: u32 = iowr::<Status>(1);
const COMMIT: u32 = iowr::<Status>(2);
const STATUS: u32 = iowr::<Status>(3);
const REPLACE: u32 = iowr::<Replace>(4);
const EXIT: u32 = iowr::<Status>(5);

// The firmware's library uses these numbers.
const _: () = assert!(INIT == 0xc038_0000 && UPDATE == 0xc01c_0001 && REPLACE == 0xc024_0004);

/// An open `/dev/vlow`: one handle that blocks, one that doesn't, for reading events.
pub struct Vlow {
    file: File,
    nonblocking: File,
}

impl Vlow {
    pub fn open() -> io::Result<Self> {
        let open =
            |flags| OpenOptions::new().read(true).write(true).custom_flags(flags).open("/dev/vlow");
        Ok(Self { file: open(0)?, nonblocking: open(libc::O_NONBLOCK)? })
    }

    pub fn init(&self, mtd: u32, peb: [u32; 2], reserved_pages: u32) -> io::Result<Init> {
        let mut init = Init { mtd, peb, reserved_pages, ..Init::default() };
        self.request(INIT, &mut init)?;
        Ok(init)
    }

    pub fn update(&self) -> io::Result<Status> {
        self.status_request(UPDATE)
    }

    pub fn commit(&self) -> io::Result<Status> {
        self.status_request(COMMIT)
    }

    pub fn status(&self) -> io::Result<Status> {
        self.status_request(STATUS)
    }

    pub fn exit(&self) -> io::Result<Status> {
        self.status_request(EXIT)
    }

    pub fn replace(&self, new_peb: u32) -> io::Result<Replace> {
        let mut replace = Replace { new_peb, ..Replace::default() };
        self.request(REPLACE, &mut replace)?;
        Ok(replace)
    }

    fn status_request(&self, request: u32) -> io::Result<Status> {
        let mut status = Status::default();
        self.request(request, &mut status)?;
        Ok(status)
    }

    fn request<T>(&self, request: u32, arg: &mut T) -> io::Result<()> {
        // SAFETY: `arg` is the structure the request number encodes, valid for its duration.
        let ret = unsafe { libc::ioctl(self.file.as_raw_fd(), request as _, arg as *mut T) };
        if ret < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
    }

    /// Maps the page's buffer: `len` bytes from offset 0, shared or private.
    pub fn map(&self, len: usize, shared: bool) -> io::Result<Mapping> {
        let flags = if shared { libc::MAP_SHARED } else { libc::MAP_PRIVATE };
        let prot = libc::PROT_READ | libc::PROT_WRITE;
        // SAFETY: a new mapping of the file, owned by the returned value.
        let ptr =
            unsafe { libc::mmap(std::ptr::null_mut(), len, prot, flags, self.file.as_raw_fd(), 0) };
        if ptr == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        Ok(Mapping { ptr: ptr.cast(), len })
    }

    /// Waits up to `timeout` for a supply change and reads it: whether there was one.
    pub fn wait_event(&self, timeout: Duration) -> io::Result<bool> {
        let mut poll = libc::pollfd { fd: self.file.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        let millis = i32::try_from(timeout.as_millis()).unwrap_or(i32::MAX);
        // SAFETY: one valid pollfd.
        match unsafe { libc::poll(&mut poll, 1, millis) } {
            0 => Ok(false),
            ready if ready > 0 => read(&self.file, 1).map(|_| true),
            _ => Err(io::Error::last_os_error()),
        }
    }

    /// Reads an event without waiting: whether there was one.
    pub fn take_event(&self) -> io::Result<bool> {
        match read(&self.nonblocking, 1) {
            Ok(_) => Ok(true),
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => Ok(false),
            Err(err) => Err(err),
        }
    }

    /// Reads `len` bytes at once, as an event is read (which takes exactly one).
    pub fn read_bytes(&self, len: usize) -> io::Result<usize> {
        read(&self.file, len)
    }
}

fn read(mut file: &File, len: usize) -> io::Result<usize> {
    file.read(&mut vec![0; len])
}

/// A mapping of the page's buffer, unmapped when dropped.
pub struct Mapping {
    ptr: *mut u8,
    len: usize,
}

impl Deref for Mapping {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        // SAFETY: the mapping is `len` bytes, readable, and lives as long as `self`.
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }
}

impl DerefMut for Mapping {
    fn deref_mut(&mut self) -> &mut [u8] {
        // SAFETY: as for `deref`, and writable.
        unsafe { std::slice::from_raw_parts_mut(self.ptr, self.len) }
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: the mapping made in `Vlow::map`, unmapped once.
        unsafe { libc::munmap(self.ptr.cast(), self.len) };
    }
}

/// Sets the detector's supply line.
pub fn set_supply(low: bool) -> io::Result<()> {
    fs::write("/sys/class/misc/vlow/supply", if low { "low" } else { "normal" })
}

/// Whether the driver commits the page at undervoltage (its `vlowcommit` parameter).
pub fn commits_at_undervoltage() -> io::Result<bool> {
    Ok(fs::read_to_string("/sys/module/vlow_handler/parameters/vlowcommit")?.trim() == "Y")
}

/// An MTD device's geometry, from sysfs.
#[derive(Clone, Copy, Debug)]
pub struct Geometry {
    pub eraseblocks: u32,
    pub eraseblock: u32,
    pub page: u32,
}

impl Geometry {
    pub fn of(mtd: u32) -> io::Result<Self> {
        let read = |name| -> io::Result<u64> {
            let text = fs::read_to_string(format!("/sys/class/mtd/mtd{mtd}/{name}"))?;
            text.trim().parse().map_err(io::Error::other)
        };
        let eraseblock = read("erasesize")?;
        let narrow = |value: u64| u32::try_from(value).map_err(io::Error::other);
        Ok(Self {
            eraseblocks: narrow(read("size")? / eraseblock.max(1))?,
            eraseblock: narrow(eraseblock)?,
            page: narrow(read("writesize")?)?,
        })
    }

    pub fn pages_per_block(&self) -> u32 {
        self.eraseblock / self.page
    }
}

/// Erases eraseblocks `0..count` of MTD device `mtd`.
pub fn erase(mtd: u32, geometry: Geometry, count: u32) -> io::Result<()> {
    #[repr(C)]
    struct EraseInfo {
        start: u32,
        length: u32,
    }
    // `MEMERASE`: `_IOW('M', 2, struct erase_info_user)`.
    const MEMERASE: u32 =
        (1 << 30) | ((size_of::<EraseInfo>() as u32) << 16) | (b'M' as u32) << 8 | 2;

    let device = OpenOptions::new().read(true).write(true).open(format!("/dev/mtd{mtd}"))?;
    let mut info = EraseInfo { start: 0, length: geometry.eraseblock * count };
    // SAFETY: the structure the request encodes, valid for its duration.
    let ret = unsafe { libc::ioctl(device.as_raw_fd(), MEMERASE as _, &mut info as *mut _) };
    if ret < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}
