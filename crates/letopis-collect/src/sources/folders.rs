//! The folders source: a read-only walk of the configured roots (the document
//! archive), and the collect records for the files that are new or changed since
//! the last run. Regular files only; hidden names, the excluded directory names and
//! symlinks (unless `follow_symlinks`) are skipped; unreadable directories and
//! non-UTF-8 names are counted, never fatal. The source never changes a file.

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use jiff::Timestamp;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::config::FoldersConfig;
use crate::sources::chat::clamp_bytes;
use crate::upload::WireRecord;

/// One file seen in a walk: its path and the two fields folder state keeps.
#[derive(Debug, Clone, PartialEq)]
pub struct FileEntry {
    /// The file's absolute path (the configured roots are canonicalised).
    pub path: PathBuf,
    /// The file's size in bytes.
    pub size: u64,
    /// The file's mtime in nanoseconds since the epoch; a pre-1970 mtime clamps
    /// to the epoch (0).
    pub mtime_ns: i64,
}

/// One walk's result: the files seen plus the warning counts.
#[derive(Debug, Default)]
pub struct Walk {
    /// The files seen, deterministic: roots in config order, entries sorted by
    /// name within each directory.
    pub entries: Vec<FileEntry>,
    /// True when the walk stopped at `max_files`.
    pub truncated: bool,
    /// Directories skipped: unreadable, or a configured root that does not exist.
    pub unreadable_dirs: usize,
    /// Names skipped because they are not valid UTF-8, files and directories.
    pub skipped_names: usize,
    /// Files skipped because their type or metadata could not be read.
    pub skipped_files: usize,
}

/// Walks the config's roots. Overlapping and nested roots are walked once (every
/// directory's canonical path is tracked); the hidden rule (names starting with
/// `.`) applies below a configured root, never to the roots themselves. Unreadable
/// directories and non-UTF-8 names are counted, never fatal.
pub fn walk(config: &FoldersConfig) -> Walk {
    let mut walk = Walk::default();
    let mut seen_roots: HashSet<PathBuf> = HashSet::new();
    let mut queue: VecDeque<PathBuf> = VecDeque::new();
    for root in &config.paths {
        match root.canonicalize() {
            Ok(canonical) => {
                if seen_roots.insert(canonical.clone()) {
                    queue.push_back(canonical);
                }
            }
            Err(_) => walk.unreadable_dirs += 1,
        }
    }
    // Every directory's canonical path is tracked on dequeue, whatever
    // `follow_symlinks` says: a root nested inside another root, a symlink loop,
    // or a second path to the same directory never walks twice.
    let mut visited_dirs: HashSet<PathBuf> = HashSet::new();
    'walk: while let Some(dir) = queue.pop_front() {
        let Ok(canonical) = dir.canonicalize() else {
            walk.unreadable_dirs += 1;
            continue;
        };
        if !visited_dirs.insert(canonical) {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            walk.unreadable_dirs += 1;
            continue;
        };
        let mut children: Vec<std::fs::DirEntry> = entries.filter_map(Result::ok).collect();
        children.sort_by_key(|entry| entry.path());
        for entry in children {
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                walk.skipped_names += 1;
                continue;
            };
            if name.starts_with('.') || config.exclude.iter().any(|excluded| excluded == name) {
                continue;
            }
            let path = entry.path();
            let Ok(file_type) = entry.file_type() else {
                walk.skipped_files += 1;
                continue;
            };
            if file_type.is_symlink() {
                if !config.follow_symlinks {
                    continue; // symlinked files are skipped too
                }
                let Ok(meta) = std::fs::metadata(&path) else {
                    walk.skipped_files += 1;
                    continue;
                };
                if meta.is_dir() {
                    queue.push_back(path); // the loop check happens on dequeue
                    continue;
                }
                if !meta.is_file() {
                    continue;
                }
                if walk.entries.len() >= config.max_files {
                    walk.truncated = true;
                    break 'walk;
                }
                push_entry(&mut walk, path, meta.len(), mtime_ns(&meta));
                continue;
            }
            if file_type.is_dir() {
                queue.push_back(path);
                continue;
            }
            if !file_type.is_file() {
                continue; // sockets, fifos and devices are not document files
            }
            let Ok(meta) = entry.metadata() else {
                walk.skipped_files += 1;
                continue;
            };
            if walk.entries.len() >= config.max_files {
                walk.truncated = true;
                break 'walk;
            }
            push_entry(&mut walk, path, meta.len(), mtime_ns(&meta));
        }
    }
    walk
}

/// One file onto the walk's list.
fn push_entry(walk: &mut Walk, path: PathBuf, size: u64, mtime_ns: i64) {
    walk.entries.push(FileEntry {
        path,
        size,
        mtime_ns,
    });
}

/// The mtime in nanoseconds since the epoch; a missing or pre-1970 mtime clamps
/// to the epoch (0).
fn mtime_ns(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|elapsed| i64::try_from(elapsed.as_nanos()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// X1's per-record limits, mirrored so a batch is never refused for length.
const MAX_KEY_BYTES: usize = 500;
const MAX_TITLE_CHARS: usize = 500;
const MAX_LOCATION_BYTES: usize = 2_000;
const MAX_TEXT_CHARS: usize = 8_000;
/// The most bytes read from one file for its beginning text (the `take` limit).
const MAX_TEXT_READ_BYTES: u64 = 32 * 1024;
/// The hash prefix length (hex chars) a long-path key carries after `#`.
const HASH_PREFIX_CHARS: usize = 16;

/// One file as a collect record: `kind = "file"`, the key is its absolute path.
#[derive(Debug, Clone)]
pub struct FileRecord {
    /// The file's absolute path as text — folder state keys on it, not on the
    /// possibly hash-suffixed wire key.
    pub path: String,
    /// The wire key: the absolute path, or a `#<hash prefix>` suffix when longer
    /// than 500 bytes, so two long paths stay distinct.
    pub key: String,
    /// The file name, clamped to 500 chars; `None` for a non-UTF-8 name.
    pub title: Option<String>,
    /// The absolute path, clamped to 2,000 bytes on a char boundary.
    pub location: String,
    /// The beginning of the file's text: a `text_extensions` file that is readable
    /// UTF-8 without NUL, cut to 8,000 chars; `None` otherwise.
    pub text: Option<String>,
    /// The mtime as RFC 3339.
    pub at: String,
    /// `{"size": <bytes>, "ext": "<extension or null>"}`.
    pub meta: Value,
    /// The file's size — folder state keeps it with the mtime.
    pub size: u64,
    /// The mtime in ns — folder state keeps it with the size.
    pub mtime_ns: i64,
}

impl WireRecord for FileRecord {
    /// The record as the hub's wire format sees it: the collect fields only.
    fn wire(&self) -> Value {
        json!({
            "kind": "file",
            "key": self.key,
            "title": self.title,
            "location": self.location,
            "text": self.text,
            "at": self.at,
            "meta": self.meta,
        })
    }
}

/// The entries that are new or changed since `files` (size or mtime differs), in
/// walk order; unchanged entries are skipped. A path that is not valid UTF-8 is
/// skipped: the hub's key is text. The texts are read later, per batch — see
/// [`record_for`].
pub fn changed_entries<'a>(
    entries: &'a [FileEntry],
    files: &BTreeMap<String, [i64; 2]>,
) -> Vec<&'a FileEntry> {
    entries
        .iter()
        .filter(|entry| {
            let Some(path) = entry.path.to_str() else {
                return false;
            };
            !files.get(path).is_some_and(|[size, mtime_ns]| {
                i64::try_from(entry.size).unwrap_or(i64::MAX) == *size
                    && *mtime_ns == entry.mtime_ns
            })
        })
        .collect()
}

/// Builds one record from a walk entry, reading its beginning text now: callers
/// build a batch's records just before the batch is sent, so a first run never
/// holds every changed file's text at once. `None` for a path that is not valid
/// UTF-8.
pub fn record_for(config: &FoldersConfig, entry: &FileEntry) -> Option<FileRecord> {
    let path = entry.path.to_str()?;
    let extension = Path::new(path)
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_lowercase());
    let is_text = extension.as_deref().is_some_and(|ext| {
        config
            .text_extensions
            .iter()
            .any(|wanted| wanted.eq_ignore_ascii_case(ext))
    });
    let title = Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .map(|name| clamp_chars(name, MAX_TITLE_CHARS));
    Some(FileRecord {
        path: path.to_string(),
        key: wire_key(path),
        title,
        location: clamp_bytes(path, MAX_LOCATION_BYTES),
        text: if is_text {
            leading_text(&entry.path)
        } else {
            None
        },
        at: at_text(entry.mtime_ns),
        meta: json!({ "size": entry.size, "ext": extension }),
        size: entry.size,
        mtime_ns: entry.mtime_ns,
    })
}

/// The wire key: the path as-is up to 500 bytes; a longer path keeps a cut prefix
/// plus `#` and a 16-hex-char hash prefix of the full path, staying unique.
fn wire_key(path: &str) -> String {
    if path.len() <= MAX_KEY_BYTES {
        return path.to_string();
    }
    let hash = Sha256::digest(path.as_bytes());
    let prefix: String = hash
        .iter()
        .take(HASH_PREFIX_CHARS / 2)
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let keep = MAX_KEY_BYTES - 1 - prefix.len();
    format!("{}#{prefix}", clamp_bytes(path, keep))
}

/// Cuts `text` to at most `max` chars, on a char boundary.
fn clamp_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        text.chars().take(max).collect()
    }
}

/// The mtime in ns as RFC 3339; the epoch for anything out of the range.
fn at_text(mtime_ns: i64) -> String {
    Timestamp::from_microsecond(mtime_ns / 1_000)
        .map(|timestamp| timestamp.to_string())
        .unwrap_or_else(|_| Timestamp::UNIX_EPOCH.to_string())
}

/// The beginning of the file's text: at most 32 KiB read; `None` when the file
/// cannot be read, holds a NUL, or has an interior invalid UTF-8 byte. A trailing
/// incomplete sequence (a multibyte char the read cut) is dropped.
fn leading_text(path: &Path) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    leading_text_from(&mut file)
}

/// Drains the reader — one `read` may return short, so `take` plus `read_to_end`
/// is the whole 32 KiB window — then applies the UTF-8 and NUL rules and cuts to
/// [`MAX_TEXT_CHARS`] chars.
fn leading_text_from(reader: impl Read) -> Option<String> {
    let mut buf = Vec::new();
    reader
        .take(MAX_TEXT_READ_BYTES)
        .read_to_end(&mut buf)
        .ok()?;
    let text = valid_utf8(&buf)?;
    if text.contains('\0') {
        return None;
    }
    Some(text.chars().take(MAX_TEXT_CHARS).collect())
}

/// The bytes as text: a trailing incomplete UTF-8 sequence is dropped; an interior
/// invalid byte fails (`None`).
fn valid_utf8(bytes: &[u8]) -> Option<&str> {
    match std::str::from_utf8(bytes) {
        Ok(text) => Some(text),
        Err(err) => {
            let valid = err.valid_up_to();
            let tail = &bytes[valid..];
            // Only a truncated leading sequence may be dropped: a lead byte followed
            // by fewer continuation bytes than its sequence needs.
            let &lead = tail.first()?;
            let needed = if lead & 0xE0 == 0xC0 {
                2
            } else if lead & 0xF0 == 0xE0 {
                3
            } else if lead & 0xF8 == 0xF0 {
                4
            } else {
                return None;
            };
            if tail.len() >= needed || !tail[1..].iter().all(|b| b & 0xC0 == 0x80) {
                return None;
            }
            std::str::from_utf8(&bytes[..valid]).ok()
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{DEFAULT_FOLDER_EXCLUDE, DEFAULT_TEXT_EXTENSIONS};
    use std::os::unix::ffi::OsStringExt;
    use std::os::unix::fs::PermissionsExt;
    use std::time::Duration;

    /// A folders config for `paths`: the defaults for exclude and text_extensions.
    fn folders_config(paths: Vec<PathBuf>) -> FoldersConfig {
        FoldersConfig {
            enabled: true,
            paths,
            exclude: DEFAULT_FOLDER_EXCLUDE
                .iter()
                .map(|name| name.to_string())
                .collect(),
            max_files: 50_000,
            follow_symlinks: false,
            text_extensions: DEFAULT_TEXT_EXTENSIONS
                .iter()
                .map(|ext| ext.to_string())
                .collect(),
        }
    }

    /// The entry file names of a walk, in order.
    fn names(walk: &Walk) -> Vec<String> {
        walk.entries
            .iter()
            .map(|entry| {
                entry
                    .path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default()
            })
            .collect()
    }

    #[test]
    fn files_under_two_paths_are_found() {
        let a = tempfile::tempdir().expect("root a");
        let b = tempfile::tempdir().expect("root b");
        std::fs::create_dir_all(a.path().join("sub")).expect("sub dir");
        std::fs::write(a.path().join("one.md"), "one").expect("one.md");
        std::fs::write(a.path().join("sub/two.txt"), "two").expect("two.txt");
        std::fs::write(b.path().join("three.md"), "three").expect("three.md");
        let walk = walk(&folders_config(vec![
            a.path().to_path_buf(),
            b.path().to_path_buf(),
        ]));
        // Roots in config order, entries sorted by name within each directory.
        assert_eq!(names(&walk), ["one.md", "three.md", "two.txt"]);
        assert!(!walk.truncated);
        assert_eq!(
            (walk.unreadable_dirs, walk.skipped_names, walk.skipped_files),
            (0, 0, 0)
        );
        let entry = &walk.entries[0];
        assert!(entry.path.is_absolute(), "paths are absolute");
        assert_eq!(entry.size, 3);
        assert!(entry.mtime_ns > 0);
    }

    #[test]
    fn a_root_nested_inside_another_root_walks_each_file_once() {
        let root = tempfile::tempdir().expect("root");
        let docs = root.path().join("docs");
        std::fs::create_dir_all(docs.join("notes")).expect("docs dirs");
        std::fs::write(docs.join("a.md"), "a").expect("a");
        std::fs::write(docs.join("notes/b.md"), "b").expect("b");
        // `notes` is both a configured root and inside the `docs` root: it must be
        // walked once, so every file below appears exactly once.
        let config = folders_config(vec![docs.clone(), docs.join("notes")]);
        let walk = walk(&config);
        assert_eq!(names(&walk), ["a.md", "b.md"]);
    }

    #[test]
    fn excluded_and_hidden_names_are_skipped() {
        let root = tempfile::tempdir().expect("root");
        for dir in [".git", "node_modules", "target", ".cache", "build"] {
            std::fs::create_dir_all(root.path().join(dir)).expect("dir");
            std::fs::write(root.path().join(dir).join("inside.md"), "x").expect("inside");
        }
        std::fs::write(root.path().join(".secret.md"), "x").expect("hidden file");
        std::fs::write(root.path().join("keep.md"), "x").expect("keep");
        let mut config = folders_config(vec![root.path().to_path_buf()]);
        config.exclude.push("build".to_string()); // the config's list replaces the defaults
        let walk = walk(&config);
        // .git/.cache are hidden anyway; node_modules/target are defaults; build is
        // configured; .secret.md is hidden. Only keep.md survives.
        assert_eq!(names(&walk), ["keep.md"]);
    }

    #[test]
    fn symlinked_dir_and_file_are_not_followed_by_default() {
        let root = tempfile::tempdir().expect("root");
        std::fs::create_dir_all(root.path().join("real")).expect("real");
        std::fs::write(root.path().join("real/inner.md"), "x").expect("inner");
        std::fs::write(root.path().join("target-file.md"), "x").expect("target file");
        std::os::unix::fs::symlink(root.path().join("real"), root.path().join("dir-link"))
            .expect("dir symlink");
        std::os::unix::fs::symlink(
            root.path().join("target-file.md"),
            root.path().join("file-link.md"),
        )
        .expect("file symlink");
        let walk = walk(&folders_config(vec![root.path().to_path_buf()]));
        // Both symlinks are skipped, the real dir and file are walked.
        assert_eq!(names(&walk), ["target-file.md", "inner.md"]);
    }

    #[test]
    fn symlinks_are_followed_and_loops_stay_out_when_configured() {
        let root = tempfile::tempdir().expect("root");
        std::fs::create_dir_all(root.path().join("real")).expect("real");
        std::fs::write(root.path().join("real/inner.md"), "x").expect("inner");
        std::fs::write(root.path().join("target-file.md"), "x").expect("target file");
        std::os::unix::fs::symlink(root.path().join("real"), root.path().join("dir-link"))
            .expect("dir symlink");
        std::os::unix::fs::symlink(
            root.path().join("target-file.md"),
            root.path().join("file-link.md"),
        )
        .expect("file symlink");
        // A loop: the root links to itself; without loop tracking the walk never ends.
        std::os::unix::fs::symlink(root.path(), root.path().join("loop")).expect("loop");
        let mut config = folders_config(vec![root.path().to_path_buf()]);
        config.follow_symlinks = true;
        let walk = walk(&config);
        // real is entered once (its canonical path is tracked, entered through
        // dir-link), the loop back to the root is skipped.
        assert_eq!(names(&walk), ["file-link.md", "target-file.md", "inner.md"]);
        assert!(!walk.truncated);
    }

    #[test]
    fn max_files_stops_the_walk_with_a_warning() {
        let root = tempfile::tempdir().expect("root");
        for name in ["a.md", "b.md", "c.md", "d.md", "e.md"] {
            std::fs::write(root.path().join(name), "x").expect("file");
        }
        let mut config = folders_config(vec![root.path().to_path_buf()]);
        config.max_files = 3;
        let walk = walk(&config);
        assert!(
            walk.truncated,
            "the walk must report it stopped at max_files"
        );
        assert_eq!(names(&walk), ["a.md", "b.md", "c.md"]);
    }

    #[test]
    fn an_unreadable_dir_is_skipped_and_counted() {
        let root = tempfile::tempdir().expect("root");
        let locked = root.path().join("locked");
        std::fs::create_dir_all(&locked).expect("locked dir");
        std::fs::write(locked.join("inside.md"), "x").expect("inside");
        std::fs::write(root.path().join("open.md"), "x").expect("open");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000))
            .expect("chmod 000");
        // As root, chmod 000 does not block reads: the case only proves something
        // when the dir really is unreadable, so root skips it.
        let readable = std::fs::read_dir(&locked).is_ok();
        let walk = walk(&folders_config(vec![root.path().to_path_buf()]));
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755))
            .expect("chmod back");
        if readable {
            return;
        }
        assert_eq!(names(&walk), ["open.md"]);
        assert!(
            walk.unreadable_dirs >= 1,
            "the unreadable dir must be counted: {walk:?}"
        );
    }

    #[test]
    fn non_utf8_names_are_skipped_and_counted() {
        let root = tempfile::tempdir().expect("root");
        std::fs::write(root.path().join("good.md"), "x").expect("good");
        let bad = std::ffi::OsString::from_vec(vec![0x62, 0x61, 0x64, 0xff, 0x2e, 0x6d, 0x64]);
        std::fs::write(root.path().join(&bad), "x").expect("bad file");
        let walk = walk(&folders_config(vec![root.path().to_path_buf()]));
        assert_eq!(walk.skipped_names, 1);
        assert_eq!(names(&walk), ["good.md"]);
    }

    #[test]
    fn mtime_is_ns_and_pre_1970_clamps_to_the_epoch() {
        let root = tempfile::tempdir().expect("root");
        let old = root.path().join("old.md");
        std::fs::write(&old, "x").expect("old");
        // A pre-epoch mtime clamps to the epoch.
        std::fs::File::open(&old)
            .expect("open old")
            .set_modified(std::time::UNIX_EPOCH - Duration::from_secs(86_400))
            .expect("set old mtime");
        let fresh = root.path().join("fresh.md");
        std::fs::write(&fresh, "x").expect("fresh");
        let found = walk(&folders_config(vec![root.path().to_path_buf()]));
        let by_name: Vec<(String, i64)> = found
            .entries
            .iter()
            .map(|entry| {
                (
                    entry
                        .path
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                    entry.mtime_ns,
                )
            })
            .collect();
        let old_mtime = by_name
            .iter()
            .find(|(name, _)| *name == "old.md")
            .map(|(_, t)| *t);
        assert_eq!(old_mtime, Some(0), "a pre-1970 mtime clamps to the epoch");
        let fresh_mtime = by_name
            .iter()
            .find(|(name, _)| *name == "fresh.md")
            .map(|(_, t)| *t);
        assert!(
            fresh_mtime.is_some_and(|ns| ns > 0),
            "mtime is in ns: {by_name:?}"
        );
        // Touching moves the mtime: the changed-only state sees it. The new mtime
        // is the file's own plus two seconds (no `SystemTime::now`, R14).
        let current = std::fs::metadata(&fresh)
            .expect("metadata fresh")
            .modified()
            .expect("fresh mtime");
        std::fs::File::open(&fresh)
            .expect("open fresh")
            .set_modified(current + Duration::from_secs(2))
            .expect("touch fresh");
        let after = walk(&folders_config(vec![root.path().to_path_buf()]));
        let touched = after
            .entries
            .iter()
            .find(|entry| entry.path == fresh)
            .map(|entry| entry.mtime_ns);
        assert!(
            touched.is_some_and(|ns| ns > fresh_mtime.expect("fresh mtime")),
            "touch must move the mtime: {fresh_mtime:?} -> {touched:?}"
        );
    }

    /// The state map one run's records would leave behind: path -> [size, mtime].
    fn state_of(records: &[FileRecord]) -> BTreeMap<String, [i64; 2]> {
        records
            .iter()
            .map(|record| {
                (
                    record.path.clone(),
                    [
                        i64::try_from(record.size).expect("size fits"),
                        record.mtime_ns,
                    ],
                )
            })
            .collect()
    }

    /// The records of the changed entries (nothing in state yet), in order.
    fn records_of(config: &FoldersConfig, entries: &[FileEntry]) -> Vec<FileRecord> {
        changed_entries(entries, &BTreeMap::new())
            .into_iter()
            .filter_map(|entry| record_for(config, entry))
            .collect()
    }

    #[test]
    fn text_follows_the_extension_and_the_utf8_rules() {
        let root = tempfile::tempdir().expect("root");
        std::fs::write(root.path().join("note.md"), "hello").expect("note");
        std::fs::write(root.path().join("data.bin"), [0u8, 1, 2]).expect("bin");
        std::fs::write(root.path().join("bad.txt"), [0x61, 0xff, 0x62]).expect("bad txt");
        std::fs::write(root.path().join("nul.txt"), b"a\0b").expect("nul txt");
        let config = folders_config(vec![root.path().to_path_buf()]);
        let found = walk(&config);
        let records = records_of(&config, &found.entries);
        let by_title: BTreeMap<&str, &FileRecord> = records
            .iter()
            .map(|record| (record.title.as_deref().unwrap_or_default(), record))
            .collect();
        let note = by_title["note.md"];
        assert_eq!(note.text.as_deref(), Some("hello"));
        assert_eq!(note.key, root.path().join("note.md").to_string_lossy());
        assert!(note.at.parse::<Timestamp>().is_ok(), "at must be RFC 3339");
        assert_eq!(note.meta, json!({ "size": 5, "ext": "md" }));
        assert_eq!(by_title["data.bin"].text, None, "a .bin has no text");
        assert_eq!(
            by_title["bad.txt"].text, None,
            "an interior invalid byte fails the text"
        );
        assert_eq!(by_title["nul.txt"].text, None, "NUL text is not sent");
    }

    #[test]
    fn unchanged_files_are_skipped_and_a_touched_one_is_sent_alone() {
        let root = tempfile::tempdir().expect("root");
        std::fs::write(root.path().join("a.md"), "a").expect("a");
        std::fs::write(root.path().join("b.md"), "b").expect("b");
        let config = folders_config(vec![root.path().to_path_buf()]);
        let found = walk(&config);
        let records = records_of(&config, &found.entries);
        assert_eq!(records.len(), 2);
        // The state the run leaves: nothing changes, nothing is sent again.
        let files = state_of(&records);
        assert!(
            changed_entries(&found.entries, &files).is_empty(),
            "a second run sends nothing"
        );
        // Touch one file: only it is sent.
        let a = root.path().join("a.md");
        let current = std::fs::metadata(&a)
            .expect("metadata a")
            .modified()
            .expect("a mtime");
        std::fs::File::open(&a)
            .expect("open a")
            .set_modified(current + Duration::from_secs(2))
            .expect("touch a");
        let after = walk(&config);
        let touched = changed_entries(&after.entries, &files);
        assert_eq!(touched.len(), 1, "only the touched file is sent");
        let title = touched
            .first()
            .and_then(|entry| record_for(&config, entry))
            .and_then(|record| record.title);
        assert_eq!(title.as_deref(), Some("a.md"));
    }

    #[test]
    fn a_long_path_key_gets_a_hash_suffix_and_stays_unique() {
        let root = tempfile::tempdir().expect("root");
        // Six 100-char components: the path runs well past 500 bytes.
        let deep = root
            .path()
            .join(vec!["d".repeat(100); 6].join(std::path::MAIN_SEPARATOR_STR));
        std::fs::create_dir_all(&deep).expect("deep dir");
        std::fs::write(deep.join("one.md"), "1").expect("one");
        std::fs::write(deep.join("two.md"), "2").expect("two");
        let config = folders_config(vec![root.path().to_path_buf()]);
        let found = walk(&config);
        let records = records_of(&config, &found.entries);
        assert_eq!(records.len(), 2);
        let keys: Vec<&str> = records.iter().map(|record| record.key.as_str()).collect();
        for (record, key) in records.iter().zip(&keys) {
            let path = record.location.clone();
            assert!(
                path.len() > MAX_KEY_BYTES,
                "the fixture path must be long: {path}"
            );
            assert!(key.len() <= MAX_KEY_BYTES, "key too long: {key}");
            let (_, hash) = key.split_once('#').expect("a long key carries #");
            assert_eq!(hash.len(), HASH_PREFIX_CHARS, "hash prefix: {key}");
        }
        assert_ne!(keys[0], keys[1], "two long paths stay distinct");
    }

    #[test]
    fn a_trailing_incomplete_char_is_dropped_from_the_text() {
        let root = tempfile::tempdir().expect("root");
        // 32,767 ASCII bytes plus a 3-byte char: the 32 KiB read keeps the char's
        // first byte only, and that trailing incomplete sequence is dropped.
        let mut data = vec![b'a'; 32_767];
        data.extend_from_slice("€".as_bytes());
        std::fs::write(root.path().join("note.md"), &data).expect("note");
        let config = folders_config(vec![root.path().to_path_buf()]);
        let found = walk(&config);
        let entry = &found.entries[0];
        let record = record_for(&config, entry).expect("the record");
        let text = record.text.expect("the text is present");
        assert_eq!(text.chars().count(), MAX_TEXT_CHARS);
        assert!(text.chars().all(|c| c == 'a'), "the cut char is dropped");
    }

    /// A reader that hands out one byte per `read`: the short-read case a single
    /// `read` would get wrong.
    struct ShortReads(Vec<u8>);

    impl Read for ShortReads {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.0.is_empty() || buf.is_empty() {
                return Ok(0);
            }
            buf[0] = self.0.remove(0);
            Ok(1)
        }
    }

    #[test]
    fn the_whole_32_kib_window_is_read_even_with_short_reads() {
        let mut data = vec![b'a'; 32_767];
        data.extend_from_slice("€".as_bytes());
        let text = leading_text_from(ShortReads(data)).expect("the text is present");
        assert_eq!(text.chars().count(), MAX_TEXT_CHARS);
        assert!(text.chars().all(|c| c == 'a'), "the cut char is dropped");
    }

    #[test]
    fn an_interior_invalid_byte_in_a_big_file_fails_the_text() {
        let root = tempfile::tempdir().expect("root");
        // Over 32 KiB with an invalid byte inside the read window.
        let mut data = vec![b'a'; 20_000];
        data.push(0xff);
        data.extend(std::iter::repeat_n(b'a', 20_000));
        std::fs::write(root.path().join("bad.md"), &data).expect("bad");
        let config = folders_config(vec![root.path().to_path_buf()]);
        let found = walk(&config);
        let entry = &found.entries[0];
        let record = record_for(&config, entry).expect("the record");
        assert_eq!(record.text, None, "an interior invalid byte fails the text");
    }

    #[test]
    fn text_is_cut_to_8000_chars() {
        let root = tempfile::tempdir().expect("root");
        std::fs::write(root.path().join("note.md"), "ä".repeat(9_000)).expect("note");
        let config = folders_config(vec![root.path().to_path_buf()]);
        let found = walk(&config);
        let entry = &found.entries[0];
        let record = record_for(&config, entry).expect("the record");
        let text = record.text.expect("the text is present");
        assert_eq!(text.chars().count(), MAX_TEXT_CHARS);
        assert!(text.chars().all(|c| c == 'ä'));
    }

    #[test]
    fn location_is_cut_to_2000_bytes_on_a_char_boundary() {
        let config = folders_config(Vec::new());
        // Byte 2,000 lands inside the 2-byte `ä`: the cut backs off to 1,999.
        let path = format!("{}ä{}", "a".repeat(1_999), "b".repeat(3_000));
        let entry = FileEntry {
            path: PathBuf::from(&path),
            size: 1,
            mtime_ns: 0,
        };
        let record = record_for(&config, &entry).expect("the record");
        assert_eq!(record.location, "a".repeat(1_999));
        assert!(record.location.len() <= MAX_LOCATION_BYTES);
    }

    #[test]
    fn title_is_cut_to_500_chars() {
        let config = folders_config(Vec::new());
        let path = format!("/{}.bin", "ä".repeat(600));
        let entry = FileEntry {
            path: PathBuf::from(&path),
            size: 1,
            mtime_ns: 0,
        };
        let record = record_for(&config, &entry).expect("the record");
        let title = record.title.expect("the file name is the title");
        assert_eq!(title.chars().count(), MAX_TITLE_CHARS);
        assert!(title.chars().all(|c| c == 'ä'));
    }

    #[test]
    fn a_nonexistent_root_counts_as_unreadable() {
        // Unconditional: works as root too, where chmod tricks do not.
        let config = folders_config(vec![PathBuf::from("/no/such/root/here")]);
        let found = walk(&config);
        assert_eq!(found.unreadable_dirs, 1);
        assert!(found.entries.is_empty());
    }
}
