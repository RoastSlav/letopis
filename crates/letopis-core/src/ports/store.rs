//! Persistence ports, implemented by `letopis-store` (and in memory by the testkit).

use crate::change::{AppliedRun, ChangeRecord, ChangeSet, Relation, UndoTarget};
use crate::collection::Collection;
use crate::error::StoreError;
use crate::ids::{CaptureId, CollectionId, ItemId, PageId, PreferenceId, ProposalId};
use crate::item::{Item, ItemKind, Sensitivity, Topic};
use crate::pages::{KnowledgePage, PageScope};
use crate::prefs::{Preference, VocabularyEntry};
use crate::proposal::{
    AcceptOutcome, NewProposal, Proposal, ProposalKind, ProposalRate, ProposalState,
};
use crate::review::ReviewState;
use async_trait::async_trait;
use jiff::Timestamp;

/// Filters for listing items. Every field narrows the result; the default lists live items
/// (not removed, not done/dropped), dormant ones included.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ItemQuery {
    /// Only these kinds.
    pub kinds: Vec<ItemKind>,
    /// Only items in this project.
    pub project: Option<ItemId>,
    /// Only items for or about this person.
    pub person: Option<ItemId>,
    /// Only items for **any** of these people (OR across them); empty means no filter
    /// of its own: the person pages read the items about
    /// all the people in one query instead of one read of every live item.
    pub persons: Vec<ItemId>,
    /// Only items that came from this capture (the `item_captures` link): the items a
    /// capture just filed, which the answer step always shows.
    pub capture: Option<CaptureId>,
    /// Only items with this topic.
    pub topic: Option<Topic>,
    /// Only items with **any** of these topics (OR across them); empty means no topic
    /// filter of its own. [`topic`] stays the single-topic form — when both are set, an
    /// item must satisfy both. The nudge uses it to look up its candidates in one
    /// bounded query instead of one per topic.
    pub topics: Vec<Topic>,
    /// Leave out dormant items.
    pub awake_only: bool,
    /// Include finished and removed items too.
    pub include_closed: bool,
    /// Leave out the items marked `removed` (the state a deleted item keeps; never a
    /// hard delete). Applied in the query itself, before the limit, so a page of removed
    /// items cannot fill the read and hide the older ones behind it.
    pub without_removed: bool,
    /// Only items updated at or after this time.
    pub updated_since: Option<Timestamp>,
    /// Only items updated before this time (exclusive).
    pub updated_before: Option<Timestamp>,
    /// Only items waiting on exactly this condition (trimmed compare): the money
    /// page's scope and the waiting-on signals.
    pub waiting_on: Option<String>,
    /// Only items with this sensitivity: applied in the query itself,
    /// before the limit, like the other filters.
    pub sensitivity: Option<Sensitivity>,
    /// Only items that have a `waiting_on` value (non-blank after trim): the
    /// waiting list reads them bounded instead of scanning every open intention and
    /// task.
    pub has_waiting_on: bool,
    /// Only items that are dormant **or** were last updated before this time — the
    /// candidates a nudge could mention at all: without it, the topic
    /// query's `LIMIT` fills with the freshest items, exactly the ones no nudge may take.
    pub stale_or_dormant_before: Option<Timestamp>,
    /// At most this many, newest first (0 = no limit).
    pub limit: u32,
    /// Skip this many before the limit; 0 = none.
    pub offset: u32,
}

/// Reading items.
#[async_trait]
pub trait ItemRead: Send + Sync {
    /// One item, whatever its status.
    async fn item(&self, id: ItemId) -> Result<Option<Item>, StoreError>;
    /// Several items, in the order asked, skipping unknown ids.
    async fn items_by_id(&self, ids: &[ItemId]) -> Result<Vec<Item>, StoreError>;
    /// Items matching a query, newest update first.
    async fn list_items(&self, query: &ItemQuery) -> Result<Vec<Item>, StoreError>;
    /// The bodies of items in **any** status whose body contains `needle` — a plain
    /// substring compare (`strpos`), `%` and `_` among them — in id order: the import's
    /// rerun read for the footer ids it must skip.
    async fn bodies_containing(&self, needle: &str) -> Result<Vec<String>, StoreError>;
    /// How many **live** items there are: the one rule the default
    /// [`list_items`](Self::list_items) keeps — every item not finished or removed,
    /// dormant ones included — counted; the `/status` number, without reading the rows.
    async fn count_live_items(&self) -> Result<u32, StoreError>;
    /// Every topic in use on live items, with how many items have it, most used first, then
    /// by name.
    async fn topics(&self) -> Result<Vec<(Topic, u32)>, StoreError>;
    /// Like [`topics`], but with `include_sensitive` false counts only items whose
    /// `sensitivity` is `Normal`; true is the same as [`topics`]. A topic with no
    /// non-sensitive live item is absent.
    async fn topics_visible(
        &self,
        include_sensitive: bool,
    ) -> Result<Vec<(Topic, u32)>, StoreError>;
    /// The waiting conditions in use on live items, with how many items wait on each,
    /// most used first, then by name, at most `limit`: the filing
    /// context shows them so the model reuses a condition instead of splitting a scope
    /// with a near variant. Trimmed compare, blank conditions left out.
    async fn waiting_on_values(&self, limit: u32) -> Result<Vec<(String, u32)>, StoreError>;
    /// The current (not removed) links of an item, in both directions.
    async fn links(&self, item: ItemId) -> Result<Vec<LinkInfo>, StoreError>;
    /// Every current (not removed) link with either end in `items`, each once, in the
    /// order [`links`](Self::links) uses — the batched read where a caller needs the
    /// links of a whole set (the vault export, the answer hop) at once. An empty
    /// `items` gives nothing.
    async fn links_of(&self, items: &[ItemId]) -> Result<Vec<LinkInfo>, StoreError>;
    /// Every collection with how many items are in it, most members first, then by name.
    async fn collections(&self) -> Result<Vec<(Collection, u32)>, StoreError>;
    /// The items of one collection, oldest membership first.
    async fn collection_items(&self, id: CollectionId) -> Result<Vec<ItemId>, StoreError>;
    /// The collections an item sits in, oldest first.
    async fn collections_of(&self, item: ItemId) -> Result<Vec<Collection>, StoreError>;
}

/// One link as seen from an item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinkInfo {
    /// How they relate (read from `from` to `to`).
    pub relation: Relation,
    /// The source item.
    pub from: ItemId,
    /// The target item.
    pub to: ItemId,
}

/// The only way knowledge changes.
#[async_trait]
pub trait KnowledgeWrite: Send + Sync {
    /// Validates and applies a change set atomically, recording every operation in the change
    /// log with the item's before-image. Nothing is written when any operation fails. Updates
    /// to a `Confirmed` item from a model run (`Filing`, `Check`, `Tidy`) are refused with
    /// `Conflict`.
    async fn apply(&self, set: ChangeSet, at: Timestamp) -> Result<AppliedRun, StoreError>;
    /// Applies a change set only while every listed page is still at the version the
    /// caller read it at: in one transaction the set's item rows are locked, then
    /// the listed pages in id order, and each page's version is compared against
    /// `pages`. Nothing is written for an unknown page (`NotFound` for `page <id>`)
    /// or one whose version moved (`Conflict` for `page <id> changed since it was
    /// read`); otherwise the set applies like [`Self::apply`]. A caller that read a
    /// page, had the model work and is about to write over what it read uses this,
    /// so a change that landed in between is refused instead of overwritten.
    async fn apply_if_unchanged(
        &self,
        set: ChangeSet,
        pages: &[(PageId, u32)],
        at: Timestamp,
    ) -> Result<AppliedRun, StoreError>;
    /// Undoes a change or a whole run, newest row first: updated and retagged items get their
    /// before-image back, created items become `Removed`, links the run added are removed, and
    /// collections the run created (with their memberships) are deleted. Undoing a page create
    /// deletes the page; undoing a page update restores its before-image. Undoing a `SetOwner`
    /// writes the user marker back from its before-image, clearing it when the undone set made
    /// the user. Items the undo removed are retracted from page blocks citing them.
    /// Undo also takes back the evidence a reverted or re-applied update added: a capture
    /// stays attached while the log holds a run of it in effect, and comes off when none does.
    /// The undo is itself a run of kind `Undo` whose rows (one per restored item, with the
    /// item's state before the undo as their before-image) appear in the change log, and the
    /// undone rows get `undone_at`. Undoing something already undone is a `Conflict`. Returns
    /// the rows that were undone.
    async fn undo(
        &self,
        target: UndoTarget,
        at: Timestamp,
    ) -> Result<Vec<ChangeRecord>, StoreError>;
}

/// Reading standing pages: Letopis's own derived views — a standing question
/// plus the scope it answers over. Writes are not here: a page changes only through
/// [`KnowledgeWrite::apply`] as a `page` run, logged and undoable like any change, and blocks are retracted in code when the items behind them die.
///
/// Every read returns a page whose `sensitivity` is **worked out**, not only the one
/// stored: the strictest of the stored level, the current level of the
/// scope's person or project, and the current levels of every item the page's
/// sections cite — a raise and a lowering both show at once, and an old row is right
/// without a refresh. A removed item still counts — its name may still be in the
/// question — and only an id the store has no row for counts as nothing. A page that
/// names no item takes its stored level alone.
///
/// The undo, the redo and the change log's before-images keep the **stored** level, so
/// an undo puts back what was there. A writer that passes on a page it read — the
/// refresh, the archive, a proposal — stores the level the read worked out, so a later
/// lowering of an item does not lower that page.
#[async_trait]
pub trait PageRead: Send + Sync {
    /// One page, `None` when the id is unknown.
    async fn page(&self, id: PageId) -> Result<Option<KnowledgePage>, StoreError>;
    /// The page holding this scope, `None` when there is none: one page per scope, so
    /// a proposal whose scope overlaps an existing page extends it instead of adding
    /// a second one.
    async fn page_by_scope(&self, scope: &PageScope) -> Result<Option<KnowledgePage>, StoreError>;
    /// Every page, or only the live ones when `include_archived` is false, newest
    /// update first.
    async fn list_pages(&self, include_archived: bool) -> Result<Vec<KnowledgePage>, StoreError>;
}

/// Learned preferences.
#[async_trait]
pub trait PreferenceRepo: Send + Sync {
    /// Active preferences, oldest first.
    async fn active_preferences(&self) -> Result<Vec<Preference>, StoreError>;
    /// Adds one.
    async fn add_preference(
        &self,
        text: &str,
        capture: Option<CaptureId>,
        at: Timestamp,
    ) -> Result<Preference, StoreError>;
    /// Turns one off (`/forget`).
    async fn deactivate_preference(&self, id: PreferenceId) -> Result<(), StoreError>;
}

/// The personal vocabulary.
#[async_trait]
pub trait VocabularyRepo: Send + Sync {
    /// Every entry, oldest first.
    async fn vocabulary(&self) -> Result<Vec<VocabularyEntry>, StoreError>;
    /// Adds an entry; adding the same `heard` again replaces its `right`.
    async fn add_vocabulary(
        &self,
        entry: &VocabularyEntry,
        at: Timestamp,
    ) -> Result<(), StoreError>;
    /// Removes the entry whose `heard` matches (any case); true when a row went. Text
    /// already rewritten by the fix is not changed back.
    async fn remove_vocabulary(&self, heard: &str) -> Result<bool, StoreError>;
}

/// Review bookkeeping per item: how often shown and skipped, snooze and
/// background. Not knowledge: never in the change log, not undone by `undo`. Every write
/// needs the item to exist; the memory store answers `NotFound` for an unknown item, and
/// the Postgres store fails on the foreign key — except `mark_nudged`, which answers
/// `NotFound` too.
#[async_trait]
pub trait ReviewRepo: Send + Sync {
    /// The state of each item, in the order asked; items with no row yet come back with the
    /// default (all zero, not snoozed, not background).
    async fn review_states(&self, items: &[ItemId]) -> Result<Vec<ReviewState>, StoreError>;
    /// Counts one more showing for each item — a repeated id in one batch counts once — and
    /// sets `last_shown` to `at`.
    async fn mark_shown(&self, items: &[ItemId], at: Timestamp) -> Result<(), StoreError>;
    /// Counts one more skip and returns the new count.
    async fn mark_skipped(&self, item: ItemId, at: Timestamp) -> Result<u32, StoreError>;
    /// Forgets the skip count (the item was answered, or its rhythm otherwise changed).
    async fn reset_skips(&self, item: ItemId, at: Timestamp) -> Result<(), StoreError>;
    /// Hides the item from reviews until `until`; afterwards its rhythm resumes.
    /// `at` is the write's own time (rule R14): the row's `updated_at`, never the future
    /// `until`.
    async fn snooze(&self, item: ItemId, until: Timestamp, at: Timestamp)
    -> Result<(), StoreError>;
    /// Sets or clears the background flag: "Not now" on an old item means "lower its priority
    /// for good".
    async fn set_background(&self, item: ItemId, on: bool, at: Timestamp)
    -> Result<(), StoreError>;
    /// Stamps `nudged_at` with `at`: Bayun mentioned the item once in a receipt because a
    /// capture touched it. Bookkeeping like the rest: never in the change log.
    async fn mark_nudged(&self, item: ItemId, at: Timestamp) -> Result<(), StoreError>;
}

/// One item's mention stats: how many times it has been mentioned, and when
/// the latest mention was.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MentionStat {
    /// The item.
    pub item: ItemId,
    /// How many mentions it has.
    pub count: u32,
    /// When the latest mention was.
    pub latest: Timestamp,
}

/// Mentions: the record of items talked about or repeated — the filing
/// step's `repeats` verdict writes one. Bookkeeping like the review state: never in the
/// change log, never undone. The recall boosts read the count and the latest time
/// (evidence ±5%, recency from the latest mention).
#[async_trait]
pub trait MentionRepo: Send + Sync {
    /// Records one mention of `item` from `capture`, at `at`. An unknown item is
    /// [`StoreError::NotFound`] — both stores check before writing, like `mark_nudged`.
    async fn add_mention(
        &self,
        item: ItemId,
        capture: Option<CaptureId>,
        at: Timestamp,
    ) -> Result<(), StoreError>;
    /// The mention stats of the items that have any, one row per item, in the order
    /// asked; items without a mention do not come back (the caller treats a missing
    /// row as zero mentions).
    async fn mention_stats(&self, items: &[ItemId]) -> Result<Vec<MentionStat>, StoreError>;
}

/// A search request.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SearchQuery {
    /// Words to match (full text, short names like "LG" kept).
    pub text: String,
    /// A query vector, when embeddings are available.
    pub embedding: Option<Vec<f32>>,
    /// Only these kinds (empty = all).
    pub kinds: Vec<ItemKind>,
    /// Only items with this topic: the items-list search keeps the topic
    /// filter of the plain list.
    pub topic: Option<Topic>,
    /// Include finished and removed items.
    pub include_closed: bool,
    /// Leave out the items marked `removed`, like [`ItemQuery::without_removed`]:
    /// applied in the query itself, before the limit, so a page of removed items cannot
    /// fill the search and hide the older ones behind it.
    pub without_removed: bool,
    /// Only items whose sensitivity is `Normal`: the items-list search with the
    /// session's switch off — a sensitive item is never matched, so neither listed nor
    /// counted. Applied like the other filters, before the limit.
    pub normal_only: bool,
    /// At most this many.
    pub limit: u32,
    /// Only items stated at or after this time, inclusive: any of the item's captures
    /// was said in the window; an item with no capture uses its `updated_at`. Set from
    /// the `look_up` tool's `since` date.
    pub since: Option<Timestamp>,
    /// The same, exclusive end.
    pub until: Option<Timestamp>,
}

/// One search result.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SearchHit {
    /// The item.
    pub item: ItemId,
    /// Higher is better; only comparable within one result list.
    pub score: f32,
}

/// Search over items.
#[async_trait]
pub trait Search: Send + Sync {
    /// Items matching the query, best first. Text and vector results are merged.
    async fn search_items(&self, query: &SearchQuery) -> Result<Vec<SearchHit>, StoreError>;
    /// Live (not finished, not removed) items whose newest vector with the query's
    /// dimension has cosine similarity of at least `min_similarity` to `embedding`, best
    /// first (ties by the item's last update, then id, both descending — the order the
    /// search arms use), at most `limit` (0 = no cap). Vectors of another dimension never
    /// count. Unlike [`SearchHit::score`], the similarity is a real relevance measure, so a
    /// floor can sit on it.
    async fn similar_items(
        &self,
        embedding: &[f32],
        min_similarity: f32,
        limit: u32,
    ) -> Result<Vec<(ItemId, f32)>, StoreError>;
    /// Stores an item's vector for an embedding model, replacing an older one, only
    /// while the item's text is still `text` — the text the vector was made from
    /// (`title + "\n" + body`): an embed job that read old text stores nothing and the
    /// item stays listed. An unknown item is [`StoreError::NotFound`].
    async fn set_embedding(
        &self,
        item: ItemId,
        model: &str,
        text: &str,
        vector: &[f32],
    ) -> Result<(), StoreError>;
    /// Live items with sensitivity `normal` that have no vector for `model`, or whose
    /// vector is older than their last update, with the text to embed (title and body).
    /// `Sensitive` items never come back: their text must not reach the embeddings
    /// endpoint, and filtering here (not in the caller) keeps them from starving
    /// the batch loop.
    async fn needs_embedding(
        &self,
        model: &str,
        limit: u32,
    ) -> Result<Vec<(ItemId, String)>, StoreError>;
}

/// Small key–value state: JSON values by key, in the `kv` table. Bookkeeping that is
/// not knowledge — the dream run's watermark and night reports — lives here:
/// never in the change log, never undone.
#[async_trait]
pub trait KvStore: Send + Sync {
    /// The value under `key`, `None` when there is none.
    async fn kv_get(&self, key: &str) -> Result<Option<serde_json::Value>, StoreError>;
    /// The values of the `keys` that exist, in any order; a key with no value is left
    /// out, each existing key comes back **once** even when asked twice, an empty
    /// `keys` gives nothing. The batched read where a caller needs several keys at
    /// once (the conversation's about-records).
    async fn kv_get_many(
        &self,
        keys: &[String],
    ) -> Result<Vec<(String, serde_json::Value)>, StoreError>;
    /// Stores `value` under `key`, replacing any value already there.
    async fn kv_set(&self, key: &str, value: &serde_json::Value) -> Result<(), StoreError>;
    /// Removes `key`; a key that is not there is not an error.
    async fn kv_delete(&self, key: &str) -> Result<(), StoreError>;
    /// Every key that starts with `prefix`, sorted (ISO dates in keys sort
    /// lexicographically, which is chronological).
    async fn kv_keys(&self, prefix: &str) -> Result<Vec<String>, StoreError>;
}

/// Proposals: the dreaming findings the user decides through a Discord
/// card. Bookkeeping like the review state — never in the change log, never undone —
/// but the change set of an accepted proposal is applied through
/// [`KnowledgeWrite::apply`] as a user run, so it is logged and undoable.
#[async_trait]
pub trait ProposalRepo: Send + Sync {
    /// Adds a proposal in state `Open`, created at `at`. Invalid input is
    /// [`StoreError::Invalid`]. A second live proposal with the same kind and the same
    /// sorted evidence set — one that is `Open`, `Deferred` or `Rejected` — is
    /// [`StoreError::Conflict`]: a rejected idea is never offered again. An `Accepted` proposal does not block: its change is already applied.
    async fn add_proposal(
        &self,
        proposal: NewProposal,
        at: Timestamp,
    ) -> Result<Proposal, StoreError>;
    /// The proposals to offer at `now`, oldest first, at most `limit`: every `Open`
    /// one, plus the `Deferred` ones whose deferral is at least
    /// [`DEFERRED_AGAIN`](crate::proposal::DEFERRED_AGAIN) old — "Not now" re-offers
    /// after 7 days. `Accepted`, `Rejected` and `Stale` proposals never come back.
    async fn open_proposals(&self, limit: u32, now: Timestamp)
    -> Result<Vec<Proposal>, StoreError>;
    /// The undecided proposals of one kind, oldest first: every `Open`
    /// one and every `Deferred` one, **whether its re-offer wait is due or not**.
    /// [`open_proposals`](Self::open_proposals) hides a deferred card whose week is not
    /// up yet — a project would look like it carries no card, and the dreaming modules
    /// would work over it again for nothing — so this query sees both. A bookkeeping
    /// read: no decision happens here. `Accepted`, `Rejected` and `Stale` proposals are
    /// decided and never come back through it.
    async fn undecided_proposals(&self, kind: ProposalKind) -> Result<Vec<Proposal>, StoreError>;
    /// The proposals of one kind and state that are **about** the given scopes or items:
    /// those whose change holds a `CreatePage` with one of `scopes`, or whose evidence
    /// holds one of `items`. A proposal matching both comes back once. Oldest first
    /// (`created_at`). Scopes are compared by their JSON form — the same equality as
    /// [`PageScope::scope_key`] — never by their text; the id and text inputs are plain
    /// text, `%` and `_` among them. Both inputs empty: nothing is asked and nothing
    /// comes back. The bounded read the nightly screening uses: the rows behind a kind
    /// and state only grow, the candidates it screens tonight do not. A bookkeeping
    /// read: no decision happens here.
    async fn proposals_about(
        &self,
        kind: ProposalKind,
        state: ProposalState,
        scopes: &[PageScope],
        items: &[ItemId],
    ) -> Result<Vec<Proposal>, StoreError>;
    /// One proposal, `None` when the id is unknown.
    async fn get_proposal(&self, id: ProposalId) -> Result<Option<Proposal>, StoreError>;
    /// Decides a decidable proposal: sets `state` and `decided_at` to `at`, returning
    /// the proposal as stored. Decidable means `Open`, or `Deferred` past its 7-day
    /// wait (a re-offered "Not now" stays decidable); a `Deferred` one goes `Stale`
    /// whatever its wait — the nightly scan closes an old card without waiting out
    /// the week. A proposal that
    /// is no longer decidable — a second press, an old card — is
    /// [`StoreError::Conflict`]; an unknown id is [`StoreError::NotFound`].
    async fn decide_proposal(
        &self,
        id: ProposalId,
        state: ProposalState,
        at: Timestamp,
    ) -> Result<Proposal, StoreError>;
    /// Accepts a proposal in **one transaction**: the decidable check,
    /// the stale check, the state update to `Accepted` and the apply of `set` all
    /// happen together — a failed apply rolls back and leaves the proposal decidable,
    /// and a second press cannot double-apply. `at` is the decision time (recorded and
    /// used for the run); `now` the reference for the deferred re-check. An empty set
    /// (a note-only proposal) decides without writing a run
    /// ([`AcceptOutcome::Noted`]). An evidence or target item that moved on since the
    /// proposal was made makes it `Stale` instead, with nothing applied
    /// ([`AcceptOutcome::Stale`]). A proposal that is no longer decidable is
    /// [`AcceptOutcome::NotDecidable`], not a [`StoreError::Conflict`]: a Conflict
    /// from the apply itself (a unique index, a duplicate collection) stays an error.
    async fn accept_proposal(
        &self,
        id: ProposalId,
        set: ChangeSet,
        at: Timestamp,
        now: Timestamp,
    ) -> Result<AcceptOutcome, StoreError>;
    /// Accept/reject counts per proposal kind (`/quality`): the decided ones
    /// by outcome, the `Open` and `Deferred` ones as undecided. `Stale` proposals
    /// count in none of them.
    async fn proposal_rates(&self) -> Result<Vec<ProposalRate>, StoreError>;
}
