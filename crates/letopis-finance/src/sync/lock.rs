//! One sync pass at a time: an exclusive lock on `<data_dir>/sync.lock`, held for the whole
//! pass. A pass that finds the lock held does nothing and says so, so a manual `sync` never
//! mislabels the hub job's live run (or the other way round). The lock is released when the
//! pass ends, however it ends.

use std::fs::File;
use std::path::Path;

use super::run::SyncError;
use crate::store::StoreError;

/// The lock file beside the database, held while a sync pass runs.
const SYNC_LOCK_FILE: &str = "sync.lock";

/// The exclusive lock one sync pass holds; dropping it ends the pass's claim.
pub struct SyncLock {
    file: File,
}

impl SyncLock {
    /// Try to take the pass lock in `data_dir`. `Ok(None)` when another pass holds it.
    pub fn try_acquire(data_dir: &Path) -> Result<Option<Self>, SyncError> {
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(data_dir.join(SYNC_LOCK_FILE))
            .map_err(StoreError::Io)?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Self { file })),
            Err(_) => Ok(None),
        }
    }
}

impl Drop for SyncLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}
