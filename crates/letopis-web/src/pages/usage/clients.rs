//! The usage page's API clients part: every live client's calls
//! inside the window — "N", or "1000+" when the read's cap of 1000 was reached
//! and its oldest row is still inside the window. A failing read is this
//! part's line, never a 500.

use jiff::Timestamp;
use maud::{Markup, html};

use crate::list::{Col, Role, list};
use crate::message::{Kind, Message};
use crate::state::WebState;

/// The page's cap on the API calls read per client: at the cap, and the
/// oldest row the read holds still inside the window, the count shows "1000+".
const API_CALLS_CAP: u32 = 1000;

/// One live client's call count in the window: "N", or "1000+" when the read
/// hit its cap and the oldest row it holds is still inside the window.
pub(super) struct ClientCalls {
    /// The client's name.
    name: String,
    /// The count's text.
    count: String,
}

/// The API clients' call counts: every live client, its `api_calls` rows
/// (newest first, at most [`API_CALLS_CAP`]) counted inside the window.
pub(super) async fn counts(
    state: &WebState,
    since: Timestamp,
    until: Timestamp,
) -> Result<Vec<ClientCalls>, String> {
    let clients = state
        .deps
        .store
        .api_clients()
        .await
        .map_err(|error| error.to_string())?;
    let mut result = Vec::new();
    for client in clients.iter().filter(|client| client.revoked_at.is_none()) {
        let calls = state
            .deps
            .store
            .api_calls(client.id, API_CALLS_CAP)
            .await
            .map_err(|error| error.to_string())?;
        let in_window = calls
            .iter()
            .filter(|call| call.at >= since && call.at < until)
            .count();
        let capped = calls.len() as u32 == API_CALLS_CAP
            && calls.last().is_some_and(|call| call.at >= since);
        result.push(ClientCalls {
            name: client.name.clone(),
            count: if capped {
                "1000+".to_string()
            } else {
                in_window.to_string()
            },
        });
    }
    Ok(result)
}

/// The part below the model tables: one row per live client — name, calls in
/// the window. No live clients: the fixed line. A failing read: the part's
/// line.
pub(super) fn section(result: &Result<Vec<ClientCalls>, String>) -> Markup {
    let result = match result {
        Ok(result) => result,
        Err(error) => {
            tracing::warn!(error = %error, "web: usage: api clients read failed");
            return html! {
                section {
                    h2 { "API clients" }
                    (Message::new(Kind::Error, html! { "Could not read the API clients." }).render())
                }
            };
        }
    };
    if result.is_empty() {
        return html! {
            section {
                h2 { "API clients" }
                p { "No live API clients." }
            }
        };
    }
    let cols = [
        Col::new("Name", Role::Title),
        Col::new("Calls in the window", Role::Num),
    ];
    let rows: Vec<Vec<Markup>> = result
        .iter()
        .map(|entry| vec![html! { (entry.name) }, html! { (entry.count) }])
        .collect();
    html! {
        section {
            h2 { "API clients" }
            (list("API clients", &cols, rows))
        }
    }
}
