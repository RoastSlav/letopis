//! The settings pages (the read side, the edit side, the groups and the one-control rows): `GET /settings` — the
//! port's sections in their groups, each a real heading and one list (the
//! section's link, its description, how many keys are saved here) — and
//! `GET /settings/{section}` — the section's keys grouped by the parent of
//! their dotted path, each with the control its value type asks for ([`forms`])
//! and the write handlers in [`handlers`]. A section that is not in
//! `AdminPort::sections()` is 404; a port failure is the plain 500
//! ([`internal_error`]). A value stands once: in the control that holds it.

use axum::Router;
use axum::extract::Extension;
use axum::extract::Path;
use axum::extract::Request;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use letopis_core::admin::{BootstrapKind, KeyLayer, KeyView, SectionView, ValueType};
use maud::{Markup, html};

use crate::labels;
use crate::layout::{self, Ctx, Nav};
use crate::list::{Col, Role, list};
use crate::pages::internal_error;
use crate::percent;
use crate::routes;
use crate::session_mw::Current;
use crate::state::WebState;

pub mod apply;
pub mod forms;
pub mod handlers;
pub mod history;
pub mod undo;

/// The settings pages' routes: the index, the history page and one section,
/// plus the write POSTs ([`handlers`]), the undo POST ([`undo`]) and the apply
/// POST and the restart wait page ([`apply`]). The `{section}` route is
/// registered as a capture so the fixed paths (`/settings/history`,
/// `/settings/undo`, `/settings/apply`, `/settings/restarting`) win over it —
/// axum 0.8 prefers a static segment over a capture.
pub fn routes() -> Router<WebState> {
    Router::new()
        .route("/settings", get(index_page))
        .route("/settings/{section}", get(section_page))
        .merge(history::routes())
        .merge(handlers::routes())
        .merge(undo::routes())
        .merge(apply::routes())
}

/// `GET /settings`: the heading with the "History of changes" link beside it
/// and the quiet "Restart Letopis…" link at the right (the blue apply
/// button of is gone; the pending bar comes from the layout while
/// changes wait, and the quiet link stands only when no bar is drawn: nothing
/// waits or the count was unreadable), then the sections in their groups
/// ([`index_groups`]). No section list is written in the web crate; every row
/// comes from the port.
pub async fn index_page(
    State(state): State<WebState>,
    Extension(current): Extension<Current>,
) -> Response {
    let sections = match state.admin.sections().await {
        Ok(sections) => sections,
        Err(error) => return internal_error("settings", &error),
    };
    let ctx = Ctx::from_current(&current, state.deps.clock.now(), "/settings");
    let body = html! {
        div class="page-head" {
            h1 { "Settings" }
            a class="head-link" href="/settings/history" { "History of changes" }
            @if ctx.pending.filter(|count| *count > 0).is_none() {
                div class="head-apply" {
                    a class="head-link" href="/settings/apply" { "Restart Letopis…" }
                }
            }
        }
        (index_groups(&sections))
    };
    layout::page(&ctx, "Settings", Some(Nav::Settings), body).into_response()
}

/// The index's blocks: one heading and one list per group that
/// the port fills, the sections in the group's own order, then "Other" with the
/// sections no group names, by name.
fn index_groups(sections: &[SectionView]) -> Markup {
    let mut blocks: Vec<Markup> = Vec::new();
    let mut placed: Vec<&str> = Vec::new();
    for (group, names) in labels::settings_groups() {
        let members: Vec<&SectionView> = names
            .iter()
            .filter_map(|name| sections.iter().find(|entry| entry.name == *name))
            .collect();
        if members.is_empty() {
            continue;
        }
        placed.extend(names.iter().copied());
        blocks.push(html! {
            h2 { (group) }
            (index_list(group, members))
        });
    }
    let mut others: Vec<&SectionView> = sections
        .iter()
        .filter(|entry| !placed.contains(&entry.name.as_str()))
        .collect();
    others.sort_by(|a, b| a.name.cmp(&b.name));
    if !others.is_empty() {
        blocks.push(html! {
            h2 { "Other" }
            (index_list("Other", others))
        });
    }
    html! {
        @for block in blocks {
            (block)
        }
    }
}

/// One group's list: Title the section's link — its label, the same words as
/// its page's h1 ([`labels::section_label`]) — Text its description, bare on
/// the phone (e), Num how many keys are saved here
/// ([`set_count`]).
fn index_list(group: &str, members: Vec<&SectionView>) -> Markup {
    let cols = [
        Col::new("Section", Role::Title),
        Col::new("What", Role::Text).bare(),
        Col::new("Set here", Role::Num),
    ];
    let rows: Vec<Vec<Markup>> = members
        .iter()
        .map(|section| {
            vec![
                html! {
                    a href=(format!("/settings/{}", percent::encode(&section.name))) {
                        (labels::section_label(&section.name))
                    }
                },
                html! { (labels::section_description(&section.name).unwrap_or("")) },
                html! { (set_count(section)) },
            ]
        })
        .collect();
    list(group, &cols, rows)
}

/// The Num cell: how many of the section's keys are saved here — the number
/// alone, the column already reads "Set here" (d) — and
/// nothing when none is: a key is saved here when its layer is
/// [`KeyLayer::Db`], the layer's own words.
fn set_count(section: &SectionView) -> String {
    let count = section
        .keys
        .iter()
        .filter(|key| key.layer == KeyLayer::Db)
        .count();
    if count == 0 {
        String::new()
    } else {
        count.to_string()
    }
}

/// `GET /settings/{section}`: the title-cased name with the raw name in `code`
/// beside it, the bootstrap sentence when the port marks it, the keys grouped
/// by the parent of their dotted path ([`groups`]) and the closed "Add a key"
/// details ([`forms::add_form`]) — open when the section is empty. A section
/// that is not in the port's list is the plain 404.
pub async fn section_page(
    State(state): State<WebState>,
    Extension(current): Extension<Current>,
    Path(section): Path<String>,
    request: Request,
) -> Response {
    let sections = match state.admin.sections().await {
        Ok(sections) => sections,
        Err(error) => return internal_error("settings section", &error),
    };
    let Some(found) = sections.iter().find(|entry| entry.name == section) else {
        return routes::not_found(request).await;
    };
    // The path the page lives at, percent-encoded: the nav's
    // sensitive toggle posts back to it, so an odd section name still comes back
    // to the right page.
    let ctx = Ctx::from_current(
        &current,
        state.deps.clock.now(),
        &format!("/settings/{}", percent::encode(&section)),
    );
    let csrf = ctx
        .session
        .as_ref()
        .map(|session| session.csrf.clone())
        .unwrap_or_default();
    let body = section_body(found, &csrf, None);
    layout::page(&ctx, "Settings", Some(Nav::Settings), body).into_response()
}

/// The section page's body: the heading, the bootstrap sentence when
/// the port marks it, the keys and the "Add a key" details — open when the
/// section is empty, and with the refusal's error state when `error` carries it.
/// The GET and the add handler's 400 both build through this. The
/// breadcrumb above the heading carries the place; the "History of
/// changes" link stands on the index alone.
pub(crate) fn section_body(found: &SectionView, csrf: &str, error: Option<(&str, &str)>) -> Markup {
    let whole = found.bootstrap == BootstrapKind::Whole;
    html! {
        h1 { (title_case(&found.name)) " " code { (found.name) } }
        @if found.bootstrap == BootstrapKind::Whole {
            p class="intro" { "These are read from the config file at start. Edit the file and restart." }
        }
        @if found.bootstrap == BootstrapKind::Partly {
            p class="intro" { "Some of these are read from the config file only." }
        }
        (groups(found, csrf))
        @if !whole {
            (forms::add_form(&found.name, csrf, found.keys.is_empty(), error))
        }
    }
}

/// The section's name in title case for the `h1`: the first letter up, the rest
/// as the identifier writes it.
fn title_case(name: &str) -> String {
    let mut chars = name.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

/// The keys grouped by the parent of their dotted path — the heading is the
/// parent path (`providers.codex`), or the section name for top-level keys — in
/// the order the port gives them. A group whose heading is only the section's
/// own name stands without a heading (a): "Budget" with a
/// top-level key would read "Budget budget" and under it "budget". The group
/// without a heading always comes first: sorted after a
/// subgroup, its keys would read as part of that subgroup's list.
fn groups(section: &SectionView, csrf: &str) -> Markup {
    let mut groups: Vec<(String, Vec<&KeyView>)> = Vec::new();
    for key in &section.keys {
        let parent = parent_of(&key.path, &section.name);
        match groups.iter_mut().find(|(name, _)| *name == parent) {
            Some((_, keys)) => keys.push(key),
            None => groups.push((parent, vec![key])),
        }
    }
    // The headingless group — the section's own name — moves to the front;
    // the partition is stable, so the other groups keep the port's order.
    let (own, rest): (Vec<_>, Vec<_>) = groups
        .into_iter()
        .partition(|(name, _)| *name == section.name);
    let mut ordered: Vec<(String, Vec<&KeyView>)> = own;
    ordered.extend(rest);
    html! {
        @for (parent, keys) in ordered {
            section class="setting-group" {
                @if parent != section.name {
                    h2 { (parent) }
                }
                @for key in keys {
                    (entry(key, csrf))
                }
            }
        }
    }
}

/// The parent of a dotted path: everything before its last segment, or the
/// section name for a top-level key.
fn parent_of(path: &str, section: &str) -> String {
    match path.rsplit_once('.') {
        Some((parent, _)) => parent.to_string(),
        None => section.to_string(),
    }
}

/// One key: the name, and its box column — the
/// control holding the present value with Save beside it ([`control_or_text`])
/// and the muted line under it ([`muted_line`]) — standing together, so the
/// name and the box wrap as one row on a narrow screen. The value stands once,
/// in the control that holds it.
fn entry(key: &KeyView, csrf: &str) -> Markup {
    let label = key
        .path
        .rsplit_once('.')
        .map_or(key.path.as_str(), |(_, last)| last);
    html! {
        div class="setting-entry" {
            span class="setting-name" { (label) }
            div class="setting-body" {
                (control_or_text(key, csrf))
                (muted_line(key, csrf))
            }
        }
    }
}

/// The control or the text: an Env-layer key and a Complex value
/// offer no control — the value as text with the one sentence why. Every other
/// key gets the edit form, whose control holds its present value once; a hidden
/// literal keeps its empty input ([`forms::HIDDEN_LITERAL`]).
fn control_or_text(key: &KeyView, csrf: &str) -> Markup {
    if key.layer == KeyLayer::Env {
        return html! {
            code class="setting-value" { (key.value) }
            p class="hint" { "set by the environment; can't be changed here" }
        };
    }
    if key.ty == ValueType::Complex {
        return html! {
            code class="setting-value" { (key.value) }
            p class="hint" { "edit this with " code { "letopis settings set" } }
        };
    }
    forms::edit_form(key, csrf)
}

/// The muted line under the entry: where the value comes from
/// ([`labels::layer`]), and the quiet removal when the key is saved here — a
/// key may exist only as saved, so the button says what it does: "Remove the
/// saved value". No dot before the button: the row's column gap — the focus ring's reach — makes the
/// gap, so the rings never cover the words. Nothing for an Env-layer key: its
/// sentence stands above.
fn muted_line(key: &KeyView, csrf: &str) -> Markup {
    if key.layer == KeyLayer::Env {
        return Markup::default();
    }
    html! {
        div class="setting-muted" {
            span { (labels::layer(key.layer)) }
            @if key.layer == KeyLayer::Db {
                form method="post" action="/settings/unset" {
                    input type="hidden" name="csrf" value=(csrf);
                    input type="hidden" name="path" value=(key.path);
                    button type="submit" class="btn btn-quiet"
                        aria-label=(format!("Remove the saved value for {}", key.path)) {
                        "Remove the saved value"
                    }
                }
            }
        }
    }
}
