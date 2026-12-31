//! The plugin actions' routes: `GET /plugins/{name}/review`
//! — the review page the user reads before approving a plugin: what it does,
//! what it may see, whom it talks to, which secrets it gets, what it runs by
//! itself, its tools and commands, then "The program" (path, command, digest)
//! in a `<details>` that stands open when the program changed — and, added
//! with the actions themselves, the POSTs `/plugins/approve`, `/plugins/enable`
//! and `/plugins/disable`. Every preview field is third-party manifest text:
//! maud escapes all of it, and none of it goes into the title.

use axum::Router;
use axum::extract::Extension;
use axum::extract::Form;
use axum::extract::Path;
use axum::extract::State;
use axum::extract::rejection::FormRejection;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use letopis_core::admin::{AdminReply, PluginApprovalState, PluginPreview};
use maud::{Markup, html};
use serde::Deserialize;

use crate::csrf;
use crate::errors;
use crate::flash::{self, FlashKind};
use crate::fmt;
use crate::layout::{self, Ctx, Nav};
use crate::login::form_or_400;
use crate::pages::internal_error;
use crate::session_mw::Current;
use crate::state::WebState;
use crate::stepup::{stepped_up, stepup_redirect};
use crate::undo::UndoId;
use letopis_core::ids::ChangeId;

/// The plugin actions' routes: the review page, the approve
/// POST and the enable and disable POSTs.
pub fn routes() -> Router<WebState> {
    Router::new()
        .route("/plugins/{name}/review", get(review))
        .route("/plugins/approve", post(approve))
        .route("/plugins/enable", post(enable))
        .route("/plugins/disable", post(disable))
}

/// Whether `name` is a plugin directory name: `[a-z0-9-]{1,40}` — the
/// manifest's own shape. Anything else is not a plugin: a 404 on the review
/// page, a 400 on the POSTs, never a port call. The value itself is never
/// logged; the plugins page uses it too, to offer Disable only for a name the
/// POST would accept.
pub(crate) fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 40
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// `GET /plugins/{name}/review`: the review page — every declared field in the
/// order the user reads them, then "The program" (open when the program
/// changed, or when the page cannot know), then the one approve form. A
/// malformed name is a 404; a preview the port refuses (an unknown or unusable
/// plugin) is a 404 with the port's text; a failing port is the plain 500.
pub async fn review(
    State(state): State<WebState>,
    Extension(current): Extension<Current>,
    Path(name): Path<String>,
) -> Response {
    if !valid_name(&name) {
        return not_found(&state, &current, None);
    }
    let preview = match state.admin.plugin_preview(&name).await {
        Ok(AdminReply::Done(preview)) => preview,
        Ok(AdminReply::Refused(text)) => return not_found(&state, &current, Some(&text)),
        Err(error) => return internal_error("plugin review", &error),
    };
    let open = program_opens(&state, &name).await;
    let csrf = current.view.csrf_token.clone();
    let ctx = Ctx::from_current(
        &current,
        state.deps.clock.now(),
        &format!("/plugins/{name}/review"),
    );
    let body = html! {
        h1 {
            "Review " (preview.name) " " (preview.version)
        }
        p class="intro" { "Approving may ask for a fresh authenticator code." }
        (fields(&preview))
        (program_details(&preview, open))
        (form(&preview, &csrf))
    };
    layout::page(&ctx, "Review plugin", Some(Nav::Plugins), body).into_response()
}

/// Whether "The program" stands open: open when the
/// program changed, and open when the page cannot know — a failing read or a
/// plugin the list does not hold: it shows more, not less. Closed for every
/// other state. The approval comes from [`AdminPort::plugins`] by name
/// ([`PluginPreview`] carries none); the cause of a failing read goes to the
/// log.
async fn program_opens(state: &WebState, name: &str) -> bool {
    match state.admin.plugins().await {
        Ok(plugins) => plugins
            .iter()
            .find(|plugin| plugin.name == name)
            .is_none_or(|plugin| plugin.approval == PluginApprovalState::Changed),
        Err(error) => {
            tracing::warn!(error = %error, "web: plugin review: plugins read failed");
            true
        }
    }
}

/// The declared fields in the order the user reads them: what it
/// does, what it may see, whom it talks to, which secrets it gets, what it
/// runs by itself, its tools and commands. Every list reads "none" when empty.
fn fields(preview: &PluginPreview) -> Markup {
    html! {
        dl class="fields" {
            dt { "What it does" }
            dd { (preview.description) }
            dt { "Sensitive items" }
            dd { @if preview.sensitive { "Yes" } @else { "No" } }
            dt { "Talks to" }
            dd { (list(&preview.network)) }
            dt { "Secrets" }
            dd { (list(&preview.secrets)) }
            dt { "Runs by itself" }
            dd {
                @if preview.jobs.is_empty() {
                    "none"
                } @else {
                    // One job per plain line among the plain lines: no bullet, no indent.
                    @for job in &preview.jobs {
                        div { (job.name) " " (fmt::every(job.every_minutes)) }
                    }
                }
            }
            dt { "Tools" }
            dd { (list(&preview.tools)) }
            dt { "Commands" }
            dd { (list(&preview.commands)) }
        }
    }
}

/// "The program": the path, the whole command one argument per plain
/// line, no bullets and the digest, in a `<details>` that
/// stands open when the program changed — or when the page cannot know
/// ([`program_opens`]) — approving a program is a decision about code, so the
/// changed one is the one to look at. Its own rule keeps a step of space above
/// the approve form.
fn program_details(preview: &PluginPreview, open: bool) -> Markup {
    html! {
        details class="review-program" open[open] {
            summary { "The program" }
            dl class="fields" {
                dt { "Path" }
                dd { (preview.program) }
                dt { "Command" }
                dd {
                    @if preview.command.is_empty() {
                        "none"
                    } @else {
                        // One argument per plain line, no bullets, as "Runs by itself": the spaces inside one
                        // kept by the preformatted class; an empty
                        // argument shows `(empty)`, never a blank item.
                        @for arg in &preview.command {
                            div class="pre-wrap" { (arg_text(arg)) }
                        }
                    }
                }
                dt { "Digest" }
                dd { (preview.digest) }
            }
        }
    }
}

/// One declared list as text: its names joined by `, `, or "none".
fn list(items: &[String]) -> String {
    if items.is_empty() {
        "none".to_string()
    } else {
        items.join(", ")
    }
}

/// One command argument as the review page shows it: an empty argument is
/// `(empty)`, so the user sees the hole instead of a blank item.
fn arg_text(arg: &str) -> &str {
    if arg.is_empty() { "(empty)" } else { arg }
}

/// The one approve form: the hidden `name` and the previewed `digest`, the
/// CSRF token, the confirm checkbox and the single primary button. The
/// handler never recomputes the digest — it passes the posted one through.
fn form(preview: &PluginPreview, csrf: &str) -> Markup {
    html! {
        form method="post" action="/plugins/approve" {
            input type="hidden" name="csrf" value=(csrf);
            input type="hidden" name="name" value=(preview.name);
            input type="hidden" name="digest" value=(preview.digest);
            label {
                input type="checkbox" name="confirm" value="yes";
                " I have read what this plugin declares and approve this exact program"
            }
            button type="submit" class="btn btn-primary" { "Approve this exact program" }
        }
    }
}

/// The 404 for the review page: the shared error page with the
/// port's refusal text as its sentence — escaped, never a bare "Bad request"
/// for a refusal.
fn not_found(state: &WebState, current: &Current, text: Option<&str>) -> Response {
    errors::respond(
        state,
        current,
        "/plugins",
        StatusCode::NOT_FOUND,
        text.or(Some("No plugin at this address.")),
        None,
    )
}

/// The approve form body: the CSRF token, the hidden `name` and
/// `digest` of the review page and the confirm checkbox.
#[derive(Deserialize)]
pub struct ApproveForm {
    /// The submitted CSRF token; missing or different is a 403 from
    /// [`csrf::check`], not a 400 from the form.
    pub csrf: Option<String>,
    /// The plugin's name, as the review page carried it; not the
    /// `[a-z0-9-]{1,40}` shape is a 400.
    pub name: Option<String>,
    /// The digest the user reviewed; not 64 lowercase hex characters is a
    /// 400. The handler passes it to the port untouched — it never
    /// recomputes one.
    pub digest: Option<String>,
    /// The confirm checkbox: `"yes"` when ticked; anything else is the
    /// "Tick the box to confirm" flash error and no port call.
    pub confirm: Option<String>,
}

/// `POST /plugins/approve`: CSRF first, then the name's shape — before the
/// name goes into any redirect, so a malformed name is a 400 even with a
/// stale step-up — then the fresh step-up (a
/// stale one is the `303` to the review page, no port call), then the confirm
/// checkbox, then the digest's shape, then
/// [`AdminPort::plugin_approve`](letopis_core::ports::AdminPort::plugin_approve)
/// with the posted digest untouched. `303` to `/plugins` with the port's words
/// as the flash — `Done` ok, `Refused` error — or the generic sentence for a
/// port failure. The log carries the action, the plugin name and the outcome
/// kind only; never the manifest text.
pub async fn approve(
    State(state): State<WebState>,
    Extension(current): Extension<Current>,
    form: Result<Form<ApproveForm>, FormRejection>,
) -> Response {
    let form = match form_or_400(form) {
        Ok(form) => form,
        Err(response) => return response,
    };
    if let Err(response) = csrf::check(&current, form.csrf.as_deref().unwrap_or("")) {
        return response;
    }
    let name = form.name.as_deref().unwrap_or_default();
    if !valid_name(name) {
        tracing::debug!(outcome = "bad-name", "web: plugin approve");
        return bad_request();
    }
    if !stepped_up(&current, state.deps.clock.now()) {
        tracing::debug!(outcome = "step-up", "web: plugin approve");
        return stepup_redirect(&format!("/plugins/{name}/review"));
    }
    if form.confirm.as_deref() != Some("yes") {
        tracing::debug!(outcome = "refused", "web: plugin approve");
        return review_flash(name, FlashKind::Error, "Tick the box to confirm");
    }
    let Some(digest) = form.digest.as_deref().filter(|digest| is_digest(digest)) else {
        tracing::debug!(outcome = "bad-digest", "web: plugin approve");
        return bad_request();
    };
    match state.admin.plugin_approve(name, digest).await {
        Ok(AdminReply::Done(text)) => {
            tracing::debug!(plugin = %name, outcome = "done", "web: plugin approve");
            plugins_flash(FlashKind::Ok, &text)
        }
        Ok(AdminReply::Refused(text)) => {
            tracing::debug!(plugin = %name, outcome = "refused", "web: plugin approve");
            plugins_flash(FlashKind::Error, &text)
        }
        Err(error) => {
            tracing::warn!(plugin = %name, error = %error, "web: plugin approve failed");
            plugins_flash(FlashKind::Error, "Could not reach the settings store.")
        }
    }
}

/// Whether `digest` is the shape of a SHA-256 hex digest: 64 lowercase hex
/// characters. Anything else is a 400, never a port call.
fn is_digest(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The `303` to the review page with a flash (the unconfirmed approve).
fn review_flash(name: &str, kind: FlashKind, text: &str) -> Response {
    flash::redirect(&format!("/plugins/{name}/review"), kind, text)
}

/// The `303` to the plugins page with a flash (every action's answer).
fn plugins_flash(kind: FlashKind, text: &str) -> Response {
    flash::redirect("/plugins", kind, text)
}

/// The plain 400: the form's own wording, like the settings handlers'.
fn bad_request() -> Response {
    (StatusCode::BAD_REQUEST, "Bad request").into_response()
}

/// The enable/disable form body: the CSRF token and the hidden `name`.
#[derive(Deserialize)]
pub struct EnabledForm {
    /// The submitted CSRF token; missing or different is a 403 from
    /// [`csrf::check`], not a 400 from the form.
    pub csrf: Option<String>,
    /// The plugin's name, as the plugins page's form carried it; not the
    /// `[a-z0-9-]{1,40}` shape is a 400.
    pub name: Option<String>,
}

/// `POST /plugins/enable`: CSRF first, then the fresh step-up (a stale one is
/// the `303` to `/plugins`, no port call) — enabling may let a program run —
/// then the name's shape, then
/// [`AdminPort::plugin_set_enabled`](letopis_core::ports::AdminPort::plugin_set_enabled)
/// with `true`. `303` to `/plugins` with the port's words as the flash; the
/// page's note says it takes effect after a restart, "restart" linking to the
/// question page.
pub async fn enable(
    State(state): State<WebState>,
    Extension(current): Extension<Current>,
    form: Result<Form<EnabledForm>, FormRejection>,
) -> Response {
    let form = match form_or_400(form) {
        Ok(form) => form,
        Err(response) => return response,
    };
    if let Err(response) = csrf::check(&current, form.csrf.as_deref().unwrap_or("")) {
        return response;
    }
    if !stepped_up(&current, state.deps.clock.now()) {
        tracing::debug!(outcome = "step-up", "web: plugin enable");
        return plugins_stepup();
    }
    set_enabled(&state, form.name.as_deref().unwrap_or_default(), true).await
}

/// `POST /plugins/disable`: CSRF only — disabling narrows what runs and needs
/// no step-up — then the name's shape, then
/// [`AdminPort::plugin_set_enabled`] with `false`. Same flashes as
/// [`enable`].
pub async fn disable(
    State(state): State<WebState>,
    Extension(current): Extension<Current>,
    form: Result<Form<EnabledForm>, FormRejection>,
) -> Response {
    let form = match form_or_400(form) {
        Ok(form) => form,
        Err(response) => return response,
    };
    if let Err(response) = csrf::check(&current, form.csrf.as_deref().unwrap_or("")) {
        return response;
    }
    set_enabled(&state, form.name.as_deref().unwrap_or_default(), false).await
}

/// The shared enable/disable body: the name's shape (400), then the port call
/// — `Done` answers the web's own words for what happens next (never the CLI's
/// text), `Refused` the port's words, the generic sentence for a port failure.
/// A disable carries its change log row's id as the flash's undo part; the enable keeps its fresh-code gate and no Undo. The log carries
/// the action, the plugin name and the outcome kind only.
async fn set_enabled(state: &WebState, name: &str, enabled: bool) -> Response {
    if !valid_name(name) {
        tracing::debug!(outcome = "bad-name", "web: plugin set enabled");
        return bad_request();
    }
    match state.admin.plugin_set_enabled(name, enabled).await {
        Ok(AdminReply::Done(done)) => {
            tracing::debug!(plugin = %name, outcome = "done", "web: plugin set enabled");
            let undo = if enabled {
                None
            } else {
                done.change.map(|id| UndoId::Setting(ChangeId(id)))
            };
            flash::redirect_undo(
                "/plugins",
                FlashKind::Ok,
                &enabled_flash(name, enabled),
                undo,
            )
        }
        Ok(AdminReply::Refused(text)) => {
            tracing::debug!(plugin = %name, outcome = "refused", "web: plugin set enabled");
            plugins_flash(FlashKind::Error, &text)
        }
        Err(error) => {
            tracing::warn!(plugin = %name, error = %error, "web: plugin set enabled failed");
            plugins_flash(FlashKind::Error, "Could not reach the settings store.")
        }
    }
}

/// The web's words for what happens next after a switch: the name and the restart sentence — never the CLI's command, the
/// Apply button or the change id.
fn enabled_flash(name: &str, enabled: bool) -> String {
    if enabled {
        format!("enabled {name}; it starts after a restart")
    } else {
        format!("disabled {name}; it stops after a restart")
    }
}

/// The `303` to the step-up page for `/plugins`: what a stale step-up answers
/// on the enable route.
fn plugins_stepup() -> Response {
    stepup_redirect("/plugins")
}
