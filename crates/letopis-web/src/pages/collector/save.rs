//! The collector page's save: `POST /collector/save` — one
//! client's whole object in one write through the settings path, so one history
//! entry and one Undo. CSRF first, then the client name and the fields
//! ([`form::parse_save`]), then the fingerprint of the stored section the form was
//! rendered from, then the write: an empty save with nothing stored writes
//! nothing and says "Nothing is set here for <name>.";
//! the "Remove these settings" form or an empty object with a stored section
//! calls `unset_setting`, otherwise one `set_setting` with the inline TOML
//! table. Every refusal answers `422` with the same page — that client's form
//! filled with what was posted, the error text at the top of that card and, when
//! the reason names a field, beside the field too; success is a
//! `303` to `/collector` — no anchor, so a phone stays where the message stands — with the flash "Saved the settings for <name>." or
//! "Removed the settings for <name>." (the removal form and a save with every
//! field on the computer's own file alike). The log carries the
//! outcome kind only, never a value.

use axum::extract::Extension;
use axum::extract::Form;
use axum::extract::State;
use axum::extract::rejection::FormRejection;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use letopis_core::admin::AdminReply;

use crate::csrf;
use crate::flash::{self, FlashKind};
use crate::layout::{self, Ctx, Nav};
use crate::login::form_or_400;
use crate::pages::collector::{form, view};
use crate::pages::internal_error;
use crate::session_mw::Current;
use crate::state::WebState;
use crate::undo::UndoId;
use letopis_core::ids::ChangeId;

/// The refusal when the stored section changed since the page was opened:
/// the page comes back with the new fingerprint in the hidden field.
const CHANGED: &str =
    "These settings changed since you opened the page. Check them and save again.";

/// The refusal when the settings store cannot be reached.
const UNREACHABLE: &str = "Could not reach the settings store.";

/// What a refusal carries: the words for the user, the field the reason names
/// when it names one, the fingerprint the card's hidden field gets — the one the
/// form was posted with, or the new one when the stored section changed — and
/// whether the stored section changed.
struct Refused {
    /// The words for the user, at the top of that card.
    message: String,
    /// The key's name when the reason names a field.
    field: Option<String>,
    /// The fingerprint the card's hidden field carries.
    fingerprint: String,
    /// Whether the stored section changed since the page opened.
    changed: bool,
}

/// `POST /collector/save`: CSRF, then the form, then the fingerprint, then the
/// write; see the module's words for the refusals.
pub async fn save(
    State(state): State<WebState>,
    Extension(current): Extension<Current>,
    pairs: Result<Form<Vec<(String, String)>>, FormRejection>,
) -> Response {
    let pairs = match form_or_400(pairs) {
        Ok(pairs) => pairs,
        Err(response) => return response,
    };
    if let Err(response) = csrf::check(&current, &form::posted_text(&pairs, "csrf")) {
        return response;
    }
    let client = form::posted_text(&pairs, "client");
    if !form::client_name_ok(&client) {
        tracing::debug!(outcome = "refused", "web: collector save");
        let message = form::FormError::ClientName.to_string();
        let fingerprint = form::posted_text(&pairs, "fingerprint");
        return refused(
            &state,
            &current,
            &pairs,
            &client,
            &Refused {
                message,
                field: None,
                fingerprint,
                changed: false,
            },
        )
        .await;
    }
    // The two-saves check comes first: a form whose stored
    // section changed is refused before any field is read, and the refused form
    // carries the new fingerprint so the next save goes through.
    let sections = match state.admin.sections().await {
        Ok(sections) => sections,
        Err(error) => return internal_error("collector save", &error),
    };
    let keys = crate::pages::collector::collector_keys(&sections);
    let stored_object = form::stored_object(&keys, &client);
    let stored = form::fingerprint(&stored_object);
    let posted = form::posted_text(&pairs, "fingerprint");
    if stored != posted {
        tracing::debug!(outcome = "refused", "web: collector save");
        return refused(
            &state,
            &current,
            &pairs,
            &client,
            &Refused {
                message: CHANGED.to_string(),
                field: None,
                fingerprint: stored,
                changed: true,
            },
        )
        .await;
    }
    let path = format!("collector.{client}");
    let remove = form::posted_text(&pairs, "remove") == "yes";
    // The remove post carries no fields: its purpose is the unset below, so the
    // complete-form rule does not apply to it.
    let object = if remove {
        serde_json::Map::new()
    } else {
        match form::parse_save(&pairs) {
            Ok((_, object)) => object,
            Err(error) => {
                tracing::debug!(outcome = "refused", "web: collector save");
                let (message, field) = match &error {
                    form::FormError::ClientName => (error.to_string(), None),
                    form::FormError::Field { field, message } => {
                        (message.clone(), Some(field.clone()))
                    }
                };
                // A form refused for a field keeps the fingerprint it was posted
                // with, so the next save cannot overwrite a change it never saw.
                return refused(
                    &state,
                    &current,
                    &pairs,
                    &client,
                    &Refused {
                        message,
                        field,
                        fingerprint: posted,
                        changed: false,
                    },
                )
                .await;
            }
        }
    };
    let result = if remove {
        state.admin.unset_setting(&path).await
    } else if object.is_empty() && stored_object.is_empty() {
        // nothing is set here and nothing is stored —
        // say so and write nothing, never an unset of a section that was not
        // there.
        tracing::debug!(outcome = "done", "web: collector save");
        return flash::redirect_undo(
            "/collector",
            FlashKind::Note,
            &format!("Nothing is set here for {client}."),
            None,
        );
    } else if object.is_empty() {
        state.admin.unset_setting(&path).await
    } else {
        state
            .admin
            .set_setting(&path, &form::inline_table(&object))
            .await
    };
    match result {
        Ok(AdminReply::Done(done)) => {
            tracing::debug!(outcome = "done", "web: collector save");
            // the message says what happened and to which
            // computer, and the redirect carries no anchor — on a phone the
            // page stays at its top, where the message stands. The write's
            // change log row's id rides the flash as its undo part: the message's Undo posts it to `/settings/undo`.
            let text = if remove || object.is_empty() {
                // A save with every
                // field on the computer's own file removes the section, and its
                // message says so — "Removed the settings for <name>."
                format!("Removed the settings for {client}.")
            } else {
                format!("Saved the settings for {client}.")
            };
            flash::redirect_undo(
                "/collector",
                FlashKind::Ok,
                &text,
                done.change.map(|id| UndoId::Setting(ChangeId(id))),
            )
        }
        Ok(AdminReply::Refused(text)) => {
            tracing::debug!(outcome = "refused", "web: collector save");
            refused(
                &state,
                &current,
                &pairs,
                &client,
                &Refused {
                    message: text,
                    field: None,
                    fingerprint: posted,
                    changed: false,
                },
            )
            .await
        }
        Err(error) => {
            tracing::warn!(error = %error, "web: collector save failed");
            refused(
                &state,
                &current,
                &pairs,
                &client,
                &Refused {
                    message: UNREACHABLE.to_string(),
                    field: None,
                    fingerprint: posted,
                    changed: false,
                },
            )
            .await
        }
    }
}

/// The 422 answer a refused save gives: the same page with that client's card
/// filled with what was posted and the error text on it. The stored sections and
/// the clients are read again, so the card shows what is stored now; the card's
/// hidden fingerprint is `fingerprint` — the one the form was posted with, or the
/// new one when the stored section changed.
async fn refused(
    state: &WebState,
    current: &Current,
    pairs: &[(String, String)],
    client: &str,
    refused: &Refused,
) -> Response {
    let sections = match state.admin.sections().await {
        Ok(sections) => sections,
        Err(error) => return internal_error("collector save", &error),
    };
    let clients = match state.admin.clients().await {
        Ok(clients) => clients,
        Err(error) => return internal_error("collector save", &error),
    };
    let stored = form::client_views(&crate::pages::collector::collector_keys(&sections));
    let live = crate::pages::collector::live_clients(&clients);
    let refusal = view::Refusal {
        client: client.to_string(),
        message: refused.message.clone(),
        field: refused.field.clone(),
        pairs: pairs.to_vec(),
        fingerprint: refused.fingerprint.clone(),
        changed: refused.changed,
    };
    let (cards, stray) = view::cards(&stored, &live, Some(&refusal));
    let ctx = Ctx::from_current(current, state.deps.clock.now(), "/collector");
    let csrf = ctx
        .session
        .as_ref()
        .map(|session| session.csrf.clone())
        .unwrap_or_default();
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        layout::page(
            &ctx,
            "Collector settings",
            Some(Nav::Collector),
            view::body(&cards, &csrf, stray.as_deref()),
        ),
    )
        .into_response()
}
