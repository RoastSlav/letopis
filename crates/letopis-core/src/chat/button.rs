//! The button action and its platform codec (moved out of `chat` to keep that file
//! under the size limit): what a button does, and the `encode` / `encode_compact` /
//! `decode` pair the platforms' button ids go through.

use super::CardAction;
use crate::change::UndoTarget;
use crate::ids::{CaptureId, ChangeId, ItemId, ProposalId, RunId};
use crate::proposal::ProposalDecision;
use serde::{Deserialize, Serialize};

/// What a button does. Encoded into the platform's button id with [`ButtonAction::encode`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ButtonAction {
    /// An action on an item's card.
    Card {
        /// The item.
        item: ItemId,
        /// The action.
        action: CardAction,
    },
    /// Undo a change or a run.
    Undo(UndoTarget),
    /// A decision on a proposal card: Accept, Reject or Not now.
    Proposal {
        /// The proposal.
        id: ProposalId,
        /// The decision.
        action: ProposalDecision,
    },
    /// Save the correction as a golden test case: the "Add to tests" button
    /// on the receipt of a filing run that corrected an earlier model-made item.
    AddGolden {
        /// The capture the receipt is for — the original message.
        capture: CaptureId,
        /// The run the receipt reports — its items become the case.
        run: RunId,
    },
    /// Lower one item's sensitivity from the chat: the confirm button
    /// under the `/sensitivity <n> normal` question.
    LowerSensitivity {
        /// The item.
        item: ItemId,
        /// The item's `updated_at` in microseconds when the question was asked.
        seen: i64,
    },
}

impl ButtonAction {
    /// A compact id for the platform (at most 100 characters; Discord's limit):
    /// `c:<item>:<done|notnow|drop|someday|drop-confirmed|wake|background|happened|did-not-happen|moved>`,
    /// `uc:<change>`, `ur:<run>` or `uf:<filing run>`, `p:<proposal>:<accept|reject|notnow>`,
    /// `g:<capture>:<run>` or `s:<item>:<seen>`.
    pub fn encode(&self) -> String {
        match self {
            Self::Card { item, action } => format!("c:{item}:{}", action.as_str()),
            Self::Undo(UndoTarget::Change(id)) => format!("uc:{id}"),
            Self::Undo(UndoTarget::Run(id)) => format!("ur:{id}"),
            Self::Undo(UndoTarget::Filing(id)) => format!("uf:{id}"),
            Self::Proposal { id, action } => format!("p:{id}:{}", action.as_str()),
            Self::AddGolden { capture, run } => format!("g:{capture}:{run}"),
            Self::LowerSensitivity { item, seen } => format!("s:{item}:{seen}"),
        }
    }

    /// The same id as [`ButtonAction::encode`] with each uuid as 22 base64url characters:
    /// at most 47 bytes (`g:` + 22 + `:` + 22), inside Telegram's 64-byte `callback_data`.
    pub fn encode_compact(&self) -> String {
        match self {
            Self::Card { item, action } => format!("c:{}:{}", compact(item.0), action.as_str()),
            Self::Undo(UndoTarget::Change(id)) => format!("uc:{}", compact(id.0)),
            Self::Undo(UndoTarget::Run(id)) => format!("ur:{}", compact(id.0)),
            Self::Undo(UndoTarget::Filing(id)) => format!("uf:{}", compact(id.0)),
            Self::Proposal { id, action } => format!("p:{}:{}", compact(id.0), action.as_str()),
            Self::AddGolden { capture, run } => {
                format!("g:{}:{}", compact(capture.0), compact(run.0))
            }
            Self::LowerSensitivity { item, seen } => format!("s:{}:{seen}", compact(item.0)),
        }
    }

    /// Parses [`ButtonAction::encode`] and [`ButtonAction::encode_compact`] output (each id is a
    /// 36-character uuid or a 22-character base64url one). `None` for anything else.
    pub fn decode(s: &str) -> Option<Self> {
        let mut parts = s.split(':');
        let tag = parts.next()?;
        let id = parts.next()?;
        let rest = parts.next();
        let out = match (tag, rest) {
            ("c", Some(a)) => Self::Card {
                item: ItemId(uuid_of(id)?),
                action: match a {
                    "done" => CardAction::Done,
                    "notnow" => CardAction::NotNow,
                    "drop" => CardAction::Drop,
                    "someday" => CardAction::Someday,
                    "drop-confirmed" => CardAction::DropConfirmed,
                    "wake" => CardAction::Wake,
                    "background" => CardAction::Background,
                    "happened" => CardAction::Happened,
                    "did-not-happen" => CardAction::DidNotHappen,
                    "moved" => CardAction::Moved,
                    _ => return None,
                },
            },
            ("uc", None) => Self::Undo(UndoTarget::Change(ChangeId(uuid_of(id)?))),
            ("ur", None) => Self::Undo(UndoTarget::Run(RunId(uuid_of(id)?))),
            ("uf", None) => Self::Undo(UndoTarget::Filing(RunId(uuid_of(id)?))),
            ("p", Some(a)) => Self::Proposal {
                id: ProposalId(uuid_of(id)?),
                action: match a {
                    "accept" => ProposalDecision::Accept,
                    "reject" => ProposalDecision::Reject,
                    "notnow" => ProposalDecision::NotNow,
                    _ => return None,
                },
            },
            ("g", Some(run)) => Self::AddGolden {
                capture: CaptureId(uuid_of(id)?),
                run: RunId(uuid_of(run)?),
            },
            ("s", Some(seen)) => Self::LowerSensitivity {
                item: ItemId(uuid_of(id)?),
                seen: seen.parse().ok()?,
            },
            _ => return None,
        };
        parts.next().is_none().then_some(out)
    }
}

/// The base64url alphabet (RFC 4648 §5), without padding.
const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// A uuid as 22 base64url characters: 16 bytes in 6-bit groups, the last group zero-padded.
fn compact(id: uuid::Uuid) -> String {
    let bytes = id.as_bytes();
    let mut out = String::with_capacity(22);
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0_u32, |n, (i, b)| n | (u32::from(*b) << (16 - 8 * i)));
        // 1 byte gives 2 characters, 2 bytes give 3, 3 bytes give 4.
        for k in 0..=chunk.len() {
            out.push(char::from(B64[((n >> (18 - 6 * k)) & 63) as usize]));
        }
    }
    out
}

/// A uuid from its 36-character text or its 22-character base64url form; `None` for
/// anything else, including a 22-character form that is not the canonical encoding.
fn uuid_of(s: &str) -> Option<uuid::Uuid> {
    if s.len() != 22 {
        return uuid::Uuid::parse_str(s).ok();
    }
    let mut bytes = [0_u8; 16];
    let mut n: u32 = 0;
    let mut bits = 0;
    let mut at = 0;
    for c in s.bytes() {
        let v = B64.iter().position(|b| *b == c)?;
        n = (n << 6) | u32::try_from(v).ok()?;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            *bytes.get_mut(at)? = u8::try_from((n >> bits) & 255).ok()?;
            at += 1;
        }
    }
    // 22 x 6 = 132 bits: 16 bytes and 4 padding bits, which must be zero.
    (at == 16 && n & ((1 << bits) - 1) == 0).then(|| uuid::Uuid::from_bytes(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The `/sensitivity` confirm button round-trips through both
    /// encodings; the compact one stays inside Telegram's 64 bytes.
    #[test]
    fn lower_sensitivity_round_trips_both_encodings_under_64_bytes() {
        let button = ButtonAction::LowerSensitivity {
            item: ItemId::new(),
            seen: 1_767_254_400_000_000,
        };
        let long = button.encode();
        assert!(long.len() <= 100, "Discord's limit");
        assert_eq!(ButtonAction::decode(&long), Some(button));
        let compact = button.encode_compact();
        assert!(compact.len() <= 64, "{compact} is {} bytes", compact.len());
        assert!(compact.len() < long.len());
        assert_eq!(ButtonAction::decode(&compact), Some(button));
    }

    /// `decode` refuses a `s:` button whose seen is not a number, is missing or
    /// has extra parts.
    #[test]
    fn a_bad_seen_value_does_not_decode() {
        let item = ItemId::new();
        assert_eq!(
            ButtonAction::decode(&format!("s:{item}:not-a-number")),
            None,
            "a seen that is not a number"
        );
        assert_eq!(
            ButtonAction::decode(&format!("s:{item}")),
            None,
            "a missing seen"
        );
        assert_eq!(
            ButtonAction::decode(&format!("s:{item}:1:2")),
            None,
            "extra parts after the seen"
        );
    }
}
