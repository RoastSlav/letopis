//! Chat messages in and out. Platform-neutral: the Discord adapter maps these.
//! The button action and its codec live in [`button`](button::ButtonAction).

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use std::fmt;

mod button;
pub use button::ButtonAction;

/// A conversation on a platform (a Discord DM channel id, for example).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ChannelRef(pub String);

impl ChannelRef {
    /// The platform this ref belongs to: the text before the first `:` (`discord` in
    /// `discord:123`). A ref with no `:` (`cli`, `eval`) has none.
    pub fn platform(&self) -> Option<&str> {
        self.0.split_once(':').map(|(platform, _)| platform)
    }

    /// The part after the platform prefix, when there is one.
    pub fn local_id(&self) -> Option<&str> {
        self.0.split_once(':').map(|(_, id)| id)
    }

    /// A ref on `platform` with the platform's own id: `discord:123`.
    pub fn on(platform: &str, id: &str) -> Self {
        Self(format!("{platform}:{id}"))
    }

    /// The special home ref of a platform, `<platform>:owner`: the adapter resolves it to the
    /// owner's own conversation (Discord: the user's DM).
    pub fn owner(platform: &str) -> Self {
        Self::on(platform, OWNER_ID)
    }

    /// The user's own conversation in the web chat (`app:owner`): the one conversation the
    /// chat page reads and writes.
    pub fn app(local: &str) -> Self {
        Self::on(APP_PLATFORM, local)
    }

    /// Whether this is a platform's `<platform>:owner` home ref.
    pub fn is_owner(&self) -> bool {
        self.local_id() == Some(OWNER_ID)
    }
}

/// The platform-local id that stands for the user's own conversation.
const OWNER_ID: &str = "owner";

/// The prefix of every assistant-app session channel (`api:<client>:<session>`): not a chat
/// platform, so no reply ever goes there.
pub const API_CHANNEL_PREFIX: &str = "api:";

/// The web chat's platform name: every app channel is `app:<local>`.
pub const APP_PLATFORM: &str = "app";

/// The channel of the golden-set runner's cases.
pub const EVAL_CHANNEL: &str = "eval";

/// The channel of a turn typed on the command line.
pub const CLI_CHANNEL: &str = "cli";

/// A message on a platform, so it can be edited or replied to.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MessageRef {
    /// Its channel.
    pub channel: ChannelRef,
    /// The platform's message id.
    pub id: String,
}

/// An attachment that arrived with a message, already downloaded (Discord links expire).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InboundFile {
    /// Original name.
    pub name: Option<String>,
    /// MIME type.
    pub mime: String,
    /// The bytes.
    pub bytes: Vec<u8>,
    /// A voice message (not just any audio file).
    pub voice: bool,
    /// Duration in seconds, when the source provides it (Discord voice notes).
    #[serde(default)]
    pub duration_secs: Option<f64>,
}

/// An action on a card (Done / Not now / Not doing it).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CardAction {
    /// It's done.
    Done,
    /// Not now: back off (for old items, background for good).
    NotNow,
    /// Not doing it: drop (kept in history).
    Drop,
    /// Keep the item, but as "someday": the answer to the gentle fade's question
    /// ("Move this to someday, or drop it?").
    Someday,
    /// Drop, confirmed after Bayun asked once about a promised item.
    DropConfirmed,
    /// Wake a dormant item: it is relevant after all, so it leaves the dormant state
    /// through a user run (undoable).
    Wake,
    /// Leave the item in the background for good: the nudge's "this is old, forget
    /// it" answer — the review-state background flag, no change log entry.
    Background,
    /// A past event happened.
    Happened,
    /// A past event did not happen.
    DidNotHappen,
    /// A past event was moved: ask for the new date, nothing changes.
    Moved,
}

impl CardAction {
    /// The button's action name: what the attention ledger stores as the
    /// answer, and what the platform's button id encodes.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::NotNow => "notnow",
            Self::Drop => "drop",
            Self::Someday => "someday",
            Self::DropConfirmed => "drop-confirmed",
            Self::Wake => "wake",
            Self::Background => "background",
            Self::Happened => "happened",
            Self::DidNotHappen => "did-not-happen",
            Self::Moved => "moved",
        }
    }
}

/// A button under a message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Button {
    /// Its label.
    pub label: String,
    /// What it does.
    pub action: ButtonAction,
}

/// A slash command (`/undo`, `/preferences`…).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Command {
    /// Its name, without the slash.
    pub name: String,
    /// Named options as text.
    pub options: Vec<(String, String)>,
}

/// A token for answering a command or button press on the platform.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InteractionRef {
    /// The platform's interaction id.
    pub id: String,
    /// The platform's interaction token.
    pub token: String,
}

/// Something that arrived from a chat platform. Only the user's events reach the engine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Inbound {
    /// A message.
    Message {
        /// Where.
        channel: ChannelRef,
        /// Which message.
        message: MessageRef,
        /// The text.
        text: String,
        /// Attachments, downloaded.
        files: Vec<InboundFile>,
        /// When it was sent.
        at: Timestamp,
    },
    /// A slash command.
    Command {
        /// Where.
        channel: ChannelRef,
        /// The command.
        command: Command,
        /// For the answer.
        interaction: InteractionRef,
    },
    /// A button press.
    Button {
        /// Where.
        channel: ChannelRef,
        /// The message the button is on.
        message: MessageRef,
        /// What it does.
        action: ButtonAction,
        /// For the answer.
        interaction: InteractionRef,
    },
}

/// A message to send.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outbound {
    /// Where.
    pub channel: ChannelRef,
    /// Markdown text (the adapter splits it at the platform's limit).
    pub text: String,
    /// Buttons, in order (the adapter lays them out in rows).
    pub buttons: Vec<Button>,
    /// The length of each button row, in order. Empty means the adapter's own
    /// layout: rows of up to five. The adapter uses it only when the lengths add up to the
    /// number of buttons and each is 1-5; otherwise it falls back to its own layout.
    pub button_rows: Vec<usize>,
    /// Reply to this message, when set.
    pub reply_to: Option<MessageRef>,
    /// Images to attach, from the file store, by SHA-256.
    pub images: Vec<String>,
    /// The answer's typed lines, when the message carries them: the
    /// chat adapters render estimates and ideas visibly differently from plain text.
    /// Empty for every message that is not a tagged answer.
    pub lines: Vec<AnswerLine>,
}

impl Outbound {
    /// Plain text to a channel.
    pub fn text(channel: ChannelRef, text: impl Into<String>) -> Self {
        Self {
            channel,
            text: text.into(),
            buttons: Vec::new(),
            button_rows: Vec::new(),
            reply_to: None,
            images: Vec::new(),
            lines: Vec::new(),
        }
    }
}

/// What a line of an answer is: stored knowledge, a rough estimate that
/// is a guess, or an idea that is not stored. The model tags its answer lines with
/// these words; the engine parses the tags and the chat adapters render estimates and
/// ideas visibly differently (Discord: "~… (guess)" and "💡 …").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LineKind {
    /// Knowledge Letopis stored — the plain case, rendered as it is.
    Stored,
    /// A rough guess, never a fact ("usually around 15 €").
    Estimate,
    /// A suggestion that is not a stored item.
    Idea,
}

impl LineKind {
    /// The tag the model writes the line with, without the colon.
    #[must_use]
    pub fn tag(self) -> &'static str {
        match self {
            Self::Stored => "stored",
            Self::Estimate => "estimate",
            Self::Idea => "idea",
        }
    }

    /// The kind of a leading tag — "stored:", "estimate:", "idea:", case-insensitive,
    /// the colon optional — with the rest of the line after the tag; `None` when the
    /// text carries no tag ("storehouses" is not "stored:").
    #[must_use]
    pub fn parse_tag(text: &str) -> Option<(Self, &str)> {
        const TAGS: [(LineKind, &str); 3] = [
            (LineKind::Stored, "stored"),
            (LineKind::Estimate, "estimate"),
            (LineKind::Idea, "idea"),
        ];
        for (kind, tag) in TAGS {
            let Some(head) = text.get(..tag.len()) else {
                continue; // the tag would cut a character: not this one
            };
            if !head.eq_ignore_ascii_case(tag) {
                continue;
            }
            let rest = &text[tag.len()..];
            let stands_alone =
                rest.is_empty() || rest.starts_with(':') || rest.starts_with(char::is_whitespace);
            if stands_alone {
                let body = rest.trim_start_matches(':').trim_start();
                return Some((kind, body));
            }
        }
        None
    }
}

/// One line of an answer with what it is: the model's tag, parsed, with
/// the tag stripped.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AnswerLine {
    /// What the line is.
    pub kind: LineKind,
    /// The line's text, tag stripped.
    pub text: String,
}

/// How urgent a push is (ntfy priorities).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PushPriority {
    /// Default.
    Normal,
    /// Time-critical (a due reminder).
    High,
}

/// A one-way push.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Push {
    /// Title.
    pub title: String,
    /// Body (plain text).
    pub body: String,
    /// Priority.
    pub priority: PushPriority,
}

impl fmt::Display for ChannelRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::change::UndoTarget;
    use crate::ids::{CaptureId, ChangeId, ItemId, ProposalId, RunId};
    use crate::proposal::ProposalDecision;

    #[test]
    fn button_ids_round_trip_and_fit() {
        let all = [
            ButtonAction::Card {
                item: ItemId::new(),
                action: CardAction::NotNow,
            },
            ButtonAction::Undo(UndoTarget::Run(RunId::new())),
            ButtonAction::Undo(UndoTarget::Filing(RunId::new())),
        ];
        for a in all {
            let s = a.encode();
            assert!(s.len() <= 100);
            assert_eq!(ButtonAction::decode(&s), Some(a));
        }
        assert_eq!(ButtonAction::decode("c:nope:done"), None);
        assert_eq!(ButtonAction::decode("ur:x:y"), None);
        assert_eq!(ButtonAction::decode("uf:x"), None);
    }

    /// Every variant round-trips through the compact form, which is at most 64 bytes (the
    /// longest, `g:`, is 47); the long form still decodes; a bad base64 id is `None`.
    #[test]
    fn compact_button_ids_round_trip_and_fit() {
        let all = [
            ButtonAction::Card {
                item: ItemId::new(),
                action: CardAction::DropConfirmed,
            },
            ButtonAction::Card {
                item: ItemId::new(),
                action: CardAction::DidNotHappen,
            },
            ButtonAction::Undo(UndoTarget::Change(ChangeId::new())),
            ButtonAction::Undo(UndoTarget::Run(RunId::new())),
            ButtonAction::Undo(UndoTarget::Filing(RunId::new())),
            ButtonAction::Proposal {
                id: ProposalId::new(),
                action: ProposalDecision::NotNow,
            },
            ButtonAction::AddGolden {
                capture: CaptureId::new(),
                run: RunId::new(),
            },
            ButtonAction::LowerSensitivity {
                item: ItemId::new(),
                seen: 1_767_254_400_000_000,
            },
        ];
        for a in all {
            let compact = a.encode_compact();
            assert!(compact.len() <= 64, "{compact} is {} bytes", compact.len());
            assert!(compact.len() < a.encode().len());
            assert_eq!(ButtonAction::decode(&compact), Some(a));
            assert_eq!(
                ButtonAction::decode(&a.encode()),
                Some(a),
                "old form decodes"
            );
        }
        let golden = ButtonAction::AddGolden {
            capture: CaptureId::new(),
            run: RunId::new(),
        };
        assert_eq!(golden.encode_compact().len(), 47);
        // 22 characters, but not base64url / not canonical / wrong length.
        assert_eq!(ButtonAction::decode("ur:!!!!!!!!!!!!!!!!!!!!!!"), None);
        assert_eq!(
            ButtonAction::decode("ur:AAAAAAAAAAAAAAAAAAAAAB"),
            None,
            "padding bits set"
        );
        assert_eq!(
            ButtonAction::decode("ur:AAAAAAAAAAAAAAAAAAAAA"),
            None,
            "21 characters"
        );
        assert!(ButtonAction::decode("ur:AAAAAAAAAAAAAAAAAAAAAA").is_some());
    }

    /// The action names match the button encoding the ledger stores as answers.
    #[test]
    fn the_action_names_match_the_button_encoding() {
        let all = [
            CardAction::Done,
            CardAction::NotNow,
            CardAction::Drop,
            CardAction::Someday,
            CardAction::DropConfirmed,
            CardAction::Wake,
            CardAction::Background,
        ];
        for action in all {
            let item = ItemId::new();
            let ButtonAction::Card {
                action: encoded, ..
            } = ButtonAction::decode(&format!("c:{item}:{}", action.as_str())).expect("decodes")
            else {
                panic!("a card button");
            };
            assert_eq!(encoded, action, "{} round-trips", action.as_str());
        }
    }

    #[test]
    fn the_review_question_actions_round_trip_too() {
        // The evening review's questions: the gentle fade's "someday" answer
        // and the confirmed drop both ride the same card-button encoding.
        let all = [CardAction::Someday, CardAction::DropConfirmed];
        for action in all {
            let button = ButtonAction::Card {
                item: ItemId::new(),
                action,
            };
            let s = button.encode();
            assert!(s.len() <= 100, "the button id fits Discord's limit");
            assert_eq!(ButtonAction::decode(&s), Some(button));
        }
    }

    #[test]
    fn the_nudge_actions_round_trip() {
        // The Wake and Background buttons under a nudge line ride the same
        // card-button encoding.
        let all = [CardAction::Wake, CardAction::Background];
        for action in all {
            let button = ButtonAction::Card {
                item: ItemId::new(),
                action,
            };
            let s = button.encode();
            assert!(s.len() <= 100, "the button id fits Discord's limit");
            assert_eq!(ButtonAction::decode(&s), Some(button));
        }
        assert_eq!(ButtonAction::decode("c:nope:wake"), None);
    }

    #[test]
    fn the_proposal_decisions_round_trip() {
        // The Accept / Reject / Not now buttons on a proposal card ride the
        // same encoding, `p:<proposal>:<decision>`.
        let all = [
            ProposalDecision::Accept,
            ProposalDecision::Reject,
            ProposalDecision::NotNow,
        ];
        for decision in all {
            let button = ButtonAction::Proposal {
                id: ProposalId::new(),
                action: decision,
            };
            let s = button.encode();
            assert!(s.len() <= 100, "the button id fits Discord's limit");
            assert_eq!(ButtonAction::decode(&s), Some(button));
        }
        assert_eq!(ButtonAction::decode("p:nope:accept"), None);
        assert_eq!(ButtonAction::decode("p:123:nope"), None);
        assert_eq!(ButtonAction::decode("p:123:accept:extra"), None);
    }

    /// The "Add to tests" button on a correcting receipt encodes as
    /// `g:<capture>:<run>` and round-trips.
    #[test]
    fn the_add_golden_button_round_trips() {
        let button = ButtonAction::AddGolden {
            capture: CaptureId::new(),
            run: RunId::new(),
        };
        let s = button.encode();
        assert!(s.len() <= 100, "the button id fits Discord's limit");
        assert_eq!(ButtonAction::decode(&s), Some(button));
        assert_eq!(ButtonAction::decode("g:nope:nope"), None);
        assert_eq!(ButtonAction::decode("g:abc"), None);
    }

    /// The three tags parse, case-insensitively, with or without the
    /// colon; look-alike words are not tags.
    #[test]
    fn the_line_tags_parse_and_look_alikes_do_not() {
        assert_eq!(
            LineKind::parse_tag("stored: the bike is in the garage"),
            Some((LineKind::Stored, "the bike is in the garage"))
        );
        assert_eq!(
            LineKind::parse_tag("Estimate: usually around 15 €"),
            Some((LineKind::Estimate, "usually around 15 €"))
        );
        assert_eq!(
            LineKind::parse_tag("idea a soldering kit"),
            Some((LineKind::Idea, "a soldering kit"))
        );
        assert_eq!(
            LineKind::parse_tag("estimate"),
            Some((LineKind::Estimate, ""))
        );
        assert_eq!(LineKind::parse_tag("storehouses are big"), None);
        assert_eq!(LineKind::parse_tag("ideas are not ideas here"), None);
        assert_eq!(LineKind::parse_tag("no tag at all"), None);
        assert_eq!(LineKind::Stored.tag(), "stored");
        assert_eq!(LineKind::Estimate.tag(), "estimate");
        assert_eq!(LineKind::Idea.tag(), "idea");
    }
}

#[cfg(test)]
mod channel_ref_tests {
    use super::ChannelRef;

    /// The platform is the text before the first colon; owner refs are `<platform>:owner`.
    #[test]
    fn platform_and_owner_helpers() {
        assert_eq!(ChannelRef::on("discord", "5").platform(), Some("discord"));
        assert_eq!(ChannelRef("api:c:s".into()).platform(), Some("api"));
        assert_eq!(ChannelRef("cli".into()).platform(), None);
        assert_eq!(ChannelRef::owner("telegram").0, "telegram:owner");
        assert!(ChannelRef::owner("discord").is_owner());
        assert!(!ChannelRef::on("discord", "5").is_owner());
        assert_eq!(ChannelRef::on("discord", "5").local_id(), Some("5"));
    }

    /// The machine channel names read back as the shapes the platform helpers expect.
    #[test]
    fn machine_channel_names() {
        let api = ChannelRef(format!("{}hermes:s1", super::API_CHANNEL_PREFIX));
        assert_eq!(api.platform(), Some("api"));
        assert_eq!(ChannelRef(super::EVAL_CHANNEL.into()).platform(), None);
        assert_eq!(ChannelRef(super::CLI_CHANNEL.into()).platform(), None);
    }

    /// The web chat's one conversation: `app:owner`, on the `app` platform, owned by the user.
    #[test]
    fn the_app_channel_is_the_owner_web_chat() {
        let chat = ChannelRef::app("owner");
        assert_eq!(chat.0, "app:owner");
        assert_eq!(chat.platform(), Some("app"));
        assert!(chat.is_owner());
        assert_eq!(chat.local_id(), Some("owner"));
        assert_eq!(super::APP_PLATFORM, "app");
    }
}
