//! The thin unsafe layer: Linux system calls that std doesn't wrap.
//!
//! Every function here is a direct, checked call into libc with owned, NUL-terminated
//! arguments; nothing else in the crate uses `unsafe`.

use std::ffi::CString;
use std::fs::File;
use std::io;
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

/// The request number of an `_IOW(kind, nr, T)` ioctl (asm-generic encoding, as on ARM).
pub const fn iow<T>(kind: u8, nr: u8) -> u32 {
    const WRITE: u32 = 1;
    (WRITE << 30) | ((size_of::<T>() as u32) << 16) | ((kind as u32) << 8) | nr as u32
}

/// An ioctl that passes `arg` to the kernel by pointer.
pub fn ioctl_write<T>(file: &File, request: u32, arg: &T) -> io::Result<libc::c_int> {
    // SAFETY: `request` is an _IOW request whose argument type is `T` (callers pair them via
    // `iow::<T>`), so the kernel reads exactly `size_of::<T>()` bytes from a valid reference.
    check(unsafe { libc::ioctl(file.as_raw_fd(), request as _, arg as *const T) })
}

/// `sync(2)`: flushes every filesystem's dirty data to its device.
pub fn sync() {
    // SAFETY: no arguments; sync() cannot fail.
    unsafe { libc::sync() }
}
