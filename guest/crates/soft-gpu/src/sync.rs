//! Locks, one-time initialisation and per-thread values on the host process's pthreads (the
//! library runs on any thread a client renders from).

use alloc::boxed::Box;
use core::cell::UnsafeCell;
use core::ffi::c_void;
use core::ops::{Deref, DerefMut};

use crate::ffi::libc::{self, PthreadKey, PthreadMutex};

/// A value behind a pthread mutex.
pub struct Lock<T> {
    mutex: UnsafeCell<PthreadMutex>,
    value: UnsafeCell<T>,
}

// SAFETY: the mutex serialises all access to the value.
unsafe impl<T: Send> Sync for Lock<T> {}
// SAFETY: moving the lock moves its value.
unsafe impl<T: Send> Send for Lock<T> {}

impl<T> Lock<T> {
    pub const fn new(value: T) -> Self {
        Lock { mutex: UnsafeCell::new(PthreadMutex::INIT), value: UnsafeCell::new(value) }
    }

    pub fn lock(&self) -> Guard<'_, T> {
        // SAFETY: an initialised, non-recursive mutex this guard alone unlocks.
        unsafe { libc::pthread_mutex_lock(self.mutex.get()) };
        Guard { lock: self }
    }
}

pub struct Guard<'a, T> {
    lock: &'a Lock<T>,
}

impl<T> Deref for Guard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        // SAFETY: the mutex is held for the guard's life.
        unsafe { &*self.lock.value.get() }
    }
}

impl<T> DerefMut for Guard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: the mutex is held for the guard's life, by this guard only.
        unsafe { &mut *self.lock.value.get() }
    }
}

impl<T> Drop for Guard<'_, T> {
    fn drop(&mut self) {
        // SAFETY: locked by this guard.
        unsafe { libc::pthread_mutex_unlock(self.lock.mutex.get()) };
    }
}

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
