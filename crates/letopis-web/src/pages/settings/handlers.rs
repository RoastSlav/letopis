//! The settings write handlers: `POST /settings/set` — one value at
//! a time through the same checked code path as the CLI — and
//! `POST /settings/unset`, which removes a stored key. The typed text goes to
//! the port per the hidden `kind`: `string` as a TOML string literal (so `123`
//! stays the string `"123"`), `bool` as `true`/`false` only, `number` as the text
//! when it is an `i64` or a finite `f64`, `array` as the text when it starts
//! with `[` and ends with `]`; an unknown kind is 400, and a path that fails
//! [`valid_path`] (a padded or empty segment, a control character) is 400 too.
//! A path shaped
//! `plugins.<name>.enabled` (exactly three segments) is refused with the flash
//! "Enable and disable plugins on the Plugins page." and no port call — a fast
//! early refusal; the hub's web entry points are the authority (they compare
//! every plugin's effective `enabled` before vs after). Every
//! accepted request answers `303` to
//! the section page with a flash: the port's text, escaped, never altered, or the
//! generic "Could not reach the settings store." for a port failure. A `Done`
//! carries its change log row's id: the flash cookie's undo part,
//! posted to `/settings/undo` from the message's Undo button. Handlers log
//! the path and the outcome kind only, never the value.

use axum::Router;
use axum::extract::Extension;
use axum::extract::Form;
use axum::extract::State;
use axum::extract::rejection::FormRejection;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use letopis_core::admin::{AdminReply, SectionView};
use serde::Deserialize;

use crate::csrf;
use crate::flash::{self, FlashKind};
use crate::layout::{self, Nav};
use crate::login::form_or_400;
use crate::pages::internal_error;
use crate::pages::settings::section_body;
use crate::percent;
use crate::session_mw::Current;
use crate::state::WebState;
use crate::undo::UndoId;
use letopis_core::ids::ChangeId;

/// The fixed sentence a key with bad characters comes back with: the pattern's own rule in words, never the typed text.
const BAD_KEY: &str = "Letters, digits, - and _ only, in dotted parts.";

/// The settings write routes. They live in `protected` like every route that
/// touches the user's data.
pub fn routes() -> Router<WebState> {
    Router::new()
        .route("/settings/set", post(set_value))
        .route("/settings/unset", post(unset_value))
}

/// The set form body: the CSRF token, the entry's hidden `path` and `kind`, and
/// the typed text. The add-key form sends `kind=new` with a
/// hidden `section` and a `key` instead of a `path`; unknown fields are ignored.
#[derive(Deserialize)]
pub struct SetForm {
    /// The submitted CSRF token; missing or different is a 403 from
    /// [`csrf::check`], not a 400 from the form.
    pub csrf: Option<String>,
    /// The dotted path of the entry being edited; required unless `kind=new`.
    pub path: Option<String>,
    /// The entry's kind (`string`, `bool`, `number`, `array`), or `new` for the
    /// add-key form; anything else is 400.
    pub kind: Option<String>,
    /// The typed text, read per the kind; for `new`, raw, read like the command
    /// line reads it.
    pub value: Option<String>,
    /// The add form's section; must be one of the port's.
    pub section: Option<String>,
    /// The add form's relative dotted key inside that section.
    pub key: Option<String>,
}

/// `POST /settings/set`: CSRF first, then the path shape ([`valid_path`] — a
/// padded, empty-segment or control-character path never reaches the port), then
/// the plugin-enable rule, then the kind check and the per-kind read of the text,
/// then the port. `303`
/// back to `/settings/{section}` (the path's first segment, percent-encoded)
/// with the result as a flash. `kind=new` is the add-key form: see [`add_key`].
pub async fn set_value(
    State(state): State<WebState>,
    Extension(current): Extension<Current>,
    form: Result<Form<SetForm>, FormRejection>,
) -> Response {
    let form = match form_or_400(form) {
        Ok(form) => form,
        Err(response) => return response,
    };
    if let Err(response) = csrf::check(&current, form.csrf.as_deref().unwrap_or("")) {
        return response;
    }
    if form.kind.as_deref() == Some("new") {
        return add_key(state, &current, &form).await;
    }
    let path = form.path.as_deref().filter(|path| valid_path(path));
    let Some(path) = path else {
        return bad_request();
    };
    if is_plugin_enabled_path(path) {
        return plugin_refused(path, "set");
    }
    let kind = form.kind.as_deref().unwrap_or("");
    let value = form.value.as_deref().unwrap_or("");
    let raw = match kind {
        "string" => toml::Value::String(value.to_string()).to_string(),
        "bool" if value == "true" || value == "false" => value.to_string(),
        "bool" => return bad_request(),
        "number" if is_number(value) => value.to_string(),
        "number" => return flash_error(path, "That is not a number."),
        "array" if is_array(value) => value.to_string(),
        "array" => {
            return flash_error(
                path,
                "That is not a TOML array; it must start with [ and end with ].",
            );
        }
        _ => return bad_request(),
    };
    call_set(&state, path, &raw).await
}

/// The add-key branch: the `section` must be
/// one of the port's (404 otherwise); every refusal — an empty key, a key with
/// bad characters, the plugin-enable rule, the port's words or a port failure —
/// comes back on the section page at 400 with the message at the key field and
/// the key kept ([`add_refused`]), never a flash carrying a typed value; only
/// `Done` answers `303` with the flash. The handler sends `"<section>.<key>"`
/// and the raw text, and logs the path and the outcome kind only, never the
/// value.
async fn add_key(state: WebState, current: &Current, form: &SetForm) -> Response {
    let key = form.key.as_deref().unwrap_or("");
    let section = form.section.as_deref().unwrap_or("");
    let sections = match state.admin.sections().await {
        Ok(sections) => sections,
        Err(error) => return internal_error("settings add", &error),
    };
    let Some(found) = sections.iter().find(|entry| entry.name == section) else {
        return not_found();
    };
    if key.trim().is_empty() {
        tracing::debug!(outcome = "refused", "web: settings add");
        return add_refused(state, current, found, form, "Type a key first.");
    }
    if !valid_key(key) {
        tracing::debug!(outcome = "refused", "web: settings add");
        return add_refused(state, current, found, form, BAD_KEY);
    }
    let path = format!("{section}.{key}");
    if is_plugin_enabled_path(&path) {
        tracing::debug!(outcome = "refused", "web: settings add");
        return add_refused(
            state,
            current,
            found,
            form,
            "Enable and disable plugins on the Plugins page.",
        );
    }
    let raw = form.value.as_deref().unwrap_or("");
    match state.admin.set_setting(&path, raw).await {
        Ok(AdminReply::Done(done)) => {
            tracing::debug!(path = %logged_path(&path), outcome = "done", "web: settings add");
            flash::redirect_undo(
                &section_url(section),
                FlashKind::Ok,
                &done.text,
                done.change.map(|id| UndoId::Setting(ChangeId(id))),
            )
        }
        Ok(AdminReply::Refused(text)) => {
            tracing::debug!(path = %logged_path(&path), outcome = "refused", "web: settings add");
            add_refused(state, current, found, form, &text)
        }
        Err(error) => {
            tracing::warn!(path = %logged_path(&path), error = %error, "web: settings add failed");
            add_refused(
                state,
                current,
                found,
                form,
                "Could not reach the settings store.",
            )
        }
    }
}

/// The refusal's page: the section page at 400 with the
/// message at the key field and the key kept — the typed value never comes
/// back, and no flash cookie carries anything.
fn add_refused(
    state: WebState,
    current: &Current,
    found: &SectionView,
    form: &SetForm,
    message: &str,
) -> Response {
    let key = form.key.as_deref().unwrap_or("");
    let ctx = layout::Ctx::from_current(current, state.deps.clock.now(), &section_url(&found.name));
    let csrf = ctx
        .session
        .as_ref()
        .map(|session| session.csrf.clone())
        .unwrap_or_default();
    let body = section_body(found, &csrf, Some((message, key)));
    (
        StatusCode::BAD_REQUEST,
        layout::page(&ctx, "Settings", Some(Nav::Settings), body),
    )
        .into_response()
}

/// The port call every accepted set answers: the port's words as the flash —
/// `Done` ok, `Refused` error — or the generic sentence for a failure; `303` to
/// the section page, percent-encoded. A `Done` carries its change log row's id: the flash cookie's undo part, posted to `/settings/undo`
/// from the message's Undo button. The log carries the path and the outcome
/// kind only, never the value.
async fn call_set(state: &WebState, path: &str, raw: &str) -> Response {
    let section = section_url(section_of(path));
    match state.admin.set_setting(path, raw).await {
        Ok(AdminReply::Done(done)) => {
            tracing::debug!(path = %logged_path(path), outcome = "done", "web: settings set");
            flash::redirect_undo(
                &section,
                FlashKind::Ok,
                &done.text,
                done.change.map(|id| UndoId::Setting(ChangeId(id))),
            )
        }
        Ok(AdminReply::Refused(text)) => {
            tracing::debug!(path = %logged_path(path), outcome = "refused", "web: settings set");
            flash::redirect(&section, FlashKind::Error, &text)
        }
        Err(error) => {
            tracing::warn!(path = %logged_path(path), error = %error, "web: settings set failed");
            flash::redirect(
                &section,
                FlashKind::Error,
                "Could not reach the settings store.",
            )
        }
    }
}

/// The unset form body: the CSRF token and the path of the stored key.
#[derive(Deserialize)]
pub struct UnsetForm {
    /// The submitted CSRF token; missing or different is a 403 from
    /// [`csrf::check`], not a 400 from the form.
    pub csrf: Option<String>,
    /// The dotted path of the key to remove; required.
    pub path: Option<String>,
}

/// `POST /settings/unset`: CSRF first, then the path shape ([`valid_path`]), then
/// the plugin-enable rule, then the port. `303` back to
/// `/settings/{section}` (the path's first segment, percent-encoded) with the
/// result as a flash. A key that exists only in the file answers `Done` with the
/// port's note — an ordinary reply, not an error.
pub async fn unset_value(
    State(state): State<WebState>,
    Extension(current): Extension<Current>,
    form: Result<Form<UnsetForm>, FormRejection>,
) -> Response {
    let form = match form_or_400(form) {
        Ok(form) => form,
        Err(response) => return response,
    };
    if let Err(response) = csrf::check(&current, form.csrf.as_deref().unwrap_or("")) {
        return response;
    }
    let Some(path) = form.path.as_deref().filter(|path| valid_path(path)) else {
        return bad_request();
    };
    if is_plugin_enabled_path(path) {
        return plugin_refused(path, "unset");
    }
    let section = section_url(section_of(path));
    match state.admin.unset_setting(path).await {
        Ok(AdminReply::Done(done)) => {
            tracing::debug!(path = %logged_path(path), outcome = "done", "web: settings unset");
            flash::redirect_undo(
                &section,
                FlashKind::Ok,
                &done.text,
                done.change.map(|id| UndoId::Setting(ChangeId(id))),
            )
        }
        Ok(AdminReply::Refused(text)) => {
            tracing::debug!(path = %logged_path(path), outcome = "refused", "web: settings unset");
            flash::redirect(&section, FlashKind::Error, &text)
        }
        Err(error) => {
            tracing::warn!(path = %logged_path(path), error = %error, "web: settings unset failed");
            flash::redirect(
                &section,
                FlashKind::Error,
                "Could not reach the settings store.",
            )
        }
    }
}

/// Whether `path` is exactly three segments, the first `plugins` and the last
/// `enabled`: the plugin page owns enabling and disabling, not this form (the
/// shape check, no word list).
fn is_plugin_enabled_path(path: &str) -> bool {
    let segments: Vec<&str> = path.split('.').collect();
    segments.len() == 3 && segments[0] == "plugins" && segments[2] == "enabled"
}

/// The flash refusal for a plugin-enable path: `303` back to the plugins section,
/// no port call.
fn plugin_refused(path: &str, action: &str) -> Response {
    tracing::debug!(path = %logged_path(path), outcome = "refused", "web: settings {action}");
    flash::redirect(
        &section_url(section_of(path)),
        FlashKind::Error,
        "Enable and disable plugins on the Plugins page.",
    )
}

/// The flash error for a text the kind refuses: `303` back to the section, no
/// port call.
fn flash_error(path: &str, text: &str) -> Response {
    tracing::debug!(path = %logged_path(path), outcome = "refused", "web: settings set");
    flash::redirect(&section_url(section_of(path)), FlashKind::Error, text)
}

/// The path for a log line: a path the add form would
/// accept ([`valid_key`]) is logged as it is; any other — an odd key
/// [`valid_path`] lets through — is the fixed text `<other key>`, so owner text
/// never reaches a log line.
fn logged_path(path: &str) -> &str {
    if valid_key(path) { path } else { "<other key>" }
}

/// The plain 400: a bad kind, a bad bool, a missing or malformed path (the
/// whole posted path must match [`valid_path`]). The form text is never echoed.
fn bad_request() -> Response {
    (StatusCode::BAD_REQUEST, "Bad request").into_response()
}

/// The section a path lives in: its first segment.
fn section_of(path: &str) -> &str {
    path.split('.').next().unwrap_or(path)
}

/// The section page's address, percent-encoded ([`percent::encode`]).
fn section_url(section: &str) -> String {
    format!("/settings/{}", percent::encode(section))
}

/// Whether the text is an `i64` or a finite `f64`.
fn is_number(text: &str) -> bool {
    text.parse::<i64>().is_ok() || text.parse::<f64>().is_ok_and(|n| n.is_finite())
}

/// Whether the text is shaped like a TOML array: starts with `[`, ends with `]`.
fn is_array(text: &str) -> bool {
    text.starts_with('[') && text.ends_with(']')
}

/// Whether `path` is `[A-Za-z0-9_-]+(\.[A-Za-z0-9_-]+)*`: one or more segments
/// of letters, digits, `_` and `-`, joined by single dots — no empty or padded
/// segment, no other character (the structural check, no word list). Run over
/// the whole posted path and over the add form's `key`.
fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && key.split('.').all(|segment| {
            !segment.is_empty()
                && segment
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        })
}

/// Whether `path` is a dotted path the edit and unset forms accept:
/// every segment non-empty, unpadded (`segment == segment.trim()`, so a
/// no-break space at an edge is cut and refused) and free of control characters
/// (`char::is_control`). Any other character is allowed — a space inside, `:`,
/// `@` or a non-Latin letter (the structural check, no word list). The add form
/// keeps the strict [`valid_key`].
fn valid_path(path: &str) -> bool {
    !path.is_empty()
        && path.split('.').all(|segment| {
            !segment.is_empty()
                && segment == segment.trim()
                && !segment.chars().any(char::is_control)
        })
}

/// The plain 404: the add form's section is not one of the port's sections.
fn not_found() -> Response {
    (StatusCode::NOT_FOUND, "Not found.").into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The log keeps a plain path as it is and replaces any
    /// other — Cyrillic, a space, U+2028, a bidi override — with `<other key>`.
    #[test]
    fn the_logged_path_keeps_plain_paths_and_replaces_odd_ones() {
        assert_eq!(logged_path("general.time_zone"), "general.time_zone");
        assert_eq!(logged_path("general.name-x_1"), "general.name-x_1");
        assert_eq!(logged_path("general.ключ"), "<other key>");
        assert_eq!(logged_path("general.my key"), "<other key>");
        assert_eq!(logged_path("general.\u{2028}x"), "<other key>");
        assert_eq!(logged_path("general.a\u{202e}b"), "<other key>");
    }
}
