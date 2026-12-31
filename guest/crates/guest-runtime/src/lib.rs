//! What a `no_std` library loaded into one of the head unit's processes needs from its host:
//! heap memory and a panic handler. Linking this crate installs both.

#![no_std]

pub mod sync;

use core::alloc::{GlobalAlloc, Layout};
use core::ffi::c_void;

use firmware_stubs as _;

mod libc {
    use core::ffi::c_void;

    #[link(name = "c")]
    unsafe extern "C" {
        pub fn malloc(size: usize) -> *mut c_void;
        pub fn calloc(count: usize, size: usize) -> *mut c_void;
        pub fn realloc(ptr: *mut c_void, size: usize) -> *mut c_void;
        pub fn memalign(alignment: usize, size: usize) -> *mut c_void;
        pub fn free(ptr: *mut c_void);
        pub fn abort() -> !;
    }
}

/// The host process's `malloc`, so memory can travel between Rust and C freely.
struct Malloc;

/// The alignment `malloc` guarantees on 32-bit ARM glibc.
const MALLOC_ALIGN: usize = 8;

// SAFETY: malloc and friends return blocks that are valid until freed, at least `size` bytes,
// aligned to MALLOC_ALIGN (memalign: to the requested alignment), or NULL on failure.
unsafe impl GlobalAlloc for Malloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: plain C calls.
        unsafe {
            if layout.align() <= MALLOC_ALIGN {
                libc::malloc(layout.size()).cast()
            } else {
                libc::memalign(layout.align(), layout.size()).cast()
            }
        }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if layout.align() <= MALLOC_ALIGN {
            // SAFETY: plain C call.
            unsafe { libc::calloc(1, layout.size()).cast() }
        } else {
            // SAFETY: forwards the caller's layout.
            let ptr = unsafe { self.alloc(layout) };
            if !ptr.is_null() {
                // SAFETY: `ptr` points to `layout.size()` fresh bytes.
                unsafe { ptr.write_bytes(0, layout.size()) };
            }
            ptr
        }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, _layout: Layout) {
        // SAFETY: `ptr` came from malloc, calloc, realloc or memalign.
        unsafe { libc::free(ptr.cast::<c_void>()) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if layout.align() <= MALLOC_ALIGN {
            // SAFETY: `ptr` came from this allocator with malloc's alignment.
            unsafe { libc::realloc(ptr.cast(), new_size).cast() }
        } else {
            // SAFETY: same alignment as the valid `layout`, non-zero size per the caller.
            let new =
                unsafe { self.alloc(Layout::from_size_align_unchecked(new_size, layout.align())) };
            if !new.is_null() {
                // SAFETY: both blocks are valid for the smaller of the two sizes.
                unsafe {
                    new.copy_from_nonoverlapping(ptr, layout.size().min(new_size));
                    self.dealloc(ptr, layout);
                }
            }
            new
        }
    }
}

#[global_allocator]
static ALLOCATOR: Malloc = Malloc;

/// A panic is a bug in the library: stop the process the way a failed C assertion would, so
/// the firmware's crash handler records it.
#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    // SAFETY: plain C call.
    unsafe { libc::abort() }
}
