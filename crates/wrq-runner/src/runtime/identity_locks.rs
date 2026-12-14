//! Keep the registry locked only while finding an identity's lock, not while using it.

use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    sync::{Arc, Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard, Weak},
};

#[derive(Default)]
pub(crate) struct IdentityLocks<T = Mutex<()>> {
    entries: Mutex<BTreeMap<String, (Weak<T>, bool)>>,
    // Restored reservations fence starts only. The removal path still uses its live flags.
    restored: BTreeSet<String>,
}

impl<T: Default> IdentityLocks<T> {
    pub(crate) fn get(&self, identity: &str) -> io::Result<Arc<T>> {
        let mut entries = lock(&self.entries)?;
        entries.retain(|_, (entry, reserved)| *reserved || entry.strong_count() > 0);
        let (entry, _) = entries.entry(identity.to_owned()).or_default();
        if let Some(current) = entry.upgrade() {
            return Ok(current);
        }
        let new = Arc::new(T::default());
        *entry = Arc::downgrade(&new);
        Ok(new)
    }
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> io::Result<MutexGuard<'_, T>> {
    mutex
        .lock()
        .map_err(|error| io::Error::other(error.to_string()))
}

impl IdentityLocks<RwLock<()>> {
    pub(crate) fn with_restored(restored: BTreeSet<String>) -> Self {
        Self {
            restored,
            ..Self::default()
        }
    }

    // Reads and writes of the live flag are under the name's guard, not just the registry lock.
    pub(crate) fn reserved(&self, name: &str) -> io::Result<bool> {
        Ok(lock(&self.entries)?.get(name).is_some_and(|entry| entry.1))
    }

    pub(crate) fn reserve(&self, name: &str) -> io::Result<()> {
        lock(&self.entries)?.entry(name.to_owned()).or_default().1 = true;
        Ok(())
    }

    pub(crate) fn read<'a>(
        &self,
        name: &str,
        identity: &'a RwLock<()>,
    ) -> io::Result<RwLockReadGuard<'a, ()>> {
        let guard = identity
            .read()
            .map_err(|error| io::Error::other(error.to_string()))?;
        if self.restored.contains(name) || self.reserved(name)? {
            // Resolved names may contain private Compose environment values.
            return Err(io::Error::other("waiting for a volume removal to settle"));
        }
        Ok(guard)
    }
}

pub(crate) fn write(lock: &RwLock<()>) -> io::Result<RwLockWriteGuard<'_, ()>> {
    lock.write()
        .map_err(|error| io::Error::other(error.to_string()))
}
