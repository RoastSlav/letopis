//! The settings page tests: the index and the section
//! page over the canned [`FakeAdmin`] — the groups and the descriptions, the
//! one-control rows, the read-only notes, the secret references, the escaping,
//! the 404s and the nav entry.

// Test code fails loudly on broken preconditions (same reason as the api tests' allow).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions; R6's ban is for library code"
)]

mod support;

use axum::http::{Method, StatusCode};
use letopis_core::admin::{
    BootstrapKind, KeyLayer, KeyView, SectionSource, SectionView, ValueKind, ValueType,
};
use support::{App, app, body_text, cookie_form, login, send};

/// One canned key, every field the page reads.
fn key(
    path: &str,
    value: &str,
    kind: ValueKind,
    layer: KeyLayer,
    ty: ValueType,
    items: &[&str],
) -> KeyView {
    KeyView {
        path: path.to_string(),
        value: value.to_string(),
        kind,
        layer,
        ty,
        items: items.iter().map(|item| item.to_string()).collect(),
    }
}

/// One canned section.
fn section(
    name: &str,
    source: SectionSource,
    bootstrap: BootstrapKind,
    keys: Vec<KeyView>,
) -> SectionView {
    SectionView {
        name: name.to_string(),
        source,
        bootstrap,
        keys,
    }
}

/// The canned sections: a file-only one, a stored one with a `providers.codex`
/// group and an environment-decided key, a partly bootstrap one, a whole
/// bootstrap one, a list and a complex value, and two secret entries — one
/// holding `secret:discord_token`, one hidden.
fn canned() -> Vec<SectionView> {
    vec![
        section(
            "general",
            SectionSource::File,
            BootstrapKind::No,
            vec![key(
                "general.time_zone",
                "UTC",
                ValueKind::Plain,
                KeyLayer::File,
                ValueType::Text,
                &[],
            )],
        ),
        section(
            "providers",
            SectionSource::Db,
            BootstrapKind::No,
            vec![
                key(
                    "providers.codex.model",
                    "gpt-5",
                    ValueKind::Plain,
                    KeyLayer::Db,
                    ValueType::Text,
                    &[],
                ),
                key(
                    "providers.codex.timeout",
                    "30",
                    ValueKind::Plain,
                    KeyLayer::Env,
                    ValueType::Number,
                    &[],
                ),
                key(
                    "providers.default",
                    "main",
                    ValueKind::Plain,
                    KeyLayer::Db,
                    ValueType::Text,
                    &[],
                ),
            ],
        ),
        section(
            "schedule",
            SectionSource::DbAndFile,
            BootstrapKind::Partly,
            vec![key(
                "schedule.morning",
                "08:30",
                ValueKind::Plain,
                KeyLayer::Db,
                ValueType::Text,
                &[],
            )],
        ),
        section(
            "database",
            SectionSource::File,
            BootstrapKind::Whole,
            Vec::new(),
        ),
        section(
            "tokens",
            SectionSource::File,
            BootstrapKind::No,
            vec![
                key(
                    "tokens.token",
                    "secret:discord_token",
                    ValueKind::Reference,
                    KeyLayer::File,
                    ValueType::Text,
                    &[],
                ),
                key(
                    "tokens.backup",
                    "<literal hidden>",
                    ValueKind::Hidden,
                    KeyLayer::File,
                    ValueType::Text,
                    &[],
                ),
            ],
        ),
        section(
            "vault",
            SectionSource::Db,
            BootstrapKind::No,
            vec![
                key(
                    "vault.exclude",
                    "[\"drafts\"]",
                    ValueKind::Plain,
                    KeyLayer::Db,
                    ValueType::List,
                    &["drafts", "private"],
                ),
                key(
                    "vault.meta",
                    "[{ x = 1 }]",
                    ValueKind::Plain,
                    KeyLayer::Db,
                    ValueType::Complex,
                    &[],
                ),
            ],
        ),
    ]
}

/// A GET of `uri` for the session: the status and the body.
async fn get(app: &App, token: &str, uri: &str) -> (StatusCode, String) {
    let response = send(&app.router, cookie_form(token, Method::GET, uri, "")).await;
    let status = response.status();
    (status, body_text(response).await)
}

/// The app with the canned sections, logged in; the token for the GETs.
async fn canned_app() -> (App, String) {
    let app = app().await;
    app.admin.set_sections(Ok(canned()));
    let (token, _csrf) = login(&app).await;
    (app, token)
}

/// The index table's row of the section `name`: from its link to the row's end
/// (the row is read where the section is).
fn row_of<'a>(text: &'a str, name: &str) -> &'a str {
    let start = text
        .find(&format!("href=\"/settings/{name}\""))
        .unwrap_or_else(|| panic!("{name} links on the page"));
    let rest = &text[start..];
    let end = rest
        .find("</tr>")
        .unwrap_or_else(|| panic!("{name}'s row closes"));
    &rest[..end]
}

/// 1. The index: the heading with the "History of changes" link
///    beside it and the quiet "Restart Letopis…" link in the heading row, then the port's
///    sections in their groups — a real `h2` per group, the description by the
///    identifier, the saved-keys number alone (empty for none) — and the
///    sections no group names under "Other". The link reads the section's
///    label, the same words as its page's h1; an unknown one keeps its raw
///    name.
#[tokio::test]
async fn index_lists_sections_in_groups_with_descriptions_and_counts() {
    let (app, token) = canned_app().await;
    let (status, text) = get(&app, &token, "/settings").await;
    assert_eq!(status, StatusCode::OK);
    assert!(text.contains(">History of changes</a>"), "{text}");
    let head_apply_at = text
        .find("<div class=\"head-apply\">")
        .expect("the apply wrapper in the heading row");
    let apply_at = text
        .find("href=\"/settings/apply\"")
        .expect("the apply link");
    assert!(head_apply_at < apply_at, "{text}");
    for name in [
        "database",
        "general",
        "providers",
        "schedule",
        "tokens",
        "vault",
    ] {
        assert!(
            text.contains(&format!("href=\"/settings/{name}\"")),
            "{name} in {text}"
        );
    }
    assert!(text.contains(">Everyday</h2>"), "{text}");
    assert!(text.contains(">AI</h2>"), "{text}");
    assert!(text.contains(">Connections and server</h2>"), "{text}");
    assert!(text.contains(">Other</h2>"), "{text}");
    // general: Everyday, its label as the link's words, its description in the
    // bare column's cell (the cell carries its label as
    // data-label and the bare class, so the phone reads it without "What:"),
    // no key saved here (its one key is file-layer), so the Num cell stays empty.
    let general = row_of(&text, "general");
    assert!(general.contains(">General</a>"), "{general}");
    assert!(
        general.contains(
            "<td role=\"cell\" data-label=\"What\" class=\"list-text list-bare\">Time zone and where your files live</td>"
        ),
        "{general}"
    );
    assert!(!general.contains("set here"), "{general}");
    // providers: AI, two saved keys — the number alone in the Num cell.
    let providers = row_of(&text, "providers");
    assert!(providers.contains(">Providers</a>"), "{providers}");
    assert!(
        providers.contains("The model providers and their settings"),
        "{text}"
    );
    assert!(providers.contains(">2</td>"), "{providers}");
    assert!(!providers.contains("set here"), "{providers}");
    // tokens: no group names it — under "Other", no description, its raw name.
    let tokens = row_of(&text, "tokens");
    assert!(tokens.contains(">tokens</a>"), "{tokens}");
    assert!(!tokens.contains("set here"), "{tokens}");
    let other_at = text.find(">Other</h2>").expect("the Other heading");
    let tokens_at = text
        .find("href=\"/settings/tokens\"")
        .expect("the tokens link");
    assert!(other_at < tokens_at, "{text}");
    // The order within a group is the group's own list: general before schedule.
    let general_at = text
        .find("href=\"/settings/general\"")
        .expect("the general link");
    let schedule_at = text
        .find("href=\"/settings/schedule\"")
        .expect("the schedule link");
    assert!(general_at < schedule_at, "{text}");
}

/// the "Add a key" details open when the section is empty
/// — there is nothing else to look at — and stay closed when it holds a key.
#[tokio::test]
async fn the_add_form_opens_for_an_empty_section() {
    let app = app().await;
    app.admin.set_sections(Ok(vec![
        section(
            "empty-one",
            SectionSource::Db,
            BootstrapKind::No,
            Vec::new(),
        ),
        section(
            "full-one",
            SectionSource::Db,
            BootstrapKind::No,
            vec![key(
                "full-one.note",
                "x",
                ValueKind::Plain,
                KeyLayer::Db,
                ValueType::Text,
                &[],
            )],
        ),
    ]));
    let (token, _csrf) = login(&app).await;
    let (status, empty) = get(&app, &token, "/settings/empty-one").await;
    assert_eq!(status, StatusCode::OK);
    assert!(empty.contains("<details class=\"system\" open>"), "{empty}");
    let (status, full) = get(&app, &token, "/settings/full-one").await;
    assert_eq!(status, StatusCode::OK);
    assert!(full.contains("<details class=\"system\">"), "{full}");
    assert!(!full.contains("<details class=\"system\" open>"), "{full}");
}

/// each section stands once on the index — its link
/// exactly once, known and unknown alike; a section placed in a group does not
/// also stand under "Other".
#[tokio::test]
async fn each_section_stands_once_on_the_index() {
    let (app, token) = canned_app().await;
    let (status, text) = get(&app, &token, "/settings").await;
    assert_eq!(status, StatusCode::OK);
    for name in [
        "database",
        "general",
        "providers",
        "schedule",
        "tokens",
        "vault",
    ] {
        let count = text.matches(&format!("href=\"/settings/{name}\"")).count();
        assert_eq!(count, 1, "{name} stands {count} times in {text}");
    }
}

/// 2. The section page groups entries by the parent of their dotted path — the
///    port's order — with the title-cased heading and the raw name in `code`
///    beside it: the name stands as the label, the value once in
///    its control, the muted line says where it comes from.
#[tokio::test]
async fn section_groups_entries_by_parent() {
    let (app, token) = canned_app().await;
    let (status, text) = get(&app, &token, "/settings/providers").await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        text.contains("<h1>Providers <code>providers</code></h1>"),
        "{text}"
    );
    let codex = text
        .find(">providers.codex</h2>")
        .expect("the codex group heading");
    // a: the top-level group's heading is only the section's
    // own name — it stands without one.
    assert!(!text.contains(">providers</h2>"), "{text}");
    let default_at = text
        .find("<span class=\"setting-name\">default</span>")
        .expect("the default entry");
    // the headingless group — the section's own name,
    // here `default` — comes first, before the codex heading, so its key never
    // reads as part of the codex group's list.
    assert!(default_at < codex, "the headingless group comes first");
    assert!(
        text.contains("<span class=\"setting-name\">model</span>"),
        "{text}"
    );
    assert!(
        text.contains("<span class=\"setting-name\">timeout</span>"),
        "{text}"
    );
    assert!(
        text.contains("<span class=\"setting-name\">default</span>"),
        "{text}"
    );
    // The value stands once, in the control that holds it.
    assert_eq!(text.matches("gpt-5").count(), 1, "{text}");
    assert!(text.contains("value=\"gpt-5\""), "{text}");
    // The env key's value as text with its sentence; the stored keys' muted
    // line reads "saved here".
    assert!(
        text.contains("set by the environment; can't be changed here"),
        "{text}"
    );
    assert!(text.contains(">saved here<"), "{text}");
}

/// the entry's box stands together — the control (or the value
/// text and its sentence) and the muted line live in one `.setting-body` after
/// the name, so the name can stand on its own line above and the box with its
/// line wrap as one on a narrow screen.
#[tokio::test]
async fn the_entry_keeps_its_box_together() {
    let (app, token) = canned_app().await;
    let (status, text) = get(&app, &token, "/settings/providers").await;
    assert_eq!(status, StatusCode::OK);
    let name_at = text
        .find("<span class=\"setting-name\">model</span>")
        .expect("the model entry");
    let body_at = name_at
        + text[name_at..]
            .find("<div class=\"setting-body\">")
            .expect("the box column after the name");
    let form_at = body_at
        + text[body_at..]
            .find("<form")
            .expect("the edit form inside the column");
    let muted_at = body_at
        + text[body_at..]
            .find("<div class=\"setting-muted\">")
            .expect("the muted line inside the column");
    assert!(
        name_at < body_at && body_at < form_at && body_at < muted_at,
        "the name comes first, the form and the muted line stand in the column"
    );
}

/// a: a group whose heading is only the section's own name
/// stands without a heading — "Budget" with a top-level key would read "Budget
/// budget" and under it "budget"; a parent group keeps its heading.
#[tokio::test]
async fn a_group_that_is_only_the_section_has_no_heading() {
    let app = app().await;
    app.admin.set_sections(Ok(vec![section(
        "budget",
        SectionSource::Db,
        BootstrapKind::No,
        vec![key(
            "budget.monthly_usd",
            "20",
            ValueKind::Plain,
            KeyLayer::Db,
            ValueType::Number,
            &[],
        )],
    )]));
    let (token, _csrf) = login(&app).await;
    let (status, text) = get(&app, &token, "/settings/budget").await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        text.contains("<h1>Budget <code>budget</code></h1>"),
        "{text}"
    );
    assert!(!text.contains("<h2>budget</h2>"), "{text}");
    assert!(
        text.contains("<span class=\"setting-name\">monthly_usd</span>"),
        "{text}"
    );
}

/// the group that stands without a heading — the
/// section's own name — always comes first, so a top-level key the port gives
/// after a subgroup never reads as part of that subgroup's list.
#[tokio::test]
async fn the_headingless_group_comes_first() {
    let app = app().await;
    app.admin.set_sections(Ok(vec![section(
        "mix",
        SectionSource::Db,
        BootstrapKind::No,
        vec![
            key(
                "codex.model",
                "m",
                ValueKind::Plain,
                KeyLayer::Db,
                ValueType::Text,
                &[],
            ),
            key(
                "zeta",
                "z",
                ValueKind::Plain,
                KeyLayer::Db,
                ValueType::Text,
                &[],
            ),
        ],
    )]));
    let (token, _csrf) = login(&app).await;
    let (status, text) = get(&app, &token, "/settings/mix").await;
    assert_eq!(status, StatusCode::OK);
    let zeta_at = text
        .find("<span class=\"setting-name\">zeta</span>")
        .expect("the zeta entry");
    let codex_at = text.find(">codex</h2>").expect("the codex heading");
    assert!(zeta_at < codex_at, "{text}");
}

/// 3. Values follow the type: a list's TOML text stands once in
///    its textarea — no second copy as items — a complex value as text with its
///    sentence.
#[tokio::test]
async fn values_follow_the_type() {
    let (app, token) = canned_app().await;
    let (status, text) = get(&app, &token, "/settings/vault").await;
    assert_eq!(status, StatusCode::OK);
    assert!(text.contains("<textarea name=\"value\""), "{text}");
    assert!(text.contains("[&quot;drafts&quot;]"), "{text}");
    assert!(!text.contains("<li>drafts</li>"), "{text}");
    assert!(text.contains("[{ x = 1 }]"), "{text}");
    assert!(text.contains("letopis settings set"), "{text}");
}

/// 4. Bootstrap and environment entries say why they are read-only: the whole-section sentence for a whole one — no controls and no
///    "Add a key" — the fixed partly sentence for a partly one, and the
///    environment sentence for an env-decided key.
#[tokio::test]
async fn bootstrap_and_env_entries_say_why_they_are_read_only() {
    let (app, token) = canned_app().await;
    let (status, text) = get(&app, &token, "/settings/schedule").await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        text.contains("Some of these are read from the config file only."),
        "{text}"
    );
    assert!(
        !text.contains("Part of this section lives in the config file"),
        "{text}"
    );
    let (status, text) = get(&app, &token, "/settings/database").await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        text.contains("These are read from the config file at start. Edit the file and restart."),
        "{text}"
    );
    assert!(!text.contains("Add a key"), "{text}");
    let (status, text) = get(&app, &token, "/settings/providers").await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        text.contains("set by the environment; can't be changed here"),
        "{text}"
    );
}

/// 5. Secret entries show references only: the reference input pre-filled with
///    its reference, the hidden input empty with the placeholder — never a
///    value.
#[tokio::test]
async fn secret_entries_show_references_only() {
    let (app, token) = canned_app().await;
    let (status, text) = get(&app, &token, "/settings/tokens").await;
    assert_eq!(status, StatusCode::OK);
    assert!(text.contains("value=\"secret:discord_token\""), "{text}");
    assert!(
        text.contains("placeholder=\"&lt;literal hidden&gt;\""),
        "{text}"
    );
    assert!(!text.contains("<literal hidden>"), "{text}");
}

/// 6. Values are escaped: a string value `"><script>x</script>`, a section name
///    and an array item with `<img onerror=…>` never appear unescaped, also not
///    inside attribute values.
#[tokio::test]
async fn values_are_escaped() {
    let app = app().await;
    app.admin.set_sections(Ok(vec![section(
        "<img onerror=x>",
        SectionSource::Db,
        BootstrapKind::No,
        vec![
            key(
                "weird.note",
                "\"><script>x</script>",
                ValueKind::Plain,
                KeyLayer::Db,
                ValueType::Text,
                &[],
            ),
            key(
                "weird.tags",
                "[\"<img onerror=y>\"]",
                ValueKind::Plain,
                KeyLayer::Db,
                ValueType::List,
                &["<img onerror=y>"],
            ),
        ],
    )]));
    let (token, _csrf) = login(&app).await;
    let (status, text) = get(&app, &token, "/settings").await;
    assert_eq!(status, StatusCode::OK);
    assert!(!text.contains("<img onerror"), "{text}");
    assert!(text.contains("&lt;img onerror=x&gt;"), "{text}");
    let (status, text) = get(&app, &token, "/settings/%3Cimg%20onerror%3Dx%3E").await;
    assert_eq!(status, StatusCode::OK);
    assert!(!text.contains("<script>"), "{text}");
    assert!(!text.contains("<img onerror"), "{text}");
    assert!(text.contains("&lt;script&gt;"), "{text}");
    assert!(text.contains("&lt;img onerror=y&gt;"), "{text}");
}

/// 7. A section the port does not list is 404.
#[tokio::test]
async fn an_unknown_section_is_404() {
    let (app, token) = canned_app().await;
    let (status, _text) = get(&app, &token, "/settings/nope").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

/// 8. The page title is fixed: `Settings` on both pages.
#[tokio::test]
async fn the_page_title_is_fixed() {
    let (app, token) = canned_app().await;
    let (_status, index) = get(&app, &token, "/settings").await;
    assert!(
        index.contains("<title>Settings · Letopis</title>"),
        "{index}"
    );
    let (_status, section) = get(&app, &token, "/settings/providers").await;
    assert!(
        section.contains("<title>Settings · Letopis</title>"),
        "{section}"
    );
}

/// 9. The nav carries the Settings entry: the top row's "Settings" is the area's
///    door (`aria-current="true"`) and the second row's "All settings" is
///    the page itself (`aria-current="page"`).
#[tokio::test]
async fn the_nav_entry_is_there() {
    let (app, token) = canned_app().await;
    let (_status, text) = get(&app, &token, "/settings").await;
    assert!(
        text.contains("<a href=\"/settings\" aria-current=\"true\">"),
        "{text}"
    );
    assert!(
        text.contains("<a href=\"/settings\" aria-current=\"page\">All settings</a>"),
        "{text}"
    );
}

/// 10. Odd section names are 404, not a panic: `..`, an encoded slash and a
///     very long name.
#[tokio::test]
async fn a_section_name_with_odd_characters_is_404_not_a_panic() {
    let (app, token) = canned_app().await;
    let long = "x".repeat(300);
    for uri in [
        "/settings/..",
        "/settings/a%2Fb",
        &format!("/settings/{long}"),
    ] {
        let (status, _text) = get(&app, &token, uri).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{uri}");
    }
}

/// 11. The entry is a labelled pair: the name in
///     `span.setting-name`, the value once in the control that holds it — the
///     edit form's input for text, the textarea for a list.
#[tokio::test]
async fn the_entry_is_a_labelled_pair() {
    let (app, token) = canned_app().await;
    let (status, text) = get(&app, &token, "/settings/providers").await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        text.contains("<span class=\"setting-name\">model</span>"),
        "{text}"
    );
    assert_eq!(text.matches("gpt-5").count(), 1, "{text}");
    assert!(text.contains("value=\"gpt-5\""), "{text}");
    let (status, text) = get(&app, &token, "/settings/vault").await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        text.contains("<span class=\"setting-name\">exclude</span>"),
        "{text}"
    );
    assert!(text.contains("<textarea name=\"value\""), "{text}");
}

/// an unknown section is listed under "Other" and works — the
/// index links it with no description, the section page answers 200.
#[tokio::test]
async fn an_unknown_section_is_listed_and_works() {
    let app = app().await;
    app.admin.set_sections(Ok(vec![
        section("general", SectionSource::Db, BootstrapKind::No, Vec::new()),
        section("weird2", SectionSource::Db, BootstrapKind::No, Vec::new()),
    ]));
    let (token, _csrf) = login(&app).await;
    let (status, index) = get(&app, &token, "/settings").await;
    assert_eq!(status, StatusCode::OK);
    let other_at = index.find(">Other</h2>").expect("the Other heading");
    let weird_at = index
        .find("href=\"/settings/weird2\"")
        .expect("the weird2 link");
    assert!(other_at < weird_at, "{index}");
    let row = row_of(&index, "weird2");
    assert!(row.contains(">weird2</a>"), "the raw name: {row}");
    assert!(
        !row.contains("Time zone and where your files live"),
        "{row}"
    );
    let (status, text) = get(&app, &token, "/settings/weird2").await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        text.contains("<h1>Weird2 <code>weird2</code></h1>"),
        "{text}"
    );
}

/// the value stands once on the page — in the control that holds
/// it, nowhere else.
#[tokio::test]
async fn a_value_is_on_the_page_once() {
    let app = app().await;
    app.admin.set_sections(Ok(vec![section(
        "once",
        SectionSource::Db,
        BootstrapKind::No,
        vec![key(
            "once.note",
            "UNIQ-VALUE-9",
            ValueKind::Plain,
            KeyLayer::Db,
            ValueType::Text,
            &[],
        )],
    )]));
    let (token, _csrf) = login(&app).await;
    let (status, text) = get(&app, &token, "/settings/once").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(text.matches("UNIQ-VALUE-9").count(), 1, "{text}");
    assert!(text.contains("value=\"UNIQ-VALUE-9\""), "{text}");
}

/// an env-decided key has no control and says why — the value as
/// text with the one sentence, no form, no unset.
#[tokio::test]
async fn an_env_key_has_no_control_and_says_why() {
    let app = app().await;
    app.admin.set_sections(Ok(vec![section(
        "envs",
        SectionSource::Db,
        BootstrapKind::No,
        vec![key(
            "envs.timeout",
            "30",
            ValueKind::Plain,
            KeyLayer::Env,
            ValueType::Number,
            &[],
        )],
    )]));
    let (token, _csrf) = login(&app).await;
    let (status, text) = get(&app, &token, "/settings/envs").await;
    assert_eq!(status, StatusCode::OK);
    assert!(!text.contains("name=\"path\""), "{text}");
    assert!(!text.contains("<select"), "{text}");
    assert!(!text.contains("action=\"/settings/unset\""), "{text}");
    assert!(
        text.contains("set by the environment; can't be changed here"),
        "{text}"
    );
    assert!(
        text.contains("<code class=\"setting-value\">30</code>"),
        "{text}"
    );
    assert_eq!(text.matches(">30<").count(), 1, "{text}");
}

/// 12. A hidden key never renders its value or items: a
///     canned `Hidden` key carrying a leaked value and list items shows only the
///     fixed hidden text — the page does not depend on the hub's masking.
#[tokio::test]
async fn a_hidden_key_never_shows_its_value_or_items() {
    let app = app().await;
    app.admin.set_sections(Ok(vec![section(
        "leaky",
        SectionSource::Db,
        BootstrapKind::No,
        vec![key(
            "leaky.token",
            "LEAKY-VALUE",
            ValueKind::Hidden,
            KeyLayer::Db,
            ValueType::List,
            &["LEAKY-ITEM"],
        )],
    )]));
    let (token, _csrf) = login(&app).await;
    let (status, text) = get(&app, &token, "/settings/leaky").await;
    assert_eq!(status, StatusCode::OK);
    assert!(!text.contains("LEAKY-VALUE"), "{text}");
    assert!(!text.contains("LEAKY-ITEM"), "{text}");
    assert!(text.contains("&lt;literal hidden&gt;"), "{text}");
}

/// 13. The index percent-encodes the section name in its links:
///     a section named `a b` links to `/settings/a%20b`, never the
///     raw space.
#[tokio::test]
async fn the_index_encodes_odd_section_names() {
    let app = app().await;
    app.admin.set_sections(Ok(vec![section(
        "a b",
        SectionSource::Db,
        BootstrapKind::No,
        vec![key(
            "a b.note",
            "x",
            ValueKind::Plain,
            KeyLayer::Db,
            ValueType::Text,
            &[],
        )],
    )]));
    let (token, _csrf) = login(&app).await;
    let (status, text) = get(&app, &token, "/settings").await;
    assert_eq!(status, StatusCode::OK);
    assert!(text.contains("href=\"/settings/a%20b\""), "{text}");
    assert!(!text.contains("/settings/a b"), "{text}");
}

/// 14. The settings pages' breadcrumb: a section, the history,
///     the restart question and its wait page say where they stand above the
///     heading — the same line the area's other pages carry; the index carries
///     none.
#[tokio::test]
async fn the_settings_pages_carry_their_breadcrumb() {
    let (app, token) = canned_app().await;
    let (_status, section) = get(&app, &token, "/settings/general").await;
    assert!(
        section.contains("<p class=\"where\"><a href=\"/settings\">Settings</a> / General</p>"),
        "{section}"
    );
    let (_status, history) = get(&app, &token, "/settings/history").await;
    assert!(
        history.contains(
            "<p class=\"where\"><a href=\"/settings\">Settings</a> / History of changes</p>"
        ),
        "{history}"
    );
    let (status, apply) = get(&app, &token, "/settings/apply").await;
    assert_eq!(status, StatusCode::OK, "{apply}");
    assert!(
        apply.contains("<p class=\"where\"><a href=\"/settings\">Settings</a> / Restart</p>"),
        "{apply}"
    );
    let (_status, restarting) = get(&app, &token, "/settings/restarting").await;
    assert!(
        restarting.contains("<p class=\"where\"><a href=\"/settings\">Settings</a> / Restart</p>"),
        "{restarting}"
    );
    let (_status, index) = get(&app, &token, "/settings").await;
    assert!(!index.contains("class=\"where\""), "{index}");
}
