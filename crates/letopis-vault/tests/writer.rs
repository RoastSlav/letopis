//! The directory writer against temp dirs: atomic writes that skip unchanged
//! bytes, path safety, empty-folder cleanup and the listing.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "integration tests: clippy.toml's allow-unwrap-in-tests does not cover tests/ helpers"
)]

use letopis_core::error::FileError;
use letopis_core::ports::VaultWriter;
use letopis_vault::DirVaultWriter;
use std::path::Path;
use std::time::Duration;

/// A fresh temp dir and a writer over it.
fn writer() -> (tempfile::TempDir, DirVaultWriter) {
    let dir = tempfile::tempdir().unwrap();
    let writer = DirVaultWriter::new(dir.path().to_path_buf());
    (dir, writer)
}

/// The mtime of a file, for the skip-unchanged test.
fn mtime(path: &Path) -> std::time::SystemTime {
    std::fs::metadata(path).unwrap().modified().unwrap()
}

/// A write creates the folders and the file, and the listing finds it.
#[tokio::test]
async fn write_creates_folders_and_file() {
    let (dir, writer) = writer();

    writer
        .write("Projects/Home lab/Tasks/buy milk.md", "# buy milk\n")
        .await
        .unwrap();

    let on_disk = dir.path().join("Projects/Home lab/Tasks/buy milk.md");
    assert_eq!(
        std::fs::read_to_string(&on_disk).unwrap(),
        "# buy milk\n",
        "the note is on disk"
    );
    assert_eq!(
        writer.list().await.unwrap(),
        vec!["Projects/Home lab/Tasks/buy milk.md"]
    );
}

/// The same bytes again leave the file alone — mtime unchanged, no temp file left — while
/// different bytes update it.
#[tokio::test]
async fn the_same_write_again_keeps_the_mtime() {
    let (dir, writer) = writer();
    let path = dir.path().join("Tasks/buy.md");

    writer.write("Tasks/buy.md", "first\n").await.unwrap();
    let before = mtime(&path);
    tokio::time::sleep(Duration::from_millis(20)).await;
    writer.write("Tasks/buy.md", "first\n").await.unwrap();
    assert_eq!(mtime(&path), before, "unchanged bytes are not rewritten");
    assert_eq!(
        writer.list().await.unwrap(),
        vec!["Tasks/buy.md"],
        "no temp file is left behind"
    );

    writer.write("Tasks/buy.md", "second\n").await.unwrap();
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "second\n",
        "changed bytes are written"
    );
    assert_ne!(mtime(&path), before, "the changed write updates the mtime");
}

/// `..`, absolute paths and empty paths are refused with `FileError::Io`, on write and on
/// remove; nothing escapes the root.
#[tokio::test]
async fn unsafe_paths_are_refused() {
    let (dir, writer) = writer();

    for bad in [
        "",
        "..",
        "../escape.md",
        "Tasks/../../escape.md",
        "/tmp/escape.md",
    ] {
        let err = writer.write(bad, "x").await.unwrap_err();
        assert!(matches!(err, FileError::Io(_)), "write {bad:?}: {err:?}");
        let err = writer.remove(bad).await.unwrap_err();
        assert!(matches!(err, FileError::Io(_)), "remove {bad:?}: {err:?}");
    }
    assert!(
        !dir.path().join("../escape.md").exists(),
        "nothing was written outside the root"
    );
    assert!(writer.list().await.unwrap().is_empty());
}

/// Removing a file removes the folders it leaves empty, up to the root; a missing file is
/// fine.
#[tokio::test]
async fn remove_cleans_up_empty_folders() {
    let (dir, writer) = writer();

    writer
        .write("Projects/Home lab/Tasks/buy.md", "x")
        .await
        .unwrap();
    writer
        .remove("Projects/Home lab/Tasks/buy.md")
        .await
        .unwrap();

    assert!(
        !dir.path().join("Projects/Home lab/Tasks").exists(),
        "the empty Tasks folder is gone"
    );
    assert!(
        !dir.path().join("Projects/Home lab").exists(),
        "the empty project folder is gone"
    );
    assert!(dir.path().exists(), "the root stays");
    writer.remove("Projects/Gone/notes.md").await.unwrap(); // a missing file is fine
    assert!(writer.list().await.unwrap().is_empty());
}

/// A folder that still holds something is not pruned, and `.obsidian/` is never listed.
#[tokio::test]
async fn list_skips_obsidian_and_keeps_full_folders() {
    let (dir, writer) = writer();

    writer.write("Notes/b.md", "b").await.unwrap();
    writer.write("Notes/a.md", "a").await.unwrap();
    writer.write("Notes/keep.md", "k").await.unwrap();
    std::fs::create_dir_all(dir.path().join(".obsidian")).unwrap();
    std::fs::write(dir.path().join(".obsidian/settings.json"), "{}").unwrap();

    writer.remove("Notes/b.md").await.unwrap();
    assert!(
        dir.path().join("Notes").exists(),
        "the folder still holds notes, so it stays"
    );
    assert_eq!(
        writer.list().await.unwrap(),
        vec!["Notes/a.md", "Notes/keep.md"],
        "sorted, and .obsidian is never listed"
    );
}

/// A root that does not exist yet lists nothing.
#[tokio::test]
async fn a_missing_root_lists_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let writer = DirVaultWriter::new(dir.path().join("not-yet"));
    assert!(writer.list().await.unwrap().is_empty());
}

/// `read` returns the file's text, `None` for a missing file, and refuses unsafe paths.
#[tokio::test]
async fn read_returns_the_contents_or_none() {
    let (_dir, writer) = writer();

    writer.write("Tasks/x.md", "the note").await.unwrap();
    assert_eq!(
        writer.read("Tasks/x.md").await.unwrap().as_deref(),
        Some("the note")
    );
    assert_eq!(writer.read("Tasks/gone.md").await.unwrap(), None);
    assert!(matches!(
        writer.read("..").await.unwrap_err(),
        FileError::Io(_)
    ));
}
