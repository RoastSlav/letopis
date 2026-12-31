//! Items: the pieces of knowledge.

use crate::error::DomainError;
use crate::ids::{CaptureId, ItemId};
use crate::repeat::{Repeat, validate_repeat};
use jiff::Timestamp;
use jiff::civil::{Date, Time};
use serde::{Deserialize, Serialize};
use std::fmt;

mod topic;

pub use topic::Topic;

/// Longest allowed title, in characters.
pub const MAX_TITLE_CHARS: usize = 120;
/// Most topics one item may have.
pub const MAX_TOPICS: usize = 3;

/// What an item is. Bayun acts on intentions, tasks, events and decisions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemKind {
    /// Someone the user knows.
    Person,
    /// A long-running effort, or a collection the tidy pass created.
    Project,
    /// Something the user wants or means to do that is not one step yet.
    Intention,
    /// One concrete step.
    Task,
    /// Something that happens at a time.
    Event,
    /// A choice, with its reason.
    Decision,
    /// Information to keep. Never used for something the user may act on.
    Note,
    /// Something the user has: a device, a tool, a possession. Bayun does
    /// not follow up on things — they are stored and shown like notes, with their
    /// specs, price and dates.
    Thing,
}

impl ItemKind {
    /// Every kind, in a stable order.
    pub const ALL: [ItemKind; 8] = [
        Self::Person,
        Self::Project,
        Self::Intention,
        Self::Task,
        Self::Event,
        Self::Decision,
        Self::Note,
        Self::Thing,
    ];

    /// The name used in prompts, the database and the vault.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Person => "person",
            Self::Project => "project",
            Self::Intention => "intention",
            Self::Task => "task",
            Self::Event => "event",
            Self::Decision => "decision",
            Self::Note => "note",
            Self::Thing => "thing",
        }
    }

    /// Parses [`ItemKind::as_str`] output.
    pub fn parse(s: &str) -> Result<Self, DomainError> {
        Self::ALL
            .into_iter()
            .find(|k| k.as_str() == s)
            .ok_or_else(|| DomainError::invalid("kind", format!("unknown kind {s:?}")))
    }

    /// Whether Bayun brings this kind back (follow-ups, reviews, anchors).
    pub fn actionable(self) -> bool {
        matches!(
            self,
            Self::Intention | Self::Task | Self::Event | Self::Decision
        )
    }

    /// The statuses this kind may have. The first one is the default for new items.
    pub fn statuses(self) -> &'static [ItemStatus] {
        use ItemStatus::*;
        match self {
            Self::Intention => &[Open, Achieved, Dropped, Removed],
            Self::Task => &[Open, Done, Dropped, Removed],
            Self::Decision => &[Decided, Considering, Superseded, Removed],
            Self::Event => &[Scheduled, Happened, Cancelled, Removed],
            Self::Person | Self::Project | Self::Note => &[Open, Done, Removed],
            Self::Thing => &[Owned, Lent, Broken, Sold, Gone, Removed],
        }
    }

    /// The status a new item of this kind gets.
    pub fn default_status(self) -> ItemStatus {
        self.statuses()[0]
    }
}

impl fmt::Display for ItemKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Lifecycle status. Which values are allowed depends on the kind ([`ItemKind::statuses`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemStatus {
    /// Still current.
    Open,
    /// A task finished, or a project or note no longer current.
    Done,
    /// An intention fulfilled.
    Achieved,
    /// Let go on purpose. Kept in history and search.
    Dropped,
    /// A decision still being weighed.
    Considering,
    /// A decision made.
    Decided,
    /// A decision replaced by a newer one (kept as history, Principle 4).
    Superseded,
    /// An event in the future.
    Scheduled,
    /// An event that took place.
    Happened,
    /// An event that won't happen.
    Cancelled,
    /// A thing the user has. The default status for [`ItemKind::Thing`].
    Owned,
    /// A thing the user gave to someone for a while.
    Lent,
    /// A thing that stopped working.
    Broken,
    /// A thing the user got rid of by selling it. Kept for history and undo.
    Sold,
    /// A thing the user no longer has and did not sell (lost, thrown away, given
    /// away). Kept for history and undo.
    Gone,
    /// Removed by a change (a duplicate, a mistake). Never hard-deleted, so undo works.
    Removed,
}

impl ItemStatus {
    /// Every status, in a stable order — the one typed list the pages build from.
    pub const ALL: [ItemStatus; 16] = [
        Self::Open,
        Self::Done,
        Self::Achieved,
        Self::Dropped,
        Self::Considering,
        Self::Decided,
        Self::Superseded,
        Self::Scheduled,
        Self::Happened,
        Self::Cancelled,
        Self::Owned,
        Self::Lent,
        Self::Broken,
        Self::Sold,
        Self::Gone,
        Self::Removed,
    ];

    /// The name used in prompts and the database.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Done => "done",
            Self::Achieved => "achieved",
            Self::Dropped => "dropped",
            Self::Considering => "considering",
            Self::Decided => "decided",
            Self::Superseded => "superseded",
            Self::Scheduled => "scheduled",
            Self::Happened => "happened",
            Self::Cancelled => "cancelled",
            Self::Owned => "owned",
            Self::Lent => "lent",
            Self::Broken => "broken",
            Self::Sold => "sold",
            Self::Gone => "gone",
            Self::Removed => "removed",
        }
    }

    /// Parses [`ItemStatus::as_str`] output.
    pub fn parse(s: &str) -> Result<Self, DomainError> {
        use ItemStatus::*;
        [
            Open,
            Done,
            Achieved,
            Dropped,
            Considering,
            Decided,
            Superseded,
            Scheduled,
            Happened,
            Cancelled,
            Owned,
            Lent,
            Broken,
            Sold,
            Gone,
            Removed,
        ]
        .into_iter()
        .find(|v| v.as_str() == s)
        .ok_or_else(|| DomainError::invalid("status", format!("unknown status {s:?}")))
    }

    /// Whether the item still asks for attention (open tasks and intentions, scheduled
    /// events…) or the user still has it (a thing `owned`, `lent` or `broken` — a
    /// broken thing is still the user's; `sold` and `gone` things are not).
    pub fn is_live(self) -> bool {
        matches!(
            self,
            Self::Open
                | Self::Considering
                | Self::Scheduled
                | Self::Decided
                | Self::Owned
                | Self::Lent
                | Self::Broken
        )
    }
}

/// How strongly the user means an intention.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Strength {
    /// Promised to someone.
    Promised,
    /// Meant to happen.
    Planned,
    /// Would be nice, some day.
    Someday,
}

impl Strength {
    /// The name used in prompts and the database.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Promised => "promised",
            Self::Planned => "planned",
            Self::Someday => "someday",
        }
    }

    /// Parses [`Strength::as_str`] output.
    pub fn parse(s: &str) -> Result<Self, DomainError> {
        match s {
            "promised" => Ok(Self::Promised),
            "planned" => Ok(Self::Planned),
            "someday" => Ok(Self::Someday),
            _ => Err(DomainError::invalid(
                "strength",
                format!("unknown strength {s:?}"),
            )),
        }
    }
}

/// Who says so.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Provenance {
    /// The user said or wrote it directly.
    Stated,
    /// The model pulled it from the user's own words.
    Extracted,
    /// The model concluded it without the user saying it.
    Inferred,
    /// The user approved or corrected it. The model never changes these without asking.
    Confirmed,
}

/// Where an item came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    /// Said to Bayun.
    Said,
    /// Imported from old history (a channel). Starts dormant.
    Imported,
}

/// Whether data may leave local processing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Sensitivity {
    /// May go to any configured provider, the vault and Hindsight.
    #[default]
    Normal,
    /// Sensitive personal data; never the vault, never Hindsight. (Old JSON said `local_only`.)
    #[serde(alias = "local_only")]
    Sensitive,
}

impl Sensitivity {
    /// The stricter of the two: `Sensitive` when either one is `Sensitive`.
    pub fn stricter(self, other: Sensitivity) -> Sensitivity {
        if self == Sensitivity::Sensitive || other == Sensitivity::Sensitive {
            Sensitivity::Sensitive
        } else {
            Sensitivity::Normal
        }
    }
}

/// One stored piece of knowledge.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Item {
    /// Its id.
    pub id: ItemId,
    /// What it is.
    pub kind: ItemKind,
    /// Short, specific name (at most [`MAX_TITLE_CHARS`]).
    pub title: String,
    /// Details worth keeping. Empty when there are none.
    pub body: String,
    /// A link, when the item is about a page.
    pub url: Option<String>,
    /// A price as written ("79 €").
    pub price: Option<String>,
    /// Lifecycle status, valid for the kind.
    pub status: ItemStatus,
    /// Intentions only.
    pub strength: Option<Strength>,
    /// A time anchor: when it is due or happens.
    pub due: Option<Date>,
    /// The time of day it is due or happens, local wall time, when the message
    /// said one ("the landlord meeting Friday at 10"). Read together with
    /// [`Item::due`]; never set without a date.
    #[serde(default)]
    pub due_time: Option<Time>,
    /// When the user got the thing, for [`ItemKind::Thing`] items: a
    /// purchase date, not a due date. Valid on any kind, only used for things.
    #[serde(default)]
    pub acquired: Option<Date>,
    /// Until when the thing's warranty runs, for [`ItemKind::Thing`] items.
    /// Valid on any kind, only used for things.
    #[serde(default)]
    pub warranty_until: Option<Date>,
    /// How often the date comes back: a birthday every year, a renewal
    /// every March. The anchor is [`Item::due`]; the next occurrence is computed
    /// ([`Item::next_occurrence`]), never stored. `None` for a one-off date.
    #[serde(default)]
    pub repeat: Option<Repeat>,
    /// A condition it waits on ("money", "a sale", "Ivan's answer").
    pub waiting_on: Option<String>,
    /// Other names this item goes by, used for Person items: at most
    /// [`MAX_ALIASES`](crate::aliases::MAX_ALIASES), each at most
    /// [`MAX_ALIAS_CHARS`](crate::aliases::MAX_ALIAS_CHARS) characters, de-duplicated
    /// case-insensitively. Empty for items nobody has a second name for.
    #[serde(default)]
    pub aliases: Vec<String>,
    /// The project it belongs to.
    pub project: Option<ItemId>,
    /// The person it is for or about.
    pub person: Option<ItemId>,
    /// 1–3 subject tags.
    pub topics: Vec<Topic>,
    /// Who says so.
    pub provenance: Provenance,
    /// Said or imported.
    pub origin: Origin,
    /// Dormant items are searchable but never scheduled.
    pub dormant: bool,
    /// When the item was put aside, while it is dormant: derived from
    /// [`dormant`](Self::dormant), set when it goes dormant and cleared when it
    /// wakes — never a patch field. `None` on an awake item and on rows written
    /// before the field, where the marker falls back to [`updated_at`](Self::updated_at).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dormant_since: Option<Timestamp>,
    /// May it leave local processing.
    pub sensitivity: Sensitivity,
    /// The captures it came from (Principle 2).
    pub captures: Vec<CaptureId>,
    /// When it was created.
    pub created_at: Timestamp,
    /// When it last changed.
    pub updated_at: Timestamp,
}

impl Item {
    /// Checks the domain rules: a non-empty title within the limit, a status allowed for the
    /// kind, strength only on intentions, at most [`MAX_TOPICS`] topics, an item never
    /// being its own project or person, a repeating item keeping its anchor date,
    /// and aliases holding their caps.
    pub fn validate(&self) -> Result<(), DomainError> {
        validate_fields(
            self.kind,
            &self.title,
            self.status,
            self.strength,
            &self.topics,
        )?;
        crate::aliases::validate(&self.aliases)?;
        if self.project == Some(self.id) || self.person == Some(self.id) {
            return Err(DomainError::invalid(
                "project",
                "an item can't point to itself",
            ));
        }
        validate_repeat(self.repeat.as_ref(), self.due)?;
        if self.due_time.is_some() && self.due.is_none() {
            return Err(DomainError::invalid(
                "due_time",
                "a time of day needs a date",
            ));
        }
        Ok(())
    }

    /// The next occurrence of the item's repeating date on or after `from`:
    /// `None` when the item does not repeat, has no anchor date, or the recurrence
    /// has ended. The anchor is [`Item::due`]; past occurrences never close the
    /// item, they just roll over.
    #[must_use]
    pub fn next_occurrence(&self, from: Date) -> Option<Date> {
        let repeat = self.repeat?;
        let anchor = self.due?;
        repeat.next_on_or_after(anchor, from)
    }
}

/// The field rules shared by [`Item::validate`] and new items in a change set.
pub fn validate_fields(
    kind: ItemKind,
    title: &str,
    status: ItemStatus,
    strength: Option<Strength>,
    topics: &[Topic],
) -> Result<(), DomainError> {
    let title = title.trim();
    if title.is_empty() {
        return Err(DomainError::invalid("title", "is empty"));
    }
    if title.chars().count() > MAX_TITLE_CHARS {
        return Err(DomainError::invalid(
            "title",
            format!("longer than {MAX_TITLE_CHARS}"),
        ));
    }
    if !kind.statuses().contains(&status) {
        return Err(DomainError::invalid(
            "status",
            format!("{} can't be {}", kind.as_str(), status.as_str()),
        ));
    }
    if strength.is_some() && kind != ItemKind::Intention {
        return Err(DomainError::invalid(
            "strength",
            "only intentions have a strength",
        ));
    }
    if topics.len() > MAX_TOPICS {
        return Err(DomainError::invalid(
            "topics",
            format!("more than {MAX_TOPICS}"),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sensitive_has_its_wire_value_and_reads_the_old_one() {
        let old: Sensitivity = serde_json::from_str("\"local_only\"").unwrap();
        assert_eq!(old, Sensitivity::Sensitive);
        assert_eq!(
            serde_json::to_string(&Sensitivity::Sensitive).unwrap(),
            "\"sensitive\""
        );
    }

    #[test]
    fn statuses_follow_kind() {
        assert!(validate_fields(ItemKind::Task, "Call", ItemStatus::Done, None, &[]).is_ok());
        assert!(validate_fields(ItemKind::Task, "Call", ItemStatus::Achieved, None, &[]).is_err());
        assert!(
            validate_fields(
                ItemKind::Task,
                "Call",
                ItemStatus::Open,
                Some(Strength::Planned),
                &[]
            )
            .is_err()
        );
        assert_eq!(ItemKind::Event.default_status(), ItemStatus::Scheduled);
    }

    /// The Thing kind round-trips through its name, its statuses are exactly
    /// owned/lent/broken/sold/gone/removed with `owned` first, and only owned/lent/
    /// broken are live — a sold or gone thing is history, not attention.
    #[test]
    fn thing_kind_and_statuses_round_trip() {
        assert_eq!(ItemKind::parse("thing").unwrap(), ItemKind::Thing);
        assert_eq!(ItemKind::Thing.as_str(), "thing");
        assert!(
            !ItemKind::Thing.actionable(),
            "Bayun does not follow up on things"
        );
        assert_eq!(ItemKind::Thing.default_status(), ItemStatus::Owned);
        assert_eq!(
            ItemKind::Thing.statuses(),
            &[
                ItemStatus::Owned,
                ItemStatus::Lent,
                ItemStatus::Broken,
                ItemStatus::Sold,
                ItemStatus::Gone,
                ItemStatus::Removed,
            ]
        );
        use ItemStatus::*;
        for status in [Owned, Lent, Broken, Sold, Gone, Removed] {
            assert_eq!(ItemStatus::parse(status.as_str()).unwrap(), status);
        }
        assert!(Owned.is_live() && Lent.is_live() && Broken.is_live());
        assert!(!Sold.is_live(), "a sold thing is history");
        assert!(!Gone.is_live(), "a gone thing is history");
        // No other kind gains the thing statuses.
        for kind in ItemKind::ALL {
            assert!(kind.statuses().contains(&Removed), "{kind} keeps removed");
            if kind != ItemKind::Thing {
                assert!(!kind.statuses().contains(&Owned), "{kind} gains nothing");
            }
        }
    }

    /// A Thing carries its dates — when it was acquired and until when the
    /// warranty runs — and validates like any other item.
    #[test]
    fn a_thing_keeps_its_acquired_and_warranty_dates() {
        let mut thing = item_of(ItemKind::Thing);
        thing.acquired = Some("2024-05-01".parse().unwrap());
        thing.warranty_until = Some("2026-05-01".parse().unwrap());
        assert!(thing.validate().is_ok());
        assert_eq!(thing.acquired, Some("2024-05-01".parse().unwrap()));
        assert_eq!(thing.warranty_until, Some("2026-05-01".parse().unwrap()));
        assert_eq!(
            thing.next_occurrence("2026-12-10".parse().unwrap()),
            None,
            "the dates are not anchors"
        );
    }

    /// A time of day reads with its date: a time without an anchor is refused, and
    /// with the anchor it validates.
    #[test]
    fn a_time_of_day_needs_a_date() {
        let mut event = item_of(ItemKind::Event);
        event.due_time = Some("10:00".parse().unwrap());
        assert!(event.validate().is_err(), "a time without a date");
        event.due = Some("2026-12-18".parse().unwrap());
        assert!(event.validate().is_ok());
    }

    /// A minimal item of `kind`, open or scheduled by its kind, for the repeat tests.
    fn item_of(kind: ItemKind) -> Item {
        Item {
            id: ItemId::new(),
            kind,
            title: "Mira's birthday".into(),
            body: String::new(),
            url: None,
            price: None,
            status: kind.default_status(),
            strength: None,
            due: None,
            due_time: None,
            acquired: None,
            warranty_until: None,
            repeat: None,
            waiting_on: None,
            aliases: Vec::new(),
            project: None,
            person: None,
            topics: Vec::new(),
            provenance: Provenance::Extracted,
            origin: Origin::Said,
            dormant: false,
            dormant_since: None,
            sensitivity: Sensitivity::Normal,
            captures: Vec::new(),
            created_at: "2026-12-09T08:00:00Z".parse().unwrap(),
            updated_at: "2026-12-09T08:00:00Z".parse().unwrap(),
        }
    }

    /// A repeating item keeps its anchor date and rolls over — the next
    /// occurrence is computed, never stored, and a past one never closes the item.
    #[test]
    fn repeat_needs_an_anchor_and_rolls_over() {
        let yearly = crate::repeat::Repeat {
            rule: crate::repeat::RepeatRule::Yearly,
            end: None,
            lead_days: None,
        };
        let mut event = item_of(ItemKind::Event);
        // A repeat without an anchor is refused.
        event.repeat = Some(yearly);
        assert!(event.validate().is_err(), "no anchor date");
        // With the anchor it validates, and the next occurrence is computed.
        event.due = Some("2024-02-29".parse().unwrap());
        assert!(event.validate().is_ok());
        assert_eq!(
            event.next_occurrence("2026-12-10".parse().unwrap()),
            Some("2027-02-28".parse().unwrap()),
            "Feb 29 rolls to Feb 28 in the non-leap year"
        );
        assert_eq!(event.status, ItemStatus::Scheduled, "nothing closes it");
        // A one-off item has no next occurrence.
        let mut task = item_of(ItemKind::Task);
        task.due = Some("2026-12-10".parse().unwrap());
        assert_eq!(task.next_occurrence("2026-12-10".parse().unwrap()), None);
    }
}
