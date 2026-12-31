//! The shared HTML layout: the frame every page stands in — the
//! skip link, `header.top` (the brand mark and the sensitive switch), `nav.side`
//! (the bar's links, the More button and the sheet) and `main#content` — plus
//! the page's `<title>`, the page's own words and the app's name. maud escapes
//! every value it renders; the only raw markup is maud's `DOCTYPE`.

use axum::response::Html;
use jiff::Timestamp;
use maud::{DOCTYPE, Markup, html};

use crate::flash::{Flash, FlashKind};
use crate::fmt;
use crate::icons;
use crate::labels;
use crate::login::safe_next;
use crate::message;
use crate::session_mw::Current;

mod nav;

pub use nav::Nav;

/// The frame's skip link: the first keyboard stop, "Skip to the
/// content", to `main#content`; visible on focus only, so a stranger's page
/// never carries it (the anonymous branch of [`page`] skips it whole).
fn skip_link() -> Markup {
    html! {
        a class="skip" href="#content" { "Skip to the content" }
    }
}

/// `header.top`: the brand mark and the word "Letopis" linking home,
/// the sensitive switch at the right end. Nothing for the anonymous pages.
fn header(ctx: &Ctx) -> Markup {
    let Some(session) = &ctx.session else {
        return Markup::default();
    };
    html! {
        header class="top" {
            a class="brand" href="/" { (icons::brand()) "Letopis" }
            (sensitive_switch(ctx, session))
        }
    }
}

/// The sensitive switch: the session's
/// switch, posting back to the page it came from — its state in words with the
/// eye (shown) or the crossed-out eye (hidden), and the shown state takes the
/// warn-soft look, so an open state is hard to miss. The words "Sensitive
/// hidden" / "Sensitive shown" stand at every width, from 320 px up; they wrap
/// inside the button when they do not fit (doubled text), never hidden or cut,
/// and the accessible name stays the same.
fn sensitive_switch(ctx: &Ctx, session: &SessionInfo) -> Markup {
    let (icon, state, flip_to) = if session.show_sensitive {
        (icons::eye(), "shown", "0")
    } else {
        (icons::eye_off(), "hidden", "1")
    };
    let classes = if session.show_sensitive {
        "btn btn-small btn-quiet nav-sensitive is-on"
    } else {
        "btn btn-small btn-quiet nav-sensitive"
    };
    html! {
        form method="post" action="/session/sensitive" class="nav-session" {
            input type="hidden" name="csrf" value=(session.csrf);
            input type="hidden" name="next" value=(ctx.path);
            input type="hidden" name="on" value=(flip_to);
            button type="submit" class=(classes) {
                (icon)
                span class="nav-sensitive-words" {
                    span class="nav-sensitive-name" { "Sensitive" }
                    " "
                    span class="nav-sensitive-state" { (state) }
                }
            }
        }
    }
}

/// What a page render knows about the session and its address: the CSRF token
/// for the forms, the session's switches and the path the page lives at (the
/// nav's toggle form posts back here). Built by [`Ctx::from_current`] for a
/// live session or [`Ctx::anonymous`] for the anonymous pages.
pub struct Ctx {
    /// The session's info; `None` on the anonymous pages.
    pub session: Option<SessionInfo>,
    /// The path of the page being rendered; the anonymous pages have no page.
    pub path: String,
    /// The one-shot flash the session's cookie carries, decoded; [`page`]
    /// renders it above the heading.
    pub flash: Option<Flash>,
    /// Whether the anonymous pages keep the word "Letopis" in the page's
    /// corner: the login page carries the mark and the
    /// name in its card instead, so its corner stays empty; the error pages
    /// keep the word.
    pub corner_brand: bool,
    /// How many things wait in the inbox: the count the session
    /// middleware read for this request, which the inbox page replaces with
    /// the lengths of the lists it just read. `None` when the count did not
    /// run or failed — the menu shows no number then, and the page never fails
    /// for it. Every page the session proved carries the count, the error
    /// pages included.
    pub waiting: Option<u32>,
    /// How many settings changes wait for a restart: the count the
    /// session middleware read for a settings-area HTML `GET`, which [`page`]
    /// draws as the bar above the heading while it is above zero. `None` when
    /// the read did not run or failed, or the page is not in the area — no bar
    /// then, and the page never fails for it.
    pub pending: Option<usize>,
}

/// The session info a page renders from. The CSRF token is a secret: it reaches
/// the page only as the hidden form field, never in a URL or a cookie.
pub struct SessionInfo {
    /// The CSRF token for the session's forms. Never printed.
    pub csrf: String,
    /// Whether the session shows sensitive items (the sensitivity path).
    pub show_sensitive: bool,
    /// Whether the session is stepped up at the render time.
    pub stepped_up: bool,
}

impl Ctx {
    /// The context of the anonymous pages: the login page, the 404. The
    /// corner word "Letopis" stands: the login page
    /// drops it — its card carries the name.
    #[must_use]
    pub fn anonymous() -> Self {
        Self {
            session: None,
            path: String::new(),
            flash: None,
            corner_brand: true,
            waiting: None,
            pending: None,
        }
    }

    /// The context of a live session at `now` on the page at `path`.
    #[must_use]
    pub fn from_current(current: &Current, now: Timestamp, path: &str) -> Self {
        // the nav's toggle posts `path` back as
        // `next`, and `safe_next` answers `/` for anything it refuses — over
        // 200 bytes, a backslash, non-ASCII. A refused path keeps only the
        // part before `?`, the plain page the user is on; `safe_next` stays
        // the only gate on the way back.
        let path = if safe_next(path) == path {
            path
        } else {
            path.split_once('?').map_or(path, |(head, _)| head)
        };
        Self {
            session: Some(SessionInfo {
                csrf: current.view.csrf_token.clone(),
                show_sensitive: current.view.show_sensitive,
                stepped_up: current.view.stepped_up(now),
            }),
            path: path.to_string(),
            flash: current.flash.clone(),
            corner_brand: true,
            waiting: current.waiting,
            pending: current.pending,
        }
    }
}

/// A whole page: doctype, head (charset, viewport, stylesheet, favicon, title),
/// the frame — the skip link, `header.top`, `nav.side` and `main#content` —
/// and the deferred script. The `<title>` is the page's own words and the
/// app's name, "Inbox · Letopis": a page's own text never enters it, because
/// it would stay in the browser's history after the switch is off. The inbox
/// page's title carries the waiting count as "(3) Inbox" while something
/// waits. Every value is escaped by maud. The session's one-shot
/// flash renders above the body's heading, if it carries one. The anonymous
/// pages keep the word "Letopis" alone: no skip link, no header, no nav, no
/// anchor.
pub fn page(ctx: &Ctx, title: &str, active: Option<Nav>, body: Markup) -> Html<String> {
    let markup = html! {
        (DOCTYPE)
        html lang="en" {
            head {
                meta charset="utf-8" {}
                meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover" {}
                title { (title_text(ctx, active, title)) " · Letopis" }
                link rel="stylesheet" href="/static/app.css" {}
                link rel="icon" href="/favicon.ico" type="image/svg+xml" {}
            }
            body {
                @if ctx.session.is_some() {
                    (skip_link())
                    (header(ctx))
                    (nav::side_nav(ctx, active))
                } @else {
                    @if ctx.corner_brand {
                        p class="brand" { "Letopis" }
                    }
                }
                main id="content" tabindex="-1" {
                    (flash_line(ctx))
                    (pending_line(ctx))
                    (where_line(ctx, active))
                    (body)
                }
                script src="/static/app.js" defer {}
            }
        }
    };
    Html(markup.into_string())
}

/// The page's `<title>` words: the inbox page's title
/// carries the waiting count as "(3) Inbox" while something waits — "(99+)"
/// above 99, the word [`count_word`] shows in the menu too; every other page's
/// title is its own words alone. The count never enters another page's title.
fn title_text(ctx: &Ctx, active: Option<Nav>, title: &str) -> String {
    match (active, ctx.waiting) {
        (Some(Nav::Inbox), Some(count)) if count > 0 => {
            format!("({}) {title}", nav::count_word(count))
        }
        _ => title.to_string(),
    }
}

/// The "Settings / …" line: a settings-area page other than the
/// index says where it stands above its heading — "Settings" links back to the
/// area. A section, the history and the restart question read their word from
/// the address ([`settings_word`]); the area's other pages read it from their
/// [`Nav`]. Hidden from 60rem up, where the area's nav under Settings carries
/// the same place.
fn where_line(ctx: &Ctx, active: Option<Nav>) -> Markup {
    let word = settings_word(&ctx.path).or_else(|| {
        active
            .filter(|nav| nav.area() == Some(Nav::Settings) && *nav != Nav::Settings)
            .map(|nav| nav.label().to_string())
    });
    let Some(word) = word else {
        return Markup::default();
    };
    html! {
        p class="where" {
            a href="/settings" { "Settings" }
            " / "
            (word)
        }
    }
}

/// The word a settings page's breadcrumb carries, from the address:
/// the history page and the restart question and its wait have their own
/// words; a section reads its label ([`labels::section_label`]); the index and
/// every other address carry no word.
fn settings_word(path: &str) -> Option<String> {
    if path == "/settings/history" {
        return Some("History of changes".to_string());
    }
    if path == "/settings/apply" || path == "/settings/restarting" {
        return Some("Restart".to_string());
    }
    let section = path.strip_prefix("/settings/")?;
    if section.is_empty() {
        return None;
    }
    Some(labels::section_label(
        section.split_once('/').map_or(section, |(head, _)| head),
    ))
}

/// The pending bar: one message above the page's heading while saved
/// settings differ from what the running hub started with — "3 changes wait for
/// a restart." with "Restart Letopis…" to the question page and "See them" to
/// the history, the message component's own action at the right. Nothing at
/// zero or `None`: the session middleware reads the count only for a
/// settings-area HTML `GET`, and the question and wait pages carry no bar.
fn pending_line(ctx: &Ctx) -> Markup {
    let Some(count) = ctx.pending.filter(|count| *count > 0) else {
        return Markup::default();
    };
    let shown = u64::try_from(count).unwrap_or(u64::MAX);
    let noun = fmt::plural(shown, "change", "changes");
    let verb = fmt::plural(shown, "waits", "wait");
    let text = format!("{count} {noun} {verb} for a restart.");
    message::Message::new(message::Kind::Note, html! { (text) })
        .with_action(html! {
            a class="btn btn-small btn-secondary" href="/settings/apply" { "Restart Letopis…" }
            " "
            a class="btn btn-small btn-quiet" href="/settings/history" { "See them" }
        })
        .render()
}

/// The one-shot flash above the page's heading: the message component of the
/// flash's kind — `msg-ok` with `role="status"`, `msg-error` with
/// `role="alert"`, `msg-warn` with `role="alert"` and `msg-note` with neither —
/// its text as an escaped text node. The cookie's undo stands as
/// a small Undo form after the text: its CSRF token comes from the session,
/// never from the cookie, and the message with Undo does not close by itself.
/// Nothing when the session carries no flash.
fn flash_line(ctx: &Ctx) -> Markup {
    let Some(flash) = &ctx.flash else {
        return Markup::default();
    };
    let kind = match flash.kind {
        FlashKind::Ok => message::Kind::Ok,
        FlashKind::Error => message::Kind::Error,
        FlashKind::Warn => message::Kind::Warn,
        FlashKind::Note => message::Kind::Note,
    };
    let rendered = message::Message::new(kind, html! { (flash.text) }).with_in();
    let rendered = match (&flash.undo, &ctx.session) {
        (Some(undo), Some(session)) => rendered.with_action(undo.form(&session.csrf)),
        _ => rendered,
    };
    rendered.render()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The title: the inbox page's title carries the count while
    /// something waits; every other page keeps its own words, and zero and
    /// `None` carry nothing.
    #[test]
    fn the_title_carries_the_count_only_on_the_inbox() {
        let mut ctx = Ctx::anonymous();
        ctx.waiting = Some(3);
        assert_eq!(title_text(&ctx, Some(Nav::Inbox), "Inbox"), "(3) Inbox");
        assert_eq!(title_text(&ctx, Some(Nav::Items), "Items"), "Items");
        ctx.waiting = Some(0);
        assert_eq!(title_text(&ctx, Some(Nav::Inbox), "Inbox"), "Inbox");
        ctx.waiting = None;
        assert_eq!(title_text(&ctx, Some(Nav::Inbox), "Inbox"), "Inbox");
        ctx.waiting = Some(100);
        assert_eq!(
            title_text(&ctx, Some(Nav::Inbox), "Inbox"),
            "(99+) Inbox",
            "above 99 the title shows the menu's word"
        );
    }
}
