//! The static assets: the stylesheet and the script line, embedded at build time
//! and served from `/static/{name}`. Only the names in [`ASSETS`] exist; anything
//! else 404s.

use axum::extract::Path;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};

/// The stylesheet: the nine parts in `assets/css/`, joined in serve order into
/// the one body served as `app.css`. Tokens first, then the page shell, the
/// shared controls and messages, the lists, the page rules, and the chat and
/// collector pages last.
pub const APP_CSS: &str = concat!(
    include_str!("../assets/css/tokens.css"),
    include_str!("../assets/css/base.css"),
    include_str!("../assets/css/frame.css"),
    include_str!("../assets/css/controls.css"),
    include_str!("../assets/css/messages.css"),
    include_str!("../assets/css/lists.css"),
    include_str!("../assets/css/pages.css"),
    include_str!("../assets/css/chat.css"),
    include_str!("../assets/css/collector.css"),
);

/// The embedded assets: `(name, content type, body)`, in serve order.
pub const ASSETS: &[(&str, &str, &str)] = &[
    ("app.css", "text/css", APP_CSS),
    (
        "app.js",
        "text/javascript",
        include_str!("../assets/app.js"),
    ),
    (
        "clipboard.js",
        "text/javascript",
        include_str!("../assets/clipboard.js"),
    ),
    (
        "chat.js",
        "text/javascript",
        include_str!("../assets/chat.js"),
    ),
    (
        "chat-mic.js",
        "text/javascript",
        include_str!("../assets/chat-mic.js"),
    ),
    (
        "chat-send.js",
        "text/javascript",
        include_str!("../assets/chat-send.js"),
    ),
    (
        "chat-keyboard.js",
        "text/javascript",
        include_str!("../assets/chat-keyboard.js"),
    ),
    (
        "chat-icons.js",
        "text/javascript",
        include_str!("../assets/chat-icons.js"),
    ),
    (
        "chat-days.js",
        "text/javascript",
        include_str!("../assets/chat-days.js"),
    ),
    (
        "chat-older.js",
        "text/javascript",
        include_str!("../assets/chat-older.js"),
    ),
    (
        "restart.js",
        "text/javascript",
        include_str!("../assets/restart.js"),
    ),
    (
        "collector.js",
        "text/javascript",
        include_str!("../assets/collector.js"),
    ),
];

/// The favicon mark, embedded at build time: a rounded square with the letter
/// L as a path. Its own filled background keeps it readable on a light and on
/// a dark tab bar.
const FAVICON: &str = include_str!("../assets/favicon.svg");

/// `GET /favicon.ico`: the embedded SVG mark as `image/svg+xml`, cached for a
/// day. Not in [`ASSETS`]: the browser asks for this one path by itself, and
/// the route sits in the public router so no session is needed.
pub async fn favicon() -> Response {
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "image/svg+xml"),
            (header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        FAVICON,
    )
        .into_response()
}

/// `GET /static/{name}`: the named asset with `Cache-Control: no-cache`, or 404.
pub async fn asset(Path(name): Path<String>) -> Response {
    match ASSETS.iter().find(|(asset, _, _)| *asset == name) {
        Some((_, content_type, body)) => (
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, *content_type),
                (header::CACHE_CONTROL, "no-cache"),
            ],
            *body,
        )
            .into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    /// The nine parts as their own files, in serve order; the first is the tokens.
    const PARTS: &[(&str, &str)] = &[
        ("tokens", include_str!("../assets/css/tokens.css")),
        ("base", include_str!("../assets/css/base.css")),
        ("frame", include_str!("../assets/css/frame.css")),
        ("controls", include_str!("../assets/css/controls.css")),
        ("messages", include_str!("../assets/css/messages.css")),
        ("lists", include_str!("../assets/css/lists.css")),
        ("pages", include_str!("../assets/css/pages.css")),
        ("chat", include_str!("../assets/css/chat.css")),
        ("collector", include_str!("../assets/css/collector.css")),
    ];

    /// `#rrggbb` as bytes; `None` for anything else.
    fn parse_rgb(hex: &str) -> Option<[u8; 3]> {
        if hex.len() != 6 {
            return None;
        }
        Some([
            u8::from_str_radix(&hex[0..2], 16).ok()?,
            u8::from_str_radix(&hex[2..4], 16).ok()?,
            u8::from_str_radix(&hex[4..6], 16).ok()?,
        ])
    }

    /// The colour tokens of one palette section, in file order: only declarations
    /// whose value is a `#rrggbb` hex count (the spacing, radius, type and motion
    /// tokens are defined once, in the light palette).
    fn colour_tokens(palette: &str) -> Vec<(&str, [u8; 3])> {
        palette
            .lines()
            .filter_map(|line| {
                let (name, value) = line.trim().split_once(':')?;
                let hex = value
                    .trim()
                    .trim_end_matches(';')
                    .trim()
                    .strip_prefix('#')?;
                Some((name.trim(), parse_rgb(hex)?))
            })
            .collect()
    }

    /// The light and dark palette sections of `tokens.css`, split at the media
    /// query; empty when the file holds no dark palette.
    fn palettes() -> (&'static str, &'static str) {
        match PARTS[0].1.split_once("@media") {
            Some((light, dark)) => (light, dark),
            None => ("", ""),
        }
    }

    /// The relative luminance of an sRGB colour (WCAG).
    fn luminance([r, g, b]: [u8; 3]) -> f64 {
        let channel = |value: u8| {
            let c = f64::from(value) / 255.0;
            if c <= 0.03928 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b)
    }

    /// The WCAG contrast ratio of two colours: (L1 + 0.05) / (L2 + 0.05).
    fn contrast(a: [u8; 3], b: [u8; 3]) -> f64 {
        let (la, lb) = (luminance(a), luminance(b));
        let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
        (hi + 0.05) / (lo + 0.05)
    }

    /// 0. The joined body is exactly the parts in order: the join drops
    ///    nothing, duplicates nothing and reorders nothing.
    #[test]
    fn the_joined_sheet_is_the_parts_in_order() {
        let joined: String = PARTS.iter().map(|(_, body)| *body).collect();
        assert_eq!(joined, super::APP_CSS, "APP_CSS is the parts joined");
    }

    /// 1. No part outside the tokens writes a colour of its own: no hex, no
    ///    `rgb(`, no `rgba(`, no `hsl(`, no `hsla(`, no `oklch(`, no `color(`.
    ///    The `#` of an id selector (`#messages`, `#mic`) is not followed by hex
    ///    digits, so it does not count.
    #[test]
    fn no_colour_is_written_outside_the_tokens() {
        for (name, part) in PARTS.iter().skip(1) {
            assert!(!part.contains("rgb("), "{name} writes an rgb() colour");
            assert!(!part.contains("rgba("), "{name} writes an rgba() colour");
            assert!(!part.contains("hsl("), "{name} writes an hsl() colour");
            assert!(!part.contains("hsla("), "{name} writes an hsla() colour");
            assert!(!part.contains("oklch("), "{name} writes an oklch() colour");
            assert!(!part.contains("color("), "{name} writes a color() colour");
            for (at, _) in part.match_indices('#') {
                let hex_digits = part[at + 1..]
                    .chars()
                    .take_while(|c| c.is_ascii_hexdigit())
                    .count();
                assert!(
                    !matches!(hex_digits, 3 | 4 | 6 | 8),
                    "{name} writes a hex colour at byte {at}"
                );
            }
        }
    }

    /// 2. Both palettes define the same colour names (only the
    ///    tokens whose value starts with `#`; the rest are defined once).
    #[test]
    fn both_palettes_define_the_same_names() {
        let (light, dark) = palettes();
        let light_names: Vec<&str> = colour_tokens(light)
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        let dark_names: Vec<&str> = colour_tokens(dark)
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        assert!(!light_names.is_empty(), "the light palette defines colours");
        assert_eq!(
            light_names, dark_names,
            "both palettes define the same names"
        );
    }

    /// 3. Every palette carries enough contrast (WCAG): the text, muted, accent
    ///    and status colours at 4.5 on `--bg`, `--surface` and `--sunken`; each
    ///    status colour on its own soft colour and the on-colours on their fills
    ///    at 4.5; the control borders at 3 on `--bg` and `--surface`.
    #[test]
    fn the_palettes_have_enough_contrast() {
        let (light, dark) = palettes();
        for (palette_name, palette) in [("light", light), ("dark", dark)] {
            let colours: BTreeMap<&str, [u8; 3]> = colour_tokens(palette).into_iter().collect();
            for token in [
                "--bg",
                "--surface",
                "--sunken",
                "--text",
                "--muted",
                "--accent",
                "--ok",
                "--ok-soft",
                "--warn",
                "--warn-soft",
                "--bad",
                "--bad-soft",
                "--control",
                "--on-accent",
                "--on-bad",
            ] {
                assert!(
                    colours.contains_key(token),
                    "{palette_name} defines {token}"
                );
            }
            let get = |token: &str| colours.get(token).copied().unwrap_or([0, 0, 0]);
            for fg in ["--text", "--muted", "--accent", "--ok", "--warn", "--bad"] {
                for bg in ["--bg", "--surface", "--sunken"] {
                    let ratio = contrast(get(fg), get(bg));
                    assert!(ratio >= 4.5, "{palette_name}: {fg} on {bg} is {ratio:.2}");
                }
            }
            for (fg, bg) in [
                ("--ok", "--ok-soft"),
                ("--warn", "--warn-soft"),
                ("--bad", "--bad-soft"),
                ("--on-accent", "--accent"),
                ("--on-bad", "--bad"),
            ] {
                let ratio = contrast(get(fg), get(bg));
                assert!(ratio >= 4.5, "{palette_name}: {fg} on {bg} is {ratio:.2}");
            }
            for bg in ["--bg", "--surface"] {
                let ratio = contrast(get("--control"), get(bg));
                assert!(
                    ratio >= 3.0,
                    "{palette_name}: --control on {bg} is {ratio:.2}"
                );
            }
        }
    }

    /// 4. Every token any part reads is defined: in `tokens.css`, or one of the
    ///    two the scripts set on the root (`--chat-top`, `--chat-height`).
    #[test]
    fn every_used_token_is_defined() {
        let defined: Vec<&str> = PARTS[0]
            .1
            .lines()
            .filter_map(|line| line.trim().split_once(':'))
            .map(|(name, _)| name.trim())
            .filter(|name| name.starts_with("--"))
            .collect();
        let mut used: Vec<String> = Vec::new();
        for (_, part) in PARTS {
            let mut rest = *part;
            while let Some((_, tail)) = rest.split_once("var(--") {
                let name: String = tail
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
                    .collect();
                used.push(name);
                rest = tail;
            }
        }
        assert!(!used.is_empty(), "the parts read tokens");
        for name in &used {
            let full = format!("--{name}");
            let set_by_script = name == "chat-top" || name == "chat-height";
            assert!(
                defined.contains(&full.as_str()) || set_by_script,
                "{full} is used but never defined"
            );
        }
    }

    /// The sheet without its comments: the comments may hold braces and words
    /// the parsed rules must never see (the same rule as the served-sheet tests
    /// in `tests/web.rs`).
    fn without_comments(sheet: &str) -> String {
        let mut out = String::with_capacity(sheet.len());
        let mut rest = sheet;
        loop {
            let Some(start) = rest.find("/*") else {
                out.push_str(rest);
                break;
            };
            out.push_str(&rest[..start]);
            match rest[start..].find("*/") {
                Some(end) => rest = &rest[start + end + 2..],
                None => break,
            }
        }
        out
    }

    /// One leaf rule: the condition it stands under — an `@media` or an
    /// `@container` block's (empty at the top level), its selector list and
    /// its body.
    struct Rule<'a> {
        media: &'a str,
        selector: &'a str,
        body: &'a str,
    }

    /// The leaf rules of a comment-free sheet: every `{ … }` that holds no
    /// nested brace, in order; `@media` and `@container` wrappers are stepped
    /// into, so their rules carry the wrapper's condition.
    fn leaf_rules(sheet: &str) -> Vec<Rule<'_>> {
        let mut rules = Vec::new();
        walk(sheet, "", &mut rules);
        rules
    }

    fn walk<'a>(block: &'a str, media: &'a str, rules: &mut Vec<Rule<'a>>) {
        let mut scan = 0;
        while let Some(offset) = block[scan..].find('{') {
            let open = scan + offset;
            let Some(close) = matching_brace(block, open) else {
                break;
            };
            let selector = block[scan..open].trim();
            let body = &block[open + 1..close];
            if body.contains('{') {
                // An `@media` condition loses its keyword; an `@container`
                // keeps it, so the two are never mistaken for each other.
                let condition = match media {
                    "" => selector
                        .strip_prefix("@media")
                        .map(str::trim)
                        .unwrap_or(selector),
                    inherited => inherited,
                };
                walk(body, condition, rules);
            } else {
                rules.push(Rule {
                    media,
                    selector,
                    body,
                });
            }
            scan = close + 1;
        }
    }

    /// The index of the `}` matching the `{` at `open`, or `None` when the sheet
    /// ends inside the block.
    fn matching_brace(sheet: &str, open: usize) -> Option<usize> {
        let mut depth = 0;
        let mut i = open;
        while let Some(offset) = sheet[i..].find(['{', '}']) {
            i += offset;
            if sheet[i..].starts_with('{') {
                depth += 1;
            } else {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            i += 1;
        }
        None
    }

    /// The value of `property` in the last rule under `media` that declares
    /// `selector`: a selector list counts for each of its parts, and the last
    /// declaration wins, as in a browser. `None` when nothing declares it.
    fn declared<'a>(
        sheet: &'a str,
        media: &str,
        selector: &str,
        property: &str,
    ) -> Option<&'a str> {
        let mut found = None;
        for rule in leaf_rules(sheet) {
            if rule.media != media {
                continue;
            }
            if !rule.selector.split(',').any(|one| one.trim() == selector) {
                continue;
            }
            for declaration in rule.body.split(';') {
                let declaration = declaration.trim();
                if let Some((name, value)) = declaration.split_once(':')
                    && name.trim() == property
                {
                    found = Some(value.trim());
                }
            }
        }
        found
    }

    /// 5. The button component and every state: the size and the
    ///    four variants, hover, active, focus-visible, disabled, the busy
    ///    spinner inside the left padding, the small row button, the coarse
    ///    pointer's minimum and the placeholder at full strength. Whole values.
    #[test]
    fn the_button_has_every_state() {
        let sheet = without_comments(PARTS[3].1);
        // The component: one component on `button` and `.btn` alike.
        assert_eq!(declared(&sheet, "", ".btn", "position"), Some("relative"));
        assert_eq!(declared(&sheet, "", ".btn", "min-height"), Some("2.5rem"));
        assert_eq!(declared(&sheet, "", ".btn", "padding"), Some("0 var(--s4)"));
        assert_eq!(declared(&sheet, "", ".btn", "font-weight"), Some("500"));
        // A link drawn as a button: the component
        // states the line off once, and base.css's `a` rule — which sets the
        // offset and the thickness only — cannot outrank it, so neither the
        // button nor its hover carries an underline.
        assert_eq!(
            declared(&sheet, "", ".btn", "text-decoration"),
            Some("none")
        );
        assert_eq!(
            declared(&without_comments(PARTS[1].1), "", "a", "text-decoration"),
            None
        );
        assert!(specificity(".btn") > specificity("a"));
        assert!(specificity(".btn:hover") > specificity("a:hover"));
        assert_eq!(
            declared(&sheet, "", ".btn", "border-radius"),
            Some("var(--r1)")
        );
        // The four variants.
        assert_eq!(
            declared(&sheet, "", ".btn-primary", "background"),
            Some("var(--accent)")
        );
        assert_eq!(
            declared(&sheet, "", ".btn-secondary", "border"),
            Some("1px solid var(--control)")
        );
        assert_eq!(
            declared(&sheet, "", ".btn-quiet", "border"),
            Some("1px solid transparent")
        );
        assert_eq!(
            declared(&sheet, "", ".btn-danger", "color"),
            Some("var(--bad)")
        );
        assert_eq!(
            declared(&sheet, "", ".btn-danger", "border"),
            Some("1px solid var(--bad)")
        );
        // Hover: the primary takes accent-hover, the others sink, quiet's
        // border shows on hover — and a disabled button does not change: the exclusion sits in `:where`, which adds no
        // weight.
        assert_eq!(
            declared(
                &sheet,
                "",
                ".btn-primary:hover:where(:not(:disabled))",
                "background"
            ),
            Some("var(--accent-hover)")
        );
        assert_eq!(
            declared(
                &sheet,
                "",
                ".btn:hover:not(.btn-primary):where(:not(:disabled))",
                "background"
            ),
            Some("var(--sunken)")
        );
        assert_eq!(
            declared(
                &sheet,
                "",
                ".btn-quiet:hover:where(:not(:disabled))",
                "border-color"
            ),
            Some("var(--control)")
        );
        // Active: nothing moves, one step darker from the token.
        let pressed = declared(
            &sheet,
            "",
            ".btn-primary:active:where(:not(:disabled))",
            "background",
        );
        assert!(
            pressed.is_some_and(
                |value| value.contains("color-mix(") && value.contains("var(--accent-hover)")
            ),
            "{pressed:?}"
        );
        let sunk = declared(
            &sheet,
            "",
            ".btn:hover:not(.btn-primary):where(:not(:disabled)):active",
            "background",
        );
        assert!(
            sunk.is_some_and(
                |value| value.contains("color-mix(") && value.contains("var(--sunken)")
            ),
            "{sunk:?}"
        );
        // Focus: one outline on every focusable thing, keyboard focus only.
        assert_eq!(
            declared(&sheet, "", ":focus-visible", "outline"),
            Some("2px solid var(--accent)")
        );
        assert_eq!(
            declared(&sheet, "", ":focus-visible", "outline-offset"),
            Some("2px")
        );
        // Disabled and aria-disabled: dimmed, never clickable.
        assert_eq!(
            declared(&sheet, "", "button[aria-disabled=\"true\"]", "opacity"),
            Some("0.55")
        );
        assert_eq!(
            declared(
                &sheet,
                "",
                "button[aria-disabled=\"true\"]",
                "pointer-events"
            ),
            Some("none")
        );
        // A natively disabled button keeps its tooltip:
        // no `pointer-events: none`, the cursor says it instead.
        assert_eq!(
            declared(&sheet, "", "button:disabled", "cursor"),
            Some("not-allowed")
        );
        assert!(
            declared(&sheet, "", "button:disabled", "pointer-events").is_none(),
            "the disabled button keeps its pointer, so its tooltip shows"
        );
        // Busy: the spinner is absolutely positioned, so it takes no width.
        assert_eq!(
            declared(&sheet, "", "button[aria-busy=\"true\"]::before", "position"),
            Some("absolute")
        );
        // The ring starts 1 px from the edge, so it never meets the label — on either size.
        assert_eq!(
            declared(&sheet, "", "button[aria-busy=\"true\"]::before", "left"),
            Some("1px")
        );
        // The spinner is 0.75 rem including its border,
        // and the small row button's spinner is 0.625 rem.
        assert_eq!(
            declared(
                &sheet,
                "",
                "button[aria-busy=\"true\"]::before",
                "box-sizing"
            ),
            Some("border-box")
        );
        assert_eq!(
            declared(&sheet, "", "button[aria-busy=\"true\"]::before", "width"),
            Some("0.75rem")
        );
        assert_eq!(
            declared(
                &sheet,
                "",
                ".btn-small[aria-busy=\"true\"]::before",
                "width"
            ),
            Some("0.625rem")
        );
        assert_eq!(
            declared(
                &sheet,
                "",
                "button[aria-busy=\"true\"]::before",
                "border-radius"
            ),
            Some("50%")
        );
        assert_eq!(
            declared(
                &sheet,
                "",
                "button[aria-busy=\"true\"]::before",
                "animation"
            ),
            Some("btn-spin 0.8s linear infinite")
        );
        // Sizes: the small row button and the coarse pointer's minimum.
        assert_eq!(
            declared(&sheet, "", ".btn-small", "min-height"),
            Some("2rem")
        );
        assert_eq!(
            declared(&sheet, "(pointer: coarse)", ".btn", "min-height"),
            Some("2.75rem")
        );
        assert_eq!(
            declared(&sheet, "(pointer: coarse)", ".btn-small", "min-height"),
            Some("2.75rem")
        );
        // On a coarse pointer the inputs and selects are 2.75 rem too, so a row of controls lines up.
        assert_eq!(
            declared(
                &sheet,
                "(pointer: coarse)",
                "form input:not([type=\"hidden\"])",
                "min-height"
            ),
            Some("2.75rem")
        );
        assert_eq!(
            declared(&sheet, "(pointer: coarse)", "form select", "min-height"),
            Some("2.75rem")
        );
        // Inputs and selects take the button's height, and the placeholder
        // keeps the muted token at full strength.
        assert_eq!(
            declared(
                &sheet,
                "",
                "form input:not([type=\"hidden\"])",
                "min-height"
            ),
            Some("2.5rem")
        );
        assert_eq!(
            declared(&sheet, "", "input::placeholder", "color"),
            Some("var(--muted)")
        );
        assert_eq!(
            declared(&sheet, "", "input::placeholder", "opacity"),
            Some("1")
        );
        assert_eq!(
            declared(&sheet, "", "textarea::placeholder", "color"),
            Some("var(--muted)")
        );
        // The old copies are gone: nothing but the component styles a button
        // any more — the chat's own rules keep their flex and size only.
        for gone in [
            "form button[type=\"submit\"]",
            "nav.nav form button[type=\"submit\"]",
            ".row-undo button[type=\"submit\"]",
            "form button.secondary",
        ] {
            assert!(
                declared(&sheet, "", gone, "border").is_none(),
                "{gone} still styles a button"
            );
        }
        let chat = without_comments(PARTS[7].1);
        for gone in [
            ".chat-form button[type=\"submit\"]",
            ".chat-button",
            ".chat-unsent-row button",
        ] {
            assert!(
                declared(&chat, "", gone, "border").is_none(),
                "{gone} still styles a button"
            );
        }
    }

    /// 6. Motion is off when reduced: under
    ///    `prefers-reduced-motion: reduce` the one rule over exactly
    ///    `*, *::before, *::after` stops transitions and animations with
    ///    `!important` — `*` alone loses to `button` and does not reach
    ///    `::before`, and the busy button then shows the still ring.
    #[test]
    fn motion_is_off_when_reduced() {
        let sheet = without_comments(PARTS[3].1);
        let all = leaf_rules(&sheet);
        let rules: Vec<&Rule<'_>> = all
            .iter()
            .filter(|rule| rule.media == "(prefers-reduced-motion: reduce)")
            .collect();
        assert_eq!(rules.len(), 1, "the one reduced-motion rule");
        let selectors: Vec<&str> = rules[0].selector.split(',').map(str::trim).collect();
        assert_eq!(
            selectors,
            vec!["*", "*::before", "*::after"],
            "the exact list"
        );
        assert!(
            rules[0].body.contains("transition: none !important"),
            "transitions stop with !important"
        );
        assert!(
            rules[0].body.contains("animation: none !important"),
            "animations stop with !important"
        );
    }

    /// 7. Hidden things stay hidden: the sheet's one
    ///    `[hidden]` rule states `display: none !important` — a component's own
    ///    display would otherwise beat the browser's `[hidden]` and the hidden
    ///    "New messages" button would stand — and no part states the hidden
    ///    state again (`.chat-unsent[hidden]` is gone).
    #[test]
    fn hidden_things_stay_hidden() {
        let base = without_comments(PARTS[1].1);
        assert_eq!(
            declared(&base, "", "[hidden]", "display"),
            Some("none !important")
        );
        let chat = without_comments(PARTS[7].1);
        assert!(
            declared(&chat, "", ".chat-unsent[hidden]", "display").is_none(),
            "the chat states the hidden state again"
        );
    }

    /// The items list's search field: the
    /// one full-width field of the filter row, its own line at every width; on a
    /// phone Kind and Topic share one row below it — each half less the gap, so
    /// the row always wraps — and their selects fill their label with no
    /// minimum, winning over the shared `form.filters select` by specificity.
    /// The rules reach the form that carries the field, never the other rows.
    #[test]
    fn the_search_field_takes_its_own_line() {
        let controls = without_comments(PARTS[3].1);
        assert_eq!(
            declared(&controls, "", "form.filters label.filters-search", "flex"),
            Some("1 0 100%")
        );
        let phone = "form.filters:has(.filters-search) label:not(.filters-search):not(:has(input[type=\"checkbox\"]))";
        assert_eq!(
            declared(&controls, "(max-width: 40rem)", phone, "flex"),
            Some("1 1 calc(50% - var(--s3))"),
            "the two labels each take half less the gap, so the row wraps"
        );
        assert_eq!(
            declared(&controls, "(max-width: 40rem)", phone, "min-width"),
            Some("0")
        );
        let pick = "form.filters:has(.filters-search) select";
        assert_eq!(
            declared(&controls, "(max-width: 40rem)", pick, "width"),
            Some("100%"),
            "the select fills its label on a phone"
        );
        assert_eq!(
            declared(&controls, "(max-width: 40rem)", pick, "min-width"),
            Some("0"),
            "the 10rem minimum never pushes the row out"
        );
        assert!(
            specificity(pick) > specificity("form.filters select"),
            "the phone select rule wins over the shared one"
        );
        // The other filter rows keep their one-row wrap: nothing states a
        // flex basis for their labels outside the phone's items form.
        assert_eq!(
            declared(
                &controls,
                "(max-width: 40rem)",
                "form.filters label",
                "flex"
            ),
            None,
            "the shared filter row keeps its own wrap"
        );
    }

    /// 8. The check box labels stand on their own row:
    ///    the generic form rule is `display: flex`, so a submit never sticks
    ///    to the check box's words; the filter rows and the scope boxes keep
    ///    them beside the others — inline, at the button's height, with no
    ///    margin of their own.
    #[test]
    fn the_check_box_labels_stand_on_their_own_row() {
        let controls = without_comments(PARTS[3].1);
        for selector in [
            "form label:has(input[type=checkbox])",
            "form label:has(input[type=radio])",
        ] {
            assert_eq!(
                declared(&controls, "", selector, "display"),
                Some("flex"),
                "{selector} is a row of its own"
            );
        }
        assert_eq!(
            declared(
                &controls,
                "",
                "form.filters label:has(input[type=checkbox])",
                "display"
            ),
            Some("inline-flex")
        );
        assert_eq!(
            declared(
                &controls,
                "",
                "form.filters label:has(input[type=checkbox])",
                "min-height"
            ),
            Some("2.5rem")
        );
        assert_eq!(
            declared(
                &controls,
                "",
                "form.filters label:has(input[type=checkbox])",
                "margin"
            ),
            Some("0")
        );
        let pages = without_comments(PARTS[6].1);
        let selector = ".client-form .scope-boxes label";
        assert_eq!(
            declared(&pages, "", selector, "display"),
            Some("inline-flex"),
            "{selector} stays beside the others"
        );
        assert_eq!(
            declared(&pages, "", selector, "min-height"),
            Some("2.5rem"),
            "{selector} stands on the button's line"
        );
        assert_eq!(
            declared(&pages, "", selector, "margin"),
            Some("0"),
            "{selector} carries no margin of its own"
        );
        // the scope boxes stand one under the other
        // (4c), and the forms' buttons keep the width of their words and stand
        // left (4a) — the column's stretch would make them as wide as the
        // page, on a phone too.
        assert_eq!(
            declared(&pages, "", ".client-form .scope-boxes", "flex-direction"),
            Some("column"),
            "the boxes stack one under the other"
        );
        assert_eq!(
            declared(&pages, "", ".client-form .btn", "align-self"),
            Some("flex-start"),
            "the button keeps its words' width, left"
        );
        // the apply panel's own rules went with its tick
        // box — the panel is a link to the confirm page now, so nothing on any
        // page carries `.setting-apply`.
        assert_eq!(
            declared(&pages, "", ".setting-apply form", "display"),
            None,
            "the apply panel's rule is gone"
        );
        // the inbox card stands on the common surface —
        // the padding `--s3` like every other surface — and the list's indent
        // stops at its bullet; the `h3` is `--t-md` and the rename's "was:"
        // line stands on its own.
        assert_eq!(
            declared(&pages, "", ".inbox-card", "padding"),
            Some("var(--s3)"),
            "the card's padding"
        );
        assert_eq!(
            declared(&pages, "", ".inbox-card ul", "padding-left"),
            Some("var(--s4)"),
            "the list's indent beyond its bullet"
        );
        assert_eq!(
            declared(&pages, "", ".inbox-card h3", "font-size"),
            Some("var(--t-md)"),
            "the card's heading"
        );
        assert_eq!(
            declared(&pages, "", ".inbox-was", "display"),
            Some("block"),
            "the rename's was line stands alone"
        );
    }

    /// the review page's "The program" stands a step
    /// above the approve form — the closed part never sticks to the tick box.
    #[test]
    fn the_review_program_part_keeps_its_step_above_the_form() {
        let pages = without_comments(PARTS[6].1);
        assert_eq!(
            declared(&pages, "", "details.review-program", "margin-bottom"),
            Some("var(--s4)")
        );
    }

    /// 9. The recording mic keeps its own colours under the pointer and the
    ///    press: the component's hover and active would
    ///    sink it to pale grey, so it states `--bad` and `--on-bad` itself; and
    ///    the words and the seconds stand apart by a gap, since flex drops the
    ///    space between the two spans.
    #[test]
    fn the_recording_mic_keeps_its_colours_and_its_gap() {
        let chat = without_comments(PARTS[7].1);
        for state in [":hover", ":active", ":hover:active"] {
            let selector = format!(".chat-form button.recording{state}");
            assert_eq!(
                declared(&chat, "", &selector, "background"),
                Some("var(--bad)"),
                "{selector} keeps the bad fill"
            );
            assert_eq!(
                declared(&chat, "", &selector, "color"),
                Some("var(--on-bad)"),
                "{selector} keeps its own text"
            );
        }
        assert_eq!(
            declared(&chat, "", ".chat-form button#mic", "gap"),
            Some("var(--s2)"),
            "the seconds stand apart from the words"
        );
        // Idle, the empty seconds span leaves the row,
        // so the word stands in the middle.
        assert_eq!(
            declared(&chat, "", "#rec-seconds:empty", "display"),
            Some("none"),
            "the empty seconds span leaves the flex row"
        );
    }

    /// the chat form wraps — the text area's basis 16 rem keeps
    /// the box wide at doubled text, the buttons moving under it when there is
    /// no room; the phone's own row (600 px and below) stands unchanged.
    #[test]
    fn the_chat_form_wraps_so_the_box_never_squeezes() {
        let chat = without_comments(PARTS[7].1);
        assert_eq!(declared(&chat, "", ".chat-form", "flex-wrap"), Some("wrap"));
        assert_eq!(
            declared(&chat, "", ".chat-form textarea", "flex"),
            Some("1 1 16rem")
        );
        assert_eq!(
            declared(&chat, "(max-width: 600px)", ".chat-form textarea", "flex"),
            Some("1 1 100%"),
            "the phone's own row stands"
        );
    }

    /// the chat rows read their tokens — the user's on
    /// accent-soft without a border, Letopis's on the surface with the line
    /// border, at most 38 rem wide on a wide screen and 85 % on a phone; the
    /// run's rows stand 0.25 rem apart (the list's gap less the difference)
    /// and the rest the gap's 0.75 rem. Whole values.
    #[test]
    fn the_chat_rows_read_their_tokens() {
        let chat = without_comments(PARTS[7].1);
        assert_eq!(
            declared(&chat, "", ".chat-row", "max-width"),
            Some("min(85%, 38rem)")
        );
        assert_eq!(
            declared(&chat, "", ".chat-row", "background"),
            Some("var(--surface)")
        );
        assert_eq!(
            declared(&chat, "", ".chat-row", "border"),
            Some("1px solid var(--line)")
        );
        assert_eq!(
            declared(&chat, "", ".chat-row.chat-in", "background"),
            Some("var(--accent-soft)")
        );
        assert_eq!(
            declared(&chat, "", ".chat-row.chat-in", "border"),
            Some("0")
        );
        assert_eq!(
            declared(&chat, "", ".chat-row.chat-out", "align-self"),
            Some("flex-start")
        );
        assert_eq!(
            declared(&chat, "", ".chat-row.chat-run", "margin-top"),
            Some("calc(var(--s1) - var(--s3))")
        );
        // The heading's hidden look is the sheet's one block (base.css), never
        // a rule of the chat part.
        assert_eq!(declared(&chat, "", "body:has(.chat) h1", "clip-path"), None);
        // The row is positioned: the hidden sender's
        // name is cut inside the row and never stretches the page.
        assert_eq!(
            declared(&chat, "", ".chat-row", "position"),
            Some("relative")
        );
    }

    /// the primary-soft variant — the accent's text and border
    /// on no fill — and the attach button's word: hidden below 40rem (the
    /// button is an icon button named by its `aria-label`), standing from 40rem
    /// up; the line's drawn icon takes the text's size and stands on its
    /// baseline. Whole values.
    #[test]
    fn the_primary_soft_variant_and_the_icons_word() {
        let controls = without_comments(PARTS[3].1);
        assert_eq!(
            declared(&controls, "", ".btn-primary-soft", "border"),
            Some("1px solid var(--accent)")
        );
        assert_eq!(
            declared(&controls, "", ".btn-primary-soft", "color"),
            Some("var(--accent)")
        );
        assert_eq!(
            declared(&controls, "", ".btn-primary-soft", "background"),
            Some("transparent")
        );
        let chat = without_comments(PARTS[7].1);
        assert_eq!(
            declared(&chat, "", ".chat-form .icon-word", "display"),
            Some("none")
        );
        assert_eq!(
            declared(
                &chat,
                "(min-width: 40rem)",
                ".chat-form .icon-word",
                "display"
            ),
            Some("inline")
        );
        assert_eq!(declared(&chat, "", ".chat-line svg", "width"), Some("1em"));
        assert_eq!(declared(&chat, "", ".chat-line svg", "height"), Some("1em"));
    }

    /// 10. The message component's grid and kinds:
    ///     icon column 1, text column 2, action column 3, one baseline;
    ///     the hidden word absolute, taking no cell; below 640 px the action
    ///     under the text, start-aligned; the buttons' and the TOML pre's
    ///     margins kept out of the row; the four kinds' soft background and
    ///     status border; the bad count in a table. Whole values.
    #[test]
    fn the_message_component_is_a_grid_in_every_kind() {
        let messages = without_comments(PARTS[4].1);
        // The grid: the icon, the text and the action stand on one line.
        assert_eq!(declared(&messages, "", ".msg", "display"), Some("grid"));
        assert_eq!(
            declared(&messages, "", ".msg", "grid-template-columns"),
            Some("auto 1fr auto")
        );
        assert_eq!(
            declared(&messages, "", ".msg", "align-items"),
            Some("baseline")
        );
        assert_eq!(
            declared(&messages, "", ".msg", "column-gap"),
            Some("var(--s2)")
        );
        assert_eq!(
            declared(&messages, "", ".msg", "position"),
            Some("relative"),
            "the hidden word's positioned ancestor"
        );
        assert_eq!(
            declared(&messages, "", ".msg-text", "min-width"),
            Some("0"),
            "the long text wraps inside its column"
        );
        // The icon stands with its bottom on the text's baseline: a quarter
        // em down.
        assert_eq!(
            declared(&messages, "", ".msg svg", "position"),
            Some("relative")
        );
        assert_eq!(declared(&messages, "", ".msg svg", "top"), Some("0.25em"));
        // The hidden word takes no grid cell.
        assert_eq!(
            declared(&messages, "", ".msg-word", "position"),
            Some("absolute")
        );
        assert_eq!(declared(&messages, "", ".msg-word", "width"), Some("1px"));
        assert_eq!(
            declared(&messages, "", ".msg-word", "clip-path"),
            Some("inset(50%)")
        );
        // Below 640 px the action stands under the text, start-aligned.
        assert_eq!(
            declared(
                &messages,
                "(max-width: 40rem)",
                ".msg-action",
                "grid-column"
            ),
            Some("2")
        );
        assert_eq!(
            declared(&messages, "(max-width: 40rem)", ".msg-action", "grid-row"),
            Some("2")
        );
        assert_eq!(
            declared(
                &messages,
                "(max-width: 40rem)",
                ".msg-action",
                "justify-self"
            ),
            Some("start")
        );
        // The buttons inside a message and the TOML pre keep their margins out
        // of the row: the pre wraps so the carets stay put.
        assert_eq!(
            declared(&messages, "", ".msg-action .inbox-buttons", "margin-top"),
            Some("0")
        );
        assert_eq!(declared(&messages, "", ".msg pre", "margin"), Some("0"));
        assert_eq!(
            declared(&messages, "", ".msg pre", "white-space"),
            Some("pre-wrap")
        );
        assert_eq!(
            declared(&messages, "", ".msg pre", "overflow-wrap"),
            Some("anywhere")
        );
        // The four kinds: a soft background and the status border.
        for (kind, soft, status) in [
            ("ok", "var(--ok-soft)", "var(--ok)"),
            ("error", "var(--bad-soft)", "var(--bad)"),
            ("warn", "var(--warn-soft)", "var(--warn)"),
            ("note", "var(--surface)", "var(--line)"),
        ] {
            let class = format!(".msg-{kind}");
            assert_eq!(
                declared(&messages, "", &class, "background"),
                Some(soft),
                "{class} background"
            );
            assert_eq!(
                declared(&messages, "", &class, "border-color"),
                Some(status),
                "{class} border"
            );
        }
        // The bad count in a table: the bad colour, half a step bolder.
        let lists = without_comments(PARTS[5].1);
        assert_eq!(declared(&lists, "", ".is-bad", "color"), Some("var(--bad)"));
        assert_eq!(declared(&lists, "", ".is-bad", "font-weight"), Some("600"));
        // The part ends with a newline, as every part does.
        assert!(
            PARTS[4].1.ends_with('\n'),
            "messages.css ends with a newline"
        );
    }

    /// The one list component: the hidden block stands once in
    /// base.css; the phone's table header joins it by the grouped selector;
    /// the old bordered `th, td` rule is gone and the compact
    /// variant's title share stands above the plain one; nothing in the list
    /// sheet rides a `z-index` — the phone's bars stand at 5.
    #[test]
    fn the_list_component_styles_hold() {
        let base = without_comments(PARTS[1].1);
        assert_eq!(
            declared(&base, "", ".visually-hidden", "position"),
            Some("absolute")
        );
        assert_eq!(
            declared(&base, "", ".visually-hidden", "clip-path"),
            Some("inset(50%)")
        );
        // The one `<time>` never breaks mid-word, on every page.
        assert_eq!(declared(&base, "", "time", "white-space"), Some("nowrap"));
        let lists = without_comments(PARTS[5].1);
        // Wide: a line under each row, the header muted small, the cells
        // --s2 by --s3; Num right, Date nowrap.
        assert_eq!(
            declared(&lists, "", "table.list tbody tr", "border-bottom"),
            Some("1px solid var(--line)")
        );
        assert_eq!(
            declared(&lists, "", "table.list thead th", "color"),
            Some("var(--muted)")
        );
        // The number header stands over its numbers: both
        // selectors declared, right beats the left on specificity.
        assert_eq!(
            declared(&lists, "", "table.list thead th", "text-align"),
            Some("left")
        );
        assert_eq!(
            declared(&lists, "", "table.list thead th.list-num", "text-align"),
            Some("right")
        );
        assert!(specificity("table.list thead th.list-num") > specificity("table.list thead th"));
        assert_eq!(
            declared(&lists, "", "table.list tbody td", "padding"),
            Some("var(--s2) var(--s3)")
        );
        assert_eq!(
            declared(&lists, "", "table.list .list-num", "text-align"),
            Some("right")
        );
        assert_eq!(
            declared(&lists, "", "table.list .list-date", "white-space"),
            Some("nowrap")
        );
        // The date cell wraps on the phone: the
        // secrets' cell carries the time and the age together; the `time`
        // inside keeps its own nowrap from base.css.
        assert_eq!(
            declared(
                &lists,
                "@container (max-width: 51.99rem)",
                "table.list .list-date",
                "white-space"
            ),
            Some("normal")
        );
        // The component's cells carry no border of their own, and the old
        // bordered `th, td` rule is gone (deleted it with the last
        // table): nothing declares a border for a bare `th` or `td`.
        assert_eq!(
            declared(&lists, "", "table.list tbody td", "border"),
            Some("0")
        );
        assert_eq!(declared(&lists, "", "td", "border"), None);
        assert_eq!(
            declared(&lists, "", "table.list thead th", "border"),
            Some("0")
        );
        assert_eq!(declared(&lists, "", "th", "border"), None);
        // The row-with-actions variant: the compact wrapper gives
        // the title a 20 % share, and its selector beats the plain one.
        // The compact variant: `:where` carries no weight,
        // so the rule ties the base rule and follows it in source order —
        // and the narrow reset, further down the sheet, still wins on the
        // phone.
        assert_eq!(
            declared(
                &lists,
                "",
                ":where(.list-compact) table.list .list-title",
                "width"
            ),
            Some("20%")
        );
        assert_eq!(
            specificity(":where(.list-compact) table.list .list-title"),
            specificity("table.list .list-title")
        );
        let base_at = lists
            .find("table.list .list-title {")
            .expect("the base title rule");
        let compact_at = lists
            .find(":where(.list-compact)")
            .expect("the compact rule");
        let reset_at = lists
            .find("@container (max-width: 51.99rem)")
            .expect("the narrow block");
        assert!(base_at < compact_at && compact_at < reset_at);
        // Narrow: the header joins the hidden block by the grouped selector;
        // an empty cell is not shown at all.
        assert_eq!(
            declared(
                &lists,
                "@container (max-width: 51.99rem)",
                "table.list thead",
                "position"
            ),
            Some("absolute")
        );
        assert_eq!(
            declared(
                &lists,
                "@container (max-width: 51.99rem)",
                "table.list tbody td:empty",
                "display"
            ),
            Some("none")
        );
        // The heading line first: Title at the left, may
        // wrap, Status at its right without a label; a forced break, then
        // the pieces; numbers stand left below; Actions last.
        assert_eq!(
            declared(
                &lists,
                "@container (max-width: 51.99rem)",
                "table.list .list-title",
                "order"
            ),
            Some("-2")
        );
        assert_eq!(
            declared(
                &lists,
                "@container (max-width: 51.99rem)",
                "table.list .list-title",
                "flex"
            ),
            Some("1 1 0")
        );
        assert_eq!(
            declared(
                &lists,
                "@container (max-width: 51.99rem)",
                "table.list .list-title",
                "min-width"
            ),
            Some("50%")
        );
        assert_eq!(
            declared(
                &lists,
                "@container (max-width: 51.99rem)",
                "table.list .list-status",
                "order"
            ),
            Some("-1")
        );
        // A long state stays at the title's right and wraps there.
        assert_eq!(
            declared(
                &lists,
                "@container (max-width: 51.99rem)",
                "table.list .list-status",
                "max-width"
            ),
            Some("calc(50% - var(--s3))")
        );
        assert_eq!(
            declared(
                &lists,
                "@container (max-width: 51.99rem)",
                "table.list .list-status",
                "text-align"
            ),
            Some("right")
        );
        // A long state text wraps anywhere in the narrow cell: the
        // clients' tag ("Sees sensitive items") and a long provider's state
        // both wrap inside the half instead of running over the row.
        assert_eq!(
            declared(
                &lists,
                "@container (max-width: 51.99rem)",
                "table.list .list-status",
                "overflow-wrap"
            ),
            Some("anywhere")
        );
        assert_eq!(
            declared(
                &lists,
                "@container (max-width: 51.99rem)",
                "table.list .list-status::before",
                "content"
            ),
            Some("none")
        );
        assert_eq!(
            declared(
                &lists,
                "@container (max-width: 51.99rem)",
                "table.list tbody tr::after",
                "content"
            ),
            Some("\"\"")
        );
        assert_eq!(
            declared(
                &lists,
                "@container (max-width: 51.99rem)",
                "table.list tbody tr::after",
                "order"
            ),
            Some("0")
        );
        assert_eq!(
            declared(
                &lists,
                "@container (max-width: 51.99rem)",
                "table.list tbody tr::after",
                "flex-basis"
            ),
            Some("100%")
        );
        assert_eq!(
            declared(
                &lists,
                "@container (max-width: 51.99rem)",
                "table.list tbody td",
                "order"
            ),
            Some("1")
        );
        assert_eq!(
            declared(
                &lists,
                "@container (max-width: 51.99rem)",
                "table.list .list-num",
                "text-align"
            ),
            Some("left")
        );
        assert_eq!(
            declared(
                &lists,
                "@container (max-width: 51.99rem)",
                "table.list .list-actions",
                "order"
            ),
            Some("2")
        );
        // Words are not cut inside: wide, the title keeps
        // 40% with a 12rem floor and the text breaks only at 20rem; below
        // 40rem both take the row's whole width and wrap anywhere.
        assert_eq!(
            declared(&lists, "", "table.list .list-title", "width"),
            Some("40%")
        );
        assert_eq!(
            declared(&lists, "", "table.list .list-title", "min-width"),
            Some("12rem")
        );
        assert_eq!(
            declared(&lists, "", "table.list .list-title", "overflow-wrap"),
            Some("anywhere")
        );
        assert_eq!(
            declared(&lists, "", "table.list .list-text", "max-width"),
            Some("14rem")
        );
        assert_eq!(
            declared(&lists, "", "table.list .list-text", "overflow-wrap"),
            Some("break-word")
        );
        // The settings history's diff: the pre wraps inside
        // its cell, and the one cell stands above `.list-text` on
        // specificity — it may be wider than the other text cells.
        assert_eq!(declared(&lists, "", "pre.change-diff", "margin"), Some("0"));
        assert_eq!(
            declared(&lists, "", "pre.change-diff", "white-space"),
            Some("pre-wrap")
        );
        assert_eq!(
            declared(&lists, "", "pre.change-diff", "overflow-wrap"),
            Some("anywhere")
        );
        assert_eq!(
            declared(&lists, "", "table.list td:has(> .change-diff)", "max-width"),
            Some("none")
        );
        assert!(
            specificity("table.list td:has(> .change-diff)") > specificity("table.list .list-text")
        );
        assert_eq!(
            declared(
                &lists,
                "@container (max-width: 51.99rem)",
                "table.list .list-title",
                "max-width"
            ),
            Some("none")
        );
        assert_eq!(
            declared(
                &lists,
                "@container (max-width: 51.99rem)",
                "table.list .list-title",
                "width"
            ),
            Some("auto")
        );
        assert_eq!(
            declared(
                &lists,
                "@container (max-width: 51.99rem)",
                "table.list .list-text",
                "overflow-wrap"
            ),
            Some("anywhere")
        );
        // The scrolling table lets the wrapper's shadow through: both selectors declared, the child rule beats the table's
        // surface on specificity, and the wrapper holds the surface.
        assert_eq!(
            declared(&lists, "", "table.list", "background"),
            Some("var(--surface)")
        );
        assert_eq!(
            declared(&lists, "", ".list-scroll > table.list", "background"),
            Some("transparent")
        );
        assert_eq!(
            declared(&lists, "", ".list-wrap.list-scroll", "background-color"),
            Some("var(--surface)")
        );
        // Like the others: the scrolling wrapper keeps the
        // card radius.
        assert_eq!(
            declared(&lists, "", ".list-wrap.list-scroll", "border-radius"),
            Some("var(--r2)")
        );
        // The row's buttons stand beside each other: the
        // class on the content, not on the cell, and no label in the narrow
        // look.
        assert_eq!(
            declared(&lists, "", ".list-buttons", "display"),
            Some("flex")
        );
        assert_eq!(
            declared(&lists, "", ".list-buttons", "flex-wrap"),
            Some("wrap")
        );
        assert_eq!(
            declared(&lists, "", ".list-buttons", "gap"),
            Some("var(--s2)")
        );
        assert_eq!(
            declared(
                &lists,
                "@container (max-width: 51.99rem)",
                "table.list .list-actions::before",
                "content"
            ),
            Some("none")
        );
        assert!(specificity(".list-scroll > table.list") > specificity("table.list"));
        // A line under the header row.
        assert_eq!(
            declared(&lists, "", "table.list thead tr", "border-bottom"),
            Some("1px solid var(--line)")
        );
        // The label is read once: on the rule's text, the
        // fallback declaration stands and the alt-text declaration follows.
        let label_rule = leaf_rules(&lists)
            .into_iter()
            .find(|rule| {
                rule.media == "@container (max-width: 51.99rem)"
                    && rule.selector == "table.list tbody td::before"
            })
            .expect("the label rule");
        let fallback = label_rule
            .body
            .find("content: attr(data-label) \": \";")
            .expect("the fallback declaration");
        let alt = label_rule
            .body
            .find("content: attr(data-label) \": \" / \"\";")
            .expect("the alt-text declaration");
        assert!(fallback < alt, "{}", label_rule.body);
        // No z-index rides in the list sheet: the phone's bars stand at 5.
        assert!(!lists.contains("z-index"));
        // The list decides by its own width: .list-wrap is
        // the container; the narrow declarations stand under the container
        // condition and none of them under a @media; the header keeps its own
        // copy and `.visually-hidden` stands in base.css alone.
        assert_eq!(
            declared(&lists, "", ".list-wrap", "container-type"),
            Some("inline-size")
        );
        assert_eq!(declared(&lists, "", ".list-wrap", "width"), Some("100%"));
        // The test proves "none of the narrow rules
        // under a @media" by looking at the rules — no @media block in the
        // sheet names `table.list` — not at the text `39.99rem`. A rule under
        // an @media carries a media query as its condition (the walker strips
        // the keyword; an @container keeps it).
        assert!(
            !leaf_rules(&lists).iter().any(|rule| {
                !rule.media.is_empty()
                    && !rule.media.starts_with('@')
                    && rule.selector.contains("table.list")
            }),
            "no narrow rule rides a @media block"
        );
        assert!(!lists.contains(".visually-hidden"));
        // The safety net: a list that cannot fit scrolls in
        // its own box and never moves the page.
        assert_eq!(
            declared(&lists, "", ".list-wrap", "overflow-x"),
            Some("auto")
        );
        // The phone's rows keep space at their sides and the list is a card:
        // nothing paints outside the radius.
        assert_eq!(
            declared(&lists, "", "table.list", "border-radius"),
            Some("var(--r2)")
        );
        assert_eq!(
            declared(&lists, "", "table.list", "overflow"),
            Some("hidden")
        );
        assert_eq!(
            declared(
                &lists,
                "@container (max-width: 51.99rem)",
                "table.list tbody tr",
                "padding"
            ),
            Some("var(--s2) var(--s3)")
        );
        assert_eq!(
            declared(
                &lists,
                "@container (max-width: 51.99rem)",
                "table.list tbody tr",
                "row-gap"
            ),
            Some("var(--s1)")
        );
    }

    /// The always-stacked list: the wrapper takes the full
    /// column like every other list — no width of its own — and the stacked
    /// look stands by its own class: the rows are flex blocks, the header
    /// stays hidden, read from the sheet.
    #[test]
    fn the_stacked_list_stacks_by_its_own_class() {
        let lists = without_comments(PARTS[5].1);
        assert!(
            declared(&lists, "", ".list-wrap.list-stacked", "max-width").is_none(),
            "the wrapper takes the full column"
        );
        assert_eq!(
            declared(
                &lists,
                "",
                ".list-wrap.list-stacked table.list tbody tr",
                "display"
            ),
            Some("flex"),
            "the rows stack by the class"
        );
        assert_eq!(
            declared(
                &lists,
                "",
                ".list-wrap.list-stacked table.list thead",
                "clip-path"
            ),
            Some("inset(50%)"),
            "the header stays hidden by the class"
        );
        assert!(
            specificity(".list-wrap.list-stacked table.list tbody tr")
                > specificity("table.list tbody tr"),
            "the class rules stand over the wide look's"
        );
    }

    /// the history's "By" cell stands on one line
    /// — "you, on the web" never breaks into two at 1280.
    #[test]
    fn the_history_by_cell_stands_on_one_line() {
        let lists = without_comments(PARTS[5].1);
        assert_eq!(
            declared(
                &lists,
                "",
                ".list-compact table.list td[data-label=\"By\"]",
                "white-space"
            ),
            Some("nowrap")
        );
    }

    /// The specificity of one selector as `(ids, classes, elements)`: ids;
    /// classes, attributes and pseudo-classes; elements and pseudo-elements.
    /// `:not(…)` and `:has(…)` count their content, `:where(…)` counts nothing.
    fn specificity(selector: &str) -> (u32, u32, u32) {
        let chars: Vec<char> = selector.chars().collect();
        let mut ids = 0;
        let mut classes = 0;
        let mut elements = 0;
        let mut i = 0;
        while i < chars.len() {
            match chars[i] {
                '#' => {
                    ids += 1;
                    i = ident_end(&chars, i + 1);
                }
                '.' => {
                    classes += 1;
                    i = ident_end(&chars, i + 1);
                }
                '[' => {
                    classes += 1;
                    i = chars[i..]
                        .iter()
                        .position(|c| *c == ']')
                        .map_or(chars.len(), |p| i + p + 1);
                }
                ':' if chars.get(i + 1) == Some(&':') => {
                    elements += 1;
                    i = ident_end(&chars, i + 2);
                }
                ':' => {
                    let name_end = ident_end(&chars, i + 1);
                    let name: String = chars[i + 1..name_end].iter().collect();
                    if chars.get(name_end) == Some(&'(') {
                        let close = paren_end(&chars, name_end);
                        let inner: String = chars[name_end + 1..close].iter().collect();
                        if name != "where" {
                            let (a, b, c) = specificity(&inner);
                            ids += a;
                            classes += b;
                            elements += c;
                        }
                        i = close + 1;
                    } else {
                        classes += 1;
                        i = name_end;
                    }
                }
                c if c.is_alphanumeric() || c == '-' || c == '*' => {
                    if c != '*' {
                        elements += 1;
                    }
                    i = ident_end(&chars, i);
                }
                _ => i += 1,
            }
        }
        (ids, classes, elements)
    }

    /// The index where the identifier starting at `from` ends.
    fn ident_end(chars: &[char], from: usize) -> usize {
        let mut i = from;
        while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '-' || chars[i] == '_')
        {
            i += 1;
        }
        i
    }

    /// The index of the `)` matching the `(` at `open`.
    fn paren_end(chars: &[char], open: usize) -> usize {
        let mut depth = 0;
        let mut i = open;
        while i < chars.len() {
            match chars[i] {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        return i;
                    }
                }
                _ => {}
            }
            i += 1;
        }
        chars.len()
    }

    /// The specificity helper counts on made-up selectors: ids;
    /// classes, attributes and pseudo-classes; elements and pseudo-elements;
    /// `:not(…)` and `:has(…)` count their content, `:where(…)` counts nothing.
    #[test]
    fn the_specificity_helper_counts_the_weights() {
        assert_eq!(specificity("#a"), (1, 0, 0));
        assert_eq!(specificity(".b"), (0, 1, 0));
        assert_eq!(specificity("[x=\"y\"]"), (0, 1, 0));
        assert_eq!(specificity("a:hover"), (0, 1, 1));
        assert_eq!(specificity("div::before"), (0, 0, 2));
        assert_eq!(specificity(":not(.x)"), (0, 1, 0));
        assert_eq!(specificity(":has(:disabled)"), (0, 1, 0));
        assert_eq!(specificity(":where(.x)"), (0, 0, 0));
        assert_eq!(specificity("button.recording:hover"), (0, 2, 1));
        assert_eq!(
            specificity(".btn:hover:not(.btn-primary):where(:not(:disabled))"),
            (0, 3, 0),
            "the `:where` exclusion adds no weight"
        );
        assert_eq!(
            specificity(".btn:hover:not(.btn-primary):not(:disabled)"),
            (0, 4, 0),
            "a plain `:not` would carry weight"
        );
    }

    /// The recording rules beat the component's: for hover and
    /// for held, the recording selector's weight is greater than that of every
    /// component hover or active rule that matches a secondary button.
    #[test]
    fn the_recording_rules_beat_the_component() {
        let controls = without_comments(PARTS[3].1);
        // The component's hover and active rules that match a secondary
        // button: `.btn` without `.btn-primary`, so the selectors holding both
        // `.btn` and `:not(.btn-primary)`.
        let mut matched: Vec<String> = Vec::new();
        for rule in leaf_rules(&controls) {
            for part in rule.selector.split(',') {
                let selector = part.trim();
                if (selector.contains(":hover") || selector.contains(":active"))
                    && selector.contains(".btn")
                    && selector.contains(":not(.btn-primary)")
                {
                    matched.push(selector.to_string());
                }
            }
        }
        matched.sort();
        assert_eq!(
            matched,
            vec![
                ".btn:hover:not(.btn-primary):where(:not(:disabled))",
                ".btn:hover:not(.btn-primary):where(:not(:disabled)):active",
            ],
            "the component rules matching a secondary button"
        );
        let recording_hover = specificity(".chat-form button.recording:hover");
        let recording_held = specificity(".chat-form button.recording:hover:active");
        for selector in &matched {
            let weight = specificity(selector);
            // Hover: the rules that apply while held only — those without
            // `:active` — plus the held rule against every matched rule.
            if !selector.contains(":active") {
                assert!(
                    recording_hover > weight,
                    "recording hover {recording_hover:?} does not beat {selector} {weight:?}"
                );
            }
            assert!(
                recording_held > weight,
                "recording held {recording_held:?} does not beat {selector} {weight:?}"
            );
        }
    }

    /// 12. The confirm page's one look: the warning in
    ///     the text colour, not the muted intro, and the button with Cancel on
    ///     one wrapping row at the component's gap.
    #[test]
    fn the_confirm_page_has_one_look() {
        let pages = without_comments(PARTS[6].1);
        assert_eq!(
            declared(&pages, "", ".confirm-text", "color"),
            Some("var(--text)")
        );
        assert_eq!(
            declared(&pages, "", ".confirm-actions", "display"),
            Some("flex")
        );
        assert_eq!(
            declared(&pages, "", ".confirm-actions", "flex-wrap"),
            Some("wrap")
        );
        assert_eq!(
            declared(&pages, "", ".confirm-actions", "gap"),
            Some("var(--s3)")
        );
        assert_eq!(
            declared(&pages, "", ".confirm-actions form", "margin"),
            Some("0")
        );
    }

    /// the index heading row — "History of changes" at
    /// least 24 px to press (padding only, no visible change). below 40rem the title stands on a line of its own and the two links
    /// share the line under it at the row's --s4 gap; from 40rem up the restart
    /// link stands at the row's right. Nothing else rides the restart link.
    #[test]
    fn the_index_heading_row_places_its_button() {
        let pages = without_comments(PARTS[6].1);
        assert_eq!(
            declared(&pages, "", ".head-link", "padding"),
            Some("var(--s1) 0")
        );
        assert_eq!(
            declared(
                &pages,
                "(max-width: 39.99rem)",
                ".page-head:has(> .head-apply)",
                "row-gap"
            ),
            Some("var(--s4)")
        );
        assert_eq!(
            declared(
                &pages,
                "(max-width: 39.99rem)",
                ".page-head:has(> .head-apply) h1",
                "flex-basis"
            ),
            Some("100%")
        );
        assert_eq!(
            declared(&pages, "(min-width: 40rem)", ".head-apply", "margin-left"),
            Some("auto")
        );
        assert_eq!(declared(&pages, "", ".head-apply", "flex-basis"), None);
        assert_eq!(declared(&pages, "", ".head-apply", "margin-top"), None);
    }

    /// The clients heading row is a grid
    /// with areas — on a phone the areas stack title, intro, add; from 40rem up
    /// the button stands at the row's right end of the heading's line and the
    /// intro spans below. No `order`, `flex-basis` or `margin-left: auto` rides
    /// it; the intro keeps no margin of its own and the grid's own --s4 bottom
    /// margin gives the distance to the list.
    #[test]
    fn the_clients_heading_row_is_a_grid_of_areas() {
        let pages = without_comments(PARTS[6].1);
        assert_eq!(
            declared(&pages, "", ".clients-head", "display"),
            Some("grid")
        );
        assert_eq!(
            declared(&pages, "", ".clients-head", "grid-template-columns"),
            Some("minmax(0, 1fr)")
        );
        assert_eq!(
            declared(&pages, "", ".clients-head", "grid-template-areas"),
            Some("\"title\" \"intro\" \"add\"")
        );
        assert_eq!(
            declared(&pages, "", ".clients-head", "row-gap"),
            Some("var(--s2)")
        );
        assert_eq!(
            declared(&pages, "", ".clients-head", "margin-bottom"),
            Some("var(--s4)")
        );
        assert_eq!(
            declared(&pages, "", ".clients-head h1", "grid-area"),
            Some("title")
        );
        assert_eq!(
            declared(&pages, "", ".clients-head .intro", "grid-area"),
            Some("intro")
        );
        assert_eq!(
            declared(&pages, "", ".clients-head .intro", "margin"),
            Some("0")
        );
        assert_eq!(
            declared(&pages, "", ".clients-head .btn", "grid-area"),
            Some("add")
        );
        assert_eq!(
            declared(&pages, "", ".clients-head .btn", "justify-self"),
            Some("start")
        );
        assert_eq!(
            declared(
                &pages,
                "(min-width: 40rem)",
                ".clients-head",
                "grid-template-columns"
            ),
            Some("minmax(0, 1fr) auto")
        );
        assert_eq!(
            declared(
                &pages,
                "(min-width: 40rem)",
                ".clients-head",
                "grid-template-areas"
            ),
            Some("\"title add\" \"intro intro\"")
        );
        assert_eq!(
            declared(&pages, "(min-width: 40rem)", ".clients-head", "align-items"),
            Some("center")
        );
        assert_eq!(
            declared(
                &pages,
                "(min-width: 40rem)",
                ".clients-head .btn",
                "justify-self"
            ),
            Some("end")
        );
        // The old flex parts are gone from this row.
        assert_eq!(declared(&pages, "", ".clients-head .btn", "order"), None);
        assert_eq!(
            declared(&pages, "", ".clients-head .intro", "flex-basis"),
            None
        );
        assert_eq!(
            declared(
                &pages,
                "(min-width: 40rem)",
                ".clients-head .btn",
                "margin-left"
            ),
            None
        );
    }

    /// The trusted tick
    /// box's line — the sheet's one tick-box size in controls.css, the hint
    /// directly under the words, the label keeping no margin of its own.
    #[test]
    fn the_trusted_line_places_its_hint_under_the_words() {
        let pages = without_comments(PARTS[6].1);
        assert_eq!(
            declared(
                &pages,
                "",
                ".client-form .trusted-line label input[type=checkbox]",
                "width"
            ),
            None,
            "no size of its own here: the sheet's one tick-box size does it"
        );
        assert_eq!(
            declared(&pages, "", ".client-form .trusted-line .hint", "margin"),
            Some("var(--s1) 0 0 calc(1.25rem + var(--s2))")
        );
        assert_eq!(
            declared(
                &pages,
                "",
                ".client-form .trusted-line label",
                "margin-bottom"
            ),
            Some("0")
        );
        let controls = without_comments(PARTS[3].1);
        assert_eq!(
            declared(&controls, "", "input[type=checkbox]", "width"),
            Some("1.25rem"),
            "the one tick-box size"
        );
        assert_eq!(
            declared(&controls, "", "input[type=radio]", "height"),
            Some("1.25rem")
        );
        // The rule outranks the shared `form label` margin-bottom: the hint stands directly under the words, not 12 px
        // below them.
        assert!(specificity(".client-form .trusted-line label") > specificity("form label"));
    }

    /// the scope frame's inside padding and the step under it —
    /// the frame pads --s4 inside, and the "May see sensitive items" line stands
    /// a --s4 step below it: the form's --s2 gap and the line's own --s2.
    #[test]
    fn the_scope_frame_pads_inside_and_the_trusted_line_stands_below_it() {
        let pages = without_comments(PARTS[6].1);
        assert_eq!(
            declared(&pages, "", ".client-form fieldset.scope-set", "padding"),
            Some("var(--s4)")
        );
        assert_eq!(
            declared(&pages, "", ".client-form .trusted-line", "margin-top"),
            Some("var(--s2)")
        );
        assert_eq!(
            declared(&pages, "", ".client-form", "gap"),
            Some("var(--s2)"),
            "the form's own gap stays; the line adds the rest of the step"
        );
    }

    /// a step of room above "Add client" — the flex gap is --s2,
    /// 8 px between the trusted line's hint and the button; the primary button
    /// takes a --s3 step of its own. Only /clients/new has one in a client
    /// form.
    #[test]
    fn the_add_client_button_stands_a_step_below_the_hint() {
        let pages = without_comments(PARTS[6].1);
        assert_eq!(
            declared(&pages, "", ".client-form .btn-primary", "margin-top"),
            Some("var(--s3)")
        );
        assert_eq!(
            declared(&pages, "", ".client-form .btn", "align-self"),
            Some("flex-start")
        );
    }

    /// the token row — the visible label on its own
    /// line, the field and the Copy button on one line at a real basis, and
    /// the field's top margin reset so the two stand level.
    #[test]
    fn the_token_row_places_field_and_button() {
        let pages = without_comments(PARTS[6].1);
        assert_eq!(declared(&pages, "", ".token-row", "display"), Some("flex"));
        assert_eq!(
            declared(&pages, "", ".token-row", "flex-wrap"),
            Some("wrap")
        );
        assert_eq!(
            declared(&pages, "", ".token-row label", "flex-basis"),
            Some("100%")
        );
        assert_eq!(
            declared(&pages, "", ".token-row input", "flex"),
            Some("1 1 20rem")
        );
        assert_eq!(
            declared(&pages, "", ".token-row input", "margin-top"),
            Some("0")
        );
    }

    /// the add row with a message stands at the top —
    /// the button keeps the inputs' height, one label line and the control's
    /// top margin down, like the history form's Search button; the offset is
    /// reset on a phone, where the row stacks.
    #[test]
    fn the_add_row_stands_at_the_top() {
        let pages = without_comments(PARTS[6].1);
        assert_eq!(
            declared(&pages, "", ".setting-add-row", "align-items"),
            Some("flex-start")
        );
        assert_eq!(
            declared(
                &pages,
                "",
                ".setting-add-row button[type=\"submit\"]",
                "margin-top"
            ),
            Some("calc(1lh + var(--s1))")
        );
        assert_eq!(
            declared(
                &pages,
                "(max-width: 40rem)",
                ".setting-add-row button[type=\"submit\"]",
                "margin-top"
            ),
            Some("0")
        );
    }

    /// The removal line under an entry:
    /// the muted line is a wrapping flex row on the baseline — "saved
    /// here" and "from the config file" stand at the same height, the button's
    /// negative block margin keeps its tap box off the row's height, the row
    /// stands a --s4 step under the box so its rings stay clear of the input,
    /// the --s2 column gap stands between the words and the button, and the
    /// --s4 row gap keeps a wrapped button off the words.
    #[test]
    fn the_muted_line_shares_the_baseline_under_its_step() {
        let pages = without_comments(PARTS[6].1);
        assert_eq!(
            declared(&pages, "", ".setting-muted", "display"),
            Some("flex")
        );
        assert_eq!(
            declared(&pages, "", ".setting-muted", "flex-wrap"),
            Some("wrap")
        );
        assert_eq!(
            declared(&pages, "", ".setting-muted", "align-items"),
            Some("baseline")
        );
        // The step under the box is --s4 for both variants: the column's --s1
        // gap plus a --s3 step, so the button's box and its focus ring stay
        // clear of the input.
        assert_eq!(
            declared(&pages, "", ".setting-muted", "margin-block-start"),
            Some("var(--s3)")
        );
        assert_eq!(
            declared(&pages, "", ".setting-muted", "column-gap"),
            Some("var(--s2)")
        );
        assert_eq!(
            declared(&pages, "", ".setting-muted", "row-gap"),
            Some("var(--s4)")
        );
        // The dead rule is gone: the form is a flex item,
        // its start margin replaced by the row's column gap.
        assert_eq!(declared(&pages, "", ".setting-muted form", "display"), None);
        assert_eq!(
            declared(&pages, "", ".setting-muted form", "margin-inline-start"),
            None
        );
        // The button keeps its tap height beside the words.
        assert_eq!(
            declared(&pages, "", ".setting-muted button", "margin-block"),
            Some("calc((1lh - 2.5rem) / 2)")
        );
        assert_eq!(
            declared(
                &pages,
                "(pointer: coarse)",
                ".setting-muted button",
                "margin-block"
            ),
            Some("calc((1lh - 2.75rem) / 2)")
        );
        // No override of the component's padding: without the
        // component's side padding the busy spinner (`left: 1px`) covered the
        // word and the hover border sat tight on the letters.
        assert_eq!(
            declared(&pages, "", ".setting-muted .btn-quiet", "padding-left"),
            None
        );
        assert_eq!(
            declared(&pages, "", ".setting-muted .btn-quiet", "padding-right"),
            None
        );
        // No inline pull-back: the button's box
        // stays beside the words, never over them.
        assert_eq!(
            declared(
                &pages,
                "",
                ".setting-muted .btn-quiet",
                "margin-inline-start"
            ),
            None
        );
    }

    /// the wide pages fit a phone at doubled text — the generic
    /// form rule caps inputs and selects at the parent's width with no minimum
    /// of their own, the collector's choice keeps its 16 rem cap but never past
    /// the row, the usage tiles and legend may wrap, and a "Needs you" row
    /// wraps its link under the words when both do not fit.
    #[test]
    fn the_wide_pages_fit_a_phone_at_doubled_text() {
        let controls = without_comments(PARTS[3].1);
        assert_eq!(
            declared(&controls, "", "form select", "max-width"),
            Some("100%")
        );
        assert_eq!(
            declared(&controls, "", "form select", "min-width"),
            Some("0")
        );
        let collector = without_comments(PARTS[8].1);
        assert_eq!(
            declared(&collector, "", ".collector-row select", "max-width"),
            Some("min(16rem, 100%)")
        );
        let pages = without_comments(PARTS[6].1);
        assert_eq!(
            declared(&pages, "", "ul.tiles", "grid-template-columns"),
            Some("repeat(auto-fit, minmax(min(9rem, 100%), 1fr))")
        );
        assert_eq!(
            declared(&pages, "", ".chart-legend", "flex-wrap"),
            Some("wrap")
        );
        assert_eq!(
            declared(&pages, "", "ul.needs li", "flex-wrap"),
            Some("wrap")
        );
    }

    /// the header wraps when the brand and the switch do not fit
    /// one row — the switch, with its `margin-left: auto`, stands at the right
    /// of the second row — and the eye keeps its 20 px as a flex item.
    #[test]
    fn the_header_wraps_when_the_switch_does_not_fit() {
        let frame = without_comments(PARTS[2].1);
        assert_eq!(
            declared(&frame, "", "header.top", "flex-wrap"),
            Some("wrap")
        );
        assert_eq!(
            declared(&frame, "", "header.top .nav-sensitive svg", "flex"),
            Some("none")
        );
    }

    /// the collector card fits its row at doubled text — the
    /// fieldset takes no minimum of its own (the fieldset default would be
    /// min-content) and the mode select may shrink beside it.
    #[test]
    fn the_collector_card_fits_its_row() {
        let collector = without_comments(PARTS[8].1);
        assert_eq!(
            declared(&collector, "", ".collector-set", "min-width"),
            Some("0")
        );
        assert_eq!(
            declared(&collector, "", ".collector-row select", "flex"),
            Some("0 1 auto")
        );
    }

    /// the chart's day labels wrap — three dates never push the
    /// usage page wider than the screen at doubled text.
    #[test]
    fn the_chart_days_wrap() {
        let pages = without_comments(PARTS[6].1);
        assert_eq!(
            declared(&pages, "", ".chart-days", "flex-wrap"),
            Some("wrap")
        );
    }

    /// b: the yes/no and number controls stay at most 16 rem
    /// wide with Save directly beside; text and lists keep the full width —
    /// the cap stands on the select and the `inputmode="decimal"` input only.
    #[test]
    fn the_yes_no_and_number_controls_stay_narrow() {
        let pages = without_comments(PARTS[6].1);
        assert_eq!(
            declared(
                &pages,
                "",
                ".setting-entry form.setting-form select",
                "max-width"
            ),
            Some("16rem")
        );
        assert_eq!(
            declared(
                &pages,
                "",
                ".setting-entry form.setting-form input[inputmode=\"decimal\"]",
                "max-width"
            ),
            Some("16rem")
        );
    }

    /// e: the bare column's cell reads without its label on
    /// the phone — the rule stands on the cell's own class, outranking the
    /// shared `td::before`.
    #[test]
    fn the_bare_list_cell_reads_without_its_label() {
        let lists = without_comments(PARTS[5].1);
        assert_eq!(
            declared(
                &lists,
                "@container (max-width: 51.99rem)",
                "table.list .list-bare::before",
                "content"
            ),
            Some("none")
        );
    }

    /// The start page's "Needs you" rows: one class,
    /// the row a flex row at the 2.75rem tap floor on the list's surface, a
    /// `--line` between rows, and the row's link whole at its right end.
    #[test]
    fn the_needs_rows_stand_at_the_tap_floor() {
        let pages = without_comments(PARTS[6].1);
        assert_eq!(declared(&pages, "", "ul.needs", "list-style"), Some("none"));
        assert_eq!(
            declared(&pages, "", "ul.needs", "background"),
            Some("var(--surface)")
        );
        assert_eq!(
            declared(&pages, "", "ul.needs", "border-radius"),
            Some("var(--r2)")
        );
        assert_eq!(declared(&pages, "", "ul.needs li", "display"), Some("flex"));
        assert_eq!(
            declared(&pages, "", "ul.needs li", "justify-content"),
            Some("space-between")
        );
        assert_eq!(
            declared(&pages, "", "ul.needs li", "min-height"),
            Some("2.75rem")
        );
        assert_eq!(
            declared(&pages, "", "ul.needs li", "padding"),
            Some("var(--s2) var(--s3)")
        );
        assert_eq!(
            declared(&pages, "", "ul.needs li + li", "border-top"),
            Some("1px solid var(--line)")
        );
        assert_eq!(
            declared(&pages, "", "ul.needs a", "white-space"),
            Some("nowrap")
        );
        assert_eq!(declared(&pages, "", "ul.needs a", "flex"), Some("0 0 auto"));
    }

    /// the "System" summary carries the h2 look — the
    /// `--t-xl` size, weight 600, the `--s6`/`--s3` margin — stands at the
    /// 2.75rem tap floor and is a pointer target.
    #[test]
    fn the_system_summary_takes_the_h2_look() {
        let pages = without_comments(PARTS[6].1);
        assert_eq!(
            declared(&pages, "", "details.system summary", "font-size"),
            Some("var(--t-xl)")
        );
        assert_eq!(
            declared(&pages, "", "details.system summary", "font-weight"),
            Some("600")
        );
        assert_eq!(
            declared(&pages, "", "details.system summary", "margin"),
            Some("var(--s6) 0 var(--s3)")
        );
        assert_eq!(
            declared(&pages, "", "details.system summary", "min-height"),
            Some("2.75rem")
        );
        assert_eq!(
            declared(&pages, "", "details.system summary", "cursor"),
            Some("pointer")
        );
    }

    /// "System" is a real `h2` inside the summary, inline
    /// with no margin of its own, so the marker keeps its line; the gap to the
    /// first `h3` halves to the summary's `--s3` bottom margin (zero top margin
    /// on that first heading).
    #[test]
    fn the_system_heading_is_inline_and_the_gap_halves() {
        let pages = without_comments(PARTS[6].1);
        assert_eq!(
            declared(&pages, "", "details.system summary h2", "display"),
            Some("inline")
        );
        assert_eq!(
            declared(&pages, "", "details.system summary h2", "margin"),
            Some("0")
        );
        assert_eq!(
            declared(
                &pages,
                "",
                "details.system > section:first-of-type > h3",
                "margin-top"
            ),
            Some("0")
        );
    }

    /// the collector field's error line reads the edit
    /// form's grid (controls.css), and the card's closed "Not set here" part
    /// scales the shared `details.system` to the card: the summary at the
    /// card's heading size, the heading inline with no margin of its own. The
    /// card's summary outranks the shared one on specificity.
    #[test]
    fn the_collector_error_and_details_read_their_tokens() {
        let controls = without_comments(PARTS[3].1);
        let collector = without_comments(PARTS[8].1);
        assert_eq!(
            declared(&controls, "", ".collector-field > .is-bad", "display"),
            Some("grid")
        );
        assert_eq!(
            declared(
                &controls,
                "",
                ".collector-field > .is-bad",
                "grid-template-columns"
            ),
            Some("auto 1fr")
        );
        assert_eq!(
            declared(&collector, "", ".collector-card details.system", "margin"),
            Some("var(--s3) 0 0")
        );
        assert_eq!(
            declared(
                &collector,
                "",
                ".collector-card details.system summary",
                "font-size"
            ),
            Some("var(--t-md)")
        );
        assert_eq!(
            declared(
                &collector,
                "",
                ".collector-card details.system summary",
                "font-weight"
            ),
            Some("600")
        );
        assert_eq!(
            declared(
                &collector,
                "",
                ".collector-card details.system summary",
                "margin"
            ),
            Some("0")
        );
        assert_eq!(
            declared(
                &collector,
                "",
                ".collector-card details.system summary h3",
                "display"
            ),
            Some("inline")
        );
        assert_eq!(
            declared(
                &collector,
                "",
                ".collector-card details.system summary h3",
                "margin"
            ),
            Some("0")
        );
        assert_eq!(
            declared(
                &collector,
                "",
                ".collector-card details.system summary h3",
                "font-size"
            ),
            Some("inherit")
        );
        assert!(
            specificity(".collector-card details.system summary")
                > specificity("details.system summary")
        );
    }

    /// the run page's rules read their tokens — the heading row a
    /// column on a phone and a space-between row from 40rem up, the sentence
    /// alone at weight 600, the field lines and the reason muted at `--t-sm`
    /// and weight 400, the closed details like a page's sources, the sensitive
    /// line a wrapping flex row whose paragraph carries no margin of its own.
    #[test]
    fn the_run_pages_rules_read_their_tokens() {
        let pages = without_comments(PARTS[6].1);
        assert_eq!(
            declared(&pages, "", ".run-head", "flex-direction"),
            Some("column")
        );
        assert_eq!(
            declared(&pages, "(min-width: 40rem)", ".run-head", "flex-direction"),
            Some("row")
        );
        assert_eq!(
            declared(&pages, "(min-width: 40rem)", ".run-head", "justify-content"),
            Some("space-between")
        );
        assert_eq!(
            declared(&pages, "", ".run-what-line", "font-weight"),
            Some("600")
        );
        assert_eq!(
            declared(&pages, "", ".field-lines", "list-style"),
            Some("none")
        );
        assert_eq!(
            declared(&pages, "", ".field-lines", "color"),
            Some("var(--muted)")
        );
        assert_eq!(
            declared(&pages, "", ".field-lines", "font-size"),
            Some("var(--t-sm)")
        );
        assert_eq!(
            declared(&pages, "", ".field-lines", "font-weight"),
            Some("400")
        );
        assert_eq!(
            declared(&pages, "", ".run-what-reason", "font-size"),
            Some("var(--t-sm)")
        );
        assert_eq!(
            declared(&pages, "", ".run-what-reason", "font-weight"),
            Some("400")
        );
        assert_eq!(
            declared(&pages, "", "details.run-raw summary", "color"),
            Some("var(--muted)")
        );
        assert_eq!(
            declared(&pages, "", ".run-reveal", "flex-wrap"),
            Some("wrap")
        );
        assert_eq!(
            declared(&pages, "", ".run-reveal", "gap"),
            Some("var(--s2)")
        );
        assert_eq!(declared(&pages, "", ".run-reveal p", "margin"), Some("0"));
    }

    /// 1: the run page's table — only by its own class, only in
    /// the wide container — gives State and Undo the width they need (State
    /// nowrap, one line for "Undone today 11:30"), What the rest, and the
    /// cells start at the top.
    #[test]
    fn the_run_pages_table_takes_what_it_needs() {
        let pages = without_comments(PARTS[6].1);
        let wide = "@container (min-width: 52rem)";
        assert_eq!(
            declared(&pages, wide, ".run-list table.list .list-title", "width"),
            Some("auto")
        );
        assert_eq!(
            declared(&pages, wide, ".run-list table.list .list-status", "width"),
            Some("1%")
        );
        assert_eq!(
            declared(
                &pages,
                wide,
                ".run-list table.list .list-status",
                "white-space"
            ),
            Some("nowrap")
        );
        assert_eq!(
            declared(&pages, wide, ".run-list table.list .list-actions", "width"),
            Some("1%")
        );
        assert_eq!(
            declared(&pages, wide, ".run-list table.list td", "vertical-align"),
            Some("top")
        );
    }

    /// 2: "Raw details" reads at weight 400 in both looks — the
    /// stacked title cell's 600 (lists.css) stops at the cell, and the block's
    /// own rule, more specific than that cell's rule, sets 400.
    #[test]
    fn the_run_pages_raw_details_reads_at_weight_400() {
        let pages = without_comments(PARTS[6].1);
        let lists = without_comments(PARTS[5].1);
        let selector = ".run-list table.list .list-title details.run-raw";
        assert_eq!(declared(&pages, "", selector, "font-weight"), Some("400"));
        assert_eq!(
            declared(
                &lists,
                "@container (max-width: 51.99rem)",
                "table.list .list-title",
                "font-weight"
            ),
            Some("600")
        );
        assert!(specificity(selector) > specificity("table.list .list-title"));
    }

    /// 4: the undo-all form keeps its width beside a long title
    /// — the form does not shrink, the button stays on one line, and the
    /// heading's words take the rest and wrap.
    #[test]
    fn the_run_pages_undo_all_form_keeps_its_width() {
        let pages = without_comments(PARTS[6].1);
        let wide = "(min-width: 40rem)";
        assert_eq!(declared(&pages, wide, ".run-undo", "flex"), Some("none"));
        assert_eq!(
            declared(&pages, wide, ".run-undo .btn", "white-space"),
            Some("nowrap")
        );
        assert_eq!(
            declared(&pages, wide, ".run-head > div", "min-width"),
            Some("0")
        );
    }
}
