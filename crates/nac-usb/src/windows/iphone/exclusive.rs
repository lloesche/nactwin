//! Something only one process on this PC may do at a time, whoever runs it: a thin layer over
//! Windows' named objects.

use std::io;
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::ptr::null;

use windows_sys::Win32::Foundation::{ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND};
use windows_sys::Win32::System::Threading::{
    CreateMutexW, OpenMutexW, SYNCHRONIZATION_SYNCHRONIZE,
};

use super::super::devnode::wide;

/// While it lives, nobody else gets one of the same name. Windows drops it with the process, however
/// that ends.
#[must_use]
pub(super) struct Exclusive {
    _mutex: OwnedHandle,
}

impl Exclusive {
    /// Takes `name`, one that starts with `Global\` for all users' sessions; `None` if somebody has
    /// it.
    pub fn take(name: &str) -> io::Result<Option<Self>> {
        let name = wide(name);
        // That it exists is what counts, not who owns it: so nobody has to give it back.
        // SAFETY: no security attributes, and `name` is a NUL-terminated string.
        let mutex = unsafe { CreateMutexW(null(), 0, name.as_ptr()) };
        let err = io::Error::last_os_error();
        if mutex.is_null() {
            return Err(err);
        }
        // SAFETY: the handle was just opened and is owned by nothing else.
        let mutex = unsafe { OwnedHandle::from_raw_handle(mutex) };
        let is_new = err.raw_os_error() != Some(ERROR_ALREADY_EXISTS as i32);
        Ok(is_new.then_some(Self { _mutex: mutex }))
    }

    /// Whether somebody has `name`.
    pub fn is_taken(name: &str) -> bool {
        let name = wide(name);
        // SAFETY: `name` is a NUL-terminated string.
        let mutex = unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, 0, name.as_ptr()) };
        if mutex.is_null() {
            // One of an administrator's process may be there and not for us to open.
            let err = io::Error::last_os_error();
            return err.raw_os_error() != Some(ERROR_FILE_NOT_FOUND as i32);
        }
        // SAFETY: the handle was just opened and is owned by nothing else.
        drop(unsafe { OwnedHandle::from_raw_handle(mutex) });
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_taken_once_until_it_is_dropped() {
        let name = format!(r"Global\nactwin-test-{}", std::process::id());
        assert!(!Exclusive::is_taken(&name));
        let taken = Exclusive::take(&name).unwrap().unwrap();
        assert!(Exclusive::is_taken(&name));
        assert!(Exclusive::take(&name).unwrap().is_none());
        drop(taken);
        assert!(!Exclusive::is_taken(&name));
        assert!(Exclusive::take(&name).unwrap().is_some());
    }
}
