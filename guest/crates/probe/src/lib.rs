//! Smoke test for the guest toolchain.
//!
//! Load it into any process on the head unit (`LD_PRELOAD=libprobe.so /bin/true`): its
//! constructor prints a line through the firmware's own libc, proving that the library was
//! built for the right ABI, links against EGLIBC 2.11 symbols and runs.

#![no_std]

use firmware_stubs as _;

#[link(name = "c")]
unsafe extern "C" {
    fn write(fd: i32, buf: *const u8, count: usize) -> isize;
    fn getpid() -> i32;
}

#[unsafe(no_mangle)]
pub extern "C" fn nac_probe_pid() -> i32 {
    unsafe { getpid() }
}

extern "C" fn on_load() {
    let message = b"nac probe: loaded\n";
    unsafe { write(2, message.as_ptr(), message.len()) };
}

#[used]
#[unsafe(link_section = ".init_array")]
static ON_LOAD: extern "C" fn() = on_load;

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}
