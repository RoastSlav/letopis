//! The desktop collector (`letopis-collect`): runs on the user's desktop, reads local
//! sources (browser history first) and uploads passive records to the hub's
//! `/v1/collect`. Its only internal dependency is `letopis-client` (ARCHITECTURE.md
//!): it talks to the hub over HTTP only and reads local files directly. All logic
//! lives in the lib so tests can call it in-process; the thin binary only wires the CLI.

pub mod cli;
pub mod config;
pub mod hub_settings;
pub mod import;
pub mod output;
pub mod sources;
pub mod state;
pub mod tls;
pub mod upload;

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use jiff::Timestamp;
use thiserror::Error;

use crate::config::{CollectConfig, TokenRef};
use crate::sources::firefox::{self, ReadRequest};
use crate::sources::folders;
use crate::state::State;

/// The current time, for `last_run` and temp file names. The collector is an adapter on
/// the desktop, outside the hub, so the `Clock` port (R14) does not reach it.
#[allow(
    clippy::disallowed_methods,
    reason = "the collector is an adapter (R14): it runs outside the hub, where the Clock port does not reach"
)]
pub fn now() -> Timestamp {
    Timestamp::now()
}

/// What a dry run found: per source, what it would send.
#[derive(Debug, Default)]
pub struct DryReport {
    /// The Firefox source's result; `None` when it did not run.
    pub firefox: Option<FirefoxSummary>,
    /// The folders source's result; `None` when it did not run.
    pub folders: Option<FoldersSummary>,
}

/// One source's dry-run summary: counts and hosts only — no URLs, no content.
#[derive(Debug, PartialEq)]
pub struct FirefoxSummary {
    /// How many records the source would send.
    pub count: usize,
    /// The visit id the run continues from (the state's watermark; `0` when unset).
    pub after_visit_id: i64,
    /// The first 5 record hosts, for a glance at what the source found.
    pub hosts: Vec<String>,
    /// Rows skipped because their `visit_date` was NULL or out of range.
    pub skipped_bad_dates: usize,
}

/// The folders source's summary: counts only — no paths, no text.
#[derive(Debug, PartialEq)]
pub struct FoldersSummary {
    /// How many records the source would send (new or changed files).
    pub count: usize,
    /// How many files the walk collected before it stopped.
    pub files_seen: usize,
    /// The walk stopped at `max_files`.
    pub truncated: bool,
    /// Directories skipped because they could not be read.
    pub unreadable_dirs: usize,
    /// Names skipped because they are not valid UTF-8.
    pub skipped_names: usize,
    /// Files skipped because their type or metadata could not be read.
    pub skipped_files: usize,
}

/// Whether a source runs under `--only`: no flag runs every enabled source.
fn runs(only: Option<cli::Source>, source: cli::Source) -> bool {
    only.is_none_or(|only| only == source)
}

/// `run --dry-run`: reads the enabled sources past the state's watermark and reports
/// what they would send. Sends nothing and writes no state — the watermark only moves
/// when a batch is accepted. `only` picks one source.
///
/// # Errors
///
/// [`firefox::FirefoxError`] when the Firefox source cannot be resolved or read.
pub async fn dry_run(
    config: &CollectConfig,
    state: &State,
    home: &Path,
    temp_parent: Option<&Path>,
    only: Option<cli::Source>,
) -> Result<DryReport, firefox::FirefoxError> {
    let mut report = DryReport::default();
    if runs(only, cli::Source::Firefox) && config.firefox.enabled {
        let source = firefox::resolve(
            config.firefox.root.as_deref(),
            config.firefox.profile.as_deref(),
            home,
        )?;
        let after_visit_id = state.firefox.map(|w| w.last_visit_id).unwrap_or(0);
        let request = ReadRequest {
            source: &source,
            last_visit_id: after_visit_id,
            exclude_hosts: &config.firefox.exclude_hosts,
            keep_query: config.firefox.keep_query,
            temp_parent,
        };
        let scan = firefox::read(&request).await?;
        let hosts = scan
            .records
            .iter()
            .take(5)
            .map(|record| host_of(&record.location))
            .collect();
        report.firefox = Some(FirefoxSummary {
            count: scan.records.len(),
            after_visit_id,
            hosts,
            skipped_bad_dates: scan.skipped_bad_dates,
        });
    }
    if runs(only, cli::Source::Folders) && config.folders.enabled {
        let found = folders::walk(&config.folders);
        let files = state
            .folders
            .as_ref()
            .map(|folders| folders.files.clone())
            .unwrap_or_default();
        let changed = folders::changed_entries(&found.entries, &files);
        report.folders = Some(FoldersSummary {
            count: changed.len(),
            files_seen: found.entries.len(),
            truncated: found.truncated,
            unreadable_dirs: found.unreadable_dirs,
            skipped_names: found.skipped_names,
            skipped_files: found.skipped_files,
        });
    }
    Ok(report)
}

/// The host of a record's location, for the dry-run's host-only listing.
fn host_of(location: &str) -> String {
    url::Url::parse(location)
        .map(|url| url.host_str().unwrap_or("(no host)").to_string())
        .unwrap_or_else(|_| "(unparseable)".to_string())
}

/// One run's result: what the ran sources uploaded.
#[derive(Debug, Default)]
pub struct RunReport {
    /// The Firefox source's upload outcome; `None` when it did not run.
    pub firefox: Option<upload::UploadOutcome>,
    /// The folders source's upload outcome; `None` when it did not run.
    pub folders: Option<upload::UploadOutcome>,
    /// The folders source's walk summary; `None` when it did not run.
    pub folders_walk: Option<FoldersSummary>,
    /// Rows skipped because their `visit_date` was NULL or out of range.
    pub skipped_bad_dates: usize,
}

/// Why a run failed.
#[derive(Debug, Error)]
pub enum RunError {
    /// The Firefox source could not be read.
    #[error(transparent)]
    Firefox(#[from] firefox::FirefoxError),
    /// An upload failed; the state stays where the last accepted batch left it.
    #[error(transparent)]
    Upload(#[from] upload::UploadError),
    /// Saving state failed after an accepted batch.
    #[error(transparent)]
    State(#[from] state::StateError),
}

/// `run` (not a dry run): reads the enabled sources past the state's watermark, uploads
/// the records in batches and saves state after every accepted batch — a failed batch
/// leaves the state where the last accepted one left it. Every completed run moves
/// `last_run`, even when nothing new was found. `only` picks one source.
///
/// # Errors
///
/// [`RunError::Firefox`] when the Firefox source cannot be resolved or read,
/// [`RunError::Upload`] when an upload fails, [`RunError::State`] when a state save
/// fails.
pub async fn run(
    config: &CollectConfig,
    state: &State,
    home: &Path,
    state_path: &Path,
    backoff: &[Duration],
    temp_parent: Option<&Path>,
    only: Option<cli::Source>,
) -> Result<RunReport, RunError> {
    let mut report = RunReport::default();
    let mut watermark = state.firefox;
    let mut folders_state = state.folders.clone();
    let mut ran = false;
    if runs(only, cli::Source::Firefox) && config.firefox.enabled {
        ran = true;
        let source = firefox::resolve(
            config.firefox.root.as_deref(),
            config.firefox.profile.as_deref(),
            home,
        )?;
        let after_visit_id = state.firefox.map(|w| w.last_visit_id).unwrap_or(0);
        let request = ReadRequest {
            source: &source,
            last_visit_id: after_visit_id,
            exclude_hosts: &config.firefox.exclude_hosts,
            keep_query: config.firefox.keep_query,
            temp_parent,
        };
        let scan = firefox::read(&request).await?;
        report.skipped_bad_dates = scan.skipped_bad_dates;
        let outcome = upload::upload(config, &scan.records, backoff, |batch| {
            watermark = Some(firefox::batch_watermark(batch));
            state::save(
                &State {
                    firefox: watermark,
                    folders: folders_state.clone(),
                    last_run: state.last_run,
                },
                state_path,
            )
        })
        .await?;
        // The final watermark covers the whole scan, filtered-out rows included.
        if scan.last_visit_id > after_visit_id {
            // The scan's last rows had NULL or out-of-range dates: keep the previous
            // date rather than writing 0 over a real one.
            let last_visit_date_us = if scan.last_visit_date_us == 0 {
                watermark.map(|w| w.last_visit_date_us).unwrap_or(0)
            } else {
                scan.last_visit_date_us
            };
            watermark = Some(state::FirefoxWatermark {
                last_visit_id: scan.last_visit_id,
                last_visit_date_us,
            });
        }
        report.firefox = Some(outcome);
    }
    if runs(only, cli::Source::Folders) && config.folders.enabled {
        ran = true;
        let found = folders::walk(&config.folders);
        let files = folders_state
            .as_ref()
            .map(|folders| folders.files.clone())
            .unwrap_or_default();
        let changed = folders::changed_entries(&found.entries, &files);
        let mut outcome = upload::UploadOutcome::default();
        // Each batch's records — and their texts — are built just before the batch
        // is sent, so a first run never holds every changed file's text at once.
        for chunk in changed.chunks(upload::MAX_BATCH_RECORDS) {
            let records: Vec<folders::FileRecord> = chunk
                .iter()
                .filter_map(|entry| folders::record_for(&config.folders, entry))
                .collect();
            let batch = upload::upload(config, &records, backoff, |batch| {
                let mut files = folders_state
                    .as_ref()
                    .map(|folders| folders.files.clone())
                    .unwrap_or_default();
                for record in batch {
                    files.insert(
                        record.path.clone(),
                        [
                            i64::try_from(record.size).unwrap_or(i64::MAX),
                            record.mtime_ns,
                        ],
                    );
                }
                folders_state = Some(state::FoldersState { files });
                state::save(
                    &State {
                        firefox: watermark,
                        folders: folders_state.clone(),
                        last_run: state.last_run,
                    },
                    state_path,
                )
            })
            .await?;
            outcome.batches += batch.batches;
            outcome.records += batch.records;
            outcome.inserted += batch.inserted;
            outcome.updated += batch.updated;
            outcome.unchanged += batch.unchanged;
        }
        report.folders = Some(outcome);
        report.folders_walk = Some(FoldersSummary {
            count: changed.len(),
            files_seen: found.entries.len(),
            truncated: found.truncated,
            unreadable_dirs: found.unreadable_dirs,
            skipped_names: found.skipped_names,
            skipped_files: found.skipped_files,
        });
    }
    if ran {
        state::save(
            &State {
                firefox: watermark,
                folders: folders_state,
                last_run: Some(now()),
            },
            state_path,
        )?;
    }
    Ok(report)
}

/// The `status` report as lines: the config (hub, token reference, CA cert), the
/// sources and their watermarks, and `last_run`. A token *value* is never shown —
/// only where it comes from.
pub fn status_text(config: &CollectConfig, state: &State) -> String {
    let mut lines = vec![
        format!("hub: {}", config.hub),
        format!("token: {}", token_ref_text(&config.token)),
        match &config.ca_cert {
            Some(path) => format!("ca_cert: {}", path.display()),
            None => "ca_cert: (none)".to_string(),
        },
    ];
    if config.firefox.enabled {
        let profile = config.firefox.profile.as_deref().unwrap_or("(resolved)");
        lines.push(format!("firefox: enabled (profile {profile})"));
        match state.firefox {
            Some(watermark) => lines.push(format!(
                "  watermark: visit id {} ({})",
                watermark.last_visit_id,
                date_text(watermark.last_visit_date_us)
            )),
            None => lines.push("  watermark: none".to_string()),
        }
    } else {
        lines.push("firefox: disabled".to_string());
    }
    if config.folders.enabled {
        lines.push("folders: enabled".to_string());
        match &state.folders {
            Some(folders) => lines.push(format!(
                "  tracked files: {} (gone: {})",
                folders.files.len(),
                gone_count(&folders.files)
            )),
            None => lines.push("  tracked files: none".to_string()),
        }
    } else {
        lines.push("folders: disabled".to_string());
    }
    lines.push(match state.last_run {
        Some(timestamp) => format!("last run: {timestamp}"),
        None => "last run: never".to_string(),
    });
    lines.join("\n")
}

/// The tracked paths that no longer exist, counted by statting them — no walk.
fn gone_count(files: &BTreeMap<String, [i64; 2]>) -> usize {
    files
        .keys()
        .filter(|path| std::fs::metadata(path).is_err())
        .count()
}

/// A token reference as text: the file path or the env var name — never a token value.
fn token_ref_text(token: &TokenRef) -> String {
    match token {
        TokenRef::File(path) => format!("file:{}", path.display()),
        TokenRef::Env(name) => format!("env:{name}"),
    }
}

/// A µs timestamp as RFC 3339, or the raw number when it is out of range.
fn date_text(microseconds: i64) -> String {
    Timestamp::from_microsecond(microseconds)
        .map(|timestamp| timestamp.to_string())
        .unwrap_or_else(|_| microseconds.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{FirefoxConfig, FoldersConfig};
    use std::path::PathBuf;

    #[test]
    fn status_prints_the_watermark_and_never_a_token_value() {
        let config = CollectConfig {
            hub: "https://letopis.lan".to_string(),
            token: TokenRef::File(PathBuf::from("/home/owner/.config/letopis/collect.token")),
            ca_cert: None,
            firefox: FirefoxConfig {
                enabled: true,
                root: None,
                profile: Some("prof".to_string()),
                exclude_hosts: Vec::new(),
                keep_query: false,
            },
            folders: FoldersConfig::default(),
        };
        let state = State {
            firefox: Some(state::FirefoxWatermark {
                last_visit_id: 4242,
                last_visit_date_us: 1_700_000_000_000_000,
            }),
            folders: None,
            last_run: None,
        };
        let text = status_text(&config, &state);
        assert!(text.contains("hub: https://letopis.lan"), "{text}");
        assert!(text.contains("visit id 4242"), "{text}");
        assert!(text.contains("last run: never"), "{text}");
        // The token is named by its file, never shown by value.
        assert!(
            text.contains("file:/home/owner/.config/letopis/collect.token"),
            "{text}"
        );
    }

    #[test]
    fn status_counts_tracked_files_that_are_gone() {
        let dir = tempfile::tempdir().expect("tempdir");
        let here = dir.path().join("here.md");
        std::fs::write(&here, "x").expect("write here");
        let config = CollectConfig {
            hub: "https://letopis.lan".to_string(),
            token: TokenRef::File(PathBuf::from("/home/owner/.config/letopis/collect.token")),
            ca_cert: None,
            firefox: FirefoxConfig::default(),
            folders: FoldersConfig {
                enabled: true,
                ..FoldersConfig::default()
            },
        };
        let state = State {
            firefox: None,
            folders: Some(state::FoldersState {
                files: BTreeMap::from([
                    (here.to_string_lossy().into_owned(), [1i64, 2]),
                    ("/no/such/file.md".to_string(), [3i64, 4]),
                ]),
            }),
            last_run: None,
        };
        let text = status_text(&config, &state);
        assert!(text.contains("folders: enabled"), "{text}");
        assert!(text.contains("tracked files: 2 (gone: 1)"), "{text}");
    }
}
