//! The sensitivity change: `POST /items/{id}/sensitivity` and the
//! small form it lives behind on the edit page. Sensitivity is the one field
//! the user moves behind a fresh authenticator code, and the one change that
//! cannot be undone by taking text back: raising it does not recall copies
//! already exported or embedded. The order every POST here follows: Origin
//! (the layer) → session (the middleware) → CSRF → id and item (404) →
//! removed (404 page) → sensitive with the toggle off (403 page) → `level`
//! and `base` (400) → the fresh step-up (`303` to `/stepup?next=<edit>`) →
//! [`edit_item`]. No item text reaches the `<title>`, the logs or a flash.

use std::str::FromStr;

use axum::Router;
use axum::extract::Extension;
use axum::extract::Form;
use axum::extract::Path;
use axum::extract::State;
use axum::extract::rejection::FormRejection;
use axum::http::StatusCode;
use axum::http::header::LOCATION;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use jiff::Timestamp;
use letopis_core::ids::ItemId;
use letopis_core::item::{Item, ItemStatus, Sensitivity};
use letopis_engine::error::EngineError;
use letopis_engine::item_edit::{EditOutcome, ItemEdit, edit_item};
use maud::{Markup, html};
use serde::Deserialize;

use crate::csrf;
use crate::flash::{self, FlashKind};
use crate::layout::Ctx;
use crate::login::form_or_400;
use crate::pages::edit::bad_request;
use crate::pages::edit::edit_page;
use crate::pages::edit::form::{Fields, FormRender};
use crate::pages::edit::not_found;
use crate::pages::edit::view::{removed_page, sensitive_page};
use crate::pages::internal_error;
use crate::pages::sens;
use crate::session_mw::Current;
use crate::state::WebState;
use crate::stepup::{stepped_up, stepup_redirect};
use crate::undo::UndoId;

/// The route: the sensitivity POST, which lives in `protected` like every route
/// that touches the user's data.
pub fn routes() -> Router<WebState> {
    Router::new().route("/items/{id}/sensitivity", post(post_sensitivity))
}

/// The posted form: the chosen level, the item's `updated_at` the editor
/// opened with and the CSRF token. Every field is optional text, so a missing
/// one is a 400 of its own, never a form rejection.
#[derive(Deserialize)]
pub struct SensitivityForm {
    /// The chosen level: `normal` or `sensitive`.
    pub level: Option<String>,
    /// The item's `updated_at` the editor opened with, RFC 3339.
    pub base: Option<String>,
    /// The session's CSRF token.
    pub csrf: Option<String>,
}

/// The two levels the select offers, in the enum's order.
const LEVELS: [Sensitivity; 2] = [Sensitivity::Normal, Sensitivity::Sensitive];

/// The note under the form, settled wording: what raising the level cannot do.
const NOTE: &str = "Raising sensitivity does not recall copies already embedded or exported to the vault. A fresh authenticator code is needed.";

/// The level's form value, from an exhaustive match over the enum — a third
/// level breaks the build here and in [`parse_level`].
fn level_text(level: Sensitivity) -> &'static str {
    match level {
        Sensitivity::Normal => "normal",
        Sensitivity::Sensitive => "sensitive",
    }
}

/// The posted level: one of the two, anything else `None` (a 400).
fn parse_level(text: &str) -> Option<Sensitivity> {
    match text {
        "normal" => Some(Sensitivity::Normal),
        "sensitive" => Some(Sensitivity::Sensitive),
        _ => None,
    }
}

/// The "Who may see this" part below the main form: the level select with the
/// item's current level selected, the hidden `base` and `csrf`, the button and
/// the note — closed like the item page's closed parts, a real heading in the
/// summary. Labels sit above their controls like the main form's. The part
/// holds only the stored level, so its form is marked `data-guard="clean"`: the leave guard asks only when the user changes
/// the level from here.
#[must_use]
pub fn form_view(id: ItemId, level: Sensitivity, base: &str, csrf: &str) -> Markup {
    html! {
        details class="system" {
            summary {
                h2 { "Who may see this" }
            }
            form method="post" action=(format!("/items/{id}/sensitivity")) data-guard="clean" {
                label {
                    "Level"
                    select name="level" {
                        @for candidate in LEVELS {
                            @if candidate == level {
                                option value=(level_text(candidate)) selected { (level_text(candidate)) }
                            } @else {
                                option value=(level_text(candidate)) { (level_text(candidate)) }
                            }
                        }
                    }
                }
                input type="hidden" name="base" value=(base);
                input type="hidden" name="csrf" value=(csrf);
                div class="edit-actions" {
                    button type="submit" class="btn btn-secondary" { "Change sensitivity" }
                }
                p class="page-line" { (NOTE) }
            }
        }
    }
}

/// `POST /items/{id}/sensitivity`: the order above, then [`edit_item`] with
/// only `sensitivity` set. Saved is a `303` back to the item with the "Saved."
/// flash and the run's undo — never the change's own route,
/// whose undo needs no fresh code and would lower a level without one;
/// unchanged a `303` back to the edit page, a conflict the 409 page (fresh
/// stored values), invalid input the 422 page with the one message above the
/// form, any other error the plain 500.
pub async fn post_sensitivity(
    State(state): State<WebState>,
    Extension(current): Extension<Current>,
    Path(raw): Path<String>,
    form: Result<Form<SensitivityForm>, FormRejection>,
) -> Response {
    let form = match form_or_400(form) {
        Ok(form) => form,
        Err(response) => return response,
    };
    if let Err(response) = csrf::check(&current, form.csrf.as_deref().unwrap_or("")) {
        return response;
    }
    let id = match ItemId::from_str(&raw) {
        Ok(id) => id,
        Err(_) => return not_found(),
    };
    let item = match load(&state, id).await {
        Ok(item) => item,
        Err(response) => return response,
    };
    let ctx = ctx(&current, &state, id);
    if item.status == ItemStatus::Removed {
        return removed_page(&ctx);
    }
    if !sens::shown(&current, item.sensitivity) {
        return sensitive_page(&ctx, StatusCode::FORBIDDEN);
    }
    let level = match form.level.as_deref().and_then(parse_level) {
        Some(level) => level,
        None => return bad_request(),
    };
    let base = match Timestamp::from_str(form.base.as_deref().unwrap_or("")) {
        Ok(base) => base,
        Err(_) => return bad_request(),
    };
    if !stepped_up(&current, state.deps.clock.now()) {
        return stepup_redirect(&format!("/items/{id}/edit"));
    }
    match edit_item(
        &state.deps,
        id,
        base,
        ItemEdit {
            sensitivity: Some(level),
            ..ItemEdit::default()
        },
    )
    .await
    {
        Ok(EditOutcome::Saved { run, .. }) => flash::redirect_undo(
            &format!("/items/{id}"),
            FlashKind::Ok,
            "Saved.",
            Some(UndoId::Run(run.run)),
        ),
        Ok(EditOutcome::Unchanged) => redirect(&format!("/items/{id}/edit")),
        Ok(EditOutcome::Conflict(stored)) => {
            // the item became sensitive between the
            // route's read and the engine's — the stored text stays hidden,
            // behind the 409 the conflict keeps.
            if !sens::shown(&current, stored.sensitivity) {
                return sensitive_page(&ctx, StatusCode::CONFLICT);
            }
            page(
                &ctx,
                &stored,
                Some("This item changed after you opened it. Nothing was changed."),
                StatusCode::CONFLICT,
            )
        }
        Err(EngineError::Invalid(text)) => page(
            &ctx,
            &item,
            Some(text.as_str()),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        Err(error) => internal_error("item sensitivity", &error),
    }
}

/// The item, or the response for its absence or the store's failure.
async fn load(state: &WebState, id: ItemId) -> Result<Item, Response> {
    match state.deps.store.item(id).await {
        Ok(Some(item)) => Ok(item),
        Ok(None) => Err(not_found()),
        Err(error) => Err(internal_error("item sensitivity", &error)),
    }
}

/// The context of the page at the editor's address.
fn ctx(current: &Current, state: &WebState, id: ItemId) -> Ctx {
    Ctx::from_current(
        current,
        state.deps.clock.now(),
        &format!("/items/{id}/edit"),
    )
}

/// The edit page at `status`: `item`'s current values in the form, the `notice`
/// error line above it (an engine refusal that is not a field's) and the
/// sensitivity part below it with the stored level selected. The form holds
/// only the stored values, so its guard is `clean` —
/// the script asks only when the user changes a field from here.
fn page(ctx: &Ctx, item: &Item, notice: Option<&str>, status: StatusCode) -> Response {
    let fields = Fields::from_item(item);
    let base = item.updated_at.to_string();
    let render = FormRender {
        id: item.id,
        kind: item.kind,
        fields: &fields,
        base: &base,
        note: None,
        field_errors: &[],
        guard: "clean",
        save_label: "Save",
        conflict: false,
        preview: None,
    };
    edit_page(ctx, &render, item.sensitivity, notice, status)
}

/// The `303` to `location`.
fn redirect(location: &str) -> Response {
    (StatusCode::SEE_OTHER, [(LOCATION, location.to_string())]).into_response()
}
