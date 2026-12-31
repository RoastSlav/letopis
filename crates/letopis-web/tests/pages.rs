//! The standing pages tests: the list over a memory store with pages
//! applied through the store — the `me` page first, the archive filter, the
//! sensitivity rule, the escaping and the session guard. The page view's and the
//! history page's tests join this file and `history.rs`.

// Test code fails loudly on broken preconditions (same reason as the api tests' allow).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions; R6's ban is for library code"
)]

mod support;

use axum::body::Body;
use axum::extract::Request;
use axum::http::Method;
use axum::http::StatusCode;
use axum::http::header::LOCATION;
use jiff::Timestamp;
use letopis_core::change::{ChangeOp, ChangeSet, ItemDraft, RunKind};
use letopis_core::ids::{ItemId, PageId};
use letopis_core::item::{ItemKind, Sensitivity};
use letopis_core::pages::{PageBlock, PageScope, PageSection};
use letopis_core::ports::{KnowledgeWrite, PageRead};
use letopis_testkit::fixtures;
use support::{App, app, body_text, cookie_form, login, send};

/// The page at `uri` for a session.
async fn page(app: &App, token: &str, uri: &str) -> String {
    body_text(send(&app.router, cookie_form(token, Method::GET, uri, "")).await).await
}

/// One minute of 2026-12-08 from 08:00 UTC — the store's order follows `i`.
fn minute(i: u32) -> Timestamp {
    fixtures::ts(&format!("2026-12-08T08:{i:02}:00Z"))
}

/// The text without any `href="…"` or `value="…"` attribute value:
/// links and form fields carry ids by design, the visible text must not —
/// the id-free checks read this.
fn without_hrefs(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    loop {
        let at = [rest.find("href=\""), rest.find("value=\"")]
            .into_iter()
            .flatten()
            .min();
        let Some(at) = at else {
            out.push_str(rest);
            return out;
        };
        let key_end = at
            + if rest[at..].starts_with("href=") {
                6
            } else {
                7
            };
        out.push_str(&rest[..key_end]);
        rest = &rest[key_end..];
        rest = match rest.find('"') {
            Some(end) => &rest[end..],
            None => "",
        };
    }
}

/// Whether `text` holds a uuid-shaped run (8-4-4-4-12 hex digits) — the id
/// the list must never print as text.
fn holds_uuid(text: &str) -> bool {
    let bytes = text.as_bytes();
    let groups = [8usize, 4, 4, 4, 12];
    let mut start = 0;
    while start + 36 <= bytes.len() {
        let mut ok = true;
        let mut at = start;
        for (index, group) in groups.iter().enumerate() {
            for _ in 0..*group {
                if !bytes.get(at).is_some_and(u8::is_ascii_hexdigit) {
                    ok = false;
                    break;
                }
                at += 1;
            }
            if !ok {
                break;
            }
            if index + 1 < groups.len() {
                if bytes.get(at) != Some(&b'-') {
                    ok = false;
                    break;
                }
                at += 1;
            }
        }
        if ok {
            return true;
        }
        start += 1;
    }
    false
}

/// File one item titled `title` with `topics` at `at`; its id.
async fn file(app: &App, title: &str, topics: &[&str], at: Timestamp) -> ItemId {
    let mut set = ChangeSet::new(RunKind::Filing, None);
    set.ops = vec![fixtures::create(ItemKind::Note, title, topics)];
    app.store
        .apply(set, at)
        .await
        .expect("the set applies")
        .created(0)
        .expect("the op created an item")
}

/// A sensitive note titled `title` at `at`; its id.
async fn file_sensitive(app: &App, title: &str, at: Timestamp) -> ItemId {
    let mut draft = ItemDraft::new(ItemKind::Note, title);
    draft.sensitivity = Sensitivity::Sensitive;
    let mut set = ChangeSet::new(RunKind::Filing, None);
    set.ops = vec![ChangeOp::Create {
        draft,
        reason: "test".into(),
    }];
    app.store
        .apply(set, at)
        .await
        .expect("the set applies")
        .created(0)
        .expect("the op created an item")
}

/// A page on `scope` with `question`, `sections` and `sensitivity`, refreshed at
/// `at`; its id.
async fn make_page(
    app: &App,
    question: &str,
    scope: PageScope,
    sections: Vec<PageSection>,
    sensitivity: Sensitivity,
    at: Timestamp,
) -> PageId {
    let mut set = ChangeSet::new(RunKind::Page, None);
    set.ops.push(ChangeOp::CreatePage {
        question: question.to_string(),
        scope: scope.clone(),
        built_in: None,
        sensitivity,
        reason: "test".into(),
    });
    app.store.apply(set, at).await.expect("the page applies");
    let created = app
        .store
        .page_by_scope(&scope)
        .await
        .expect("the page reads")
        .expect("the page");
    if !sections.is_empty() {
        let mut fill = ChangeSet::new(RunKind::Page, None);
        fill.ops.push(ChangeOp::UpdatePage {
            id: created.id,
            question: None,
            sections,
            sensitivity,
            archived: false,
            refreshed_at: Some(at),
            reason: "test".into(),
        });
        app.store.apply(fill, at).await.expect("the fill applies");
    }
    created.id
}

/// Archive `id` through a dream run: the row gets the `archived` mark.
async fn archive(app: &App, id: PageId, at: Timestamp) {
    let page = app
        .store
        .page(id)
        .await
        .expect("the page reads")
        .expect("the page");
    let mut set = ChangeSet::new(RunKind::Page, None);
    set.ops.push(ChangeOp::UpdatePage {
        id: page.id,
        question: None,
        sections: page.sections,
        sensitivity: page.sensitivity,
        archived: true,
        refreshed_at: page.refreshed_at,
        reason: "the dream archived it".into(),
    });
    app.store.apply(set, at).await.expect("the archive applies");
}

/// The topic scope over `topic`.
fn topic_scope(topic: &str) -> PageScope {
    PageScope::Topic {
        topic: fixtures::topic(topic),
    }
}

/// 1. The list shows the question (linked to the page), the status tag, the
///    About words and the Updated time in the user's zone; a page
///    never refreshed says `Not yet`, and the nav carries the active Pages
///    link. The old Blocks column and the scope keys are gone.
#[tokio::test]
async fn the_list_shows_question_status_about_and_updated() {
    let app = app().await;
    let item = file(&app, "The car", &["car"], minute(0)).await;
    let refreshed = make_page(
        &app,
        "What is going on with the car?",
        topic_scope("car"),
        vec![PageSection {
            name: "Tasks".into(),
            blocks: vec![PageBlock::new("the car", vec![item])],
        }],
        Sensitivity::Normal,
        minute(5),
    )
    .await;
    make_page(
        &app,
        "What waits on money?",
        PageScope::WaitingOn {
            value: "money".into(),
        },
        Vec::new(),
        Sensitivity::Normal,
        minute(1),
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/pages").await;
    assert!(
        text.contains(&format!("href=\"/pages/{refreshed}\"")),
        "{text}"
    );
    assert!(
        text.contains(">What is going on with the car?</a>"),
        "{text}"
    );
    // About: the topic for the topic page, the waiting words for the other.
    assert!(text.contains(">car</td>"), "{text}");
    assert!(text.contains(">Waiting on money</td>"), "{text}");
    // No live page carries the Archived tag, and the Blocks column is gone.
    assert!(!text.contains("Archived"), "{text}");
    assert!(!text.contains("Blocks"), "{text}");
    // 08:05 UTC in Sofia is 10:05 — the clock's day reads today.
    assert!(
        text.contains("<time datetime=\"2026-12-08T10:05\">today 10:05</time>"),
        "{text}"
    );
    assert!(text.contains(">Not yet</td>"), "{text}");
    assert!(
        text.contains("href=\"/pages\" aria-current=\"page\""),
        "{text}"
    );
}

/// a person page names the person — the About cell links to
/// their item with their title, never a scope key carrying an id.
#[tokio::test]
async fn a_person_page_names_the_person() {
    let app = app().await;
    let mira = file(&app, "Mira the Mechanic", &[], minute(0)).await;
    make_page(
        &app,
        "Who is Mira to me?",
        PageScope::Person { item: mira },
        Vec::new(),
        Sensitivity::Normal,
        minute(1),
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/pages").await;
    assert!(
        text.contains(&format!("href=\"/items/{mira}\">Mira the Mechanic</a>")),
        "{text}"
    );
    assert!(!text.contains(&format!("person:{mira}")), "{text}");
}

/// no id is printed — over pages of every scope the list's
/// visible text holds no uuid and none of the ids the pages and items carry;
/// the hrefs are links, not text.
#[tokio::test]
async fn no_id_is_printed() {
    let app = app().await;
    let mira = file(&app, "Mira the Mechanic", &[], minute(0)).await;
    let roof = file(&app, "The roof", &[], minute(1)).await;
    let person_page = make_page(
        &app,
        "Who is Mira?",
        PageScope::Person { item: mira },
        Vec::new(),
        Sensitivity::Normal,
        minute(2),
    )
    .await;
    let project_page = make_page(
        &app,
        "What is the roof?",
        PageScope::Project { item: roof },
        Vec::new(),
        Sensitivity::Normal,
        minute(3),
    )
    .await;
    let topic_page = make_page(
        &app,
        "What is going on with the car?",
        topic_scope("car"),
        Vec::new(),
        Sensitivity::Normal,
        minute(4),
    )
    .await;
    let me_page = make_page(
        &app,
        "Who am I?",
        PageScope::Me,
        Vec::new(),
        Sensitivity::Normal,
        minute(5),
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/pages").await;
    let visible = without_hrefs(&text);
    for id in [
        mira.to_string(),
        roof.to_string(),
        person_page.to_string(),
        project_page.to_string(),
        topic_page.to_string(),
        me_page.to_string(),
    ] {
        assert!(!visible.contains(&id), "{text}");
    }
    assert!(!holds_uuid(&visible), "{text}");
}

/// the empty list shows its sentence and no table; one page
/// shows the list and not the sentence. A page with no blocks shows the empty
/// state, one with a block its sections.
#[tokio::test]
async fn an_empty_list_and_an_empty_page_show_their_sentences() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/pages").await;
    assert!(text.contains("<p class=\"empty\">No pages yet."), "{text}");
    assert!(
        text.contains("Letopis proposes one when enough items belong together."),
        "{text}"
    );
    assert!(!text.contains("<table"), "{text}");
    let empty = make_page(
        &app,
        "Who am I?",
        PageScope::Me,
        Vec::new(),
        Sensitivity::Normal,
        minute(0),
    )
    .await;
    let text = page(&app, &token, "/pages").await;
    assert!(text.contains("<table"), "{text}");
    assert!(!text.contains("No pages yet."), "{text}");
    let text = page(&app, &token, &format!("/pages/{empty}")).await;
    assert!(
        text.contains("<p class=\"empty\">Nothing on this page yet."),
        "{text}"
    );
    assert!(
        text.contains("It fills when items about it are saved."),
        "{text}"
    );
    let item = file(&app, "The car", &["car"], minute(1)).await;
    let full = make_page(
        &app,
        "What is the car?",
        topic_scope("car"),
        vec![PageSection {
            name: "Tasks".into(),
            blocks: vec![PageBlock::new("the car", vec![item])],
        }],
        Sensitivity::Normal,
        minute(2),
    )
    .await;
    let text = page(&app, &token, &format!("/pages/{full}")).await;
    assert!(!text.contains("Nothing on this page yet."), "{text}");
    assert!(text.contains(">Tasks</h2>"), "{text}");
}

/// archived pages exist, so the empty list says "No live
/// pages." and offers the filter — never "No pages yet.".
#[tokio::test]
async fn archived_pages_make_the_empty_list_offer_the_filter() {
    let app = app().await;
    let archived = make_page(
        &app,
        "What was the trip?",
        topic_scope("trip"),
        Vec::new(),
        Sensitivity::Normal,
        minute(0),
    )
    .await;
    archive(&app, archived, minute(1)).await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/pages").await;
    assert!(text.contains("No live pages."), "{text}");
    assert!(text.contains(">Include archived ones</a>"), "{text}");
    // The box reads the same words as the link, its name
    // and value unchanged.
    assert!(
        text.contains("<label><input type=\"checkbox\" name=\"archived\" value=\"1\">Include archived ones</label>"),
        "{text}"
    );
    assert!(!text.contains("No pages yet."), "{text}");
    assert!(!text.contains("<table"), "{text}");
}

/// an archived page without blocks says "This page is
/// archived and empty." — the live empty sentence never stands on an archive.
#[tokio::test]
async fn an_archived_empty_page_says_it_is_archived_and_empty() {
    let app = app().await;
    let archived = make_page(
        &app,
        "What was the trip?",
        topic_scope("trip"),
        Vec::new(),
        Sensitivity::Normal,
        minute(0),
    )
    .await;
    archive(&app, archived, minute(1)).await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/pages/{archived}")).await;
    assert!(
        text.contains("<p class=\"empty\">This page is archived and empty."),
        "{text}"
    );
    assert!(!text.contains("Nothing on this page yet."), "{text}");
}

/// 2. The `me` page comes first, marked `me`, whatever the store's order.
#[tokio::test]
async fn the_me_page_comes_first() {
    let app = app().await;
    // The me page first in time: the store's order puts the topic page first.
    let me = make_page(
        &app,
        "Who am I?",
        PageScope::Me,
        Vec::new(),
        Sensitivity::Normal,
        minute(0),
    )
    .await;
    let topic = make_page(
        &app,
        "What is going on with the car?",
        topic_scope("car"),
        Vec::new(),
        Sensitivity::Normal,
        minute(2),
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/pages").await;
    let pos = |needle: &str| {
        text.find(needle)
            .unwrap_or_else(|| panic!("{needle} is on the page"))
    };
    assert!(
        pos(&format!("href=\"/pages/{me}\"")) < pos(&format!("href=\"/pages/{topic}\"")),
        "{text}"
    );
    assert!(
        text.contains(&format!("<a href=\"/pages/{me}\">Who am I?</a>")),
        "{text}"
    );
    // the me page's About cell reads "About you" — the old `me` tag
    // is gone.
    assert!(text.contains(">About you</td>"), "{text}");
}

/// 3. Archived pages are hidden until `?archived=1`: the question is absent by
///    default, and the row carries the `archived` mark when asked for.
#[tokio::test]
async fn archived_pages_are_hidden_until_asked() {
    let app = app().await;
    make_page(
        &app,
        "Live page",
        topic_scope("live"),
        Vec::new(),
        Sensitivity::Normal,
        minute(0),
    )
    .await;
    let archived = make_page(
        &app,
        "Archived page",
        topic_scope("archive"),
        Vec::new(),
        Sensitivity::Normal,
        minute(1),
    )
    .await;
    archive(&app, archived, minute(2)).await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/pages").await;
    assert!(text.contains(">Live page</a>"), "{text}");
    assert!(!text.contains("Archived page"), "{text}");
    let asked = page(&app, &token, "/pages?archived=1").await;
    assert!(
        asked.contains(&format!("href=\"/pages/{archived}\"")),
        "{asked}"
    );
    assert!(asked.contains("class=\"tag\">Archived</span>"), "{asked}");
    assert!(asked.contains(">Live page</a>"), "{asked}");
}

/// an archived sensitive page in `/pages?archived=1`
/// with the switch off carries no "Archived" tag — the row keeps the hidden
/// page's words, no link, no tags, and the date stays.
#[tokio::test]
async fn an_archived_sensitive_page_shows_no_tag_with_the_switch_off() {
    let app = app().await;
    let secret = make_page(
        &app,
        "secret question",
        topic_scope("secret"),
        Vec::new(),
        Sensitivity::Sensitive,
        minute(0),
    )
    .await;
    archive(&app, secret, minute(1)).await;
    let (token, _csrf) = login(&app).await;
    let asked = page(&app, &token, "/pages?archived=1").await;
    assert!(!asked.contains("Archived"), "{asked}");
    assert!(asked.contains(">A sensitive page</td>"), "{asked}");
    assert!(!asked.contains("secret question"), "{asked}");
}

/// About for the scopes that name an item — a page about
/// a removed person has an empty About (no title, no link), while a project
/// page links the project's title.
#[tokio::test]
async fn about_is_empty_for_a_removed_person_and_links_a_project() {
    let app = app().await;
    let person = file(&app, "Mira the Mechanic", &[], minute(0)).await;
    let project = file(&app, "The roof", &[], minute(1)).await;
    let person_page = make_page(
        &app,
        "Who is Mira?",
        PageScope::Person { item: person },
        Vec::new(),
        Sensitivity::Normal,
        minute(2),
    )
    .await;
    let project_page = make_page(
        &app,
        "What is the roof?",
        PageScope::Project { item: project },
        Vec::new(),
        Sensitivity::Normal,
        minute(3),
    )
    .await;
    // The person goes after the pages stand.
    let mut remove = ChangeSet::new(RunKind::User, None);
    remove.ops = vec![ChangeOp::Remove {
        id: person,
        reason: "gone".into(),
    }];
    app.store
        .apply(remove, minute(4))
        .await
        .expect("the removal applies");
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/pages").await;
    // The removed person's page: the question still stands, About empty —
    // no title, no link to the removed item.
    assert!(
        text.contains(&format!("href=\"/pages/{person_page}\">Who is Mira?</a>")),
        "{text}"
    );
    assert!(!text.contains("Mira the Mechanic"), "{text}");
    assert!(
        !text.contains(&format!("href=\"/items/{person}\"")),
        "{text}"
    );
    // The project page: its question stands and About links the title.
    assert!(
        text.contains(&format!(
            "href=\"/pages/{project_page}\">What is the roof?</a>"
        )),
        "{text}"
    );
    assert!(
        text.contains(&format!("href=\"/items/{project}\">The roof</a>")),
        "{text}"
    );
}

/// 4. A sensitive page is hidden by default: the words "A sensitive page"
///    stand in for the question, no link, no scope; the toggle reveals the row.
#[tokio::test]
async fn a_sensitive_page_is_hidden_in_the_list_by_default() {
    let app = app().await;
    let secret = make_page(
        &app,
        "secret question",
        topic_scope("secret"),
        Vec::new(),
        Sensitivity::Sensitive,
        minute(0),
    )
    .await;
    make_page(
        &app,
        "public question",
        topic_scope("open"),
        Vec::new(),
        Sensitivity::Normal,
        minute(1),
    )
    .await;
    let (token, csrf) = login(&app).await;
    let text = page(&app, &token, "/pages").await;
    // the hidden row carries the words of the hidden
    // things, "A sensitive page", in place of the question.
    assert!(text.contains(">A sensitive page</td>"), "{text}");
    assert!(!text.contains("secret question"), "{text}");
    assert!(
        !text.contains(&format!("href=\"/pages/{secret}\"")),
        "{text}"
    );
    // a hidden row names no scope — neither the old key nor the About
    // word stands.
    assert!(!text.contains("topic:secret"), "{text}");
    assert!(!text.contains(">secret</td>"), "{text}");
    // The non-content cells stay.
    assert!(text.contains(">public question</a>"), "{text}");
    // The toggle shows the row.
    let on = send(
        &app.router,
        cookie_form(
            &token,
            Method::POST,
            "/session/sensitive",
            &support::form_body(&[("csrf", &csrf), ("on", "1"), ("next", "/pages")]),
        ),
    )
    .await;
    assert_eq!(on.status(), StatusCode::SEE_OTHER);
    let shown = page(&app, &token, "/pages").await;
    assert!(shown.contains(">secret question</a>"), "{shown}");
    assert!(!shown.contains("A sensitive page"), "{shown}");
}

/// 5. The question's markup stays text: escaped, never a tag.
#[tokio::test]
async fn list_text_is_escaped() {
    let app = app().await;
    make_page(
        &app,
        "<script>alert(1)</script>",
        topic_scope("esc"),
        Vec::new(),
        Sensitivity::Normal,
        minute(0),
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/pages").await;
    assert!(
        text.contains("&lt;script&gt;alert(1)&lt;/script&gt;"),
        "{text}"
    );
    assert!(!text.contains("<script>"), "{text}");
}

/// 6. The pages route needs a session: without a cookie it redirects to the
///    login page (the `PROTECTED` table in `auth_http.rs` lists it too).
#[tokio::test]
async fn pages_routes_need_a_session() {
    let app = app().await;
    for uri in ["/pages", &format!("/pages/{}", ItemId::new()), "/history"] {
        let response = send(
            &app.router,
            Request::builder()
                .method(Method::GET)
                .uri(uri)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER, "{uri}");
        assert!(
            response.headers()[LOCATION]
                .to_str()
                .unwrap()
                .starts_with("/login"),
            "{uri}: {response:?}"
        );
    }
}

/// One flagged block: the tag "May be out of date" and its sentence stand
/// after the block's text.
fn flagged_block(text: &str, based_on: Vec<ItemId>) -> PageBlock {
    let mut block = PageBlock::new(text, based_on);
    block.flagged = true;
    block
}

/// 7. The page shows its question, the version line, and every section and block
///    in order; the block text is a pre-wrapped text node.
#[tokio::test]
async fn a_page_shows_sections_and_blocks_in_order() {
    let app = app().await;
    let first = file(&app, "First", &[], minute(0)).await;
    let second = file(&app, "Second", &[], minute(1)).await;
    let id = make_page(
        &app,
        "Who is Mira?",
        PageScope::Me,
        vec![
            PageSection {
                name: "Likes".into(),
                blocks: vec![PageBlock::new("likes coffee", vec![first])],
            },
            PageSection {
                name: "Notes".into(),
                blocks: vec![PageBlock::new("the notes", vec![second])],
            },
        ],
        Sensitivity::Normal,
        minute(2),
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/pages/{id}")).await;
    assert!(text.contains("<h1>Who is Mira?</h1>"), "{text}");
    // the muted line reads "Updated …"; the version stands at the end.
    assert!(
        text.contains("Updated <time datetime=\"2026-12-08T10:02\">today 10:02</time>"),
        "{text}"
    );
    assert!(
        text.contains("<p class=\"page-line\">Version 2</p>"),
        "{text}"
    );
    let pos = |needle: &str| {
        text.find(needle)
            .unwrap_or_else(|| panic!("{needle} is on the page"))
    };
    assert!(pos("<h2>Likes</h2>") < pos("<h2>Notes</h2>"), "{text}");
    // the block text is a paragraph — the prose cap reaches it.
    assert!(
        text.contains("<p class=\"pre-wrap\">likes coffee</p>"),
        "{text}"
    );
    assert!(text.contains("the notes"), "{text}");
    assert!(text.contains(">First</a>"), "{text}");
    assert!(text.contains(">Second</a>"), "{text}");
}

/// 8. A block's shown sources link to their pages with their titles; gone
///    items (missing, or `Removed`) count as "N removed" and stand nowhere —
///    took the `(gone)` words off the page.
#[tokio::test]
async fn blocks_link_their_cited_items_and_mark_gone_ones() {
    let app = app().await;
    let live = file(&app, "The car", &[], minute(0)).await;
    let removed = file(&app, "The gone car", &[], minute(1)).await;
    let mut remove = ChangeSet::new(RunKind::User, None);
    remove.ops = vec![ChangeOp::Remove {
        id: removed,
        reason: "gone".into(),
    }];
    app.store
        .apply(remove, minute(2))
        .await
        .expect("the removal applies");
    let gone = ItemId::new();
    let id = make_page(
        &app,
        "What is going on with the car?",
        topic_scope("car"),
        vec![PageSection {
            name: "Tasks".into(),
            blocks: vec![PageBlock::new("the car", vec![live, removed, gone])],
        }],
        Sensitivity::Normal,
        minute(3),
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/pages/{id}")).await;
    assert!(
        text.contains(&format!("href=\"/items/{live}\">The car</a>")),
        "{text}"
    );
    // One shown source stands alone; the two gone ones count as "2 removed".
    assert!(!text.contains("<details"), "{text}");
    assert!(text.contains("2 removed"), "{text}");
    assert!(!text.contains("(gone)"), "{text}");
    assert!(!text.contains("The gone car"), "{text}");
    assert!(!text.contains(&format!("href=\"/items/{gone}\"")), "{text}");
    assert!(
        !text.contains(&format!("href=\"/items/{removed}\"")),
        "{text}"
    );
}

/// the sources fold — two shown sources stand inside a closed
/// `<details>` whose summary counts them, and the gone one counts as "1
/// removed" beside them.
#[tokio::test]
async fn sources_are_folded_and_counted() {
    let app = app().await;
    let first = file(&app, "First", &[], minute(0)).await;
    let second = file(&app, "Second", &[], minute(1)).await;
    let gone = file(&app, "Gone thing", &[], minute(2)).await;
    let mut remove = ChangeSet::new(RunKind::User, None);
    remove.ops = vec![ChangeOp::Remove {
        id: gone,
        reason: "gone".into(),
    }];
    app.store
        .apply(remove, minute(3))
        .await
        .expect("the removal applies");
    let id = make_page(
        &app,
        "What is the car?",
        topic_scope("car"),
        vec![PageSection {
            name: "Tasks".into(),
            blocks: vec![PageBlock::new("the car", vec![first, second, gone])],
        }],
        Sensitivity::Normal,
        minute(4),
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/pages/{id}")).await;
    assert!(text.contains("<details class=\"sources\">"), "{text}");
    assert!(!text.contains("<details class=\"sources\" open"), "{text}");
    assert!(
        text.contains("<summary>2 sources · 1 removed</summary>"),
        "{text}"
    );
    assert!(
        text.contains(&format!("href=\"/items/{first}\">First</a>")),
        "{text}"
    );
    assert!(
        text.contains(&format!("href=\"/items/{second}\">Second</a>")),
        "{text}"
    );
    assert!(!text.contains("Gone thing"), "{text}");
}

/// one source stands alone — a small link on its own line, no
/// folded part.
#[tokio::test]
async fn one_source_stands_alone() {
    let app = app().await;
    let only = file(&app, "Only", &[], minute(0)).await;
    let id = make_page(
        &app,
        "What is it?",
        topic_scope("one"),
        vec![PageSection {
            name: "Notes".into(),
            blocks: vec![PageBlock::new("it", vec![only])],
        }],
        Sensitivity::Normal,
        minute(1),
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/pages/{id}")).await;
    assert!(!text.contains("<details"), "{text}");
    // the one source reads "Source: <link>".
    assert!(
        text.contains(&format!(
            "<p class=\"source-line\">Source: <a href=\"/items/{only}\">Only</a></p>"
        )),
        "{text}"
    );
}

/// 9. a flagged block says why — the tag "May be out of date" with the
///    sentence under it; a plain block carries neither.
#[tokio::test]
async fn a_flagged_block_says_why() {
    let app = app().await;
    let item = file(&app, "Flagged", &[], minute(0)).await;
    let id = make_page(
        &app,
        "What changed?",
        topic_scope("flag"),
        vec![PageSection {
            name: "Notes".into(),
            blocks: vec![flagged_block("changed", vec![item])],
        }],
        Sensitivity::Normal,
        minute(1),
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/pages/{id}")).await;
    assert!(text.contains("changed"), "{text}");
    assert!(
        text.contains("<span class=\"tag\">May be out of date</span>"),
        "{text}"
    );
    assert!(
        text.contains("An item this rests on was removed."),
        "{text}"
    );
    assert!(!text.contains("needs revision"), "{text}");
    // A plain block carries no marker.
    let plain = make_page(
        &app,
        "What stayed?",
        topic_scope("plain"),
        vec![PageSection {
            name: "Notes".into(),
            blocks: vec![PageBlock::new("stayed", vec![item])],
        }],
        Sensitivity::Normal,
        minute(2),
    )
    .await;
    let text = page(&app, &token, &format!("/pages/{plain}")).await;
    assert!(!text.contains("May be out of date"), "{text}");
    assert!(
        !text.contains("An item this rests on was removed."),
        "{text}"
    );
}

/// 10. An archived page says who archived it on the version line; a live page
///     says nothing about the archive.
#[tokio::test]
async fn an_archived_page_says_who_archived_it() {
    let app = app().await;
    let id = make_page(
        &app,
        "Archived page",
        topic_scope("archive"),
        Vec::new(),
        Sensitivity::Normal,
        minute(0),
    )
    .await;
    let live = make_page(
        &app,
        "Live page",
        topic_scope("live"),
        Vec::new(),
        Sensitivity::Normal,
        minute(1),
    )
    .await;
    archive(&app, id, minute(2)).await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/pages/{id}")).await;
    // the dream reads as Letopis, in the muted line's words.
    assert!(text.contains("· Archived by Letopis"), "{text}");
    let plain = page(&app, &token, &format!("/pages/{live}")).await;
    assert!(!plain.contains("Archived by"), "{plain}");
}

/// the line under the question — a page that was never
/// filled says "Not updated yet" (the list keeps "Not yet"), and an archive
/// in a user run reads "Archived by you". the page that was
/// never updated shows no version line.
#[tokio::test]
async fn a_never_filled_page_says_not_updated_yet_and_an_owner_archive_reads_you() {
    let app = app().await;
    let never = make_page(
        &app,
        "What was the trip?",
        topic_scope("trip"),
        Vec::new(),
        Sensitivity::Normal,
        minute(0),
    )
    .await;
    let id = make_page(
        &app,
        "Archived page",
        topic_scope("archive"),
        Vec::new(),
        Sensitivity::Normal,
        minute(1),
    )
    .await;
    // Archive in a user run: the user's archive.
    let stored = app
        .store
        .page(id)
        .await
        .expect("the page reads")
        .expect("the page");
    let mut set = ChangeSet::new(RunKind::User, None);
    set.ops.push(ChangeOp::UpdatePage {
        id: stored.id,
        question: None,
        sections: stored.sections,
        sensitivity: stored.sensitivity,
        archived: true,
        refreshed_at: stored.refreshed_at,
        reason: "the owner archived it".into(),
    });
    app.store
        .apply(set, minute(2))
        .await
        .expect("the archive applies");
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/pages/{never}")).await;
    assert!(text.contains("Not updated yet"), "{text}");
    // a page that was never updated shows no version line — the
    // three grey paragraphs say nothing, and the version says it twice.
    assert!(!text.contains("Version "), "{text}");
    // The list keeps the short word.
    let list = page(&app, &token, "/pages").await;
    assert!(list.contains(">Not yet</td>"), "{list}");
    let archived = page(&app, &token, &format!("/pages/{id}")).await;
    assert!(archived.contains("· Archived by you"), "{archived}");
}

/// 11. A non-uuid or unknown page id is the plain 404.
#[tokio::test]
async fn an_unknown_or_malformed_id_is_404() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    for uri in ["/pages/not-a-uuid", &format!("/pages/{}", PageId::new())] {
        let response = send(&app.router, cookie_form(&token, Method::GET, uri, "")).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{uri}");
        let text = body_text(response).await;
        assert!(text.contains("Page not found"), "{text}");
    }
}

/// 12. A sensitive page shows only the notice until the toggle is on: the heading "A sensitive page" and the button that
///     turns the switch on — no question, no scope, no blocks, no counts, no
///     short id; the toggle reveals the page in full. The leak marker is
///     `zebra`, not `secret`: the nav's `/secrets` link carries the
///     word `secret` on every page.
#[tokio::test]
async fn a_sensitive_page_shows_only_the_notice_until_the_toggle_is_on() {
    let app = app().await;
    let item = file(&app, "Zebra thing", &[], minute(0)).await;
    let topic_page = make_page(
        &app,
        "zebra question",
        topic_scope("zebra"),
        vec![PageSection {
            name: "Notes".into(),
            blocks: vec![PageBlock::new("zebra block", vec![item])],
        }],
        Sensitivity::Sensitive,
        minute(1),
    )
    .await;
    let query_page = make_page(
        &app,
        "what about SECRETQ",
        PageScope::Query {
            text: "what about SECRETQ".into(),
        },
        Vec::new(),
        Sensitivity::Sensitive,
        minute(2),
    )
    .await;
    let (token, csrf) = login(&app).await;
    // with the toggle off the notice is the shared
    // hidden-page shell — the heading "A sensitive page" and the button that
    // turns the switch on and comes back here; no short id, no sentence.
    for id in [topic_page, query_page] {
        let text = page(&app, &token, &format!("/pages/{id}")).await;
        assert!(text.contains("<h1>A sensitive page</h1>"), "{text}");
        assert!(text.contains(">Show sensitive things</button>"), "{text}");
        assert!(text.contains(&format!("value=\"/pages/{id}\"")), "{text}");
        assert!(!text.contains("Turn on"), "{text}");
        // The notice carries no id at all: not even the short id's last eight
        // characters reach the visible text.
        let full = id.to_string();
        let short = &full[full.len() - 8..];
        assert!(!without_hrefs(&text).contains(short), "{text}");
        assert!(!text.contains("topic:zebra"), "{text}");
        assert!(!text.contains("zebra"), "{text}");
        assert!(!text.contains("zebra block"), "{text}");
        assert!(!text.contains("query:"), "{text}");
        assert!(!text.contains("SECRETQ"), "{text}");
    }
    let on = send(
        &app.router,
        cookie_form(
            &token,
            Method::POST,
            "/session/sensitive",
            &support::form_body(&[("csrf", &csrf), ("on", "1"), ("next", "/pages")]),
        ),
    )
    .await;
    assert_eq!(on.status(), StatusCode::SEE_OTHER);
    let shown = page(&app, &token, &format!("/pages/{topic_page}")).await;
    assert!(shown.contains("<h1>zebra question</h1>"), "{shown}");
    assert!(shown.contains("zebra block"), "{shown}");
    assert!(!shown.contains("Sensitive page"), "{shown}");
    let shown_query = page(&app, &token, &format!("/pages/{query_page}")).await;
    assert!(
        shown_query.contains("<h1>what about SECRETQ</h1>"),
        "{shown_query}"
    );
}

/// 13. A page citing a `Sensitive` item is hidden like a sensitive one: with
///     the toggle off the page shows only the notice — the cited item's title stays out
///     with it — and the toggle reveals the page and its citation.
#[tokio::test]
async fn a_sensitive_cited_item_hides_the_page_until_the_toggle_is_on() {
    let app = app().await;
    let secret = file_sensitive(&app, "secret project", minute(0)).await;
    let id = make_page(
        &app,
        "What is going on?",
        topic_scope("open"),
        vec![PageSection {
            name: "Notes".into(),
            blocks: vec![PageBlock::new("a note", vec![secret])],
        }],
        Sensitivity::Normal,
        minute(1),
    )
    .await;
    let (token, csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/pages/{id}")).await;
    assert!(text.contains("<h1>A sensitive page</h1>"), "{text}");
    assert!(!text.contains("secret project"), "{text}");
    assert!(
        !text.contains(&format!("href=\"/items/{secret}\"")),
        "{text}"
    );
    let on = send(
        &app.router,
        cookie_form(
            &token,
            Method::POST,
            "/session/sensitive",
            &support::form_body(&[("csrf", &csrf), ("on", "1"), ("next", "/pages")]),
        ),
    )
    .await;
    assert_eq!(on.status(), StatusCode::SEE_OTHER);
    let shown = page(&app, &token, &format!("/pages/{id}")).await;
    assert!(
        shown.contains(&format!("href=\"/items/{secret}\">secret project</a>")),
        "{shown}"
    );
}

/// 14. The question, the section name, the block text and the cited item's title
///     are escaped: markup stays a text node, never a tag.
#[tokio::test]
async fn block_text_and_titles_are_escaped() {
    let app = app().await;
    let bomb = "<img src=x onerror=1>";
    let item = file(&app, bomb, &[], minute(0)).await;
    let id = make_page(
        &app,
        "<script>alert(1)</script>",
        topic_scope("esc"),
        vec![PageSection {
            name: "<b>".into(),
            blocks: vec![PageBlock::new(bomb, vec![item])],
        }],
        Sensitivity::Normal,
        minute(1),
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/pages/{id}")).await;
    assert!(
        text.contains("<h1>&lt;script&gt;alert(1)&lt;/script&gt;</h1>"),
        "{text}"
    );
    assert!(text.contains("&lt;b&gt;</h2>"), "{text}");
    assert!(text.contains("&lt;img src=x onerror=1&gt;"), "{text}");
    assert!(!text.contains("<script>"), "{text}");
    assert!(!text.contains("<img src=x"), "{text}");
}

/// A Sensitive Person item at `minute(0)`; its id.
async fn file_sensitive_person(app: &App, title: &str, at: Timestamp) -> ItemId {
    let mut draft = ItemDraft::new(ItemKind::Person, title);
    draft.sensitivity = Sensitivity::Sensitive;
    let mut set = ChangeSet::new(RunKind::Filing, None);
    set.ops = vec![ChangeOp::Create {
        draft,
        reason: "test".into(),
    }];
    app.store
        .apply(set, at)
        .await
        .expect("the person applies")
        .created(0)
        .expect("the op created the person")
}

/// 15. A Normal page about a `Sensitive` person is hidden like a sensitive one:
///     the read raises it to their level, so the list carries the marker and the page
///     itself shows only the notice until the toggle is on.
#[tokio::test]
async fn a_page_about_a_sensitive_person_is_hidden_with_the_toggle_off() {
    let app = app().await;
    let mira = file_sensitive_person(&app, "Mira the Mechanic", minute(0)).await;
    let id = make_page(
        &app,
        "Who is Mira to me?",
        PageScope::Person { item: mira },
        Vec::new(),
        Sensitivity::Normal,
        minute(1),
    )
    .await;
    let (token, csrf) = login(&app).await;
    let text = page(&app, &token, "/pages").await;
    // the hidden row's words, no link, no tags.
    assert!(text.contains(">A sensitive page</td>"), "{text}");
    assert!(!text.contains("Who is Mira to me?"), "{text}");
    let own = page(&app, &token, &format!("/pages/{id}")).await;
    assert!(own.contains("<h1>A sensitive page</h1>"), "{own}");
    assert!(!own.contains("Mira"), "{own}");
    // The toggle shows both.
    let on = send(
        &app.router,
        cookie_form(
            &token,
            Method::POST,
            "/session/sensitive",
            &support::form_body(&[("csrf", &csrf), ("on", "1"), ("next", "/pages")]),
        ),
    )
    .await;
    assert_eq!(on.status(), StatusCode::SEE_OTHER);
    let shown = page(&app, &token, "/pages").await;
    assert!(shown.contains(">Who is Mira to me?</a>"), "{shown}");
    let shown_own = page(&app, &token, &format!("/pages/{id}")).await;
    assert!(
        shown_own.contains("<h1>Who is Mira to me?</h1>"),
        "{shown_own}"
    );
}

/// The question cell is the list's Title cell: a long unbroken
/// question wraps inside the column instead of pushing the others away.
#[tokio::test]
async fn the_question_cell_carries_the_title_role() {
    let app = app().await;
    make_page(
        &app,
        "What-is-going-on-with-this-long-unbroken-question",
        PageScope::WaitingOn {
            value: "money".into(),
        },
        Vec::new(),
        Sensitivity::Normal,
        minute(1),
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/pages").await;
    assert!(
        text.contains(
            "<td role=\"cell\" data-label=\"Question\" class=\"list-title\"><a href=\"/pages/"
        ),
        "{text}"
    );
}

/// The knowledge page's title is fixed too: the fixed
/// "Page · Letopis" — never the page's own question, which would stay in the
/// browser's history the way an item's title would.
#[tokio::test]
async fn the_knowledge_page_title_is_fixed_too() {
    let app = app().await;
    let id = make_page(
        &app,
        "zebra question",
        PageScope::Query {
            text: "zebra question".into(),
        },
        Vec::new(),
        Sensitivity::Normal,
        minute(0),
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/pages/{id}")).await;
    let title = text
        .split_once("<title>")
        .and_then(|(_, rest)| rest.split_once("</title>"))
        .map(|(title, _)| title)
        .unwrap_or("");
    assert_eq!(title, "Page · Letopis", "{text}");
    assert!(!title.contains("zebra"), "{text}");
}

/// the folded sources are a small part — `--t-sm`, a muted summary and
/// the tap floor on a coarse pointer — never the big "System" look; the old
/// bullet indent is gone with the blocks.
#[test]
fn the_sources_part_is_small() {
    let css = letopis_web::assets::APP_CSS;
    assert!(
        css.contains("details.sources {\n  font-size: var(--t-sm);"),
        "{css}"
    );
    assert!(
        css.contains("details.sources summary {\n  color: var(--muted);"),
        "{css}"
    );
    assert!(
        css.contains(
            "@media (pointer: coarse) {\n  details.sources summary {\n    min-height: 2.75rem;\n  }\n}"
        ),
        "{css}"
    );
    assert!(css.contains(".block {\n  margin: 0 0 var(--s3);"), "{css}");
    assert!(css.contains(".flag-why {\n  color: var(--bad);"), "{css}");
    assert!(!css.contains("ul.blocks {"), "{css}");
}
