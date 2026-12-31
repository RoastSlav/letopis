//! The recording chat gateway: every outgoing thing — send, edit, react, unreact,
//! respond, acknowledge — is numbered, appended to a JSON log file as one line, and
//! printed as a readable line. The buttons keep their [`ButtonAction`], so a later
//! simulation step can press the one it finds in the log.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;

use async_trait::async_trait;
use letopis_core::chat::{ButtonAction, ChannelRef, InteractionRef, MessageRef, Outbound};
use letopis_core::error::ChatError;
use letopis_core::ports::{ChatGateway, Clock};
use serde::{Deserialize, Serialize};

/// One button as it goes into the log: the label the user sees and the action's
/// encoded id, so a press step can find it by label and decode what it does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoggedButton {
    /// The button's label.
    pub label: String,
    /// [`ButtonAction::encode`] of what the button does.
    pub action: String,
}

/// What an event is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// A message sent to a channel.
    Send,
    /// An existing message edited.
    Edit,
    /// A reaction added.
    React,
    /// A reaction removed.
    Unreact,
    /// An answer to a command or button press.
    Respond,
    /// A button press acknowledged without an answer.
    Acknowledge,
    /// An expectation's result, logged by the sim's expect step.
    Expect,
}

/// One recorded event: one JSON line of the log.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    /// The event's number, counting from 1 over the whole log.
    pub n: u64,
    /// When it happened, in the sim's time zone.
    pub at: String,
    /// What it is.
    pub kind: Kind,
    /// Where it went, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    /// The message it concerns (an edit, a reaction), by its id.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// The text, empty for a reaction or an acknowledgement.
    pub text: String,
    /// The buttons it carries, in order.
    pub buttons: Vec<LoggedButton>,
    /// How many edits this message has had by this event (0 for a send, the running
    /// count for an edit).
    pub edits: u32,
    /// The emoji, for a reaction or its removal.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub emoji: Option<String>,
    /// The interaction, for an answer or an acknowledgement.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interaction: Option<String>,
}

/// The chat gateway that records: numbers every outgoing event, appends one JSON line
/// per event to the log file and prints a readable line. Buttons keep their action, so
/// a sim step can press one by its number and label.
pub struct RecordingChat {
    clock: Arc<dyn Clock>,
    path: PathBuf,
    events: Mutex<Vec<Event>>,
    file: Mutex<File>,
}

impl RecordingChat {
    /// The recorder over `clock`, logging to `path`: an existing log is read back, so
    /// the numbers continue and the buttons of earlier days stay pressable.
    ///
    /// # Errors
    ///
    /// [`ChatError::Temporary`] when the log file cannot be opened or read.
    pub fn open(clock: Arc<dyn Clock>, path: impl Into<PathBuf>) -> Result<Self, ChatError> {
        let path = path.into();
        let file = OpenOptions::new()
            .append(true)
            .create(true)
            .open(&path)
            .map_err(|e| {
                ChatError::Temporary(format!("opening the log {}: {e}", path.display()))
            })?;
        let mut events = Vec::new();
        if let Ok(text) = std::fs::read_to_string(&path) {
            for line in text.lines() {
                match serde_json::from_str::<Event>(line) {
                    Ok(event) => events.push(event),
                    // A torn last line from a killed run: the rest of the log stands.
                    Err(e) => tracing::warn!(error = %e, "a log line could not be read; skipped"),
                }
            }
        }
        Ok(Self {
            clock,
            path,
            events: Mutex::new(events),
            file: Mutex::new(file),
        })
    }

    /// Every recorded event, in order.
    #[must_use]
    pub fn events(&self) -> Vec<Event> {
        self.events.lock().map(|e| e.clone()).unwrap_or_default()
    }

    /// How many messages were sent (the `send` events), for the run's summary.
    #[must_use]
    pub fn sends(&self) -> usize {
        self.events
            .lock()
            .map(|e| e.iter().filter(|e| e.kind == Kind::Send).count())
            .unwrap_or(0)
    }

    /// Records one expectation's result as an `expect` line: the readable line the
    /// run prints, kept in the log so a replay sees what was checked and what it
    /// found. Returns its number.
    ///
    /// # Errors
    ///
    /// [`ChatError::Temporary`] when the log file cannot be written.
    pub fn log_expect(&self, line: &str) -> Result<u64, ChatError> {
        let event = self.base(Kind::Expect, line, &[]);
        self.record(event)
    }

    /// The action of message `msg`'s button labelled `label`, as it stands now: the
    /// last event concerning the message decides (an edit that dropped the buttons
    /// makes its buttons unpressable). `None` when the message, the label or the
    /// action is unknown.
    #[must_use]
    pub fn find_button(&self, msg: u64, label: &str) -> Option<(ChannelRef, ButtonAction)> {
        let id = msg.to_string();
        let events = self.events.lock().ok()?;
        let current = events.iter().rev().find(|e| {
            (e.kind == Kind::Send && e.n == msg)
                || (e.kind == Kind::Edit && e.target.as_deref() == Some(id.as_str()))
        })?;
        let button = current.buttons.iter().find(|b| b.label == label)?;
        let action = ButtonAction::decode(&button.action)?;
        let channel = current.channel.as_ref().map(|c| ChannelRef(c.clone()))?;
        Some((channel, action))
    }

    /// The action of the newest recorded message whose **current** text contains
    /// `text` (case-insensitive) and still carries the button labelled `label`: the
    /// last event per message decides its text and buttons, so a message whose
    /// buttons were spent by an edit is not matched. `None` when no message matches.
    #[must_use]
    pub fn find_button_by_text(
        &self,
        text: &str,
        label: &str,
    ) -> Option<(ChannelRef, ButtonAction, u64)> {
        let needle = text.to_lowercase();
        let events = self.events.lock().ok()?;
        // The current state of every message: the latest event about it, in order.
        let mut current: std::collections::HashMap<String, &Event> =
            std::collections::HashMap::new();
        for event in events.iter() {
            let id = match event.kind {
                Kind::Send => event.n.to_string(),
                // An edit without a target concerns no message: skip it, do not
                // abort the search.
                Kind::Edit => match event.target.clone() {
                    Some(id) => id,
                    None => continue,
                },
                _ => continue,
            };
            current.insert(id, event);
        }
        for event in events.iter().rev() {
            if event.kind != Kind::Send {
                continue;
            }
            let Some(current) = current.get(&event.n.to_string()) else {
                continue;
            };
            if !current.text.to_lowercase().contains(&needle) {
                continue;
            }
            let Some(button) = current.buttons.iter().find(|b| b.label == label) else {
                continue;
            };
            let Some(action) = ButtonAction::decode(&button.action) else {
                continue;
            };
            let Some(channel) = current.channel.clone() else {
                continue;
            };
            return Some((ChannelRef(channel), action, event.n));
        }
        None
    }

    /// The newest `max` recorded messages (by message number, descending) whose
    /// current state still carries the button labelled `label`, each as (channel,
    /// action, msg). Newest first.
    #[must_use]
    pub fn find_buttons_all(
        &self,
        label: &str,
        max: usize,
    ) -> Vec<(ChannelRef, ButtonAction, u64)> {
        let events = match self.events.lock() {
            Ok(e) => e,
            Err(_) => return Vec::new(),
        };
        let mut current: std::collections::HashMap<String, &Event> =
            std::collections::HashMap::new();
        for event in events.iter() {
            let id = match event.kind {
                Kind::Send => event.n.to_string(),
                Kind::Edit => match event.target.clone() {
                    Some(id) => id,
                    None => continue,
                },
                _ => continue,
            };
            current.insert(id, event);
        }
        let mut result = Vec::new();
        for event in events.iter().rev() {
            if event.kind != Kind::Send {
                continue;
            }
            let Some(current_ev) = current.get(&event.n.to_string()) else {
                continue;
            };
            let Some(button) = current_ev.buttons.iter().find(|b| b.label == label) else {
                continue;
            };
            let Some(action) = ButtonAction::decode(&button.action) else {
                continue;
            };
            let Some(channel) = current_ev.channel.clone() else {
                continue;
            };
            result.push((ChannelRef(channel), action, event.n));
            if result.len() >= max {
                break;
            }
        }
        result
    }

    /// Records one event: appends its JSON line to the log and prints the readable
    /// line. Returns its number.
    fn record(&self, mut event: Event) -> Result<u64, ChatError> {
        event.n = self
            .events
            .lock()
            .map_err(|_| ChatError::Temporary("the recorder's lock is poisoned".to_string()))?
            .iter()
            .map(|e| e.n)
            .max()
            .map_or(1, |max| max + 1);
        let line = serde_json::to_string(&event)
            .map_err(|e| ChatError::Temporary(format!("encoding the log line: {e}")))?;
        let mut file = self
            .file
            .lock()
            .map_err(|_| ChatError::Temporary("the log file's lock is poisoned".to_string()))?;
        file.write_all(line.as_bytes())
            .and_then(|()| file.write_all(b"\n"))
            .and_then(|()| file.flush())
            .map_err(|e| {
                ChatError::Temporary(format!("writing the log {}: {e}", self.path.display()))
            })?;
        if let Ok(mut events) = self.events.lock() {
            events.push(event.clone());
        }
        Self::print(&event);
        Ok(event.n)
    }

    /// The readable line of one event: `#12 08:05 send: <text>`, its buttons under it.
    #[allow(
        clippy::print_stdout,
        reason = "the sim's readable event line is the owner's window into the run"
    )]
    fn print(event: &Event) {
        // The local time ("HH:MM") of the event's timestamp.
        let time = event
            .at
            .split('T')
            .nth(1)
            .unwrap_or("")
            .get(..5)
            .unwrap_or("");
        match event.kind {
            Kind::Send => {
                println!("#{} {} send: {}", event.n, time, event.text);
                Self::print_buttons(event);
            }
            Kind::Edit => {
                let target = event.target.as_deref().unwrap_or("?");
                println!("#{} {} edit #{}: {}", event.n, time, target, event.text);
                Self::print_buttons(event);
            }
            Kind::React | Kind::Unreact => {
                let word = if event.kind == Kind::React {
                    "react"
                } else {
                    "unreact"
                };
                let target = event.target.as_deref().unwrap_or("?");
                println!(
                    "#{} {} {} {} on #{}",
                    event.n,
                    time,
                    word,
                    event.emoji.as_deref().unwrap_or("?"),
                    target
                );
            }
            Kind::Respond => {
                println!("#{} {} respond: {}", event.n, time, event.text);
                Self::print_buttons(event);
            }
            Kind::Acknowledge => {
                println!("#{} {} acknowledge", event.n, time);
            }
            Kind::Expect => {
                println!("#{} {} expect: {}", event.n, time, event.text);
            }
        }
    }

    /// The button line under a message: `  [Done] [Not now]`, empty when none.
    #[allow(
        clippy::print_stdout,
        reason = "the sim's readable button line belongs to the event line above it"
    )]
    fn print_buttons(event: &Event) {
        if event.buttons.is_empty() {
            return;
        }
        let labels: Vec<&str> = event.buttons.iter().map(|b| b.label.as_str()).collect();
        println!("  [{}]", labels.join("] ["));
    }

    /// The event's fields shared by every kind: time, text, buttons.
    fn base(&self, kind: Kind, text: &str, buttons: &[letopis_core::chat::Button]) -> Event {
        let tz = self.clock.time_zone();
        let at = self.clock.now().to_zoned_datetime(tz);
        Event {
            n: 0, // filled by record
            at: at.strftime("%Y-%m-%dT%H:%M:%S%:z").to_string(),
            kind,
            channel: None,
            target: None,
            text: text.to_string(),
            buttons: buttons
                .iter()
                .map(|b| LoggedButton {
                    label: b.label.clone(),
                    action: b.action.encode(),
                })
                .collect(),
            edits: 0,
            emoji: None,
            interaction: None,
        }
    }

    /// How many edits a message has had so far, counting the `edit` events that
    /// target it.
    fn edits_of(&self, target: &str) -> u32 {
        self.events
            .lock()
            .map(|events| {
                events
                    .iter()
                    .filter(|e| e.kind == Kind::Edit && e.target.as_deref() == Some(target))
                    .count() as u32
                    + 1
            })
            .unwrap_or(1)
    }
}

#[async_trait]
impl ChatGateway for RecordingChat {
    /// Sends: records the message and answers with a ref whose id is the event
    /// number, so an edit or a press can find it.
    async fn send(&self, message: Outbound) -> Result<MessageRef, ChatError> {
        let mut event = self.base(Kind::Send, &message.text, &message.buttons);
        event.channel = Some(message.channel.0.clone());
        let n = self.record(event)?;
        Ok(MessageRef {
            channel: message.channel,
            id: n.to_string(),
        })
    }

    /// Edits: records the new text and buttons against the message's id.
    async fn edit(&self, target: &MessageRef, message: Outbound) -> Result<(), ChatError> {
        let mut event = self.base(Kind::Edit, &message.text, &message.buttons);
        event.channel = Some(message.channel.0.clone());
        event.target = Some(target.id.clone());
        event.edits = self.edits_of(&target.id);
        self.record(event)?;
        Ok(())
    }

    /// Adds a reaction to a message.
    async fn react(&self, target: &MessageRef, emoji: &str) -> Result<(), ChatError> {
        let mut event = self.base(Kind::React, "", &[]);
        event.target = Some(target.id.clone());
        event.emoji = Some(emoji.to_string());
        self.record(event)?;
        Ok(())
    }

    /// Removes a reaction from a message.
    async fn unreact(&self, target: &MessageRef, emoji: &str) -> Result<(), ChatError> {
        let mut event = self.base(Kind::Unreact, "", &[]);
        event.target = Some(target.id.clone());
        event.emoji = Some(emoji.to_string());
        self.record(event)?;
        Ok(())
    }

    /// Answers a command or a button press.
    async fn respond(
        &self,
        interaction: &InteractionRef,
        message: Outbound,
    ) -> Result<(), ChatError> {
        let mut event = self.base(Kind::Respond, &message.text, &message.buttons);
        event.channel = Some(message.channel.0.clone());
        event.interaction = Some(interaction.id.clone());
        self.record(event)?;
        Ok(())
    }

    /// Acknowledges a button press without answering it.
    async fn acknowledge(&self, interaction: &InteractionRef) -> Result<(), ChatError> {
        let mut event = self.base(Kind::Acknowledge, "", &[]);
        event.interaction = Some(interaction.id.clone());
        self.record(event)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use letopis_core::chat::{Button, CardAction};
    use letopis_core::ids::ItemId;
    use letopis_testkit::FakeClock;

    /// Two buttons on a send, then an edit of it: two log lines with the right
    /// numbers, labels and actions; the log reads back; the button is pressable
    /// until the edit spends it.
    #[tokio::test]
    async fn a_send_with_buttons_and_an_edit_log_two_readable_lines() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.jsonl");
        let clock = Arc::new(FakeClock::new());
        let chat = RecordingChat::open(clock, path.clone()).unwrap();
        let item = ItemId::new();
        let outbound = Outbound {
            channel: ChannelRef("5001".to_string()),
            text: "Call the dentist?".to_string(),
            buttons: vec![
                Button {
                    label: "Done".to_string(),
                    action: ButtonAction::Card {
                        item,
                        action: CardAction::Done,
                    },
                },
                Button {
                    label: "Not now".to_string(),
                    action: ButtonAction::Card {
                        item,
                        action: CardAction::NotNow,
                    },
                },
            ],
            button_rows: vec![],
            reply_to: None,
            images: Vec::new(),
            lines: Vec::new(),
        };
        let target = chat.send(outbound).await.unwrap();
        assert_eq!(target.id, "1", "the ref carries the event number");
        // Pressable while the buttons stand.
        let found = chat.find_button(1, "Not now");
        assert!(found.is_some(), "the button is pressable by label");
        assert_eq!(
            found.unwrap().1,
            ButtonAction::Card {
                item,
                action: CardAction::NotNow
            },
            "the press finds the button's action"
        );
        // The edit spends the buttons.
        let edit = Outbound {
            buttons: Vec::new(),
            ..Outbound::text(ChannelRef("5001".to_string()), "")
        };
        chat.edit(&target, edit).await.unwrap();
        assert!(
            chat.find_button(1, "Done").is_none(),
            "the edit spent the buttons"
        );
        // The log reads back: two lines, the right numbers, labels and actions.
        let text = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "two events, two lines: {text}");
        let first: Event = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(first.n, 1);
        assert_eq!(first.kind, Kind::Send);
        assert_eq!(first.channel.as_deref(), Some("5001"));
        assert_eq!(first.text, "Call the dentist?");
        assert_eq!(first.edits, 0);
        assert_eq!(first.buttons.len(), 2);
        assert_eq!(first.buttons[0].label, "Done");
        assert_eq!(
            ButtonAction::decode(&first.buttons[0].action),
            Some(ButtonAction::Card {
                item,
                action: CardAction::Done
            }),
            "the button keeps its action"
        );
        assert_eq!(first.buttons[1].label, "Not now");
        let second: Event = serde_json::from_str(lines[1]).unwrap();
        assert_eq!(second.n, 2);
        assert_eq!(second.kind, Kind::Edit);
        assert_eq!(second.target.as_deref(), Some("1"));
        assert_eq!(second.edits, 1, "the first edit of the message");
        assert!(second.buttons.is_empty(), "the edit spends the buttons");
        // Reopen: the log reads back, the numbers continue, spent buttons stay spent.
        let again = RecordingChat::open(Arc::new(FakeClock::new()), path).unwrap();
        assert_eq!(again.events().len(), 2, "the log reads back");
        assert!(again.find_button(1, "Done").is_none(), "the edit spent it");
    }
}
