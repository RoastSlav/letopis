//! The config→adapter builders the composition root wires into [`super::build_inner`]
//! (split from `build/mod.rs` for R7): the web search backend, the push notifier, the
//! vault renderer bridge and the embedder.

use std::collections::BTreeMap;
use std::sync::Arc;

use letopis_chat::NtfyNotifier;
use letopis_config::{Config, SearchApiKind as ConfigSearchApiKind};
use letopis_core::ids::ItemId;
use letopis_core::item::Item;
use letopis_core::pages::KnowledgePage;
use letopis_core::ports::{Embedder, LinkInfo, Notifier, WebSearch};
use letopis_engine::vault_export::{NoteRenderer, PageNoteRenderer};
use letopis_fetch::{ApiSearch, ApiSearchKind, ApiSearchSettings};
use letopis_llm::{CodexSearch, CodexSearchSettings, OpenAiEmbedder, TokioProcessExecutor};
use letopis_vault::{pages as vault_pages, render};

use crate::error::HubError;

/// The timeout for one embeddings request; the `[embeddings]` section has no timeout of
/// its own.
const EMBED_TIMEOUT_SECS: u64 = 60;

/// The web search backend, when `[search]` is configured: the Codex CLI's
/// built-in web search for `backend = "provider"`, a Brave/SearXNG API for
/// `backend = "api"`. `None` when no backend is configured — the answer then has no
/// `web_search` tool and says plainly that it can't search.
pub(super) fn search_backend(config: &Config) -> Result<Option<Arc<dyn WebSearch>>, HubError> {
    let Some(backend) = &config.search else {
        return Ok(None);
    };
    Ok(Some(match backend {
        letopis_config::SearchBackend::Provider {
            binary,
            model,
            timeout_secs,
        } => Arc::new(CodexSearch::new(
            CodexSearchSettings {
                name: "codex-search".to_string(),
                binary: binary.clone(),
                model: model.clone(),
                timeout_secs: *timeout_secs,
                work_dir: config.general.data_dir.join("codex-search"),
            },
            Arc::new(TokioProcessExecutor),
        )),
        letopis_config::SearchBackend::Api {
            kind,
            base_url,
            api_key,
            timeout_secs,
        } => Arc::new(ApiSearch::new(ApiSearchSettings {
            kind: match kind {
                ConfigSearchApiKind::Brave => ApiSearchKind::Brave,
                ConfigSearchApiKind::SearXng => ApiSearchKind::SearXng,
            },
            base_url: base_url.clone(),
            api_key: api_key.as_ref().map(|key| key.expose().to_string()),
            // The configured `[search] timeout_secs` (default 10).
            timeout_secs: *timeout_secs,
        })?),
    }))
}

/// The push notifier, when the config has an `[ntfy]` section; `None` otherwise. The
/// morning message pushes through it when set.
pub(super) fn notifier(config: &Config) -> Result<Option<Arc<dyn Notifier>>, HubError> {
    let Some(ntfy) = &config.ntfy else {
        return Ok(None);
    };
    let notifier = NtfyNotifier::new(
        ntfy.url.clone(),
        ntfy.topic.expose().to_string(),
        ntfy.token.as_ref().map(|token| token.expose().to_string()),
    )?;
    Ok(Some(Arc::new(notifier)))
}

/// The engine's [`NoteRenderer`] port bridged to the vault crate's pure renderer. The
/// engine may not depend on `letopis-vault`, and the vault crate may not depend on the
/// engine (rule R1), so the composition root wires the two together.
#[derive(Debug, Default)]
pub(super) struct VaultRenderer;

impl NoteRenderer for VaultRenderer {
    fn render_all(
        &self,
        items: &[Item],
        links: &[LinkInfo],
        today: jiff::civil::Date,
    ) -> Vec<(String, String)> {
        render::render_all(items, links, today)
    }
}

impl PageNoteRenderer for VaultRenderer {
    fn render_pages(
        &self,
        pages: &[KnowledgePage],
        titles: &BTreeMap<ItemId, String>,
    ) -> Vec<(String, String)> {
        vault_pages::page_notes(pages, titles)
    }
}

/// The embedder, when the config has an `[embeddings]` section; `None` otherwise, and the
/// embed job is a no-op.
pub(super) fn embedder(config: &Config) -> Result<Option<Arc<dyn Embedder>>, HubError> {
    let Some(embeddings) = &config.embeddings else {
        return Ok(None);
    };
    let embedder = OpenAiEmbedder::new(
        embeddings.base_url.clone(),
        embeddings.model.clone(),
        embeddings
            .api_key
            .as_ref()
            .map(|key| key.expose().to_string()),
        EMBED_TIMEOUT_SECS,
    )?;
    Ok(Some(Arc::new(embedder)))
}
