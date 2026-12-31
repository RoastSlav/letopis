//! The `/status` facts: [`StatusReader`] reads them from the store ports into
//! a [`StatusView`]; [`render`] turns the view into the `/status` text. The chat command
//! renders through it; the web page reads the view itself.

use crate::deps::Deps;
use crate::error::EngineError;
use jiff::{SignedDuration, tz::TimeZone};
use letopis_core::ports::StatusSource;
use letopis_core::status::{PassiveLast, StatusView};
use std::sync::Arc;

/// The newest failed jobs the overview lists, for the view (bound).
const FAILED_LIMIT: u32 = 5;

/// The most failed-job lines one `/status` shows.
const FAILED_LINES: usize = 3;

/// Reads the `/status` facts into a [`StatusView`]: the same reads the chat command does
/// — providers, captures of the last 24 h, live items, passive stats, this month's spend,
/// the five newest runs — plus the job queue overview, then the registered
/// [`StatusSource`]s' lines as notes. Cloneable and independent of `Commands`: the web can
/// hold one.
#[derive(Clone)]
pub struct StatusReader {
    deps: Deps,
    sources: Vec<Arc<dyn StatusSource>>,
}

impl StatusReader {
    /// A reader over `deps`, appending `sources`' lines to the view's notes in order.
    #[must_use]
    pub fn new(deps: Deps, sources: Vec<Arc<dyn StatusSource>>) -> Self {
        Self { deps, sources }
    }

    /// Reads the view at the clock's now. The 24-hour capture count, the live-item
    /// count and the unprocessed count come from the ports' `count_*` methods: the
    /// numbers `/status` needs without reading a single row.
    ///
    /// # Errors
    ///
    /// [`EngineError::Store`] when a store read fails.
    pub async fn read(&self) -> Result<StatusView, EngineError> {
        self.read_from(false).await
    }

    /// The view for the web's status page: the sources
    /// answer [`web_status_lines`](StatusSource::web_status_lines) — the same
    /// facts, the settings line naming the restart instead of a command.
    ///
    /// # Errors
    ///
    /// [`EngineError::Store`] when a store read fails.
    pub async fn read_web(&self) -> Result<StatusView, EngineError> {
        self.read_from(true).await
    }

    async fn read_from(&self, web: bool) -> Result<StatusView, EngineError> {
        let now = self.deps.clock.now();
        let tz = self.deps.clock.time_zone();
        let since = now
            .saturating_sub(SignedDuration::from_hours(24))
            .unwrap_or(now);
        let providers = self.deps.models.status().await;
        let captures = self.deps.store.count_captures_since(since).await?;
        let items = self.deps.store.count_live_items().await?;
        // Passive records: how much outside data the collectors brought in and
        // from whom; nothing when there are none.
        let stats = self.deps.store.passive_stats().await?;
        let passive = stats.last.map(|(client, at)| PassiveLast {
            count: stats.count,
            client,
            at,
        });
        // This month's cloud spend and the calls nothing could price. The month
        // starts at midnight in the user's time zone.
        let spend = self
            .deps
            .store
            .call_spend(crate::budget::month_start(now, &tz))
            .await?;
        let recent_runs = self.deps.store.recent_runs(None, 5).await?;
        let jobs = self.deps.store.overview(now, since, FAILED_LIMIT).await?;
        let mut notes = Vec::new();
        // Messages saved but never processed: found by state — pending,
        // not imported, and no job ever seen with their key; the count method, no
        // rows read. The count is a field of the view: the render
        // makes the chat line from it, and `notes` keep only what sources add.
        let unprocessed = self.deps.store.count_unprocessed_captures().await?;
        for source in &self.sources {
            notes.extend(if web {
                source.web_status_lines().await
            } else {
                source.status_lines().await
            });
        }
        Ok(StatusView {
            at: now,
            providers,
            captures_24h: captures,
            live_items: items,
            passive,
            spend,
            recent_runs,
            jobs,
            unprocessed,
            notes,
        })
    }
}

/// The `/status` text for `view`: every provider's line, the counts, the passive
/// and spend lines, the jobs line, the recent runs, the unprocessed
/// line, then the sources' notes.
pub fn render(view: &StatusView, tz: &TimeZone) -> String {
    let mut lines: Vec<String> = Vec::new();
    for provider in &view.providers {
        let trusted = if provider.trusted { " · trusted" } else { "" };
        lines.push(if provider.up {
            format!("✓ {}{trusted}", provider.name)
        } else {
            format!(
                "✗ {} ({}){trusted}",
                provider.name,
                provider.detail.as_deref().unwrap_or("down")
            )
        });
    }
    lines.push(format!("captures in the last 24 h: {}", view.captures_24h));
    lines.push(format!("live items: {}", view.live_items));
    if let Some(passive) = &view.passive {
        let when = passive
            .at
            .to_zoned_datetime(tz.clone())
            .strftime("%Y-%m-%d %H:%M");
        lines.push(format!(
            "passive records: {} · last {} {when}",
            passive.count, passive.client
        ));
    }
    // Failed-but-reached attempts are shown separately: only
    // answered unpriced calls make the month unmeasurable, but the failures
    // are still worth seeing.
    let failed = if view.spend.failed_unpriced == 0 {
        String::new()
    } else {
        format!(
            ", {} failed attempt{}",
            view.spend.failed_unpriced,
            crate::text::plural_s(view.spend.failed_unpriced)
        )
    };
    lines.push(format!(
        "cloud spend this month: ${:.2}, {} unpriced call{}{}",
        view.spend.micro_usd as f64 / 1_000_000.0,
        view.spend.unpriced,
        crate::text::plural_s(view.spend.unpriced),
        failed
    ));
    lines.extend(jobs_lines(view, tz));
    if view.recent_runs.is_empty() {
        lines.push("no runs yet".to_string());
    } else {
        lines.push("recent runs:".to_string());
        for run in &view.recent_runs {
            let at = run.at.to_zoned_datetime(tz.clone()).strftime("%H:%M");
            lines.push(format!(
                "- {} {}, {} change(s){}",
                run.kind.as_str(),
                at,
                run.changes,
                if run.undone { " (undone)" } else { "" }
            ));
        }
    }
    // Messages saved but never processed: the line the old status made
    // as a note — the same words, byte for byte, before the sources' notes.
    if view.unprocessed > 0 {
        let n = view.unprocessed;
        lines.push(format!(
            "{n} saved message{} {} never processed; see 'letopis captures unprocessed'",
            crate::text::plural_s(n),
            if n == 1 { "was" } else { "were" }
        ));
    }
    lines.extend(view.notes.iter().cloned());
    lines.join("\n")
}

/// The jobs line and the failed jobs' lines: `jobs: idle` when nothing is
/// queued, running or failed in the last 24 h; otherwise the totals over the kinds —
/// a zero part is left out — then one line per failed job (at most [`FAILED_LINES`]):
/// its kind, finish time and tries. The error text stays out of the chat reply (it
/// can quote captures or model output); the web shows it from the view in W2b1.
fn jobs_lines(view: &StatusView, tz: &TimeZone) -> Vec<String> {
    let jobs = &view.jobs;
    let queued = jobs.total(|c| c.queued);
    let running = jobs.total(|c| c.running);
    let failed = jobs.total(|c| c.failed);
    if queued == 0 && running == 0 && failed == 0 {
        return vec!["jobs: idle".to_string()];
    }
    let mut parts: Vec<String> = Vec::new();
    if queued > 0 {
        parts.push(format!("{queued} queued"));
    }
    if running > 0 {
        parts.push(format!("{running} running"));
    }
    if failed > 0 {
        parts.push(format!("{failed} failed in 24 h"));
    }
    let mut lines = vec![format!("jobs: {}", parts.join(", "))];
    for job in jobs.failed.iter().take(FAILED_LINES) {
        let at = job.at.to_zoned_datetime(tz.clone()).strftime("%H:%M");
        // The error text is not quoted: the chat reply goes to Discord/Telegram
        // (outside services) with no show-sensitive switch, and a job error can
        // quote captures or model output. The web status page shows it behind the
        // switch in W2b1, from the view's `FailedJob.error`.
        lines.push(format!(
            "✗ {} failed {at} after {}/{} tries",
            job.kind, job.attempts, job.max_attempts
        ));
    }
    lines
}
