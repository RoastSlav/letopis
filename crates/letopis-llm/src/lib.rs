//! Model providers (OpenAI-compatible HTTP, Codex CLI), the role router with fallback chains
//! and sensitivity pins, embeddings and speech-to-text (ARCHITECTURE.md §5).

pub mod codex;
pub mod embed;
pub mod openai;
pub mod pricing;
pub mod process;
pub mod provider;
pub mod router;
pub mod search;
pub mod speech;
mod text;
pub mod tls;

pub use codex::{CodexProvider, CodexSettings};
pub use embed::OpenAiEmbedder;
pub use openai::{OpenAiProvider, OpenAiSettings, ReasoningStyle};
pub use pricing::{LITELLM_KV_KEY, Pricing};
pub use process::TokioProcessExecutor;
pub use provider::{Provider, ProviderError, ProviderKind, ReasoningBudget};
pub use router::Router;
pub use search::{CodexSearch, CodexSearchSettings};
pub use speech::HttpTranscriber;
pub use tls::ring_provider;
