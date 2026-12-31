//! The local file store: files on disk under a root, named by their sha256
//! (`root/ab/abcdef…`), content-addressed like the port asks for.

use async_trait::async_trait;
use letopis_core::capture::FileRef;
use letopis_core::error::FileError;
use letopis_core::ports::FileStore;
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

/// Serial for temp file names, so two writes never share one (with the pid).
static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Files on disk under `root`, named by their sha256 (`root/ab/abcdef…`).
pub struct LocalFileStore {
    root: PathBuf,
}

impl LocalFileStore {
    /// A store rooted at `root`.
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    /// The path of the file with this sha: `root/ab/abcdef…`.
    fn path(&self, sha: &str) -> PathBuf {
        self.root.join(&sha[..2]).join(&sha[2..])
    }
}

/// Whether `sha` is a 64-character hex string, so it is safe to split into a path.
fn is_sha(sha: &str) -> bool {
    sha.len() == 64 && sha.bytes().all(|b| b.is_ascii_hexdigit())
}

#[async_trait]
impl FileStore for LocalFileStore {
    /// Stores the bytes under their sha256 and returns their ref. The same bytes give the same
    /// ref and are not written twice.
    ///
    /// # Errors
    ///
    /// [`FileError::Io`] when creating folders, writing the temp file or renaming it fails.
    async fn put(
        &self,
        bytes: &[u8],
        mime: &str,
        name: Option<&str>,
    ) -> Result<FileRef, FileError> {
        let sha = hex::encode(Sha256::digest(bytes));
        let dir = self.root.join(&sha[..2]);
        tokio::fs::create_dir_all(&dir)
            .await
            .map_err(|e| FileError::Io(e.to_string()))?;
        let path = dir.join(&sha[2..]);
        if !tokio::fs::try_exists(&path)
            .await
            .map_err(|e| FileError::Io(e.to_string()))?
        {
            // Write to a temp file in the same folder, then rename: readers never see half a
            // file, and a crash leaves the temp behind, not a broken capture file.
            let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let tmp = dir.join(format!(".tmp-{}-{seq}", std::process::id()));
            tokio::fs::write(&tmp, bytes)
                .await
                .map_err(|e| FileError::Io(e.to_string()))?;
            if let Err(e) = tokio::fs::rename(&tmp, &path).await {
                let _ = tokio::fs::remove_file(&tmp).await;
                return Err(FileError::Io(e.to_string()));
            }
        }
        Ok(FileRef {
            sha256: sha,
            mime: mime.to_string(),
            name: name.map(str::to_string),
            bytes: bytes.len() as u64,
            duration_secs: None,
        })
    }

    /// Reads a file by its sha256.
    ///
    /// # Errors
    ///
    /// [`FileError::NotFound`] when no file (or no valid sha) matches; [`FileError::Io`] when
    /// reading fails.
    async fn get(&self, sha256: &str) -> Result<Vec<u8>, FileError> {
        if !is_sha(sha256) {
            return Err(FileError::NotFound(sha256.to_string()));
        }
        match tokio::fs::read(self.path(sha256)).await {
            Ok(bytes) => Ok(bytes),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                Err(FileError::NotFound(sha256.to_string()))
            }
            Err(e) => Err(FileError::Io(e.to_string())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Put then get returns the same bytes; the same bytes give the same ref.
    #[tokio::test]
    async fn put_then_get_roundtrips_and_dedups() {
        let dir = tempfile::tempdir().unwrap();
        let store = LocalFileStore::new(dir.path().to_path_buf());
        let bytes = b"hello letopis";

        let first = store
            .put(bytes, "text/plain", Some("note.txt"))
            .await
            .unwrap();
        assert_eq!(first.sha256.len(), 64);
        assert!(
            first.sha256.bytes().all(|b| b.is_ascii_hexdigit()),
            "lowercase hex sha"
        );
        let on_disk = dir.path().join(&first.sha256[..2]).join(&first.sha256[2..]);
        assert!(on_disk.exists(), "stored under root/ab/abcdef…");

        let again = store
            .put(bytes, "text/plain", Some("note.txt"))
            .await
            .unwrap();
        assert_eq!(first, again, "the same bytes give the same ref");
        assert_eq!(store.get(&first.sha256).await.unwrap(), bytes);
    }

    /// An unknown sha is `NotFound`.
    #[tokio::test]
    async fn unknown_sha_is_not_found() {
        let dir = tempfile::tempdir().unwrap();
        let store = LocalFileStore::new(dir.path().to_path_buf());

        let err = store.get(&"0".repeat(64)).await.unwrap_err();
        assert!(matches!(err, FileError::NotFound(_)), "got {err:?}");
    }
}
