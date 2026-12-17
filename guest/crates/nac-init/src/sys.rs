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

pub use libc::{MS_MOVE, MS_NODEV, MS_NOSUID, MS_RDONLY, MS_STRICTATIME};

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

/// An `_IOW(kind, nr, T)` ioctl request: the kernel reads a `T` from the caller.
///
/// The request number encodes `size_of::<T>()` (asm-generic encoding, as on ARM), so a request
/// is tied to its argument type: a driver that answers to the number reads exactly that many
/// bytes.
pub struct IoW<T> {
    number: u32,
    argument: PhantomData<fn(&T)>,
}

impl<T> IoW<T> {
    pub const fn new(kind: u8, nr: u8) -> Self {
        const WRITE: u32 = 1;
        let size = size_of::<T>();
        assert!(size < 1 << 14, "the argument doesn't fit the request's size field");
        let number = (WRITE << 30) | ((size as u32) << 16) | ((kind as u32) << 8) | nr as u32;
        Self { number, argument: PhantomData }
    }

    /// The request number.
    pub const fn number(&self) -> u32 {
        self.number
    }
}

/// An `_IO(kind, nr)` ioctl request: no argument.
pub struct Io {
    number: u32,
}

impl Io {
    pub const fn new(kind: u8, nr: u8) -> Self {
        Self { number: ((kind as u32) << 8) | nr as u32 }
    }
}

/// An ioctl without an argument.
pub fn ioctl(file: &File, request: Io) -> io::Result<libc::c_int> {
    // SAFETY: the request takes no argument, so the kernel reads and writes no memory of ours.
    check(unsafe { libc::ioctl(file.as_raw_fd(), request.number as _) })
}

/// An ioctl that passes `arg` to the kernel by pointer.
pub fn ioctl_write<T>(file: &File, request: IoW<T>, arg: &T) -> io::Result<libc::c_int> {
    // SAFETY: `arg` is a valid reference to a `T`, and the request's size field is
    // `size_of::<T>()` (see `IoW`), so the kernel reads at most that many bytes from it.
    check(unsafe { libc::ioctl(file.as_raw_fd(), request.number() as _, arg as *const T) })
}

/// `sync(2)`: flushes every filesystem's dirty data to its device.
pub fn sync() {
    // SAFETY: no arguments; sync() cannot fail.
    unsafe { libc::sync() }
}
