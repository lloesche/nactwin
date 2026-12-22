//! What we use of the C library (EGLIBC 2.11, ARM EABI), and of the kernel directly.

use alloc::vec::Vec;
use core::arch::asm;
use core::ffi::{CStr, c_char, c_int, c_long, c_ulong, c_void};
use core::ops::Range;

#[link(name = "c")]
unsafe extern "C" {
    fn open(path: *const c_char, flags: c_int, ...) -> c_int;
    fn close(fd: c_int) -> c_int;
    fn read(fd: c_int, buf: *mut c_void, count: usize) -> isize;
    fn write(fd: c_int, buf: *const c_void, count: usize) -> isize;
    fn ioctl(fd: c_int, request: c_ulong, ...) -> c_int;
    fn mprotect(addr: *mut c_void, len: usize, prot: c_int) -> c_int;
    fn nanosleep(req: *const Timespec, rem: *mut Timespec) -> c_int;
    fn syslog(priority: c_int, format: *const c_char, ...);
}

#[link(name = "dl")]
unsafe extern "C" {
    fn dlopen(path: *const c_char, flags: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
}

#[repr(C)]
struct Timespec {
    tv_sec: c_long,
    tv_nsec: c_long,
}

const RTLD_LAZY: c_int = 1;
const O_RDONLY: c_int = 0;
const O_RDWR: c_int = 2;
const O_CLOEXEC: c_int = 0o2_000_000;
const PROT_READ: c_int = 1;
const PROT_WRITE: c_int = 2;
const PROT_EXEC: c_int = 4;
/// syslog's facility and level for our messages.
const LOG_USER_NOTICE: c_int = (1 << 3) | 5;
/// i2c-dev's request to address a device with plain reads and writes.
const I2C_SLAVE: c_ulong = 0x0703;

/// Logs `message` to the system log, under the program's name.
pub fn log(message: &CStr) {
    // SAFETY: the format takes one NUL-terminated string.
    unsafe { syslog(LOG_USER_NOTICE, c"carplay-hash: %s".as_ptr(), message.as_ptr()) };
}

pub fn sleep_ms(ms: c_long) {
    let time = Timespec { tv_sec: 0, tv_nsec: ms * 1_000_000 };
    // SAFETY: reads `time`; the remaining time isn't asked for.
    unsafe { nanosleep(&time, core::ptr::null_mut()) };
}

/// Loads the library at `path`, or finds it loaded, for as long as the process lives. Null if it
/// can't be loaded.
pub fn load_library(path: &CStr) -> *mut c_void {
    // SAFETY: a NUL-terminated path. The handle is never closed.
    unsafe { dlopen(path.as_ptr(), RTLD_LAZY) }
}

/// The address of `name` in `library`, null if it has none.
///
/// # Safety
///
/// `library` is a handle from [`load_library`], not null.
pub unsafe fn symbol(library: *mut c_void, name: &CStr) -> *mut c_void {
    // SAFETY: as the caller promises.
    unsafe { dlsym(library, name.as_ptr()) }
}

/// An open file, closed when dropped.
pub struct File(c_int);

impl File {
    fn open(path: &CStr, flags: c_int) -> Option<Self> {
        // SAFETY: a NUL-terminated path; without O_CREAT there is no third argument.
        let fd = unsafe { open(path.as_ptr(), flags | O_CLOEXEC) };
        (fd >= 0).then_some(Self(fd))
    }

    /// The device at `address` on the I2C bus `bus`.
    pub fn i2c_device(bus: &CStr, address: u8) -> Option<Self> {
        let device = Self::open(bus, O_RDWR)?;
        // SAFETY: I2C_SLAVE takes the address as a value; it accesses no memory of ours.
        (unsafe { ioctl(device.0, I2C_SLAVE, c_ulong::from(address)) } >= 0).then_some(device)
    }

    /// Reads into `buffer` once; how many bytes came.
    fn read(&self, buffer: &mut [u8]) -> Option<usize> {
        // SAFETY: writes at most `buffer.len()` bytes into `buffer`.
        let count = unsafe { read(self.0, buffer.as_mut_ptr().cast(), buffer.len()) };
        usize::try_from(count).ok()
    }

    /// Reads all of `buffer` in one go.
    pub fn read_exact(&self, buffer: &mut [u8]) -> bool {
        self.read(buffer) == Some(buffer.len())
    }

    /// Writes all of `data` in one go.
    pub fn write(&self, data: &[u8]) -> bool {
        // SAFETY: reads `data.len()` bytes from `data`.
        let count = unsafe { write(self.0, data.as_ptr().cast(), data.len()) };
        usize::try_from(count) == Ok(data.len())
    }
}

impl Drop for File {
    fn drop(&mut self) {
        // SAFETY: our own descriptor, not used again.
        unsafe { close(self.0) };
    }
}

/// The content of the file at `path`, or its first `limit` bytes if it is longer.
pub fn read_file(path: &CStr, limit: usize) -> Option<Vec<u8>> {
    let file = File::open(path, O_RDONLY)?;
    let mut content = alloc::vec![0; limit];
    let mut length = 0;
    while length < limit {
        match file.read(&mut content[length..])? {
            0 => break,
            count => length += count,
        }
    }
    content.truncate(length);
    Some(content)
}

/// Replaces the instructions at `at` in the memory `pages`, which are executable and not writable,
/// before and after. False if the kernel doesn't allow it; nothing has changed then.
///
/// # Safety
///
/// `pages` are whole mapped pages of code, `at` is in them with all of `code`, and no thread
/// executes the instructions meanwhile.
pub unsafe fn replace_code<const N: usize>(
    pages: Range<usize>,
    at: *mut u32,
    code: [u32; N],
) -> bool {
    let start = pages.start as *mut c_void;
    // SAFETY: changes the access to mapped pages only, and leaves them executable for other threads.
    if unsafe { mprotect(start, pages.len(), PROT_READ | PROT_WRITE | PROT_EXEC) } != 0 {
        return false;
    }
    // SAFETY: writable now, and the caller promises the rest.
    unsafe { at.cast::<[u32; N]>().write_volatile(code) };
    flush_instructions(at as usize..at as usize + size_of_val(&code));
    // SAFETY: as above. Should it fail, the pages just stay writable.
    unsafe { mprotect(start, pages.len(), PROT_READ | PROT_EXEC) };
    true
}

/// Makes the processors see new instructions: ARM Linux's `cacheflush`.
fn flush_instructions(range: Range<usize>) {
    const CACHEFLUSH: u32 = 0xf_0002;
    // SAFETY: a system call that takes a range and flags and changes no memory.
    unsafe {
        asm!(
            "svc #0",
            in("r7") CACHEFLUSH,
            inlateout("r0") range.start => _,
            in("r1") range.end,
            in("r2") 0,
            options(nostack),
        );
    }
}
