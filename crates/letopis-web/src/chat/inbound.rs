//! The app chat's inbound helper: what the user types or presses in the
//! chat page becomes the same `Inbound` events Discord and Telegram produce, and the
//! hub's handler runs them. The typed text reaches the handler; the file lines are
//! only for the page.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use letopis_core::chat::{
    ButtonAction, ChannelRef, Inbound, InboundFile, InteractionRef, MessageRef,
};
use letopis_core::error::StoreError;
use letopis_core::ports::{
    AppDirection, AppMessage, AppOutbox, Clock, InboundHandler, NewAppMessage,
};
use thiserror::Error;

use crate::chat::validate_channel;

/// Why the inbound helper refused: fixed texts, never an id or a path.
#[derive(Debug, Error)]
pub enum AppSendError {
    /// The channel is not `app:<local>`.
    #[error("not an app channel")]
    BadChannel,
    /// Nothing to send: the text is empty and there are no files.
    #[error("nothing to send")]
    Empty,
    /// A known key whose row says other words: the message was already
    /// sent with other words, and this send files nothing.
    #[error("That message was already sent with other words.")]
    WordsDiffer,
    /// No such message in that channel: unknown, another channel's, or the user's own.
    #[error("no such message")]
    NoSuchMessage,
    /// The button is not on the message — a stale page pressed something the message
    /// no longer offers.
    #[error("that button is not on the message")]
    NoSuchButton,
    /// The store failed.
    #[error("could not save the message")]
    Store(#[from] StoreError),
}

/// Turns what the user types or presses into the same `Inbound` events Discord and
/// Telegram produce, and hands them to the hub's handler.
pub struct AppInbound {
    outbox: Arc<dyn AppOutbox>,
    handler: Arc<dyn InboundHandler>,
    clock: Arc<dyn Clock>,
    /// The in-process lock of every key in flight: two sends at once with
    /// one key cannot both run the handler.
    keys: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl AppInbound {
    /// A helper over the outbox, the handler and the clock (rule R14).
    pub fn new(
        outbox: Arc<dyn AppOutbox>,
        handler: Arc<dyn InboundHandler>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            outbox,
            handler,
            clock,
            keys: Mutex::new(HashMap::new()),
        }
    }

    /// The user's message: one `In` row — the typed text, then one line per file —
    /// then the same `Inbound::Message` every platform sends, with the typed text only.
    ///
    /// `key` is the browser's message key: a send whose answer was lost is
    /// sent again with the same key and files the same row once. A known key gives
    /// its row back; a row that was never handled runs the handler again, a handled
    /// one does not. A known key whose row says other words is
    /// [`AppSendError::WordsDiffer`], and a key that is not a UUID never arrives —
    /// the routes refuse it with a 400.
    pub async fn send(
        &self,
        channel: &ChannelRef,
        text: &str,
        files: Vec<InboundFile>,
        key: Option<&str>,
    ) -> Result<AppMessage, AppSendError> {
        validate_channel(channel, |_| AppSendError::BadChannel)?;
        if text.trim().is_empty() && files.is_empty() {
            return Err(AppSendError::Empty);
        }
        let wanted = row_text(text, &files);
        match key {
            Some(key) => self.send_keyed(channel, text, files, key, wanted).await,
            None => self.send_unlocked(channel, text, files, None, wanted).await,
        }
    }

    /// One send under its key's in-process lock: the lock is held from
    /// the filing to the marking, so two sends at once with one key cannot both run
    /// the handler. The map's own lock is let go before the await, so keys never
    /// wait on each other; a poisoned map lock recovers — one panicking send must
    /// not wedge the chat. Once the send is through, entries nobody else holds are
    /// dropped under the map's lock, so the map stays beside the sends in flight,
    /// not beside every key ever sent.
    async fn send_keyed(
        &self,
        channel: &ChannelRef,
        text: &str,
        files: Vec<InboundFile>,
        key: &str,
        wanted: String,
    ) -> Result<AppMessage, AppSendError> {
        let lock = {
            let mut locks = self.keys.lock().unwrap_or_else(|e| e.into_inner());
            locks.entry(key.to_string()).or_default().clone()
        };
        let result = {
            let _guard = lock.lock().await;
            self.send_unlocked(channel, text, files, Some(key), wanted)
                .await
        };
        drop(lock);
        let mut locks = self.keys.lock().unwrap_or_else(|e| e.into_inner());
        locks.retain(|_, mutex| Arc::strong_count(mutex) > 1);
        result
    }

    /// One send with no lock on the caller: files the row with its key, runs the
    /// handler and marks the row. A known key gives its row back — handled, the
    /// handler does not run; never handled, it runs again without a second row;
    /// other words, [`AppSendError::WordsDiffer`].
    async fn send_unlocked(
        &self,
        channel: &ChannelRef,
        text: &str,
        files: Vec<InboundFile>,
        key: Option<&str>,
        wanted: String,
    ) -> Result<AppMessage, AppSendError> {
        let (row, known) = self
            .outbox
            .add_app_message_keyed(
                NewAppMessage {
                    channel: channel.clone(),
                    direction: AppDirection::In,
                    text: wanted.clone(),
                    buttons: Vec::new(),
                    lines: Vec::new(),
                    images: Vec::new(),
                    reply_to: None,
                },
                key,
                self.clock.now(),
            )
            .await?;
        if known {
            if row.text != wanted {
                // The key is the browser's, and its row says other words: this send
                // files nothing and the user is told.
                return Err(AppSendError::WordsDiffer);
            }
            if row.handled_at.is_some() {
                // Nothing lost: the row's handler already ran.
                return Ok(row);
            }
            // A row filed but never handled — a crash between the two — runs the
            // handler again, without adding a row.
        }
        self.handler
            .handle(Inbound::Message {
                channel: channel.clone(),
                message: MessageRef {
                    channel: channel.clone(),
                    id: row.id.to_string(),
                },
                text: text.to_string(),
                files,
                at: self.clock.now(),
            })
            .await;
        if key.is_some() {
            let marked = self
                .outbox
                .mark_app_message_handled(row.id, self.clock.now())
                .await;
            if let Err(error) = marked {
                // The message is saved and the handler ran: one more try, and a
                // mark that still fails is a warning, never a refusal — the
                // owner's resend would file a second capture. The line carries the store's own words, never the user's
                // text or the key.
                let again = self
                    .outbox
                    .mark_app_message_handled(row.id, self.clock.now())
                    .await;
                if again.is_err() {
                    tracing::warn!("web: chat mark failed: {error}");
                }
            }
        }
        Ok(row)
    }

    /// A button press: the button must be on the message (a stale page cannot press
    /// something it no longer offers); then the same `Inbound::Button` every platform
    /// sends, with the interaction routed by the `app:` prefix and the token carrying
    /// the channel's local id — exactly Telegram's shape.
    pub async fn press(
        &self,
        channel: &ChannelRef,
        message_id: i64,
        button_id: &str,
    ) -> Result<(), AppSendError> {
        let message = self
            .outbox
            .app_message(message_id)
            .await?
            .filter(|row| row.channel == *channel && row.direction == AppDirection::Out)
            .ok_or(AppSendError::NoSuchMessage)?;
        let action = ButtonAction::decode(button_id)
            .filter(|action| {
                message
                    .buttons
                    .iter()
                    .any(|button| button.action == *action)
            })
            .ok_or(AppSendError::NoSuchButton)?;
        self.handler
            .handle(Inbound::Button {
                channel: channel.clone(),
                message: MessageRef {
                    channel: channel.clone(),
                    id: message_id.to_string(),
                },
                action,
                interaction: InteractionRef {
                    id: "app:".to_string(),
                    token: channel.local_id().unwrap_or_default().to_string(),
                },
            })
            .await;
        Ok(())
    }
}

/// The row's text: the typed text, then one line per file — joined with `\n`.
fn row_text(text: &str, files: &[InboundFile]) -> String {
    let mut parts: Vec<String> = Vec::new();
    if !text.trim().is_empty() {
        parts.push(text.to_string());
    }
    parts.extend(files.iter().map(file_line));
    parts.join("\n")
}

/// One file's line: `(voice message)` for a voice note or an `audio/` mime, `(image)`
/// for an `image/` mime, `(file: <name>)` otherwise — structural, from the mime prefix
/// and the voice flag, never from words in the text. A name is cut to 120 characters
/// with the control characters removed, so it cannot fake a second line.
fn file_line(file: &InboundFile) -> String {
    if file.voice || file.mime.starts_with("audio/") {
        "(voice message)".to_string()
    } else if file.mime.starts_with("image/") {
        "(image)".to_string()
    } else {
        let name = file.name.as_deref().unwrap_or("unnamed");
        let name: String = name.chars().take(120).filter(|c| !c.is_control()).collect();
        format!("(file: {name})")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use letopis_core::admin::{
        AdminReply, ClientView, NewClientToken, PluginPreview, PluginView, ProviderView,
        SecretName, SectionView, SettingsChangeDiff, SettingsChangeView, SettingsDone,
    };
    use letopis_core::api_client::Scope;
    use letopis_core::capture::FileRef;
    use letopis_core::change::UndoTarget;
    use letopis_core::chat::{Button, CardAction, Outbound};
    use letopis_core::error::{ChatError, FetchError, FileError, ModelError, StoreError};
    use letopis_core::ids::{ItemId, RunId};
    use letopis_core::model::TranscribeHint;
    use letopis_core::ports::{
        AdminError, AdminPort, ChatGateway, FileStore, PageFetcher, Transcriber,
    };
    use letopis_core::status::StatusView;
    use letopis_core::web_page::Page;
    use letopis_engine::deps::Deps;
    use letopis_testkit::{FakeClock, Hook, HookedStore, MemoryStore, ScriptedModels};
    use std::collections::BTreeSet;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use crate::auth::service::{AuthService, NoSeed};
    use crate::state::WebState;

    /// A handler that records every event it gets.
    #[derive(Default)]
    struct RecordingHandler {
        events: Mutex<Vec<Inbound>>,
    }

    impl RecordingHandler {
        fn events(&self) -> Vec<Inbound> {
            self.events.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl InboundHandler for RecordingHandler {
        async fn handle(&self, event: Inbound) {
            self.events.lock().unwrap().push(event);
        }
    }

    /// The helper over a memory store and a recording handler.
    fn helper() -> (Arc<MemoryStore>, Arc<RecordingHandler>, AppInbound) {
        let store = Arc::new(MemoryStore::new());
        let handler = Arc::new(RecordingHandler::default());
        let inbound = AppInbound::new(store.clone(), handler.clone(), Arc::new(FakeClock::new()));
        (store, handler, inbound)
    }

    fn file(name: Option<&str>, mime: &str, voice: bool) -> InboundFile {
        InboundFile {
            name: name.map(str::to_string),
            mime: mime.to_string(),
            bytes: vec![1, 2, 3],
            voice,
            duration_secs: None,
        }
    }

    fn owner() -> ChannelRef {
        ChannelRef::app("owner")
    }

    /// `send` stores the `In` row and hands the typed text to the handler.
    #[tokio::test]
    async fn send_stores_the_in_row_and_hands_the_typed_text_to_the_handler() {
        let (store, handler, inbound) = helper();
        let row = inbound
            .send(&owner(), "milk and bread", Vec::new(), None)
            .await
            .unwrap();
        assert_eq!(row.direction, AppDirection::In);
        assert_eq!(row.text, "milk and bread");
        let events = handler.events();
        assert_eq!(events.len(), 1);
        let Inbound::Message {
            channel,
            message,
            text,
            files,
            ..
        } = &events[0]
        else {
            panic!("a message");
        };
        assert_eq!(*channel, owner());
        assert_eq!(text, "milk and bread", "the typed text only");
        assert!(files.is_empty());
        assert_eq!(message.id, row.id.to_string());
        let stored = store.app_message(row.id).await.unwrap().unwrap();
        assert_eq!(stored.text, "milk and bread");
    }

    /// A voice file adds `(voice message)` to the row but not to the handler's text.
    #[tokio::test]
    async fn send_adds_file_lines_to_the_row_but_not_to_the_handler_text() {
        let (store, handler, inbound) = helper();
        inbound
            .send(
                &owner(),
                "hello",
                vec![file(Some("note.ogg"), "audio/ogg", true)],
                None,
            )
            .await
            .unwrap();
        let events = handler.events();
        let Inbound::Message { text, .. } = &events[0] else {
            panic!("a message");
        };
        assert_eq!(text, "hello", "the handler gets the typed text only");
        let rows = store.app_messages_recent("app:owner", 10).await.unwrap();
        assert_eq!(rows[0].text, "hello\n(voice message)");
    }

    /// A file name with newlines stays on one line: control characters are removed.
    #[tokio::test]
    async fn a_file_name_with_newlines_stays_on_one_line() {
        let (store, _handler, inbound) = helper();
        inbound
            .send(
                &owner(),
                "hi",
                vec![file(Some("bad\nname.txt"), "text/plain", false)],
                None,
            )
            .await
            .unwrap();
        let rows = store.app_messages_recent("app:owner", 10).await.unwrap();
        assert_eq!(rows[0].text, "hi\n(file: badname.txt)");
        assert_eq!(rows[0].text.matches('\n').count(), 1, "one line per file");
    }

    /// A file name over 120 characters is cut to 120.
    #[tokio::test]
    async fn a_file_name_over_120_characters_is_cut_to_120() {
        let (store, _handler, inbound) = helper();
        let long = "x".repeat(200);
        inbound
            .send(
                &owner(),
                "hi",
                vec![file(Some(long.as_str()), "text/plain", false)],
                None,
            )
            .await
            .unwrap();
        let rows = store.app_messages_recent("app:owner", 10).await.unwrap();
        let line = rows[0].text.split_once('\n').map(|(_, line)| line).unwrap();
        assert_eq!(line, format!("(file: {})", "x".repeat(120)));
    }

    /// An `image/png` file gives the line `(image)`.
    #[tokio::test]
    async fn an_image_file_gives_the_image_line() {
        let (store, _handler, inbound) = helper();
        inbound
            .send(
                &owner(),
                "hi",
                vec![file(Some("cat.png"), "image/png", false)],
                None,
            )
            .await
            .unwrap();
        let rows = store.app_messages_recent("app:owner", 10).await.unwrap();
        assert_eq!(rows[0].text, "hi\n(image)");
    }

    /// Empty text with no files is `Empty`; a foreign channel is `BadChannel`.
    #[tokio::test]
    async fn send_refuses_empty_and_bad_channels() {
        let (store, handler, inbound) = helper();
        assert!(matches!(
            inbound
                .send(&owner(), "  ", Vec::new(), None)
                .await
                .unwrap_err(),
            AppSendError::Empty
        ));
        assert!(matches!(
            inbound
                .send(
                    &ChannelRef("discord:owner".to_string()),
                    "a",
                    Vec::new(),
                    None
                )
                .await
                .unwrap_err(),
            AppSendError::BadChannel
        ));
        assert!(handler.events().is_empty(), "nothing was handled");
        assert!(
            store
                .app_messages_recent("app:owner", 10)
                .await
                .unwrap()
                .is_empty()
        );
    }

    /// A keyed send files once: the same key gives the row back and the
    /// handler does not run again; a key without the row's words is refused and
    /// files nothing.
    #[tokio::test]
    async fn a_repeated_keyed_send_runs_the_handler_once() {
        let (store, handler, inbound) = helper();
        let key = "44444444-4444-4444-8444-444444444444";
        let first = inbound
            .send(&owner(), "milk", Vec::new(), Some(key))
            .await
            .unwrap();
        let second = inbound
            .send(&owner(), "milk", Vec::new(), Some(key))
            .await
            .unwrap();
        assert_eq!(second.id, first.id, "the same row comes back");
        assert_eq!(handler.events().len(), 1, "the handler ran once");
        let rows = store.app_messages_recent("app:owner", 10).await.unwrap();
        assert_eq!(rows.len(), 1, "the channel holds one row");
        let refused = inbound
            .send(&owner(), "bread", Vec::new(), Some(key))
            .await
            .unwrap_err();
        assert!(
            matches!(refused, AppSendError::WordsDiffer),
            "other words under a known key: {refused}"
        );
        assert_eq!(handler.events().len(), 1, "the refusal ran no handler");
    }

    /// A row that was never handled is handled on resend: the row filed
    /// without a handler runs the handler again on a resend with its key, and the
    /// row after that is not run again.
    #[tokio::test]
    async fn a_row_that_was_never_handled_is_handled_on_resend() {
        let (store, handler, inbound) = helper();
        let key = "55555555-5555-4555-8555-555555555555";
        let filed = store
            .add_app_message_keyed(
                NewAppMessage {
                    channel: owner(),
                    direction: AppDirection::In,
                    text: "milk".to_string(),
                    buttons: Vec::new(),
                    lines: Vec::new(),
                    images: Vec::new(),
                    reply_to: None,
                },
                Some(key),
                FakeClock::new().now(),
            )
            .await
            .unwrap()
            .0;
        assert_eq!(filed.handled_at, None, "filed, never handled");
        let row = inbound
            .send(&owner(), "milk", Vec::new(), Some(key))
            .await
            .unwrap();
        assert_eq!(row.id, filed.id, "the resend is the filed row");
        assert_eq!(handler.events().len(), 1, "the handler ran on the resend");
        let again = inbound
            .send(&owner(), "milk", Vec::new(), Some(key))
            .await
            .unwrap();
        assert_eq!(again.id, filed.id);
        assert_eq!(handler.events().len(), 1, "handled now, never again");
    }

    /// the first mark fails, the second works —
    /// the send still succeeds, the handler ran once, and the row ends handled.
    #[tokio::test]
    async fn the_first_failed_mark_is_retried_once() {
        let inner = Arc::new(MemoryStore::new());
        let handler = Arc::new(RecordingHandler::default());
        let marks = Arc::new(AtomicUsize::new(0));
        let counter = marks.clone();
        let store = Arc::new(HookedStore::new(inner.clone(), move |name| {
            if name == "mark_app_message_handled" && counter.fetch_add(1, Ordering::SeqCst) == 0 {
                Hook::Fail(StoreError::Backend("down once".into()))
            } else {
                Hook::Pass
            }
        }));
        let inbound = AppInbound::new(store, handler.clone(), Arc::new(FakeClock::new()));
        let key = "77777777-7777-4777-8777-777777777777";
        let row = inbound
            .send(&owner(), "milk", Vec::new(), Some(key))
            .await
            .expect("the mark failure is not a refusal");
        assert_eq!(marks.load(Ordering::SeqCst), 2, "the mark ran twice");
        assert_eq!(handler.events().len(), 1, "the handler ran once");
        let stored = inner
            .app_message(row.id)
            .await
            .unwrap()
            .expect("the row stands");
        assert!(
            stored.handled_at.is_some(),
            "the retry marked the row handled"
        );
    }

    /// A handler that holds its event until the test releases it: the
    /// two-sends-at-once test needs the first send inside the handler while the
    /// second one arrives with the same key.
    struct HoldingHandler {
        events: Mutex<Vec<Inbound>>,
        started: tokio::sync::mpsc::UnboundedSender<()>,
        release: Arc<tokio::sync::Notify>,
    }

    impl HoldingHandler {
        fn events(&self) -> Vec<Inbound> {
            self.events.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl InboundHandler for HoldingHandler {
        async fn handle(&self, event: Inbound) {
            self.events.lock().unwrap().push(event);
            let _ = self.started.send(());
            // A second run waits for a release that never comes; the timeout
            // keeps the test from hanging and the counts tell the tale.
            let _ = tokio::time::timeout(Duration::from_millis(500), self.release.notified()).await;
        }
    }

    /// Two sends at once with one key run the handler once: the second send waits for the first's key lock — held inside the
    /// handler — and is still pending while the first is; then both answer the
    /// same row and the handler ran once.
    #[tokio::test]
    async fn two_sends_at_once_with_one_key_run_the_handler_once() {
        let (started_tx, mut started) = tokio::sync::mpsc::unbounded_channel();
        let release = Arc::new(tokio::sync::Notify::new());
        let handler = Arc::new(HoldingHandler {
            events: Mutex::new(Vec::new()),
            started: started_tx,
            release: release.clone(),
        });
        let inbound = Arc::new(AppInbound::new(
            Arc::new(MemoryStore::new()),
            handler.clone(),
            Arc::new(FakeClock::new()),
        ));
        let key = "66666666-6666-4666-8666-666666666666";
        let first = {
            let inbound = Arc::clone(&inbound);
            tokio::spawn(async move { inbound.send(&owner(), "milk", Vec::new(), Some(key)).await })
        };
        tokio::time::timeout(Duration::from_secs(5), started.recv())
            .await
            .expect("the handler started")
            .expect("a signal");
        let mut second = {
            let inbound = Arc::clone(&inbound);
            tokio::spawn(async move { inbound.send(&owner(), "milk", Vec::new(), Some(key)).await })
        };
        // The second send is still pending: the first holds the key's lock inside
        // the handler, and the handler has not run for the second.
        assert!(
            tokio::time::timeout(Duration::from_millis(100), &mut second)
                .await
                .is_err(),
            "the second send waits for the first"
        );
        assert_eq!(
            handler.events().len(),
            1,
            "the handler has not run for the second send"
        );
        release.notify_one();
        let one = first
            .await
            .expect("the first send answers")
            .expect("the send works");
        let two = second
            .await
            .expect("the second send answers")
            .expect("the send works");
        assert_eq!(one.id, two.id, "both answer the same row");
        assert_eq!(handler.events().len(), 1, "the handler ran once");
    }

    /// The map of locks holds only keys in flight:
    /// after the sends are through it is empty, and while one send holds its key
    /// the entry stays beside it.
    #[tokio::test]
    async fn the_key_map_holds_only_keys_in_flight() {
        let (_store, _handler, inbound) = helper();
        for index in 0..100 {
            let key = format!("00000000-0000-4000-8000-{index:012}");
            inbound
                .send(&owner(), "milk", Vec::new(), Some(&key))
                .await
                .unwrap();
            assert!(
                inbound.keys.lock().unwrap().is_empty(),
                "key {index} is dropped once its send is through"
            );
        }
        // While one send holds its key inside the handler, the entry stays.
        let (started_tx, mut started) = tokio::sync::mpsc::unbounded_channel();
        let release = Arc::new(tokio::sync::Notify::new());
        let handler = Arc::new(HoldingHandler {
            events: Mutex::new(Vec::new()),
            started: started_tx,
            release: release.clone(),
        });
        let inbound = Arc::new(AppInbound::new(
            Arc::new(MemoryStore::new()),
            handler,
            Arc::new(FakeClock::new()),
        ));
        let held = {
            let inbound = Arc::clone(&inbound);
            tokio::spawn(async move {
                inbound
                    .send(
                        &owner(),
                        "held",
                        Vec::new(),
                        Some("99999999-9999-4999-8999-999999999999"),
                    )
                    .await
            })
        };
        tokio::time::timeout(Duration::from_secs(5), started.recv())
            .await
            .expect("the handler started")
            .expect("a signal");
        {
            let locks = inbound.keys.lock().unwrap();
            assert!(
                locks.contains_key("99999999-9999-4999-8999-999999999999"),
                "the held key's entry stays while the send holds it"
            );
        }
        release.notify_one();
        held.await
            .expect("the send answers")
            .expect("the send works");
        assert!(
            inbound.keys.lock().unwrap().is_empty(),
            "the entry goes once the send is through"
        );
    }

    /// A press the message carries is forwarded as the same `Inbound::Button`.
    #[tokio::test]
    async fn press_forwards_a_button_the_message_has() {
        let (store, handler, inbound) = helper();
        let button = Button {
            label: "Undo".to_string(),
            action: ButtonAction::Undo(UndoTarget::Run(RunId::new())),
        };
        let row = store
            .add_app_message(
                NewAppMessage {
                    channel: owner(),
                    direction: AppDirection::Out,
                    text: "the card".to_string(),
                    buttons: vec![button.clone()],
                    lines: Vec::new(),
                    images: Vec::new(),
                    reply_to: None,
                },
                FakeClock::new().now(),
            )
            .await
            .unwrap();
        inbound
            .press(&owner(), row.id, &button.action.encode())
            .await
            .unwrap();
        let events = handler.events();
        let Inbound::Button {
            channel,
            message,
            action,
            interaction,
        } = &events[0]
        else {
            panic!("a button");
        };
        assert_eq!(*channel, owner());
        assert_eq!(message.id, row.id.to_string());
        assert_eq!(*action, button.action);
        assert_eq!(interaction.id, "app:");
        assert_eq!(interaction.token, "owner");
    }

    /// A press on an unknown id, on the user's own `In` row, on a decodable button the
    /// message lacks (another item id, the same item with another action) or from another
    /// channel is refused — and nothing reaches the handler.
    #[tokio::test]
    async fn press_refuses_an_unknown_message_an_in_row_and_a_button_the_message_lacks() {
        let (store, handler, inbound) = helper();
        let missing = inbound
            .press(&owner(), 999_999, "c:x:done")
            .await
            .unwrap_err();
        assert!(matches!(missing, AppSendError::NoSuchMessage));
        assert!(handler.events().is_empty(), "nothing reached the handler");
        let in_row = inbound
            .send(&owner(), "my own words", Vec::new(), None)
            .await
            .unwrap();
        let on_in = inbound
            .press(&owner(), in_row.id, "c:x:done")
            .await
            .unwrap_err();
        assert!(matches!(on_in, AppSendError::NoSuchMessage));
        assert_eq!(
            handler.events().len(),
            1,
            "the message was handled, the press was not"
        );
        // The card carries one real button: Done on `item`.
        let item = ItemId::new();
        let action = ButtonAction::Card {
            item,
            action: CardAction::Done,
        };
        let out = store
            .add_app_message(
                NewAppMessage {
                    channel: owner(),
                    direction: AppDirection::Out,
                    text: "the card".to_string(),
                    buttons: vec![Button {
                        label: "Done".to_string(),
                        action,
                    }],
                    lines: Vec::new(),
                    images: Vec::new(),
                    reply_to: None,
                },
                FakeClock::new().now(),
            )
            .await
            .unwrap();
        // A decodable action the message does not carry: another item id, and the same
        // item with another action — both must fail the button check, not the decode.
        let other_item = ButtonAction::Card {
            item: ItemId::new(),
            action: CardAction::Done,
        };
        let stale = inbound
            .press(&owner(), out.id, &other_item.encode())
            .await
            .unwrap_err();
        assert!(matches!(stale, AppSendError::NoSuchButton));
        let other_action = ButtonAction::Card {
            item,
            action: CardAction::NotNow,
        };
        let stale_action = inbound
            .press(&owner(), out.id, &other_action.encode())
            .await
            .unwrap_err();
        assert!(matches!(stale_action, AppSendError::NoSuchButton));
        // The real button from another channel: no such message there.
        let from_other = inbound
            .press(&ChannelRef::app("other"), out.id, &action.encode())
            .await
            .unwrap_err();
        assert!(matches!(from_other, AppSendError::NoSuchMessage));
        assert_eq!(handler.events().len(), 1, "no press reached the handler");
    }

    /// The press interaction routes to the app platform: the id starts with `app:`.
    #[tokio::test]
    async fn the_press_interaction_routes_to_the_app_platform() {
        let (store, handler, inbound) = helper();
        let item = ItemId::new();
        let row = store
            .add_app_message(
                NewAppMessage {
                    channel: owner(),
                    direction: AppDirection::Out,
                    text: "the card".to_string(),
                    buttons: vec![Button {
                        label: "Done".to_string(),
                        action: ButtonAction::Card {
                            item,
                            action: CardAction::Done,
                        },
                    }],
                    lines: Vec::new(),
                    images: Vec::new(),
                    reply_to: None,
                },
                FakeClock::new().now(),
            )
            .await
            .unwrap();
        let action = ButtonAction::Card {
            item,
            action: CardAction::Done,
        };
        inbound
            .press(&owner(), row.id, &action.encode())
            .await
            .unwrap();
        let Inbound::Button { interaction, .. } = &handler.events()[0] else {
            panic!("a button");
        };
        assert!(
            interaction.id.starts_with("app:"),
            "the id routes: {}",
            interaction.id
        );
        assert_eq!(
            ChannelRef(interaction.id.clone()).platform(),
            Some("app"),
            "the prefix is the app platform"
        );
    }

    /// Everything the `with_chat` test never calls: refuses everything.
    struct Unused;

    #[async_trait]
    impl FileStore for Unused {
        async fn put(&self, _: &[u8], _: &str, _: Option<&str>) -> Result<FileRef, FileError> {
            Err(FileError::Io("unused".into()))
        }
        async fn get(&self, sha: &str) -> Result<Vec<u8>, FileError> {
            Err(FileError::NotFound(sha.to_string()))
        }
    }

    #[async_trait]
    impl Transcriber for Unused {
        async fn transcribe(
            &self,
            _: &[u8],
            _: &str,
            _: &TranscribeHint,
        ) -> Result<String, ModelError> {
            Err(ModelError::Call("unused".into()))
        }
    }

    #[async_trait]
    impl PageFetcher for Unused {
        async fn fetch(&self, url: &str) -> Result<Page, FetchError> {
            Err(FetchError::Network {
                message: format!("unused {url}"),
            })
        }
    }

    #[async_trait]
    impl ChatGateway for Unused {
        async fn send(&self, _: Outbound) -> Result<MessageRef, ChatError> {
            Err(ChatError::Refused("unused".into()))
        }
        async fn edit(&self, _: &MessageRef, _: Outbound) -> Result<(), ChatError> {
            Err(ChatError::Refused("unused".into()))
        }
        async fn react(&self, _: &MessageRef, _: &str) -> Result<(), ChatError> {
            Err(ChatError::Refused("unused".into()))
        }
        async fn unreact(&self, _: &MessageRef, _: &str) -> Result<(), ChatError> {
            Err(ChatError::Refused("unused".into()))
        }
        async fn respond(&self, _: &InteractionRef, _: Outbound) -> Result<(), ChatError> {
            Err(ChatError::Refused("unused".into()))
        }
        async fn acknowledge(&self, _: &InteractionRef) -> Result<(), ChatError> {
            Err(ChatError::Refused("unused".into()))
        }
    }

    #[async_trait]
    impl AdminPort for Unused {
        async fn status(&self) -> Result<StatusView, AdminError> {
            Err(AdminError("unused".into()))
        }
        async fn monthly_budget_usd(&self) -> Result<f64, AdminError> {
            Err(AdminError("unused".into()))
        }
        async fn sections(&self) -> Result<Vec<SectionView>, AdminError> {
            Err(AdminError("unused".into()))
        }
        async fn settings_history(&self, _: u32) -> Result<Vec<SettingsChangeView>, AdminError> {
            Err(AdminError("unused".into()))
        }
        async fn set_setting(
            &self,
            _: &str,
            _: &str,
        ) -> Result<AdminReply<SettingsDone>, AdminError> {
            Err(AdminError("unused".into()))
        }
        async fn unset_setting(&self, _: &str) -> Result<AdminReply<SettingsDone>, AdminError> {
            Err(AdminError("unused".into()))
        }
        async fn settings_diffs(&self, _: u32) -> Result<Vec<SettingsChangeDiff>, AdminError> {
            Err(AdminError("unused".into()))
        }
        async fn undo_setting(&self, _: &str) -> Result<AdminReply<String>, AdminError> {
            Err(AdminError("unused".into()))
        }
        async fn undo_needs_stepup(&self, _: &str) -> Result<AdminReply<bool>, AdminError> {
            Err(AdminError("unused".into()))
        }
        async fn apply_settings(&self) -> Result<AdminReply<String>, AdminError> {
            Err(AdminError("unused".into()))
        }
        async fn pending_settings_changes(&self) -> Result<usize, AdminError> {
            Err(AdminError("unused".into()))
        }
        async fn providers(&self) -> Result<Vec<ProviderView>, AdminError> {
            Err(AdminError("unused".into()))
        }
        async fn trust_provider(&self, _: &str, _: bool) -> Result<AdminReply<String>, AdminError> {
            Err(AdminError("unused".into()))
        }
        async fn untrust_provider(&self, _: &str) -> Result<AdminReply<String>, AdminError> {
            Err(AdminError("unused".into()))
        }
        async fn clients(&self) -> Result<Vec<ClientView>, AdminError> {
            Err(AdminError("unused".into()))
        }
        async fn add_client(
            &self,
            _: &str,
            _: bool,
            _: &BTreeSet<Scope>,
        ) -> Result<AdminReply<NewClientToken>, AdminError> {
            Err(AdminError("unused".into()))
        }
        async fn revoke_client(&self, _: &str) -> Result<AdminReply<String>, AdminError> {
            Err(AdminError("unused".into()))
        }
        async fn change_client_scopes(
            &self,
            _: &str,
            _: &[Scope],
            _: &[Scope],
        ) -> Result<AdminReply<BTreeSet<Scope>>, AdminError> {
            Err(AdminError("unused".into()))
        }
        async fn set_client_trusted(
            &self,
            _: &str,
            _: bool,
        ) -> Result<AdminReply<String>, AdminError> {
            Err(AdminError("unused".into()))
        }
        async fn plugin_names(&self) -> Result<Vec<String>, AdminError> {
            Err(AdminError("unused".into()))
        }
        async fn secret_names(&self) -> Result<Vec<SecretName>, AdminError> {
            Err(AdminError("unused".into()))
        }
        async fn plugins(&self) -> Result<Vec<PluginView>, AdminError> {
            Err(AdminError("unused".into()))
        }
        async fn plugin_preview(&self, _: &str) -> Result<AdminReply<PluginPreview>, AdminError> {
            Err(AdminError("unused".into()))
        }
        async fn plugin_approve(&self, _: &str, _: &str) -> Result<AdminReply<String>, AdminError> {
            Err(AdminError("unused".into()))
        }
        async fn plugin_set_enabled(
            &self,
            _: &str,
            _: bool,
        ) -> Result<AdminReply<SettingsDone>, AdminError> {
            Err(AdminError("unused".into()))
        }
    }

    /// `with_chat` stores the helper and `chat()` returns it; `new` leaves it `None`.
    #[test]
    fn with_chat_stores_and_returns_the_helper() {
        let store = Arc::new(MemoryStore::new());
        let clock = Arc::new(FakeClock::new());
        let deps = Deps {
            store: store.clone(),
            files: Arc::new(Unused),
            models: Arc::new(ScriptedModels::new()),
            transcriber: Arc::new(Unused),
            fetcher: Arc::new(Unused),
            clock: clock.clone(),
            chat: Arc::new(Unused),
            embedder: None,
            notifier: None,
            home: Vec::new(),
            morning_on_first_message: false,
            morning_at: None,
            quiet_hours: None,
            attention: Default::default(),
        };
        let auth = Arc::new(AuthService::new(store, Arc::new(NoSeed), clock));
        let state = WebState::new(deps, auth, Arc::new(Unused));
        assert!(state.chat().is_none(), "new leaves the helper out");
        let helper = Arc::new(AppInbound::new(
            Arc::new(MemoryStore::new()),
            Arc::new(RecordingHandler::default()),
            Arc::new(FakeClock::new()),
        ));
        let state = state.with_chat(helper.clone());
        assert!(Arc::ptr_eq(state.chat().unwrap(), &helper));
    }
}
