//! The plain-word labels of the enums the pages show: one function per
//! enum, each an exhaustive `match` — a new variant does not compile until it
//! has a label. The user reads what happened, not the database name. Job kinds
//! are open: the known constants have a label here, and any other name the page
//! shows in `code` ([`job`]). The change words live in [`change`], the role
//! words in [`role`], the scope words in [`scope`], the settings words in
//! [`settings`].

mod change;
mod role;
mod scope;
mod settings;
#[cfg(test)]
mod testutil;

pub use change::{
    PatchField, change_op, change_sentence, change_word, changed_fields, patch_fields, run_word,
};
pub use role::{chain_unset_note, role, role_has_chain, role_name, role_sentence, role_thinks};
pub use scope::{order_key, scope_word, scope_words};
pub use settings::{change_by, section_description, section_label, settings_groups};

use letopis_core::admin::{KeyLayer, PluginApprovalState, PluginView};
use letopis_core::attention::AskSurface;
use letopis_core::capture::CaptureSource;
use letopis_core::change::RunKind;
use letopis_core::chat::CardAction;
use letopis_core::item::{ItemKind, ItemStatus};
use letopis_core::job::JobKind;
use letopis_core::pages::PageScope;
use letopis_core::passive::PassiveKind;
use letopis_core::proposal::ProposalKind;
use letopis_engine::proposals::DecisionOutcome;

/// What a run did, in plain words: `Check` is the check of one
/// filing, not a night job.
#[must_use]
pub fn run(kind: RunKind) -> &'static str {
    match kind {
        RunKind::Filing => "Filed a message",
        RunKind::Check => "Checked a filing",
        RunKind::Tidy => "Tidied up",
        RunKind::WordFix => "Fixed a word",
        RunKind::User => "Changed by you",
        RunKind::Answer => "Answered a question",
        RunKind::Import => "Imported",
        RunKind::Undo => "Undid something",
        RunKind::Page => "Updated a page",
    }
}

/// What a passive record is, in plain words: the history page's kind
/// select and its record lines read this — an exhaustive match, a new kind
/// does not compile until it has a word.
#[must_use]
pub fn passive_kind(kind: PassiveKind) -> &'static str {
    match kind {
        PassiveKind::Visit => "Visit",
        PassiveKind::File => "File",
        PassiveKind::Chat => "Chat",
    }
}

/// The /ai page's word beside a provider that is not answering: the one place the pages that mark a provider read it from, never
/// copied.
#[must_use]
pub fn provider_not_answering() -> &'static str {
    "not answering"
}

/// The /ai page's words beside a provider that never gets sensitive items: the one place, never copied.
#[must_use]
pub fn provider_never_sensitive() -> &'static str {
    "never gets sensitive items"
}

/// The /ai page's state word for a provider that is not answering: [`provider_not_answering`]'s word with its first letter a
/// capital, as the card's state tag reads it — derived from it, never copied.
#[must_use]
pub fn provider_not_answering_state() -> String {
    leading_cap(provider_not_answering())
}

/// The /ai page's sentence for a provider that never gets sensitive items: [`provider_never_sensitive`]'s words with their
/// first letter a capital and the sentence's full stop, as the card's line
/// reads them — derived, never copied.
#[must_use]
pub fn provider_never_sensitive_line() -> String {
    format!("{}.", leading_cap(provider_never_sensitive()))
}

/// The /ai page's state word for a provider that is answering: the one
/// place the pages that mark a provider read it from, never copied.
#[must_use]
pub fn provider_answering() -> &'static str {
    "Answering"
}

/// The /ai page's sentence for a provider that may see sensitive items: the one place, never copied.
#[must_use]
pub fn provider_may_see_sensitive_line() -> String {
    "May see sensitive items.".to_string()
}

/// `text` with its first character upper-cased; empty stays empty.
pub(crate) fn leading_cap(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

/// What a proposal asks, in plain words.
#[must_use]
pub fn proposal(kind: ProposalKind) -> &'static str {
    match kind {
        ProposalKind::Link => "Link two items",
        ProposalKind::Contradiction => "Two facts contradict",
        ProposalKind::Stale => "An item is out of date",
        ProposalKind::ProjectSummary => "Refresh a project's summary",
        ProposalKind::Page => "Keep a page",
        ProposalKind::SamePerson => "Two items are the same person",
    }
}

/// What an ask asks, in plain words: the question the card puts to the user.
#[must_use]
pub fn ask(surface: AskSurface) -> &'static str {
    match surface {
        AskSurface::Review => "Is this done?",
        AskSurface::Proposal => "A suggestion",
        AskSurface::Event => "Did this happen?",
        AskSurface::Fade => "Do you still want this?",
        AskSurface::Wait => "Any news on this?",
    }
}

/// The pages list's About cell, from the scope's own words: "About
/// you" on the me page, the topic, "Waiting on" the value, nothing beside a
/// free question's question — and `None` for the person and project scopes,
/// whose About is the item's title, which the list reads in one batch. The
/// owner's text rides in as data, escaped as everywhere. An exhaustive match:
/// a new scope variant does not compile until the list says what its About
/// cell holds.
#[must_use]
pub fn page_about(scope: &PageScope) -> Option<String> {
    match scope {
        PageScope::Me => Some("About you".to_string()),
        PageScope::Topic { topic } => Some(topic.as_str().to_string()),
        PageScope::WaitingOn { value } => Some(format!("Waiting on {value}")),
        PageScope::Query { .. } => Some(String::new()),
        PageScope::Person { .. } | PageScope::Project { .. } => None,
    }
}

/// The fixed sentence a press on something already closed flashes: the item was closed elsewhere, the press still closes its ask,
/// and nothing changed — the sentence says so, fixed, never the reply's text.
#[must_use]
pub fn taken_care_of() -> &'static str {
    "That was already taken care of; nothing changed."
}

/// What an accept with no run ended in (a): a note-only
/// proposal changed nothing, and the flash says so — the second fixed
/// sentence beside [`decision`].
#[must_use]
pub fn accepted_no_change() -> &'static str {
    "Accepted. There was nothing to change."
}

/// What a proposal press ended in, the flash's fixed words: plain sentences, no chat marks, each saying what happened.
#[must_use]
pub fn decision(outcome: DecisionOutcome) -> &'static str {
    match outcome {
        DecisionOutcome::Accepted => "Accepted. The change is made.",
        DecisionOutcome::Rejected => "Rejected. Nothing was changed.",
        DecisionOutcome::Later => "Not now. You will be asked again.",
        DecisionOutcome::OutOfDate => "This proposal is out of date; nothing was changed.",
        DecisionOutcome::AlreadyDecided => "This was already decided.",
    }
}

/// The fixed sentence a card press's flash carries: one per
/// [`CardAction`], never the reply's text — it names item titles, and a cookie
/// outlives the switch.
#[must_use]
pub fn card(action: CardAction) -> &'static str {
    match action {
        CardAction::Done => "Marked as done.",
        CardAction::NotNow => "Set aside.",
        CardAction::Drop => "Marked as not doing it.",
        CardAction::Someday => "Kept for someday.",
        CardAction::DropConfirmed => "Dropped.",
        CardAction::Wake => "It is active again.",
        CardAction::Background => "Left in the background.",
        CardAction::Happened => "Marked as happened.",
        CardAction::DidNotHappen => "Marked as did not happen.",
        CardAction::Moved => "Tell Letopis the new date.",
    }
}

/// What an item is, in sentence case.
#[must_use]
pub fn item_kind(kind: ItemKind) -> &'static str {
    match kind {
        ItemKind::Person => "Person",
        ItemKind::Project => "Project",
        ItemKind::Intention => "Intention",
        ItemKind::Task => "Task",
        ItemKind::Event => "Event",
        ItemKind::Decision => "Decision",
        ItemKind::Note => "Note",
        ItemKind::Thing => "Thing",
    }
}

/// Where an item stands, in sentence case.
#[must_use]
pub fn item_status(status: ItemStatus) -> &'static str {
    match status {
        ItemStatus::Open => "Open",
        ItemStatus::Done => "Done",
        ItemStatus::Achieved => "Achieved",
        ItemStatus::Dropped => "Dropped",
        ItemStatus::Considering => "Considering",
        ItemStatus::Decided => "Decided",
        ItemStatus::Superseded => "Superseded",
        ItemStatus::Scheduled => "Scheduled",
        ItemStatus::Happened => "Happened",
        ItemStatus::Cancelled => "Cancelled",
        ItemStatus::Owned => "Owned",
        ItemStatus::Lent => "Lent",
        ItemStatus::Broken => "Broken",
        ItemStatus::Sold => "Sold",
        ItemStatus::Gone => "Gone",
        ItemStatus::Removed => "Removed",
    }
}

/// The action word a status's one-press button carries: an exhaustive
/// match — every status has its words, and a new variant does not compile until
/// it has them. The button posts the status itself, never the title.
#[must_use]
pub fn status_action(status: ItemStatus) -> &'static str {
    match status {
        ItemStatus::Open => "Reopen",
        ItemStatus::Done => "Mark done",
        ItemStatus::Achieved => "Mark achieved",
        ItemStatus::Dropped => "Drop it",
        ItemStatus::Considering => "Consider again",
        ItemStatus::Decided => "Mark decided",
        ItemStatus::Superseded => "Mark replaced",
        ItemStatus::Scheduled => "Schedule again",
        ItemStatus::Happened => "It happened",
        ItemStatus::Cancelled => "Mark cancelled",
        ItemStatus::Owned => "Mark owned",
        ItemStatus::Lent => "Mark lent out",
        ItemStatus::Broken => "Mark broken",
        ItemStatus::Sold => "Mark sold",
        ItemStatus::Gone => "Mark gone",
        ItemStatus::Removed => "Remove it",
    }
}

/// The fixed sentence a status press's flash carries: plain and short,
/// never the item's title — the same place as [`status_action`], the second
/// exhaustive match on the status.
#[must_use]
pub fn status_result(status: ItemStatus) -> &'static str {
    match status {
        ItemStatus::Open => "Reopened.",
        ItemStatus::Done => "Marked done.",
        ItemStatus::Achieved => "Marked achieved.",
        ItemStatus::Dropped => "Dropped.",
        ItemStatus::Considering => "Under consideration again.",
        ItemStatus::Decided => "Marked decided.",
        ItemStatus::Superseded => "Marked replaced.",
        ItemStatus::Scheduled => "Scheduled again.",
        ItemStatus::Happened => "Marked as happened.",
        ItemStatus::Cancelled => "Marked cancelled.",
        ItemStatus::Owned => "Marked owned.",
        ItemStatus::Lent => "Marked lent out.",
        ItemStatus::Broken => "Marked broken.",
        ItemStatus::Sold => "Marked sold.",
        ItemStatus::Gone => "Marked gone.",
        ItemStatus::Removed => "Removed.",
    }
}

/// Where a settings key's effective value comes from.
#[must_use]
pub fn layer(layer: KeyLayer) -> &'static str {
    match layer {
        KeyLayer::File => "from the config file",
        KeyLayer::Db => "saved here",
        KeyLayer::Env => "from the environment",
    }
}

/// Where a plugin stands as the card's state tag: the first match
/// wins — a problem entry or an unreadable program is [`PluginState::Broken`],
/// files changed since the approval are [`PluginState::ProgramChanged`], no
/// stored approval is [`PluginState::NeedsApproval`], and then the stored
/// switch: [`PluginState::On`] or [`PluginState::Off`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginState {
    /// The program cannot be read, or the directory is not a usable plugin.
    Broken,
    /// The files changed since the approval; the user approves again.
    ProgramChanged,
    /// No approval is stored; the user approves first.
    NeedsApproval,
    /// Enabled and approved.
    On,
    /// Not enabled.
    Off,
}

/// Where a plugin stands, from its [`PluginView`] — first match wins:
/// problem or unreadable, then changed, then not approved, then the switch.
#[must_use]
pub fn plugin_state(plugin: &PluginView) -> PluginState {
    if plugin.problem.is_some() {
        return PluginState::Broken;
    }
    match plugin.approval {
        PluginApprovalState::Unreadable(_) => PluginState::Broken,
        PluginApprovalState::Changed => PluginState::ProgramChanged,
        PluginApprovalState::NotApproved => PluginState::NeedsApproval,
        PluginApprovalState::Approved if plugin.enabled => PluginState::On,
        PluginApprovalState::Approved => PluginState::Off,
    }
}

/// The state tag's words: an exhaustive match — a new state does not
/// compile until it has a tag. The page never compares text to find a state.
#[must_use]
pub fn plugin_state_label(state: PluginState) -> &'static str {
    match state {
        PluginState::Broken => "Broken",
        PluginState::ProgramChanged => "Program changed",
        PluginState::NeedsApproval => "Needs your approval",
        PluginState::On => "On",
        PluginState::Off => "Off",
    }
}

/// Where a message came from, in plain words: the
/// capture source as the user reads it, the words of [`CaptureSource`]'s own
/// comments — App is the web chat and the desktop helper, so "The app".
#[must_use]
pub fn capture_source(source: CaptureSource) -> &'static str {
    match source {
        CaptureSource::Discord => "Discord",
        CaptureSource::Telegram => "Telegram",
        CaptureSource::Cli => "Command line",
        CaptureSource::Import => "Import",
        CaptureSource::Api => "A connected app",
        CaptureSource::ApiNote => "A note from a connected app",
        CaptureSource::Plugin => "A plugin",
        CaptureSource::App => "The app",
    }
}

/// The label of a job kind, or `None` for a kind no constant names — the caller
/// shows the raw name in `code`. Job kinds are open: a plugin declares its own,
/// so this compares identifiers against [`JobKind`]'s constants, never the
/// owner's words.
#[must_use]
pub fn job(kind: &JobKind) -> Option<&'static str> {
    for (constant, label) in [
        (JobKind::process_capture(), "Processing a message"),
        (JobKind::check_capture(), "Checking a filing"),
        (JobKind::describe_images(), "Describing images"),
        (JobKind::embed(), "Computing embeddings"),
        (JobKind::export_vault(), "Exporting the vault"),
        (JobKind::tidy(), "Tidying up"),
        (JobKind::dream(), "Dreaming"),
        (JobKind::morning(), "Morning message"),
        (JobKind::evening_review(), "Evening review"),
        (JobKind::pricing_refresh(), "Refreshing model prices"),
        (JobKind::proposals(), "Offering proposals"),
        (JobKind::proposal_card(), "Sending a proposal card"),
        (JobKind::eval(), "Running the filing tests"),
        (JobKind::file_session(), "Filing a session"),
        (JobKind::plugin_job(), "A plugin job"),
    ] {
        if kind.as_str() == constant.as_str() {
            return Some(label);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::testutil::labels_hold;
    use super::*;

    /// Every run kind with its exact label: what the run did.
    #[test]
    fn every_run_kind_has_a_label() {
        labels_hold(
            &RunKind::ALL,
            &[
                (RunKind::Filing, "Filed a message"),
                (RunKind::Check, "Checked a filing"),
                (RunKind::Tidy, "Tidied up"),
                (RunKind::WordFix, "Fixed a word"),
                (RunKind::User, "Changed by you"),
                (RunKind::Answer, "Answered a question"),
                (RunKind::Import, "Imported"),
                (RunKind::Undo, "Undid something"),
                (RunKind::Page, "Updated a page"),
            ],
            run,
        );
    }

    /// Every passive kind with its exact label: the history page's
    /// kind select and its record lines read from the enum, none holds `_`.
    #[test]
    fn every_passive_kind_has_a_label() {
        labels_hold(
            &PassiveKind::ALL,
            &[
                (PassiveKind::Visit, "Visit"),
                (PassiveKind::File, "File"),
                (PassiveKind::Chat, "Chat"),
            ],
            passive_kind,
        );
    }

    /// Every proposal kind with its exact label: what the proposal asks.
    #[test]
    fn every_proposal_kind_has_a_label() {
        labels_hold(
            &ProposalKind::ALL,
            &[
                (ProposalKind::Link, "Link two items"),
                (ProposalKind::Contradiction, "Two facts contradict"),
                (ProposalKind::Stale, "An item is out of date"),
                (ProposalKind::ProjectSummary, "Refresh a project's summary"),
                (ProposalKind::Page, "Keep a page"),
                (ProposalKind::SamePerson, "Two items are the same person"),
            ],
            proposal,
        );
    }

    /// Every scope with its exact About words: the fixed words the
    /// pages list shows — the me page's "About you", the topic, "Waiting on"
    /// the value, nothing on a free question — and `None` for the scopes whose
    /// About is an item's title, which the list reads in one batch.
    #[test]
    fn every_page_scope_has_its_about_words() {
        use letopis_core::ids::ItemId;
        use letopis_core::item::Topic;
        let topic = Topic::parse("car").expect("a topic");
        assert_eq!(page_about(&PageScope::Me), Some("About you".to_string()));
        assert_eq!(
            page_about(&PageScope::Topic { topic }),
            Some("car".to_string())
        );
        assert_eq!(
            page_about(&PageScope::WaitingOn {
                value: "money".into()
            }),
            Some("Waiting on money".to_string())
        );
        assert_eq!(
            page_about(&PageScope::Query {
                text: "what about the car?".into()
            }),
            Some(String::new())
        );
        assert_eq!(
            page_about(&PageScope::Person {
                item: ItemId::new()
            }),
            None
        );
        assert_eq!(
            page_about(&PageScope::Project {
                item: ItemId::new()
            }),
            None
        );
    }

    /// Every ask surface with its exact label: the question the card asks.
    #[test]
    fn every_ask_surface_has_a_label() {
        labels_hold(
            &AskSurface::ALL,
            &[
                (AskSurface::Review, "Is this done?"),
                (AskSurface::Proposal, "A suggestion"),
                (AskSurface::Event, "Did this happen?"),
                (AskSurface::Fade, "Do you still want this?"),
                (AskSurface::Wait, "Any news on this?"),
            ],
            ask,
        );
    }

    /// Every decision outcome with its exact label: the flash's fixed words
    /// for a proposal press — plain sentences, no marks.
    #[test]
    fn every_decision_outcome_has_a_label() {
        labels_hold(
            &[
                DecisionOutcome::Accepted,
                DecisionOutcome::Rejected,
                DecisionOutcome::Later,
                DecisionOutcome::OutOfDate,
                DecisionOutcome::AlreadyDecided,
            ],
            &[
                (DecisionOutcome::Accepted, "Accepted. The change is made."),
                (DecisionOutcome::Rejected, "Rejected. Nothing was changed."),
                (DecisionOutcome::Later, "Not now. You will be asked again."),
                (
                    DecisionOutcome::OutOfDate,
                    "This proposal is out of date; nothing was changed.",
                ),
                (DecisionOutcome::AlreadyDecided, "This was already decided."),
            ],
            decision,
        );
    }

    /// Every card action with its exact label: the fixed sentence the card
    /// press's flash carries.
    #[test]
    fn every_card_action_has_a_label() {
        labels_hold(
            &[
                CardAction::Done,
                CardAction::NotNow,
                CardAction::Drop,
                CardAction::Someday,
                CardAction::DropConfirmed,
                CardAction::Wake,
                CardAction::Background,
                CardAction::Happened,
                CardAction::DidNotHappen,
                CardAction::Moved,
            ],
            &[
                (CardAction::Done, "Marked as done."),
                (CardAction::NotNow, "Set aside."),
                (CardAction::Drop, "Marked as not doing it."),
                (CardAction::Someday, "Kept for someday."),
                (CardAction::DropConfirmed, "Dropped."),
                (CardAction::Wake, "It is active again."),
                (CardAction::Background, "Left in the background."),
                (CardAction::Happened, "Marked as happened."),
                (CardAction::DidNotHappen, "Marked as did not happen."),
                (CardAction::Moved, "Tell Letopis the new date."),
            ],
            card,
        );
    }

    /// Every item kind with its exact label, in sentence case.
    #[test]
    fn every_item_kind_has_a_label() {
        labels_hold(
            &ItemKind::ALL,
            &[
                (ItemKind::Person, "Person"),
                (ItemKind::Project, "Project"),
                (ItemKind::Intention, "Intention"),
                (ItemKind::Task, "Task"),
                (ItemKind::Event, "Event"),
                (ItemKind::Decision, "Decision"),
                (ItemKind::Note, "Note"),
                (ItemKind::Thing, "Thing"),
            ],
            item_kind,
        );
    }

    /// Every item status with its exact label, in sentence case.
    #[test]
    fn every_item_status_has_a_label() {
        labels_hold(
            &ItemStatus::ALL,
            &[
                (ItemStatus::Open, "Open"),
                (ItemStatus::Done, "Done"),
                (ItemStatus::Achieved, "Achieved"),
                (ItemStatus::Dropped, "Dropped"),
                (ItemStatus::Considering, "Considering"),
                (ItemStatus::Decided, "Decided"),
                (ItemStatus::Superseded, "Superseded"),
                (ItemStatus::Scheduled, "Scheduled"),
                (ItemStatus::Happened, "Happened"),
                (ItemStatus::Cancelled, "Cancelled"),
                (ItemStatus::Owned, "Owned"),
                (ItemStatus::Lent, "Lent"),
                (ItemStatus::Broken, "Broken"),
                (ItemStatus::Sold, "Sold"),
                (ItemStatus::Gone, "Gone"),
                (ItemStatus::Removed, "Removed"),
            ],
            item_status,
        );
    }

    /// Every item status with its exact action word: the one-press
    /// button's words, none holds `_`, none repeats.
    #[test]
    fn every_status_action_has_a_label() {
        labels_hold(
            &ItemStatus::ALL,
            &[
                (ItemStatus::Open, "Reopen"),
                (ItemStatus::Done, "Mark done"),
                (ItemStatus::Achieved, "Mark achieved"),
                (ItemStatus::Dropped, "Drop it"),
                (ItemStatus::Considering, "Consider again"),
                (ItemStatus::Decided, "Mark decided"),
                (ItemStatus::Superseded, "Mark replaced"),
                (ItemStatus::Scheduled, "Schedule again"),
                (ItemStatus::Happened, "It happened"),
                (ItemStatus::Cancelled, "Mark cancelled"),
                (ItemStatus::Owned, "Mark owned"),
                (ItemStatus::Lent, "Mark lent out"),
                (ItemStatus::Broken, "Mark broken"),
                (ItemStatus::Sold, "Mark sold"),
                (ItemStatus::Gone, "Mark gone"),
                (ItemStatus::Removed, "Remove it"),
            ],
            status_action,
        );
    }

    /// Every item status with its exact flash sentence: the success
    /// text of a one-press status, fixed, without the title.
    #[test]
    fn every_status_result_has_a_label() {
        labels_hold(
            &ItemStatus::ALL,
            &[
                (ItemStatus::Open, "Reopened."),
                (ItemStatus::Done, "Marked done."),
                (ItemStatus::Achieved, "Marked achieved."),
                (ItemStatus::Dropped, "Dropped."),
                (ItemStatus::Considering, "Under consideration again."),
                (ItemStatus::Decided, "Marked decided."),
                (ItemStatus::Superseded, "Marked replaced."),
                (ItemStatus::Scheduled, "Scheduled again."),
                (ItemStatus::Happened, "Marked as happened."),
                (ItemStatus::Cancelled, "Marked cancelled."),
                (ItemStatus::Owned, "Marked owned."),
                (ItemStatus::Lent, "Marked lent out."),
                (ItemStatus::Broken, "Marked broken."),
                (ItemStatus::Sold, "Marked sold."),
                (ItemStatus::Gone, "Marked gone."),
                (ItemStatus::Removed, "Removed."),
            ],
            status_result,
        );
    }

    /// Every settings layer with its exact label: where the key's value lives.
    #[test]
    fn every_layer_has_a_label() {
        labels_hold(
            &[KeyLayer::File, KeyLayer::Db, KeyLayer::Env],
            &[
                (KeyLayer::File, "from the config file"),
                (KeyLayer::Db, "saved here"),
                (KeyLayer::Env, "from the environment"),
            ],
            layer,
        );
    }

    /// A plugin in the given state, for the state tests.
    fn plugin_with(
        approval: PluginApprovalState,
        enabled: bool,
        problem: Option<&str>,
    ) -> PluginView {
        PluginView {
            name: "alpha".into(),
            version: Some("1.0".into()),
            enabled,
            approval,
            secrets: Vec::new(),
            network: Vec::new(),
            jobs: Vec::new(),
            problem: problem.map(str::to_string),
        }
    }

    /// Every plugin state with its exact tag words: the card's state
    /// tag reads this match, never a text comparison.
    #[test]
    fn every_plugin_state_has_a_label() {
        labels_hold(
            &[
                PluginState::Broken,
                PluginState::ProgramChanged,
                PluginState::NeedsApproval,
                PluginState::On,
                PluginState::Off,
            ],
            &[
                (PluginState::Broken, "Broken"),
                (PluginState::ProgramChanged, "Program changed"),
                (PluginState::NeedsApproval, "Needs your approval"),
                (PluginState::On, "On"),
                (PluginState::Off, "Off"),
            ],
            plugin_state_label,
        );
    }

    /// The first match wins: problem or unreadable first, then
    /// changed, then not approved, then the stored switch.
    #[test]
    fn plugin_state_takes_the_first_match() {
        assert_eq!(
            plugin_state(&plugin_with(
                PluginApprovalState::Approved,
                true,
                Some("skipped")
            )),
            PluginState::Broken
        );
        assert_eq!(
            plugin_state(&plugin_with(
                PluginApprovalState::Unreadable("io".into()),
                false,
                None
            )),
            PluginState::Broken
        );
        assert_eq!(
            plugin_state(&plugin_with(PluginApprovalState::Changed, true, None)),
            PluginState::ProgramChanged
        );
        assert_eq!(
            plugin_state(&plugin_with(PluginApprovalState::NotApproved, true, None)),
            PluginState::NeedsApproval
        );
        assert_eq!(
            plugin_state(&plugin_with(PluginApprovalState::Approved, true, None)),
            PluginState::On
        );
        assert_eq!(
            plugin_state(&plugin_with(PluginApprovalState::Approved, false, None)),
            PluginState::Off
        );
    }

    /// Every known job kind with its exact label, and none holds `_`; a kind no
    /// constant names has none — the page shows its raw name in `code`.
    #[test]
    fn every_job_constant_has_a_label() {
        let pairs = [
            (JobKind::process_capture(), "Processing a message"),
            (JobKind::check_capture(), "Checking a filing"),
            (JobKind::describe_images(), "Describing images"),
            (JobKind::embed(), "Computing embeddings"),
            (JobKind::export_vault(), "Exporting the vault"),
            (JobKind::tidy(), "Tidying up"),
            (JobKind::dream(), "Dreaming"),
            (JobKind::morning(), "Morning message"),
            (JobKind::evening_review(), "Evening review"),
            (JobKind::pricing_refresh(), "Refreshing model prices"),
            (JobKind::proposals(), "Offering proposals"),
            (JobKind::proposal_card(), "Sending a proposal card"),
            (JobKind::eval(), "Running the filing tests"),
            (JobKind::file_session(), "Filing a session"),
            (JobKind::plugin_job(), "A plugin job"),
        ];
        let mut seen: Vec<&str> = Vec::new();
        for (kind, expected) in &pairs {
            assert_eq!(job(kind), Some(*expected), "{kind}");
            assert!(!expected.contains('_'), "{kind}: {expected}");
            assert!(!seen.contains(expected), "repeated: {expected}");
            seen.push(expected);
        }
        assert_eq!(seen.len(), pairs.len());
        assert_eq!(job(&JobKind("weird_kind".to_string())), None);
    }

    /// Every capture source with its exact label: the
    /// words of the enum's own comments — App is the web chat and the desktop
    /// helper, so "The app", not "This website".
    #[test]
    fn every_capture_source_has_a_label() {
        labels_hold(
            &[
                CaptureSource::Discord,
                CaptureSource::Telegram,
                CaptureSource::Cli,
                CaptureSource::Import,
                CaptureSource::Api,
                CaptureSource::ApiNote,
                CaptureSource::Plugin,
                CaptureSource::App,
            ],
            &[
                (CaptureSource::Discord, "Discord"),
                (CaptureSource::Telegram, "Telegram"),
                (CaptureSource::Cli, "Command line"),
                (CaptureSource::Import, "Import"),
                (CaptureSource::Api, "A connected app"),
                (CaptureSource::ApiNote, "A note from a connected app"),
                (CaptureSource::Plugin, "A plugin"),
                (CaptureSource::App, "The app"),
            ],
            capture_source,
        );
    }
}
