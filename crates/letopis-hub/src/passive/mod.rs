//! The user's passive-data admin: `stats`, `forget` with a restorable record
//! and `restore`. Passive records are sensitive by default and leave the store
//! only by the user's explicit forget: with `--yes` the rows are written to
//! `<data_dir>/passive-forgotten/<UTC timestamp>.jsonl` first, then deleted by their
//! keys, so forget deletes exactly what it saved; `restore` upserts them back (every change to the user's data is undoable).

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::error::HubError;
use letopis_core::passive::{
    NewPassiveRecord, PassiveKind, PassiveQuery, PassiveRecord, PassiveStats, UpsertCounts,
};
use letopis_core::ports::{Clock, PassiveRepo};
use tracing::info;

/// The folder under `[general] data_dir` the forgotten rows are written to.
pub const FORGOTTEN_DIR: &str = "passive-forgotten";

/// What one `forget` call did or would do.
#[derive(Debug, PartialEq)]
pub struct ForgetOutcome {
    /// How many records matched the filters (`count_passive`).
    pub matched: u64,
    /// The jsonl file the rows were written to first, when `--yes` deleted them.
    pub file: Option<PathBuf>,
    /// How many rows were deleted, when `--yes` ran.
    pub deleted: u64,
}

/// What one `restore` call put back.
#[derive(Debug, PartialEq)]
pub struct RestoreOutcome {
    /// How many rows the file held.
    pub rows: u64,
    /// The upsert totals over the file's clients.
    pub counts: UpsertCounts,
}

/// What `stats` reports: the store's own totals plus the count per client and kind.
#[derive(Debug, PartialEq)]
pub struct PassiveReport {
    /// The store's totals: the count and the client of the newest `updated_at`.
    pub stats: PassiveStats,
    /// The count per (client, kind wire text), in sorted order.
    pub per_client_kind: BTreeMap<(String, &'static str), u64>,
}

/// Forgets the records of `client` matching the kind and exact location — the user's
/// explicit action, logged at `info`. Without `yes` nothing is written and only the
/// count reports; with `yes` the rows go to `<dir>/<UTC timestamp>.jsonl` first (a new
/// file each time; an existing name is refused, never overwritten), then exactly the
/// saved rows' keys are deleted — a record that arrived in between is left alone.
/// Nothing matching is no file and no deletion.
///
/// # Errors
///
/// [`HubError::Database`] on a store failure; [`HubError::File`] when the rows cannot
/// be written, or when fewer rows went than were saved (the file still holds every
/// saved row).
pub async fn forget(
    store: &dyn PassiveRepo,
    clock: &dyn Clock,
    dir: &Path,
    client: &str,
    kind: Option<PassiveKind>,
    location: Option<&str>,
    yes: bool,
) -> Result<ForgetOutcome, HubError> {
    let matched = store.count_passive(client, kind, location).await?;
    if !yes || matched == 0 {
        return Ok(ForgetOutcome {
            matched,
            file: None,
            deleted: 0,
        });
    }
    let rows = matching_rows(store, client, kind, location).await?;
    let file = write_rows(dir, clock, &rows)?;
    let keys: Vec<(PassiveKind, String)> =
        rows.iter().map(|row| (row.kind, row.key.clone())).collect();
    let deleted = store.delete_passive_keys(client, &keys).await?;
    if deleted != rows.len() as u64 {
        return Err(HubError::File(format!(
            "deleted {deleted} of the {} saved rows; {} still holds every saved row",
            rows.len(),
            file.display()
        )));
    }
    info!(
        client,
        kind = kind.map(|k| k.as_wire()),
        location,
        deleted,
        "passive records forgotten; rows written to {}",
        file.display()
    );
    Ok(ForgetOutcome {
        matched,
        file: Some(file),
        deleted,
    })
}

/// Puts forgotten records back: reads the jsonl `forget --yes` wrote — one record per
/// line — and upserts each client's rows, keeping their own `at` (the store stamps
/// created/updated with `clock.now()`). A line that is not a record is refused, naming
/// the line; nothing is written when any line fails. Logged at `info`.
///
/// # Errors
///
/// [`HubError::File`] when the file cannot be read or a line is not a record;
/// [`HubError::Database`] on a store failure.
pub async fn restore(
    store: &dyn PassiveRepo,
    clock: &dyn Clock,
    path: &Path,
) -> Result<RestoreOutcome, HubError> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| HubError::File(format!("cannot read {}: {e}", path.display())))?;
    let mut by_client: BTreeMap<String, Vec<NewPassiveRecord>> = BTreeMap::new();
    for (n, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let record: PassiveRecord = serde_json::from_str(line)
            .map_err(|e| HubError::File(format!("{} line {}: {e}", path.display(), n + 1)))?;
        by_client
            .entry(record.client.clone())
            .or_default()
            .push(NewPassiveRecord {
                kind: record.kind,
                key: record.key,
                title: record.title,
                location: record.location,
                text: record.text,
                at: record.at,
                meta: record.meta,
            });
    }
    let at = clock.now();
    let mut counts = UpsertCounts::default();
    let mut rows = 0;
    for (client, records) in &by_client {
        let batch = store.upsert_passive(client, records, at).await?;
        counts.inserted += batch.inserted;
        counts.updated += batch.updated;
        counts.unchanged += batch.unchanged;
        rows += records.len() as u64;
    }
    info!(
        rows,
        inserted = counts.inserted,
        updated = counts.updated,
        unchanged = counts.unchanged,
        "passive records restored from {}",
        path.display()
    );
    Ok(RestoreOutcome { rows, counts })
}

/// How much passive data there is: the store's own totals (count, newest client) plus
/// the count per client and kind, sorted.
///
/// # Errors
///
/// [`HubError::Database`] on a store failure.
pub async fn stats(store: &dyn PassiveRepo) -> Result<PassiveReport, HubError> {
    let stats = store.passive_stats().await?;
    let mut per_client_kind: BTreeMap<(String, &'static str), u64> = BTreeMap::new();
    for record in store.search_passive(&PassiveQuery::default()).await? {
        *per_client_kind
            .entry((record.client, record.kind.as_wire()))
            .or_default() += 1;
    }
    Ok(PassiveReport {
        stats,
        per_client_kind,
    })
}

/// The stored records matching the filters, in the order the store returns them: the
/// rows `forget` saves and later deletes by key.
async fn matching_rows(
    store: &dyn PassiveRepo,
    client: &str,
    kind: Option<PassiveKind>,
    location: Option<&str>,
) -> Result<Vec<PassiveRecord>, HubError> {
    Ok(store
        .search_passive(&PassiveQuery::default())
        .await?
        .into_iter()
        .filter(|record| {
            record.client == client
                && kind.is_none_or(|k| record.kind == k)
                && location.is_none_or(|loc| record.location == loc)
        })
        .collect())
}

/// Writes the rows as one JSON object per line: into `<stamp>.jsonl.tmp` first, then
/// `sync_all` it, rename it to `<stamp>.jsonl` (refusing an existing final name, never
/// overwriting) and fsync the directory best effort — a write failure leaves nothing
/// half-written under the final name. The folder is created when needed, the name comes
/// from the clock (rule R14).
fn write_rows(dir: &Path, clock: &dyn Clock, rows: &[PassiveRecord]) -> Result<PathBuf, HubError> {
    std::fs::create_dir_all(dir)
        .map_err(|e| HubError::File(format!("cannot create {}: {e}", dir.display())))?;
    let stamp = clock.now().strftime("%Y-%m-%dT%H:%M:%SZ").to_string();
    let final_path = dir.join(format!("{stamp}.jsonl"));
    if final_path.exists() {
        return Err(HubError::File(format!(
            "{} already exists",
            final_path.display()
        )));
    }
    let tmp_path = dir.join(format!("{stamp}.jsonl.tmp"));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp_path)
        .map_err(|e| HubError::File(format!("cannot write {}: {e}", tmp_path.display())))?;
    let mut outcome: std::io::Result<()> = Ok(());
    for row in rows {
        if let Err(e) = serde_json::to_writer(&mut file, row) {
            outcome = Err(std::io::Error::other(e));
            break;
        }
        if let Err(e) = file.write_all(b"\n") {
            outcome = Err(e);
            break;
        }
    }
    if outcome.is_ok() {
        outcome = file.sync_all();
    }
    if let Err(e) = outcome {
        drop(file);
        let _ = std::fs::remove_file(&tmp_path);
        return Err(HubError::File(format!(
            "cannot write {}: {e}",
            tmp_path.display()
        )));
    }
    drop(file);
    std::fs::rename(&tmp_path, &final_path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp_path);
        HubError::File(format!("cannot rename {}: {e}", tmp_path.display()))
    })?;
    // Best effort: fsync the directory, so the rename itself is durable.
    if let Ok(dir_file) = std::fs::File::open(dir) {
        let _ = dir_file.sync_all();
    }
    Ok(final_path)
}

#[cfg(test)]
mod tests;
