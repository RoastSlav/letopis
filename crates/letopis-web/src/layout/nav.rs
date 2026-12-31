//! The navigation of the frame: the [`Nav`] entries in order,
//! the side menu's markup — the first group, the More button, the sheet with
//! the rest — the settings area's nav and the Log out form.

use maud::{Markup, html};

use crate::icons;

/// A navigation entry: the web UI's pages, in nav order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Nav {
    /// The status page; the menu reads "Home".
    Status,
    /// The chat page: the user's conversation with the app.
    Chat,
    /// The inbox: the open proposals and the open review questions.
    Inbox,
    /// The capture log.
    Log,
    /// The items.
    Items,
    /// The knowledge pages.
    Pages,
    /// The change history.
    History,
    /// The settings.
    Settings,
    /// The API clients: every named caller of the HTTP API.
    Clients,
    /// The collector settings: what each desktop collector reads.
    Collector,
    /// The secrets: every stored secret's name and ages.
    Secrets,
    /// The plugins: every plugin in `plugins.dir` with its state.
    Plugins,
    /// The AI connections: every provider's state and trust, the one page
    /// (the old trust page redirects here).
    Ai,
    /// The AI tasks: "Who does what" — one row per role, its chain and its
    /// thinking budget.
    Tasks,
    /// The usage page: what the model calls cost and how many there were.
    Usage,
}

impl Nav {
    /// The bottom bar's four links on a phone, in order: Home, Chat,
    /// Inbox, Items — the fifth place, More, opens the sheet.
    pub const BAR: &[Nav] = &[Nav::Status, Nav::Chat, Nav::Inbox, Nav::Items];

    /// The side menu's first group, in order: Home (was Status), Chat,
    /// Inbox, Items, Pages.
    pub const FIRST: &[Nav] = &[Nav::Status, Nav::Chat, Nav::Inbox, Nav::Items, Nav::Pages];

    /// The side menu's second group, in order: History, Log, Settings.
    pub const SECOND: &[Nav] = &[Nav::History, Nav::Log, Nav::Settings];

    /// The settings area's pages, in order: the general settings page
    /// first — its link reads "All settings" there — then the area's own pages,
    /// the AI connections and AI tasks and the usage page last.
    /// On a page of the area they stand indented under Settings as their own
    /// [`area_nav`], and nowhere else.
    pub const SETTINGS_AREA: &[Nav] = &[
        Nav::Settings,
        Nav::Clients,
        Nav::Collector,
        Nav::Secrets,
        Nav::Plugins,
        Nav::Ai,
        Nav::Tasks,
        Nav::Usage,
    ];

    /// The link text: the status page's entry reads "Home" — the page's
    /// own `h1` keeps "Status" until.
    pub fn label(self) -> &'static str {
        match self {
            Self::Status => "Home",
            Self::Chat => "Chat",
            Self::Inbox => "Inbox",
            Self::Log => "Log",
            Self::Items => "Items",
            Self::Pages => "Pages",
            Self::History => "History",
            Self::Settings => "Settings",
            Self::Clients => "Clients",
            Self::Collector => "Collector",
            Self::Secrets => "Secrets",
            Self::Plugins => "Plugins",
            Self::Ai => "AI connections",
            Self::Tasks => "AI tasks",
            Self::Usage => "Usage",
        }
    }

    /// The href the link points at.
    pub fn href(self) -> &'static str {
        match self {
            Self::Status => "/",
            Self::Chat => "/chat",
            Self::Inbox => "/inbox",
            Self::Log => "/log",
            Self::Items => "/items",
            Self::Pages => "/pages",
            Self::History => "/history",
            Self::Settings => "/settings",
            Self::Clients => "/clients",
            Self::Collector => "/collector",
            Self::Secrets => "/secrets",
            Self::Plugins => "/plugins",
            Self::Ai => "/ai",
            Self::Tasks => "/tasks",
            Self::Usage => "/usage",
        }
    }

    /// The area the entry belongs to: the settings area's pages
    /// answer [`Nav::Settings`], every other page `None`.
    pub fn area(self) -> Option<Nav> {
        match self {
            Self::Settings
            | Self::Clients
            | Self::Collector
            | Self::Secrets
            | Self::Plugins
            | Self::Ai
            | Self::Tasks
            | Self::Usage => Some(Self::Settings),
            Self::Status
            | Self::Chat
            | Self::Inbox
            | Self::Log
            | Self::Items
            | Self::Pages
            | Self::History => None,
        }
    }

    /// The entry's text in the settings area's nav: the general settings page
    /// reads "All settings" there — the section named "General" would read the
    /// same word — every other entry its own name.
    pub fn area_label(self) -> &'static str {
        match self {
            Self::Settings => "All settings",
            _ => self.label(),
        }
    }

    /// The entry's icon: one from [`icons`], by the enum's match. The
    /// settings area's own links stand text-only in the area's nav, so they
    /// carry no icon.
    pub fn icon(self) -> Markup {
        match self {
            Self::Status => icons::home(),
            Self::Chat => icons::chat(),
            Self::Inbox => icons::inbox(),
            Self::Items => icons::items(),
            Self::Pages => icons::pages(),
            Self::History => icons::history(),
            Self::Log => icons::log(),
            Self::Settings => icons::settings(),
            Self::Clients
            | Self::Collector
            | Self::Secrets
            | Self::Plugins
            | Self::Ai
            | Self::Tasks
            | Self::Usage => Markup::default(),
        }
    }
}

/// Whether `active` stands on a page of the settings area.
fn in_settings_area(active: Option<Nav>) -> bool {
    active.and_then(Nav::area) == Some(Nav::Settings)
}

/// Whether the active page lives in the More sheet: Pages, History,
/// Log and every page of the settings area — the More button takes the
/// current-page look then.
fn in_sheet(active: Option<Nav>) -> bool {
    in_settings_area(active)
        || matches!(
            active,
            Some(Nav::Pages) | Some(Nav::History) | Some(Nav::Log)
        )
}

/// The side menu: one markup for both widths. The group carries the
/// bar's four links, the More button and the sheet; from 60rem up the button
/// hides and the sheet stands in place as the rest of the column.
pub(super) fn side_nav(ctx: &super::Ctx, active: Option<Nav>) -> Markup {
    html! {
        nav class="side" aria-label="Main" {
            div class="nav-group" {
                @for entry in Nav::BAR {
                    (link(*entry, active, ctx))
                }
                (more_button(active))
                (sheet(ctx, active))
            }
        }
    }
}

/// One link of the menu: the icon and the word, and — for the Inbox —
/// its count ([`nav_count`]) when something waits. The area's door carries
/// `aria-current="true"` and the page's own link `aria-current="page"`, as
/// before the frame.
fn link(entry: Nav, active: Option<Nav>, ctx: &super::Ctx) -> Markup {
    let in_area = active.and_then(Nav::area);
    html! {
        @if in_area == Some(entry) {
            a href=(entry.href()) aria-current="true" { (link_body(entry, ctx)) }
        } @else if active == Some(entry) {
            a href=(entry.href()) aria-current="page" { (link_body(entry, ctx)) }
        } @else {
            a href=(entry.href()) { (link_body(entry, ctx)) }
        }
    }
}

/// The link's content: the icon, then the word, then — for the Inbox — the
/// count when something waits; nothing stands there at zero.
fn link_body(entry: Nav, ctx: &super::Ctx) -> Markup {
    html! {
        (entry.icon())(entry.label())
        @if entry == Nav::Inbox {
            (nav_count(ctx.waiting))
        }
    }
}

/// The Inbox link's count: the badge after the word, with a visually
/// hidden "waiting" for screen readers. Nothing at `None` or at zero; the word
/// comes from [`count_word`], the same as the inbox page's title. The total
/// includes the hidden cards, because `/inbox` shows a line for each:
/// never a breakdown, never a number of sensitive ones.
fn nav_count(waiting: Option<u32>) -> Markup {
    let Some(count) = waiting.filter(|count| *count > 0) else {
        return Markup::default();
    };
    let shown = count_word(count);
    html! {
        span class="nav-count" { (shown) span class="nav-count-word" { "waiting" } }
    }
}

/// The word a count shows: the number itself up to 99
/// and "99+" above it — the menu's badge and the inbox page's title show the
/// same word.
pub(super) fn count_word(count: u32) -> String {
    if count > 99 {
        "99+".to_string()
    } else {
        count.to_string()
    }
}

/// The settings area's nav: its own `nav` with `aria-label="Settings"`,
/// the area's entries in order, the page's own link carrying
/// `aria-current="page"`. Nothing at all outside the area.
fn area_nav(active: Option<Nav>) -> Markup {
    if !in_settings_area(active) {
        return Markup::default();
    }
    html! {
        nav class="nav-area" aria-label="Settings" {
            @for entry in Nav::SETTINGS_AREA {
                @if active == Some(*entry) {
                    a href=(entry.href()) aria-current="page" { (entry.area_label()) }
                } @else {
                    a href=(entry.href()) { (entry.area_label()) }
                }
            }
        }
    }
}

/// The More button: the phone bar's fifth place, opening the sheet
/// with the browser's own popover mechanism — `popovertarget` names the sheet,
/// no script. When the page the user stands on lives in the sheet, the button
/// takes the current-page look as its own class.
fn more_button(active: Option<Nav>) -> Markup {
    let classes = if in_sheet(active) {
        "btn btn-small btn-quiet nav-more is-current"
    } else {
        "btn btn-small btn-quiet nav-more"
    };
    html! {
        button type="button" class=(classes) popovertarget="more-sheet" {
            (icons::more())("More")
        }
    }
}

/// The More sheet: the popover element — Pages first, then the inner
/// group with History, Log, Settings and the area's nav, Log out last. The
/// browser's popover opens it from the More button and closes it on light
/// dismiss and Escape; no script. A list of links, not a dialog.
fn sheet(ctx: &super::Ctx, active: Option<Nav>) -> Markup {
    html! {
        div popover id="more-sheet" class="nav-sheet" {
            (link(Nav::Pages, active, ctx))
            div class="nav-group" {
                @for entry in Nav::SECOND {
                    (link(*entry, active, ctx))
                    @if *entry == Nav::Settings && in_settings_area(active) {
                        (area_nav(active))
                    }
                }
            }
            (logout_form(ctx))
        }
    }
}

/// The Log out form: the sheet's last entry, after the inner group,
/// its button wearing the door-and-arrow icon. Nothing at all
/// for the anonymous pages.
fn logout_form(ctx: &super::Ctx) -> Markup {
    let Some(session) = &ctx.session else {
        return Markup::default();
    };
    html! {
        form method="post" action="/logout" class="nav-session nav-logout" {
            input type="hidden" name="csrf" value=(session.csrf);
            button type="submit" class="btn btn-small btn-quiet" {
                (icons::logout())("Log out")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The count's look: nothing at `None` or zero; the number itself
    /// up to 99 and "99+" above it, each with the hidden "waiting" word.
    #[test]
    fn the_count_shows_nothing_at_zero_and_99_plus_above() {
        assert_eq!(nav_count(None).into_string(), "");
        assert_eq!(nav_count(Some(0)).into_string(), "");
        assert_eq!(
            nav_count(Some(3)).into_string(),
            "<span class=\"nav-count\">3<span class=\"nav-count-word\">waiting</span></span>"
        );
        assert!(nav_count(Some(99)).into_string().contains(">99<"));
        assert!(nav_count(Some(100)).into_string().contains(">99+<"));
    }
}
