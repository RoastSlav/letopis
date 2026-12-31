//! The one message component: a box for something that happened or
//! needs an action — the flash, the login and step-up refusals, the pages'
//! error lines and the inbox's press panel. The role comes from the type:
//! [`Kind::Ok`] renders `role="status"`, [`Kind::Error`] and [`Kind::Warn`]
//! `role="alert"`, [`Kind::Note`] no role. A visually hidden "Done:", "Error:"
//! or "Warning:" before the text says the kind to a screen reader; the icon
//! and the border carry the colour. The text and the action are markup the
//! caller escapes — maud escapes every plain word put into them.

use maud::{Markup, html};

use crate::icons;

/// What a message says happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Something succeeded: a status, "Done:", the check.
    Ok,
    /// Something failed: an alert, "Error:", the alert circle.
    Error,
    /// Something needs attention: an alert, "Warning:", the alert triangle.
    Warn,
    /// A note: no role, no hidden word, the info icon.
    Note,
}

impl Kind {
    /// The ARIA role: `status` for [`Kind::Ok`], `alert` for [`Kind::Error`]
    /// and [`Kind::Warn`], none for [`Kind::Note`].
    fn role(self) -> Option<&'static str> {
        match self {
            Self::Ok => Some("status"),
            Self::Error | Self::Warn => Some("alert"),
            Self::Note => None,
        }
    }

    /// The visually hidden word before the text, when the kind has one.
    fn word(self) -> Option<&'static str> {
        match self {
            Self::Ok => Some("Done:"),
            Self::Error => Some("Error:"),
            Self::Warn => Some("Warning:"),
            Self::Note => None,
        }
    }

    /// The look's class: `msg-ok`, `msg-error`, `msg-warn` or `msg-note`.
    fn class(self) -> &'static str {
        match self {
            Self::Ok => "msg-ok",
            Self::Error => "msg-error",
            Self::Warn => "msg-warn",
            Self::Note => "msg-note",
        }
    }

    /// The icon, in the status colour the class sets.
    fn icon(self) -> Markup {
        match self {
            Self::Ok => icons::check(),
            Self::Error => icons::alert_circle(),
            Self::Warn => icons::alert_triangle(),
            Self::Note => icons::info(),
        }
    }
}

/// One message: its kind, its text and an optional action at the end of the
/// row. The text is markup the caller escapes; it never carries a secret.
#[derive(Debug, Clone)]
pub struct Message {
    /// The kind: the role, the hidden word, the icon and the look come from it.
    pub kind: Kind,
    /// The message text, escaped by the caller.
    pub text: Markup,
    /// The action at the end of the row — a link, buttons — `None` when there
    /// is none; below 640 px it stands under the text.
    pub action: Option<Markup>,
    /// Whether the message fades and rises as it arrives: the flash
    /// above the heading sets it with [`Message::with_in`]; nothing else does.
    pub incoming: bool,
}

impl Message {
    /// A message of `kind` with `text` and no action.
    #[must_use]
    pub fn new(kind: Kind, text: Markup) -> Self {
        Self {
            kind,
            text,
            action: None,
            incoming: false,
        }
    }

    /// The same message with `action` at the end of the row.
    #[must_use]
    pub fn with_action(self, action: Markup) -> Self {
        Self {
            action: Some(action),
            ..self
        }
    }

    /// The same message with the entrance class: it fades and rises
    /// 4 px in `--dur-in` — the flash's arrival, `msg-in` in the sheet.
    #[must_use]
    pub fn with_in(self) -> Self {
        Self {
            incoming: true,
            ..self
        }
    }

    /// The rendered message: the icon, the hidden word, the text and the
    /// action, in the kind's box. An action with nothing in it renders no box.
    pub fn render(&self) -> Markup {
        let role = self.kind.role();
        let word = self.kind.word();
        let icon = self.kind.icon();
        let classes = if self.incoming {
            format!("msg {} msg-in", self.kind.class())
        } else {
            format!("msg {}", self.kind.class())
        };
        html! {
            div class=(classes) role=[role] {
                (icon)
                @if let Some(word) = word {
                    span class="msg-word" { (word) }
                }
                div class="msg-text" { (self.text) }
                @if let Some(action) = &self.action {
                    @if !action.0.is_empty() {
                        div class="msg-action" { (action) }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use maud::{Markup, html};

    /// 1. An error message is an alert and says so: `role="alert"`, the
    ///    hidden "Error:" before the text, the error class and the alert
    ///    circle.
    #[test]
    fn an_error_message_is_an_alert_and_says_so() {
        let markup = Message::new(Kind::Error, html! { "no" })
            .render()
            .into_string();
        assert!(
            markup.contains("<div class=\"msg msg-error\" role=\"alert\">"),
            "{markup}"
        );
        assert!(
            markup.contains("<span class=\"msg-word\">Error:</span>"),
            "{markup}"
        );
        assert!(markup.contains("<circle"), "{markup}");
    }

    /// 2. A success is a status: `role="status"`, the hidden "Done:", the ok
    ///    class and the check.
    #[test]
    fn a_success_is_a_status() {
        let markup = Message::new(Kind::Ok, html! { "saved" })
            .render()
            .into_string();
        assert!(
            markup.contains("<div class=\"msg msg-ok\" role=\"status\">"),
            "{markup}"
        );
        assert!(
            markup.contains("<span class=\"msg-word\">Done:</span>"),
            "{markup}"
        );
        assert!(markup.contains("saved"), "{markup}");
        assert!(!markup.contains("Error:"), "{markup}");
    }

    /// 3. The text is escaped: markup in it stays a text node, never a tag.
    #[test]
    fn message_text_is_escaped() {
        let text = html! { "<script>alert(1)</script>" };
        let markup = Message::new(Kind::Note, text).render().into_string();
        assert!(
            markup.contains("&lt;script&gt;alert(1)&lt;/script&gt;"),
            "{markup}"
        );
        assert!(!markup.contains("<script>"), "{markup}");
    }

    /// 4. The warning and the note carry their own role and word: the warning
    ///    is an alert with "Warning:", the note has no role and no hidden word.
    #[test]
    fn the_warn_and_note_kinds_carry_their_role() {
        let warn = Message::new(Kind::Warn, html! { "careful" })
            .render()
            .into_string();
        assert!(
            warn.contains("<div class=\"msg msg-warn\" role=\"alert\">"),
            "{warn}"
        );
        assert!(warn.contains("Warning:"), "{warn}");
        let note = Message::new(Kind::Note, html! { "by the way" })
            .render()
            .into_string();
        assert!(!note.contains("role="), "{note}");
        assert!(!note.contains("msg-word"), "{note}");
        assert!(note.contains("msg-note"), "{note}");
    }

    /// 5. The action stands in the row's own box, after the text.
    #[test]
    fn the_action_stands_after_the_text() {
        let message = Message::new(Kind::Ok, html! { "undone" })
            .with_action(html! { a href="/log" { "See the change" } });
        let markup = message.render().into_string();
        let text_at = markup.find("msg-text").expect("the text box");
        let action_at = markup.find("msg-action").expect("the action box");
        assert!(text_at < action_at, "{markup}");
        assert!(markup.contains("See the change"), "{markup}");
    }

    /// 6. An action box with nothing in it is not rendered: an empty action leaves no `.msg-action` in the row.
    #[test]
    fn an_empty_action_is_not_rendered() {
        let empty = Message::new(Kind::Ok, html! { "undone" }).with_action(Markup::default());
        let markup = empty.render().into_string();
        assert!(!markup.contains("msg-action"), "{markup}");
        let with = Message::new(Kind::Ok, html! { "undone" })
            .with_action(html! { a href="/log" { "See the change" } });
        assert!(
            with.render().into_string().contains("msg-action"),
            "the action with words in it stands"
        );
    }

    /// 7. The entrance class: `with_in` carries `msg-in` — the class
    ///    list reads `msg msg-ok msg-in`; a message without it keeps the plain
    ///    two, so the form's error lines never move.
    #[test]
    fn the_in_class_rides_only_when_asked() {
        let entering = Message::new(Kind::Ok, html! { "saved" })
            .with_in()
            .render()
            .into_string();
        assert!(
            entering.contains("<div class=\"msg msg-ok msg-in\" role=\"status\">"),
            "{entering}"
        );
        let plain = Message::new(Kind::Ok, html! { "saved" })
            .render()
            .into_string();
        assert!(
            plain.contains("<div class=\"msg msg-ok\" role=\"status\">"),
            "{plain}"
        );
    }
}
