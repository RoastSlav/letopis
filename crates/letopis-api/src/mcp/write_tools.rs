//! The write tools: remember, and reading back what a remembered text became.

use axum::http::request::Parts;
use letopis_core::api_client::Scope;
use letopis_core::capture::CaptureSource;
use letopis_core::ids::CaptureId;
use letopis_engine::api_reads;
use letopis_engine::api_writes::{self, ApiWrite, MAX_SESSION_CHARS, WriteError, WriteOutcome};
use rmcp::handler::server::tool::Extension;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::schemars::JsonSchema;
use rmcp::{tool, tool_router};
use serde::Deserialize;

use super::tools::IdParams;
use super::{Answer, Failure, LetopisMcp, render};

/// What to remember.
#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub(crate) struct RememberParams {
    /// The user's own words, kept exactly as sent (1-8000 characters).
    text: String,
}

/// The `Mcp-Session-Id` header as a session name: characters outside the session charset
/// become `_`, cut to the session length. `None` when the request carries none.
fn session_name(parts: &Parts) -> Option<String> {
    let raw = parts.headers.get("mcp-session-id")?.to_str().ok()?;
    let name: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '-') {
                c
            } else {
                '_'
            }
        })
        .take(MAX_SESSION_CHARS)
        .collect();
    (!name.is_empty()).then_some(name)
}

#[tool_router(router = write_router, vis = "pub(super)")]
impl LetopisMcp {
    /// Saves a capture.
    #[tool(
        description = "Remember something the owner said: saves their words as a capture that Letopis files in the background. Returns a capture id."
    )]
    async fn letopis_remember(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(params): Parameters<RememberParams>,
    ) -> Result<String, String> {
        let client = self
            .caller_with(&parts, "letopis_remember", Scope::Write)
            .await?;
        let write = ApiWrite {
            client: client.name.clone(),
            text: params.text,
            // Tool calls are not retried by the transport, so every call is a new write.
            key: uuid::Uuid::now_v7().to_string(),
            session: session_name(&parts),
            source: CaptureSource::Api,
        };
        let answer = self.remember(write).await;
        self.finish("letopis_remember", &client, answer).await
    }

    async fn remember(&self, write: ApiWrite) -> Answer {
        match api_writes::write_capture(&self.state.deps, write).await {
            Ok(WriteOutcome::Saved(id) | WriteOutcome::Duplicate(id)) => {
                Ok((format!("saved; Letopis will file it (capture: {id})"), 1))
            }
            Err(WriteError::Invalid(text)) => Err(Failure::bad(text)),
            Err(WriteError::Engine(e)) => Err(Failure::internal("remember", e)),
        }
    }

    /// Reads a capture back.
    #[tool(
        description = "Where a remembered text stands (pending, filed, ...) and the items it filed."
    )]
    async fn letopis_capture_status(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(params): Parameters<IdParams>,
    ) -> Result<String, String> {
        let client = self
            .caller_with(&parts, "letopis_capture_status", Scope::Write)
            .await?;
        let answer = self.capture_status(client.trusted, &params.id).await;
        self.finish("letopis_capture_status", &client, answer).await
    }

    async fn capture_status(&self, trusted: bool, id: &str) -> Answer {
        let id: CaptureId = id
            .trim()
            .parse()
            .map_err(|_| Failure::bad("the capture id is not a valid id"))?;
        let view = api_reads::capture(&self.state.deps, id, trusted)
            .await
            .map_err(|e| Failure::internal("capture read", e))?
            .ok_or_else(|| Failure::not_found("no such capture"))?;
        let count = u32::try_from(view.items.len()).unwrap_or(u32::MAX);
        Ok((render::capture(&view), count))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn parts_with(session: Option<&str>) -> Parts {
        let mut request = axum::http::Request::builder();
        if let Some(session) = session {
            request = request.header("mcp-session-id", session);
        }
        request.body(()).unwrap().into_parts().0
    }

    #[test]
    fn the_session_name_is_sanitised_and_cut() {
        assert_eq!(session_name(&parts_with(None)), None);
        assert_eq!(session_name(&parts_with(Some("ab c/d"))).unwrap(), "ab_c_d");
        let long = "a".repeat(150);
        assert_eq!(session_name(&parts_with(Some(&long))).unwrap().len(), 100);
        let odd = session_name(&parts_with(Some("a b/c\"d"))).unwrap();
        assert!(letopis_engine::api_writes::check_session(&odd).is_ok());
    }
}
