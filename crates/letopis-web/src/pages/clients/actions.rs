//! The four row-action POSTs: `POST
//! /clients/scopes`, `POST /clients/trust`, `POST /clients/untrust` and
//! `POST /clients/revoke`. The scopes POST reads the client's current scopes
//! from [`clients()`], computes `add` and `remove` against the posted set —
//! adding needs a fresh step-up, a pure removal needs none — and refuses an
//! empty set and an unchanged set without a call. Trust needs the step-up and
//! the confirm checkbox; revoke needs the confirm field; untrust needs neither
//! (it only narrows access). The flashes land on the client's page — the scopes and the trust
//! POSTs and their step-ups — and the revoke, the "no live client" refusals
//! and a trust refusal for a client no tab holds live on the list (the lookup decides, never the text). Every name is shape-checked
//! (empty or over 40 characters is 400), and the log carries the client name
//! and the outcome kind only.

use std::collections::BTreeSet;

use axum::extract::Extension;
use axum::extract::Form;
use axum::extract::State;
use axum::extract::rejection::FormRejection;
use axum::response::Response;
use letopis_core::admin::AdminReply;
use letopis_core::api_client::Scope;

use crate::csrf;
use crate::flash::{self, FlashKind};
use crate::fmt;
use crate::login::form_or_400;
use crate::pages::clients::{
    back, back_to_client, bad_request, client_path, field, fields, shaped_name,
};
use crate::pages::confirm;
use crate::session_mw::Current;
use crate::state::WebState;
use crate::stepup::{stepped_up, stepup_redirect};

/// `POST /clients/scopes` (fields `name`, repeated `scope`, `csrf`): CSRF
/// first, then the name's shape, then the scope values' shape (a bad one is
/// 400). The handler reads the client's current scopes, computes `add` and
/// `remove` and answers "No change." when both are empty. A revoked or
/// unknown client is refused — "client: no live client named X", no port call
/// — before the step-up check, on the list; the empty-set refusal stands
/// after that lookup, on the client's page. A non-empty
/// `add` needs a fresh step-up; every other answer lands on the client's page, and the port's words are the flash.
pub async fn scopes(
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
    let Some(name) = action_name(&pairs) else {
        tracing::debug!(outcome = "bad-name", "web: scopes");
        return bad_request();
    };
    let mut posted: BTreeSet<Scope> = BTreeSet::new();
    for value in fields(&pairs, "scope") {
        match value.parse::<Scope>() {
            Ok(scope) => {
                posted.insert(scope);
            }
            Err(_) => {
                tracing::debug!(client = ?name, outcome = "bad-scope", "web: scopes");
                return bad_request();
            }
        }
    }
    let clients = match state.admin.clients().await {
        Ok(clients) => clients,
        Err(error) => {
            tracing::warn!(client = ?name, error = %error, "web: scopes failed");
            // like the handler's other answers, the
            // store failure lands on the client's page, not the list.
            return back_to_client(&name, FlashKind::Error, "Could not reach the store.");
        }
    };
    let Some(live) = clients
        .iter()
        .find(|client| client.name == name && client.revoked_at.is_none())
    else {
        tracing::debug!(client = ?name, outcome = "refused", "web: scopes");
        return back(
            FlashKind::Error,
            &format!("client: no live client named {name}"),
        );
    };
    // the empty-set refusal stands after the live
    // lookup, so a revoked name gets the "no live client" answer on the list
    // and a live one the refusal on its page.
    if posted.is_empty() {
        tracing::debug!(client = ?name, outcome = "refused", "web: scopes");
        return back_to_client(
            &name,
            FlashKind::Error,
            "a client needs at least one scope (to stop one, revoke it)",
        );
    }
    let held = live.scopes.clone();
    let add: Vec<Scope> = posted.difference(&held).cloned().collect();
    let remove: Vec<Scope> = held.difference(&posted).cloned().collect();
    if add.is_empty() && remove.is_empty() {
        tracing::debug!(client = ?name, outcome = "no-change", "web: scopes");
        // nothing happened — a note, not a "Done:".
        return back_to_client(&name, FlashKind::Note, "No change.");
    }
    if !add.is_empty() && !stepped_up(&current, state.deps.clock.now()) {
        tracing::debug!(client = ?name, outcome = "step-up", "web: scopes");
        // the action's step-up comes back to the client's page.
        return stepup_redirect(&client_path(&name));
    }
    match state.admin.change_client_scopes(&name, &add, &remove).await {
        Ok(AdminReply::Done(_)) => {
            tracing::debug!(client = ?name, outcome = "done", "web: scopes");
            back_to_client(&name, FlashKind::Ok, "Scopes saved.")
        }
        Ok(AdminReply::Refused(text)) => {
            tracing::debug!(client = ?name, outcome = "refused", "web: scopes");
            back_to_client(&name, FlashKind::Error, &text)
        }
        Err(error) => {
            tracing::warn!(client = ?name, error = %error, "web: scopes failed");
            back_to_client(&name, FlashKind::Error, "Could not reach the store.")
        }
    }
}

/// `POST /clients/trust` (fields `name`, `confirm`, `csrf`): the CSRF check,
/// then the name's shape (a bad one is 400 before the step-up, so the step-up's
/// `next` can carry the name), then the fresh step-up — a stale one is the `303`
/// to the step-up page for this action's own confirm page — then the confirm
/// checkbox, then [`set_client_trusted`](letopis_core::ports::AdminPort::set_client_trusted)
/// with `true`. The done flash lands on the client's page; the port's
/// words are the flash.
pub async fn trust(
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
    let Some(name) = action_name(&pairs) else {
        tracing::debug!(outcome = "bad-name", "web: client trust");
        return bad_request();
    };
    if !stepped_up(&current, state.deps.clock.now()) {
        tracing::debug!(client = ?name, outcome = "step-up", "web: client trust");
        return stepup_redirect(&confirm_next(&name));
    }
    if field(&pairs, "confirm") != Some("yes") {
        tracing::debug!(outcome = "refused", "web: client trust");
        return question_flash(&confirm_next(&name));
    }
    set_trusted(state, name, "web: client trust", true).await
}

/// `POST /clients/untrust`: the CSRF check, then the name's shape, then
/// [`set_client_trusted`](letopis_core::ports::AdminPort::set_client_trusted)
/// with `false`. No step-up and no confirm — it only narrows access; the flash
/// lands on the client's page with the port's words.
pub async fn untrust(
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
    let Some(name) = action_name(&pairs) else {
        tracing::debug!(outcome = "bad-name", "web: client untrust");
        return bad_request();
    };
    set_trusted(state, name, "web: client untrust", false).await
}

/// `POST /clients/revoke`: the CSRF check, then the name's shape, then the
/// confirm field of the question page — the same guard as the other three, so no
/// form or script revokes without it — then
/// [`revoke_client`](letopis_core::ports::AdminPort::revoke_client). No step-up
/// — it only narrows access; the port's words are the flash.
pub async fn revoke(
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
    let Some(name) = action_name(&pairs) else {
        tracing::debug!(outcome = "bad-name", "web: revoke client");
        return bad_request();
    };
    if field(&pairs, "confirm") != Some("yes") {
        tracing::debug!(outcome = "refused", "web: revoke client");
        return question_flash(&revoke_next(&name));
    }
    match state.admin.revoke_client(&name).await {
        Ok(AdminReply::Done(text)) => {
            tracing::debug!(client = ?name, outcome = "done", "web: revoke client");
            back(FlashKind::Ok, &text)
        }
        Ok(AdminReply::Refused(text)) => {
            tracing::debug!(client = ?name, outcome = "refused", "web: revoke client");
            back(FlashKind::Error, &text)
        }
        Err(error) => {
            tracing::warn!(client = ?name, error = %error, "web: revoke client failed");
            back(FlashKind::Error, "Could not reach the store.")
        }
    }
}

/// The trust or untrust call both POSTs share (both come back to the
/// client's page): the port's words are the flash — `Done` ok, `Refused`
/// error — or the generic sentence for a port failure. A refusal reads the
/// clients: a client revoked in another tab has no page
/// (it is the 404), so the flash lands on the list when none of that name is
/// live and on its page otherwise — the lookup decides, never the text.
/// `action` names the handler for the log line only.
async fn set_trusted(state: WebState, name: String, action: &str, trusted: bool) -> Response {
    match state.admin.set_client_trusted(&name, trusted).await {
        Ok(AdminReply::Done(text)) => {
            tracing::debug!(client = ?name, outcome = "done", "{action}");
            back_to_client(&name, FlashKind::Ok, &text)
        }
        Ok(AdminReply::Refused(text)) => {
            tracing::debug!(client = ?name, outcome = "refused", "{action}");
            let live = match state.admin.clients().await {
                Ok(clients) => clients
                    .iter()
                    .any(|client| client.name == name && client.revoked_at.is_none()),
                Err(_) => false,
            };
            if live {
                back_to_client(&name, FlashKind::Error, &text)
            } else {
                back(FlashKind::Error, &text)
            }
        }
        Err(error) => {
            tracing::warn!(client = ?name, error = %error, "{action} failed");
            back_to_client(&name, FlashKind::Error, "Could not reach the store.")
        }
    }
}

/// The client name from the pairs when its shape is valid for a row action:
/// present, non-empty and at most `MAX_NAME_CHARS` characters
/// ([`letopis_core::api_client::MAX_NAME_CHARS`]); `None` otherwise (the plain
/// 400). The value itself is never logged.
fn action_name(pairs: &[(String, String)]) -> Option<String> {
    shaped_name(field(pairs, "name"))
}

/// The step-up's `next` for the trust POST: the client's confirm page with the
/// name, percent-encoded ([`fmt::pct`]); the list page when the address would be
/// over the cap [`safe_next`](crate::login::safe_next) keeps.
fn confirm_next(name: &str) -> String {
    confirm::next(
        &format!("/clients/trust?name={}", fmt::pct(name)),
        "/clients",
    )
}

/// The revoke question page's address, for [`question_flash`]: the same shape
/// as [`confirm_next`], the revoke page of the confirm shell.
fn revoke_next(name: &str) -> String {
    confirm::next(
        &format!("/clients/revoke?name={}", fmt::pct(name)),
        "/clients",
    )
}

/// The flash of a POST whose question was not answered:
/// the sentence and the `303` to the question page's address — the name's own
/// page where the name is known, the list page when it is not.
fn question_flash(next: &str) -> Response {
    flash::redirect(
        next,
        FlashKind::Error,
        "Nothing was changed: the question was not answered.",
    )
}
