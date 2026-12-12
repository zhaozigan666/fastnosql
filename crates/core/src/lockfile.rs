use std::fs::{File, OpenOptions, TryLockError};
use std::path::Path;

use crate::error::{Error, Result};

/// Exclusive advisory lock on a sibling file, held for the lifetime of a handle.
///
/// Uses the OS file lock (`LockFileEx` on Windows, `flock` elsewhere) so a second
/// process fails fast instead of interleaving appends into the same log.
pub struct FileLock {
    file: File,
}

impl FileLock {
    pub fn acquire(path: &Path) -> Result<FileLock> {
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path)?;
        match file.try_lock() {
            Ok(()) => Ok(FileLock { file }),
            Err(TryLockError::WouldBlock) => Err(Error::Locked(format!(
                "{} is held by another process",
                path.display()
            ))),
            Err(TryLockError::Error(e)) => Err(e.into()),
        }
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}
