//! Model calls through the router.

use crate::item::Sensitivity;
use crate::pricing::CostSource;
use serde::{Deserialize, Serialize};

/// What a call is for. Each role has its own provider chain in the configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// Filing a capture (fast model).
    QuickPass,
    /// Checking a filing (stronger model).
    Check,
    /// Answering the user.
    Chat,
    /// Describing images.
    Vision,
    /// The tidy pass and other Dreaming work.
    Tidy,
    /// Grading a sample of the Dreaming outputs: a stronger cloud
    /// model, weak evidence only. Its requests are always `Normal` — the router
    /// refuses a `Sensitive` one.
    Grader,
    /// Reranking search hits: an OpenAI-compatible `/rerank` or
    /// cross-encoder endpoint. Optional — with no chain configured, searches keep
    /// their store order and no boosts are applied. A rerank call is not a chat
    /// turn: the payload travels in the request's `user` as a [`RerankInput`].
    Rerank,
    /// A web search from the answer step. Logged like a model call —
    /// every search shows up in `model_calls` — but never routed through a provider
    /// chain: the [`WebSearch`](crate::ports::WebSearch) port reaches the backend.
    Search,
    /// Naming the things a message mentions, before the quick pass. Same model as
    /// the quick pass by default; can be pointed at a cheaper one.
    Mentions,
}

impl Role {
    /// Every role, in the order the pages list them — the one typed list the
    /// usage table and the tasks page build from.
    pub const ALL: [Role; 9] = [
        Self::QuickPass,
        Self::Check,
        Self::Chat,
        Self::Vision,
        Self::Tidy,
        Self::Grader,
        Self::Rerank,
        Self::Search,
        Self::Mentions,
    ];

    /// The role its configuration name spells ([`as_str`](Self::as_str)),
    /// `None` when no role has that name — the pages show the raw name then.
    pub fn from_name(name: &str) -> Option<Role> {
        Role::ALL.into_iter().find(|role| role.as_str() == name)
    }

    /// The name used in configuration and logs.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::QuickPass => "quick_pass",
            Self::Check => "check",
            Self::Chat => "chat",
            Self::Vision => "vision",
            Self::Tidy => "tidy",
            Self::Grader => "grader",
            Self::Rerank => "rerank",
            Self::Search => "search",
            Self::Mentions => "mentions",
        }
    }
}

/// The payload of a rerank request (role `rerank`): score every document against the
/// query. It travels in the request's `user` as JSON — a rerank call is not a chat turn,
/// and the endpoint is `/rerank`, not `/chat/completions`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RerankInput {
    /// The text to rank against (the question or the capture).
    pub query: String,
    /// The documents, in the order the scores come back for.
    pub documents: Vec<String>,
}

/// One rerank score: a document's index and its relevance. The provider normalises every
/// endpoint's shape to this; the engine validates the list before it reorders anything
/// (rule R13).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct RerankScore {
    /// The document's index in the [`RerankInput`].
    pub index: usize,
    /// Its relevance; higher is better.
    pub score: f32,
}

/// An image sent with a request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageInput {
    /// MIME type.
    pub mime: String,
    /// The bytes.
    pub bytes: Vec<u8>,
}

/// One model turn: a system prompt and one user message.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelRequest {
    /// The role, which picks the provider chain.
    pub role: Role,
    /// Instructions.
    pub system: String,
    /// The message.
    pub user: String,
    /// Images to look at.
    pub images: Vec<ImageInput>,
    /// Ask for a JSON object.
    pub json: bool,
    /// Allow reasoning (bounded by the role's budget, one attempt).
    pub reasoning: bool,
    /// A `Sensitive` request never reaches a cloud or subscription provider.
    pub sensitivity: Sensitivity,
}

impl ModelRequest {
    /// A plain text request: no images, no JSON, no reasoning, normal sensitivity.
    pub fn new(role: Role, system: impl Into<String>, user: impl Into<String>) -> Self {
        Self {
            role,
            system: system.into(),
            user: user.into(),
            images: Vec::new(),
            json: false,
            reasoning: false,
            sensitivity: Sensitivity::Normal,
        }
    }

    /// The same request, asking for JSON.
    pub fn json(mut self) -> Self {
        self.json = true;
        self
    }
}

/// What a call cost.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum Cost {
    /// A local model.
    Free,
    /// Priced, in millionths of a US dollar.
    MicroUsd(u64),
    /// Covered by a subscription (Codex CLI…).
    Subscription,
    /// Could not be priced.
    Unknown,
}

/// Token usage of a call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    /// Prompt tokens, when the provider reports them.
    pub input_tokens: Option<u32>,
    /// Output tokens, when the provider reports them.
    pub output_tokens: Option<u32>,
    /// Cost.
    pub cost: Cost,
}

/// A model's answer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelResponse {
    /// The text, with any `<think>` blocks removed.
    pub text: String,
    /// The provider that answered (its configured name).
    pub provider: String,
    /// The model id.
    pub model: String,
    /// Usage and cost.
    pub usage: Usage,
}

/// The state of one configured provider, for `/status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderStatus {
    /// Its configured name.
    pub name: String,
    /// Whether it is usable right now.
    pub up: bool,
    /// Whether sensitive requests may reach it.
    pub trusted: bool,
    /// Why not, when it isn't ("unreachable", "out of quota until 14:00").
    pub detail: Option<String>,
}

/// Hints for speech-to-text.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranscribeHint {
    /// A language code, when known ("bg", "en"). `None` lets the model detect it.
    pub language: Option<String>,
    /// Names to spell right (from the vocabulary).
    pub vocabulary: Vec<String>,
}

/// One attempt at a model call, as recorded in `model_calls`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelCall {
    /// The row id. The store inserts with `ON CONFLICT (id) DO NOTHING`, so a retry
    /// after an ambiguous failure (the write may have landed) reuses the same id and
    /// cannot double-count the call.
    pub id: uuid::Uuid,
    /// The role.
    pub role: Role,
    /// The provider's configured name.
    pub provider: String,
    /// The model id (empty when the call never reached the provider).
    pub model: String,
    /// Whether it produced an answer.
    pub ok: bool,
    /// Why not, when it failed or was skipped.
    pub error: Option<String>,
    /// Usage, when known.
    pub usage: Option<Usage>,
    /// Where the cost came from; `None` when the attempt has no usage — a
    /// skipped or failed call that never reached an answer.
    pub cost_source: Option<CostSource>,
    /// How long it took.
    pub duration_ms: u32,
    /// The request's sensitivity.
    pub sensitivity: Sensitivity,
    /// When it started.
    pub at: jiff::Timestamp,
}
