//! The hub's [`InboundHandler`]: Discord events in, engine calls out.
//! Messages go to intake (which queues the work), commands to [`Commands`], button
//! presses to the undoer, the evening review's card actions or the proposal
//! decisions. Nothing here waits on a model.

use std::sync::Arc;

use async_trait::async_trait;
use letopis_chat::telegram::commands::{CommandTable, Slash};
use letopis_core::capture::CaptureSource;
use letopis_core::chat::{
    APP_PLATFORM, ButtonAction, ChannelRef, Command, Inbound, InboundFile, InteractionRef,
    MessageRef, Outbound,
};
use letopis_core::item::Sensitivity;
use letopis_core::ports::{ChatGateway, InboundHandler};
use letopis_engine::commands::{Commands, lower_sensitivity};
use letopis_engine::deps::Deps;
use letopis_engine::golden;
use letopis_engine::intake::{Incoming, Intake, Upload};
use letopis_engine::process::WATCHING_REACTION;
use letopis_engine::proposals;
use letopis_engine::review;
use letopis_engine::undo::Undoer;

/// How much of an error message chat shows (chat status lines are capped at
/// 200 chars, R13).
const ERROR_CAP: usize = 200;

/// Turns inbound chat events into engine work: intake for messages, the
/// command service for slash commands, the undoer and the evening review's card
/// actions for button presses.
pub struct HubHandler {
    intake: Intake,
    commands: Commands,
    undoer: Undoer,
    chat: Arc<dyn ChatGateway>,
    deps: Deps,
    /// The command table the app's `/` messages parse with — the same one Discord and
    /// Telegram use (`slash_commands()`), no second list.
    commands_table: CommandTable,
}

impl HubHandler {
    /// A handler over the engine services and the chat port answers go through.
    pub fn new(
        intake: Intake,
        commands: Commands,
        undoer: Undoer,
        chat: Arc<dyn ChatGateway>,
        deps: Deps,
    ) -> Self {
        Self {
            intake,
            commands,
            undoer,
            chat,
            deps,
            commands_table: CommandTable::new(),
        }
    }

    /// The user's message: acknowledge with the watching 👀 first, then save it
    /// through intake (the worker processes it and settles the reaction). An
    /// intake failure is told, and the 👀 comes back off.
    async fn on_message(
        &self,
        channel: ChannelRef,
        message: MessageRef,
        text: String,
        files: Vec<InboundFile>,
    ) {
        // A message on an app channel with no files whose text starts with `/` is a
        // command of the same table: the web crate cannot parse them, so the
        // composition root does. `/start` has no hello here — it is filed like any
        // message.
        if channel.platform() == Some(APP_PLATFORM) && files.is_empty() && text.starts_with('/') {
            match self.commands_table.parse(&text) {
                Slash::Command(command) => {
                    self.on_command(
                        channel.clone(),
                        command,
                        InteractionRef {
                            id: "app:".to_string(),
                            token: channel.local_id().unwrap_or_default().to_string(),
                        },
                    )
                    .await;
                    return;
                }
                Slash::Usage(line) => {
                    self.tell(channel.clone(), Outbound::text(channel, line))
                        .await;
                    return;
                }
                Slash::Hello | Slash::Plain => {}
            }
        }
        let uploads = files
            .into_iter()
            .map(|file| Upload {
                bytes: file.bytes,
                mime: file.mime,
                name: file.name,
                duration_secs: file.duration_secs,
            })
            .collect();
        // The watching 👀 goes on before intake: the job settles it (✅ done,
        // ⚠️ given up) when the capture's work ends, and a fast job can settle
        // before the capture is even queued — reacting afterwards would leave
        // both on the message.
        if let Err(e) = self.chat.react(&message, WATCHING_REACTION).await {
            tracing::warn!(error = %e, "discord: could not add the reaction");
        }
        match self
            .intake
            .take(Incoming {
                source: source_of(&channel),
                text,
                uploads,
                channel: Some(channel.0.clone()),
                sensitivity: Sensitivity::Normal,
                message: Some(message.clone()),
                source_turns: Vec::new(),
            })
            .await
        {
            Ok(capture) => {
                tracing::info!(capture = %capture.id, "discord: capture saved");
            }
            Err(e) => {
                tracing::warn!(error = %e, "discord: intake failed");
                // Nothing was saved: the watching reaction comes back off.
                if let Err(e) = self.chat.unreact(&message, WATCHING_REACTION).await {
                    tracing::warn!(error = %e, "discord: could not remove the reaction");
                }
                let text = format!("I couldn't save that: {}", cap(&e.to_string()));
                self.tell(channel.clone(), Outbound::text(channel, text))
                    .await;
            }
        }
    }

    /// A slash command: run it, answer with the reply (ephemeral), or say why
    /// it failed.
    async fn on_command(&self, channel: ChannelRef, command: Command, interaction: InteractionRef) {
        match self.commands.run(&command).await {
            Ok(reply) => {
                let mut out = Outbound::text(channel, reply.text);
                out.buttons = reply.buttons;
                self.answer(&interaction, out).await;
            }
            Err(e) => {
                self.fail(&interaction, channel, "That didn't work", "command", &e)
                    .await;
            }
        }
    }

    /// A button press: undo goes through the undoer, card actions through the
    /// evening review's [`review::act`], proposal decisions through
    /// [`proposals::decide`], "Add to tests" through [`golden::save_from_run`] and a
    /// sensitivity lowering through [`lower_sensitivity`];
    /// then the answer is sent and the original message loses
    /// its buttons (they are spent) — except the golden press, which leaves the
    /// receipt's other buttons (the Undo one) alone, and a refused undo,
    /// which keeps them so the user can press again after undoing the later change. A card reply that carries buttons — the fade
    /// question, a drop confirmation, an undo — goes to the channel as a normal
    /// message instead of an ephemeral answer: an ephemeral message cannot be
    /// edited, so pressing its buttons later would fail the "spend the buttons" edit.
    /// A proposal press acknowledges the press first, then edits the card itself to
    /// show the decision — exactly one interaction response. A card reply with
    /// buttons is likewise acknowledged before it is sent.
    async fn on_button(
        &self,
        channel: ChannelRef,
        message: MessageRef,
        action: ButtonAction,
        interaction: InteractionRef,
    ) {
        match action {
            ButtonAction::Undo(target) => {
                // the receipt's Undo button names the filing run; the user's
                // undo takes the capture's follow-up runs with it. The log pages and
                // `/undo` do not pass through here. A lookup that fails is answered,
                // never a silent `Run`: that would undo only the filing, leave the
                // follow-up fixes and spend the buttons.
                match self.undoer.owner_target(target).await {
                    Ok(target) => match self.undoer.reply(target).await {
                        Ok((text, keep_buttons)) => {
                            self.answer(&interaction, Outbound::text(channel.clone(), text))
                                .await;
                            // A refused undo keeps the buttons: the user can undo
                            // the later change and press again. Anything else spends them —
                            // an empty outbound edits the message to nothing but "no buttons":
                            // the text stays, the buttons go.
                            if !keep_buttons {
                                self.retool(&message, Outbound::text(channel, "")).await;
                            }
                        }
                        Err(e) => {
                            self.fail(
                                &interaction,
                                channel.clone(),
                                "I couldn't undo that",
                                "undo",
                                &e,
                            )
                            .await;
                        }
                    },
                    Err(e) => {
                        self.fail(
                            &interaction,
                            channel.clone(),
                            "I couldn't undo that",
                            "undo",
                            &e,
                        )
                        .await;
                    }
                }
            }
            ButtonAction::Card { item, action } => {
                match review::act_on_message(&self.deps, item, action, Some(&message)).await {
                    Ok(reply) => {
                        let mut out = Outbound::text(channel.clone(), reply.text);
                        out.buttons = reply.buttons;
                        if out.buttons.is_empty() {
                            // A plain acknowledgement: ephemeral is fine, it
                            // carries no buttons to press later.
                            self.answer(&interaction, out).await;
                        } else {
                            // A reply with buttons goes to the channel, replying
                            // to the card message so it shows which item it is
                            // about.
                            out.reply_to = Some(message.clone());
                            // The press is acknowledged **before** the send:
                            // the send is the slower call, and acknowledging after
                            // it lets the platform show "interaction failed".
                            self.ack(&interaction).await;
                            self.tell(channel.clone(), out).await;
                        }
                        // The card's buttons are spent: edit the message so they go. A
                        // review message with several cards is drawn again from its asks: the answered entry shows its answer and loses its row,
                        // the others stay. Any other message just loses its buttons.
                        let edit = self.review_edit(&channel, &message).await;
                        self.retool(&message, edit).await;
                    }
                    Err(e) => {
                        self.fail(
                            &interaction,
                            channel,
                            "I couldn't do that",
                            "card action",
                            &e,
                        )
                        .await;
                    }
                }
            }
            ButtonAction::Proposal { id, action } => {
                match proposals::decide(&self.deps, id, action).await {
                    Ok(reply) => {
                        // Edit the card to show the decision:
                        // "Accepted by you" with the Undo button, "Rejected", or
                        // "Later"; the decision buttons go.
                        let mut out = Outbound::text(channel, reply.text);
                        out.buttons = reply.buttons;
                        // The press is acknowledged **before** the edit:
                        // the edit is the slower call, and acknowledging after it
                        // lets the platform show "interaction failed". Exactly one
                        // interaction response per press, as before.
                        self.ack(&interaction).await;
                        self.retool(&message, out).await;
                    }
                    Err(e) => {
                        self.fail(
                            &interaction,
                            channel,
                            "I couldn't decide that",
                            "proposal decision",
                            &e,
                        )
                        .await;
                    }
                }
            }
            ButtonAction::AddGolden { capture, run } => {
                // The "Add to tests" button on a correcting receipt: save the
                // correction as a golden case and answer with its number. The receipt
                // keeps its other buttons (the Undo one), so nothing is edited; the
                // press is acknowledged exactly once.
                match golden::save_from_run(&self.deps, capture, run).await {
                    Ok(golden::SavedGolden::Saved { number }) => {
                        let text = format!("Saved as a test case (#{}).", number);
                        self.answer(&interaction, Outbound::text(channel, text))
                            .await;
                    }
                    Ok(golden::SavedGolden::Already { number }) => {
                        let text = format!("Already saved as a test case (#{}).", number);
                        self.answer(&interaction, Outbound::text(channel, text))
                            .await;
                    }
                    Ok(golden::SavedGolden::Undone) => {
                        // The user undid the correcting run before pressing: nothing
                        // to save as a test.
                        let text = "That correction was undone.".to_string();
                        self.answer(&interaction, Outbound::text(channel, text))
                            .await;
                    }
                    Err(e) => {
                        self.fail(
                            &interaction,
                            channel,
                            "I couldn't save that as a test",
                            "test case",
                            &e,
                        )
                        .await;
                    }
                }
            }
            ButtonAction::LowerSensitivity { item, seen } => {
                // the `/sensitivity` confirm button's press lowers the
                // item and answers the interaction with the reply's text and
                // buttons. Nothing goes to the channel and nothing is edited: an
                // ephemeral message cannot be edited, and a second press on the
                // old confirm button answers "already normal" or "changed",
                // which is harmless.
                match lower_sensitivity(&self.deps, item, seen).await {
                    Ok(reply) => {
                        let mut out = Outbound::text(channel, reply.text);
                        out.buttons = reply.buttons;
                        self.answer(&interaction, out).await;
                    }
                    Err(e) => {
                        self.fail(
                            &interaction,
                            channel,
                            "I couldn't do that",
                            "sensitivity",
                            &e,
                        )
                        .await;
                    }
                }
            }
        }
    }

    /// The edit that follows a card press on `message`: the review message drawn again
    /// from its asks when it is one with several cards, else an empty edit that
    /// keeps the text and drops the buttons. A failed read is logged and falls back to the
    /// empty edit — the press itself already went through.
    async fn review_edit(&self, channel: &ChannelRef, message: &MessageRef) -> Outbound {
        match review::render_message(&self.deps, message).await {
            Ok(Some(rendered)) => {
                let mut out = Outbound::text(channel.clone(), rendered.text);
                out.buttons = rendered.buttons;
                out.button_rows = rendered.rows;
                out
            }
            Ok(None) => Outbound::text(channel.clone(), ""),
            Err(e) => {
                tracing::warn!(error = %e, "discord: could not redraw the review message");
                Outbound::text(channel.clone(), "")
            }
        }
    }

    /// Answers an interaction, logging a failed answer (there is nowhere else
    /// to put it: the user already waited).
    async fn answer(&self, interaction: &InteractionRef, out: Outbound) {
        if let Err(e) = self.chat.respond(interaction, out).await {
            tracing::warn!(error = %e, "discord: could not answer the interaction");
        }
    }

    /// A failed action: the warn and the capped ephemeral answer every error arm
    /// shares. The log line is `discord: {what} failed`; the answer is
    /// `"{prefix}: {error}"`, capped at [`ERROR_CAP`].
    async fn fail(
        &self,
        interaction: &InteractionRef,
        channel: ChannelRef,
        prefix: &str,
        what: &str,
        error: &(dyn std::fmt::Display + Send + Sync),
    ) {
        let detail = error.to_string();
        tracing::warn!(error = %detail, "discord: {what} failed");
        let text = format!("{prefix}: {}", cap(&detail));
        self.answer(interaction, Outbound::text(channel, text))
            .await;
    }

    /// Acknowledges a button press whose follow-up goes elsewhere, logging a failed
    /// acknowledgement (the action ran; only the platform's "interaction failed"
    /// hint is at stake).
    async fn ack(&self, interaction: &InteractionRef) {
        if let Err(e) = self.chat.acknowledge(interaction).await {
            tracing::warn!(error = %e, "discord: could not acknowledge the button press");
        }
    }

    /// Sends a message to a channel, logging a failure.
    async fn tell(&self, channel: ChannelRef, out: Outbound) {
        if let Err(e) = self.chat.send(out).await {
            tracing::warn!(channel = %channel, error = %e, "discord: could not send the message");
        }
    }

    /// Edits a message (dropping its buttons), logging a failure.
    async fn retool(&self, target: &MessageRef, out: Outbound) {
        if let Err(e) = self.chat.edit(target, out).await {
            tracing::warn!(message = %target.id, error = %e, "discord: could not edit the message");
        }
    }
}

#[async_trait]
impl InboundHandler for HubHandler {
    /// Handles one event; slow work belongs to the job queue, not here.
    async fn handle(&self, event: Inbound) {
        match event {
            Inbound::Message {
                channel,
                message,
                text,
                files,
                ..
            } => self.on_message(channel, message, text, files).await,
            Inbound::Command {
                channel,
                command,
                interaction,
            } => self.on_command(channel, command, interaction).await,
            Inbound::Button {
                channel,
                message,
                action,
                interaction,
            } => self.on_button(channel, message, action, interaction).await,
        }
    }
}

/// The first [`ERROR_CAP`] characters of `text`, char-safely (R13).
fn cap(text: &str) -> String {
    text.chars().take(ERROR_CAP).collect()
}

/// The capture source of a message from `channel`: its platform's, Discord for a ref with none
/// (the older bare channel ids).
fn source_of(channel: &ChannelRef) -> CaptureSource {
    match channel.platform() {
        Some(letopis_chat::telegram::PLATFORM) => CaptureSource::Telegram,
        Some(APP_PLATFORM) => CaptureSource::App,
        _ => CaptureSource::Discord,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use letopis_core::capture::{CaptureKind, CaptureSource, NewCapture, capture_job_key};
    use letopis_core::change::{ChangeOp, ChangeSet, ItemDraft, ItemPatch, RunKind, UndoTarget};
    use letopis_core::chat::{Button, CardAction};
    use letopis_core::error::{FetchError, FileError, ModelError, StoreError};
    use letopis_core::ids::{ItemId, ProposalId};
    use letopis_core::item::{ItemKind, ItemStatus, Sensitivity, Strength};
    use letopis_core::job::{CapturePayload, JobKind};
    use letopis_core::model::TranscribeHint;
    use letopis_core::ports::{
        AppDirection, AppOutbox, CaptureRepo, ChangeLogRead, FileStore, GoldenRepo, ItemRead,
        JobQueue, KnowledgeWrite, PageFetcher, ProposalRepo, ReviewRepo, Transcriber,
    };
    use letopis_core::proposal::{NewProposal, ProposalDecision, ProposalKind, ProposalState};
    use letopis_core::web_page::Page;
    use letopis_engine::deps::Deps;
    use letopis_testkit::{FakeClock, Hook, HookedStore, MemoryStore, ScriptedModels};
    use letopis_web::chat::{AppChat, AppInbound};
    use std::sync::Mutex;

    /// A file store that accepts everything: the slash-with-a-file test stores one file.
    struct AcceptingFileStore;

    #[async_trait]
    impl FileStore for AcceptingFileStore {
        async fn put(
            &self,
            bytes: &[u8],
            mime: &str,
            name: Option<&str>,
        ) -> Result<letopis_core::capture::FileRef, FileError> {
            Ok(letopis_core::capture::FileRef {
                sha256: format!("{:02x}", bytes.first().copied().unwrap_or(0)),
                mime: mime.to_string(),
                name: name.map(str::to_string),
                bytes: bytes.len() as u64,
                duration_secs: None,
            })
        }

        async fn get(&self, sha: &str) -> Result<Vec<u8>, FileError> {
            Err(FileError::NotFound(sha.to_string()))
        }
    }

    /// A file store that refuses everything: the handler tests send no files.
    #[derive(Debug, Default)]
    struct EmptyFileStore;

    #[async_trait]
    impl FileStore for EmptyFileStore {
        async fn put(
            &self,
            _bytes: &[u8],
            _mime: &str,
            _name: Option<&str>,
        ) -> Result<letopis_core::capture::FileRef, FileError> {
            Err(FileError::Io("the handler tests store no files".into()))
        }

        async fn get(&self, _sha256: &str) -> Result<Vec<u8>, FileError> {
            Err(FileError::Io("the handler tests read no files".into()))
        }
    }

    /// A transcriber that refuses everything: the handler never transcribes.
    #[derive(Debug, Default)]
    struct EmptyTranscriber;

    #[async_trait]
    impl Transcriber for EmptyTranscriber {
        async fn transcribe(
            &self,
            _audio: &[u8],
            _mime: &str,
            _hint: &TranscribeHint,
        ) -> Result<String, ModelError> {
            Err(ModelError::Call(
                "the handler tests never transcribe".into(),
            ))
        }
    }

    /// A page fetcher that refuses everything: the handler never fetches.
    #[derive(Debug, Default)]
    struct EmptyPageFetcher;

    #[async_trait]
    impl PageFetcher for EmptyPageFetcher {
        async fn fetch(&self, url: &str) -> Result<Page, FetchError> {
            Err(FetchError::Network {
                message: format!("the handler tests never fetch {url}"),
            })
        }
    }

    /// A recording chat: everything sent, reacted, unreacted, answered, acknowledged and edited
    /// is kept. `events` keeps one ordered timeline of the sends, edits, answers and
    /// acknowledgements, so an order test can check what came first.
    #[derive(Debug, Default)]
    struct RecordingChat {
        sent: Mutex<Vec<Outbound>>,
        reacts: Mutex<Vec<(String, String)>>,
        unreacts: Mutex<Vec<(String, String)>>,
        responded: Mutex<Vec<Outbound>>,
        acknowledged: Mutex<Vec<String>>,
        edited: Mutex<Vec<(String, Outbound)>>,
        events: Mutex<Vec<String>>,
    }

    impl RecordingChat {
        fn sent(&self) -> Vec<Outbound> {
            self.sent.lock().unwrap().clone()
        }

        fn reacts(&self) -> Vec<(String, String)> {
            self.reacts.lock().unwrap().clone()
        }

        fn unreacts(&self) -> Vec<(String, String)> {
            self.unreacts.lock().unwrap().clone()
        }

        fn responded(&self) -> Vec<Outbound> {
            self.responded.lock().unwrap().clone()
        }

        fn acknowledged(&self) -> Vec<String> {
            self.acknowledged.lock().unwrap().clone()
        }

        fn edited(&self) -> Vec<(String, Outbound)> {
            self.edited.lock().unwrap().clone()
        }

        /// The calls in order: `"send"`, `"edit"`, `"respond"` or `"ack"`.
        fn events(&self) -> Vec<String> {
            self.events.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl ChatGateway for RecordingChat {
        async fn send(
            &self,
            message: Outbound,
        ) -> Result<MessageRef, letopis_core::error::ChatError> {
            let target = MessageRef {
                channel: message.channel.clone(),
                id: "sent".to_string(),
            };
            self.sent.lock().unwrap().push(message);
            self.events.lock().unwrap().push("send".to_string());
            Ok(target)
        }

        async fn edit(
            &self,
            target: &MessageRef,
            message: Outbound,
        ) -> Result<(), letopis_core::error::ChatError> {
            self.edited
                .lock()
                .unwrap()
                .push((target.id.clone(), message));
            self.events.lock().unwrap().push("edit".to_string());
            Ok(())
        }

        async fn react(
            &self,
            target: &MessageRef,
            emoji: &str,
        ) -> Result<(), letopis_core::error::ChatError> {
            self.reacts
                .lock()
                .unwrap()
                .push((target.id.clone(), emoji.to_string()));
            Ok(())
        }

        async fn unreact(
            &self,
            target: &MessageRef,
            emoji: &str,
        ) -> Result<(), letopis_core::error::ChatError> {
            self.unreacts
                .lock()
                .unwrap()
                .push((target.id.clone(), emoji.to_string()));
            Ok(())
        }

        async fn respond(
            &self,
            _interaction: &InteractionRef,
            message: Outbound,
        ) -> Result<(), letopis_core::error::ChatError> {
            self.responded.lock().unwrap().push(message);
            self.events.lock().unwrap().push("respond".to_string());
            Ok(())
        }

        async fn acknowledge(
            &self,
            interaction: &InteractionRef,
        ) -> Result<(), letopis_core::error::ChatError> {
            self.acknowledged
                .lock()
                .unwrap()
                .push(interaction.id.clone());
            self.events.lock().unwrap().push("ack".to_string());
            Ok(())
        }
    }

    /// The harness: an in-memory store, a fake clock and a recording chat.
    fn deps(chat: Arc<RecordingChat>) -> (Deps, Arc<MemoryStore>) {
        deps_with_files(chat, Arc::new(EmptyFileStore))
    }

    /// The harness with a given file store: the slash-with-a-file test stores one file.
    fn deps_with_files(
        chat: Arc<RecordingChat>,
        files: Arc<dyn FileStore>,
    ) -> (Deps, Arc<MemoryStore>) {
        let store = Arc::new(MemoryStore::default());
        let clock = Arc::new(FakeClock::new());
        let deps = Deps {
            store: store.clone(),
            files,
            models: Arc::new(ScriptedModels::new()),
            transcriber: Arc::new(EmptyTranscriber),
            fetcher: Arc::new(EmptyPageFetcher),
            clock,
            chat,
            embedder: None,
            notifier: None,
            home: Vec::new(),
            morning_on_first_message: false,
            morning_at: None,
            quiet_hours: None,
            attention: Default::default(),
        };
        (deps, store)
    }

    fn handler(deps: Deps, chat: Arc<RecordingChat>) -> HubHandler {
        handler_on(deps, chat)
    }

    fn handler_on(deps: Deps, chat: Arc<dyn ChatGateway>) -> HubHandler {
        HubHandler::new(
            Intake::new(deps.clone()),
            Commands::new(deps.clone()),
            Undoer::new(deps.clone()),
            chat,
            deps,
        )
    }

    /// A `Message` saves a capture, queues its job with the source message, and
    /// reacts 👀 on the message while the capture waits.
    #[tokio::test]
    async fn a_message_saves_a_capture_and_reacts() {
        let chat = Arc::new(RecordingChat::default());
        let (deps, store) = deps(chat.clone());
        let now = deps.clock.now();
        let handler = handler(deps, chat.clone());
        let channel = ChannelRef("5001".to_string());
        let message = MessageRef {
            channel: channel.clone(),
            id: "1001".to_string(),
        };
        handler
            .handle(Inbound::Message {
                channel,
                message,
                text: "milk and bread".to_string(),
                files: Vec::new(),
                at: jiff::Timestamp::UNIX_EPOCH,
            })
            .await;
        let captures = store
            .recent_captures(jiff::Timestamp::UNIX_EPOCH, 10)
            .await
            .unwrap();
        assert_eq!(captures.len(), 1, "one capture is saved");
        assert_eq!(captures[0].input.raw_text, "milk and bread");
        assert!(
            store.seen(&capture_job_key(captures[0].id)).await.unwrap(),
            "the process job is queued"
        );
        // The queued job carries the source message, so it can settle the reaction.
        let job = store
            .claim(
                &[JobKind::process_capture()],
                now,
                jiff::SignedDuration::from_mins(10),
            )
            .await
            .unwrap()
            .expect("the process job is claimable");
        let payload: CapturePayload = serde_json::from_value(job.payload).unwrap();
        assert_eq!(payload.capture, captures[0].id);
        assert_eq!(
            payload.source,
            Some(MessageRef {
                channel: ChannelRef("5001".to_string()),
                id: "1001".to_string(),
            }),
            "the source message reaches the job"
        );
        assert_eq!(
            chat.reacts(),
            vec![("1001".to_string(), "👀".to_string())],
            "the message got the watching reaction"
        );
        assert!(chat.unreacts().is_empty(), "nothing is removed yet");
    }

    /// A message on a `telegram:` channel is saved with the Telegram source, so its receipt goes
    /// back to the same channel.
    #[tokio::test]
    async fn a_telegram_message_is_a_telegram_capture() {
        let chat = Arc::new(RecordingChat::default());
        let (deps, store) = deps(chat.clone());
        let handler = handler(deps, chat.clone());
        let channel = ChannelRef("telegram:42".to_string());
        handler
            .handle(Inbound::Message {
                channel: channel.clone(),
                message: MessageRef {
                    channel,
                    id: "7".to_string(),
                },
                text: "buy bread".to_string(),
                files: Vec::new(),
                at: jiff::Timestamp::UNIX_EPOCH,
            })
            .await;
        let captures = store
            .recent_captures(jiff::Timestamp::UNIX_EPOCH, 10)
            .await
            .unwrap();
        assert_eq!(captures[0].input.source, CaptureSource::Telegram);
        assert_eq!(captures[0].reply_channel(), Some("telegram:42"));
        assert_eq!(
            chat.reacts(),
            vec![("7".to_string(), "👀".to_string())],
            "the watching reaction goes to the message on the same Telegram chat"
        );
    }

    /// A chat that keeps every reaction and every send in one ordered timeline,
    /// and at each reaction records whether any capture's process job is already
    /// queued: the watching 👀 must be on **before** the job can settle it, so
    /// at the 👀 react the queue must still be empty.
    #[derive(Debug)]
    struct OrderingChat {
        store: Arc<MemoryStore>,
        events: Mutex<Vec<String>>,
    }

    impl OrderingChat {
        fn new(store: Arc<MemoryStore>) -> Self {
            Self {
                store,
                events: Mutex::new(Vec::new()),
            }
        }

        fn events(&self) -> Vec<String> {
            self.events.lock().unwrap().clone()
        }

        /// Whether any saved capture already has its process job queued.
        async fn queued(&self) -> bool {
            let captures = self
                .store
                .recent_captures(jiff::Timestamp::UNIX_EPOCH, 10)
                .await
                .unwrap();
            for capture in captures {
                if self.store.seen(&capture_job_key(capture.id)).await.unwrap() {
                    return true;
                }
            }
            false
        }
    }

    #[async_trait]
    impl ChatGateway for OrderingChat {
        async fn send(
            &self,
            message: Outbound,
        ) -> Result<MessageRef, letopis_core::error::ChatError> {
            self.events
                .lock()
                .unwrap()
                .push(format!("send:{}", message.text));
            Ok(MessageRef {
                channel: message.channel,
                id: "msg".to_string(),
            })
        }

        async fn edit(
            &self,
            _target: &MessageRef,
            _message: Outbound,
        ) -> Result<(), letopis_core::error::ChatError> {
            Ok(())
        }

        async fn react(
            &self,
            _target: &MessageRef,
            emoji: &str,
        ) -> Result<(), letopis_core::error::ChatError> {
            let queued = self.queued().await;
            self.events
                .lock()
                .unwrap()
                .push(format!("react:{emoji}:queued={queued}"));
            Ok(())
        }

        async fn unreact(
            &self,
            _target: &MessageRef,
            emoji: &str,
        ) -> Result<(), letopis_core::error::ChatError> {
            self.events.lock().unwrap().push(format!("unreact:{emoji}"));
            Ok(())
        }

        async fn respond(
            &self,
            _interaction: &InteractionRef,
            _message: Outbound,
        ) -> Result<(), letopis_core::error::ChatError> {
            Ok(())
        }

        async fn acknowledge(
            &self,
            _interaction: &InteractionRef,
        ) -> Result<(), letopis_core::error::ChatError> {
            Ok(())
        }
    }

    /// A handler over the given store and ordering chat.
    fn ordering_handler(store: Arc<MemoryStore>, chat: Arc<OrderingChat>) -> HubHandler {
        let deps = Deps {
            store,
            files: Arc::new(EmptyFileStore),
            models: Arc::new(ScriptedModels::new()),
            transcriber: Arc::new(EmptyTranscriber),
            fetcher: Arc::new(EmptyPageFetcher),
            clock: Arc::new(FakeClock::new()),
            chat: chat.clone(),
            embedder: None,
            notifier: None,
            home: Vec::new(),
            morning_on_first_message: false,
            morning_at: None,
            quiet_hours: None,
            attention: Default::default(),
        };
        HubHandler::new(
            Intake::new(deps.clone()),
            Commands::new(deps.clone()),
            Undoer::new(deps.clone()),
            chat,
            deps,
        )
    }

    /// The watching 👀 goes on before the capture is queued: a fast job can
    /// settle the reaction before intake finishes, and reacting afterwards would
    /// leave 👀 and ✅ side by side.
    #[tokio::test]
    async fn the_watching_reaction_goes_on_before_the_job_is_queued() {
        let store = Arc::new(MemoryStore::default());
        let chat = Arc::new(OrderingChat::new(store.clone()));
        let handler = ordering_handler(store, chat.clone());
        let channel = ChannelRef("5001".to_string());
        let message = MessageRef {
            channel: channel.clone(),
            id: "1001".to_string(),
        };
        handler
            .handle(Inbound::Message {
                channel,
                message,
                text: "milk and bread".to_string(),
                files: Vec::new(),
                at: jiff::Timestamp::UNIX_EPOCH,
            })
            .await;
        assert_eq!(
            chat.events(),
            vec!["react:👀:queued=false".to_string()],
            "the 👀 is on before any capture is queued"
        );
    }

    /// A failed intake: the 👀 goes on, comes back off, and the "I couldn't save
    /// that" message still goes out.
    #[tokio::test]
    async fn a_failed_intake_takes_the_watching_reaction_back() {
        let store = Arc::new(MemoryStore::default());
        let chat = Arc::new(OrderingChat::new(store.clone()));
        let handler = ordering_handler(store, chat.clone());
        let channel = ChannelRef("5001".to_string());
        let message = MessageRef {
            channel: channel.clone(),
            id: "1001".to_string(),
        };
        handler
            .handle(Inbound::Message {
                channel,
                message,
                text: "   ".to_string(), // nothing to save: intake refuses
                files: Vec::new(),
                at: jiff::Timestamp::UNIX_EPOCH,
            })
            .await;
        let events = chat.events();
        assert_eq!(events.len(), 3, "react, unreact, tell: {events:?}");
        assert_eq!(events[0], "react:👀:queued=false");
        assert_eq!(events[1], "unreact:👀");
        assert!(
            events[2].starts_with("send:I couldn't save that"),
            "the failure message stays: {events:?}"
        );
    }

    /// An undo button runs the undoer, answers with the result and edits the
    /// original message to drop its buttons.
    #[tokio::test]
    async fn an_undo_button_undoes_answers_and_clears_the_buttons() {
        let chat = Arc::new(RecordingChat::default());
        let (deps, store) = deps(chat.clone());
        let handler = handler(deps, chat.clone());
        // Seed one run: a created item, the target of the undo.
        let set = ChangeSet {
            run: RunKind::User,
            capture: None,
            ops: vec![ChangeOp::Create {
                draft: ItemDraft::new(ItemKind::Note, "milk"),
                reason: "test fixture".to_string(),
            }],
            role: None,
            model: None,
        };
        let applied = store.apply(set, jiff::Timestamp::UNIX_EPOCH).await.unwrap();
        let channel = ChannelRef("5001".to_string());
        let message = MessageRef {
            channel: channel.clone(),
            id: "1001".to_string(),
        };
        handler
            .handle(Inbound::Button {
                channel,
                message,
                action: ButtonAction::Undo(UndoTarget::Run(applied.run)),
                interaction: InteractionRef {
                    id: "777".to_string(),
                    token: "tok".to_string(),
                },
            })
            .await;
        let responded = chat.responded();
        assert_eq!(responded.len(), 1, "one answer is sent");
        assert!(
            responded[0].text.starts_with("Undone:"),
            "the answer confirms the undo: {}",
            responded[0].text
        );
        let edited = chat.edited();
        assert_eq!(edited.len(), 1, "the original message is edited");
        assert_eq!(edited[0].0, "1001");
        assert!(edited[0].1.buttons.is_empty(), "the edit drops the buttons");
    }

    /// The receipt's Undo succeeds after the check edited: the button names the
    /// filing run, the handler turns it into the filing target, and the undo takes the
    /// check's fix with it — the item is taken back, the answer says the follow-ups went.
    #[tokio::test]
    async fn the_receipt_undo_succeeds_after_the_check_edited() {
        let chat = Arc::new(RecordingChat::default());
        let (deps, store) = deps(chat.clone());
        let handler = handler(deps.clone(), chat.clone());
        let capture = store
            .save_capture(
                NewCapture {
                    source: CaptureSource::Cli,
                    kind: CaptureKind::Text,
                    raw_text: "pay rent".to_string(),
                    files: Vec::new(),
                    said_at: deps.clock.now(),
                    channel: None,
                    imported_from: None,
                    sensitivity: Sensitivity::Normal,
                },
                deps.clock.now(),
            )
            .await
            .unwrap();
        let filing = store
            .apply(
                ChangeSet {
                    run: RunKind::Filing,
                    capture: Some(capture.id),
                    ops: vec![ChangeOp::Create {
                        draft: ItemDraft::new(ItemKind::Task, "Pay rent"),
                        reason: "test fixture".to_string(),
                    }],
                    role: None,
                    model: None,
                },
                deps.clock.now(),
            )
            .await
            .unwrap();
        let item = filing.changes.first().unwrap().item.unwrap();
        // The check edits the filing's item an hour later.
        store
            .apply(
                ChangeSet {
                    run: RunKind::Check,
                    capture: Some(capture.id),
                    ops: vec![ChangeOp::Update {
                        id: item,
                        patch: ItemPatch {
                            body: Some("said at the desk".to_string()),
                            ..ItemPatch::default()
                        },
                        reason: "test fixture".to_string(),
                    }],
                    role: None,
                    model: None,
                },
                deps.clock.now() + jiff::SignedDuration::from_hours(1),
            )
            .await
            .unwrap();
        handler
            .handle(Inbound::Button {
                channel: ChannelRef("5001".to_string()),
                message: MessageRef {
                    channel: ChannelRef("5001".to_string()),
                    id: "1001".to_string(),
                },
                action: ButtonAction::Undo(UndoTarget::Run(filing.run)),
                interaction: InteractionRef {
                    id: "777".to_string(),
                    token: "tok".to_string(),
                },
            })
            .await;
        let responded = chat.responded();
        assert_eq!(responded.len(), 1, "one answer is sent");
        assert!(
            responded[0].text.starts_with("Undone:"),
            "the answer confirms the undo: {}",
            responded[0].text
        );
        assert!(
            responded[0]
                .text
                .ends_with("Its follow-up fixes were undone too."),
            "the answer says the follow-ups went: {}",
            responded[0].text
        );
        let taken = store.item(item).await.unwrap().unwrap();
        assert_eq!(
            taken.status,
            ItemStatus::Removed,
            "the filing is taken back"
        );
        assert_eq!(taken.body, "", "the check's fix is reverted with it");
        assert_eq!(chat.edited().len(), 1, "the buttons are spent");
    }

    /// The user's undo does not fall back silently: when the run's kind
    /// cannot be read, the handler answers its "I couldn't undo that" and keeps the
    /// buttons — nothing is undone, no follow-up fix is left behind.
    #[tokio::test]
    async fn a_filing_undo_whose_lookup_fails_keeps_its_buttons() {
        let chat = Arc::new(RecordingChat::default());
        let (deps, store) = deps(chat.clone());
        let capture = store
            .save_capture(
                NewCapture {
                    source: CaptureSource::Cli,
                    kind: CaptureKind::Text,
                    raw_text: "pay rent".to_string(),
                    files: Vec::new(),
                    said_at: deps.clock.now(),
                    channel: None,
                    imported_from: None,
                    sensitivity: Sensitivity::Normal,
                },
                deps.clock.now(),
            )
            .await
            .unwrap();
        let filing = store
            .apply(
                ChangeSet {
                    run: RunKind::Filing,
                    capture: Some(capture.id),
                    ops: vec![ChangeOp::Create {
                        draft: ItemDraft::new(ItemKind::Task, "Pay rent"),
                        reason: "test fixture".to_string(),
                    }],
                    role: None,
                    model: None,
                },
                deps.clock.now(),
            )
            .await
            .unwrap();
        let item = filing.changes.first().unwrap().item.unwrap();
        // A store that cannot read the run's rows.
        let mut deps = deps;
        deps.store = Arc::new(HookedStore::new(store.clone(), |name| {
            if name == "run_changes" {
                Hook::Fail(StoreError::Backend("down in this test".to_string()))
            } else {
                Hook::Pass
            }
        }));
        handler_on(deps, chat.clone())
            .handle(Inbound::Button {
                channel: ChannelRef("5001".to_string()),
                message: MessageRef {
                    channel: ChannelRef("5001".to_string()),
                    id: "1001".to_string(),
                },
                action: ButtonAction::Undo(UndoTarget::Run(filing.run)),
                interaction: InteractionRef {
                    id: "777".to_string(),
                    token: "tok".to_string(),
                },
            })
            .await;
        let responded = chat.responded();
        assert_eq!(responded.len(), 1, "one answer is sent");
        assert!(
            responded[0].text.starts_with("I couldn't undo that"),
            "the answer is the failure: {}",
            responded[0].text
        );
        assert!(
            chat.edited().is_empty(),
            "a failed lookup keeps the buttons: {:?}",
            chat.edited()
        );
        assert_eq!(
            store.item(item).await.unwrap().unwrap().status,
            ItemStatus::Open,
            "nothing was undone"
        );
    }

    /// A refused undo keeps its buttons: the user can undo the later
    /// change and press again, so the handler answers with the sentence that
    /// names the run to undo first and leaves the message alone.
    #[tokio::test]
    async fn a_blocked_undo_button_keeps_its_buttons() {
        let chat = Arc::new(RecordingChat::default());
        let (deps, store) = deps(chat.clone());
        let handler = handler(deps.clone(), chat.clone());
        let set = ChangeSet {
            run: RunKind::User,
            capture: None,
            ops: vec![ChangeOp::Create {
                draft: ItemDraft::new(ItemKind::Note, "milk"),
                reason: "test fixture".to_string(),
            }],
            role: None,
            model: None,
        };
        let applied = store.apply(set, deps.clock.now()).await.unwrap();
        let item = applied.changes.first().unwrap().item.unwrap();
        Undoer::new(deps.clone())
            .undo(UndoTarget::Run(applied.run))
            .await
            .unwrap();
        // The item changes an hour after the undo stands.
        let later = deps.clock.now() + jiff::SignedDuration::from_hours(1);
        let touch = ChangeSet {
            run: RunKind::User,
            capture: None,
            ops: vec![ChangeOp::Update {
                id: item,
                patch: ItemPatch {
                    status: Some(ItemStatus::Open),
                    ..ItemPatch::default()
                },
                reason: "test fixture".to_string(),
            }],
            role: None,
            model: None,
        };
        store.apply(touch, later).await.unwrap();
        let undo_run = store
            .recent_runs(Some(RunKind::Undo), 5)
            .await
            .unwrap()
            .remove(0)
            .run;
        let channel = ChannelRef("5001".to_string());
        handler
            .handle(Inbound::Button {
                channel: channel.clone(),
                message: MessageRef {
                    channel: channel.clone(),
                    id: "1001".to_string(),
                },
                action: ButtonAction::Undo(UndoTarget::Run(undo_run)),
                interaction: InteractionRef {
                    id: "777".to_string(),
                    token: "tok".to_string(),
                },
            })
            .await;
        let responded = chat.responded();
        assert_eq!(responded.len(), 1, "one answer is sent");
        assert!(
            responded[0]
                .text
                .starts_with("Not undone: it was changed later ("),
            "the answer names the run to undo first: {}",
            responded[0].text
        );
        assert!(
            responded[0].text.ends_with("Undo that change first."),
            "{}",
            responded[0].text
        );
        assert!(
            chat.edited().is_empty(),
            "a blocked undo keeps the buttons: {:?}",
            chat.edited()
        );
    }

    /// A card button press acts on the item through the engine, answers with the
    /// reply, and clears the card's buttons. The Done reply carries an
    /// Undo button, so it goes to the channel as a normal message:
    /// an ephemeral reply could not be edited when its buttons are pressed later.
    #[tokio::test]
    async fn a_card_button_acts_and_clears_the_buttons() {
        let chat = Arc::new(RecordingChat::default());
        let (deps, store) = deps(chat.clone());
        let handler = handler(deps, chat.clone());
        // Seed one open task: the card's item.
        let set = ChangeSet {
            run: RunKind::User,
            capture: None,
            ops: vec![ChangeOp::Create {
                draft: ItemDraft::new(ItemKind::Task, "Call the dentist"),
                reason: "test fixture".to_string(),
            }],
            role: None,
            model: None,
        };
        let item = store
            .apply(set, jiff::Timestamp::UNIX_EPOCH)
            .await
            .unwrap()
            .created(0)
            .unwrap();
        let channel = ChannelRef("5001".to_string());
        let message = MessageRef {
            channel: channel.clone(),
            id: "1001".to_string(),
        };
        handler
            .handle(Inbound::Button {
                channel,
                message,
                action: ButtonAction::Card {
                    item,
                    action: CardAction::Done,
                },
                interaction: InteractionRef {
                    id: "777".to_string(),
                    token: "tok".to_string(),
                },
            })
            .await;
        // The engine acted: the task is done.
        assert_eq!(
            store.item(item).await.unwrap().unwrap().status,
            ItemStatus::Done
        );
        // The reply confirms — as a channel message, because it carries the Undo
        // button — and the card's buttons are cleared.
        let sent = chat.sent();
        assert_eq!(sent.len(), 1, "the reply went to the channel");
        assert!(
            sent[0].text.starts_with("Done: Call the dentist."),
            "the reply confirms the card action: {}",
            sent[0].text
        );
        assert_eq!(sent[0].buttons.len(), 1, "the reply offers the undo");
        assert!(chat.responded().is_empty(), "nothing ephemeral");
        let edited = chat.edited();
        assert_eq!(edited.len(), 1, "the original message is edited");
        assert!(edited[0].1.buttons.is_empty(), "the edit drops the buttons");
    }

    /// A card press that arrives on Telegram (channel `telegram:<chat>`, interaction
    /// `telegram:<callback id>`) goes through the chat router: the Undo-carrying reply is sent
    /// to the Telegram gateway, the press is acknowledged there, and the spent card's buttons
    /// are dropped by an empty-text edit that reaches it too.
    #[tokio::test]
    async fn a_telegram_press_sends_acknowledges_and_edits_through_the_router() {
        let telegram = Arc::new(RecordingChat::default());
        let (deps, store) = deps(telegram.clone());
        let router =
            Arc::new(crate::chat_router::ChatRouter::new().with("telegram", telegram.clone()));
        let handler = handler_on(deps, router);
        let set = ChangeSet {
            run: RunKind::User,
            capture: None,
            ops: vec![ChangeOp::Create {
                draft: ItemDraft::new(ItemKind::Task, "Call the dentist"),
                reason: "test fixture".to_string(),
            }],
            role: None,
            model: None,
        };
        let item = store
            .apply(set, jiff::Timestamp::UNIX_EPOCH)
            .await
            .unwrap()
            .created(0)
            .unwrap();
        let channel = ChannelRef("telegram:42".to_string());
        let message = MessageRef {
            channel: channel.clone(),
            id: "77".to_string(),
        };
        press_card(
            &handler,
            &channel,
            &message,
            item,
            CardAction::Done,
            "telegram:cb9",
        )
        .await;
        let sent = telegram.sent();
        assert_eq!(sent.len(), 1, "the reply reached the Telegram gateway");
        assert_eq!(sent[0].channel.0, "telegram:42");
        assert_eq!(telegram.acknowledged(), ["telegram:cb9"]);
        let edited = telegram.edited();
        assert_eq!(edited.len(), 1, "the retool reached Telegram");
        assert_eq!(edited[0].0, "77");
        assert_eq!(
            edited[0].1.text, "",
            "empty text: keep the text, drop the buttons"
        );
        assert!(edited[0].1.buttons.is_empty());
    }

    /// A card reply that carries buttons (here: the drop confirmation
    /// for a promised item) goes to the channel as a normal message, not as an
    /// ephemeral answer — an ephemeral message cannot be edited, so pressing its
    /// buttons later would fail the hub's "spend the buttons" edit.
    #[tokio::test]
    async fn a_reply_with_buttons_goes_to_the_channel_not_an_ephemeral_answer() {
        let chat = Arc::new(RecordingChat::default());
        let (deps, store) = deps(chat.clone());
        let handler = handler(deps, chat.clone());
        // Seed one promised intention: dropping it asks for confirmation first.
        let set = ChangeSet {
            run: RunKind::User,
            capture: None,
            ops: vec![ChangeOp::Create {
                draft: {
                    let mut draft = ItemDraft::new(ItemKind::Intention, "Send Ivan the photos");
                    draft.strength = Some(Strength::Promised);
                    draft
                },
                reason: "test fixture".to_string(),
            }],
            role: None,
            model: None,
        };
        let item = store
            .apply(set, jiff::Timestamp::UNIX_EPOCH)
            .await
            .unwrap()
            .created(0)
            .unwrap();
        let channel = ChannelRef("5001".to_string());
        let message = MessageRef {
            channel: channel.clone(),
            id: "1001".to_string(),
        };
        handler
            .handle(Inbound::Button {
                channel,
                message: message.clone(),
                action: ButtonAction::Card {
                    item,
                    action: CardAction::Drop,
                },
                interaction: InteractionRef {
                    id: "777".to_string(),
                    token: "tok".to_string(),
                },
            })
            .await;
        // The confirmation is a channel message with its confirm button; nothing
        // ephemeral went out, and the item is not dropped before confirming.
        assert!(
            chat.responded().is_empty(),
            "nothing ephemeral: its buttons could not be edited later"
        );
        let sent = chat.sent();
        assert_eq!(sent.len(), 1, "the confirmation is a channel message");
        assert!(sent[0].text.contains("promised"), "{}", sent[0].text);
        assert_eq!(sent[0].buttons.len(), 1, "one confirm button");
        assert_eq!(
            sent[0].reply_to,
            Some(message),
            "the confirmation replies to the card, so it shows which item it is about"
        );
        assert_eq!(
            store.item(item).await.unwrap().unwrap().status,
            ItemStatus::Open,
            "the promised item waits for the confirmation"
        );
        assert_eq!(
            chat.edited().len(),
            1,
            "the pressed card's buttons are cleared"
        );
    }

    /// a card reply with buttons is acknowledged **before** it is sent — the
    /// send is the slower call, and acknowledging after it lets the platform show
    /// "interaction failed". The card edit comes last, as before.
    #[tokio::test]
    async fn a_card_reply_with_buttons_is_acknowledged_before_it_is_sent() {
        let chat = Arc::new(RecordingChat::default());
        let (deps, store) = deps(chat.clone());
        let now = deps.clock.now();
        let handler = handler(deps, chat.clone());
        // The Done reply carries the Undo button: the buttoned path.
        let item = seed_item(&store, ItemKind::Task, "Call the dentist", None, now).await;
        let channel = ChannelRef("5001".to_string());
        let message = MessageRef {
            channel: channel.clone(),
            id: "1001".to_string(),
        };
        press_card(&handler, &channel, &message, item, CardAction::Done, "777").await;
        assert_eq!(
            chat.events(),
            vec!["ack".to_string(), "send".to_string(), "edit".to_string()],
            "the press is acknowledged before the reply is sent and the card edited"
        );
    }

    /// Seeds one item of `kind` and `title` with an optional strength, at `at` (a user
    /// run), and returns its id.
    async fn seed_item(
        store: &MemoryStore,
        kind: ItemKind,
        title: &str,
        strength: Option<Strength>,
        at: jiff::Timestamp,
    ) -> ItemId {
        let mut draft = ItemDraft::new(kind, title);
        draft.strength = strength;
        let set = ChangeSet {
            run: RunKind::User,
            capture: None,
            ops: vec![ChangeOp::Create {
                draft,
                reason: "test fixture".to_string(),
            }],
            role: None,
            model: None,
        };
        store.apply(set, at).await.unwrap().created(0).unwrap()
    }

    /// Presses one card button and handles it through `handler`.
    async fn press_card(
        handler: &HubHandler,
        channel: &ChannelRef,
        message: &MessageRef,
        item: ItemId,
        action: CardAction,
        interaction_id: &str,
    ) {
        handler
            .handle(Inbound::Button {
                channel: channel.clone(),
                message: message.clone(),
                action: ButtonAction::Card { item, action },
                interaction: InteractionRef {
                    id: interaction_id.to_string(),
                    token: "tok".to_string(),
                },
            })
            .await;
    }

    /// Every button press gets exactly one interaction response —
    /// the ephemeral answer on the plain path, the deferred-update acknowledgement on
    /// the buttoned path — so Discord never shows "This interaction failed" although
    /// the action ran.
    #[tokio::test]
    async fn every_button_press_gets_exactly_one_interaction_response() {
        let chat = Arc::new(RecordingChat::default());
        let (deps, store) = deps(chat.clone());
        // The items must be recent: an old one would go to the background on Not now
        // instead of counting a skip.
        let now = deps.clock.now();
        let handler = handler(deps, chat.clone());
        let task = seed_item(&store, ItemKind::Task, "Call the dentist", None, now).await;
        let finish = seed_item(&store, ItemKind::Task, "Water the plants", None, now).await;
        let promised = seed_item(
            &store,
            ItemKind::Intention,
            "Send Ivan the photos",
            Some(Strength::Promised),
            now,
        )
        .await;
        let channel = ChannelRef("5001".to_string());
        let message = MessageRef {
            channel: channel.clone(),
            id: "1001".to_string(),
        };
        // The first three skips are plain acks: an ephemeral answer, no acknowledgement.
        for n in 1..=3 {
            press_card(
                &handler,
                &channel,
                &message,
                task,
                CardAction::NotNow,
                &format!("p{n}"),
            )
            .await;
        }
        assert_eq!(chat.responded().len(), 3, "three plain answers");
        assert!(chat.acknowledged().is_empty(), "no acknowledgement yet");
        // The fourth skip asks the fade question: its reply carries buttons, so it goes
        // to the channel and the press is acknowledged instead of answered.
        press_card(&handler, &channel, &message, task, CardAction::NotNow, "p4").await;
        assert_eq!(
            chat.responded().len(),
            3,
            "the fade question is not an ephemeral answer"
        );
        assert_eq!(
            chat.acknowledged(),
            vec!["p4".to_string()],
            "exactly one acknowledgement"
        );
        assert_eq!(chat.sent().len(), 1, "the question went to the channel");
        assert_eq!(
            chat.sent()[0].reply_to,
            Some(message.clone()),
            "the question replies to the card, so it shows which item it is about"
        );
        // Done: the reply carries the Undo button — channel message + acknowledgement.
        press_card(&handler, &channel, &message, finish, CardAction::Done, "p5").await;
        assert_eq!(chat.responded().len(), 3, "still no fourth answer");
        assert_eq!(
            chat.acknowledged(),
            vec!["p4".to_string(), "p5".to_string()],
            "the Done press is acknowledged"
        );
        assert_eq!(chat.sent().len(), 2, "the Done reply went to the channel");
        // Drop on a promised item: the confirmation carries a button — same path.
        press_card(
            &handler,
            &channel,
            &message,
            promised,
            CardAction::Drop,
            "p6",
        )
        .await;
        assert_eq!(chat.responded().len(), 3, "still three answers");
        assert_eq!(
            chat.acknowledged(),
            vec!["p4".to_string(), "p5".to_string(), "p6".to_string()],
            "the drop confirmation is acknowledged"
        );
        assert_eq!(chat.sent().len(), 3, "the confirmation went to the channel");
    }

    /// The nudge card's Wake and Background buttons ride the same card path as the
    /// review cards — Wake lifts the dormant flag through an undoable user run and, like
    /// Done, carries an Undo button, so its reply goes to the channel and the press is
    /// acknowledged; Background sets the review-state flag with a plain ephemeral answer.
    /// Both clear the card's buttons.
    #[tokio::test]
    async fn the_nudge_buttons_wake_and_background() {
        let chat = Arc::new(RecordingChat::default());
        let (deps, store) = deps(chat.clone());
        let handler = handler(deps, chat.clone());
        // One dormant item: the nudge card's subject.
        let set = ChangeSet {
            run: RunKind::User,
            capture: None,
            ops: vec![ChangeOp::Create {
                draft: {
                    let mut draft = ItemDraft::new(ItemKind::Task, "Car service at Ivan's");
                    draft.dormant = true;
                    draft
                },
                reason: "test fixture".to_string(),
            }],
            role: None,
            model: None,
        };
        let item = store
            .apply(set, jiff::Timestamp::UNIX_EPOCH)
            .await
            .unwrap()
            .created(0)
            .unwrap();
        let channel = ChannelRef("5001".to_string());
        let message = MessageRef {
            channel: channel.clone(),
            id: "1001".to_string(),
        };
        // Wake: the item is awake; the reply carries the Undo button, so it goes to the
        // channel and the press is acknowledged, and the card's buttons are spent.
        press_card(&handler, &channel, &message, item, CardAction::Wake, "w1").await;
        assert!(
            !store.item(item).await.unwrap().unwrap().dormant,
            "wake lifts the dormant flag"
        );
        assert_eq!(chat.responded().len(), 0, "nothing ephemeral");
        assert_eq!(chat.sent().len(), 1, "the reply went to the channel");
        assert_eq!(chat.sent()[0].text, "OK, it's back.");
        assert_eq!(chat.sent()[0].buttons.len(), 1, "the reply offers the undo");
        assert_eq!(
            chat.acknowledged(),
            vec!["w1".to_string()],
            "exactly one acknowledgement"
        );
        assert_eq!(chat.edited().len(), 1, "the card's buttons are cleared");
        // Background: the review-state flag, a plain ephemeral answer.
        press_card(
            &handler,
            &channel,
            &message,
            item,
            CardAction::Background,
            "w2",
        )
        .await;
        let states = store.review_states(&[item]).await.unwrap();
        assert!(states[0].background, "background sets the review flag");
        assert_eq!(chat.responded().len(), 1, "one ephemeral answer");
        assert_eq!(chat.responded()[0].text, "OK, I'll leave it.");
        assert_eq!(chat.edited().len(), 2, "both cards' buttons are cleared");
    }

    /// Seeds one note-only proposal of `kind` and returns its id.
    async fn seed_proposal(store: &MemoryStore, kind: ProposalKind) -> ProposalId {
        store
            .add_proposal(
                NewProposal {
                    kind,
                    summary: "Link the dentist task to Ivan".to_string(),
                    evidence: Vec::new(),
                    change: ChangeSet::new(RunKind::Tidy, None),
                    sensitivity: Sensitivity::Normal,
                    source_run: None,
                },
                jiff::Timestamp::UNIX_EPOCH,
            )
            .await
            .unwrap()
            .id
    }

    /// Presses one proposal button and handles it through `handler`.
    async fn press_proposal(
        handler: &HubHandler,
        channel: &ChannelRef,
        message: &MessageRef,
        id: ProposalId,
        action: ProposalDecision,
        interaction_id: &str,
    ) {
        handler
            .handle(Inbound::Button {
                channel: channel.clone(),
                message: message.clone(),
                action: ButtonAction::Proposal { id, action },
                interaction: InteractionRef {
                    id: interaction_id.to_string(),
                    token: "tok".to_string(),
                },
            })
            .await;
    }

    /// An Accept press decides the proposal, applies its change as a user
    /// run, edits the card to "Accepted by you" with the Undo button, and acknowledges the press exactly once — nothing
    /// ephemeral, nothing else sent.
    #[tokio::test]
    async fn a_proposal_press_accepts_edits_the_card_and_acks_once() {
        let chat = Arc::new(RecordingChat::default());
        let (deps, store) = deps(chat.clone());
        let handler = handler(deps, chat.clone());
        // A proposal whose change creates an item: Accept has something to undo.
        let id = store
            .add_proposal(
                NewProposal {
                    kind: ProposalKind::Link,
                    summary: "Link the dentist task to Ivan".to_string(),
                    evidence: Vec::new(),
                    change: ChangeSet {
                        run: RunKind::Tidy,
                        capture: None,
                        ops: vec![ChangeOp::Create {
                            draft: ItemDraft::new(ItemKind::Note, "The dentist called back"),
                            reason: "the dream found it".to_string(),
                        }],
                        role: None,
                        model: None,
                    },
                    sensitivity: Sensitivity::Normal,
                    source_run: None,
                },
                jiff::Timestamp::UNIX_EPOCH,
            )
            .await
            .unwrap()
            .id;
        let channel = ChannelRef("5001".to_string());
        let message = MessageRef {
            channel: channel.clone(),
            id: "1001".to_string(),
        };
        press_proposal(
            &handler,
            &channel,
            &message,
            id,
            ProposalDecision::Accept,
            "777",
        )
        .await;
        let proposal = store.get_proposal(id).await.unwrap().unwrap();
        assert_eq!(proposal.state, ProposalState::Accepted);
        // The change went through as a user run.
        let live = store.list_items(&Default::default()).await.unwrap();
        assert!(
            live.iter()
                .any(|item| item.title == "The dentist called back"),
            "the accepted change applied"
        );
        // The card itself shows the decision, with the Undo button left on it.
        let edited = chat.edited();
        assert_eq!(edited.len(), 1, "the card is edited");
        assert_eq!(edited[0].0, "1001");
        assert!(
            edited[0].1.text.ends_with("\n-# ✓ accepted"),
            "{}",
            edited[0].1.text
        );
        assert_eq!(edited[0].1.buttons.len(), 1, "Undo stays on Accept");
        // Exactly one interaction response: the acknowledgement.
        assert_eq!(chat.acknowledged(), vec!["777".to_string()]);
        assert!(chat.responded().is_empty(), "nothing ephemeral");
        assert!(chat.sent().is_empty(), "nothing else goes out");
    }

    /// a proposal press is acknowledged **before** the card edit — the edit
    /// is the slower call, and acknowledging after it lets the platform show
    /// "interaction failed".
    #[tokio::test]
    async fn a_proposal_press_is_acknowledged_before_the_card_edit() {
        let chat = Arc::new(RecordingChat::default());
        let (deps, store) = deps(chat.clone());
        let handler = handler(deps, chat.clone());
        let id = seed_proposal(&store, ProposalKind::Contradiction).await;
        let channel = ChannelRef("5001".to_string());
        let message = MessageRef {
            channel: channel.clone(),
            id: "1001".to_string(),
        };
        press_proposal(
            &handler,
            &channel,
            &message,
            id,
            ProposalDecision::Accept,
            "777",
        )
        .await;
        assert_eq!(
            chat.events(),
            vec!["ack".to_string(), "edit".to_string()],
            "the press is acknowledged before the card edit"
        );
    }

    /// A Reject press edits the card to "Rejected" with no buttons and
    /// acknowledges once; a second press on the decided proposal answers "Already
    /// decided." on the edited card.
    #[tokio::test]
    async fn a_reject_press_and_a_second_press() {
        let chat = Arc::new(RecordingChat::default());
        let (deps, store) = deps(chat.clone());
        let handler = handler(deps, chat.clone());
        let id = seed_proposal(&store, ProposalKind::Contradiction).await;
        let channel = ChannelRef("5001".to_string());
        let message = MessageRef {
            channel: channel.clone(),
            id: "1001".to_string(),
        };
        press_proposal(
            &handler,
            &channel,
            &message,
            id,
            ProposalDecision::Reject,
            "777",
        )
        .await;
        let proposal = store.get_proposal(id).await.unwrap().unwrap();
        assert_eq!(proposal.state, ProposalState::Rejected);
        let edited = chat.edited();
        assert_eq!(edited.len(), 1);
        assert!(
            edited[0].1.text.ends_with("\n-# ✗ rejected"),
            "{}",
            edited[0].1.text
        );
        assert!(edited[0].1.buttons.is_empty(), "no buttons after Reject");
        assert_eq!(chat.acknowledged(), vec!["777".to_string()]);
        // The second press: already decided, and still exactly one response.
        press_proposal(
            &handler,
            &channel,
            &message,
            id,
            ProposalDecision::Accept,
            "778",
        )
        .await;
        let proposal = store.get_proposal(id).await.unwrap().unwrap();
        assert_eq!(proposal.state, ProposalState::Rejected, "the first holds");
        let edited = chat.edited();
        assert_eq!(edited.len(), 2);
        assert!(
            edited[1].1.text.ends_with("\n-# already decided"),
            "{}",
            edited[1].1.text
        );
        assert_eq!(
            chat.acknowledged(),
            vec!["777".to_string(), "778".to_string()],
            "exactly one acknowledgement per press"
        );
    }

    /// An app message is an app capture: the source, the reply channel and the watching
    /// reaction, through the `AppChat`-backed router and the `AppInbound` helper.
    #[tokio::test]
    async fn an_app_message_is_an_app_capture() {
        let (deps, store) = deps(Arc::new(RecordingChat::default()));
        let clock = deps.clock.clone();
        let router = Arc::new(
            crate::chat_router::ChatRouter::new()
                .with("app", Arc::new(AppChat::new(store.clone(), clock.clone()))),
        );
        let handler = Arc::new(handler_on(deps.clone(), router));
        let inbound = AppInbound::new(store.clone(), handler, clock);
        inbound
            .send(
                &ChannelRef::app("owner"),
                "milk and bread",
                Vec::new(),
                None,
            )
            .await
            .unwrap();
        let captures = store
            .recent_captures(jiff::Timestamp::UNIX_EPOCH, 10)
            .await
            .unwrap();
        assert_eq!(captures.len(), 1, "one capture is saved");
        assert_eq!(captures[0].input.source, CaptureSource::App);
        assert_eq!(captures[0].reply_channel(), Some("app:owner"));
        let rows = store.app_messages_recent("app:owner", 10).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].reactions,
            vec!["👀".to_string()],
            "the watching reaction is on the row"
        );
    }

    /// An app `/` command answers in the outbox: one `Out` row, no capture saved.
    #[tokio::test]
    async fn an_app_slash_command_answers_in_the_outbox() {
        let (deps, store) = deps(Arc::new(RecordingChat::default()));
        let clock = deps.clock.clone();
        let router = Arc::new(
            crate::chat_router::ChatRouter::new()
                .with("app", Arc::new(AppChat::new(store.clone(), clock.clone()))),
        );
        let handler = Arc::new(handler_on(deps.clone(), router));
        let inbound = AppInbound::new(store.clone(), handler, clock);
        inbound
            .send(&ChannelRef::app("owner"), "/status", Vec::new(), None)
            .await
            .unwrap();
        let rows = store.app_messages_recent("app:owner", 10).await.unwrap();
        let outs: Vec<_> = rows
            .iter()
            .filter(|row| row.direction == AppDirection::Out)
            .collect();
        assert_eq!(outs.len(), 1, "one Out row");
        assert!(!outs[0].text.is_empty(), "the reply has text");
        assert!(
            store
                .recent_captures(jiff::Timestamp::UNIX_EPOCH, 10)
                .await
                .unwrap()
                .is_empty(),
            "no capture saved"
        );
    }

    /// A `/` command with bad words is answered with the usage line: `/forget` with no
    /// number, and a command with a wrong parameter.
    #[tokio::test]
    async fn an_app_slash_with_bad_words_is_answered_with_usage() {
        let (deps, store) = deps(Arc::new(RecordingChat::default()));
        let clock = deps.clock.clone();
        let router = Arc::new(
            crate::chat_router::ChatRouter::new()
                .with("app", Arc::new(AppChat::new(store.clone(), clock.clone()))),
        );
        let handler = Arc::new(handler_on(deps.clone(), router));
        let inbound = AppInbound::new(store.clone(), handler, clock);
        inbound
            .send(&ChannelRef::app("owner"), "/forget", Vec::new(), None)
            .await
            .unwrap();
        inbound
            .send(
                &ChannelRef::app("owner"),
                "/tests not-a-number",
                Vec::new(),
                None,
            )
            .await
            .unwrap();
        let rows = store.app_messages_recent("app:owner", 10).await.unwrap();
        let usages: Vec<_> = rows
            .iter()
            .filter(|row| row.direction == AppDirection::Out)
            .collect();
        assert_eq!(usages.len(), 2, "two usage lines");
        for row in usages {
            assert!(row.text.starts_with("Usage:"), "{}", row.text);
        }
    }

    /// An unknown `/` word is filed like any message: `/etc/hosts` saves a capture.
    #[tokio::test]
    async fn an_unknown_slash_is_filed_like_any_message() {
        let (deps, store) = deps(Arc::new(RecordingChat::default()));
        let clock = deps.clock.clone();
        let router = Arc::new(
            crate::chat_router::ChatRouter::new()
                .with("app", Arc::new(AppChat::new(store.clone(), clock.clone()))),
        );
        let handler = Arc::new(handler_on(deps.clone(), router));
        let inbound = AppInbound::new(store.clone(), handler, clock);
        inbound
            .send(&ChannelRef::app("owner"), "/etc/hosts", Vec::new(), None)
            .await
            .unwrap();
        let captures = store
            .recent_captures(jiff::Timestamp::UNIX_EPOCH, 10)
            .await
            .unwrap();
        assert_eq!(captures.len(), 1, "the message is filed");
        assert_eq!(captures[0].input.raw_text, "/etc/hosts");
    }

    /// A `/` command with a file attached on an app channel is filed like any message:
    /// the slash path needs a message with no files.
    #[tokio::test]
    async fn an_app_slash_with_a_file_is_filed_like_any_message() {
        let (deps, store) = deps_with_files(
            Arc::new(RecordingChat::default()),
            Arc::new(AcceptingFileStore),
        );
        let clock = deps.clock.clone();
        let router = Arc::new(
            crate::chat_router::ChatRouter::new()
                .with("app", Arc::new(AppChat::new(store.clone(), clock.clone()))),
        );
        let handler = Arc::new(handler_on(deps.clone(), router));
        let inbound = AppInbound::new(store.clone(), handler, clock);
        inbound
            .send(
                &ChannelRef::app("owner"),
                "/status",
                vec![InboundFile {
                    name: Some("note.txt".to_string()),
                    mime: "text/plain".to_string(),
                    bytes: vec![1],
                    voice: false,
                    duration_secs: None,
                }],
                None,
            )
            .await
            .unwrap();
        let captures = store
            .recent_captures(jiff::Timestamp::UNIX_EPOCH, 10)
            .await
            .unwrap();
        assert_eq!(captures.len(), 1, "the message is filed, not answered");
        assert_eq!(captures[0].input.raw_text, "/status");
    }

    /// A `/` message on a Discord channel is filed like any message: the slash path is
    /// the app's alone.
    #[tokio::test]
    async fn a_slash_on_a_discord_channel_is_filed_like_any_message() {
        let chat = Arc::new(RecordingChat::default());
        let (deps, store) = deps(chat.clone());
        let handler = handler(deps, chat.clone());
        let channel = ChannelRef("5001".to_string());
        handler
            .handle(Inbound::Message {
                channel: channel.clone(),
                message: MessageRef {
                    channel,
                    id: "9".to_string(),
                },
                text: "/status".to_string(),
                files: Vec::new(),
                at: jiff::Timestamp::UNIX_EPOCH,
            })
            .await;
        let captures = store
            .recent_captures(jiff::Timestamp::UNIX_EPOCH, 10)
            .await
            .unwrap();
        assert_eq!(captures.len(), 1, "the message is filed, not answered");
    }

    /// An app proposal press edits the card to the decision and acknowledges safely:
    /// the card row's text becomes the decision text, its buttons the Undo button, and
    /// no second row is stored for the acknowledgement.
    #[tokio::test]
    async fn an_app_proposal_press_edits_the_card_and_is_ack_safe() {
        let (deps, store) = deps(Arc::new(RecordingChat::default()));
        let clock = deps.clock.clone();
        let router = Arc::new(
            crate::chat_router::ChatRouter::new()
                .with("app", Arc::new(AppChat::new(store.clone(), clock.clone()))),
        );
        let handler = Arc::new(handler_on(deps.clone(), router));
        let inbound = AppInbound::new(store.clone(), handler, clock.clone());
        // A proposal whose change creates an item: Accept has something to undo.
        let id = store
            .add_proposal(
                NewProposal {
                    kind: ProposalKind::Link,
                    summary: "Link the dentist task to Ivan".to_string(),
                    evidence: Vec::new(),
                    change: ChangeSet {
                        run: RunKind::Tidy,
                        capture: None,
                        ops: vec![ChangeOp::Create {
                            draft: ItemDraft::new(ItemKind::Note, "The dentist called back"),
                            reason: "the dream found it".to_string(),
                        }],
                        role: None,
                        model: None,
                    },
                    sensitivity: Sensitivity::Normal,
                    source_run: None,
                },
                jiff::Timestamp::UNIX_EPOCH,
            )
            .await
            .unwrap()
            .id;
        let channel = ChannelRef::app("owner");
        let action = ButtonAction::Proposal {
            id,
            action: ProposalDecision::Accept,
        };
        let card = AppChat::new(store.clone(), clock.clone())
            .send({
                let mut out = Outbound::text(channel.clone(), "the card");
                out.buttons = vec![Button {
                    label: "Accept".to_string(),
                    action,
                }];
                out
            })
            .await
            .unwrap();
        inbound
            .press(&channel, card.id.parse().unwrap(), &action.encode())
            .await
            .unwrap();
        let proposal = store.get_proposal(id).await.unwrap().unwrap();
        assert_eq!(proposal.state, ProposalState::Accepted);
        let live = store.list_items(&Default::default()).await.unwrap();
        assert!(
            live.iter()
                .any(|item| item.title == "The dentist called back"),
            "the accepted change applied"
        );
        let rows = store.app_messages_recent("app:owner", 10).await.unwrap();
        assert_eq!(
            rows.len(),
            1,
            "the card is edited in place; the ack stores nothing"
        );
        let row = &rows[0];
        assert!(row.text.ends_with("\n-# ✓ accepted"), "{}", row.text);
        assert_eq!(row.buttons.len(), 1, "Undo stays on Accept");
    }

    /// A second press on the decided proposal says "already decided": the reply is the
    /// engine's text, stored as the card's text. The press goes straight to the handler
    /// — `AppInbound::press` would refuse it (the first press spent the buttons).
    #[tokio::test]
    async fn a_second_press_says_already_decided() {
        let (deps, store) = deps(Arc::new(RecordingChat::default()));
        let clock = deps.clock.clone();
        let router = Arc::new(
            crate::chat_router::ChatRouter::new()
                .with("app", Arc::new(AppChat::new(store.clone(), clock.clone()))),
        );
        let handler = Arc::new(handler_on(deps.clone(), router));
        let inbound = AppInbound::new(store.clone(), handler.clone(), clock.clone());
        let id = seed_proposal(&store, ProposalKind::Contradiction).await;
        let channel = ChannelRef::app("owner");
        let action = ButtonAction::Proposal {
            id,
            action: ProposalDecision::Accept,
        };
        let card = AppChat::new(store.clone(), clock.clone())
            .send({
                let mut out = Outbound::text(channel.clone(), "the card");
                out.buttons = vec![Button {
                    label: "Accept".to_string(),
                    action,
                }];
                out
            })
            .await
            .unwrap();
        inbound
            .press(&channel, card.id.parse().unwrap(), &action.encode())
            .await
            .unwrap();
        let card_ref = MessageRef {
            channel: channel.clone(),
            id: card.id.clone(),
        };
        handler
            .handle(Inbound::Button {
                channel: channel.clone(),
                message: card_ref.clone(),
                action,
                interaction: InteractionRef {
                    id: "app:".to_string(),
                    token: "owner".to_string(),
                },
            })
            .await;
        let row = store
            .app_message(card.id.parse().unwrap())
            .await
            .unwrap()
            .unwrap();
        assert!(row.text.ends_with("\n-# already decided"), "{}", row.text);
    }

    /// A press on an app card whose message id equals a Telegram review message's id
    /// does not redraw it as that review and does not answer its asks:
    /// the ask lookup matches the channel, so the app card finds no asks of its own,
    /// and the Telegram message and its asks stay untouched.
    #[tokio::test]
    async fn an_app_press_does_not_redraw_a_telegram_review_with_the_same_id() {
        use letopis_core::ports::AttentionRepo;
        let chat = Arc::new(RecordingChat::default());
        let (deps, store) = deps(chat.clone());
        let handler = handler(deps.clone(), chat.clone());
        // A Telegram review message with three asks, on message "2001".
        let items = seed_review_message(
            &deps,
            &store,
            &ChannelRef("telegram:42".to_string()),
            "2001",
            &["Call Ana", "Book the car", "Pay rent"],
        )
        .await;
        // The app card carries an item with no ask of its own.
        let item = seed_item(
            &store,
            ItemKind::Task,
            "Water the plants",
            None,
            jiff::Timestamp::UNIX_EPOCH,
        )
        .await;
        let channel = ChannelRef::app("owner");
        let message = review_message_ref(&channel, "2001");
        press_card(&handler, &channel, &message, item, CardAction::Done, "a1").await;
        // The Telegram asks stay open, and their items stay open.
        let on_telegram = store
            .asks_for_message(&review_message_ref(
                &ChannelRef("telegram:42".to_string()),
                "2001",
            ))
            .await
            .unwrap();
        assert_eq!(on_telegram.len(), 3, "the three Telegram asks");
        assert!(
            on_telegram.iter().all(|ask| ask.answered_at.is_none()),
            "the Telegram asks stay open"
        );
        for item in items {
            assert_eq!(
                store.item(item).await.unwrap().unwrap().status,
                ItemStatus::Open,
                "the Telegram items stay open"
            );
        }
        // The card is edited as an empty edit — not redrawn as the Telegram review.
        let edited = chat.edited();
        assert_eq!(edited.len(), 1, "the card is edited once");
        assert_eq!(
            edited[0].1.text, "",
            "the empty edit: not the Telegram review's text"
        );
        assert!(edited[0].1.buttons.is_empty());
    }

    /// The "Add to tests" press on a correcting receipt saves the case and
    /// answers with its number — exactly one interaction response per press, and
    /// the receipt's other buttons stay (nothing is edited). A second press finds
    /// the identical case instead of saving it twice.
    #[tokio::test]
    async fn an_add_golden_press_saves_the_case_and_answers_once() {
        let chat = Arc::new(RecordingChat::default());
        let (deps, store) = deps(chat.clone());
        // The original capture and an attributed filing run that filed a task from
        // it: what the button carries.
        let now = deps.clock.now();
        let handler = handler(deps, chat.clone());
        let capture = store
            .save_capture(
                NewCapture {
                    source: CaptureSource::Discord,
                    kind: CaptureKind::Text,
                    raw_text: "no, it's a task".to_string(),
                    files: Vec::new(),
                    said_at: now,
                    channel: Some("5001".to_string()),
                    imported_from: None,
                    sensitivity: letopis_core::item::Sensitivity::Normal,
                },
                now,
            )
            .await
            .unwrap();
        let applied = store
            .apply(
                ChangeSet {
                    run: RunKind::Filing,
                    capture: Some(capture.id),
                    ops: vec![ChangeOp::Create {
                        draft: ItemDraft::new(ItemKind::Task, "Fix the welder pump"),
                        reason: "the owner said it".to_string(),
                    }],
                    role: Some("quick_pass".to_string()),
                    model: Some("scripted".to_string()),
                },
                now,
            )
            .await
            .unwrap();
        let channel = ChannelRef("5001".to_string());
        let message = MessageRef {
            channel: channel.clone(),
            id: "1001".to_string(),
        };
        let press = |interaction_id: &str| {
            let channel = channel.clone();
            let message = message.clone();
            let action = ButtonAction::AddGolden {
                capture: capture.id,
                run: applied.run,
            };
            handler.handle(Inbound::Button {
                channel,
                message,
                action,
                interaction: InteractionRef {
                    id: interaction_id.to_string(),
                    token: "tok".to_string(),
                },
            })
        };
        press("777").await;
        // The case is saved with the original text.
        let cases = store.golden_cases().await.unwrap();
        assert_eq!(cases.len(), 1, "one case is saved");
        assert_eq!(cases[0].capture_text, "no, it's a task");
        assert_eq!(cases[0].expected.len(), 1, "the filed task is expected");
        assert_eq!(cases[0].expected[0].title, "Fix the welder pump");
        // One ephemeral answer with the number; nothing edited, nothing acknowledged
        // separately, nothing sent to the channel.
        let responded = chat.responded();
        assert_eq!(responded.len(), 1, "exactly one response");
        assert_eq!(responded[0].text, "Saved as a test case (#1).");
        assert!(chat.edited().is_empty(), "the receipt's buttons stay");
        assert!(chat.acknowledged().is_empty());
        assert!(chat.sent().is_empty());
        // A second press finds the identical case.
        press("778").await;
        let responded = chat.responded();
        assert_eq!(responded.len(), 2);
        assert_eq!(responded[1].text, "Already saved as a test case (#1).");
        assert_eq!(
            store.golden_cases().await.unwrap().len(),
            1,
            "not saved twice"
        );
    }

    /// Seeds one task per title and records a review ask for each, all on the chat
    /// message `channel`/`message_id` — the evening review as one message.
    async fn seed_review_message(
        deps: &Deps,
        store: &MemoryStore,
        channel: &ChannelRef,
        message_id: &str,
        titles: &[&str],
    ) -> Vec<ItemId> {
        use letopis_core::attention::{AskSurface, NewAsk};
        use letopis_core::ports::AttentionRepo;
        let mut items = Vec::new();
        for title in titles {
            let item = seed_item(
                store,
                ItemKind::Task,
                title,
                None,
                jiff::Timestamp::UNIX_EPOCH,
            )
            .await;
            store
                .record_ask(
                    NewAsk {
                        chat_message: Some(review_message_ref(channel, message_id)),
                        ..NewAsk::item(AskSurface::Review, item)
                    },
                    deps.clock.now(),
                )
                .await
                .unwrap();
            items.push(item);
        }
        items
    }

    fn review_message_ref(channel: &ChannelRef, id: &str) -> MessageRef {
        MessageRef {
            channel: channel.clone(),
            id: id.to_string(),
        }
    }

    /// pressing "2 · Not now" on a three-card message redraws it: rows 1 and 3
    /// stay, entry 2 reads `later` and has no row.
    #[tokio::test]
    async fn pressing_one_row_updates_its_line_and_keeps_the_others() {
        let chat = Arc::new(RecordingChat::default());
        let (deps, store) = deps(chat.clone());
        let items = seed_review_message(
            &deps,
            &store,
            &ChannelRef("5001".to_string()),
            "2001",
            &["Call Ana", "Book the car", "Pay rent"],
        )
        .await;
        let handler = handler(deps, chat.clone());
        let channel = ChannelRef("5001".to_string());
        let message = review_message_ref(&channel, "2001");

        press_card(
            &handler,
            &channel,
            &message,
            items[1],
            CardAction::NotNow,
            "1",
        )
        .await;

        let edited = chat.edited();
        assert_eq!(edited.len(), 1, "the review message is edited once");
        let out = &edited[0].1;
        assert!(
            out.text.contains("2. **Book the car**"),
            "entry 2 keeps its title: {}",
            out.text
        );
        assert!(
            out.text.contains("2. **Book the car** — task\n-# later"),
            "entry 2 reads later: {}",
            out.text
        );
        assert_eq!(out.button_rows, vec![3, 3], "rows 1 and 3 stay");
        let labels: Vec<&str> = out.buttons.iter().map(|b| b.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "1 · Done",
                "1 · Not now",
                "1 · Not doing it",
                "3 · Done",
                "3 · Not now",
                "3 · Not doing it"
            ]
        );
    }

    /// Pressing one button of every row leaves a message without buttons.
    #[tokio::test]
    async fn pressing_every_row_leaves_no_buttons() {
        let chat = Arc::new(RecordingChat::default());
        let (deps, store) = deps(chat.clone());
        let items = seed_review_message(
            &deps,
            &store,
            &ChannelRef("5001".to_string()),
            "2001",
            &["Call Ana", "Book the car", "Pay rent"],
        )
        .await;
        let handler = handler(deps, chat.clone());
        let channel = ChannelRef("5001".to_string());
        let message = review_message_ref(&channel, "2001");

        press_card(
            &handler,
            &channel,
            &message,
            items[0],
            CardAction::NotNow,
            "1",
        )
        .await;
        press_card(
            &handler,
            &channel,
            &message,
            items[1],
            CardAction::Drop,
            "2",
        )
        .await;
        press_card(
            &handler,
            &channel,
            &message,
            items[2],
            CardAction::NotNow,
            "3",
        )
        .await;

        let edited = chat.edited();
        let last = &edited[edited.len() - 1].1;
        assert!(
            last.buttons.is_empty(),
            "no row is left: {:?}",
            last.buttons
        );
        assert!(last.button_rows.is_empty());
        assert!(last.text.contains("-# ✗ not doing it"), "{}", last.text);
        assert_eq!(last.text.matches("-# later").count(), 2, "{}", last.text);
    }

    /// A reply with buttons (the drop confirmation of a promised item) arrives as its own
    /// message replying to the review message, while the review message is redrawn.
    #[tokio::test]
    async fn a_fade_reply_arrives_as_its_own_message() {
        use letopis_core::attention::{AskSurface, NewAsk};
        use letopis_core::ports::AttentionRepo;
        let chat = Arc::new(RecordingChat::default());
        let (deps, store) = deps(chat.clone());
        let promised = seed_item(
            &store,
            ItemKind::Intention,
            "Send Ivan the photos",
            Some(Strength::Promised),
            jiff::Timestamp::UNIX_EPOCH,
        )
        .await;
        seed_review_message(
            &deps,
            &store,
            &ChannelRef("5001".to_string()),
            "2001",
            &["Call Ana", "Pay rent"],
        )
        .await;
        store
            .record_ask(
                NewAsk {
                    chat_message: Some(review_message_ref(&ChannelRef("5001".to_string()), "2001")),
                    ..NewAsk::item(AskSurface::Review, promised)
                },
                deps.clock.now(),
            )
            .await
            .unwrap();
        let handler = handler(deps, chat.clone());
        let channel = ChannelRef("5001".to_string());
        let message = review_message_ref(&channel, "2001");

        press_card(
            &handler,
            &channel,
            &message,
            promised,
            CardAction::Drop,
            "1",
        )
        .await;

        let sent = chat.sent();
        assert_eq!(sent.len(), 1, "the confirmation is its own message");
        assert_eq!(sent[0].reply_to, Some(message), "replying to the review");
        assert_eq!(sent[0].buttons.len(), 1, "with its confirm button");
        let edited = chat.edited();
        assert_eq!(edited.len(), 1, "the review message is redrawn");
        assert_eq!(edited[0].1.button_rows, vec![3, 3], "the other rows stay");
    }

    /// a card sent before the review was one message — its message has a
    /// single ask — is handled as before: the text stays, the buttons go.
    #[tokio::test]
    async fn a_message_with_one_ask_renders_as_before() {
        let chat = Arc::new(RecordingChat::default());
        let (deps, store) = deps(chat.clone());
        let items = seed_review_message(
            &deps,
            &store,
            &ChannelRef("5001".to_string()),
            "2001",
            &["Call Ana"],
        )
        .await;
        let handler = handler(deps, chat.clone());
        let channel = ChannelRef("5001".to_string());
        let message = review_message_ref(&channel, "2001");

        press_card(
            &handler,
            &channel,
            &message,
            items[0],
            CardAction::NotNow,
            "1",
        )
        .await;

        let edited = chat.edited();
        assert_eq!(edited.len(), 1);
        assert_eq!(edited[0].1.text, "", "the text stays as it is");
        assert!(edited[0].1.buttons.is_empty(), "the buttons go");
        assert_eq!(chat.responded().len(), 1, "a plain acknowledgement");
    }

    /// A press on a row whose item was closed elsewhere says so, closes the row's ask and
    /// redraws the message without that row's buttons; the other rows stay. A second press
    /// on the old button is harmless.
    #[tokio::test]
    async fn a_press_on_a_closed_item_closes_its_row() {
        use letopis_core::change::ItemPatch;
        use letopis_core::ports::AttentionRepo;
        let chat = Arc::new(RecordingChat::default());
        let (deps, store) = deps(chat.clone());
        let items = seed_review_message(
            &deps,
            &store,
            &ChannelRef("5001".to_string()),
            "2001",
            &["Call Ana", "Book the car", "Pay rent"],
        )
        .await;
        store
            .apply(
                ChangeSet {
                    run: RunKind::User,
                    capture: None,
                    ops: vec![ChangeOp::Update {
                        id: items[1],
                        patch: ItemPatch {
                            status: Some(ItemStatus::Done),
                            ..ItemPatch::default()
                        },
                        reason: "closed elsewhere".to_string(),
                    }],
                    role: None,
                    model: None,
                },
                jiff::Timestamp::UNIX_EPOCH,
            )
            .await
            .unwrap();
        let handler = handler(deps, chat.clone());
        let channel = ChannelRef("5001".to_string());
        let message = review_message_ref(&channel, "2001");

        press_card(
            &handler,
            &channel,
            &message,
            items[1],
            CardAction::NotNow,
            "1",
        )
        .await;
        press_card(
            &handler,
            &channel,
            &message,
            items[1],
            CardAction::NotNow,
            "2",
        )
        .await;

        let responded = chat.responded();
        assert_eq!(responded[0].text, "That one is already taken care of.");
        let edited = chat.edited();
        let out = &edited[0].1;
        assert!(
            out.text
                .contains("2. **Book the car** — task\n-# already taken care of"),
            "{}",
            out.text
        );
        assert_eq!(out.button_rows, vec![3, 3], "rows 1 and 3 stay");
        assert!(out.buttons.iter().all(|b| !b.label.starts_with("2 ")));
        assert_eq!(edited.len(), 2, "the second press redraws too, no panic");
        let asks = store
            .asks_for_message(&review_message_ref(&ChannelRef("5001".to_string()), "2001"))
            .await
            .unwrap();
        assert_eq!(
            asks[1].answer.as_deref(),
            Some("closed"),
            "row 2's ask is closed on the ledger"
        );
        assert!(asks[0].answer.is_none() && asks[2].answer.is_none());
    }

    /// The same item asked in two review messages: a press on the older message answers
    /// the older ask and redraws that message; the newer ask stays open.
    #[tokio::test]
    async fn a_press_answers_the_ask_of_the_message_it_was_on() {
        use letopis_core::attention::{AskSurface, NewAsk};
        use letopis_core::ports::AttentionRepo;
        let chat = Arc::new(RecordingChat::default());
        let (deps, store) = deps(chat.clone());
        let older = seed_review_message(
            &deps,
            &store,
            &ChannelRef("5001".to_string()),
            "1001",
            &["Call Ana", "Pay rent"],
        )
        .await;
        let other = seed_item(
            &store,
            ItemKind::Task,
            "Book the car",
            None,
            jiff::Timestamp::UNIX_EPOCH,
        )
        .await;
        for item in [other, older[0]] {
            store
                .record_ask(
                    NewAsk {
                        chat_message: Some(review_message_ref(
                            &ChannelRef("5001".to_string()),
                            "2001",
                        )),
                        ..NewAsk::item(AskSurface::Review, item)
                    },
                    deps.clock.now(),
                )
                .await
                .unwrap();
        }
        let handler = handler(deps, chat.clone());
        let channel = ChannelRef("5001".to_string());
        let message = review_message_ref(&channel, "1001");

        press_card(
            &handler,
            &channel,
            &message,
            older[0],
            CardAction::NotNow,
            "1",
        )
        .await;

        let on_older = store
            .asks_for_message(&review_message_ref(&ChannelRef("5001".to_string()), "1001"))
            .await
            .unwrap();
        assert_eq!(on_older[0].answer.as_deref(), Some("notnow"));
        let on_newer = store
            .asks_for_message(&review_message_ref(&ChannelRef("5001".to_string()), "2001"))
            .await
            .unwrap();
        assert!(
            on_newer.iter().all(|ask| ask.answered_at.is_none()),
            "the newer message's asks stay open: {on_newer:?}"
        );
        let edited = chat.edited();
        assert_eq!(edited.len(), 1);
        assert_eq!(
            edited[0].1.button_rows,
            vec![3],
            "only the older row changed"
        );
        assert!(
            edited[0].1.text.contains("-# later"),
            "{}",
            edited[0].1.text
        );
    }

    /// The `/sensitivity` confirm button's press: the item is lowered,
    /// the answer carries the Undo button privately — nothing is sent to the
    /// channel and nothing is edited.
    #[tokio::test]
    async fn pressing_the_confirm_lowers_and_answers_privately_with_undo() {
        let chat = Arc::new(RecordingChat::default());
        let (deps, store) = deps(chat.clone());
        let handler = handler(deps.clone(), chat.clone());
        let mut draft = ItemDraft::new(ItemKind::Note, "Private note");
        draft.sensitivity = Sensitivity::Sensitive;
        let secret = store
            .apply(
                ChangeSet {
                    run: RunKind::User,
                    capture: None,
                    ops: vec![ChangeOp::Create {
                        draft,
                        reason: "test fixture".to_string(),
                    }],
                    role: None,
                    model: None,
                },
                deps.clock.now(),
            )
            .await
            .unwrap()
            .created(0)
            .unwrap();
        let seen = store
            .item(secret)
            .await
            .unwrap()
            .unwrap()
            .updated_at
            .as_microsecond();
        handler
            .handle(Inbound::Button {
                channel: ChannelRef("5001".to_string()),
                message: MessageRef {
                    channel: ChannelRef("5001".to_string()),
                    id: "1001".to_string(),
                },
                action: ButtonAction::LowerSensitivity { item: secret, seen },
                interaction: InteractionRef {
                    id: "777".to_string(),
                    token: "tok".to_string(),
                },
            })
            .await;
        let responded = chat.responded();
        assert_eq!(responded.len(), 1, "one private answer");
        assert_eq!(responded[0].text, "\"Private note\" is now normal.");
        assert_eq!(responded[0].buttons.len(), 1, "the Undo button");
        let ButtonAction::Undo(UndoTarget::Run(run)) = responded[0].buttons[0].action else {
            panic!("the undo button: {:?}", responded[0].buttons[0].action);
        };
        let runs = store.recent_runs(None, 5).await.unwrap();
        assert_eq!(runs.len(), 2, "the fixture create and the lowering");
        assert_eq!(runs[0].run, run, "the answer's Undo names the lowering");
        assert_eq!(runs[0].kind, RunKind::User);
        assert!(chat.sent().is_empty(), "nothing goes to the channel");
        assert!(chat.edited().is_empty(), "nothing is edited");
        let item = store.item(secret).await.unwrap().unwrap();
        assert_eq!(item.sensitivity, Sensitivity::Normal, "the item is lowered");
    }

    /// The hub's error arm: a store that fails on the press's read
    /// answers the one private refusal — "I couldn't do that…", without the
    /// item's title — nothing goes to the channel and the item stays sensitive.
    #[tokio::test]
    async fn a_failed_store_answers_the_private_refusal_without_the_title() {
        let chat = Arc::new(RecordingChat::default());
        let (deps, store) = deps(chat.clone());
        let mut draft = ItemDraft::new(ItemKind::Note, "Private note");
        draft.sensitivity = Sensitivity::Sensitive;
        let secret = store
            .apply(
                ChangeSet {
                    run: RunKind::User,
                    capture: None,
                    ops: vec![ChangeOp::Create {
                        draft,
                        reason: "test fixture".to_string(),
                    }],
                    role: None,
                    model: None,
                },
                deps.clock.now(),
            )
            .await
            .unwrap()
            .created(0)
            .unwrap();
        let seen = store
            .item(secret)
            .await
            .unwrap()
            .unwrap()
            .updated_at
            .as_microsecond();
        let mut deps = deps;
        deps.store = Arc::new(HookedStore::new(store.clone(), |name| {
            if name == "item" {
                Hook::Fail(StoreError::Backend("down in this test".to_string()))
            } else {
                Hook::Pass
            }
        }));
        handler_on(deps, chat.clone())
            .handle(Inbound::Button {
                channel: ChannelRef("5001".to_string()),
                message: MessageRef {
                    channel: ChannelRef("5001".to_string()),
                    id: "1001".to_string(),
                },
                action: ButtonAction::LowerSensitivity { item: secret, seen },
                interaction: InteractionRef {
                    id: "777".to_string(),
                    token: "tok".to_string(),
                },
            })
            .await;
        let responded = chat.responded();
        assert_eq!(responded.len(), 1, "one private answer");
        assert!(
            responded[0].text.starts_with("I couldn't do that"),
            "the refusal: {}",
            responded[0].text
        );
        assert!(
            !responded[0].text.contains("Private note"),
            "no title in the answer: {}",
            responded[0].text
        );
        assert!(chat.sent().is_empty(), "nothing goes to the channel");
        assert!(chat.edited().is_empty(), "nothing is edited");
        assert_eq!(
            store.item(secret).await.unwrap().unwrap().sensitivity,
            Sensitivity::Sensitive,
            "the item stays sensitive"
        );
    }
}
