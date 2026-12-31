//! The plugins page: `GET /plugins` — one card per plugin in
//! `plugins.dir`, the shared card of `/ai`: the name and version at the head
//! with the state tag at its right, then — only when there is something — a
//! Warn line per missing secret, "Talks to:" / "No network", one "Runs:" line
//! per job with its interval and last run in the user's zone, and the action:
//! "Review…" when the approval is needed, "Turn on" (primary only when it is
//! the next step) or "Turn off" (secondary) — every enabled plugin with a valid
//! name gets Turn off, whatever its state. Cards that need the user come
//! first, then on, then off; by name within each. A broken plugin's problem
//! stays as text in the error message, wrapped, cut nowhere.
//!
//! The state comes from [`labels::plugin_state`] — an enum match, never a text
//! comparison. Every manifest string is third-party text: maud escapes all of
//! it, and none of it goes into the title; the plugin's own name (a
//! `[a-z0-9-]` shape) is the only one that reaches an attribute — the review
//! link's href and the action forms' hidden field.

use axum::Router;
use axum::extract::Extension;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use jiff::Timestamp;
use jiff::tz::TimeZone;
use letopis_core::admin::{PluginApprovalState, PluginJobView, PluginView};
use maud::{Markup, html};

use crate::fmt;
use crate::labels::{self, PluginState};
use crate::layout::{self, Ctx, Nav};
use crate::message::{Kind, Message};
use crate::pages::internal_error;
use crate::pages::plugin_actions::valid_name;
use crate::session_mw::Current;
use crate::state::WebState;

/// The plugins page's one route: the list. Read-only, behind the session
/// middleware like every page.
pub fn routes() -> Router<WebState> {
    Router::new().route("/plugins", get(page))
}

/// `GET /plugins`: the card list, "No plugins found." when the port lists
/// none. A failing admin port is the plain 500 ([`internal_error`]); the cause
/// goes to the server log, never the page.
pub async fn page(
    State(state): State<WebState>,
    Extension(current): Extension<Current>,
) -> Response {
    let plugins = match state.admin.plugins().await {
        Ok(plugins) => plugins,
        Err(error) => return internal_error("plugins", &error),
    };
    let now = state.deps.clock.now();
    let tz = state.deps.clock.time_zone();
    let ctx = Ctx::from_current(&current, now, "/plugins");
    let csrf = ctx
        .session
        .as_ref()
        .map(|session| session.csrf.clone())
        .unwrap_or_default();
    let mut plugins = plugins;
    plugins.sort_by(|left, right| order(left).cmp(&order(right)));
    let body = html! {
        h1 { "Plugins" }
        p class="intro" {
            "A change here takes effect after a "
            a href="/settings/apply" { "restart" }
            "."
        }
        @if plugins.is_empty() {
            p { "No plugins found." }
        } @else {
            ul class="cards" {
                @for plugin in &plugins {
                    (card(plugin, &csrf, now, &tz))
                }
            }
        }
    };
    layout::page(&ctx, "Plugins", Some(Nav::Plugins), body).into_response()
}

/// The card's place in the list: cards that need the user first —
/// broken, changed, not approved — then on, then off; by name within each.
fn order(plugin: &PluginView) -> (u8, &str) {
    let group = match labels::plugin_state(plugin) {
        PluginState::Broken | PluginState::ProgramChanged | PluginState::NeedsApproval => 0,
        PluginState::On => 1,
        PluginState::Off => 2,
    };
    (group, plugin.name.as_str())
}

/// One plugin's card: the head holds the name and version (`h2`) and the state
/// tag at its right; the actions stand beside them; then the lines, each over
/// both columns. The long name and host wrap by the sheet's rules.
fn card(plugin: &PluginView, csrf: &str, now: Timestamp, tz: &TimeZone) -> Markup {
    let state = labels::plugin_state(plugin);
    html! {
        li class="card" {
            div class="card-head" {
                h2 {
                    (plugin.name)
                    @if let Some(version) = &plugin.version {
                        " " (version)
                    }
                }
                span class="card-state" { (labels::plugin_state_label(state)) }
            }
            (actions(plugin, csrf))
            @if let Some(problem) = &plugin.problem {
                (problem_line(problem))
            }
            @if let PluginApprovalState::Unreadable(kind) = &plugin.approval {
                (problem_line(&format!("cannot read the program: {kind}")))
            }
            @for (name, stored) in &plugin.secrets {
                @if !stored {
                    (missing_secret_line(name))
                }
            }
            @if plugin.problem.is_none() {
                p class="card-line" {
                    @if plugin.network.is_empty() {
                        "No network"
                    } @else {
                        "Talks to: " (plugin.network.join(", "))
                    }
                }
            }
            @for job in &plugin.jobs {
                (runs_line(job, now, tz))
            }
        }
    }
}

/// A broken plugin's reason: the error message — a `pre` keeps the newlines
/// (the sheet's `.msg pre` rule) — the card's own rule keeps its margin out of
/// the grid's gap, and nothing is cut.
fn problem_line(problem: &str) -> Markup {
    Message::new(Kind::Error, html! { pre { (problem) } }).render()
}

/// A missing secret's Warn line: the name, then the command that sets
/// it on the server — the one place the raw name is needed to run a command.
fn missing_secret_line(name: &str) -> Markup {
    Message::new(
        Kind::Warn,
        html! {
            "Missing secret " (name) ". Set it on the server: "
            code { "letopis secret set " (name) }
        },
    )
    .render()
}

/// One job's "Runs:" line: the interval from [`fmt::every`], then the
/// last run in the user's zone — "last today 11:00, fine" or "…, failed" —
/// or "not run yet" when the job never ran.
fn runs_line(job: &PluginJobView, now: Timestamp, tz: &TimeZone) -> Markup {
    html! {
        div class="card-line" {
            "Runs: " (job.name) " " (fmt::every(job.every_minutes)) ", "
            @if let Some(run) = &job.last {
                "last " (fmt::date_cell(run.at, now, tz)) ", "
                @if run.ok { "fine" } @else { "failed" }
            } @else {
                "not run yet"
            }
        }
    }
}

/// The card's actions: "Review…" when the approval is needed and the
/// plugin is one the review page can serve (no problem, a valid name), then
/// "Turn on" — primary only when it is the next step, so only on a card whose
/// state is Off — or "Turn off" (secondary). Every enabled plugin with a valid
/// name gets Turn off, whatever its state. The visible words stay short; each
/// carries its plugin's name as a visually hidden word for screen readers
/// ("Turn off weather").
fn actions(plugin: &PluginView, csrf: &str) -> Markup {
    // The review link stands only for a plugin the review page can serve:
    // no problem entry (the review page 404s on one), a name the
    // route accepts, and an approval that is missing or stale — an unreadable
    // program cannot be reviewed either.
    let reviewable = plugin.problem.is_none()
        && valid_name(&plugin.name)
        && matches!(
            plugin.approval,
            PluginApprovalState::NotApproved | PluginApprovalState::Changed
        );
    let review = reviewable.then(|| {
        html! {
            a class="btn btn-secondary" href=(format!("/plugins/{}/review", plugin.name)) {
                "Review"
                span class="visually-hidden" { " " (plugin.name) }
                "…"
            }
        }
    });
    let on = (!plugin.enabled
        && plugin.approval == PluginApprovalState::Approved
        && valid_name(&plugin.name))
    .then(|| {
        html! {
            form method="post" action="/plugins/enable" {
                input type="hidden" name="csrf" value=(csrf);
                input type="hidden" name="name" value=(plugin.name);
                button type="submit" class="btn btn-primary" {
                    "Turn on"
                    span class="visually-hidden" { " " (plugin.name) }
                }
            }
        }
    });
    let off = (plugin.enabled && valid_name(&plugin.name)).then(|| {
        html! {
            form method="post" action="/plugins/disable" {
                input type="hidden" name="csrf" value=(csrf);
                input type="hidden" name="name" value=(plugin.name);
                button type="submit" class="btn btn-secondary" {
                    "Turn off"
                    span class="visually-hidden" { " " (plugin.name) }
                }
            }
        }
    });
    html! {
        div class="card-actions" {
            @if let Some(review) = review {
                (review)
            }
            @if let Some(on) = on {
                (on)
            }
            @if let Some(off) = off {
                (off)
            }
        }
    }
}
