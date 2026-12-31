//! The collector's state (`~/.local/state/letopis/collect.json`): per-source watermark
//! and `last_run`. Written atomically — stage a temp file next to it, fsync it, rename
//! (and fsync the directory best effort) — and only after the batch it covers was
//! accepted, so an interrupted write leaves the old file intact.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Why state could not be read or written. State carries no secrets, so error texts may
/// name values.
#[derive(Debug, Error)]
pub enum StateError {
    /// A read, write or rename failed.
    #[error("state {}: {source}", path.display())]
    Io {
        /// The path involved.
        path: PathBuf,
        /// The underlying I/O error.
        source: std::io::Error,
    },
    /// The file is not valid state JSON.
    #[error("state is not valid JSON: {0}")]
    BadJson(String),
}

/// One source's watermark: where the next read continues from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FirefoxWatermark {
    /// The highest visit id scanned; the next read asks for `v.id >` this. Filtered-out
    /// rows are included, so a filtered row is never re-read.
    pub last_visit_id: i64,
    /// That visit's `visit_date` in microseconds since the epoch; kept for display —
    /// each record's `at` comes from its own visit's date.
    pub last_visit_date_us: i64,
}

/// The folders source's state: every file already sent, keyed by its absolute path.
/// Only new or changed files (size or mtime) are sent again; a removed file is never
/// deleted on the hub, `status` counts the gone ones by statting them.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FoldersState {
    /// path -> [size, mtime_ns]; compact, so a large archive stays a small file.
    pub files: BTreeMap<String, [i64; 2]>,
}

/// The whole state file.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct State {
    /// The Firefox watermark; absent before the first accepted batch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub firefox: Option<FirefoxWatermark>,
    /// The folders source's file state; absent before the first accepted batch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folders: Option<FoldersState>,
    /// When the last run finished; set by the CLI after a run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run: Option<Timestamp>,
}

/// Reads the state at `path`; a missing file is the default (empty) state.
///
/// # Errors
///
/// [`StateError::Io`] when the file cannot be read, [`StateError::BadJson`] when it is
/// not valid state JSON (the file is left alone; the operator fixes or removes it).
pub fn load(path: &Path) -> Result<State, StateError> {
    match std::fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text).map_err(|e| StateError::BadJson(e.to_string())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(State::default()),
        Err(source) => Err(StateError::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// Saves atomically: [`write_staged`] then [`commit`]. Only call after the batches the
/// state covers were accepted.
///
/// # Errors
///
/// As [`write_staged`] and [`commit`].
pub fn save(state: &State, path: &Path) -> Result<(), StateError> {
    let staged = write_staged(state, path)?;
    commit(&staged, path)
}

/// Writes `state` to a temp file next to `path` (`<path>.tmp`), fsyncs it, and returns
/// its path, without renaming. The file at `path` is untouched until [`commit`], so an
/// interrupted write (temp written, rename never happens) leaves the old state readable;
/// the fsync makes the staged bytes durable before the rename exposes them.
///
/// # Errors
///
/// [`StateError::Io`] when the parent directory cannot be created, the temp file
/// written or fsynced.
pub fn write_staged(state: &State, path: &Path) -> Result<PathBuf, StateError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|source| StateError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    let staged = staged_path(path);
    let text =
        serde_json::to_string_pretty(state).map_err(|e| StateError::BadJson(e.to_string()))?;
    let mut file = std::fs::File::create(&staged).map_err(|source| StateError::Io {
        path: staged.clone(),
        source,
    })?;
    std::io::Write::write_all(&mut file, format!("{text}\n").as_bytes()).map_err(|source| {
        StateError::Io {
            path: staged.clone(),
            source,
        }
    })?;
    file.sync_all().map_err(|source| StateError::Io {
        path: staged.clone(),
        source,
    })?;
    Ok(staged)
}

/// Renames a staged file onto `path` (the atomic half of [`save`]), then fsyncs the
/// parent directory best effort so the new entry itself is durable.
///
/// # Errors
///
/// [`StateError::Io`] when the rename fails; the staged file stays where it is.
pub fn commit(staged: &Path, path: &Path) -> Result<(), StateError> {
    std::fs::rename(staged, path).map_err(|source| StateError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    if let Some(dir) = path
        .parent()
        .and_then(|parent| std::fs::File::open(parent).ok())
    {
        let _ = dir.sync_all();
    }
    Ok(())
}

/// The temp file name for `path`: the same name with `.tmp` appended, in the same
/// directory, so the rename stays on one filesystem.
fn staged_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".tmp");
    PathBuf::from(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_round_trips() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("collect.json");
        let state = State {
            firefox: Some(FirefoxWatermark {
                last_visit_id: 4242,
                last_visit_date_us: 1_734_600_000_000_000,
            }),
            folders: Some(FoldersState {
                files: BTreeMap::from([("/home/owner/a.md".to_string(), [12i64, 34])]),
            }),
            last_run: Some(
                Timestamp::from_microsecond(1_734_600_000_000_000).expect("a valid timestamp"),
            ),
        };
        save(&state, &path).expect("save");
        assert_eq!(load(&path).expect("load"), state);
        // The temp file is gone after a successful save.
        assert!(!staged_path(&path).exists());
    }

    #[test]
    fn interrupted_write_leaves_the_old_file_intact() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("collect.json");
        let old = State::default();
        save(&old, &path).expect("save");
        // Stage a new state but never rename: the file at `path` must still read old.
        let staged = write_staged(
            &State {
                firefox: Some(FirefoxWatermark {
                    last_visit_id: 99,
                    last_visit_date_us: 0,
                }),
                folders: None,
                last_run: None,
            },
            &path,
        )
        .expect("stage");
        assert!(staged.exists());
        assert_eq!(load(&path).expect("load"), old);
        // Committing completes the write.
        commit(&staged, &path).expect("commit");
        let loaded = load(&path).expect("load");
        assert_eq!(
            loaded.firefox,
            Some(FirefoxWatermark {
                last_visit_id: 99,
                last_visit_date_us: 0
            })
        );
    }

    #[test]
    fn missing_state_is_the_default() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("nested").join("collect.json");
        assert_eq!(load(&path).expect("load"), State::default());
    }

    #[test]
    fn staged_file_is_complete_and_durable_before_the_rename() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("collect.json");
        let state = State {
            firefox: Some(FirefoxWatermark {
                last_visit_id: 7,
                last_visit_date_us: 0,
            }),
            folders: None,
            last_run: None,
        };
        // write_staged writes and fsyncs the temp file: a fresh handle reads the
        // whole state back before any rename happens.
        let staged = write_staged(&state, &path).expect("stage");
        let text = std::fs::read_to_string(&staged).expect("read staged");
        assert!(text.contains("\"last_visit_id\": 7"), "staged text: {text}");
        commit(&staged, &path).expect("commit");
        assert_eq!(load(&path).expect("load"), state);
    }

    #[test]
    fn broken_state_is_an_error_not_a_reset() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("collect.json");
        std::fs::write(&path, "not json").expect("write");
        assert!(matches!(load(&path), Err(StateError::BadJson(_))));
    }
}
