//! `letopis-collect import <chatgpt|claude|discord> <path> [--dry-run]`: the user's
//! exported AI chats and Discord package become `kind = "chat"` passive records. The
//! export must be unpacked — a zip is refused with "unzip it first". No state file:
//! upserts by (client, kind, key) are idempotent, so re-importing changes nothing.
//! `--dry-run` reads and counts, sends nothing and needs no token. A real run reads on
//! a blocking task while a bounded channel feeds the drain: every batch (500 records /
//! 900 KiB) is uploaded while the reader is still going, so memory stays at one batch;
//! on a reader error the partial chunk is flushed first and the error returned after.

use std::path::{Path, PathBuf};
use std::time::Duration;

use thiserror::Error;

use crate::cli::ExportSource;
use crate::config::CollectConfig;
use crate::sources::{chat, chatgpt, claude, discord};
use crate::upload::{self, UploadOutcome, WireRecord};

/// The bound of the record channel between the reader task and the drain: one batch.
/// The reader never runs further ahead of the uploads than one batch of records.
const RECORD_BOUND: usize = upload::MAX_BATCH_RECORDS;

/// Why an import failed.
#[derive(Debug, Error)]
pub enum ImportError {
    /// The path is a zip: exports must be unpacked first.
    #[error("{}: unzip it first", path.display())]
    Zip {
        /// The path that was refused.
        path: PathBuf,
    },
    /// No export files at the path.
    #[error("no export found at {}", path.display())]
    NoFiles {
        /// The path searched.
        path: PathBuf,
    },
    /// A reader failed: an unreadable file, a JSON syntax error, or a stopped sink.
    #[error(transparent)]
    Chat(#[from] chat::ChatError),
    /// An upload failed.
    #[error(transparent)]
    Upload(#[from] upload::UploadError),
    /// The reader task could not be joined.
    #[error("the reader task failed")]
    Join(#[source] tokio::task::JoinError),
    /// An import failed after records had been sent: the error, and how many records
    /// went up before it. Never used when nothing was sent.
    #[error("{source} ({sent} record{plural} sent before it)", plural = if *.sent == 1 { "" } else { "s" })]
    Partial {
        /// The records sent before the error, across all units of the import.
        sent: usize,
        /// The error itself.
        #[source]
        source: Box<ImportError>,
    },
}

/// One import's result: what the readers found and what the upload achieved.
#[derive(Debug)]
pub struct ImportReport {
    /// The upload outcome; zero counts on a dry run.
    pub outcome: UploadOutcome,
    /// What the readers found: counts only — never content.
    pub summary: chat::Summary,
    /// Whether this was a dry run.
    pub dry_run: bool,
}

/// Imports the export at `path` for `source`: `--dry-run` reads and counts (no token,
/// nothing sent); otherwise every unit is read on a blocking task while its records are
/// uploaded batch by batch as they arrive. A JSON syntax error aborts the unit after its
/// partial chunk is flushed; the batches sent stay sent.
///
/// # Errors
///
/// [`ImportError::Zip`] for a zip path, [`ImportError::NoFiles`] when the path holds no
/// export, [`ImportError::Chat`] when a reader fails, [`ImportError::Upload`] when an
/// upload fails; an error after records were sent is wrapped in
/// [`ImportError::Partial`], which names how many records went up before it.
pub async fn import(
    config: &CollectConfig,
    source: ExportSource,
    path: &Path,
    backoff: &[Duration],
    dry_run: bool,
) -> Result<ImportReport, ImportError> {
    if path.is_file() && path.extension().is_some_and(|ext| ext == "zip") {
        return Err(ImportError::Zip {
            path: path.to_path_buf(),
        });
    }
    let units = resolve_units(source, path)?;
    let mut summary = chat::Summary::default();
    let mut outcome = UploadOutcome::default();
    for unit in &units {
        if dry_run {
            // Counts only: the records are dropped, nothing is sent, no token is read.
            let counts = read_unit(source, unit, &mut |_record| Ok(()))?;
            merge_summary(&mut summary, &counts);
            continue;
        }
        let counts = match run_unit(config, source, unit, backoff, &mut outcome).await {
            Ok(counts) => counts,
            Err(error) => {
                // The records sent before the error are named in the message, across
                // all units of the import; an error before anything was sent reads as
                // it does today.
                if outcome.records > 0 {
                    return Err(ImportError::Partial {
                        sent: outcome.records,
                        source: Box::new(error),
                    });
                }
                return Err(error);
            }
        };
        merge_summary(&mut summary, &counts);
    }
    Ok(ImportReport {
        outcome,
        summary,
        dry_run,
    })
}

/// Reads one unit through [`pipe`] with the source's own reader.
async fn run_unit(
    config: &CollectConfig,
    source: ExportSource,
    unit: &Path,
    backoff: &[Duration],
    outcome: &mut UploadOutcome,
) -> Result<chat::Summary, ImportError> {
    let path = unit.to_path_buf();
    pipe(
        path.clone(),
        move |sink| read_unit(source, &path, &mut |record| sink(record)),
        config,
        backoff,
        outcome,
    )
    .await
}

/// Reads one unit on a blocking task while the drain uploads each full chunk. The
/// reader pushes records into a bounded async channel ([`RECORD_BOUND`]) with
/// `blocking_send` (an error means the collector stopped reading); the drain awaits
/// `recv`, so it yields while it waits, and collects up to
/// [`upload::MAX_BATCH_RECORDS`] records or [`upload::MAX_BATCH_BYTES`] body bytes per
/// chunk, calling [`upload::upload`] per chunk. A record that would take the chunk's
/// body past [`upload::MAX_BATCH_BYTES`] flushes the chunk first, the envelope and the
/// commas counted from the start of the chunk; a record larger than the limit alone
/// still goes alone. On a reader error the partial chunk is
/// flushed first (its counts join the outcome) and the reader's error is returned
/// after; a failed flush returns the upload error instead. A failed upload stops the
/// run at once (the reader stops when the channel drops); a join error (panicked
/// reader) flushes nothing.
async fn pipe<F>(
    unit: PathBuf,
    read: F,
    config: &CollectConfig,
    backoff: &[Duration],
    outcome: &mut UploadOutcome,
) -> Result<chat::Summary, ImportError>
where
    F: FnOnce(
            &mut dyn FnMut(chat::ChatRecord) -> Result<(), chat::ChatError>,
        ) -> Result<chat::Summary, ImportError>
        + Send
        + 'static,
{
    let (tx, mut rx) = tokio::sync::mpsc::channel::<chat::ChatRecord>(RECORD_BOUND);
    let reader_unit = unit.clone();
    let reader = tokio::task::spawn_blocking(move || {
        read(&mut |record: chat::ChatRecord| {
            tx.blocking_send(record).map_err(|_| chat::ChatError::Io {
                path: reader_unit.clone(),
                source: std::io::Error::other("the collector stopped reading"),
            })
        })
    });
    let mut chunk: Vec<chat::ChatRecord> = Vec::new();
    let mut bytes = 0usize;
    let envelope = envelope_bytes();
    while let Some(record) = rx.recv().await {
        let size = serde_json::to_vec(&record.wire())
            .map(|wire| wire.len())
            .unwrap_or(0);
        // A record that would take the chunk's body past the byte limit flushes the
        // chunk first: the body counts the envelope and the commas from the start of
        // the chunk. A record larger than the limit alone still goes alone.
        if !chunk.is_empty() && envelope + bytes + size + chunk.len() > upload::MAX_BATCH_BYTES {
            flush_chunk(&mut chunk, &mut bytes, config, backoff, outcome).await?;
        }
        chunk.push(record);
        bytes += size;
        if chunk.len() >= upload::MAX_BATCH_RECORDS {
            flush_chunk(&mut chunk, &mut bytes, config, backoff, outcome).await?;
        }
    }
    match reader.await {
        // A panicked reader flushed nothing: what it sent is unknown.
        Err(error) => Err(ImportError::Join(error)),
        // A reader error: the partial chunk is flushed first, then the error is
        // returned; a failed flush returns its upload error instead.
        Ok(Err(reader_error)) => {
            flush_chunk(&mut chunk, &mut bytes, config, backoff, outcome).await?;
            Err(reader_error)
        }
        // A clean read: the partial chunk left in the drain goes up too.
        Ok(Ok(summary)) => {
            flush_chunk(&mut chunk, &mut bytes, config, backoff, outcome).await?;
            Ok(summary)
        }
    }
}

/// Reads one unit through `sink` on the calling thread.
fn read_unit<S>(
    source: ExportSource,
    unit: &Path,
    sink: &mut S,
) -> Result<chat::Summary, ImportError>
where
    S: FnMut(chat::ChatRecord) -> Result<(), chat::ChatError>,
{
    let scan = match source {
        ExportSource::Chatgpt => chatgpt::read_file(unit, &mut *sink)?,
        ExportSource::Claude => claude::read_file(unit, &mut *sink)?,
        ExportSource::Discord => discord::read_dir(unit, &mut *sink)?,
    };
    Ok(scan)
}

/// The bytes one collect body carries around the records: the empty body is
/// `{"records":[]}`. The drain counts the envelope and the commas from the start of
/// each chunk, so a chunk's body never passes [`upload::MAX_BATCH_BYTES`] unless one
/// record alone does.
fn envelope_bytes() -> usize {
    serde_json::to_vec(&serde_json::json!({ "records": Vec::<serde_json::Value>::new() }))
        .map(|bytes| bytes.len())
        .unwrap_or(0)
}

/// Uploads one collected chunk and folds its counts into `outcome`: the last record
/// per key is kept (the hub refuses a duplicate (kind, key) inside one request), then
/// [`upload::upload`] batches it. The chunk is emptied either way.
async fn flush_chunk(
    chunk: &mut Vec<chat::ChatRecord>,
    bytes: &mut usize,
    config: &CollectConfig,
    backoff: &[Duration],
    outcome: &mut UploadOutcome,
) -> Result<(), ImportError> {
    let records = dedupe_last(chunk);
    let sent = upload::upload(config, &records, backoff, |_| Ok(())).await?;
    outcome.batches += sent.batches;
    outcome.records += sent.records;
    outcome.inserted += sent.inserted;
    outcome.updated += sent.updated;
    outcome.unchanged += sent.unchanged;
    chunk.clear();
    *bytes = 0;
    Ok(())
}

/// Keeps the last record per key, in the records' own order.
fn dedupe_last(records: &[chat::ChatRecord]) -> Vec<chat::ChatRecord> {
    let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
    let mut kept: Vec<&chat::ChatRecord> = Vec::new();
    for record in records.iter().rev() {
        if seen.insert(record.key.as_str()) {
            kept.push(record);
        }
    }
    kept.reverse();
    kept.into_iter().cloned().collect()
}

/// Folds one unit's counts into the run's totals.
fn merge_summary(total: &mut chat::Summary, add: &chat::Summary) {
    total.units += add.units;
    total.skipped += add.skipped;
    total.skipped_rows += add.skipped_rows;
    total.skipped_no_time += add.skipped_no_time;
    total.records += add.records;
}

/// The export units of `path`: one JSON file for ChatGPT and Claude (a split folder
/// holds `conversations*.json`), the `messages/` folder (or the package folder itself)
/// for Discord.
fn resolve_units(source: ExportSource, path: &Path) -> Result<Vec<PathBuf>, ImportError> {
    let none = || ImportError::NoFiles {
        path: path.to_path_buf(),
    };
    if path.is_file() {
        return match source {
            ExportSource::Chatgpt | ExportSource::Claude => Ok(vec![path.to_path_buf()]),
            // A Discord package is a folder, never a single file.
            ExportSource::Discord => Err(none()),
        };
    }
    if !path.is_dir() {
        return Err(none());
    }
    match source {
        ExportSource::Chatgpt => {
            let files = chatgpt::export_files(path);
            if files.is_empty() {
                return Err(none());
            }
            Ok(files)
        }
        ExportSource::Claude => {
            let file = path.join("conversations.json");
            if file.is_file() {
                Ok(vec![file])
            } else {
                Err(none())
            }
        }
        ExportSource::Discord => {
            // The package folder, or its `messages/` folder.
            let messages = path.join("messages");
            if messages.join("index.json").is_file() {
                Ok(vec![messages])
            } else if path.join("index.json").is_file() {
                Ok(vec![path.to_path_buf()])
            } else {
                Err(none())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chat_record(index: usize) -> chat::ChatRecord {
        chat::record(
            &format!("chat:test:{index}"),
            None,
            "chatgpt",
            "text",
            "2024-01-15T10:00:00Z",
            "chatgpt",
            "test",
        )
    }

    /// A config for `server`: a token file in a temp home, no CA cert. The TLS provider
    /// is installed here so the test never depends on another test's order.
    fn wire_config(
        server: &wiremock::MockServer,
    ) -> (crate::config::CollectConfig, tempfile::TempDir) {
        crate::tls::ring_provider();
        let home = tempfile::tempdir().expect("home");
        std::fs::write(home.path().join("collect.token"), "branch-test-token\n")
            .expect("write token");
        let config = crate::config::from_str(
            &format!(
                "hub = \"{}\"\ntoken = \"file:~/collect.token\"\n",
                server.uri()
            ),
            home.path(),
        )
        .expect("config");
        (config, home)
    }

    /// The reader error the reader-error tests return: a syntax error naming the unit.
    fn reader_error() -> ImportError {
        ImportError::Chat(chat::ChatError::BadJson {
            path: PathBuf::from("/unused/unit.json"),
            message: "the test reader stopped".to_string(),
        })
    }

    /// A chat record with key `chat:test:{index}` whose wire form is exactly
    /// `wire_bytes` bytes: the text carries the remainder, one byte per 'x'.
    fn record_with_wire_size(index: usize, wire_bytes: usize) -> chat::ChatRecord {
        let mut record = chat_record(index);
        let base_len = serde_json::to_vec(&record.wire()).expect("wire").len();
        record.text = "x".repeat(wire_bytes + record.text.len() - base_len);
        record
    }

    /// A reader that sends `count` records through `sink`, then returns `reader_error`.
    fn reader_then_error(
        count: usize,
    ) -> impl FnOnce(
        &mut dyn FnMut(chat::ChatRecord) -> Result<(), chat::ChatError>,
    ) -> Result<chat::Summary, ImportError>
    + Send
    + 'static {
        move |sink| {
            for index in 0..count {
                sink(chat_record(index))?;
            }
            Err(reader_error())
        }
    }

    #[tokio::test]
    async fn the_reader_stays_one_batch_ahead_of_the_uploads() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::{Arc, Mutex};

        crate::tls::ring_provider();
        let home = tempfile::tempdir().expect("home");
        std::fs::write(home.path().join("collect.token"), "bound-test-token\n")
            .expect("write token");
        let server = wiremock::MockServer::start().await;
        // The responder holds the first response until the test releases it (outer
        // limit 10 s); every later answer is immediate.
        let calls = Arc::new(AtomicUsize::new(0));
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let responder_calls = calls.clone();
        let responder_rx = Arc::new(Mutex::new(release_rx));
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path("/v1/collect"))
            .respond_with(move |_: &wiremock::Request| -> wiremock::ResponseTemplate {
                if responder_calls.fetch_add(1, Ordering::SeqCst) == 0 {
                    let _ = responder_rx
                        .lock()
                        .expect("lock the release receiver")
                        .recv_timeout(Duration::from_secs(10));
                }
                wiremock::ResponseTemplate::new(200)
                    .set_body_string(r#"{"inserted": 0, "updated": 0, "unchanged": 0}"#)
            })
            .mount(&server)
            .await;
        let config = crate::config::from_str(
            &format!(
                "hub = \"{}\"\ntoken = \"file:~/collect.token\"\n",
                server.uri()
            ),
            home.path(),
        )
        .expect("config");
        // The reader counts what it has sent, after each successful sink call.
        let sent = Arc::new(AtomicUsize::new(0));
        let counter = sent.clone();
        let reader =
            move |sink: &mut dyn FnMut(chat::ChatRecord) -> Result<(), chat::ChatError>| {
                for index in 0..2000 {
                    sink(chat_record(index))?;
                    counter.fetch_add(1, Ordering::SeqCst);
                }
                Ok(chat::Summary {
                    records: 2000,
                    ..chat::Summary::default()
                })
            };
        let monitor_calls = calls.clone();
        let monitor_sent = sent.clone();
        let monitor = async move {
            // The first request must arrive within the limit; then the count stops
            // changing for 200 ms while the reader is held by the full channel. The
            // monitor returns what it saw; the asserts come after the server is
            // dropped, so a broken bound fails as a failure, not a hang.
            let first_request = tokio::time::timeout(Duration::from_secs(30), async {
                while monitor_calls.load(Ordering::SeqCst) == 0 {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .is_ok();
            let mut last = usize::MAX;
            let mut stable_since = std::time::Instant::now();
            loop {
                let now = monitor_sent.load(Ordering::SeqCst);
                if now != last {
                    last = now;
                    stable_since = std::time::Instant::now();
                } else if stable_since.elapsed() >= Duration::from_millis(200) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            release_tx.send(()).expect("release the first response");
            (first_request, last)
        };
        let mut outcome = UploadOutcome::default();
        let pipe_run = pipe(
            PathBuf::from("/unused/unit.json"),
            reader,
            &config,
            &[Duration::ZERO],
            &mut outcome,
        );
        // The whole run has a limit too: a bound that never freezes fails here, not
        // as a hang. A loaded machine gets up to 60 s for the whole run.
        let joined = tokio::time::timeout(Duration::from_secs(60), async {
            tokio::join!(pipe_run, monitor)
        })
        .await;
        // The requests are taken and the server dropped before any assert can panic:
        // a `MockServer` dropped during a panic's unwind parks in its verify and
        // hangs the test binary; dropped here it verifies cleanly, and a timeout
        // fails as a failure.
        let requests = server.received_requests().await.expect("requests");
        drop(server);
        let (result, (first_request, last)) =
            joined.expect("the import and the check finished in time");
        assert!(
            first_request,
            "the first request never arrived within the limit"
        );
        assert!(
            last <= 2 * RECORD_BOUND + 1,
            "the reader ran more than one batch ahead: {last} sent"
        );
        let summary = result.expect("the import completes");
        assert_eq!(summary.records, 2000);
        assert_eq!(outcome.records, 2000, "all 2000 records arrived");
        assert_eq!(sent.load(Ordering::SeqCst), 2000);
        // Every record reached the hub, in batches within the limits.
        let arrived: usize = requests
            .iter()
            .map(|request| {
                let body: serde_json::Value =
                    serde_json::from_slice(&request.body).expect("body is JSON");
                body["records"].as_array().expect("records").len()
            })
            .sum();
        assert_eq!(arrived, 2000);
        for request in &requests {
            assert!(request.body.len() <= upload::MAX_BATCH_BYTES);
        }
    }

    #[tokio::test]
    async fn a_reader_error_flushes_the_partial_chunk_and_returns_its_error() {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path("/v1/collect"))
            .respond_with(
                wiremock::ResponseTemplate::new(200)
                    .set_body_string(r#"{"inserted": 3, "updated": 0, "unchanged": 0}"#),
            )
            .mount(&server)
            .await;
        let (config, _home) = wire_config(&server);
        let mut outcome = UploadOutcome::default();
        let result = pipe(
            PathBuf::from("/unused/unit.json"),
            reader_then_error(3),
            &config,
            &[Duration::ZERO],
            &mut outcome,
        )
        .await;
        // The requests are taken and the server dropped before the result's own
        // unwrap and the asserts can panic.
        let requests = server.received_requests().await.expect("requests");
        drop(server);
        let err = result.expect_err("the reader error is returned");
        // The reader's error, not an upload's: the flush of the partial chunk worked.
        assert!(
            matches!(err, ImportError::Chat(chat::ChatError::BadJson { .. })),
            "{err:?}"
        );
        assert_eq!(
            outcome.records, 3,
            "the flushed chunk's counts are in the outcome"
        );
        assert_eq!(requests.len(), 1);
        let body: serde_json::Value =
            serde_json::from_slice(&requests[0].body).expect("body is JSON");
        assert_eq!(body["records"].as_array().expect("records").len(), 3);
    }

    #[tokio::test]
    async fn a_failed_flush_after_a_reader_error_returns_the_upload_error() {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path("/v1/collect"))
            .respond_with(wiremock::ResponseTemplate::new(401))
            .mount(&server)
            .await;
        let (config, _home) = wire_config(&server);
        let mut outcome = UploadOutcome::default();
        let result = pipe(
            PathBuf::from("/unused/unit.json"),
            reader_then_error(3),
            &config,
            &[Duration::ZERO],
            &mut outcome,
        )
        .await;
        // The server is dropped before the result's own unwrap can panic.
        drop(server);
        let err = result.expect_err("the flush fails on the 401");
        // The upload's error, not the reader's: a failed flush wins. Ignoring the
        // flush error (`.ok()` instead of `?`) would return the reader's error here.
        assert!(
            matches!(err, ImportError::Upload(upload::UploadError::TokenRejected)),
            "{err:?}"
        );
    }

    #[tokio::test]
    async fn a_panicked_reader_flushes_nothing() {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path("/v1/collect"))
            .respond_with(
                wiremock::ResponseTemplate::new(200)
                    .set_body_string(r#"{"inserted": 3, "updated": 0, "unchanged": 0}"#),
            )
            .mount(&server)
            .await;
        let (config, _home) = wire_config(&server);
        let mut outcome = UploadOutcome::default();
        let result = pipe(
            PathBuf::from("/unused/unit.json"),
            move |sink: &mut dyn FnMut(chat::ChatRecord) -> Result<(), chat::ChatError>| {
                for index in 0..3 {
                    sink(chat_record(index))?;
                }
                panic!("the test reader panicked");
            },
            &config,
            &[Duration::ZERO],
            &mut outcome,
        )
        .await;
        // The requests are taken and the server dropped before the result's own
        // unwrap and the asserts can panic.
        let requests = server.received_requests().await.expect("requests");
        drop(server);
        let err = result.expect_err("the panicked reader is a join error");
        assert!(matches!(err, ImportError::Join(_)), "{err:?}");
        // Nothing was flushed: what the panicked reader sent is unknown.
        assert!(requests.is_empty(), "a panicked reader flushes nothing");
        assert_eq!(outcome, UploadOutcome::default());
    }

    #[tokio::test]
    async fn a_refused_upload_ends_the_reader_early_and_nothing_hangs() {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path("/v1/collect"))
            .respond_with(wiremock::ResponseTemplate::new(401))
            .mount(&server)
            .await;
        let (config, _home) = wire_config(&server);
        let sent = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = sent.clone();
        let mut outcome = UploadOutcome::default();
        // The whole run has a limit too: a hang fails as a failure, not a wait.
        let run = tokio::time::timeout(
            Duration::from_secs(60),
            pipe(
                PathBuf::from("/unused/unit.json"),
                move |sink: &mut dyn FnMut(chat::ChatRecord) -> Result<(), chat::ChatError>| {
                    for index in 0..2000 {
                        sink(chat_record(index))?;
                        counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    }
                    Ok(chat::Summary::default())
                },
                &config,
                &[Duration::ZERO],
                &mut outcome,
            ),
        )
        .await;
        // The requests are taken and the server dropped before any expect can panic:
        // a `MockServer` dropped during a panic's unwind parks in its verify and
        // hangs the test binary; dropped here it verifies cleanly, and the limit
        // fails as a failure.
        let requests = server.received_requests().await.expect("requests");
        drop(server);
        let err = run
            .expect("the pipe finished within the 60 s limit")
            .expect_err("the first batch's 401 stops the run");
        assert!(
            matches!(err, ImportError::Upload(upload::UploadError::TokenRejected)),
            "{err:?}"
        );
        // The reader ended when the channel dropped: it never reached 2000, and the
        // run does not hang waiting for it.
        let count = sent.load(std::sync::atomic::Ordering::SeqCst);
        assert!(count < 2000, "the reader ended early: {count}");
        // Exactly one request: the refused batch stopped the run before any retry.
        assert_eq!(requests.len(), 1);
    }

    #[tokio::test]
    async fn the_byte_limit_counts_the_envelope_at_the_exact_edge() {
        // Two records whose body is exactly the limit: the envelope and the comma
        // count, so they go in one request and the body is exactly at the limit.
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path("/v1/collect"))
            .respond_with(
                wiremock::ResponseTemplate::new(200)
                    .set_body_string(r#"{"inserted": 2, "updated": 0, "unchanged": 0}"#),
            )
            .mount(&server)
            .await;
        let (config, _home) = wire_config(&server);
        let first = record_with_wire_size(0, 460_000);
        let second = record_with_wire_size(1, upload::MAX_BATCH_BYTES - 460_000 - 15);
        let (first_a, second_a) = (first.clone(), second.clone());
        let mut outcome = UploadOutcome::default();
        let result = pipe(
            PathBuf::from("/unused/unit.json"),
            move |sink: &mut dyn FnMut(chat::ChatRecord) -> Result<(), chat::ChatError>| {
                sink(first_a)?;
                sink(second_a)?;
                Ok(chat::Summary::default())
            },
            &config,
            &[Duration::ZERO],
            &mut outcome,
        )
        .await;
        // The requests are taken and the server dropped before the result's own
        // unwrap and the asserts can panic.
        let requests = server.received_requests().await.expect("requests");
        drop(server);
        result.expect("the import completes");
        assert_eq!(
            requests.len(),
            1,
            "the body is exactly the limit: one request"
        );
        assert_eq!(requests[0].body.len(), upload::MAX_BATCH_BYTES);

        // One byte more: the second record would take the body past the limit, so it
        // goes in a second request and neither body passes the limit.
        let server_more = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path("/v1/collect"))
            .respond_with(
                wiremock::ResponseTemplate::new(200)
                    .set_body_string(r#"{"inserted": 2, "updated": 0, "unchanged": 0}"#),
            )
            .mount(&server_more)
            .await;
        let (config_more, _home_more) = wire_config(&server_more);
        let bigger = record_with_wire_size(1, upload::MAX_BATCH_BYTES - 460_000 - 15 + 1);
        let (first_b, bigger_b) = (first.clone(), bigger);
        let mut outcome_more = UploadOutcome::default();
        let result_more = pipe(
            PathBuf::from("/unused/unit.json"),
            move |sink: &mut dyn FnMut(chat::ChatRecord) -> Result<(), chat::ChatError>| {
                sink(first_b)?;
                sink(bigger_b)?;
                Ok(chat::Summary::default())
            },
            &config_more,
            &[Duration::ZERO],
            &mut outcome_more,
        )
        .await;
        let requests_more = server_more.received_requests().await.expect("requests");
        // The requests are taken and the server dropped before the result's own
        // unwrap and the asserts can panic.
        drop(server_more);
        result_more.expect("the import completes");
        assert_eq!(requests_more.len(), 2, "one byte more: two requests");
        for request in &requests_more {
            assert!(request.body.len() <= upload::MAX_BATCH_BYTES);
        }
    }

    #[tokio::test]
    async fn the_drain_yields_while_it_waits_for_the_reader() {
        // Current-thread runtime: the read closure waits on a std mpsc receiver for a
        // signal from a spawned task. A drain that blocks the thread never lets that
        // task run, so the wait times out and the reader errors; the async drain
        // yields, the signal arrives, and the import completes having read nothing.
        let home = tempfile::tempdir().expect("home");
        // No hub reachable and no token file: the chunk stays empty, nothing uploads.
        let config = crate::config::from_str(
            "hub = \"https://letopis.lan\"\ntoken = \"file:~/collect.token\"\n",
            home.path(),
        )
        .expect("config");
        let (signal_tx, signal_rx) = std::sync::mpsc::channel::<()>();
        let signal = tokio::spawn(async move {
            signal_tx.send(()).expect("send the signal");
        });
        let mut outcome = UploadOutcome::default();
        let result = pipe(
            PathBuf::from("/unused/unit.json"),
            move |_sink| match signal_rx.recv_timeout(Duration::from_secs(10)) {
                Ok(()) => Ok(chat::Summary::default()),
                Err(_) => Err(ImportError::Chat(chat::ChatError::Io {
                    path: PathBuf::from("/unused/unit.json"),
                    source: std::io::Error::other("the drain never yielded: no signal came"),
                })),
            },
            &config,
            &[Duration::ZERO],
            &mut outcome,
        )
        .await;
        signal.await.expect("the signal task ran");
        let summary = result.expect("the async drain lets the signal task run");
        assert_eq!(summary, chat::Summary::default());
        assert_eq!(
            outcome,
            UploadOutcome::default(),
            "nothing was read or sent"
        );
    }

    #[test]
    fn dedupe_keeps_the_last_record_per_key_in_order() {
        let records = vec![
            chat_record(1),
            chat_record(2),
            chat_record(1), // the duplicate: the later one wins
        ];
        let kept = dedupe_last(&records);
        let keys: Vec<&str> = kept.iter().map(|record| record.key.as_str()).collect();
        assert_eq!(keys, ["chat:test:2", "chat:test:1"]);
    }
}
