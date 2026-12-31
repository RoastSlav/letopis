//! The chat page: `GET /chat` — the frame the chat's script fills. The
//! HTML holds no message text: the list starts empty and `chat.js` renders the rows
//! from the JSON routes. The CSRF token sits in a `data-` attribute, never in a URL,
//! and the page carries `Permissions-Policy: microphone=(self)` for the mic.

use axum::Router;
use axum::extract::Extension;
use axum::extract::OriginalUri;
use axum::extract::State;
use axum::http::HeaderName;
use axum::http::HeaderValue;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use maud::{Markup, html};

use crate::layout::{self, Ctx, Nav};
use crate::session_mw::Current;
use crate::state::WebState;

/// The page's route: `GET /chat`. It lives in `protected` like every page.
pub fn routes() -> Router<WebState> {
    Router::new().route("/chat", get(chat_page))
}

/// `GET /chat`: the chat frame — the empty message list, the send form, the attach
/// and mic controls, the script tag and the `data-` attributes the script reads.
/// The answer carries `Permissions-Policy: microphone=(self)`: the page's own
/// origin may use the mic, nobody else's.
async fn chat_page(
    State(state): State<WebState>,
    Extension(current): Extension<Current>,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let ctx = Ctx::from_current(&current, state.deps.clock.now(), uri.path());
    let body = chat_body(
        &ctx,
        state.chat().is_some(),
        state.deps.clock.time_zone().iana_name(),
    );
    let page = layout::page(&ctx, "Chat", Some(Nav::Chat), body);
    (
        [(
            HeaderName::from_static("permissions-policy"),
            HeaderValue::from_static("microphone=(self)"),
        )],
        page,
    )
        .into_response()
}

/// The page's body: the visually hidden heading (the menu says it),
/// the `<noscript>` line, the chat section with its `data-csrf`/`data-poll`/
/// `data-upload` attributes and the user's zone name in `data-tz` (the attribute stands only when the zone has an IANA name,
/// and the script falls back to the browser's zone without one), the empty
/// `#messages` list, the send form and the script tag. The state line is the
/// page's own words: "Loading…" while the chat runs, the sentence for one that
/// is not wired. The state line and the send form
/// carry `hidden` and `chat.js` takes it off at its start, so a
/// page without JavaScript keeps only the `<noscript>` sentence — no "Loading…"
/// over a form that cannot send.
fn chat_body(ctx: &Ctx, running: bool, zone: Option<&str>) -> Markup {
    let state_text = if running {
        "Loading…"
    } else {
        "The app chat is not running."
    };
    let csrf = ctx
        .session
        .as_ref()
        .map_or("", |session| session.csrf.as_str());
    html! {
        h1 class="visually-hidden" { "Chat" }
        noscript { "The chat needs JavaScript." }
        section id="chat" class="chat"
            data-csrf=(csrf)
            data-poll="/chat/messages"
            data-upload="/chat/upload"
            data-tz=[zone]
        {
            p id="state" class="chat-state" role="status" hidden { (state_text) }
            button id="older" type="button" class="chat-older btn btn-secondary" hidden { "Show older messages" }
            ol id="messages" role="log" aria-live="polite" aria-label="Messages" tabindex="-1" {}
            button id="new-messages" type="button" class="chat-new btn btn-secondary" hidden { "New messages" }
            div id="unsent" class="chat-unsent" hidden {}
            p id="chosen" class="chat-chosen" hidden {}
            p id="rec-status" class="chat-rec" role="status" {}
            p id="form-error" class="chat-error" role="alert" hidden {}
            form id="chat-form" class="chat-form" hidden {
                textarea id="text" rows="1" aria-label="Message" {}
                button id="attach" type="button" class="btn btn-secondary" aria-label="Attach" {
                    (attach_icon())
                    span class="icon-word" { "Attach" }
                }
                button id="mic" type="button" class="btn btn-secondary" {
                    span id="mic-word" { "Hold to talk" }
                    " "
                    span id="rec-seconds" aria-hidden="true" {}
                }
                button id="send" type="submit" class="btn btn-primary" { "Send" }
            }
            input id="file" type="file" hidden {}
        }
        script type="module" src="/static/chat.js" {}
    }
}

/// The attach button's mark: a paperclip in the frame every icon of
/// [`crate::icons`] follows — 20 px, `currentColor` stroke 1.75 wide, round ends
/// and joins, no fill, `aria-hidden`. The button's `aria-label` and its word
/// from 40rem up carry the name; the mark never does.
fn attach_icon() -> Markup {
    html! {
        svg width="20" height="20" viewBox="0 0 20 20" fill="none" stroke="currentColor"
            stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"
            aria-hidden="true" focusable="false" {
            path d="M17.87 9.21 L10.21 16.87 A5 5 0 0 1 3.13 9.79 L10.27 2.65 A3.33 3.33 0 1 1 15 7.37 L7.84 14.51 A1.67 1.67 0 0 1 5.48 12.15 L12.55 5.08" {}
        }
    }
}
