//! Chat commands: `/preferences`, `/forget <n>`, `/undo`,
//! `/status`, `/proposals`, `/quality`, `/tests`, `/eval`, `/page`
//! (in [`page`]), `/settings` (in [`settings`], through the `SettingsAdmin` port) and
//! `/sensitivity` (in [`sensitivity`]). A [`Command`] comes in, a [`Reply`] goes out; the chat adapter
//! only shows it. No model calls here — everything is read or changed through the
//! store ports.

mod page;
mod sensitivity;
mod settings;
mod trust;

pub use sensitivity::lower_sensitivity;

use crate::deps::Deps;
use crate::error::EngineError;
use crate::proposals;
use crate::undo::Undoer;
use jiff::SignedDuration;
use letopis_core::change::{RunKind, UndoTarget};
use letopis_core::chat::{Button, Command};
use letopis_core::job::{JobKind, NewJob};
use letopis_core::ports::{SettingsAdmin, StatusSource};
use std::sync::Arc;

/// How many open proposals `/proposals` sends at once: the command's own bound —
/// not the day's asking budget; the user asked, so the cap does
/// not bind it.
const PROPOSALS_LIMIT: u32 = 3;

/// A reply to a command: text to show, plus buttons when there are any.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    /// The text (Markdown; the adapter splits it at the platform's limit).
    pub text: String,
    /// Buttons under the message, in order.
    pub buttons: Vec<Button>,
}

/// Turns chat commands into replies.
pub struct Commands {
    deps: Deps,
    undoer: Undoer,
    settings: Option<Arc<dyn SettingsAdmin>>,
    status_sources: Vec<Arc<dyn StatusSource>>,
}

impl Commands {
    /// A command service over `deps`.
    pub fn new(deps: Deps) -> Self {
        Self {
            undoer: Undoer::new(deps.clone()),
            deps,
            settings: None,
            status_sources: Vec::new(),
        }
    }

    /// The same commands with `/settings` answering through `admin`. Without one it says the
    /// settings are not available here.
    #[must_use]
    pub fn with_settings(mut self, admin: Arc<dyn SettingsAdmin>) -> Self {
        self.settings = Some(admin);
        self
    }

    /// The same commands with `source`'s lines added at the end of `/status`. May be called
    /// several times; the lines come in the order the sources were added.
    #[must_use]
    pub fn with_status_source(mut self, source: Arc<dyn StatusSource>) -> Self {
        self.status_sources.push(source);
        self
    }

    /// A [`StatusReader`] over the commands' deps and status sources: the structured
    /// `/status` facts, for the web to read without parsing the text.
    #[must_use]
    pub fn status_reader(&self) -> crate::status::StatusReader {
        crate::status::StatusReader::new(self.deps.clone(), self.status_sources.clone())
    }

    /// Runs one command. An unknown name gets a hint listing what exists.
    ///
    /// # Errors
    ///
    /// [`EngineError::Store`] when a store read or write fails.
    pub async fn run(&self, cmd: &Command) -> Result<Reply, EngineError> {
        match cmd.name.as_str() {
            "preferences" => self.preferences().await,
            "forget" => self.forget(cmd).await,
            "undo" => self.undo().await,
            "status" => self.status().await,
            "proposals" => self.proposals().await,
            "quality" => self.quality().await,
            "tests" => self.tests(cmd).await,
            "eval" => self.eval().await,
            "page" => page::run(&self.deps, cmd).await,
            "settings" => Ok(settings::run(self.settings.as_ref(), cmd).await),
            "trust" | "untrust" => Ok(trust::run(self.settings.as_ref(), cmd).await),
            "sensitivity" => sensitivity::run(&self.deps, cmd).await,
            _ => Ok(text(format!(
                "I don't know /{}. Try /status, /undo, /preferences, /forget, /proposals, \
                 /quality, /tests, /eval, /page, /settings, /trust, /untrust, /sensitivity.",
                cmd.name
            ))),
        }
    }

    /// `/preferences`: the active preferences numbered `1.`, `2.` … (oldest first) and
    /// the vocabulary as `kubernetis → Kubernetes`.
    async fn preferences(&self) -> Result<Reply, EngineError> {
        let prefs = self.deps.store.active_preferences().await?;
        let vocab = self.deps.store.vocabulary().await?;
        if prefs.is_empty() && vocab.is_empty() {
            return Ok(text("No preferences yet. Correct me and I'll remember."));
        }
        let mut lines: Vec<String> = Vec::new();
        for (i, pref) in prefs.iter().enumerate() {
            lines.push(format!("{}. {}", i + 1, pref.text));
        }
        for entry in &vocab {
            lines.push(format!("{} → {}", entry.heard, entry.right));
        }
        Ok(text(lines.join("\n")))
    }

    /// `/forget <n>`: deactivates the n-th preference of the numbered list `/preferences`
    /// shows, and quotes what was forgotten.
    async fn forget(&self, cmd: &Command) -> Result<Reply, EngineError> {
        let Some(n) = cmd
            .options
            .iter()
            .find(|(name, _)| name == "n")
            .map(|(_, value)| value.as_str())
        else {
            return Ok(text(
                "Which one? Try /forget 2 — the number from /preferences.",
            ));
        };
        let prefs = self.deps.store.active_preferences().await?;
        let picked = n
            .parse::<usize>()
            .ok()
            .filter(|i| *i >= 1)
            .and_then(|i| prefs.get(i - 1));
        let Some(pref) = picked else {
            return Ok(text(format!("There's no preference number {n}.")));
        };
        self.deps.store.deactivate_preference(pref.id).await?;
        Ok(text(format!("Forgot: \"{}\"", pref.text)))
    }

    /// `/undo`: undoes the newest run that isn't undone and isn't itself an undo.
    async fn undo(&self) -> Result<Reply, EngineError> {
        let runs = self.deps.store.recent_runs(None, 50).await?;
        let Some(target) = runs
            .iter()
            .find(|run| !run.undone && run.kind != RunKind::Undo)
            .map(|run| UndoTarget::Run(run.run))
        else {
            return Ok(text("Nothing to undo."));
        };
        Ok(text(self.undoer.undo(target).await?))
    }

    /// `/status`: every provider's state, how much was stored lately, and the last runs —
    /// the [`StatusView`](crate::status::StatusReader) rendered to text.
    async fn status(&self) -> Result<Reply, EngineError> {
        let reader = self.status_reader();
        let tz = self.deps.clock.time_zone();
        Ok(text(crate::status::render(&reader.read().await?, &tz)))
    }

    /// `/proposals`: the open proposals as cards. With none, "Nothing to
    /// decide."; otherwise up to [`PROPOSALS_LIMIT`] cards go to the user's home
    /// channel (buttons included, so they are answered there, not in this ephemeral
    /// answer) and the answer says how many went out. Without a home channel the
    /// summaries are listed here instead.
    async fn proposals(&self) -> Result<Reply, EngineError> {
        let open = self
            .deps
            .store
            .open_proposals(PROPOSALS_LIMIT, self.deps.clock.now())
            .await?;
        if open.is_empty() {
            return Ok(text("Nothing to decide."));
        }
        if self.deps.home.is_empty() {
            let mut lines = vec![format!("{} proposal(s) to decide:", open.len())];
            for proposal in &open {
                lines.push(format!("- {}", proposal.summary));
            }
            return Ok(text(lines.join("\n")));
        }
        let sent = proposals::send_cards(&self.deps, &open).await?;
        Ok(text(format!("Sent {sent} proposal card(s).")))
    }

    /// `/quality`: what happened to what the model filed, as a small text
    /// table — per (role, model, ISO week) of the last four weeks: kept, edited,
    /// undone — plus the proposal accept/reject rates per kind. An item untouched
    /// for 7 days is "kept": `created - edited - undone` (the categories are
    /// exclusive: an edited-then-removed item counts as undone only).
    async fn quality(&self) -> Result<Reply, EngineError> {
        let now = self.deps.clock.now();
        // The query window: four weeks back. The table then keeps the last four ISO
        // weeks (this week's Monday, three weeks back).
        let since = now
            .saturating_sub(SignedDuration::from_hours(24 * 28))
            .unwrap_or(now);
        let metrics = self.deps.store.correction_metrics(since).await?;
        let rates = self.deps.store.proposal_rates().await?;
        if metrics.is_empty() && rates.is_empty() {
            return Ok(text(
                "Nothing to measure yet: no model-filed items, no proposals.",
            ));
        }
        let tz = self.deps.clock.time_zone();
        let today = now.to_zoned_datetime(tz).date();
        let to_monday = i64::from(today.weekday().to_monday_zero_offset());
        let cutoff = today.saturating_sub(SignedDuration::from_hours(to_monday * 24 + 21 * 24));
        let mut lines = vec!["quality (last 4 weeks)".to_string()];
        let shown = metrics.iter().filter(|m| m.week >= cutoff).count();
        for m in metrics.iter().filter(|m| m.week >= cutoff) {
            let kept = m.created.saturating_sub(m.edited + m.undone);
            lines.push(format!(
                "{} {}/{}: {} kept, {} edited, {} undone",
                m.week.strftime("%G-W%V"),
                m.role,
                m.model,
                kept,
                m.edited,
                m.undone
            ));
        }
        if shown == 0 {
            lines.push("no model-filed items in the last 4 weeks".to_string());
        }
        if !rates.is_empty() {
            let parts: Vec<String> = rates
                .iter()
                .map(|r| {
                    format!(
                        "{} {} accepted, {} rejected, {} open",
                        r.kind.as_str(),
                        r.accepted,
                        r.rejected,
                        r.undecided
                    )
                })
                .collect();
            lines.push(format!("proposals: {}", parts.join(" · ")));
        }
        Ok(text(lines.join("\n")))
    }

    /// `/tests`: the golden cases, numbered oldest first — the numbers
    /// `/tests remove <n>` and the "Saved as a test case (#12)" reply use. With the
    /// `remove` subcommand (its number in `n`), it deletes one instead.
    async fn tests(&self, cmd: &Command) -> Result<Reply, EngineError> {
        let cases = self.deps.store.golden_cases().await?;
        if cmd.options.iter().any(|(name, _)| name == "remove") {
            let Some(n) = cmd
                .options
                .iter()
                .find(|(name, _)| name == "n")
                .map(|(_, value)| value.as_str())
            else {
                return Ok(text(
                    "Which one? Try /tests remove 2 — the number from /tests.",
                ));
            };
            let Some(index) = n
                .parse::<usize>()
                .ok()
                .filter(|i| *i >= 1)
                .and_then(|i| cases.get(i - 1))
            else {
                return Ok(text(format!("There's no test case number {n}.")));
            };
            self.deps.store.remove_golden(index.id).await?;
            return Ok(text(format!(
                "Removed test case #{}: \"{}\"",
                n,
                crate::text::cap_line(&index.capture_text, CASE_LINE_CAP)
            )));
        }
        if cases.is_empty() {
            return Ok(text(
                "No test cases yet. Correct a filing and press Add to tests.",
            ));
        }
        let tz = self.deps.clock.time_zone();
        let header = "test cases:".to_string();
        let mut used = header.chars().count();
        let mut lines = vec![header];
        // The footer and the "…and N more" line that may end the list stay in
        // reserve, so the whole reply fits one message.
        let reserved = TESTS_FOOTER.chars().count() + MORE_LINE_RESERVE.chars().count() + 2;
        let mut shown = 0;
        for (i, case) in cases.iter().enumerate() {
            let day = case
                .created_at
                .to_zoned_datetime(tz.clone())
                .strftime("%Y-%m-%d");
            let line = format!(
                "{}. {} \"{}\" ({day})",
                i + 1,
                case.kind.as_str(),
                crate::text::cap_line(&case.capture_text, CASE_LINE_CAP),
            );
            // Stop before the reply would pass the platform's limit.
            if used + line.chars().count() + 1 + reserved > REPLY_LIMIT {
                break;
            }
            used += line.chars().count() + 1;
            lines.push(line);
            shown += 1;
        }
        if shown < cases.len() {
            lines.push(format!("…and {} more", cases.len() - shown));
        }
        lines.push(TESTS_FOOTER.to_string());
        Ok(text(lines.join("\n")))
    }

    /// `/eval`: queue the golden-set run. One at a time: while an
    /// eval job is queued or running, the answer is "already running". The job
    /// posts the result table (worst cases first) to the user's channel when
    /// it is done; the command itself never waits on a model. Two attempts:
    /// a job that comes back a second time — a hub restart
    /// mid-run, a timeout — is not re-run; it tells the user and finishes, so
    /// the unique key is released and this command can queue again.
    async fn eval(&self) -> Result<Reply, EngineError> {
        let cases = self.deps.store.golden_cases().await?;
        if cases.is_empty() {
            return Ok(text(
                "No test cases yet. Correct a filing and press Add to tests.",
            ));
        }
        // One at a time on every store: `active` counts the
        // unfinished eval jobs — queued, backing off or running — so a second
        // press is refused whether the first is waiting or being worked on.
        if self.deps.store.active(&[JobKind::eval()]).await? > 0 {
            return Ok(text("An eval is already running."));
        }
        let now = self.deps.clock.now();
        match self
            .deps
            .store
            .enqueue(NewJob {
                kind: JobKind::eval(),
                payload: serde_json::json!({}),
                run_at: now,
                unique_key: Some(EVAL_JOB_KEY.to_string()),
                max_attempts: 2,
            })
            .await?
        {
            Some(_) => Ok(text(
                "Running the golden set — I'll post the result when it's done.",
            )),
            // A concurrent press hit the unique key: one run at a time.
            None => Ok(text("An eval is already running.")),
        }
    }
}

/// The unique key of a manually queued eval job: a second press
/// while one is not finished is refused by the queue itself.
const EVAL_JOB_KEY: &str = "eval:manual";

/// The most characters of a case's capture text one list line shows — short
/// enough that the line with its number, kind and day stays under the cap.
const CASE_LINE_CAP: usize = 60;

/// The footer of the `/tests` list.
const TESTS_FOOTER: &str = "/tests remove <n> deletes one.";

/// Room reserved for the "…and N more" line (a wide N, plus its newline).
pub(super) const MORE_LINE_RESERVE: &str = "…and 99999 more";

/// One message's character budget — the same number as `letopis_chat::split::LIMIT`
/// (1900). The engine may not depend on the chat crate, so the number is
/// duplicated with this note; `/tests` stays within it so the list never splits.
pub(crate) const REPLY_LIMIT: usize = 1900;

/// A reply with no buttons.
pub(super) fn text(text: impl Into<String>) -> Reply {
    Reply {
        text: text.into(),
        buttons: Vec::new(),
    }
}
