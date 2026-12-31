//! Pthread mutex wrapper shared by `no_std` guest libraries (`soft-gpu`, `soft-vpu`).

use core::cell::UnsafeCell;
use core::ffi::c_int;
use core::ops::{Deref, DerefMut};

/// `pthread_mutex_t` on 32-bit ARM glibc: 24 bytes, all zero when statically initialised.
#[repr(C, align(4))]
struct PthreadMutex([u8; 24]);

impl PthreadMutex {
    const INIT: PthreadMutex = PthreadMutex([0; 24]);
}

#[link(name = "pthread")]
unsafe extern "C" {
    fn pthread_mutex_lock(mutex: *mut PthreadMutex) -> c_int;
    fn pthread_mutex_unlock(mutex: *mut PthreadMutex) -> c_int;
}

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
        unsafe { pthread_mutex_lock(self.mutex.get()) };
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
        unsafe { pthread_mutex_unlock(self.lock.mutex.get()) };
    }
}
