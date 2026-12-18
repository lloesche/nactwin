//! The program's interface to the firmware: its entry from EGLIBC, a few C library calls, and
//! the image I/O library (`libssw-imageio.so.2`). Everything unsafe is here.

use alloc::vec;
use alloc::vec::Vec;
use core::ffi::{CStr, c_char, c_int, c_void};

use nac_iio::ImageId;

// The process entry, as EGLIBC's crt1.o has it for ARM EABI: argc and argv from the stack, the
// dynamic loader's finaliser in r0, and the C library calls `main`.
core::arch::global_asm!(
    ".text",
    ".global _start",
    ".type _start, %function",
    "_start:",
    "mov fp, #0",
    "mov lr, #0",
    "pop {{r1}}",
    "mov r2, sp",
    "push {{r2}}",
    "push {{r0}}",
    "mov r3, #0",
    "mov r0, #0",
    "push {{r0}}",
    "ldr r0, 1f",
    "2: add r0, pc, r0",
    "bl __libc_start_main",
    "bl abort",
    // main's address, relative to the add above (which reads pc as its own address + 8)
    "1: .word main - (2b + 8)",
);

mod c {
    use core::ffi::{c_char, c_int, c_long, c_void};

    #[link(name = "c")]
    unsafe extern "C" {
        pub fn open(path: *const c_char, flags: c_int, mode: c_int) -> c_int;
        pub fn read(fd: c_int, buf: *mut c_void, count: usize) -> isize;
        pub fn write(fd: c_int, buf: *const c_void, count: usize) -> isize;
        pub fn close(fd: c_int) -> c_int;
        pub fn unlink(path: *const c_char) -> c_int;
        pub fn __errno_location() -> *mut c_int;
        pub fn lseek(fd: c_int, offset: c_long, whence: c_int) -> c_long;
    }

    #[link(name = "ssw-imageio")]
    unsafe extern "C" {
        pub fn IioReadImageWithPolicy(
            id: u32,
            buf: *mut c_void,
            size: u32,
            read: *mut u32,
            alt: u32,
            policy: u32,
        ) -> c_int;
        pub fn IioWriteImage(image: *const c_void, size: u32) -> c_int;
    }
}

const O_RDONLY: c_int = 0;
const O_WRONLY: c_int = 1;
const O_CREAT: c_int = 0o100;
const O_TRUNC: c_int = 0o1000;
const SEEK_END: c_int = 2;
const SEEK_SET: c_int = 0;

/// The calling thread's `errno`.
pub fn errno() -> c_int {
    // SAFETY: EGLIBC's errno is a thread-local int, valid for the thread's life.
    unsafe { *c::__errno_location() }
}

/// Writes all of `data` to `fd`.
fn write_all(fd: c_int, mut data: &[u8]) -> Result<(), c_int> {
    while !data.is_empty() {
        // SAFETY: `data` is valid for its length.
        let n = unsafe { c::write(fd, data.as_ptr().cast(), data.len()) };
        if n <= 0 {
            return Err(errno());
        }
        data = &data[n as usize..];
    }
    Ok(())
}

/// Writes a message line to standard error, which systemd keeps in the journal.
pub fn log(line: &str) {
    let _ = write_all(2, line.as_bytes());
    let _ = write_all(2, b"\n");
}

/// The process's arguments.
pub struct Args {
    argc: c_int,
    argv: *const *const c_char,
}

impl Args {
    /// # Safety
    /// `argc` and `argv` must be what the C library passed to `main`.
    pub unsafe fn new(argc: c_int, argv: *const *const c_char) -> Self {
        Self { argc, argv }
    }

    pub fn get(&self, index: usize) -> Option<&CStr> {
        // SAFETY: argv holds argc valid C strings, which live as long as the process.
        (index < self.argc as usize).then(|| unsafe { CStr::from_ptr(*self.argv.add(index)) })
    }
}

/// A file opened by path, closed when dropped.
struct Fd(c_int);

impl Fd {
    fn open(path: &CStr, flags: c_int) -> Result<Self, c_int> {
        // SAFETY: `path` is a C string.
        let fd = unsafe { c::open(path.as_ptr(), flags, 0o600) };
        if fd < 0 { Err(errno()) } else { Ok(Self(fd)) }
    }
}

impl Drop for Fd {
    fn drop(&mut self) {
        // SAFETY: the descriptor is ours.
        unsafe { c::close(self.0) };
    }
}

/// A whole file.
pub fn read_file(path: &CStr) -> Result<Vec<u8>, c_int> {
    let fd = Fd::open(path, O_RDONLY)?;
    // SAFETY: plain calls on our descriptor.
    let size = unsafe { c::lseek(fd.0, 0, SEEK_END) };
    if size < 0 || unsafe { c::lseek(fd.0, 0, SEEK_SET) } < 0 {
        return Err(errno());
    }
    let mut data = vec![0; size as usize];
    let mut done = 0;
    while done < data.len() {
        // SAFETY: the rest of `data` is valid for writing.
        let n = unsafe { c::read(fd.0, data[done..].as_mut_ptr().cast(), data.len() - done) };
        if n <= 0 {
            return Err(if n == 0 { 0 } else { errno() });
        }
        done += n as usize;
    }
    Ok(data)
}

/// Writes `data` as the whole content of `path`, which is created if need be.
pub fn write_file(path: &CStr, data: &[u8]) -> Result<(), c_int> {
    let fd = Fd::open(path, O_WRONLY | O_CREAT | O_TRUNC)?;
    write_all(fd.0, data)
}

pub fn remove_file(path: &CStr) {
    // SAFETY: `path` is a C string.
    unsafe { c::unlink(path.as_ptr()) };
}

/// The library's read policies: which copy of a pair, and what of it.
#[derive(Clone, Copy)]
#[repr(u32)]
pub enum Policy {
    /// The newer copy, whole.
    Newest = 0x01,
    /// The newer copy's header.
    NewestHeader = 0x11,
}

/// An error of the image I/O library: its negative return value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IioError(pub c_int);

impl IioError {
    /// No copy of the image is on flash.
    pub const NOT_FOUND: Self = Self(0xfffb_fff7_u32 as c_int);
}

/// Reads an image of the pair `id`/`alt` from flash; `limit` is the largest size accepted.
pub fn read_image(
    id: ImageId,
    alt: ImageId,
    policy: Policy,
    limit: usize,
) -> Result<Vec<u8>, IioError> {
    let mut buf = vec![0u8; limit];
    let mut read = 0u32;
    // SAFETY: `buf` is valid for `limit` bytes and `read` for a u32; the library writes within.
    let ret = unsafe {
        c::IioReadImageWithPolicy(
            id.word(),
            buf.as_mut_ptr().cast::<c_void>(),
            limit as u32,
            &mut read,
            alt.word(),
            policy as u32,
        )
    };
    if ret < 0 {
        return Err(IioError(ret));
    }
    buf.truncate(read as usize);
    Ok(buf)
}

/// Writes an image to flash, where the flash table places its id.
pub fn write_image(image: &[u8]) -> Result<(), IioError> {
    // The library wants the image word-aligned (its NAND path refuses anything else): a Vec of
    // u32 gives that.
    let mut aligned = vec![0u32; image.len().div_ceil(4)];
    // SAFETY: `aligned` holds at least `image.len()` bytes.
    unsafe {
        core::ptr::copy_nonoverlapping(image.as_ptr(), aligned.as_mut_ptr().cast(), image.len())
    };
    // SAFETY: the buffer is valid for the image's size; the library only reads it.
    let ret = unsafe { c::IioWriteImage(aligned.as_ptr().cast(), image.len() as u32) };
    if ret < 0 { Err(IioError(ret)) } else { Ok(()) }
}
