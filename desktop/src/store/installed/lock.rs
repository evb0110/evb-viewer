//! One process writes a store. The profile lock does not say so by itself: a
//! link to the profile can change while the app runs, and the next start then
//! finds another profile with the same store.
use crate::store::fsio;
use std::{
    fs::{File, OpenOptions, TryLockError},
    io,
    path::Path,
};

/// It stays beside the store. Removing it would let two owners lock two files.
const FILE_NAME: &str = "native-store.lock";

pub(in crate::store) struct StoreLock(File);

impl StoreLock {
    pub(in crate::store) fn new(namespace: &Path) -> io::Result<Self> {
        let path = namespace.join(FILE_NAME);
        fsio::assert_no_symlink(&path)?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        match file.try_lock() {
            Ok(()) => Ok(Self(file)),
            Err(TryLockError::WouldBlock) => Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "another EVB Viewer process uses the document store",
            )),
            // The profile lock still excludes every ordinary second start.
            Err(TryLockError::Error(error)) if error.kind() == io::ErrorKind::Unsupported => {
                stderr_line!("evb-viewer-next: the document store cannot be locked: {error}");
                Ok(Self(file))
            }
            Err(TryLockError::Error(error)) => Err(error),
        }
    }

    pub(super) fn of_existing(namespace: &Path) -> io::Result<Option<Self>> {
        match Self::new(namespace) {
            Err(error) if fsio::is_missing(&error) => Ok(None),
            lock => lock.map(Some),
        }
    }

    /// Lets the next start have the store, also while something here still has the file open: a fork in
    /// another thread until exec, or a thread that hangs in a drive while the process ends.
    pub(in crate::store) fn release(&self) {
        let _ = self.0.unlock();
    }

    #[cfg(all(test, unix))]
    pub(in crate::store) fn share_for_test(&self) {
        crate::store::testing::share_with_children(&self.0);
    }
}

impl Drop for StoreLock {
    fn drop(&mut self) {
        self.release();
    }
}
