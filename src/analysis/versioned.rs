//! A read-write lock that counts its writers, so data derived from the
//! protected value can be reused while the count is unchanged.

use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LockResult, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

#[derive(Default)]
pub struct VersionedLock<T> {
    lock: RwLock<T>,
    version: AtomicU64,
}

pub struct VersionedWriteGuard<'a, T> {
    guard: RwLockWriteGuard<'a, T>,
    version: &'a AtomicU64,
}

impl<T> VersionedLock<T> {
    pub fn new(value: T) -> Self {
        Self { lock: RwLock::new(value), version: AtomicU64::new(0) }
    }

    pub fn read(&self) -> LockResult<RwLockReadGuard<'_, T>> {
        self.lock.read()
    }

    /// Every write access counts as a change, whether or not it modifies the value.
    pub fn write(&self) -> LockResult<VersionedWriteGuard<'_, T>> {
        let wrap = |guard| {
            self.version.fetch_add(1, Ordering::AcqRel);
            VersionedWriteGuard { guard, version: &self.version }
        };
        match self.lock.write() {
            Ok(guard) => Ok(wrap(guard)),
            Err(poisoned) => Err(PoisonError::new(wrap(poisoned.into_inner()))),
        }
    }

    /// The number of write accesses so far. Read it while holding a read
    /// guard to pair it with the value seen through that guard.
    pub fn version(&self) -> u64 {
        self.version.load(Ordering::Acquire)
    }
}

impl<T> Deref for VersionedWriteGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.guard
    }
}

impl<T> DerefMut for VersionedWriteGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.guard
    }
}

impl<T> Drop for VersionedWriteGuard<'_, T> {
    fn drop(&mut self) {
        self.version.fetch_add(1, Ordering::AcqRel);
    }
}
