//! Faults: the sim makes the next n calls of a port fail with a retryable error, so
//! a run measures how the system behaves when the model, the transcription or the
//! chat send is down. The decorators wrap the sim's ports and are built only in the
//! sim; the run carries on and jobs retry as in production.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use letopis_core::error::{ChatError, ModelError};
use letopis_core::model::{ModelRequest, ModelResponse, ProviderStatus};
use letopis_core::ports::{ChatGateway, Models, Transcriber};

use letopis_engine::deps::Deps;

/// Which port a fault hits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FaultWhat {
    /// The model calls.
    Model,
    /// The transcription calls.
    Transcribe,
    /// The chat sends.
    ChatSend,
}

impl FaultWhat {
    /// The name the script writes.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Model => "model",
            Self::Transcribe => "transcribe",
            Self::ChatSend => "chat_send",
        }
    }

    /// Parses [`FaultWhat::as_str`] output; an unknown name is an error.
    pub fn parse(s: &str) -> Result<Self, String> {
        match s {
            "model" => Ok(Self::Model),
            "transcribe" => Ok(Self::Transcribe),
            "chat_send" => Ok(Self::ChatSend),
            other => Err(format!("unknown fault {other:?}")),
        }
    }

    /// The counter's slot for this port.
    fn slot(self) -> usize {
        match self {
            Self::Model => 0,
            Self::Transcribe => 1,
            Self::ChatSend => 2,
        }
    }
}

/// The fault state: how many calls of each port still fail.
#[derive(Default)]
pub struct Faults {
    counts: Mutex<[usize; 3]>,
}

impl Faults {
    /// No faults armed.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds `times` to the calls of `what` still set to fail: arming twice adds up,
    /// it does not reset the count.
    pub fn arm(&self, what: FaultWhat, times: usize) {
        if let Ok(mut counts) = self.counts.lock() {
            counts[what.slot()] += times;
        }
    }

    /// Takes one armed call of `what`: `true` when a call must fail now.
    fn take(&self, what: FaultWhat) -> bool {
        let Ok(mut counts) = self.counts.lock() else {
            return false;
        };
        let slot = &mut counts[what.slot()];
        if *slot == 0 {
            return false;
        }
        *slot -= 1;
        true
    }
}

/// A [`Models`] whose next armed calls fail with a retryable error.
pub struct FaultyModels {
    inner: Arc<dyn Models>,
    faults: Arc<Faults>,
}

impl FaultyModels {
    /// Wraps `inner` over `faults`.
    #[must_use]
    pub fn new(inner: Arc<dyn Models>, faults: Arc<Faults>) -> Self {
        Self { inner, faults }
    }
}

#[async_trait]
impl Models for FaultyModels {
    /// The armed calls fail; the rest go through.
    async fn complete(&self, request: ModelRequest) -> Result<ModelResponse, ModelError> {
        if self.faults.take(FaultWhat::Model) {
            return Err(ModelError::Call("sim fault: the model is down".to_string()));
        }
        self.inner.complete(request).await
    }

    /// The inner provider states.
    async fn status(&self) -> Vec<ProviderStatus> {
        self.inner.status().await
    }
}

/// A [`Transcriber`] whose next armed calls fail with a retryable error.
pub struct FaultyTranscriber {
    inner: Arc<dyn Transcriber>,
    faults: Arc<Faults>,
}

impl FaultyTranscriber {
    /// Wraps `inner` over `faults`.
    #[must_use]
    pub fn new(inner: Arc<dyn Transcriber>, faults: Arc<Faults>) -> Self {
        Self { inner, faults }
    }
}

#[async_trait]
impl Transcriber for FaultyTranscriber {
    /// The armed calls fail; the rest go through.
    async fn transcribe(
        &self,
        audio: &[u8],
        mime: &str,
        hint: &letopis_core::model::TranscribeHint,
    ) -> Result<String, ModelError> {
        if self.faults.take(FaultWhat::Transcribe) {
            return Err(ModelError::Call(
                "sim fault: transcription is down".to_string(),
            ));
        }
        self.inner.transcribe(audio, mime, hint).await
    }
}

/// A [`ChatGateway`] whose next armed sends fail with a retryable error.
pub struct FaultyChat {
    inner: Arc<dyn ChatGateway>,
    faults: Arc<Faults>,
}

impl FaultyChat {
    /// Wraps `inner` over `faults`.
    #[must_use]
    pub fn new(inner: Arc<dyn ChatGateway>, faults: Arc<Faults>) -> Self {
        Self { inner, faults }
    }
}

#[async_trait]
impl ChatGateway for FaultyChat {
    /// The armed sends fail; the rest go through.
    async fn send(
        &self,
        message: letopis_core::chat::Outbound,
    ) -> Result<letopis_core::chat::MessageRef, ChatError> {
        if self.faults.take(FaultWhat::ChatSend) {
            return Err(ChatError::Temporary(
                "sim fault: the chat send is down".to_string(),
            ));
        }
        self.inner.send(message).await
    }

    /// Edits go through.
    async fn edit(
        &self,
        target: &letopis_core::chat::MessageRef,
        message: letopis_core::chat::Outbound,
    ) -> Result<(), ChatError> {
        self.inner.edit(target, message).await
    }

    /// Reactions go through.
    async fn react(
        &self,
        target: &letopis_core::chat::MessageRef,
        emoji: &str,
    ) -> Result<(), ChatError> {
        self.inner.react(target, emoji).await
    }

    /// Unreactions go through.
    async fn unreact(
        &self,
        target: &letopis_core::chat::MessageRef,
        emoji: &str,
    ) -> Result<(), ChatError> {
        self.inner.unreact(target, emoji).await
    }

    /// Answers go through.
    async fn respond(
        &self,
        interaction: &letopis_core::chat::InteractionRef,
        message: letopis_core::chat::Outbound,
    ) -> Result<(), ChatError> {
        self.inner.respond(interaction, message).await
    }

    /// Acknowledgements go through.
    async fn acknowledge(
        &self,
        interaction: &letopis_core::chat::InteractionRef,
    ) -> Result<(), ChatError> {
        self.inner.acknowledge(interaction).await
    }
}

/// Wraps the deps' model and transcription ports over `faults` — the chat port is
/// wrapped separately (the sim passes a [`FaultyChat`] as the hub's chat).
#[must_use]
pub fn wrap_ports(deps: Deps, faults: Arc<Faults>) -> Deps {
    Deps {
        models: Arc::new(FaultyModels::new(deps.models.clone(), faults.clone())),
        transcriber: Arc::new(FaultyTranscriber::new(
            deps.transcriber.clone(),
            faults.clone(),
        )),
        ..deps
    }
}

/// Wraps the deps' model, transcription and chat ports over `faults`, so the sim's
/// handlers and lanes fail through the armed faults.
#[must_use]
pub fn wrap(deps: Deps, faults: Arc<Faults>) -> Deps {
    let deps = wrap_ports(deps, faults.clone());
    Deps {
        chat: Arc::new(FaultyChat::new(deps.chat.clone(), faults)),
        ..deps
    }
}
