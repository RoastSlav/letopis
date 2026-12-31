//! The item edit page: `GET /items/{id}/edit` and `POST
//! /items/{id}/edit` (preview and save). The POST serves both buttons and
//! carries the route-level 256 KiB body limit the user's body needs (the
//! global limit is 16 KiB); over the limit the answer is 413 and nothing is
//! written. The order every POST here follows: Origin (the layer) →
//! session (the middleware) → CSRF → id and item (404) → removed (404 page) →
//! sensitive with the toggle off (403 page) → field parsing (400/422) →
//! [`edit_item`]. Sensitivity is not a field of this form: it has its own small
//! form below the page and its own `POST /items/{id}/sensitivity` behind a
//! fresh step-up ([`sensitivity`]). No item text ever reaches the
//! `<title>`, the logs or a flash: the title is the fixed "Edit item" and the
//! handlers log only ids.

use std::str::FromStr;

use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::extract::Extension;
use axum::extract::Form;
use axum::extract::Path;
use axum::extract::State;
use axum::extract::rejection::FormRejection;
use axum::handler::Handler;
use axum::http::StatusCode;
use axum::http::header::LOCATION;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use jiff::Timestamp;
use letopis_core::change::AppliedRun;
use letopis_core::ids::ItemId;
use letopis_core::item::{Item, ItemStatus, Sensitivity};
use letopis_engine::error::EngineError;
use letopis_engine::item_edit::{EditOutcome, ItemEdit, edit_item};
use maud::html;
use serde::Deserialize;

use crate::csrf;
use crate::flash::{self, FlashKind};
use crate::labels;
use crate::layout::{self, Ctx, Nav};
use crate::login::form_or_400;
use crate::markdown;
use crate::message::{Kind, Message};
use crate::pages::edit::form::{
    EditForm, Fields, FormRender, form_view, parse_fields, preview_view,
};
use crate::pages::edit::view::{
    ConflictAction, conflict_page, conflict_reply, refused_page, removed_page, sensitive_page,
};
use crate::pages::internal_error;
use crate::pages::item;
use crate::pages::sens;
use crate::session_mw::Current;
use crate::state::WebState;
use crate::undo::UndoId;

mod form;
mod sensitivity;
mod view;

/// The route-level body limit of the edit POST: 256 KiB, which covers the
/// percent-encoding of the engine's 20 000-character body (`é` is 6 bytes, a
/// newline 3). Over it: 413, nothing written.
const EDIT_BODY_LIMIT: usize = 256 * 1024;

/// The one-press status form: the target status's raw name, the item's
/// `updated_at` as `base` and the session's CSRF token.
#[derive(Deserialize)]
pub struct StatusForm {
    /// The target status; anything the kind does not have is refused with 422.
    pub status: String,
    /// The item's `updated_at` when the page was rendered; a bad one is 400.
    pub base: Option<String>,
    /// The session's CSRF token; missing or different is a 403.
    pub csrf: Option<String>,
}

/// The edit page's routes: GET and POST of the editor, the saved address (a
/// redirect to the item) and the status press, the item
/// page's one-press buttons. The POST carries the route-level body limit the
/// owner's body needs.
pub fn routes() -> Router<WebState> {
    Router::new()
        .route(
            "/items/{id}/edit",
            get(edit_get).post(edit_post.layer(DefaultBodyLimit::max(EDIT_BODY_LIMIT))),
        )
        .route("/items/{id}/edit/saved", get(saved_get))
        .route("/items/{id}/status", post(status_post))
        .merge(sensitivity::routes())
}

/// `GET /items/{id}/edit`: the form with the item's current values and the
/// item's `updated_at` as its hidden `base`. Unknown or malformed id: the
/// plain 404; removed: the 404 page; sensitive with the toggle off: the 403
/// page; a store failure: the plain 500.
pub async fn edit_get(
    State(state): State<WebState>,
    Extension(current): Extension<Current>,
    Path(raw): Path<String>,
) -> Response {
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
    let base = item.updated_at.to_string();
    let fields = Fields::from_item(&item);
    let render = FormRender {
        id,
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
    edit_page(&ctx, &render, item.sensitivity, None, StatusCode::OK)
}

/// `POST /items/{id}/edit`: the check order above, then the parse and the
/// dispatch. `do=preview` renders the body below the form and writes nothing;
/// `do=save` calls [`edit_item`]: saved is a 303 back to the item with the
/// "Saved." flash and its undo, unchanged a 200 with the note,
/// a conflict the 409 page, invalid input a 422 with the errors at their
/// fields and the text kept in the form, any other engine refusal the one
/// message above the form, any other error the plain 500. A form carrying the
/// conflict marker keeps the comparison against the
/// item as loaded now, "Save mine anyway", the marker and the stored `base`
/// on its preview and its parse refusal alike.
pub async fn edit_post(
    State(state): State<WebState>,
    Extension(current): Extension<Current>,
    Path(raw): Path<String>,
    form: Result<Form<EditForm>, FormRejection>,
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
    let base_text = form.base.clone().unwrap_or_default();
    let base = match Timestamp::from_str(&base_text) {
        Ok(base) => base,
        Err(_) => return bad_request(),
    };
    let fields = Fields::from_form(&form);
    // the form came from a 409 — a preview or a parse
    // refusal then keeps the comparison, the "Save mine anyway" button, the
    // marker and the stored `base`, against the item as loaded now.
    let conflicted = form.conflict.as_deref() == Some("1");
    let mut render = FormRender {
        id,
        kind: item.kind,
        fields: &fields,
        base: &base_text,
        note: None,
        field_errors: &[],
        guard: "clean",
        save_label: "Save",
        conflict: false,
        preview: None,
    };
    let parsed = match parse_fields(&fields, item.kind, &item.body) {
        Ok(parsed) => parsed,
        Err(errors) => {
            if conflicted {
                return conflict_reply(
                    &ctx,
                    &item,
                    &fields,
                    None,
                    ConflictAction::Refused {
                        field_errors: &errors,
                        notice: None,
                        base: &base_text,
                    },
                );
            }
            render.field_errors = &errors;
            render.guard = "dirty";
            return form_response(
                &ctx,
                &render,
                item.sensitivity,
                None,
                StatusCode::UNPROCESSABLE_ENTITY,
            );
        }
    };
    if form.r#do.as_deref() != Some("save") {
        if conflicted {
            return conflict_reply(
                &ctx,
                &item,
                &fields,
                Some(&parsed),
                ConflictAction::Preview {
                    preview: markdown::render(&fields.body),
                },
            );
        }
        render.preview = Some(markdown::render(&fields.body));
        render.guard = "dirty";
        return form_response(&ctx, &render, item.sensitivity, None, StatusCode::OK);
    }
    let edit = ItemEdit {
        title: Some(fields.title.clone()),
        body: Some(fields.body.clone()),
        status: Some(parsed.status),
        due: Some(parsed.due),
        due_time: Some(parsed.due_time),
        waiting_on: Some(Some(fields.waiting_on.clone())),
        url: Some(Some(fields.url.clone())),
        price: Some(Some(fields.price.clone())),
        topics: Some(parsed.topics.clone()),
        ..ItemEdit::default()
    };
    match edit_item(&state.deps, id, base, edit).await {
        Ok(EditOutcome::Saved { run, .. }) => flash::redirect_undo(
            &format!("/items/{id}"),
            FlashKind::Ok,
            "Saved.",
            undo_for(&run),
        ),
        Ok(EditOutcome::Unchanged) => {
            render.note = Some("Nothing changed.");
            form_response(&ctx, &render, item.sensitivity, None, StatusCode::OK)
        }
        Ok(EditOutcome::Conflict(stored)) => {
            // the item became sensitive between the
            // route's read and the engine's — the stored text stays hidden,
            // behind the 409 the conflict keeps.
            if !sens::shown(&current, stored.sensitivity) {
                return sensitive_page(&ctx, StatusCode::CONFLICT);
            }
            conflict_page(&ctx, id, item.kind, &fields, &parsed, &stored)
        }
        Err(EngineError::Invalid(text)) => {
            // the engine's refusal on a conflict form
            // goes through the conflict reply — the message on top, the
            // comparison, the marker and the posted base.
            if conflicted {
                return conflict_reply(
                    &ctx,
                    &item,
                    &fields,
                    Some(&parsed),
                    ConflictAction::Refused {
                        field_errors: &[],
                        notice: Some(text.as_str()),
                        base: &base_text,
                    },
                );
            }
            render.guard = "dirty";
            form_response(
                &ctx,
                &render,
                item.sensitivity,
                Some(text.as_str()),
                StatusCode::UNPROCESSABLE_ENTITY,
            )
        }
        Err(error) => internal_error("item edit", &error),
    }
}

/// `POST /items/{id}/status`: one press on the item page's status buttons. The check order as the edit POST: CSRF, id (404), removed (404
/// page), sensitive with the toggle off (403 page), the base parse (400), then
/// the status itself — `removed`, any status the kind does not have and a
/// repeating item's status are refused with 422, before [`edit_item`] is ever
/// called; finishing a repeating item would end its repetition for good, which
/// one press must not do, so its status changes only in the edit form. Then the
/// write with only `status` set: saved is a 303 back to the item with the flash
/// and the undo, unchanged a 303 back to the item, a conflict the item page at
/// 409 with the error message and nothing written, an engine refusal the 422
/// page, any other error the plain 500.
pub async fn status_post(
    State(state): State<WebState>,
    Extension(current): Extension<Current>,
    Path(raw): Path<String>,
    form: Result<Form<StatusForm>, FormRejection>,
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
    let base = match Timestamp::from_str(form.base.as_deref().unwrap_or("")) {
        Ok(base) => base,
        Err(_) => return bad_request(),
    };
    let status = match ItemStatus::parse(&form.status) {
        Ok(status) => status,
        Err(_) => return refused_page(&ctx, "That status is not one for this item."),
    };
    if status == ItemStatus::Removed || !item.kind.statuses().contains(&status) {
        return refused_page(&ctx, "That status is not one for this item.");
    }
    if item.repeat.is_some() {
        return refused_page(&ctx, "A repeating item's status changes in its edit form.");
    }
    let edit = ItemEdit {
        status: Some(status),
        ..ItemEdit::default()
    };
    match edit_item(&state.deps, id, base, edit).await {
        Ok(EditOutcome::Saved { run, .. }) => flash::redirect_undo(
            &format!("/items/{id}"),
            FlashKind::Ok,
            labels::status_result(status),
            undo_for(&run),
        ),
        Ok(EditOutcome::Unchanged) => {
            (StatusCode::SEE_OTHER, [(LOCATION, format!("/items/{id}"))]).into_response()
        }
        Ok(EditOutcome::Conflict(_)) => {
            let notice =
                Message::new(Kind::Error, html! { "This changed in the meantime." }).render();
            item::show(&state, &current, id, Some(notice), StatusCode::CONFLICT).await
        }
        Err(EngineError::Invalid(text)) => refused_page(&ctx, &text),
        Err(error) => internal_error("item status", &error),
    }
}

/// The undo a status press offers: the run's one
/// change, with the run beside it so the undo route can check it — unless the
/// run holds any other count, and then the run's own form.
fn undo_for(run: &AppliedRun) -> Option<UndoId> {
    match run.changes.as_slice() {
        [only] => only.change.map(|change| UndoId::Change {
            change,
            run: run.run,
        }),
        _ => Some(UndoId::Run(run.run)),
    }
}

/// `GET /items/{id}/edit/saved`: the saved page is gone — the
/// address redirects to the item, where the save's "Saved." flash and its Undo
/// land. The `run` is not read any more; a malformed item id is the plain 404.
pub async fn saved_get(Path(raw): Path<String>) -> Response {
    let id = match ItemId::from_str(&raw) {
        Ok(id) => id,
        Err(_) => return not_found(),
    };
    (StatusCode::SEE_OTHER, [(LOCATION, format!("/items/{id}"))]).into_response()
}

/// The item, or the response for its absence or the store's failure.
async fn load(state: &WebState, id: ItemId) -> Result<Item, Response> {
    match state.deps.store.item(id).await {
        Ok(Some(item)) => Ok(item),
        Ok(None) => Err(not_found()),
        Err(error) => Err(internal_error("item edit", &error)),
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

/// The form page at `status`: the note, the `notice` error line (an engine
/// refusal that is not a field's), the form with its values and `base`, the
/// sensitivity part below it and the preview below that.
fn form_response(
    ctx: &Ctx,
    render: &FormRender<'_>,
    level: Sensitivity,
    notice: Option<&str>,
    status: StatusCode,
) -> Response {
    edit_page(ctx, render, level, notice, status)
}

/// The whole edit page: the notice above the main form, the form itself with
/// its field errors, the sensitivity part below it and the preview below that.
/// `level` is the item's stored sensitivity, which the part selects.
pub(crate) fn edit_page(
    ctx: &Ctx,
    render: &FormRender<'_>,
    level: Sensitivity,
    notice: Option<&str>,
    status: StatusCode,
) -> Response {
    let csrf = ctx.session.as_ref().map(|s| s.csrf.as_str()).unwrap_or("");
    let body = html! {
        h1 { "Edit item" }
        @if let Some(notice) = notice {
            (Message::new(Kind::Error, html! { (notice) }).render())
        }
        (form_view(render, csrf))
        (sensitivity::form_view(render.id, level, render.base, csrf))
        (preview_view(&render.preview))
    };
    (
        status,
        layout::page(ctx, "Edit item", Some(Nav::Items), body),
    )
        .into_response()
}

/// The plain 404: an id that is not an `ItemId` or names no item.
pub(crate) fn not_found() -> Response {
    (StatusCode::NOT_FOUND, "Not found.").into_response()
}

/// The plain 400: a `base` that is not a timestamp.
pub(crate) fn bad_request() -> Response {
    (StatusCode::BAD_REQUEST, "Bad request.").into_response()
}
