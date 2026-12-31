//! The Firefox history source: finds the profile, copies `places.sqlite` (+ `-wal`,
//! `-shm`) into a private 0700 temp dir, reads the visits past the watermark oldest-first
//! and maps them to collect records. Firefox's files are never touched — while Firefox
//! runs it holds `places.sqlite` with recent visits in the `-wal`, so a copy (sqlite
//! first, then `-wal`, then `-shm`) is the safe read; a checkpoint between copies can
//! lose a few fresh rows, never corrupt the read. The temp copy is deleted afterwards,
//! on success and on error.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use jiff::Timestamp;
use serde_json::{Value, json};
use sqlx::ConnectOptions;
use thiserror::Error;
use url::Url;

use crate::state::FirefoxWatermark;
use crate::upload::WireRecord;

mod profile;
pub use profile::resolve;

/// The database file in a profile directory, and the two WAL side files copied with it.
const PLACES_DB: &str = "places.sqlite";
/// The `-wal` side file; copied when present (Firefox keeps fresh visits there).
const PLACES_DB_WAL: &str = "places.sqlite-wal";
/// The `-shm` side file; copied when present.
const PLACES_DB_SHM: &str = "places.sqlite-shm";

/// X1's per-record limits, mirrored so a batch is never refused for length.
const MAX_KEY_CHARS: usize = 500;
const MAX_TITLE_CHARS: usize = 500;
const MAX_LOCATION_CHARS: usize = 2_000;

/// The visit types that become records: LINK, TYPED, BOOKMARK, DOWNLOAD, RELOAD. Not
/// EMBED (4), REDIRECT_PERMANENT (5), REDIRECT_TEMPORARY (6) or FRAMED_LINK (8).
const VISIT_TYPES: [i64; 5] = [1, 2, 3, 7, 9];

/// Why the source could not run.
#[derive(Debug, Error)]
pub enum FirefoxError {
    /// No Firefox root found: the configured root, then `~/.config/mozilla/firefox`,
    /// then `~/.mozilla/firefox`.
    #[error("no Firefox root found (checked: {})", checked.join(", "))]
    NoRoot {
        /// The locations checked, as display text.
        checked: Vec<String>,
    },
    /// A read or copy of a Firefox file failed.
    #[error("{path}: {source}")]
    Io {
        /// The path involved.
        path: PathBuf,
        /// The underlying I/O error.
        #[source]
        source: std::io::Error,
    },
    /// The resolved profile directory does not exist under the root.
    #[error("Firefox profile {} is not under {}", profile, root.display())]
    ProfileMissing {
        /// The profile directory name.
        profile: String,
        /// The Firefox root.
        root: PathBuf,
    },
    /// Nothing in installs.ini or profiles.ini names a profile.
    #[error("no Firefox profile found under {}", root.display())]
    NoProfile {
        /// The Firefox root that was searched.
        root: PathBuf,
    },
    /// Opening or querying the copied database failed.
    #[error("reading the places copy: {0}")]
    Read(String),
}

/// A resolved Firefox root and profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    /// The Firefox root directory.
    pub root: PathBuf,
    /// The profile directory (absolute; `IsRelative=0` profiles live outside the root).
    pub profile_dir: PathBuf,
    /// The profile directory's name — the part of the record key after `ff:`.
    pub profile: String,
}

/// One collect record: `kind = "visit"`, key `ff:<profile dir>:<visit id>`.
#[derive(Debug, Clone, PartialEq)]
pub struct Record {
    /// Always `"visit"`.
    pub kind: &'static str,
    /// `ff:<profile dir>:<visit id>`, clamped to 500 characters.
    pub key: String,
    /// The page title; `None` when Firefox holds no title. Clamped to 500 characters.
    pub title: Option<String>,
    /// The URL; query and fragment dropped unless `keep_query`. Clamped to 2,000 characters.
    pub location: String,
    /// RFC 3339, from the visit's `visit_date` (microseconds since the epoch).
    pub at: String,
    /// `{"visit_type": <n>}`.
    pub meta: Value,
    /// The visit's id. The per-batch watermark advances to this when the batch that
    /// holds the record was accepted.
    pub visit_id: i64,
    /// The visit's `visit_date` in microseconds since the epoch; the watermark's date
    /// half, kept for display.
    pub visit_date_us: i64,
}

/// One read's inputs: everything the source needs from config and state.
pub struct ReadRequest<'a> {
    /// The resolved root and profile.
    pub source: &'a Source,
    /// Read only visits with id greater than this (the watermark); `0` reads all.
    pub last_visit_id: i64,
    /// Hosts whose visits are skipped; suffix match on a label boundary.
    pub exclude_hosts: &'a [String],
    /// Keep the query string and fragment in `location`.
    pub keep_query: bool,
    /// Where to make the temp copy; default `std::env::temp_dir()`. Tests inject this.
    pub temp_parent: Option<&'a Path>,
}

/// One read's result: the records to upload and the new watermark.
#[derive(Debug)]
pub struct Scan {
    /// The records, oldest visit first.
    pub records: Vec<Record>,
    /// The highest visit id scanned, filtered-out rows included — the next watermark.
    /// Unchanged from the request when nothing was scanned.
    pub last_visit_id: i64,
    /// The `visit_date` (µs) of the highest scanned visit with a usable date; `0` when
    /// none was scanned.
    pub last_visit_date_us: i64,
    /// Rows skipped because their `visit_date` was NULL or out of the timestamp range.
    /// They advanced the watermark like any other row: one bad row never stops the
    /// collector.
    pub skipped_bad_dates: usize,
}

/// One history row as it sits in places.sqlite.
#[derive(sqlx::FromRow)]
struct VisitRow {
    visit_id: i64,
    url: String,
    title: Option<String>,
    hidden: i64,
    /// Nullable in the wire: some Firefox builds store NULL here; a NULL or
    /// out-of-range date skips the row (see [`scan_rows`]).
    visit_date: Option<i64>,
    visit_type: i64,
}

/// Reads the visits past the watermark: copy, query, filter, clean up.
///
/// # Errors
///
/// [`FirefoxError::Io`] when a copy fails, [`FirefoxError::Read`] when the copy cannot
/// be opened or queried. The temp copy is deleted before the error is returned.
pub async fn read(request: &ReadRequest<'_>) -> Result<Scan, FirefoxError> {
    let dir = make_temp_dir(request.temp_parent).await?;
    // The guard removes the copy on every path out of this function: success, error,
    // panic (Drop runs on unwind) and cancellation (Drop runs when the future is
    // dropped). Best effort: a leftover copy is a private 0700 directory in the
    // temp dir, harmless.
    read_copy(dir.path(), request).await
}

/// The private 0700 temp directory for one copy: `letopis-collect-<pid>-<seq>` under
/// `parent` (default `std::env::temp_dir()`); the seq keeps parallel readers apart.
static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// A 0700 temp directory that removes itself on drop — on success, error, panic and
/// cancellation alike. Best effort: removal errors are ignored.
struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    /// The directory's path.
    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

async fn make_temp_dir(parent: Option<&Path>) -> Result<TempDirGuard, FirefoxError> {
    let base = parent.map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = base.join(format!("letopis-collect-{}-{seq}", std::process::id()));
    tokio::fs::DirBuilder::new()
        .mode(0o700)
        .create(&dir)
        .await
        .map_err(|source| FirefoxError::Io {
            path: dir.clone(),
            source,
        })?;
    Ok(TempDirGuard { path: dir })
}

/// Copies the three files into `dir` (sqlite first, then `-wal`, then `-shm`; the side
/// files are optional) and queries the copy.
async fn read_copy(dir: &Path, request: &ReadRequest<'_>) -> Result<Scan, FirefoxError> {
    let profile_dir = &request.source.profile_dir;
    for name in [PLACES_DB, PLACES_DB_WAL, PLACES_DB_SHM] {
        let src = profile_dir.join(name);
        match tokio::fs::copy(&src, dir.join(name)).await {
            Ok(_) => {}
            // -wal and -shm are optional; places.sqlite itself must exist.
            Err(source) if source.kind() == std::io::ErrorKind::NotFound && name != PLACES_DB => {}
            Err(source) => return Err(FirefoxError::Io { path: src, source }),
        }
    }
    // The copy is opened writable: WAL recovery needs write access. The original files
    // are never touched — that is what the copy is for.
    let mut conn = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(dir.join(PLACES_DB))
        .connect()
        .await
        .map_err(|e| FirefoxError::Read(e.to_string()))?;
    let rows: Vec<VisitRow> = sqlx::query_as::<_, VisitRow>(
        "SELECT v.id AS visit_id, p.url, p.title, p.hidden, v.visit_date, v.visit_type
         FROM moz_historyvisits v
         JOIN moz_places p ON p.id = v.place_id
         WHERE v.id > ?
         ORDER BY v.id",
    )
    .bind(request.last_visit_id)
    .fetch_all(&mut conn)
    .await
    .map_err(|e| FirefoxError::Read(e.to_string()))?;
    Ok(scan_rows(rows, request))
}

/// Splits the scanned rows into records and the new watermark. Every row advances the
/// watermark (filtered-out rows included, so they are never re-read); only the allowed
/// types, visible places, http(s) URLs and non-excluded hosts become records. A row
/// whose `visit_date` is NULL or out of the timestamp range is skipped and counted:
/// one bad row must never stop the collector forever.
fn scan_rows(rows: Vec<VisitRow>, request: &ReadRequest<'_>) -> Scan {
    let mut records = Vec::new();
    let mut last_visit_id = request.last_visit_id;
    let mut last_visit_date_us = 0;
    let mut skipped_bad_dates = 0;
    for row in rows {
        // Rows come ordered by id, so the last scanned row is the highest id.
        last_visit_id = row.visit_id;
        let Some(date_us) = row.visit_date else {
            skipped_bad_dates += 1;
            continue;
        };
        let Ok(at) = Timestamp::from_microsecond(date_us) else {
            skipped_bad_dates += 1;
            continue;
        };
        last_visit_date_us = date_us;
        if row.hidden != 0 || !VISIT_TYPES.contains(&row.visit_type) {
            continue;
        }
        let Ok(mut url) = Url::parse(&row.url) else {
            continue; // unparseable: scanned, no record
        };
        if !matches!(url.scheme(), "http" | "https") {
            continue;
        }
        // Userinfo never leaves the desktop: `https://user:pass@host/` becomes
        // `https://host/`, whatever `keep_query` says. Both setters only fail for
        // non-special schemes, which the check above rules out.
        let _ = url.set_username("");
        let _ = url.set_password(None);
        let host = url.host_str().unwrap_or_default();
        if is_excluded(host, request.exclude_hosts) {
            continue;
        }
        if !request.keep_query {
            url.set_query(None);
            url.set_fragment(None);
        }
        records.push(Record {
            kind: "visit",
            key: clamp_chars(
                &format!("ff:{}:{}", request.source.profile, row.visit_id),
                MAX_KEY_CHARS,
            ),
            title: row
                .title
                .as_deref()
                .map(|title| clamp_chars(title, MAX_TITLE_CHARS)),
            location: clamp_chars(url.as_str(), MAX_LOCATION_CHARS),
            at: at.to_string(),
            meta: json!({ "visit_type": row.visit_type }),
            visit_id: row.visit_id,
            visit_date_us: date_us,
        });
    }
    Scan {
        records,
        last_visit_id,
        last_visit_date_us,
        skipped_bad_dates,
    }
}

/// Suffix match on a label boundary: `bank.bg` excludes `online.bank.bg`, not
/// `mybank.bg`. Hosts and entries match case-insensitively; a trailing dot on a
/// host and whitespace or a leading dot on an entry are ignored, so the config's
/// spelling does not decide what is excluded.
fn is_excluded(host: &str, exclude_hosts: &[String]) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    exclude_hosts.iter().any(|excluded| {
        let excluded = excluded.trim().trim_start_matches('.').to_ascii_lowercase();
        !excluded.is_empty() && (host == excluded || host.ends_with(&format!(".{excluded}")))
    })
}

/// Cuts `text` to at most `max` characters, on a char boundary.
fn clamp_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        text.chars().take(max).collect()
    }
}

/// The watermark one batch covers: its highest visit id and that visit's date.
pub fn batch_watermark(batch: &[Record]) -> FirefoxWatermark {
    let mut last_visit_id = 0;
    let mut last_visit_date_us = 0;
    for record in batch {
        if record.visit_id > last_visit_id {
            last_visit_id = record.visit_id;
            last_visit_date_us = record.visit_date_us;
        }
    }
    FirefoxWatermark {
        last_visit_id,
        last_visit_date_us,
    }
}

impl WireRecord for Record {
    /// The record as the hub's wire format sees it: the collect fields only.
    fn wire(&self) -> Value {
        json!({
            "kind": self.kind,
            "key": self.key,
            "title": self.title,
            "location": self.location,
            "at": self.at,
            "meta": self.meta,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode};

    /// One visit in a fixture: id, url, title, hidden, visit type, visit_date (µs).
    struct Row {
        id: i64,
        url: String,
        title: Option<String>,
        hidden: i64,
        visit_type: i64,
        date_us: i64,
    }

    fn date(id: i64) -> i64 {
        1_700_000_000_000_000 + id
    }

    fn row(id: i64, url: &str, visit_type: i64) -> Row {
        Row {
            id,
            url: url.to_string(),
            title: None,
            hidden: 0,
            visit_type,
            date_us: date(id),
        }
    }

    async fn connect(db: &Path) -> sqlx::sqlite::SqliteConnection {
        SqliteConnectOptions::new()
            .filename(db)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .connect()
            .await
            .expect("connect")
    }

    /// A profile directory with the two fixture tables, empty.
    async fn empty_profile(root: &Path, profile: &str) -> PathBuf {
        let dir = root.join(profile);
        std::fs::create_dir_all(&dir).expect("profile dir");
        let mut conn = connect(&dir.join(PLACES_DB)).await;
        for sql in [
            "CREATE TABLE moz_places (id INTEGER PRIMARY KEY, url TEXT NOT NULL, title TEXT, hidden INTEGER NOT NULL DEFAULT 0)",
            "CREATE TABLE moz_historyvisits (id INTEGER PRIMARY KEY, place_id INTEGER NOT NULL, visit_date INTEGER NOT NULL, visit_type INTEGER NOT NULL)",
        ] {
            sqlx::query(sql).execute(&mut conn).await.expect("schema");
        }
        dir
    }

    /// Inserts fixture rows into an open connection.
    async fn insert(conn: &mut sqlx::sqlite::SqliteConnection, rows: &[Row]) {
        for r in rows {
            sqlx::query("INSERT INTO moz_places (id, url, title, hidden) VALUES (?, ?, ?, ?)")
                .bind(r.id)
                .bind(r.url.as_str())
                .bind(r.title.as_deref())
                .bind(r.hidden)
                .execute(&mut *conn)
                .await
                .expect("place");
            sqlx::query(
                "INSERT INTO moz_historyvisits (id, place_id, visit_date, visit_type) VALUES (?, ?, ?, ?)",
            )
            .bind(r.id)
            .bind(r.id)
            .bind(r.date_us)
            .bind(r.visit_type)
            .execute(&mut *conn)
            .await
            .expect("visit");
        }
    }

    /// The fixture of the watermark test: eleven visits across every filter.
    fn watermark_rows() -> Vec<Row> {
        vec![
            Row {
                id: 1,
                url: "https://a.example/".into(),
                title: Some("A".into()),
                hidden: 0,
                visit_type: 1,
                date_us: date(1),
            },
            Row {
                id: 2,
                url: "https://b.example/".into(),
                ..row(2, "https://b.example/", 4)
            },
            Row {
                id: 3,
                url: "http://c.example/x".into(),
                title: Some("C".into()),
                hidden: 0,
                visit_type: 2,
                date_us: date(3),
            },
            Row {
                id: 4,
                url: "ftp://d.example/".into(),
                ..row(4, "ftp://d.example/", 1)
            },
            Row {
                id: 5,
                url: "https://bank.bg/x".into(),
                ..row(5, "https://bank.bg/x", 9)
            },
            Row {
                id: 6,
                url: "https://hidden.example/".into(),
                hidden: 1,
                ..row(6, "https://hidden.example/", 1)
            },
            Row {
                id: 7,
                url: "https://online.bank.bg/".into(),
                ..row(7, "https://online.bank.bg/", 3)
            },
            Row {
                id: 8,
                url: "https://mybank.bg/".into(),
                ..row(8, "https://mybank.bg/", 1)
            },
            Row {
                id: 9,
                url: "https://e.example/".into(),
                ..row(9, "https://e.example/", 7)
            },
            Row {
                id: 10,
                url: "https://f.example/".into(),
                ..row(10, "https://f.example/", 6)
            },
            Row {
                id: 11,
                url: "https://g.example/".into(),
                ..row(11, "https://g.example/", 8)
            },
        ]
    }

    fn request<'a>(
        source: &'a Source,
        last_visit_id: i64,
        exclude_hosts: &'a [String],
        keep_query: bool,
        temp_parent: &'a Path,
    ) -> ReadRequest<'a> {
        ReadRequest {
            source,
            last_visit_id,
            exclude_hosts,
            keep_query,
            temp_parent: Some(temp_parent),
        }
    }

    #[tokio::test]
    async fn copy_includes_wal_and_temp_dir_is_gone() {
        let root = tempfile::tempdir().expect("root");
        let tmp_parent = tempfile::tempdir().expect("tmp parent");
        empty_profile(root.path(), "prof").await;
        // Keep the connection open: the rows sit in places.sqlite-wal, uncheckpointed,
        // exactly like a running Firefox.
        let mut conn = connect(&root.path().join("prof").join(PLACES_DB)).await;
        insert(
            &mut conn,
            &[
                row(1, "https://a.example/", 1),
                row(2, "https://b.example/", 1),
            ],
        )
        .await;
        let source = Source {
            root: root.path().to_path_buf(),
            profile_dir: root.path().join("prof"),
            profile: "prof".to_string(),
        };
        let scan = read(&request(&source, 0, &[], false, tmp_parent.path()))
            .await
            .expect("read");
        drop(conn);
        // Both rows are visible: the copy took the -wal, not just the main file.
        assert_eq!(scan.records.len(), 2);
        let leftovers: Vec<String> = std::fs::read_dir(tmp_parent.path())
            .expect("read temp parent")
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with("letopis-collect-"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "temp copies left behind: {leftovers:?}"
        );
    }

    #[tokio::test]
    async fn watermark_and_filters() {
        let root = tempfile::tempdir().expect("root");
        let tmp_parent = tempfile::tempdir().expect("tmp parent");
        empty_profile(root.path(), "prof").await;
        let mut conn = connect(&root.path().join("prof").join(PLACES_DB)).await;
        insert(&mut conn, &watermark_rows()).await;
        // The connection stays open while the copies are taken (the fixture
        // rule): sqlx closes the connection on drop, and a checkpoint landing
        // between the places.sqlite and -wal copies would lose the fresh rows.
        let source = Source {
            root: root.path().to_path_buf(),
            profile_dir: root.path().join("prof"),
            profile: "prof".to_string(),
        };
        let excluded = ["bank.bg".to_string()];
        let scan = read(&request(&source, 3, &excluded, false, tmp_parent.path()))
            .await
            .expect("read");
        // Past visit id 3: embeds (2 was below), redirects, framed links, hidden, ftp
        // and both bank.bg hosts are out; mybank.bg (label boundary) and the download
        // stay. Oldest first.
        let keys: Vec<&str> = scan.records.iter().map(|r| r.key.as_str()).collect();
        assert_eq!(keys, ["ff:prof:8", "ff:prof:9"]);
        // The watermark covers the filtered-out rows too: up to the highest id scanned.
        assert_eq!(scan.last_visit_id, 11);
        assert_eq!(scan.last_visit_date_us, date(11));
        let first = &scan.records[0];
        assert_eq!(first.kind, "visit");
        assert!(first.at.parse::<Timestamp>().is_ok(), "at must be RFC 3339");
        assert_eq!(first.meta, json!({ "visit_type": 1 }));
        // Reading again past the watermark finds nothing new.
        let again = read(&request(
            &source,
            scan.last_visit_id,
            &excluded,
            false,
            tmp_parent.path(),
        ))
        .await
        .expect("read again");
        assert!(again.records.is_empty());
        assert_eq!(again.last_visit_id, 11);
        drop(conn);
    }

    #[tokio::test]
    async fn query_and_fragment_dropped_unless_keep_query() {
        let root = tempfile::tempdir().expect("root");
        let tmp_parent = tempfile::tempdir().expect("tmp parent");
        empty_profile(root.path(), "prof").await;
        let mut conn = connect(&root.path().join("prof").join(PLACES_DB)).await;
        insert(&mut conn, &[row(1, "https://example.com/a?b=1#c", 1)]).await;
        let source = Source {
            root: root.path().to_path_buf(),
            profile_dir: root.path().join("prof"),
            profile: "prof".to_string(),
        };
        let scan = read(&request(&source, 0, &[], false, tmp_parent.path()))
            .await
            .expect("read");
        assert_eq!(scan.records[0].location, "https://example.com/a");
        let scan = read(&request(&source, 0, &[], true, tmp_parent.path()))
            .await
            .expect("read with keep_query");
        assert_eq!(scan.records[0].location, "https://example.com/a?b=1#c");
        drop(conn);
    }

    #[tokio::test]
    async fn userinfo_is_stripped_whatever_keep_query() {
        let root = tempfile::tempdir().expect("root");
        let tmp_parent = tempfile::tempdir().expect("tmp parent");
        empty_profile(root.path(), "prof").await;
        let mut conn = connect(&root.path().join("prof").join(PLACES_DB)).await;
        insert(
            &mut conn,
            &[row(1, "https://user:pass@example.com/a?b=1#c", 1)],
        )
        .await;
        let source = Source {
            root: root.path().to_path_buf(),
            profile_dir: root.path().join("prof"),
            profile: "prof".to_string(),
        };
        let scan = read(&request(&source, 0, &[], false, tmp_parent.path()))
            .await
            .expect("read");
        assert_eq!(scan.records[0].location, "https://example.com/a");
        let scan = read(&request(&source, 0, &[], true, tmp_parent.path()))
            .await
            .expect("read with keep_query");
        assert_eq!(scan.records[0].location, "https://example.com/a?b=1#c");
        drop(conn);
    }

    /// A profile whose `visit_date` column is nullable, like some Firefox builds.
    async fn nullable_profile(root: &Path, profile: &str) -> PathBuf {
        let dir = root.join(profile);
        std::fs::create_dir_all(&dir).expect("profile dir");
        let mut conn = connect(&dir.join(PLACES_DB)).await;
        for sql in [
            "CREATE TABLE moz_places (id INTEGER PRIMARY KEY, url TEXT NOT NULL, title TEXT, hidden INTEGER NOT NULL DEFAULT 0)",
            "CREATE TABLE moz_historyvisits (id INTEGER PRIMARY KEY, place_id INTEGER NOT NULL, visit_date INTEGER, visit_type INTEGER NOT NULL)",
        ] {
            sqlx::query(sql).execute(&mut conn).await.expect("schema");
        }
        dir
    }

    #[tokio::test]
    async fn bad_visit_dates_are_skipped_and_the_watermark_passes_them() {
        let root = tempfile::tempdir().expect("root");
        let tmp_parent = tempfile::tempdir().expect("tmp parent");
        nullable_profile(root.path(), "prof").await;
        // id 1 valid, id 2 NULL date, id 3 out of the timestamp range, id 4 valid.
        let rows: [(i64, &str, Option<i64>); 4] = [
            (1, "https://a.example/", Some(date(1))),
            (2, "https://b.example/", None),
            (3, "https://c.example/", Some(i64::MAX)),
            (4, "https://d.example/", Some(date(4))),
        ];
        let mut conn = connect(&root.path().join("prof").join(PLACES_DB)).await;
        for (id, url, date_us) in &rows {
            sqlx::query("INSERT INTO moz_places (id, url, title, hidden) VALUES (?, ?, NULL, 0)")
                .bind(id)
                .bind(url)
                .execute(&mut conn)
                .await
                .expect("place");
            sqlx::query(
                "INSERT INTO moz_historyvisits (id, place_id, visit_date, visit_type) VALUES (?, ?, ?, 1)",
            )
            .bind(id)
            .bind(id)
            .bind(date_us)
            .execute(&mut conn)
            .await
            .expect("visit");
        }
        let source = Source {
            root: root.path().to_path_buf(),
            profile_dir: root.path().join("prof"),
            profile: "prof".to_string(),
        };
        let scan = read(&request(&source, 0, &[], false, tmp_parent.path()))
            .await
            .expect("read");
        // One bad row never stops the collector: the two good rows become records.
        let keys: Vec<&str> = scan.records.iter().map(|r| r.key.as_str()).collect();
        assert_eq!(keys, ["ff:prof:1", "ff:prof:4"]);
        assert_eq!(scan.skipped_bad_dates, 2);
        // The watermark advanced past both bad rows.
        assert_eq!(scan.last_visit_id, 4);
        assert_eq!(scan.last_visit_date_us, date(4));
        drop(conn);
    }

    #[test]
    fn exclusion_entries_and_hosts_match_loosely() {
        let excluded = [
            "bank.bg".to_string(),
            " .Online.bank.bg ".to_string(),
            ".mail.bg".to_string(),
        ];
        // Leading dot, surrounding whitespace and case on the entry; trailing dot on
        // the host.
        assert!(is_excluded("online.bank.bg", &excluded));
        assert!(is_excluded("x.mail.bg", &excluded));
        assert!(is_excluded("example.com.", &["example.com".to_string()]));
        // Still label-boundary and no empty-entry match-everything.
        assert!(!is_excluded("mybank.bg", &excluded));
        assert!(!is_excluded("bank.bg.evil.com", &excluded));
        assert!(!is_excluded("anything", &["  ".to_string()]));
    }

    #[tokio::test]
    async fn the_guard_removes_the_temp_dir_on_drop() {
        let parent = tempfile::tempdir().expect("parent");
        let guard = make_temp_dir(Some(parent.path())).await.expect("temp dir");
        let path = guard.path().to_path_buf();
        assert!(path.is_dir());
        // 0700: the copy holds browsing history, only the user may read it.
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path)
            .expect("metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700);
        drop(guard);
        assert!(!path.exists(), "dropping the guard must remove the copy");
    }

    #[tokio::test]
    async fn the_guard_removes_the_temp_dir_on_panic() {
        let parent = tempfile::tempdir().expect("parent");
        let path = {
            let guard = make_temp_dir(Some(parent.path())).await.expect("temp dir");
            let path = guard.path().to_path_buf();
            // The guard and the panic share one unwind: the guard's Drop runs
            // while the panic is still unwinding, which is the path the removal
            // promise is about.
            assert!(
                std::panic::catch_unwind(move || {
                    let _guard = guard;
                    panic!("boom");
                })
                .is_err()
            );
            path
        };
        assert!(!path.exists(), "panicking must still remove the copy");
    }

    #[tokio::test]
    async fn clamps_to_x1_limits() {
        let root = tempfile::tempdir().expect("root");
        let tmp_parent = tempfile::tempdir().expect("tmp parent");
        empty_profile(root.path(), "prof").await;
        let long_url = format!("https://example.com/{}", "p".repeat(2_100));
        let long_title = "ä".repeat(600);
        let mut conn = connect(&root.path().join("prof").join(PLACES_DB)).await;
        sqlx::query("INSERT INTO moz_places (id, url, title, hidden) VALUES (?, ?, ?, ?)")
            .bind(1i64)
            .bind(long_url.as_str())
            .bind(long_title.as_str())
            .bind(0i64)
            .execute(&mut conn)
            .await
            .expect("place");
        sqlx::query(
            "INSERT INTO moz_historyvisits (id, place_id, visit_date, visit_type) VALUES (?, ?, ?, ?)",
        )
        .bind(1i64)
        .bind(1i64)
        .bind(date(1))
        .bind(1i64)
        .execute(&mut conn)
        .await
        .expect("visit");
        let source = Source {
            root: root.path().to_path_buf(),
            profile_dir: root.path().join("prof"),
            profile: "prof".to_string(),
        };
        let scan = read(&request(&source, 0, &[], false, tmp_parent.path()))
            .await
            .expect("read");
        let record = &scan.records[0];
        // 600 multi-byte chars cut to 500 on a char boundary.
        assert_eq!(
            record.title.as_ref().map(|title| title.chars().count()),
            Some(500)
        );
        assert!(
            record
                .title
                .as_ref()
                .is_some_and(|t| t.chars().all(|c| c == 'ä'))
        );
        assert_eq!(record.location.chars().count(), 2_000);
        // A short key is untouched; the clamp itself cuts on a char boundary.
        assert_eq!(record.key, "ff:prof:1");
        assert_eq!(
            clamp_chars(&"ä".repeat(505), MAX_KEY_CHARS).chars().count(),
            500
        );
        drop(conn);
    }
}
