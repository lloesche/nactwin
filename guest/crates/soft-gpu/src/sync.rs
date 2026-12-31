//! Locks, one-time initialisation and per-thread values on the host process's pthreads (the
//! library runs on any thread a client renders from).

use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::ffi::c_void;

pub use guest_runtime::sync::{Guard, Lock};

use crate::ffi::libc::{self, PthreadKey};

/// A value made on first use and kept for the life of the process. A failed attempt is kept
/// too: it isn't retried.
pub struct Once<T: 'static> {
    value: Lock<Option<Option<&'static T>>>,
}

impl<T: Send + Sync> Once<T> {
    pub const fn new() -> Self {
        Once { value: Lock::new(None) }
    }

    /// The value, made by `make` if this is the first call.
    pub fn get_or_init(&self, make: impl FnOnce() -> Option<T>) -> Option<&'static T> {
        let mut value = self.value.lock();
        *value.get_or_insert_with(|| make().map(|made| &*Box::leak(Box::new(made))))
    }

    /// The value, if it has been made.
    pub fn get(&self) -> Option<&'static T> {
        self.value.lock().flatten()
    }
}

/// A per-thread `i32`, zero on every thread until set.
pub struct ThreadValue {
    key: Once<PthreadKey>,
}

impl ThreadValue {
    pub const fn new() -> Self {
        ThreadValue { key: Once::new() }
    }

    fn key(&self) -> Option<PthreadKey> {
        let key = self.key.get_or_init(|| {
            let mut key = 0;
            // SAFETY: plain C call writing to `key`.
            (unsafe { libc::pthread_key_create(&mut key, None) } == 0).then_some(key)
        });
        key.copied()
    }

    pub fn get(&self) -> i32 {
        // SAFETY: a key this value created; the stored pointer is an integer, never dereferenced.
        self.key().map_or(0, |key| unsafe { libc::pthread_getspecific(key) } as isize as i32)
    }

    pub fn set(&self, value: i32) {
        if let Some(key) = self.key() {
            // SAFETY: as above.
            unsafe { libc::pthread_setspecific(key, value as isize as *const c_void) };
        }
    }
}

/// Thread-safe table mapping opaque C handle pointers (the `Arc` payload address) to shared Rust
/// objects. `remove` returns the removed `Arc` outside the table lock so callers never drop objects
/// while holding the table lock.
pub struct HandleTable<T>(Lock<Vec<Arc<T>>>);

impl<T: Send + Sync> HandleTable<T> {
    pub const fn new() -> Self {
        Self(Lock::new(Vec::new()))
    }

    pub fn insert(&self, value: Arc<T>) -> *mut c_void {
        let handle = Arc::as_ptr(&value).cast_mut().cast();
        self.0.lock().push(value);
        handle
    }

    pub fn get(&self, handle: *mut c_void) -> Option<Arc<T>> {
        if handle.is_null() {
            return None;
        }
        self.0.lock().iter().find(|item| Arc::as_ptr(item).cast_mut().cast() == handle).cloned()
    }

    pub fn contains(&self, handle: *mut c_void) -> bool {
        if handle.is_null() {
            return false;
        }
        self.0.lock().iter().any(|item| Arc::as_ptr(item).cast_mut().cast() == handle)
    }

    pub fn find_handle(&self, mut predicate: impl FnMut(&T) -> bool) -> *mut c_void {
        self.0
            .lock()
            .iter()
            .find(|item| predicate(item))
            .map_or(core::ptr::null_mut(), |item| Arc::as_ptr(item).cast_mut().cast())
    }

    pub fn remove(&self, handle: *mut c_void) -> Option<Arc<T>> {
        if handle.is_null() {
            return None;
        }
        let mut items = self.0.lock();
        let pos = items.iter().position(|item| Arc::as_ptr(item).cast_mut().cast() == handle);
        pos.map(|i| items.swap_remove(i))
    }

    pub fn is_empty(&self) -> bool {
        self.0.lock().is_empty()
    }
}
