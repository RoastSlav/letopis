//! The vault on disk: [`DirVaultWriter`] writes rendered notes under the vault root,
//! atomically (temp file and rename), skipping writes whose bytes are unchanged so the
//! export job never touches an mtime it need not.

use async_trait::async_trait;
use letopis_core::error::FileError;
use letopis_core::ports::VaultWriter;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Serial for temp file names, so two writes never share one (with the pid).
static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// The folder never listed or touched: the user's Obsidian settings.
const PRIVATE_DIR: &str = ".obsidian";

/// Writes the vault under `root`: relative `.md` paths with `/`, atomic writes, and a
/// listing of everything it manages.
pub struct DirVaultWriter {
    root: PathBuf,
}

impl DirVaultWriter {
    /// A writer rooted at `root`. Trailing slashes and `.` components are normalised away,
    /// so the empty-folder cleanup compares the root exactly.
    pub fn new(root: PathBuf) -> Self {
        Self {
            root: root.components().collect(),
        }
    }

    /// The full path of a vault path, refusing anything that could leave `root`: empty
    /// paths, absolute paths and `..` components are [`FileError::Io`].
    fn resolve(&self, path: &str) -> Result<PathBuf, FileError> {
        if path.is_empty() {
            return Err(FileError::Io("empty vault path".to_string()));
        }
        let candidate = Path::new(path);
        if candidate.is_absolute()
            || candidate
                .components()
                .any(|component| component == Component::ParentDir)
        {
            return Err(FileError::Io(format!(
                "unsafe vault path {path:?}: it must be relative and without .."
            )));
        }
        Ok(self.root.join(candidate))
    }

    /// Removes `dir` and its empty ancestors up to (not including) the root, stopping at
    /// the first folder that holds something else, at the root, or at a folder already
    /// gone (a concurrent export may have pruned it first).
    async fn prune_empty(&self, dir: Option<&Path>) -> Result<(), FileError> {
        let mut current = dir;
        while let Some(folder) = current {
            if folder == self.root {
                break;
            }
            let mut entries = match tokio::fs::read_dir(folder).await {
                Ok(entries) => entries,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
                Err(e) => return Err(FileError::Io(e.to_string())),
            };
            let next = entries
                .next_entry()
                .await
                .map_err(|e| FileError::Io(e.to_string()))?;
            if next.is_some() {
                break; // not empty: the folder stays
            }
            if tokio::fs::remove_dir(folder).await.is_err() {
                break; // raced: gone or not empty after all
            }
            current = folder.parent();
        }
        Ok(())
    }

    /// Walks the root breadth-first, pushing the relative path of every `.md` file into
    /// `out`. Folders named `.obsidian` are skipped entirely; a missing root lists nothing.
    async fn walk(&self, out: &mut Vec<String>) -> Result<(), FileError> {
        let mut stack = vec![(self.root.clone(), PathBuf::new())];
        while let Some((dir, prefix)) = stack.pop() {
            let mut entries = match tokio::fs::read_dir(&dir).await {
                Ok(entries) => entries,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(FileError::Io(e.to_string())),
            };
            while let Some(entry) = entries
                .next_entry()
                .await
                .map_err(|e| FileError::Io(e.to_string()))?
            {
                let file_name = entry.file_name();
                let Some(name) = file_name.to_str() else {
                    continue; // not valid UTF-8: nothing we manage
                };
                if name == PRIVATE_DIR {
                    continue;
                }
                let file_type = entry
                    .file_type()
                    .await
                    .map_err(|e| FileError::Io(e.to_string()))?;
                if file_type.is_dir() {
                    stack.push((entry.path(), prefix.join(name)));
                } else if name.ends_with(".md") {
                    out.push(prefix.join(name).to_string_lossy().into_owned());
                }
            }
        }
        Ok(())
    }
}

#[async_trait]
impl VaultWriter for DirVaultWriter {
    /// Writes the note unless the file already holds these bytes — then nothing happens
    /// and the mtime stays. The write itself is a temp file in the same folder followed by
    /// a rename, so readers never see half a note.
    ///
    /// # Errors
    ///
    /// [`FileError::Io`] when the path is unsafe, the file cannot be read to compare, or
    /// creating the folders, the temp file or the rename fails.
    async fn write(&self, path: &str, contents: &str) -> Result<(), FileError> {
        let target = self.resolve(path)?;
        let bytes = contents.as_bytes();
        match tokio::fs::read(&target).await {
            Ok(existing) if existing == bytes => return Ok(()),
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(FileError::Io(e.to_string())),
        }
        if let Some(parent) = target.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|e| FileError::Io(e.to_string()))?;
        }
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = target.with_file_name(format!(".tmp-{}-{seq}", std::process::id()));
        tokio::fs::write(&tmp, bytes)
            .await
            .map_err(|e| FileError::Io(e.to_string()))?;
        if let Err(e) = tokio::fs::rename(&tmp, &target).await {
            let _ = tokio::fs::remove_file(&tmp).await;
            return Err(FileError::Io(e.to_string()));
        }
        Ok(())
    }

    /// Removes the file and any folders it leaves empty, up to (not including) the root.
    /// A missing file is fine.
    ///
    /// # Errors
    ///
    /// [`FileError::Io`] when the path is unsafe or the removal fails.
    async fn remove(&self, path: &str) -> Result<(), FileError> {
        let target = self.resolve(path)?;
        match tokio::fs::remove_file(&target).await {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(FileError::Io(e.to_string())),
        }
        self.prune_empty(target.parent()).await
    }

    /// Reads the file's text; `None` when it does not exist.
    ///
    /// # Errors
    ///
    /// [`FileError::Io`] when the path is unsafe, the read fails, or the file is not
    /// valid UTF-8.
    async fn read(&self, path: &str) -> Result<Option<String>, FileError> {
        let target = self.resolve(path)?;
        match tokio::fs::read(&target).await {
            Ok(bytes) => String::from_utf8(bytes)
                .map(Some)
                .map_err(|e| FileError::Io(format!("{path:?} is not valid UTF-8: {e}"))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(FileError::Io(e.to_string())),
        }
    }

    /// Every `.md` file under the root, relative with `/` and sorted — except anything
    /// under `.obsidian/`.
    ///
    /// # Errors
    ///
    /// [`FileError::Io`] when reading a folder fails.
    async fn list(&self) -> Result<Vec<String>, FileError> {
        let mut out = Vec::new();
        self.walk(&mut out).await?;
        out.sort();
        Ok(out)
    }
}
