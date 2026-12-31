//! The AI connections page: `GET /ai` — the one page for the
//! providers and their trust, one card per provider: the name and the state
//! ("Answering" / the [`crate::labels`] not-answering word with the detail),
//! the where-line ("gpt-5 · in the cloud", "qwen4-35b · on your own network
//! (host)"), the sentence that matters ("May see sensitive items." / the
//! [`crate::labels`] never-sensitive line) and the action — the link to the
//! question ("Trust…") or the stop form ("Stop trusting"), and the quiet
//! "Settings" when the settings section exists. The clients live at
//! `/clients`; nothing here is a table.
//!
//! A failed read is the error message "Could not read this: <short error>"
//! (escaped, cut) — the page never answers 500. Every name, detail, model and
//! host is third-party text, escaped by maud; none reaches a `<title>` or an
//! attribute.

use axum::Router;
use axum::extract::Extension;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use letopis_core::admin::ProviderView;
use letopis_core::ports::AdminError;
use maud::{Markup, html};

use crate::fmt;
use crate::labels;
use crate::layout::{self, Ctx, Nav};
use crate::list::empty;
use crate::message::{Kind, Message};
use crate::pages::trust::confirm_path;
use crate::session_mw::Current;
use crate::state::WebState;

/// The longest provider detail a card shows, in characters ([`fmt::cut`]).
pub(crate) const DETAIL_CHARS: usize = 200;

/// The longest read error the page shows, in characters.
const ERROR_CHARS: usize = 200;

/// The AI connections page's routes: `GET /ai`. It joins the `PROTECTED` table
/// like every page that touches the user's data.
pub fn routes() -> Router<WebState> {
    Router::new().route("/ai", get(ai_page))
}

/// `GET /ai`: the intro, then the provider cards. The providers read
/// and the sections read run in order; a failure of the providers read is the
/// error message, never a 500. The cause of a failed read goes to the server log
/// only. The pending bar rides the layout like every settings page's.
pub async fn ai_page(
    State(state): State<WebState>,
    Extension(current): Extension<Current>,
) -> Response {
    let providers = state.admin.providers().await;
    let sections = state.admin.sections().await;
    let ctx = Ctx::from_current(&current, state.deps.clock.now(), "/ai");
    let settings_providers = sections
        .as_ref()
        .is_ok_and(|sections| sections.iter().any(|section| section.name == "providers"));
    let csrf = ctx
        .session
        .as_ref()
        .map(|session| session.csrf.clone())
        .unwrap_or_default();
    let body = html! {
        h1 { "AI connections" }
        p class="intro" {
            "Which AI services Letopis uses, and which of them may see sensitive items."
            " A change here takes effect after a "
            a href="/settings/apply" { "restart" }
            "."
        }
        (providers_part(&providers, &csrf, settings_providers))
    };
    layout::page(&ctx, "AI connections", Some(Nav::Ai), body).into_response()
}

/// The providers part: the card list, the empty state or the error message.
fn providers_part(
    result: &Result<Vec<ProviderView>, AdminError>,
    csrf: &str,
    settings_providers: bool,
) -> Markup {
    match result {
        Err(error) => {
            tracing::warn!(error = %error, "web: ai: providers read failed");
            error_line(error)
        }
        Ok(providers) => {
            if providers.is_empty() {
                return empty(
                    "No AI service is set up yet.",
                    "",
                    settings_providers.then_some(("Settings", "/settings/providers")),
                );
            }
            let cards: Vec<Markup> = providers
                .iter()
                .map(|provider| card(provider, csrf, settings_providers))
                .collect();
            html! {
                ul class="cards" {
                    @for card in cards {
                        (card)
                    }
                }
            }
        }
    }
}

/// One provider's card (the shared card of): the head
/// holds the name (`h2`) and the state and wraps inside its column; the actions
/// stand beside it; then the where-line and the sentence, each over both
/// columns. The long name, detail, model and host wrap by the sheet's rules.
fn card(provider: &ProviderView, csrf: &str, settings_providers: bool) -> Markup {
    let state = match (provider.up, &provider.detail) {
        (true, _) => labels::provider_answering().to_string(),
        (false, Some(detail)) => format!(
            "{}: {}",
            labels::provider_not_answering_state(),
            fmt::cut(detail, DETAIL_CHARS)
        ),
        (false, None) => labels::provider_not_answering_state(),
    };
    html! {
        li class="card" {
            div class="card-head" {
                h2 { (provider.name) }
                span class="card-state" { (state) }
            }
            (actions(provider, csrf, settings_providers))
            p class="card-line" { (where_line(provider)) }
            p class="card-line" {
                @if provider.trusted {
                    (labels::provider_may_see_sensitive_line())
                } @else {
                    (labels::provider_never_sensitive_line())
                }
            }
        }
    }
}

/// The card's action: a trusted provider gets the stop form, an
/// untrusted one the link to its confirm page; the quiet "Settings" link stands
/// beside it when the settings list holds the `providers` section. The visible
/// words are the same on every card, so each carries its provider's name as a
/// visually hidden word for screen readers: the Trust link reads "Trust codex…"
/// aloud — "Trust", the hidden name, then the "…". The stop
/// button wears the secondary look, as the client page's does:
/// it takes away a right and can be given back, it destroys nothing.
fn actions(provider: &ProviderView, csrf: &str, settings_providers: bool) -> Markup {
    let action = if provider.trusted {
        html! {
            form method="post" action="/trust/untrust" {
                input type="hidden" name="csrf" value=(csrf);
                input type="hidden" name="provider" value=(provider.name);
                button type="submit" class="btn btn-secondary" {
                    "Stop trusting"
                    span class="visually-hidden" { " " (provider.name) }
                }
            }
        }
    } else {
        html! {
            a class="btn btn-secondary" href=(confirm_path(&provider.name)) {
                "Trust"
                span class="visually-hidden" { " " (provider.name) }
                "…"
            }
        }
    };
    let settings = settings_providers.then(|| {
        html! {
            a class="btn btn-quiet" href="/settings/providers" {
                "Settings"
                span class="visually-hidden" { " " (provider.name) }
            }
        }
    });
    html! {
        div class="card-actions" {
            (action)
            @if let Some(settings) = settings {
                (settings)
            }
        }
    }
}

/// The where-line: the model and where it runs, joined by ` · `; what is missing
/// is left out, never a dash. "On your own network" comes from `local` alone and
/// carries the host when there is one; a line that begins with the
/// place begins with a capital.
fn where_line(provider: &ProviderView) -> String {
    let locality = if provider.local {
        match &provider.host {
            Some(host) => format!("on your own network ({host})"),
            None => "on your own network".to_string(),
        }
    } else {
        "in the cloud".to_string()
    };
    match &provider.model {
        Some(model) => format!("{model} · {locality}"),
        // A line that begins with the place begins with a capital.
        None => leading_cap(&locality),
    }
}

/// `text` with its first character upper-cased.
fn leading_cap(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

/// The failed read's message: the fixed sentence and the error's text, cut and
/// escaped by maud, in the error message. The cause never reaches a title or
/// an attribute.
fn error_line(error: &AdminError) -> Markup {
    Message::new(
        Kind::Error,
        html! { "Could not read this: " (fmt::cut(&error.to_string(), ERROR_CHARS)) },
    )
    .render()
}
