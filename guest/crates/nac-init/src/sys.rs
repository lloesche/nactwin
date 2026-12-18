//! The thin unsafe layer: Linux system calls that std doesn't wrap.
//!
//! Every function here is a direct, checked call into libc with owned, NUL-terminated
//! arguments; nothing else in the crate uses `unsafe`.

use std::ffi::CString;
use std::fs::File;
use std::io;
use std::marker::PhantomData;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

pub use libc::{MS_MOVE, MS_RDONLY};

fn cstr(text: impl AsRef<[u8]>) -> io::Result<CString> {
    CString::new(text.as_ref()).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))
}

fn path(path: &Path) -> io::Result<CString> {
    cstr(path.as_os_str().as_bytes())
}

fn check(ret: libc::c_int) -> io::Result<libc::c_int> {
    if ret < 0 { Err(io::Error::last_os_error()) } else { Ok(ret) }
}

/// `mount(2)`.
pub fn mount(
    source: &str,
    target: &Path,
    fstype: Option<&str>,
    flags: libc::c_ulong,
    data: Option<&str>,
) -> io::Result<()> {
    let source = cstr(source)?;
    let target = path(target)?;
    let fstype = fstype.map(cstr).transpose()?;
    let data = data.map(cstr).transpose()?;
    // SAFETY: all pointers are valid NUL-terminated strings (or null) for the call's duration.
    check(unsafe {
        libc::mount(
            source.as_ptr(),
            target.as_ptr(),
            fstype.as_ref().map_or(std::ptr::null(), |s| s.as_ptr()),
            flags,
            data.as_ref().map_or(std::ptr::null(), |s| s.as_ptr().cast()),
        )
    })?;
    Ok(())
}

/// `umount2(2)`; `lazy` detaches a busy mount.
pub fn umount(target: &Path, lazy: bool) -> io::Result<()> {
    let target = path(target)?;
    let flags = if lazy { libc::MNT_DETACH } else { 0 };
    // SAFETY: `target` is a valid NUL-terminated string.
    check(unsafe { libc::umount2(target.as_ptr(), flags) })?;
    Ok(())
}

/// `chroot(2)`.
pub fn chroot(dir: &Path) -> io::Result<()> {
    let dir = path(dir)?;
    // SAFETY: `dir` is a valid NUL-terminated string.
    check(unsafe { libc::chroot(dir.as_ptr()) })?;
    Ok(())
}

/// An ioctl request number in the asm-generic encoding (as on ARM): direction, argument size,
/// kind and number.
const fn request(direction: u32, size: usize, kind: u8, nr: u8) -> u32 {
    assert!(size < 1 << 14, "the argument doesn't fit the request's size field");
    (direction << 30) | ((size as u32) << 16) | ((kind as u32) << 8) | nr as u32
}

/// An `_IOW(kind, nr, T)` ioctl request: the kernel reads a `T` from the caller.
///
/// The request number encodes `size_of::<T>()`, so a request is tied to its argument type: a
/// driver that answers to the number reads exactly that many bytes.
pub struct IoW<T> {
    number: u32,
    argument: PhantomData<fn(&T)>,
}

impl<T> IoW<T> {
    pub const fn new(kind: u8, nr: u8) -> Self {
        Self { number: request(1, size_of::<T>(), kind, nr), argument: PhantomData }
    }

    /// The request number.
    pub const fn number(&self) -> u32 {
        self.number
    }
}

/// An `_IOWR(kind, nr, T)` ioctl request: the kernel reads a `T` from the caller and writes it
/// back.
pub struct IoWR<T> {
    number: u32,
    argument: PhantomData<fn(&mut T)>,
}

impl<T> IoWR<T> {
    pub const fn new(kind: u8, nr: u8) -> Self {
        Self { number: request(3, size_of::<T>(), kind, nr), argument: PhantomData }
    }

    /// The request number.
    pub const fn number(&self) -> u32 {
        self.number
    }
}

/// An `_IO(kind, nr)` ioctl request: no argument, or one passed by value.
pub struct Io {
    number: u32,
}

impl Io {
    pub const fn new(kind: u8, nr: u8) -> Self {
        Self { number: request(0, 0, kind, nr) }
    }
}

/// An ioctl without an argument.
pub fn ioctl(file: &File, request: Io) -> io::Result<libc::c_int> {
    // SAFETY: the request takes no argument, so the kernel reads and writes no memory of ours.
    check(unsafe { libc::ioctl(file.as_raw_fd(), request.number as _) })
}

/// An ioctl that takes `value` itself as its argument.
pub fn ioctl_value(file: &File, request: Io, value: libc::c_ulong) -> io::Result<libc::c_int> {
    // SAFETY: the argument is a value, not a pointer: the kernel reads and writes no memory of
    // ours.
    check(unsafe { libc::ioctl(file.as_raw_fd(), request.number as _, value) })
}

/// An ioctl that passes `arg` to the kernel by pointer.
pub fn ioctl_write<T>(file: &File, request: IoW<T>, arg: &T) -> io::Result<libc::c_int> {
    // SAFETY: `arg` is a valid reference to a `T`, and the request's size field is
    // `size_of::<T>()` (see `IoW`), so the kernel reads at most that many bytes from it.
    check(unsafe { libc::ioctl(file.as_raw_fd(), request.number() as _, arg as *const T) })
}

/// An ioctl that passes `arg` to the kernel by pointer, for it to read and write back.
///
/// # Safety
///
/// Pointers inside `arg` must be valid for everything the request does with them (the kernel
/// writes to the buffers they describe).
pub unsafe fn ioctl_readwrite<T>(
    file: &File,
    request: IoWR<T>,
    arg: &mut T,
) -> io::Result<libc::c_int> {
    // SAFETY: `arg` is a valid, exclusive reference to a `T` of the request's size (see
    // `IoWR`); the caller vouches for the pointers inside it.
    check(unsafe { libc::ioctl(file.as_raw_fd(), request.number() as _, arg as *mut T) })
}

/// `struct mtd_oob_buf64` (`include/uapi/mtd/mtd-abi.h`).
#[repr(C)]
struct OobBuffer {
    start: u64,
    pad: u32,
    length: u32,
    usr_ptr: u64,
}

/// `MTDFILEMODE`, and its raw mode: reads without error correction, all of the OOB.
const MTDFILEMODE: Io = Io::new(b'M', 19);
const MTD_FILE_MODE_RAW: libc::c_ulong = 3;
const MEMREADOOB64: IoWR<OobBuffer> = IoWR::new(b'M', 22);

/// Switches an MTD device's file to raw access: page reads without error correction, OOB
/// reads of all its bytes.
pub fn mtd_raw_mode(mtd: &File) -> io::Result<()> {
    ioctl_value(mtd, MTDFILEMODE, MTD_FILE_MODE_RAW).map(drop)
}

/// Reads the OOB of the page at byte `offset` of an MTD device into `oob`.
pub fn mtd_read_oob(mtd: &File, offset: u64, oob: &mut [u8]) -> io::Result<()> {
    let length =
        u32::try_from(oob.len()).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    let mut request = OobBuffer { start: offset, pad: 0, length, usr_ptr: oob.as_mut_ptr() as u64 };
    // SAFETY: the request's pointer and length describe `oob`, exclusively borrowed for the
    // call: the kernel writes at most `length` bytes there.
    unsafe { ioctl_readwrite(mtd, MEMREADOOB64, &mut request) }.map(drop)
}

/// `sync(2)`: flushes every filesystem's dirty data to its device.
pub fn sync() {
    // SAFETY: no arguments; sync() cannot fail.
    unsafe { libc::sync() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_are_numbered_as_the_kernel_headers_number_them() {
        assert_eq!(MEMREADOOB64.number(), 0xc018_4d16);
        assert_eq!(MTDFILEMODE.number, 0x4d13);
    }
}
