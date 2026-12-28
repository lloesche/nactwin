//! `libNmeVideoSoftShm.so`: thin Cinemo NME video-device factory shim that forces the
//! `Wayland-SHM` swap-chain on `NmeCreateDeviceSoftVideo`, for the phone's picture in CarPlay and
//! Android Auto.
//!
//! Cinemo's `NmeDeviceSoftVideo` opens its swap-chain synchronously during factory construction,
//! picking from the `swap-chain=` query parameter in `NmeClassAttributes::url`. When callers omit
//! that parameter, as CarPlay and Android Auto do, `libNmeVideoDevice.so` selects `Wayland-VIV`
//! first without probing for `wl_viv` or `/dev/galcore`, then fails on buffer allocation and leaves
//! the phone's picture black.
//!
//! The emulation overlay points `NmeDeviceVIV` in `/usr/lib/cinemo/cinemo_classes.xml` here. We
//! append `swap-chain=Wayland-SHM` when absent and forward synchronously to `libNmeVideoDevice.so`'s
//! `NmeCreateDeviceSoftVideo`.
//!
//! The new device puts its own URL into `NmeClassAttributes::url`, and Cinemo registers it under
//! that name. It has to stay there: it is how a phone's session finds the window that was opened when
//! the service started. Under any other name the session opens a second window, which the HMI never
//! shows.

#![cfg_attr(all(not(test), target_arch = "arm", target_os = "linux"), no_std)]

extern crate alloc;

use alloc::vec::Vec;
use core::ffi::{CStr, c_char, c_int, c_void};

#[cfg(all(not(test), target_arch = "arm", target_os = "linux"))]
use guest_runtime as _;

/// Prefix of the firmware's `NmeClassAttributes` struct: only `url` (offset 0) is accessed.
#[repr(C)]
pub struct NmeClassAttributes {
    pub url: *const c_char,
}

type CreateFn = unsafe extern "C" fn(*mut *mut c_void, *mut NmeClassAttributes) -> c_int;

const SWAP_CHAIN_KEY: &[u8] = b"swap-chain=";
const SWAP_CHAIN_PARAM: &[u8] = b"swap-chain=Wayland-SHM";

/// Returns a NUL-terminated copy of `url` with `swap-chain=Wayland-SHM` appended, or `None` if a
/// `swap-chain=` query parameter is already present.
///
/// Matches Cinemo's `NmeString::get_url_parameter`, which starts at the first `?` and splits
/// query parameters strictly on `&`.
pub fn with_shm_swap_chain(url: &[u8]) -> Option<Vec<u8>> {
    let query = url.iter().position(|&b| b == b'?');
    if let Some(q) = query
        && url[q + 1..].split(|&b| b == b'&').any(|param| param.starts_with(SWAP_CHAIN_KEY))
    {
        return None;
    }

    let separator = match query {
        None => Some(b'?'),
        Some(_) if url.ends_with(b"?") || url.ends_with(b"&") => None,
        Some(_) => Some(b'&'),
    };

    let mut out = Vec::with_capacity(
        url.len() + usize::from(separator.is_some()) + SWAP_CHAIN_PARAM.len() + 1,
    );
    out.extend_from_slice(url);
    if let Some(sep) = separator {
        out.push(sep);
    }
    out.extend_from_slice(SWAP_CHAIN_PARAM);
    out.push(0);
    Some(out)
}

/// Calls `create(out, attr)` with `swap-chain=Wayland-SHM` appended to `attr.url` when absent.
/// `attr.url` is then the URL `create` has put there, or the caller's if it left ours.
///
/// # Safety
///
/// - `out` and `attr` must satisfy `create`'s ABI preconditions.
/// - If `attr` is non-null, it must point to writable memory with exclusive access to
///   `(*attr).url` for the duration of this call (no concurrent reads or writes from other
///   threads), and `(*attr).url` must be either null or a valid NUL-terminated C string.
/// - `create` must not retain a pointer to `(*attr).url` past return (Cinemo's swap-chain parser
///   copies it into a stack string during factory creation).
pub unsafe fn forward_with_shm_url(
    out: *mut *mut c_void,
    attr: *mut NmeClassAttributes,
    create: CreateFn,
) -> c_int {
    if attr.is_null() {
        // SAFETY: forwarded verbatim to the underlying factory per caller contract.
        return unsafe { create(out, attr) };
    }

    // SAFETY: `attr` is non-null and exclusively accessible per the caller contract.
    let original = unsafe { (*attr).url };
    let bytes = if original.is_null() {
        &[][..]
    } else {
        // SAFETY: non-null `original` is a valid NUL-terminated C string per the caller contract.
        unsafe { CStr::from_ptr(original) }.to_bytes()
    };

    let Some(rewritten) = with_shm_swap_chain(bytes) else {
        // SAFETY: forwarded verbatim when `swap-chain=` is already specified.
        return unsafe { create(out, attr) };
    };

    let ours: *const c_char = rewritten.as_ptr().cast();
    // SAFETY: `rewritten` is NUL-terminated and stays live across the synchronous `create` call;
    // `(*attr).url` is writable and never points to `rewritten` once that drops.
    unsafe {
        (*attr).url = ours;
        let status = create(out, attr);
        if (*attr).url == ours {
            (*attr).url = original;
        }
        status
    }
}

#[cfg(all(not(test), target_arch = "arm", target_os = "linux"))]
mod plugin {
    use core::ffi::{CStr, c_char, c_int, c_void};
    use core::ptr;
    use core::sync::atomic::{AtomicPtr, Ordering};

    use super::{CreateFn, NmeClassAttributes, forward_with_shm_url};

    const RTLD_LAZY: c_int = 0x1;
    const RTLD_LOCAL: c_int = 0;
    /// Matches Cinemo's class-factory error when a plugin entry point cannot be resolved.
    const NME_ERR_NOT_FOUND: c_int = 23;

    const VIDEO_DEVICE_LIB: &CStr = c"/usr/lib/cinemo/libNmeVideoDevice.so";
    const MODULE_INFO_SYM: &CStr = c"NmeModuleInfo";
    const CREATE_SOFT_VIDEO_SYM: &CStr = c"NmeCreateDeviceSoftVideo";

    type ModuleInfoFn = unsafe extern "C" fn() -> *const c_void;

    #[link(name = "dl")]
    unsafe extern "C" {
        fn dlopen(path: *const c_char, flags: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
    }

    static VIDEO_DEVICE_HANDLE: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());

    fn video_device_handle() -> *mut c_void {
        let cached = VIDEO_DEVICE_HANDLE.load(Ordering::Acquire);
        if !cached.is_null() {
            return cached;
        }
        // SAFETY: NUL-terminated path; kept open for the process lifetime so returned objects'
        // vtables in `libNmeVideoDevice.so` remain mapped even if this shim is unloaded.
        let handle = unsafe { dlopen(VIDEO_DEVICE_LIB.as_ptr(), RTLD_LAZY | RTLD_LOCAL) };
        if !handle.is_null() {
            VIDEO_DEVICE_HANDLE.store(handle, Ordering::Release);
        }
        handle
    }

    fn resolve(symbol: &CStr) -> *mut c_void {
        let handle = video_device_handle();
        if handle.is_null() {
            return ptr::null_mut();
        }
        // SAFETY: valid handle from `dlopen` and NUL-terminated symbol name.
        unsafe { dlsym(handle, symbol.as_ptr()) }
    }

    /// Forwards Cinemo's module-version check to `libNmeVideoDevice.so` so this shim matches
    /// whichever firmware build is installed.
    #[unsafe(no_mangle)]
    pub extern "C" fn NmeModuleInfo() -> *const c_void {
        let sym = resolve(MODULE_INFO_SYM);
        if sym.is_null() {
            return ptr::null();
        }
        // SAFETY: `NmeModuleInfo` in `libNmeVideoDevice.so` takes no arguments and returns a
        // static `const NmeModuleInfo*`.
        let module_info = unsafe { core::mem::transmute::<*mut c_void, ModuleInfoFn>(sym) };
        unsafe { module_info() }
    }

    /// Cinemo class factory entry point referenced by `cinemo_classes.xml` for `NmeDeviceVIV`.
    ///
    /// # Safety
    ///
    /// `out` and `attr` must follow Cinemo's `NmeClassDLL::CallCreate` ABI: if `attr` is non-null,
    /// it must be valid for exclusive reads and writes of `NmeClassAttributes::url` for the
    /// duration of this call, with `(*attr).url` either null or a valid NUL-terminated C string.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn NmeCreateDeviceSoftVideoShm(
        out: *mut *mut c_void,
        attr: *mut NmeClassAttributes,
    ) -> c_int {
        let sym = resolve(CREATE_SOFT_VIDEO_SYM);
        if sym.is_null() {
            return NME_ERR_NOT_FOUND;
        }
        // SAFETY: `NmeCreateDeviceSoftVideo` has the standard Cinemo class-factory signature.
        let create = unsafe { core::mem::transmute::<*mut c_void, CreateFn>(sym) };
        unsafe { forward_with_shm_url(out, attr, create) }
    }
}

#[cfg(test)]
mod tests {
    use core::ffi::{CStr, c_int, c_void};
    use std::cell::RefCell;

    use super::*;

    fn rewrite(url: &str) -> Option<String> {
        with_shm_swap_chain(url.as_bytes())
            .map(|bytes| CStr::from_bytes_with_nul(&bytes).unwrap().to_str().unwrap().to_owned())
    }

    #[test]
    fn appends_wayland_shm_when_swap_chain_is_absent() {
        assert_eq!(rewrite("CinemoVideo").as_deref(), Some("CinemoVideo?swap-chain=Wayland-SHM"));
        assert_eq!(rewrite("").as_deref(), Some("?swap-chain=Wayland-SHM"));
        assert_eq!(
            rewrite("?ivi-name=CARPLAY_MAIN_ZONE").as_deref(),
            Some("?ivi-name=CARPLAY_MAIN_ZONE&swap-chain=Wayland-SHM")
        );
        assert_eq!(
            rewrite("?ivi-name=CARPLAY_MAIN_ZONE?opaque=1").as_deref(),
            Some("?ivi-name=CARPLAY_MAIN_ZONE?opaque=1&swap-chain=Wayland-SHM")
        );
        // Cinemo's parser splits strictly on `&`, so a second `?` does not start a parameter.
        assert_eq!(
            rewrite("?ivi-name=CARPLAY_MAIN_ZONE?swap-chain=Dummy").as_deref(),
            Some("?ivi-name=CARPLAY_MAIN_ZONE?swap-chain=Dummy&swap-chain=Wayland-SHM")
        );
        assert_eq!(rewrite("CinemoVideo?").as_deref(), Some("CinemoVideo?swap-chain=Wayland-SHM"));
        assert_eq!(
            rewrite("CinemoVideo?opaque=1&").as_deref(),
            Some("CinemoVideo?opaque=1&swap-chain=Wayland-SHM")
        );
        assert_eq!(
            rewrite("CinemoVideo?other-swap-chain=foo").as_deref(),
            Some("CinemoVideo?other-swap-chain=foo&swap-chain=Wayland-SHM")
        );
    }

    #[test]
    fn leaves_explicit_swap_chain_untouched() {
        assert_eq!(rewrite("CinemoVideo?swap-chain=Wayland-SHM"), None);
        assert_eq!(rewrite("CinemoVideo?opaque=1&swap-chain=Dummy"), None);
        assert_eq!(rewrite("?swap-chain=Painter&opaque=1"), None);
    }

    thread_local! {
        static SEEN_URL: RefCell<Option<String>> = const { RefCell::new(None) };
        static SEEN_PTR: RefCell<usize> = const { RefCell::new(0) };
        static RETURN_STATUS: RefCell<c_int> = const { RefCell::new(0) };
    }

    unsafe extern "C" fn mock_create(
        out: *mut *mut c_void,
        attr: *mut NmeClassAttributes,
    ) -> c_int {
        if !attr.is_null() {
            // SAFETY: test passes valid `attr` and NUL-terminated URL.
            let url = unsafe { (*attr).url };
            SEEN_PTR.with(|cell| *cell.borrow_mut() = url as usize);
            let text = if url.is_null() {
                None
            } else {
                Some(unsafe { CStr::from_ptr(url) }.to_str().unwrap().to_owned())
            };
            SEEN_URL.with(|cell| *cell.borrow_mut() = text);
        }
        if !out.is_null() {
            // SAFETY: test passes a valid stack slot.
            unsafe { *out = 0x1234 as *mut c_void };
        }
        RETURN_STATUS.with(|cell| *cell.borrow())
    }

    #[test]
    fn forward_swaps_and_restores_url_on_success_and_error() {
        let orig = c"CinemoVideo";
        let mut attr = NmeClassAttributes { url: orig.as_ptr() };
        let mut out = core::ptr::null_mut();

        RETURN_STATUS.with(|cell| *cell.borrow_mut() = 0);
        // SAFETY: valid stack `out` and `attr`.
        let status = unsafe { forward_with_shm_url(&mut out, &mut attr, mock_create) };
        assert_eq!(status, 0);
        assert_eq!(out, 0x1234 as *mut c_void);
        assert_eq!(attr.url, orig.as_ptr());
        assert_eq!(
            SEEN_URL.with(|cell| cell.borrow().clone()).as_deref(),
            Some("CinemoVideo?swap-chain=Wayland-SHM")
        );

        RETURN_STATUS.with(|cell| *cell.borrow_mut() = 12);
        // SAFETY: valid stack `out` and `attr`.
        let status = unsafe { forward_with_shm_url(&mut out, &mut attr, mock_create) };
        assert_eq!(status, 12);
        assert_eq!(attr.url, orig.as_ptr());
    }

    /// The URL a device registers under, as Cinemo's own `create` leaves it.
    const DEVICE_URL: &CStr = c"CinemoVideo?swap-chain=Wayland-SHM&surface=00138040";

    unsafe extern "C" fn create_with_own_url(
        _: *mut *mut c_void,
        attr: *mut NmeClassAttributes,
    ) -> c_int {
        // SAFETY: test passes valid `attr`.
        unsafe { (*attr).url = DEVICE_URL.as_ptr() };
        0
    }

    #[test]
    fn forward_keeps_the_url_of_the_new_device() {
        let mut attr = NmeClassAttributes { url: c"CinemoVideo".as_ptr() };
        let mut out = core::ptr::null_mut();
        // SAFETY: valid stack `out` and `attr`.
        let status = unsafe { forward_with_shm_url(&mut out, &mut attr, create_with_own_url) };
        assert_eq!(status, 0);
        assert_eq!(attr.url, DEVICE_URL.as_ptr());
    }

    #[test]
    fn forward_passes_through_explicit_swap_chain_without_swapping() {
        let orig = c"CinemoVideo?swap-chain=Dummy";
        let mut attr = NmeClassAttributes { url: orig.as_ptr() };
        let mut out = core::ptr::null_mut();
        RETURN_STATUS.with(|cell| *cell.borrow_mut() = 0);

        // SAFETY: valid stack `out` and `attr`.
        let status = unsafe { forward_with_shm_url(&mut out, &mut attr, mock_create) };
        assert_eq!(status, 0);
        assert_eq!(attr.url, orig.as_ptr());
        assert_eq!(SEEN_PTR.with(|cell| *cell.borrow()), orig.as_ptr() as usize);
        assert_eq!(
            SEEN_URL.with(|cell| cell.borrow().clone()).as_deref(),
            Some("CinemoVideo?swap-chain=Dummy")
        );
    }

    #[test]
    fn forward_handles_null_url_and_null_attr() {
        let mut attr = NmeClassAttributes { url: core::ptr::null() };
        let mut out = core::ptr::null_mut();
        RETURN_STATUS.with(|cell| *cell.borrow_mut() = 0);
        // SAFETY: valid stack `out` and `attr` with null URL.
        let status = unsafe { forward_with_shm_url(&mut out, &mut attr, mock_create) };
        assert_eq!(status, 0);
        assert!(attr.url.is_null());
        assert_eq!(
            SEEN_URL.with(|cell| cell.borrow().clone()).as_deref(),
            Some("?swap-chain=Wayland-SHM")
        );

        SEEN_URL.with(|cell| *cell.borrow_mut() = None);
        // SAFETY: null `attr` is forwarded safely without dereferencing.
        let status = unsafe { forward_with_shm_url(&mut out, core::ptr::null_mut(), mock_create) };
        assert_eq!(status, 0);
        assert_eq!(SEEN_URL.with(|cell| cell.borrow().clone()), None);
    }
}
