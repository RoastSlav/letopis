//! The AI tasks page: `GET /tasks` — "Who does what": one row per
//! role of [`Role::ALL`] that has a chain ([`crate::labels::role_has_chain`]) —
//! set or not, in its order — then the settings section `roles`' unknown list
//! keys, raw in `code`. The row carries the role's label and its sentence
//! ([`crate::labels`]'s exhaustive matches), then the chain in order, each
//! provider a link to `/ai` and a tag with the /ai words when it is not
//! answering or never gets sensitive items, and the thinking line when the
//! `reasoning` section sets a budget for a role that thinks — checking,
//! tidying, grading; the rest never think, whatever the settings say.
//!
//! The queue, the plugin jobs and the recent runs live on their own pages
//! (Home, Plugins and Log); this page reads the sections and the providers
//! only. A failed sections read is the part's error line ("Could not read
//! this: <short error>", escaped, cut) under the heading; a failed providers
//! read costs the marks only — the chains stand, no tag beside any name, and
//! the error message stands with them. The page never answers 500 for one
//! read. Every name and chain item is third-party text and is escaped by
//! maud.

use axum::Router;
use axum::extract::Extension;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use letopis_core::admin::{KeyView, ProviderView, SectionView, ValueType};
use letopis_core::model::Role;
use letopis_core::ports::AdminError;
use maud::{Markup, html};

use crate::fmt;
use crate::labels;
use crate::layout::{self, Ctx, Nav};
use crate::list::{Col, Role as ListRole, list_stacked};
use crate::message::{Kind, Message};
use crate::session_mw::Current;
use crate::state::WebState;

/// The longest read error the part shows, in characters.
const ERROR_CHARS: usize = 200;

/// The AI tasks page's routes: `GET /tasks`. It joins the `PROTECTED` table
/// like every page that touches the user's data.
pub fn routes() -> Router<WebState> {
    Router::new().route("/tasks", get(tasks_page))
}

/// `GET /tasks`: the sections read and the providers read run in
/// order; a failure of one is the part's error line, never a 500. The cause of
/// a failed read goes to the server log only.
pub async fn tasks_page(
    State(state): State<WebState>,
    Extension(current): Extension<Current>,
) -> Response {
    let sections = state.admin.sections().await;
    let providers = state.admin.providers().await;
    let now = state.deps.clock.now();
    let ctx = Ctx::from_current(&current, now, "/tasks");
    let body = html! {
        h1 { "AI tasks" }
        (who_part(&sections, &providers))
    };
    layout::page(&ctx, "AI tasks", Some(Nav::Tasks), body).into_response()
}

/// The "Who does what" part: the heading, then one row per role of
/// [`Role::ALL`] that has a chain — set or not, in its order — then the
/// section's unknown list keys, raw in `code`. A failed sections read is the
/// part's error line; a failed providers read costs the marks only — the
/// chains stand, no tag beside any name, and the error message stands with
/// them. The change links stand after, one per settings section that stands.
fn who_part(
    sections: &Result<Vec<SectionView>, AdminError>,
    providers: &Result<Vec<ProviderView>, AdminError>,
) -> Markup {
    let sections = match sections {
        Ok(sections) => sections,
        Err(error) => {
            tracing::warn!(error = %error, "web: tasks: sections read failed");
            return part_error(&error.to_string());
        }
    };
    let (providers, providers_error): (&[ProviderView], Option<String>) = match providers {
        Ok(providers) => (providers.as_slice(), None),
        Err(error) => {
            tracing::warn!(error = %error, "web: tasks: providers read failed");
            (&[], Some(error.to_string()))
        }
    };
    let roles = sections.iter().find(|section| section.name == "roles");
    let reasoning = sections.iter().find(|section| section.name == "reasoning");
    let cols = [
        Col::new("Role", ListRole::Title),
        Col::new("What", ListRole::Text).bare(),
    ];
    let mut rows: Vec<Vec<Markup>> = Role::ALL
        .iter()
        .copied()
        .filter(|role| labels::role_has_chain(*role))
        .map(|role| role_row(role, roles, providers, reasoning))
        .collect();
    if let Some(roles) = roles {
        for key in &roles.keys {
            if key.ty != ValueType::List || Role::from_name(role_name(&key.path)).is_some() {
                continue;
            }
            rows.push(unknown_row(key, providers));
        }
    }
    html! {
        h2 { "Who does what" }
        @if let Some(error) = providers_error {
            (Message::new(
                Kind::Error,
                html! {
                    "Could not read the AI services, so the list shows no warnings: "
                    (fmt::cut(&error, ERROR_CHARS))
                },
            )
            .render())
        }
        (list_stacked("Who does what", &cols, rows))
        (change_links(roles.is_some(), reasoning.is_some()))
    }
}

/// One known role's row: the label, the sentence, the chain
/// the section sets for it or its unset word, and the thinking line when the
/// role thinks and the section sets a budget for it.
fn role_row(
    role: Role,
    roles: Option<&SectionView>,
    providers: &[ProviderView],
    reasoning: Option<&SectionView>,
) -> Vec<Markup> {
    let segment = role.as_str();
    // The budget works only where the request asks for reasoning: a role that never thinks shows no line, whatever the settings say.
    let thinking = if labels::role_thinks(role) {
        thinking_line(reasoning, segment)
    } else {
        None
    };
    vec![
        html! { (labels::role(role)) },
        row_cell(
            Some(labels::role_sentence(role)),
            chain_items(roles, segment),
            labels::chain_unset_note(role),
            thinking,
            providers,
        ),
    ]
}

/// One unknown name's row: the raw name in `code`, the chain
/// the section sets for it or "Not set". No thinking line: the page cannot
/// tell what an unknown name is, so no budget reads for it.
fn unknown_row(key: &KeyView, providers: &[ProviderView]) -> Vec<Markup> {
    let segment = role_name(&key.path);
    vec![
        html! { code { (segment) } },
        row_cell(None, Some(key.items.clone()), "Not set", None, providers),
    ]
}

/// The section's chain items for the role's segment: `None` when the section
/// holds no list key for it, the items — possibly none — when it does.
fn chain_items(roles: Option<&SectionView>, segment: &str) -> Option<Vec<String>> {
    roles?
        .keys
        .iter()
        .find(|key| key.ty == ValueType::List && role_name(&key.path) == segment)
        .map(|key| key.items.clone())
}

/// The row's bare cell: the sentence when the row knows one, the chain in
/// order or the unset word, and the thinking line when there is one.
fn row_cell(
    sentence: Option<&'static str>,
    items: Option<Vec<String>>,
    unset: &'static str,
    thinking: Option<String>,
    providers: &[ProviderView],
) -> Markup {
    html! {
        div class="role-lines" {
            @if let Some(sentence) = sentence {
                span { (sentence) }
            }
            span {
                (chain_or_unset(items, unset, providers))
            }
            @if let Some(line) = thinking {
                span { (line) }
            }
        }
    }
}

/// The chain when there is one, the unset word when there is none.
fn chain_or_unset(
    items: Option<Vec<String>>,
    unset: &'static str,
    providers: &[ProviderView],
) -> Markup {
    match items {
        Some(items) if !items.is_empty() => chain_line(&items, providers),
        _ => html! { (unset) },
    }
}

/// The chain as the user reads it: the provider names in order,
/// ", then " between them, each a link to `/ai` and the /ai tags beside it
/// when the providers' list says so; a name the list does not hold keeps no
/// tag.
fn chain_line(items: &[String], providers: &[ProviderView]) -> Markup {
    html! {
        @for (index, name) in items.iter().enumerate() {
            @if index > 0 {
                ", then "
            }
            a href="/ai" { (name) }
            (provider_tags(name, providers))
        }
    }
}

/// The tags beside one provider's name: the /ai words from
/// [`crate::labels`], one when the provider is not answering, one when it
/// never gets sensitive items; nothing for a name the list does not hold.
fn provider_tags(name: &str, providers: &[ProviderView]) -> Markup {
    let Some(provider) = providers
        .iter()
        .find(|provider| provider.name.as_str() == name)
    else {
        return Markup::default();
    };
    html! {
        @if !provider.up {
            " " span class="tag" { (labels::provider_not_answering()) }
        }
        @if !provider.trusted {
            " " span class="tag" { (labels::provider_never_sensitive()) }
        }
    }
}

/// The role's thinking line: the `reasoning` section's
/// `max_output_tokens` and `timeout_secs` for the role's segment, both set,
/// as "thinks first, up to N tokens, S s"; nothing when the section holds no
/// budget for the segment.
fn thinking_line(reasoning: Option<&SectionView>, segment: &str) -> Option<String> {
    let mut tokens: Option<u64> = None;
    let mut secs: Option<u64> = None;
    for key in reasoning?.keys.iter() {
        let segments: Vec<&str> = key.path.split('.').collect();
        if segments.len() != 3 || segments[1] != segment {
            continue;
        }
        match segments[2] {
            "max_output_tokens" => tokens = key.value.parse::<u64>().ok(),
            "timeout_secs" => secs = key.value.parse::<u64>().ok(),
            _ => {}
        }
    }
    let (tokens, secs) = (tokens?, secs?);
    Some(format!("thinks first, up to {tokens} tokens, {secs} s"))
}

/// The role name: the path's last segment, as the settings list gives it.
fn role_name(path: &str) -> &str {
    path.rsplit_once('.').map_or(path, |(_, last)| last)
}

/// The part's error line: the fixed sentence and the read's short
/// error text, cut and escaped by maud, under the part's heading.
fn part_error(error: &str) -> Markup {
    html! {
        h2 { "Who does what" }
        (Message::new(
            Kind::Error,
            html! { "Could not read this: " (fmt::cut(error, ERROR_CHARS)) },
        )
        .render())
    }
}

/// The page's change links: one per settings section that
/// stands — "Change who does what" at `/settings/roles`, "Change how long they
/// think" at `/settings/reasoning`. The waiting-changes bar rides
/// the layout, so no sentence about applying stands beside them.
fn change_links(has_roles: bool, has_reasoning: bool) -> Markup {
    let mut links: Vec<Markup> = Vec::new();
    if has_roles {
        links.push(html! {
            a href="/settings/roles" { "Change who does what" }
        });
    }
    if has_reasoning {
        links.push(html! {
            a href="/settings/reasoning" { "Change how long they think" }
        });
    }
    if links.is_empty() {
        return Markup::default();
    }
    html! {
        p {
            @for (index, link) in links.iter().enumerate() {
                @if index > 0 {
                    " · "
                }
                (link)
            }
        }
    }
}
