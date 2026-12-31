//! The AI tasks page tests: the "Who does what" rows — the role's
//! label and sentence, the chain in order with the /ai tags, the unset-chain
//! words, the thinking line from the `reasoning` section — the "Change" links,
//! the raw name of an unknown segment, the escaping and the one failed read's
//! error line. The queue, the plugin jobs and the recent runs left the page
//! with their parts (Home, Plugins and Log hold them now).

// Test code fails loudly on broken preconditions (same reason as the api tests' allow).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions; R6's ban is for library code"
)]

mod support;

use axum::http::Method;
use letopis_core::admin::{ProviderView, ValueType};
use letopis_core::ports::AdminError;
use support::{App, app, body_text, cookie_form, key, login, section, send};

/// The AI tasks page for a session.
async fn page(app: &App, token: &str) -> String {
    body_text(send(&app.router, cookie_form(token, Method::GET, "/tasks", "")).await).await
}

/// One provider as the port answers it.
fn provider(name: &str, up: bool, trusted: bool) -> ProviderView {
    ProviderView {
        name: name.into(),
        up,
        trusted,
        detail: None,
        local: false,
        host: None,
        model: None,
    }
}

/// 1. One row per `roles` key of type list: the role's label and its
///    sentence, then the chain from its items in order, ", then " between the
///    providers, each name a link to `/ai`.
#[tokio::test]
async fn shows_each_role_with_its_chain_in_order() {
    let app = app().await;
    app.admin.set_sections(Ok(vec![section(
        "roles",
        vec![
            key("roles.mentions", ValueType::List, "", &["codex"]),
            key(
                "roles.quick_pass",
                ValueType::List,
                "",
                &["codex", "litellm"],
            ),
        ],
    )]));
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token).await;
    assert!(text.contains("Finding names"), "{text}");
    assert!(text.contains("Picks out the things you name"), "{text}");
    assert!(text.contains(">Filing</td>"), "{text}");
    assert!(text.contains("Files what you write"), "{text}");
    let codex = text
        .find("<a href=\"/ai\">codex</a>")
        .expect("the codex link");
    let litellm = text
        .find("<a href=\"/ai\">litellm</a>")
        .expect("the litellm link");
    assert!(codex < litellm, "{text}");
    assert!(text.contains(", then "), "{text}");
}

/// a role no [`Role::ALL`] names shows its raw name in
/// `code` — the page never guesses a label.
#[tokio::test]
async fn an_unknown_role_shows_its_own_name_in_code() {
    let app = app().await;
    app.admin.set_sections(Ok(vec![section(
        "roles",
        vec![key("roles.weird_role", ValueType::List, "", &["codex"])],
    )]));
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token).await;
    assert!(text.contains("<code>weird_role</code>"), "{text}");
}

/// 2. An unset chain reads the role's word: mentions rides the filing
///    chain; any other role reads "Not set".
#[tokio::test]
async fn an_unset_chain_reads_its_role_word() {
    let app = app().await;
    app.admin.set_sections(Ok(vec![section(
        "roles",
        vec![
            key("roles.mentions", ValueType::List, "", &[]),
            key("roles.quick_pass", ValueType::List, "", &[]),
        ],
    )]));
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token).await;
    assert!(text.contains("Uses the Filing chain."), "{text}");
    assert!(text.contains(">Not set</span>"), "{text}");
}

/// 3. The chain reads in order, each name a link to `/ai`; the down
///    provider carries the /ai word "not answering" and the untrusted one
///    "never gets sensitive items" as tags — the old "(down)" / "(untrusted)"
///    words are gone.
#[tokio::test]
async fn a_chain_reads_in_order_with_its_marks() {
    let app = app().await;
    app.admin.set_providers(Ok(vec![
        provider("codex", true, true),
        provider("litellm", false, true),
        provider("openai", true, false),
    ]));
    app.admin.set_sections(Ok(vec![section(
        "roles",
        vec![key(
            "roles.quick_pass",
            ValueType::List,
            "",
            &["codex", "litellm", "openai"],
        )],
    )]));
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token).await;
    let codex = text
        .find("<a href=\"/ai\">codex</a>")
        .expect("the codex link");
    let litellm = text
        .find("<a href=\"/ai\">litellm</a>")
        .expect("the litellm link");
    let openai = text
        .find("<a href=\"/ai\">openai</a>")
        .expect("the openai link");
    assert!(codex < litellm && litellm < openai, "{text}");
    assert!(text.contains(", then "), "{text}");
    // The tags stand beside their own provider: "not answering" between the
    // down one and the next, "never gets sensitive items" after the untrusted
    // one, each exactly once.
    let answering = text
        .find(">not answering</span>")
        .expect("the not-answering tag");
    let sensitive = text
        .find(">never gets sensitive items</span>")
        .expect("the never-sensitive tag");
    assert!(litellm < answering && answering < openai, "{text}");
    assert!(openai < sensitive, "{text}");
    assert_eq!(text.matches(">not answering</span>").count(), 1, "{text}");
    assert_eq!(
        text.matches(">never gets sensitive items</span>").count(),
        1,
        "{text}"
    );
    assert!(!text.contains("(down)"), "{text}");
    assert!(!text.contains("(untrusted)"), "{text}");
}

/// 4. The roles are not a fixed list: a role name the code has never heard of
///    renders like any other.
#[tokio::test]
async fn roles_are_not_a_fixed_list() {
    let app = app().await;
    app.admin.set_sections(Ok(vec![section(
        "roles",
        vec![key("roles.zzz_custom", ValueType::List, "", &["codex"])],
    )]));
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token).await;
    assert!(text.contains("zzz_custom"), "{text}");
    assert!(text.contains("codex"), "{text}");
}

/// 5. The thinking line reads only where a budget works: the
///    router spends a budget only where the request asks for reasoning —
///    checking, tidying, grading — so a `check` budget reads as the line and a
///    `quick_pass` budget shows nothing.
#[tokio::test]
async fn a_reasoning_budget_reads_as_its_thinking_line() {
    let app = app().await;
    app.admin.set_sections(Ok(vec![
        section(
            "roles",
            vec![
                key("roles.quick_pass", ValueType::List, "", &["codex"]),
                key("roles.check", ValueType::List, "", &["codex"]),
            ],
        ),
        section(
            "reasoning",
            vec![
                key(
                    "reasoning.quick_pass.max_output_tokens",
                    ValueType::Number,
                    "2048",
                    &[],
                ),
                key(
                    "reasoning.quick_pass.timeout_secs",
                    ValueType::Number,
                    "120",
                    &[],
                ),
                key(
                    "reasoning.check.max_output_tokens",
                    ValueType::Number,
                    "4096",
                    &[],
                ),
                key("reasoning.check.timeout_secs", ValueType::Number, "60", &[]),
            ],
        ),
    ]));
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token).await;
    assert!(
        text.contains("thinks first, up to 4096 tokens, 60 s"),
        "{text}"
    );
    assert!(!text.contains("up to 2048 tokens"), "{text}");
    assert_eq!(text.matches("thinks first").count(), 1, "{text}");
}

/// 5b. Every role has a row, set or not: the rows follow
///     [`Role::ALL`] in its order — search's row absent, it has no chain — and
///     an unknown name from the section stands after them, raw in `code`.
#[tokio::test]
async fn every_role_has_its_row_in_its_place() {
    let app = app().await;
    app.admin.set_sections(Ok(vec![section(
        "roles",
        vec![
            key("roles.quick_pass", ValueType::List, "", &["codex"]),
            key("roles.zzz_custom", ValueType::List, "", &["codex"]),
        ],
    )]));
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token).await;
    let mut last = None;
    for label in [
        "Filing",
        "Checking",
        "Answering",
        "Describing images",
        "Tidying",
        "Grading",
        "Sorting search results",
        "Finding names",
    ] {
        let at = match text.find(label) {
            Some(at) => at,
            None => panic!("{label} has no row: {text}"),
        };
        if let Some(previous) = last {
            assert!(previous < at, "{label} stands out of order: {text}");
        }
        last = Some(at);
    }
    assert!(!text.contains("Searching"), "{text}");
    let unknown = match text.find("<code>zzz_custom</code>") {
        Some(at) => at,
        None => panic!("the unknown row is gone: {text}"),
    };
    assert!(last.expect("the last known row") < unknown, "{text}");
}

/// 6. No `roles` section: every row still stands, each with its
///     unset word, and no change link to a section that does not stand.
#[tokio::test]
async fn a_missing_roles_section_still_lists_every_role() {
    let app = app().await;
    app.admin.set_sections(Ok(vec![section("general", vec![])]));
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token).await;
    assert!(text.contains(">Not set</span>"), "{text}");
    assert!(text.contains("Uses the Filing chain."), "{text}");
    assert!(!text.contains("/settings/roles"), "{text}");
}

/// 7. No `reasoning` section: no thinking line and no change link to it, while
///    the roles' chain and its change link stand.
#[tokio::test]
async fn a_missing_reasoning_section_omits_its_change_link() {
    let app = app().await;
    app.admin.set_sections(Ok(vec![section(
        "roles",
        vec![key("roles.mentions", ValueType::List, "", &["codex"])],
    )]));
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token).await;
    assert!(!text.contains("thinks first"), "{text}");
    assert!(
        text.contains("<a href=\"/settings/roles\">Change who does what</a>"),
        "{text}"
    );
    assert!(!text.contains("/settings/reasoning"), "{text}");
}

/// 8. The change links point at the settings sections and read what they
///    change: "Change who does what" at `/settings/roles`,
///    "Change how long they think" at `/settings/reasoning`.
#[tokio::test]
async fn the_change_links_point_to_the_settings_sections() {
    let app = app().await;
    app.admin.set_sections(Ok(vec![
        section(
            "roles",
            vec![key("roles.mentions", ValueType::List, "", &["codex"])],
        ),
        section(
            "reasoning",
            vec![key(
                "reasoning.mentions.timeout_secs",
                ValueType::Number,
                "120",
                &[],
            )],
        ),
    ]));
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token).await;
    assert!(
        text.contains("<a href=\"/settings/roles\">Change who does what</a>"),
        "{text}"
    );
    assert!(
        text.contains("<a href=\"/settings/reasoning\">Change how long they think</a>"),
        "{text}"
    );
}

/// 9. Role names, chain items and provider names are third-party text:
///    escaped, never markup (the chain holds no plugin strings any
///    more).
#[tokio::test]
async fn names_are_escaped() {
    let app = app().await;
    app.admin
        .set_providers(Ok(vec![provider("<b>p</b>", false, true)]));
    app.admin.set_sections(Ok(vec![section(
        "roles",
        vec![key(
            "roles.<script>r</script>",
            ValueType::List,
            "",
            &["<b>p</b>"],
        )],
    )]));
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token).await;
    assert!(text.contains("&lt;script&gt;r&lt;/script&gt;"), "{text}");
    assert!(
        text.contains("<a href=\"/ai\">&lt;b&gt;p&lt;/b&gt;</a>"),
        "{text}"
    );
    assert!(text.contains(">not answering</span>"), "{text}");
    assert!(!text.contains("<script>p</script>"), "{text}");
    assert!(!text.contains("<b>"), "{text}");
}

/// 10. One failed read names the part it failed in: the error line
///     stands under "Who does what", the heading and the frame render, and no
///     change link stands for a section the page could not read.
#[tokio::test]
async fn one_failed_read_names_the_part() {
    let app = app().await;
    app.admin.set_fail(&["sections"]);
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token).await;
    assert!(text.contains("<h1>AI tasks</h1>"), "{text}");
    assert!(text.contains("<h2>Who does what</h2>"), "{text}");
    assert!(text.contains("Could not read this: boom"), "{text}");
    assert!(!text.contains("/settings/roles"), "{text}");
}

/// 10b. A failed providers read costs the marks only: the
///      chains stand, no tag beside any name, and the message says the list
///      shows no warnings — a missing mark would otherwise read as "all is
///      well".
#[tokio::test]
async fn a_failed_providers_read_keeps_the_chains_without_marks() {
    let app = app().await;
    app.admin.set_providers(Err(AdminError("boom".to_string())));
    app.admin.set_sections(Ok(vec![section(
        "roles",
        vec![key("roles.quick_pass", ValueType::List, "", &["codex"])],
    )]));
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token).await;
    assert!(text.contains("<h2>Who does what</h2>"), "{text}");
    assert!(
        text.contains("Could not read the AI services, so the list shows no warnings: boom"),
        "{text}"
    );
    assert!(text.contains("<a href=\"/ai\">codex</a>"), "{text}");
    assert!(!text.contains(">not answering</span>"), "{text}");
    assert!(
        !text.contains(">never gets sensitive items</span>"),
        "{text}"
    );
}

/// 11. The page carries no inline script and no inline style: the one script
///     tag is the deferred asset with a `src`.
#[tokio::test]
async fn the_response_has_no_inline_style_or_script() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token).await;
    assert!(!text.contains("style="), "{text}");
    assert_eq!(text.matches("<script").count(), 1, "{text}");
    assert!(text.contains("<script src=\"/static/app.js\""), "{text}");
}
