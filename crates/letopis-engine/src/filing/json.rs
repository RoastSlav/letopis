//! The JSON shape the quick pass model answers with, and the parsing of it (rule R13:
//! the reply is data, parsed once at the boundary and validated after).

use super::FilingError;
use super::dates::Due;
use jiff::civil::Time;
use letopis_core::item::ItemKind;
use serde::{Deserialize, Serialize};

/// What the message means, as the model reads it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Intent {
    /// Something to file.
    #[default]
    Capture,
    /// A question to answer.
    Question,
    /// Both a filing and a question.
    Both,
    /// Talk that files nothing.
    Chitchat,
}

/// The item kinds the model may create. People and projects come from `people` and
/// `projects`, never from `items`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NewItemKind {
    /// Something wanted but not one concrete step.
    Intention,
    /// One concrete doable step.
    Task,
    /// Something happening at a time.
    Event,
    /// A choice with its reason.
    Decision,
    /// Information to keep.
    Note,
    /// Something the user has: a device, a tool, a possession — filed
    /// directly when the message says so and no stored item matches it.
    Thing,
}

impl NewItemKind {
    /// The [`ItemKind`] this name stands for.
    pub fn to_kind(self) -> ItemKind {
        match self {
            Self::Intention => ItemKind::Intention,
            Self::Task => ItemKind::Task,
            Self::Event => ItemKind::Event,
            Self::Decision => ItemKind::Decision,
            Self::Note => ItemKind::Note,
            Self::Thing => ItemKind::Thing,
        }
    }
}

/// The status change an update may ask for. Which status it becomes depends on the
/// item's kind (see `map_status`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateStatus {
    /// Finished.
    Done,
    /// Let go.
    Dropped,
}

/// The verdict the model gives one shown candidate:
/// a model that must write "unrelated" for an item cannot silently skip it and file a
/// duplicate. The engine applies the verdict in code — order decided by dates, never by
/// the prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// The message has nothing to do with the item.
    Unrelated,
    /// The message restates the item: evidence, not a new item.
    Repeats,
    /// The message gives the item a new value; the old one is kept as a dated line.
    Changes,
    /// The message adds a fact to the item and nothing stored stops being true: the new
    /// line is appended to the body, everything stored stays.
    Adds,
    /// The item is over: closed with a dated line, kept in history, never rewritten as
    /// if it never was.
    Ends,
    /// Given up for now, waiting on something: strength someday plus the condition
    /// (never dropped).
    Pauses,
    /// The user now has the shown intention or task — bought and received, given,
    /// already owns it. The engine files a `Thing` for what they have,
    /// links it `Replaces` the candidate and closes the candidate as fulfilled; the
    /// filing never also files a new want for it. The verdict is the model's
    /// structured answer — the words "bought" and friends are never matched in code.
    Acquired,
}

/// One verdict for one shown candidate: the item by its number in NUMBERED
/// ITEMS, the verdict, and the value the verdict carries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerdictJson {
    /// The item's number in NUMBERED ITEMS.
    pub item: usize,
    /// What the message does to it.
    pub verdict: Verdict,
    /// The new value for `changes`, the new fact for `adds`, the past-tense note for `ends`, the condition for
    /// `pauses`.
    pub details: Option<String>,
    /// A new price, for `changes`.
    pub price: Option<String>,
    /// A link the message ties to the item ("I want this one: <url>"), for any verdict.
    /// The engine keeps it only when the URL
    /// was shown to the model (R12), and sets it on the item whatever else the verdict
    /// does. Absent in older replies, so it defaults.
    #[serde(default)]
    pub url: Option<String>,
    /// The name the Thing gets, for `acquired` when the model gives one; the
    /// candidate's title stands otherwise. Absent in older replies, so it defaults.
    #[serde(default)]
    pub title: Option<String>,
    /// The date the user got the thing — `YYYY-MM-DD` or one of the due shapes —
    /// for `acquired` when the message states one; the capture's own date
    /// stands otherwise. Absent in older replies, so it defaults.
    #[serde(default)]
    pub acquired: Option<Due>,
    /// The thing's new status — "lent", "broken", "sold", "gone", "owned" — used by
    /// `changes` on a [`ItemKind::Thing`]: a thing that is lent or broken is still the
    /// owner's, and its status changes, it does not end. `acquired` may carry it too: only "lent" and "broken" carry to the filed Thing, and any other
    /// status is ignored and logged. Validated against the kind's statuses in code; an
    /// invalid one is ignored with a warning. Absent in older replies, so it defaults.
    #[serde(default)]
    pub status: Option<String>,
    /// True when the user's words about this item are sensitive personal data (health,
    /// body, intimate life, money details, identity documents, passwords). It can only
    /// raise an item's sensitivity, never lower it. Absent means false, so older replies
    /// parse.
    #[serde(default)]
    pub sensitive: bool,
}

/// A word the voice or typing got wrong and its right form.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WordFixJson {
    /// The wrong form, exactly as it was heard or written.
    pub heard: String,
    /// The right form.
    pub right: String,
}

/// A new item the model extracted.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewItemJson {
    /// What it is.
    pub kind: NewItemKind,
    /// Short, specific name, in English.
    pub title: String,
    /// Context worth keeping: why, for whom, specs, where seen.
    pub details: Option<String>,
    /// Who it is for or about, by name.
    pub person: Option<String>,
    /// Which project it belongs to, by name.
    pub project: Option<String>,
    /// Intentions only.
    pub strength: Option<letopis_core::item::Strength>,
    /// A condition it waits on ("money", "Ivan's answer").
    pub waiting_on: Option<String>,
    /// The NUMBERED ITEMS number of the stored item this one waits for:
    /// "I'll finish X when I get Y" — Y's number. The engine links the item to Y; the
    /// condition the link gives is decided once, when the set is complete
    /// ([`crate::waits::record_met`]) — a `waiting_on` the message worded stays. Absent
    /// in older replies, so it defaults; a number the list does not have is a repairable
    /// error.
    #[serde(default)]
    pub waits_for: Option<usize>,
    /// When it is due or happens: `YYYY-MM-DD` or one of the due shapes
    /// (`{"in": {"days": 3}}`, `{"weekday": 5}`, …) — never a copied phrase;
    /// the code resolves the shape against the capture's own time.
    pub due: Option<Due>,
    /// The time of day it is due or happens, local wall time — `"HH:MM"` — only when
    /// the message says a time; it needs a `due` date. Absent in older replies, so it
    /// defaults.
    #[serde(default, deserialize_with = "time_of_day")]
    pub due_time: Option<Time>,
    /// How often the date comes back: a birthday every year, a renewal
    /// every March. `None` for a one-off date. The model reads the date into
    /// this structure; the code validates it and computes the next occurrence.
    #[serde(default)]
    pub repeat: Option<letopis_core::repeat::Repeat>,
    /// A link, when the item is about a page.
    pub url: Option<String>,
    /// A price as written ("79 €").
    pub price: Option<String>,
    /// 1–3 broad topic tags in English.
    pub topics: Vec<String>,
    /// True only when this item is the model's own conclusion, not something the
    /// user's words state or accept (provenance `inferred`). Absent means false;
    /// the model never names a provenance itself.
    #[serde(default)]
    pub inferred: bool,
    /// True when the user's words about this item are sensitive personal data (health,
    /// body, intimate life, money details, identity documents, passwords). It can only
    /// raise an item's sensitivity, never lower it. Absent means false, so older replies
    /// parse.
    #[serde(default)]
    pub sensitive: bool,
}

/// Something the user knows, with facts about them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersonJson {
    /// The name, the way the user says it.
    pub name: String,
    /// Likes, dislikes, sizes, birthdays, where they live.
    pub facts: Vec<String>,
    /// Other names this message uses for the person: "my brother Ivan" gives
    /// Ivan the alias "my brother", so a later message that only uses it resolves to
    /// the same person. `None`/absent in older replies.
    #[serde(default)]
    pub aliases: Vec<String>,
    /// True when the user's words about this item are sensitive personal data (health,
    /// body, intimate life, money details, identity documents, passwords). It can only
    /// raise an item's sensitivity, never lower it. Absent means false, so older replies
    /// parse.
    #[serde(default)]
    pub sensitive: bool,
}

/// A long-running effort, by name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectJson {
    /// The name, short and plain.
    pub name: String,
    /// A one-sentence summary for a new project, or the full updated one for a known one.
    pub summary: Option<String>,
}

/// A change to a stored item, by its number in the numbered list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateJson {
    /// The item's number in NUMBERED ITEMS.
    pub item: usize,
    /// The status change, when the message closes it.
    pub status: Option<UpdateStatus>,
    /// A corrected title.
    pub title: Option<String>,
    /// The full corrected details, rewritten as the current truth.
    pub details: Option<String>,
    /// A new price.
    pub price: Option<String>,
    /// A new anchor: `YYYY-MM-DD` or one of the due shapes, never a phrase.
    pub due: Option<Due>,
    /// A new time of day — `"HH:MM"` — when the message gives one; absent or null
    /// keeps the time the item has ("moved to 5 January, same time"). Absent in older
    /// replies, so it defaults.
    #[serde(default, deserialize_with = "time_of_day")]
    pub due_time: Option<Time>,
    /// The item's date comes back: the whole rule the item should carry
    /// from now on, or `"none"` to clear the rule. `None`
    /// (absent or null) leaves it alone.
    #[serde(default)]
    pub repeat: Option<UpdateRepeat>,
    /// The NUMBERED ITEMS number of the stored item this one starts waiting for. The engine links the item to it; the condition the link gives is
    /// decided once, when the set is complete ([`crate::waits::record_met`]) — an
    /// update that only waits is dropped as empty. Absent in older replies, so it
    /// defaults; a number the list does not have is a repairable error.
    #[serde(default)]
    pub waits_for: Option<usize>,
    /// True when the user's words about this item are sensitive personal data (health,
    /// body, intimate life, money details, identity documents, passwords). It can only
    /// raise an item's sensitivity, never lower it. Absent means false, so older replies
    /// parse.
    #[serde(default)]
    pub sensitive: bool,
}

/// The repeat of an update, as the model read it: the whole rule the item
/// should carry from now on, or [`UpdateRepeat::Clear`] — a structural clear
/// that removes the rule, which a plain `Option` cannot express.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateRepeat {
    /// The rule to set.
    Set(letopis_core::repeat::Repeat),
    /// Clear the rule: the item no longer comes back.
    Clear,
}

impl<'de> Deserialize<'de> for UpdateRepeat {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        /// The two shapes the field takes: a rule object, or a word.
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Either {
            /// A rule object.
            Set(letopis_core::repeat::Repeat),
            /// A string; only `"none"` clears.
            Word(String),
        }
        match Either::deserialize(deserializer)? {
            Either::Set(rule) => Ok(UpdateRepeat::Set(rule)),
            Either::Word(word) if word == "none" => Ok(UpdateRepeat::Clear),
            Either::Word(word) => Err(serde::de::Error::invalid_value(
                serde::de::Unexpected::Str(&word),
                &"a repeat rule or \"none\"",
            )),
        }
    }
}

impl Serialize for UpdateRepeat {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        match self {
            UpdateRepeat::Set(rule) => rule.serialize(serializer),
            UpdateRepeat::Clear => serializer.serialize_str("none"),
        }
    }
}

/// What the message says about the user themself: the model's own reading of
/// the personal details — whether something is personal about the user is the model's
/// structured output, never a word match in code.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SelfJson {
    /// The user's name when the message gives one: the first one makes the user a
    /// Person item, marked as self in the kv so the me page finds it.
    #[serde(default)]
    pub name: Option<String>,
    /// Facts about the user, each filed as a note about them: preferences and
    /// dislikes, sizes, routines, situation that affects plans, long-term plans and
    /// goals, standing decisions, things they own, and personal details (height,
    /// weight, …) — even when said in passing.
    #[serde(default)]
    pub facts: Vec<String>,
    /// True when the user's words about this item are sensitive personal data (health,
    /// body, intimate life, money details, identity documents, passwords). It can only
    /// raise an item's sensitivity, never lower it. Absent means false, so older replies
    /// parse.
    #[serde(default)]
    pub sensitive: bool,
}

/// The model's whole reply.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FilingJson {
    /// What the message means.
    pub intent: Intent,
    /// The question to answer, when the intent is `question` or `both`.
    pub question: Option<String>,
    /// New items to file.
    pub items: Vec<NewItemJson>,
    /// People and their facts.
    pub people: Vec<PersonJson>,
    /// Projects, new or known.
    pub projects: Vec<ProjectJson>,
    /// Changes to stored items.
    pub updates: Vec<UpdateJson>,
    /// The verdict for each shown candidate.
    /// `None` in older replies, and in any reply that omits the key:
    /// the quick pass then repairs once, and a candidate the repair still leaves out
    /// is filled as `unrelated` with a warning — the filing never fails on it.
    #[serde(default)]
    pub verdicts: Option<Vec<VerdictJson>>,
    /// The numbers of the WAITING ON items whose condition the message meets.
    #[serde(default)]
    pub met: Vec<usize>,
    /// New organizing rules the user taught.
    pub preferences: Vec<String>,
    /// Words the voice or typing got wrong.
    pub word_fixes: Vec<WordFixJson>,
    /// What the message says about the user themself; `None` in older replies
    /// and in any reply that omits the key.
    #[serde(default, rename = "self")]
    pub self_: Option<SelfJson>,
}

/// A time of day as the model writes it: `"HH:MM"`, 24-hour, exactly two digits on
/// each side. Anything else is an error, so the pass asks for one repair (R13) —
/// the model resolves "10 am" to `"10:00"` itself.
fn time_of_day<'de, D>(deserializer: D) -> Result<Option<Time>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let Some(text) = Option::<String>::deserialize(deserializer)? else {
        return Ok(None);
    };
    parse_time_of_day(&text)
        .map(Some)
        .map_err(serde::de::Error::custom)
}

/// Parses `"HH:MM"` into a wall time with no seconds. The check is structural —
/// two digits for the hour and two for the minute, within the clock — never a lookup
/// of words.
pub(super) fn parse_time_of_day(text: &str) -> Result<Time, String> {
    let trimmed = text.trim();
    let (hour, minute) = trimmed
        .split_once(':')
        .ok_or_else(|| format!("{trimmed:?} is not a time of day; write it as HH:MM"))?;
    let digits = |part: &str| part.len() == 2 && part.bytes().all(|b| b.is_ascii_digit());
    if !digits(hour) || !digits(minute) {
        return Err(format!(
            "{trimmed:?} is not a time of day; write it as two-digit HH:MM"
        ));
    }
    let hour: i8 = hour
        .parse()
        .map_err(|_| format!("{trimmed:?} has an hour out of range"))?;
    let minute: i8 = minute
        .parse()
        .map_err(|_| format!("{trimmed:?} has a minute out of range"))?;
    Time::new(hour, minute, 0, 0).map_err(|_| {
        format!("{trimmed:?} is not a wall time; the hour is 00-23 and the minute 00-59")
    })
}

/// Parses the model's reply into [`FilingJson`], tolerating code fences or a sentence
/// around the JSON (rule R13: the reply is data, parsed once and validated).
///
/// # Errors
///
/// [`FilingError::Invalid`] when the reply is not a JSON object of the filing shape.
pub fn parse_filing(text: &str) -> Result<FilingJson, FilingError> {
    crate::reply_json::parse_json_lenient::<FilingJson>(text)
        .map_err(|e| FilingError::Invalid(format!("the reply is not valid JSON: {e}")))
}
