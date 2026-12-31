//! `POST /clients/add`: the add form's POST
//! from `/clients/new`. A stale step-up is the `303` to the step-up page,
//! nothing called; the name is checked locally with [`ApiClient::validate_name`];
//! an unparseable scope value is 400 and an empty set an error flash — every
//! refusal lands on `/clients/new`. A trusted client without the confirm
//! answers the question page that repeats name and scopes as hidden fields,
//! with `confirm=yes` and the button "Add and let it see sensitive items";
//! nothing is called until it is answered. Success answers **200** — not a
//! redirect — with the token page: the warn message, the token in a read-only
//! field (the one attribute it may ride), the Copy button the script shows and
//! "I have copied it" to the client's page. `Cache-Control: no-store` comes
//! from the security layer; the token never reaches a flash, a log or any
//! other attribute. The log carries the client name and the outcome kind only.

use std::collections::BTreeSet;

use axum::extract::Extension;
use axum::extract::Form;
use axum::extract::State;
use axum::extract::rejection::FormRejection;
use axum::response::{IntoResponse, Response};
use letopis_core::admin::{AdminReply, NewClientToken};
use letopis_core::api_client::{ApiClient, Scope};
use maud::html;

use crate::csrf;
use crate::flash::FlashKind;
use crate::layout::{self, Ctx, Nav};
use crate::login::form_or_400;
use crate::message::{Kind, Message};
use crate::pages::clients::{back_to_new, bad_request, client_path, field, fields};
use crate::pages::confirm;
use crate::session_mw::Current;
use crate::state::WebState;
use crate::stepup::{stepped_up, stepup_redirect};

/// `POST /clients/add`: CSRF first, then the fresh step-up (a stale one is the
/// `303` to the step-up page for `/clients/new`, nothing called), then the
/// name, the scope values, then the trusted checkbox: with it and without the
/// confirm the question page answers, with both the client is added. The form
/// is read as field pairs: `csrf`, `name`, `trusted`, `confirm` and the
/// repeated `scope` checkboxes.
pub async fn add_client(
    State(state): State<WebState>,
    Extension(current): Extension<Current>,
    pairs: Result<Form<Vec<(String, String)>>, FormRejection>,
) -> Response {
    let pairs = match form_or_400(pairs) {
        Ok(pairs) => pairs,
        Err(response) => return response,
    };
    if let Err(response) = csrf::check(&current, field(&pairs, "csrf").unwrap_or("")) {
        return response;
    }
    if !stepped_up(&current, state.deps.clock.now()) {
        tracing::debug!(outcome = "step-up", "web: add client");
        return stepup_redirect("/clients/new");
    }
    let name = field(&pairs, "name").unwrap_or("");
    if let Err(error) = ApiClient::validate_name(name) {
        tracing::debug!(outcome = "bad-name", "web: add client");
        return back_to_new(FlashKind::Error, &error.to_string());
    }
    let mut scopes: BTreeSet<Scope> = BTreeSet::new();
    for value in fields(&pairs, "scope") {
        match value.parse::<Scope>() {
            Ok(scope) => {
                scopes.insert(scope);
            }
            Err(_) => {
                tracing::debug!(outcome = "bad-scope", "web: add client");
                return bad_request();
            }
        }
    }
    if scopes.is_empty() {
        tracing::debug!(client = %name, outcome = "refused", "web: add client");
        return back_to_new(FlashKind::Error, "a client needs at least one scope");
    }
    let trusted = field(&pairs, "trusted") == Some("yes");
    if trusted && field(&pairs, "confirm") != Some("yes") {
        // the second consent — the question page, nothing called, and
        // the typed name and scopes ride on as hidden fields.
        tracing::debug!(client = %name, outcome = "question", "web: add client");
        return question_page(&current, &state, name, &scopes);
    }
    match state.admin.add_client(name, trusted, &scopes).await {
        Ok(AdminReply::Done(token)) => {
            tracing::debug!(client = %name, outcome = "done", "web: add client");
            token_page(&current, &state, token)
        }
        Ok(AdminReply::Refused(text)) => {
            tracing::debug!(client = %name, outcome = "refused", "web: add client");
            back_to_new(FlashKind::Error, &text)
        }
        Err(error) => {
            tracing::warn!(client = %name, error = %error, "web: add client failed");
            back_to_new(FlashKind::Error, "Could not reach the store.")
        }
    }
}

/// The question page of a trusted add without the confirm: the
/// confirm shell's one look — "Add <name>?", the sentence that says what it
/// will see, the form with the name and scopes as hidden fields, `trusted`,
/// `confirm=yes` and the button "Add and let it see sensitive items" — and
/// Cancel back to the add page. The POST's own checks stand as they are.
fn question_page(
    current: &Current,
    state: &WebState,
    name: &str,
    scopes: &BTreeSet<Scope>,
) -> Response {
    let ctx = Ctx::from_current(current, state.deps.clock.now(), "/clients/new");
    let csrf = ctx
        .session
        .as_ref()
        .map(|session| session.csrf.clone())
        .unwrap_or_default();
    confirm::page(
        &ctx,
        "API clients",
        Nav::Clients,
        html! { "Add " (name) "?" },
        html! { "Once added, this client may then be shown sensitive personal data." },
        html! {
            form method="post" action="/clients/add" {
                input type="hidden" name="csrf" value=(csrf);
                input type="hidden" name="name" value=(name);
                input type="hidden" name="trusted" value="yes";
                @for scope in scopes {
                    input type="hidden" name="scope" value=(scope.as_text());
                }
                input type="hidden" name="confirm" value="yes";
                button type="submit" class="btn btn-primary" {
                    "Add and let it see sensitive items"
                }
            }
        },
        "/clients/new",
    )
}

/// The one-time token page (200): the `h1` names the
/// client, the warn message "Copy it now. It is shown only this once.", the
/// visible "Token" label, the token in a read-only field — the one attribute
/// it rides — selected on focus, the Copy button the script shows when the
/// clipboard exists, the "How to use it" line and "I have copied it" to the
/// client's page. The token's text is read once into the maud body and the
/// [`NewClientToken`] is dropped right after — it never reaches a variable
/// that outlives the response build, a flash, a URL, the title, another
/// attribute or a log line. The name renders from the port's reply, escaped
/// by maud.
fn token_page(current: &Current, state: &WebState, token: NewClientToken) -> Response {
    let ctx = Ctx::from_current(current, state.deps.clock.now(), "/clients/new");
    let body = html! {
        h1 { "Client " (token.name) " added" }
        (Message::new(Kind::Warn, html! { "Copy it now. It is shown only this once." }).render())
        div class="token-row" {
            label for=("token-field") { "Token" }
            input type="text" id="token-field" class="token-field" readonly
                value=(token.expose()) autocomplete="off";
            button type="button" class="btn btn-secondary" hidden aria-live="polite"
                data-copy-token {
                "Copy"
            }
        }
        p { "How to use it: paste it into the app that calls the API." }
        a class="btn btn-primary" href=(client_path(&token.name)) { "I have copied it" }
        script src="/static/clipboard.js" {}
    };
    drop(token);
    layout::page(&ctx, "API clients", Some(Nav::Clients), body).into_response()
}
