//! The read tools: search, history, item, page, upcoming, profile.

use axum::http::request::Parts;
use letopis_core::api_client::Scope;
use letopis_core::ids::{ItemId, PageId};
use letopis_engine::api_reads;
use letopis_engine::api_reads::HistoryRequest;
use letopis_engine::error::EngineError;
use rmcp::handler::server::tool::Extension;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::schemars::JsonSchema;
use rmcp::{tool, tool_router};
use serde::Deserialize;

use super::{Answer, Failure, LetopisMcp, render};

/// The default and the bounds of a search's `limit`, as in `GET /v1/search`.
const SEARCH_LIMIT_DEFAULT: u32 = 8;
const SEARCH_LIMIT_RANGE: (u32, u32) = (1, 20);
/// The bounds of a search's `query`, in characters.
const QUERY_RANGE: (usize, usize) = (1, 500);

/// What to search for.
#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub(crate) struct SearchParams {
    /// Words or a question; matched by words and by meaning.
    query: String,
    /// How many hits to return (1-20, default 8).
    limit: Option<u32>,
}

/// What to search the saved history for.
#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub(crate) struct HistoryParams {
    /// Words to look for in the saved history.
    query: String,
    /// Only this kind: visit, file or chat.
    kind: Option<String>,
    /// Only records on or after this day (YYYY-MM-DD).
    since: Option<String>,
    /// Only records on or before this day (YYYY-MM-DD).
    until: Option<String>,
    /// How many records to return (1-20, default 10).
    limit: Option<u32>,
}

/// One thing by its id.
#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub(crate) struct IdParams {
    /// The id, as printed after "id:" in other results. For a page, "me" is the user's own page.
    pub(super) id: String,
}

/// How far ahead to look.
#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub(crate) struct UpcomingParams {
    /// How many days ahead (1-31, default 7).
    days: Option<u32>,
}

fn parse_id<T: std::str::FromStr>(what: &str, id: &str) -> Result<T, Failure> {
    id.trim()
        .parse()
        .map_err(|_| Failure::bad(format!("the {what} id is not a valid id")))
}

#[tool_router(router = read_router, vis = "pub(super)")]
impl LetopisMcp {
    /// Searches the user's memory.
    #[tool(
        description = "Search the owner's memory by words and meaning. Returns numbered lines, each with its id."
    )]
    async fn letopis_search(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(params): Parameters<SearchParams>,
    ) -> Result<String, String> {
        let client = self
            .caller_with(&parts, "letopis_search", Scope::Read)
            .await?;
        let answer = self.search(client.trusted, params).await;
        self.finish("letopis_search", &client, answer).await
    }

    async fn search(&self, trusted: bool, params: SearchParams) -> Answer {
        let query = params.query.trim();
        let chars = query.chars().count();
        if chars < QUERY_RANGE.0 || chars > QUERY_RANGE.1 {
            return Err(Failure::bad(format!(
                "query must be {} to {} characters",
                QUERY_RANGE.0, QUERY_RANGE.1
            )));
        }
        let limit = params
            .limit
            .unwrap_or(SEARCH_LIMIT_DEFAULT)
            .clamp(SEARCH_LIMIT_RANGE.0, SEARCH_LIMIT_RANGE.1);
        let found = api_reads::search(&self.state.deps, query, limit, false, trusted)
            .await
            .map_err(|e| Failure::internal("search", e))?;
        let count = u32::try_from(found.len()).unwrap_or(u32::MAX);
        Ok((render::search(&found), count))
    }

    /// Searches the saved history.
    #[tool(
        description = "Search the owner's saved history: the pages they visited, files on \
                       their computer and their chats with other AIs. Returns dated lines."
    )]
    async fn letopis_history(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(params): Parameters<HistoryParams>,
    ) -> Result<String, String> {
        let client = self
            .caller_with(&parts, "letopis_history", Scope::Read)
            .await?;
        let answer = self.history(client.trusted, params).await;
        self.finish("letopis_history", &client, answer).await
    }

    async fn history(&self, trusted: bool, params: HistoryParams) -> Answer {
        let request = HistoryRequest {
            query: params.query,
            kind: params.kind,
            since: params.since,
            until: params.until,
            limit: params.limit,
        };
        let records = api_reads::history(&self.state.deps, trusted, request)
            .await
            .map_err(|e| match e {
                EngineError::Invalid(text) => Failure::bad(text),
                other => Failure::internal("history", other),
            })?;
        let count = u32::try_from(records.len()).unwrap_or(u32::MAX);
        if records.is_empty() {
            return Ok(("nothing in the saved history for that".into(), 0));
        }
        let tz = self.state.deps.clock.time_zone();
        let lines: Vec<String> = records
            .iter()
            .map(|record| api_reads::history_line(record, &tz))
            .collect();
        Ok((lines.join("\n"), count))
    }

    /// Reads one item.
    #[tool(
        description = "Read one item in full: its line, its whole body, its project and topics."
    )]
    async fn letopis_item(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(params): Parameters<IdParams>,
    ) -> Result<String, String> {
        let client = self
            .caller_with(&parts, "letopis_item", Scope::Read)
            .await?;
        let answer = self.item(client.trusted, &params.id).await;
        self.finish("letopis_item", &client, answer).await
    }

    async fn item(&self, trusted: bool, id: &str) -> Answer {
        let id: ItemId = parse_id("item", id)?;
        let detail = api_reads::item(&self.state.deps, id, trusted)
            .await
            .map_err(|e| Failure::internal("item read", e))?
            .ok_or_else(|| Failure::not_found("no such item"))?;
        Ok((render::item(&detail), 1))
    }

    /// Reads one page.
    #[tool(
        description = "Read a standing page's text by id; the id \"me\" is the owner's own page."
    )]
    async fn letopis_page(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(params): Parameters<IdParams>,
    ) -> Result<String, String> {
        let client = self
            .caller_with(&parts, "letopis_page", Scope::Read)
            .await?;
        let answer = self.page(client.trusted, &params.id).await;
        self.finish("letopis_page", &client, answer).await
    }

    async fn page(&self, trusted: bool, id: &str) -> Answer {
        let id = match id.trim() {
            "me" => None,
            other => Some(parse_id::<PageId>("page", other)?),
        };
        let page = api_reads::page(&self.state.deps, id, trusted)
            .await
            .map_err(|e| Failure::internal("page read", e))?
            .ok_or_else(|| Failure::not_found("no such page"))?;
        let count = u32::try_from(page.block_count()).unwrap_or(u32::MAX);
        Ok((page.text, count))
    }

    /// What is coming up.
    #[tool(
        description = "What is coming up: dated items from today on, and overdue tasks under their own heading."
    )]
    async fn letopis_upcoming(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(params): Parameters<UpcomingParams>,
    ) -> Result<String, String> {
        let client = self
            .caller_with(&parts, "letopis_upcoming", Scope::Read)
            .await?;
        let answer = self.upcoming(client.trusted, params.days).await;
        self.finish("letopis_upcoming", &client, answer).await
    }

    async fn upcoming(&self, trusted: bool, days: Option<u32>) -> Answer {
        let agenda = api_reads::upcoming(&self.state.deps, days, trusted)
            .await
            .map_err(|e| Failure::internal("upcoming", e))?;
        let count = u32::try_from(agenda.upcoming.len() + agenda.overdue.len()).unwrap_or(u32::MAX);
        Ok((render::upcoming(&agenda), count))
    }

    /// The user's profile.
    #[tool(description = "The user's standing profile: what Letopis knows about them.")]
    async fn letopis_profile(&self, Extension(parts): Extension<Parts>) -> Result<String, String> {
        let client = self
            .caller_with(&parts, "letopis_profile", Scope::Read)
            .await?;
        let answer = self.profile(client.trusted).await;
        self.finish("letopis_profile", &client, answer).await
    }

    async fn profile(&self, trusted: bool) -> Answer {
        let profile = api_reads::profile(&self.state.deps, trusted)
            .await
            .map_err(|e| Failure::internal("profile", e))?;
        let count = u32::try_from(profile.lines).unwrap_or(u32::MAX);
        if profile.text.is_empty() {
            return Ok(("no profile yet".into(), 0));
        }
        Ok((profile.text, count))
    }
}
