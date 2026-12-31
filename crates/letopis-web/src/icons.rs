//! The user's icons: the one place SVG lives. Each icon is 20 px,
//! `stroke="currentColor"` 1.75 wide with round ends and no fill, so a
//! stylesheet's `color` tints it and none carries a fill of its own; the
//! markup is `aria-hidden` — the message's hidden word says what it means.
//! Later units add theirs here.

use maud::{Markup, html};

/// The check: something succeeded.
#[must_use]
pub fn check() -> Markup {
    frame(html! {
        path d="M4 10.5 L8.5 15 L16 6" {}
    })
}

/// The alert circle: something failed.
#[must_use]
pub fn alert_circle() -> Markup {
    frame(html! {
        circle cx="10" cy="10" r="7.5" {}
        path d="M10 5.75 V10.75" {}
        path d="M10 13.9 V14" {}
    })
}

/// The alert triangle: something needs attention.
#[must_use]
pub fn alert_triangle() -> Markup {
    frame(html! {
        path d="M10 3 L18 17 H2 Z" {}
        path d="M10 8 V12" {}
        path d="M10 14.2 V14.3" {}
    })
}

/// The info: a note.
#[must_use]
pub fn info() -> Markup {
    frame(html! {
        circle cx="10" cy="10" r="7.5" {}
        path d="M10 9 V13.5" {}
        path d="M10 6.7 V6.8" {}
    })
}

/// The brand mark: the rounded square with the letter L, as the
/// favicon draws it — the header's mark beside the word "Letopis".
#[must_use]
pub fn brand() -> Markup {
    frame(html! {
        rect x="2.5" y="2.5" width="15" height="15" rx="4" {}
        path d="M8 6.5 V13.5 H13" {}
    })
}

/// The house: the status page, which the menu reads "Home".
#[must_use]
pub fn home() -> Markup {
    frame(html! {
        path d="M3.5 9.5 L10 4 L16.5 9.5" {}
        path d="M5.5 8.5 V16 H14.5 V8.5" {}
        path d="M8.5 16 V12 H11.5 V16" {}
    })
}

/// The speech bubble: the chat.
#[must_use]
pub fn chat() -> Markup {
    frame(html! {
        path d="M3.5 4.5 H16.5 V13 H9 L5.5 16.5 V13 H3.5 Z" {}
    })
}

/// The tray: the inbox.
#[must_use]
pub fn inbox() -> Markup {
    frame(html! {
        path d="M2.5 12.5 H6.75 L8.25 15 H11.75 L13.25 12.5 H17.5" {}
        path d="M2.5 12.5 L5.25 4.5 H14.75 L17.5 12.5" {}
    })
}

/// The stacked layers: the items.
#[must_use]
pub fn items() -> Markup {
    frame(html! {
        path d="M10 3.5 L17 7.25 L10 11 L3 7.25 Z" {}
        path d="M3 11 L10 14.75 L17 11" {}
    })
}

/// The page: the knowledge pages.
#[must_use]
pub fn pages() -> Markup {
    frame(html! {
        path d="M5 3.5 H12.5 L16 7 V16.5 H5 Z" {}
        path d="M12.5 3.5 V7 H16" {}
    })
}

/// The clock: the change history.
#[must_use]
pub fn history() -> Markup {
    frame(html! {
        circle cx="10" cy="10" r="6.75" {}
        path d="M10 6.25 V10 L12.75 11.75" {}
    })
}

/// The list: the capture log.
#[must_use]
pub fn log() -> Markup {
    frame(html! {
        path d="M7.5 5.5 H16.5" {}
        path d="M7.5 10 H16.5" {}
        path d="M7.5 14.5 H16.5" {}
        path d="M3.75 5.5 H4.25" {}
        path d="M3.75 10 H4.25" {}
        path d="M3.75 14.5 H4.25" {}
    })
}

/// The gear: the settings.
#[must_use]
pub fn settings() -> Markup {
    frame(html! {
        circle cx="10" cy="10" r="3.25" {}
        path d="M10 2.75 V5.25" {}
        path d="M10 14.75 V17.25" {}
        path d="M2.75 10 H5.25" {}
        path d="M14.75 10 H17.25" {}
        path d="M4.87 4.87 L6.63 6.63" {}
        path d="M13.37 13.37 L15.13 15.13" {}
        path d="M15.13 4.87 L13.37 6.63" {}
        path d="M6.63 13.37 L4.87 15.13" {}
    })
}

/// The eye: the sensitive switch, whose words say the state.
#[must_use]
pub fn eye() -> Markup {
    frame(html! {
        path d="M2.75 10 C5 6.25 7.25 4.75 10 4.75 C12.75 4.75 15 6.25 17.25 10 C15 13.75 12.75 15.25 10 15.25 C7.25 15.25 5 13.75 2.75 10 Z" {}
        circle cx="10" cy="10" r="2.5" {}
    })
}

/// The eye with a line through it: the switch while sensitive data is hidden.
#[must_use]
pub fn eye_off() -> Markup {
    frame(html! {
        path d="M2.75 10 C5 6.25 7.25 4.75 10 4.75 C12.75 4.75 15 6.25 17.25 10 C15 13.75 12.75 15.25 10 15.25 C7.25 15.25 5 13.75 2.75 10 Z" {}
        circle cx="10" cy="10" r="2.5" {}
        path d="M3.25 3.25 L16.75 16.75" {}
    })
}

/// The open door with the arrow leaving it: Log out.
#[must_use]
pub fn logout() -> Markup {
    frame(html! {
        path d="M8.5 3.5 H4.5 V16.5 H8.5" {}
        path d="M9.5 10 H16.5" {}
        path d="M13.5 7 L16.5 10 L13.5 13" {}
    })
}

/// The three dots: More — the phone bar's fifth place, which opens the More
/// sheet. Three filled circles — the weight of the frame's strokes,
/// not hairlines — `currentColor` and no stroke of their own.
#[must_use]
pub fn more() -> Markup {
    frame(html! {
        circle cx="4" cy="10" r="1.75" fill="currentColor" stroke="none" {}
        circle cx="10" cy="10" r="1.75" fill="currentColor" stroke="none" {}
        circle cx="16" cy="10" r="1.75" fill="currentColor" stroke="none" {}
    })
}

/// The shared SVG frame around one icon's shapes: 20 px, `currentColor`
/// stroke, round ends and joins, no fill, hidden from assistive technology.
fn frame(shapes: Markup) -> Markup {
    html! {
        svg width="20" height="20" viewBox="0 0 20 20" fill="none" stroke="currentColor"
            stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"
            aria-hidden="true" focusable="false" {
            (shapes)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The More dots: three filled circles, currentColor
    /// and no stroke — the weight of the frame's strokes, not hairlines.
    #[test]
    fn the_more_icon_is_three_filled_circles() {
        let svg = more().into_string();
        assert_eq!(svg.matches("<circle").count(), 3, "{svg}");
        assert_eq!(svg.matches("fill=\"currentColor\"").count(), 3, "{svg}");
        assert_eq!(svg.matches("stroke=\"none\"").count(), 3, "{svg}");
        assert_eq!(svg.matches("r=\"1.75\"").count(), 3, "{svg}");
        assert!(!svg.contains("<path"), "{svg}");
    }
}
