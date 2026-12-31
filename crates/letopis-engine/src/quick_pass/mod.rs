//! The quick pass: one capture in, one `quick_pass` model call, a
//! filed change set. The reply is validated data with one repair attempt (R13), and the
//! model only ever sees item numbers, never ids (R12).

mod learn;
mod raise;
mod steps;
mod verdicts;

use crate::context::FilingContext;
use crate::deps::Deps;
use crate::error::EngineError;
use crate::filing::{Known, Summary};
use crate::prompt;
use letopis_core::capture::CaptureStatus;
use letopis_core::change::AppliedRun;
use letopis_core::ids::CaptureId;
use letopis_core::item::ItemKind;
use letopis_core::model::Role;
use letopis_core::ports::ItemQuery;

/// The quick pass prompt (ARCHITECTURE.md §7).
const TEMPLATE: &str = include_str!("../../prompts/quick_pass.md");

/// The quick-pass prompt template, as included: the hub fingerprints
/// it — a prompt change is a change the golden set must run for.
#[must_use]
pub fn prompt_template() -> &'static str {
    TEMPLATE
}

/// What one filing produced, for the receipt and the answer step.
#[derive(Debug)]
pub struct FilingOutcome {
    /// The applied run, `None` when the change set was empty (a question, chitchat).
    pub run: Option<AppliedRun>,
    /// What the filing understood.
    pub summary: Summary,
    /// The preference texts learned from the message.
    pub learned: Vec<String>,
    /// The word fixes stored, as ("heard", "right").
    pub word_fixes: Vec<(String, String)>,
    /// Where each word fix was applied, as ("heard", "right", places): items rewritten
    /// plus transcripts fixed.
    pub word_fix_counts: Vec<(String, String, usize)>,
}

/// Files captures one at a time with a single `quick_pass` model call.
pub struct QuickPass {
    deps: Deps,
}

impl QuickPass {
    /// A quick pass over `deps`.
    pub fn new(deps: Deps) -> Self {
        Self { deps }
    }

    /// Files the capture with id `id`: assembles the context, makes one `quick_pass`
    /// model call (one repair attempt when the reply is not valid), validates and applies
    /// the change set, stores the learned preferences and word fixes, applies the word
    /// fixes to live items and recent transcripts, and sets the capture's status to
    /// `Filed`. An empty change set (a question, chitchat) is not
    /// applied; when the reply fails twice, nothing is applied and the capture stays as
    /// it was.
    ///
    /// # Errors
    ///
    /// [`EngineError::Store`] when the capture does not exist or a store write fails,
    /// [`EngineError::Model`] when the model call fails or the reply is still not valid
    /// after the repair attempt, [`EngineError::Invalid`] when the prompt template has
    /// no system/user separator.
    pub async fn file(&self, id: CaptureId) -> Result<FilingOutcome, EngineError> {
        let prepared = self.prepare(id).await?;
        let (system, user) = render_prompt(&prepared.ctx)?;
        let attempts = self.run_attempts(&prepared, &system, &user).await?;
        let (json, mut set, mut summary, model) = self.resolve_reply(&prepared, attempts)?;
        summary.search_hits = prepared.hits;
        self.record_waits_and_raised(&prepared.capture, &mut set, &mut summary)
            .await?;

        let now = self.deps.clock.now();
        // A filing that leaves an item, person or self fact above the capture's level makes
        // the user's own words that sensitive too. Raised before the change set is applied:
        // raising is idempotent and raise-only, so a retry after a failed apply or status
        // write cannot leave the text Normal while sensitive items are stored.
        if raise::filing_raises_above(&set, prepared.capture.input.sensitivity) {
            raise::raise_text(&self.deps, id).await?;
        }
        let run = if set.ops.is_empty() {
            None
        } else {
            // The run records the role and the model that filed these items.
            let set = set.attributed(Role::QuickPass, model);
            Some(self.deps.store.apply(set, now).await?)
        };
        // The user marker rides in the change set itself (`SetOwner`)
        // — logged and undone with the filing, no separate kv write here.
        self.deps
            .store
            .set_capture_status(id, CaptureStatus::Filed, None, now)
            .await?;
        // The filing is done: the note of which session turns the capture came from has
        // served (a failure before this point keeps it for the retry).
        crate::api_session::forget_source_turns(&self.deps, id).await?;
        self.record_repeats(&prepared.ctx, &prepared.capture, &json, id)
            .await?;
        let learned = self.learn_preferences(&json, id, now).await?;
        let word_fixes = self.learn_word_fixes(&json, &prepared.capture, now).await?;
        let word_fix_counts = self.apply_word_fixes(&word_fixes).await?;
        Ok(FilingOutcome {
            run,
            summary,
            learned,
            word_fixes,
            word_fix_counts,
        })
    }

    /// The known Person and Project items for resolving names: uncapped and including
    /// closed items, so a 61st person or a Done project is still found and linked. The
    /// prompt lists keep their caps.
    async fn known(&self) -> Result<Known, EngineError> {
        let people = self
            .deps
            .store
            .list_items(&ItemQuery {
                kinds: vec![ItemKind::Person],
                include_closed: true,
                ..ItemQuery::default()
            })
            .await?;
        let projects = self
            .deps
            .store
            .list_items(&ItemQuery {
                kinds: vec![ItemKind::Project],
                include_closed: true,
                ..ItemQuery::default()
            })
            .await?;
        Ok(Known::new(people.into_iter().chain(projects)))
    }
}

/// The system and user parts of the quick pass prompt, filled with the context.
fn render_prompt(ctx: &FilingContext) -> Result<(String, String), EngineError> {
    prompt::render_split(TEMPLATE, &ctx.prompt_values(), "quick pass")
}

#[cfg(test)]
mod prompt_tests {
    use super::TEMPLATE;

    /// The filing prompt must tell the model to file life facts even when the message
    /// also sounds conversational.
    #[test]
    fn prompt_tells_model_to_file_life_facts_even_when_conversational() {
        let (system, _user) = TEMPLATE.split_once("\n---\n").unwrap_or((TEMPLATE, ""));
        assert!(
            system.contains("something about the owner's life"),
            "{system}"
        );
        assert!(
            system.contains("capture to file (items, updates, or verdicts), even"),
            "{system}"
        );
        assert!(
            system.contains("when it also sounds conversational"),
            "{system}"
        );
    }

    /// Bought/arrived with a matching want closes the want and files the thing via
    /// the acquired verdict; "not a second item" applies to ordering only.
    #[test]
    fn orders_rule_bought_closes_want_and_adds_thing() {
        let (system, _user) = TEMPLATE.split_once("\n---\n").unwrap_or((TEMPLATE, ""));
        assert!(
            system.contains(
                "Bought or arrived, matching want: close that want with the \"acquired\" verdict"
            ),
            "{system}"
        );
        assert!(
            system.contains("give the verdict the thing's \"title\", \"price\" and \"details\""),
            "{system}"
        );
        assert!(
            system.contains("\"Not a second item\" applies to ordering only."),
            "{system}"
        );
    }

    /// Month+year with no day uses the named year and the month's last day.
    #[test]
    fn prompt_month_and_year_uses_last_day_of_named_year() {
        let (system, _user) = TEMPLATE.split_once("\n---\n").unwrap_or((TEMPLATE, ""));
        assert!(system.contains(r#"{"month": 1, "year": 2028}"#), "{system}");
        assert!(system.contains("month's last day of that year"), "{system}");
        assert!(
            system.contains("A named year is never replaced."),
            "{system}"
        );
    }

    /// An attached document's content is filed as the gist in the item's details.
    #[test]
    fn prompt_tells_model_to_put_document_gist_in_details() {
        let (system, _user) = TEMPLATE.split_once("\n---\n").unwrap_or((TEMPLATE, ""));
        assert!(system.contains("attached document's content"), "{system}");
        assert!(system.contains("Put its gist in the details"), "{system}");
        assert!(system.contains("Never paste the whole"), "{system}");
    }
}
