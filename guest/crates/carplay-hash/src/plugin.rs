//! The entry points Cinemo's class registry loads us for. Both go on to the firmware's library.

use core::ffi::{CStr, c_int, c_void};
use core::mem::transmute;
use core::ptr;
use core::sync::atomic::{AtomicI32, AtomicPtr, Ordering};

use guest_runtime as _;

use crate::library::CREATE;
use crate::{hook, libc};

const CARPLAY_LIBRARY: &CStr = c"/usr/lib/cinemo/libNmeCarPlay.so";
/// Cinemo's class factory error when an entry point can't be resolved.
const NME_ERR_NOT_FOUND: c_int = 23;

type ModuleInfoFn = unsafe extern "C" fn() -> *const c_void;
type CreateFn = unsafe extern "C" fn(*mut *mut c_void, *mut c_void) -> c_int;

#[link(name = "pthread")]
unsafe extern "C" {
    fn pthread_once(control: *mut c_int, routine: extern "C" fn()) -> c_int;
}

/// The firmware's `NmeCreateCinemoCarPlay`, null if there is none; set by [`load`].
static CREATE_CARPLAY: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());

/// Loads the firmware's library and redirects its call. Runs once, before the library's first
/// object is created, so no session can be running.
extern "C" fn load() {
    let library = libc::load_library(CARPLAY_LIBRARY);
    if library.is_null() {
        return;
    }
    // SAFETY: a valid handle.
    let create = unsafe { libc::symbol(library, c"NmeCreateCinemoCarPlay") };
    if !create.is_null() {
        // SAFETY: the library is loaded with `create` in it, and `install` checks the file before
        // it relies on the offset. No object exists yet, so there is no session.
        unsafe { hook::install(CARPLAY_LIBRARY, (create as usize).wrapping_sub(CREATE)) };
    }
    CREATE_CARPLAY.store(create, Ordering::Release);
}

/// The firmware's module information, so that Cinemo's version check sees the installed build's.
#[unsafe(no_mangle)]
pub extern "C" fn NmeModuleInfo() -> *const c_void {
    let library = libc::load_library(CARPLAY_LIBRARY);
    if library.is_null() {
        return ptr::null();
    }
    // SAFETY: a valid handle.
    let module_info = unsafe { libc::symbol(library, c"NmeModuleInfo") };
    if module_info.is_null() {
        return ptr::null();
    }
    // SAFETY: Cinemo's `NmeModuleInfo` takes no arguments and returns a static structure.
    unsafe { transmute::<*mut c_void, ModuleInfoFn>(module_info)() }
}

/// Creates a `CinemoCarPlay` object: the entry point in `cinemo_classes.xml`.
///
/// # Safety
///
/// `out` and `attributes` are as Cinemo's class factory passes them.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn NmeCreateCinemoCarPlay(
    out: *mut *mut c_void,
    attributes: *mut c_void,
) -> c_int {
    /// `PTHREAD_ONCE_INIT`.
    static LOADED: AtomicI32 = AtomicI32::new(0);
    // SAFETY: a static control variable that only pthread_once uses.
    unsafe { pthread_once(LOADED.as_ptr(), load) };
    let create = CREATE_CARPLAY.load(Ordering::Acquire);
    if create.is_null() {
        return NME_ERR_NOT_FOUND;
    }
    // SAFETY: the firmware's function of the same name and signature, with the caller's arguments.
    unsafe { transmute::<*mut c_void, CreateFn>(create)(out, attributes) }
}
