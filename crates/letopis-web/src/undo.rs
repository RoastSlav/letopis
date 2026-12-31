//! The undo a flash cookie carries: the typed ids the user can
//! undo from the message that announces them — `setting:<uuid>`, a settings
//! change, `run:<uuid>`, a change run, and `change:<change
//! uuid>:<run uuid>`, one change of one run. The cookie's part parses
//! into the typed id only; anything that is not exactly the kind's shape drops
//! the part, never the message.

use letopis_core::ids::{ChangeId, RunId};
use maud::{Markup, html};
use std::str::FromStr;

/// One undo a flash cookie carries: the kind of the written thing and its id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UndoId {
    /// A settings change, undone through `POST /settings/undo`.
    Setting(ChangeId),
    /// A change run, undone through `POST /log/{run}/undo` —
    /// the run a press made, offered as the message's Undo button.
    Run(RunId),
    /// One change of one run, undone through `POST /log/change/{change}/undo`
    /// with the run as a hidden field: the part carries both ids, two
    /// hyphenated UUIDs with one colon between them, nothing else.
    Change {
        /// The change-log entry, undone on its own route.
        change: ChangeId,
        /// The run the change lives in; the undo route checks it.
        run: RunId,
    },
}

impl UndoId {
    /// The typed id a cookie part carries: the kind's prefix then the kind's
    /// shape — one hyphenated UUID for [`UndoId::Setting`] and [`UndoId::Run`],
    /// two with one colon between them for [`UndoId::Change`] — nothing before
    /// or after. Anything else is `None` — the cookie's text still reads, the
    /// part drops.
    #[must_use]
    pub fn parse(part: &str) -> Option<Self> {
        if let Some(id) = part.strip_prefix("setting:") {
            if !hyphenated_uuid(id) {
                return None;
            }
            return Some(Self::Setting(ChangeId::from_str(id).ok()?));
        }
        if let Some(rest) = part.strip_prefix("change:") {
            let (change, run) = rest.split_once(':')?;
            if !hyphenated_uuid(change) || !hyphenated_uuid(run) {
                return None;
            }
            return Some(Self::Change {
                change: ChangeId::from_str(change).ok()?,
                run: RunId::from_str(run).ok()?,
            });
        }
        let id = part.strip_prefix("run:")?;
        if !hyphenated_uuid(id) {
            return None;
        }
        Some(Self::Run(RunId::from_str(id).ok()?))
    }

    /// The cookie part this id prints as, without the `!` that separates it
    /// from the text: `!` never occurs in it, so the reader's split on `!` is
    /// unambiguous.
    #[must_use]
    pub fn part(&self) -> String {
        match self {
            Self::Setting(id) => format!("setting:{id}"),
            Self::Run(id) => format!("run:{id}"),
            Self::Change { change, run } => format!("change:{change}:{run}"),
        }
    }

    /// The Undo form the message carries: posts the id to the
    /// action's fixed route with the session's CSRF token — never a token from
    /// the cookie. `.btn.btn-small` after the text; on the phone it wraps
    /// below the text (messages.css) and stands at least 2.75 rem high (the
    /// coarse pointer's button rule). [`UndoId::Change`] posts the way the
    /// saved page does: the run rides as a hidden field.
    #[must_use]
    pub fn form(&self, csrf: &str) -> Markup {
        match self {
            Self::Setting(id) => html! {
                form method="post" action="/settings/undo" {
                    input type="hidden" name="csrf" value=(csrf);
                    input type="hidden" name="change" value=(id.to_string());
                    button type="submit" class="btn btn-small" { "Undo" }
                }
            },
            Self::Run(id) => html! {
                form method="post" action=(format!("/log/{id}/undo")) {
                    input type="hidden" name="csrf" value=(csrf);
                    button type="submit" class="btn btn-small" { "Undo" }
                }
            },
            Self::Change { change, run } => html! {
                form method="post" action=(format!("/log/change/{change}/undo")) {
                    input type="hidden" name="csrf" value=(csrf);
                    input type="hidden" name="run" value=(run.to_string());
                    button type="submit" class="btn btn-small" { "Undo" }
                }
            },
        }
    }
}

/// Whether `text` is a hyphenated UUID: 8-4-4-4-12 lowercase hex with the
/// dashes at 8, 13, 18 and 23 — nothing before or after. A structural check;
/// [`ChangeId::from_str`] confirms the value behind it.
fn hyphenated_uuid(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() == 36
        && bytes.iter().enumerate().all(|(at, byte)| match at {
            8 | 13 | 18 | 23 => *byte == b'-',
            _ => matches!(byte, b'0'..=b'9' | b'a'..=b'f'),
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 1. The typed id parses and prints: the kind's prefix plus a hyphenated
    ///    UUID, nothing before or after.
    #[test]
    fn the_typed_id_parses_and_prints() {
        let id = UndoId::parse("setting:019b2c6e-7b0a-7c5d-8e4f-a1b2c3d4e5f6");
        assert_eq!(
            id,
            Some(UndoId::Setting(
                ChangeId::from_str("019b2c6e-7b0a-7c5d-8e4f-a1b2c3d4e5f6").unwrap()
            ))
        );
        assert_eq!(
            id.unwrap().part(),
            "setting:019b2c6e-7b0a-7c5d-8e4f-a1b2c3d4e5f6"
        );

        let run = UndoId::parse("run:019b2c6e-7b0a-7c5d-8e4f-a1b2c3d4e5f7");
        assert_eq!(
            run,
            Some(UndoId::Run(
                RunId::from_str("019b2c6e-7b0a-7c5d-8e4f-a1b2c3d4e5f7").unwrap()
            ))
        );
        assert_eq!(
            run.unwrap().part(),
            "run:019b2c6e-7b0a-7c5d-8e4f-a1b2c3d4e5f7"
        );

        // one change of one run — two hyphenated UUIDs, one colon.
        let change = UndoId::parse(
            "change:019b2c6e-7b0a-7c5d-8e4f-a1b2c3d4e5f8:019b2c6e-7b0a-7c5d-8e4f-a1b2c3d4e5f9",
        );
        assert_eq!(
            change,
            Some(UndoId::Change {
                change: ChangeId::from_str("019b2c6e-7b0a-7c5d-8e4f-a1b2c3d4e5f8").unwrap(),
                run: RunId::from_str("019b2c6e-7b0a-7c5d-8e4f-a1b2c3d4e5f9").unwrap(),
            })
        );
        assert_eq!(
            change.unwrap().part(),
            "change:019b2c6e-7b0a-7c5d-8e4f-a1b2c3d4e5f8:019b2c6e-7b0a-7c5d-8e4f-a1b2c3d4e5f9"
        );
    }

    /// 2. A forged part parses to nothing: a wrong shape, a path, an extra
    ///    `:x`, an uppercase UUID, the simple (unhyphenated) form, an unknown
    ///    kind, a space around the part.
    ///    adds the change's forgeries: one id where two are due, three parts,
    ///    a path, and the run's or the setting's prefix with the change's shape.
    #[test]
    fn a_forged_part_parses_to_nothing() {
        for part in [
            "",
            "setting",
            "setting:",
            "setting:not-a-uuid",
            "setting:/log",
            "setting:019b2c6e-7b0a-7c5d-8e4f-a1b2c3d4e5f6:x",
            "setting:019B2C6E-7B0A-7C5D-8E4F-A1B2C3D4E5F6",
            "setting:019b2c6e7b0a7c5d8e4fa1b2c3d4e5f6",
            "run",
            "run:",
            "run:not-a-uuid",
            "run:/log",
            "run:019b2c6e-7b0a-7c5d-8e4f-a1b2c3d4e5f7:x",
            "run:019B2C6E-7B0A-7C5D-8E4F-A1B2C3D4E5F7",
            "run:019b2c6e7b0a7c5d8e4fa1b2c3d4e5f7",
            "change:019b2c6e-7b0a-7c5d-8e4f-a1b2c3d4e5f6",
            "change:019b2c6e-7b0a-7c5d-8e4f-a1b2c3d4e5f6:019b2c6e-7b0a-7c5d-8e4f-a1b2c3d4e5f7:x",
            "change:/log",
            "change:not-a-uuid:019b2c6e-7b0a-7c5d-8e4f-a1b2c3d4e5f7",
            "change:019b2c6e-7b0a-7c5d-8e4f-a1b2c3d4e5f6:not-a-uuid",
            "change:019b2c6e-7b0a-7c5d-8e4f-a1b2c3d4e5f6 019b2c6e-7b0a-7c5d-8e4f-a1b2c3d4e5f7",
            "change:019B2C6E-7B0A-7C5D-8E4F-A1B2C3D4E5F6:019b2c6e-7b0a-7c5d-8e4f-a1b2c3d4e5f7",
            "change:019b2c6e7b0a7c5d8e4fa1b2c3d4e5f6:019b2c6e-7b0a-7c5d-8e4f-a1b2c3d4e5f7",
            "run:019b2c6e-7b0a-7c5d-8e4f-a1b2c3d4e5f6:019b2c6e-7b0a-7c5d-8e4f-a1b2c3d4e5f7",
            "setting:019b2c6e-7b0a-7c5d-8e4f-a1b2c3d4e5f6:019b2c6e-7b0a-7c5d-8e4f-a1b2c3d4e5f7",
            " setting:019b2c6e-7b0a-7c5d-8e4f-a1b2c3d4e5f6",
            "setting:019b2c6e-7b0a-7c5d-8e4f-a1b2c3d4e5f6 ",
        ] {
            assert_eq!(UndoId::parse(part), None, "{part}");
        }
    }
}
