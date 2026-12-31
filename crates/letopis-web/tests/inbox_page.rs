//! The inbox page tests: the two sections over a memory store —
//! the open proposals with their evidence, lines and buttons, the open questions
//! with theirs — the empty lines, the escaping, the hiding rule, the
//! event question's edit link, the nav entry and the fixed title.

// Test code fails loudly on broken preconditions (same reason as the api tests' allow).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions; R6's ban is for library code"
)]

mod support;

use axum::http::Method;
use axum::http::StatusCode;
use jiff::{SignedDuration, Timestamp};
use letopis_core::attention::AskSurface;
use letopis_core::change::{ChangeOp, ChangeSet, ItemDraft, ItemPatch, ItemRef, RunKind};
use letopis_core::ids::{ItemId, ProposalId};
use letopis_core::item::{ItemKind, ItemStatus, Sensitivity};
use letopis_core::ports::{Clock, KnowledgeWrite, ProposalRepo};
use letopis_core::proposal::{NewProposal, ProposalDecision, ProposalKind};
use support::{App, app, body_text, cookie_form, form_body, login, send};

/// The page at `uri` for a session.
async fn page(app: &App, token: &str, uri: &str) -> String {
    body_text(send(&app.router, cookie_form(token, Method::GET, uri, "")).await).await
}

/// File one item of `kind` titled `title` at `at`; its id.
async fn file(app: &App, kind: ItemKind, title: &str, at: Timestamp) -> ItemId {
    create_draft(app, ItemDraft::new(kind, title), at).await
}

/// File one item from `draft` at `at`; its id.
async fn create_draft(app: &App, draft: ItemDraft, at: Timestamp) -> ItemId {
    let set = ChangeSet {
        run: RunKind::Filing,
        capture: None,
        ops: vec![ChangeOp::Create {
            draft,
            reason: "test fixture".into(),
        }],
        role: None,
        model: None,
    };
    app.store
        .apply(set, at)
        .await
        .expect("the set applies")
        .created(0)
        .expect("the op created an item")
}

/// File one sensitive note titled `title` at `at`; its id.
async fn file_sensitive(app: &App, title: &str, at: Timestamp) -> ItemId {
    let mut draft = ItemDraft::new(ItemKind::Note, title);
    draft.sensitivity = Sensitivity::Sensitive;
    create_draft(app, draft, at).await
}

/// One proposal of `kind` over `evidence` with `change` at `sensitivity`, made at
/// `at`; its id.
async fn proposal(
    app: &App,
    kind: ProposalKind,
    summary: &str,
    evidence: Vec<ItemId>,
    change: ChangeSet,
    sensitivity: Sensitivity,
    at: Timestamp,
) -> ProposalId {
    app.store
        .add_proposal(
            NewProposal {
                kind,
                summary: summary.into(),
                evidence,
                change,
                sensitivity,
                source_run: None,
            },
            at,
        )
        .await
        .expect("the proposal is added")
        .id
}

/// An empty change set — a note-only proposal.
fn no_change() -> ChangeSet {
    ChangeSet::new(RunKind::Tidy, None)
}

/// Record one ask for `item` on `surface` at the clock's time.
async fn ask(app: &App, surface: AskSurface, item: ItemId) {
    letopis_engine::attention::record_ask(&app.state.deps, surface, Some(item), None, None)
        .await
        .expect("the ask is recorded");
}

/// Turn the session's "show sensitive" on: 303 to `/inbox`.
async fn turn_sensitive_on(app: &App, token: &str, csrf: &str) {
    let response = send(
        &app.router,
        cookie_form(
            token,
            Method::POST,
            "/session/sensitive",
            &form_body(&[("csrf", csrf), ("on", "1"), ("next", "/inbox")]),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
}

/// 1. A proposal card shows the kind, the created date, the summary, "With:" the
///    evidence as links, "If you accept:" the change lines and the three buttons
///    with their encoded actions.
#[tokio::test]
async fn shows_proposals_with_evidence_lines_and_buttons() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let now = app.clock.now();
    let task = file(&app, ItemKind::Task, "Call the dentist", now).await;
    let mut change = no_change();
    change.ops.push(ChangeOp::Update {
        id: task,
        patch: ItemPatch {
            title: Some("Call the dentist again".into()),
            ..ItemPatch::default()
        },
        reason: "the dream found it".into(),
    });
    let id = proposal(
        &app,
        ProposalKind::Link,
        "Link the dentist task to Ivan",
        vec![task],
        change,
        Sensitivity::Normal,
        now,
    )
    .await;

    let text = page(&app, &token, "/inbox").await;
    assert!(text.contains("<h1>Inbox</h1>"), "{text}");
    assert!(
        text.contains("<h3>Link the dentist task to Ivan</h3>"),
        "{text}"
    );
    assert!(text.contains("Link two items"), "{text}");
    assert!(text.contains("today 12:00"), "the created date: {text}");
    assert!(text.contains("Link the dentist task to Ivan"), "{text}");
    assert!(text.contains(&format!("href=\"/items/{task}\"")), "{text}");
    assert!(
        text.contains("Call the dentist"),
        "the evidence title: {text}"
    );
    assert!(
        !text.contains("If you accept:"),
        "the change list stands alone: {text}"
    );
    assert!(
        text.contains("Call the dentist again"),
        "the change line names the new title: {text}"
    );
    assert!(
        text.contains(&format!("value=\"p:{id}:accept\"")),
        "the accept button: {text}"
    );
    assert!(text.contains(&format!("value=\"p:{id}:reject\"")), "{text}");
    assert!(text.contains(&format!("value=\"p:{id}:notnow\"")), "{text}");
    assert!(text.contains(">Accept<"), "{text}");
    assert!(text.contains(">Reject<"), "{text}");
    assert!(text.contains(">Not now<"), "{text}");
}

/// 2. A question card shows the surface, the date asked, the item title as a
///    link, its kind, the project and person titles, and the card's buttons.
#[tokio::test]
async fn shows_questions_with_their_buttons() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let now = app.clock.now();
    let project = file(&app, ItemKind::Project, "Home Lab", now).await;
    let person = file(&app, ItemKind::Person, "Ivan", now).await;
    let mut draft = ItemDraft::new(ItemKind::Task, "Pay rent");
    draft.project = Some(ItemRef::Existing(project));
    draft.person = Some(ItemRef::Existing(person));
    let task = create_draft(&app, draft, now).await;
    ask(&app, AskSurface::Review, task).await;

    let text = page(&app, &token, "/inbox").await;
    assert!(
        text.contains(&format!("<h3><a href=\"/items/{task}\">Pay rent</a></h3>")),
        "the title as the heading link: {text}"
    );
    assert!(
        text.contains("<p>Is this done?</p>"),
        "the question: {text}"
    );
    assert!(
        text.contains("class=\"muted\">asked ") && text.contains("today 12:00"),
        "the muted asked line: {text}"
    );
    assert!(text.contains("Project:"), "{text}");
    assert!(text.contains("Home Lab"), "{text}");
    assert!(text.contains("For:"), "{text}");
    assert!(text.contains("Ivan"), "{text}");
    assert!(
        text.contains(&format!("value=\"c:{task}:done\"")),
        "the done button: {text}"
    );
    assert!(
        text.contains(&format!("value=\"c:{task}:notnow\"")),
        "{text}"
    );
    assert!(text.contains(&format!("value=\"c:{task}:drop\"")), "{text}");
    assert!(text.contains(">Done<"), "{text}");
    assert!(text.contains(">Not doing it<"), "{text}");
}

/// 3. An empty inbox says so: both parts empty — only the one
///    sentence, no section headings.
#[tokio::test]
async fn empty_inbox_says_so() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/inbox").await;
    assert!(
        text.contains("<p class=\"empty\">Nothing waits for you."),
        "{text}"
    );
    assert!(!text.contains("Nothing to decide."), "{text}");
    assert!(!text.contains("Nothing to answer."), "{text}");
    assert!(!text.contains("<h2>Proposals</h2>"), "{text}");
    assert!(!text.contains("<h2>Questions</h2>"), "{text}");
}

/// one part empty — only the other part's cards, no
/// sentence above them and its heading stands visually hidden, so the page
/// never jumps from `h1` to `h3`.
#[tokio::test]
async fn one_empty_part_keeps_only_the_other_cards() {
    let app = app().await;
    let task = file(&app, ItemKind::Task, "Pay rent", app.clock.now()).await;
    ask(&app, AskSurface::Review, task).await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/inbox").await;
    assert!(!text.contains("Nothing to decide."), "{text}");
    assert!(
        text.contains("<h2 class=\"visually-hidden\">Questions</h2>"),
        "the heading stays, hidden: {text}"
    );
    assert!(
        !text.contains(">Proposals<"),
        "the empty part renders nothing at all, heading included: {text}"
    );
    assert!(text.contains(">Pay rent</a>"), "{text}");
    assert!(!text.contains("Nothing waits for you."), "{text}");
}

/// proposals but no questions — the Questions heading must not stand at
/// all, hidden or not; the Proposals heading keeps its hidden look.
#[tokio::test]
async fn proposals_without_questions_show_no_questions_heading() {
    let app = app().await;
    let task = file(&app, ItemKind::Task, "Call the dentist", app.clock.now()).await;
    let mut change = no_change();
    change.ops.push(ChangeOp::Update {
        id: task,
        patch: ItemPatch {
            title: Some("Call the dentist again".into()),
            ..ItemPatch::default()
        },
        reason: "the dream found it".into(),
    });
    proposal(
        &app,
        ProposalKind::Link,
        "Link the dentist task to Ivan",
        vec![task],
        change,
        Sensitivity::Normal,
        app.clock.now(),
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/inbox").await;
    assert!(
        text.contains("<h2 class=\"visually-hidden\">Proposals</h2>"),
        "the one heading stays, hidden: {text}"
    );
    assert!(
        !text.contains("Questions"),
        "the Questions heading stands nowhere, hidden or not: {text}"
    );
    assert!(text.contains("Link the dentist task to Ivan"), "{text}");
}

/// 4. Every piece of model text is escaped: the summary, the evidence title, the
///    op reason (a fallback line), the item title and the waiting-on text — none
///    appears unescaped.
#[tokio::test]
async fn every_model_text_is_escaped() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let now = app.clock.now();
    let evil = file(&app, ItemKind::Note, "\"><img onerror=alert(1)>", now).await;
    // The summary carries markup; the change line carries the waiting-on text.
    let mut change = no_change();
    change.ops.push(ChangeOp::Update {
        id: evil,
        patch: ItemPatch {
            waiting_on: Some(Some("<script>wait</script>".into())),
            ..ItemPatch::default()
        },
        reason: "the dream found it".into(),
    });
    proposal(
        &app,
        ProposalKind::Link,
        "<script>alert(1)</script>",
        vec![evil],
        change,
        Sensitivity::Normal,
        now,
    )
    .await;
    // The op names an item the store does not know: the lines fall back to the
    // op's reason, which carries markup too.
    let plain = file(&app, ItemKind::Note, "plain", now).await;
    let mut fallback = no_change();
    fallback.ops.push(ChangeOp::Update {
        id: ItemId::new(),
        patch: ItemPatch {
            title: Some("x".into()),
            ..ItemPatch::default()
        },
        reason: "<script>op reason</script>".into(),
    });
    proposal(
        &app,
        ProposalKind::Stale,
        "second",
        vec![plain],
        fallback,
        Sensitivity::Normal,
        now,
    )
    .await;
    let marked = file(&app, ItemKind::Task, "<script>question</script>", now).await;
    ask(&app, AskSurface::Review, marked).await;

    let text = page(&app, &token, "/inbox").await;
    assert!(!text.contains("<script>"), "no raw script: {text}");
    assert!(!text.contains("<img"), "no raw img: {text}");
    assert!(
        text.contains("&lt;script&gt;alert(1)&lt;/script&gt;"),
        "the summary escaped: {text}"
    );
    assert!(
        text.contains("&quot;&gt;&lt;img onerror=alert(1)&gt;"),
        "the evidence title escaped: {text}"
    );
    assert!(
        text.contains("&lt;script&gt;op reason&lt;/script&gt;"),
        "the op reason escaped: {text}"
    );
    assert!(
        text.contains("waits on &quot;&lt;script&gt;wait&lt;/script&gt;"),
        "the waiting-on text escaped: {text}"
    );
    assert!(
        text.contains("&lt;script&gt;question&lt;/script&gt;"),
        "the item title escaped: {text}"
    );
}

/// 5. Sensitive rows hide everything with the toggle off: the response carries
///    neither the summary, nor any title, nor a button for them — one hint line
///    each.
#[tokio::test]
async fn sensitive_rows_hide_everything_with_the_toggle_off() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let now = app.clock.now();
    let secret = file_sensitive(&app, "secret note", now).await;
    let id = proposal(
        &app,
        ProposalKind::Link,
        "secret summary",
        vec![secret],
        no_change(),
        Sensitivity::Sensitive,
        now,
    )
    .await;
    let secret_task = file_sensitive(&app, "secret task", now).await;
    ask(&app, AskSurface::Review, secret_task).await;

    let text = page(&app, &token, "/inbox").await;
    assert!(!text.contains("secret summary"), "{text}");
    assert!(!text.contains("secret note"), "{text}");
    assert!(!text.contains("secret task"), "{text}");
    assert!(
        !text.contains(&format!("value=\"p:{id}:accept\"")),
        "no button for the sensitive proposal: {text}"
    );
    assert!(
        !text.contains(&format!("value=\"c:{secret_task}:done\"")),
        "no button for the sensitive question: {text}"
    );
    assert!(
        text.contains("A sensitive proposal") && text.contains("A sensitive question"),
        "the hidden cards name only their kind: {text}"
    );
    assert!(
        text.contains("action=\"/session/sensitive\""),
        "the turn-on button: {text}"
    );
}

/// 6. The toggle reveals them: with "Sensitive" on, the summary, the titles and
///    the buttons are there.
#[tokio::test]
async fn the_toggle_reveals_them() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    let now = app.clock.now();
    let secret = file_sensitive(&app, "secret note", now).await;
    let id = proposal(
        &app,
        ProposalKind::Link,
        "secret summary",
        vec![secret],
        no_change(),
        Sensitivity::Sensitive,
        now,
    )
    .await;
    let secret_task = file_sensitive(&app, "secret task", now).await;
    ask(&app, AskSurface::Review, secret_task).await;

    turn_sensitive_on(&app, &token, &csrf).await;
    let text = page(&app, &token, "/inbox").await;
    assert!(text.contains("secret summary"), "{text}");
    assert!(text.contains("secret note"), "{text}");
    assert!(text.contains("secret task"), "{text}");
    assert!(
        text.contains(&format!("value=\"p:{id}:accept\"")),
        "the proposal's buttons: {text}"
    );
    assert!(
        text.contains(&format!("value=\"c:{secret_task}:done\"")),
        "the question's buttons: {text}"
    );
}

/// 7. A normal proposal with sensitive evidence is hidden with the toggle off —
///    the row is sensitive through its evidence, so the hint line is
///    all it shows.
#[tokio::test]
async fn a_normal_proposal_with_sensitive_evidence_is_hidden_with_the_toggle_off() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let now = app.clock.now();
    let secret = file_sensitive(&app, "secret evidence", now).await;
    proposal(
        &app,
        ProposalKind::Link,
        "hidden summary",
        vec![secret],
        no_change(),
        Sensitivity::Normal,
        now,
    )
    .await;

    let text = page(&app, &token, "/inbox").await;
    assert!(!text.contains("hidden summary"), "{text}");
    assert!(!text.contains("secret evidence"), "{text}");
    assert!(
        text.contains("A sensitive proposal"),
        "the hidden card names its kind: {text}"
    );
}

/// 8. An event question carries "Edit the date" to the item's editor, its two
///    buttons and no "Moved".
#[tokio::test]
async fn an_event_question_has_an_edit_link() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let now = app.clock.now();
    let mut draft = ItemDraft::new(ItemKind::Event, "Landlord meeting");
    draft.due = Some(letopis_testkit::fixtures::date("2026-12-25"));
    let event = create_draft(&app, draft, now).await;
    ask(&app, AskSurface::Event, event).await;

    let text = page(&app, &token, "/inbox").await;
    assert!(
        text.contains(&format!("href=\"/items/{event}/edit\"")),
        "the edit link: {text}"
    );
    assert!(text.contains("Edit the date"), "{text}");
    assert!(
        text.contains("<p>Did this happen?</p>"),
        "the question: {text}"
    );
    assert!(text.contains("2026-12-25"), "the due date: {text}");
    assert!(
        text.contains(&format!("value=\"c:{event}:happened\"")),
        "{text}"
    );
    assert!(
        !text.contains(&format!("value=\"c:{event}:moved\"")),
        "no Moved button: {text}"
    );
}

/// 9. The nav carries the Inbox entry, active on the page.
#[tokio::test]
async fn the_nav_entry_is_there() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/inbox").await;
    assert!(
        text.contains("<a href=\"/inbox\" aria-current=\"page\">"),
        "{text}"
    );
}

/// 10. The page title is the fixed text "Inbox", whatever the inbox holds.
#[tokio::test]
async fn the_page_title_is_fixed() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let now = app.clock.now();
    file(&app, ItemKind::Note, "a note", now).await;
    let text = page(&app, &token, "/inbox").await;
    assert!(text.contains("<title>Inbox · Letopis</title>"), "{text}");
}

/// the proposal card reads question, change and answer in that
/// order — the `h3` summary, the muted kind-and-date line, the change list, the
/// evidence links and the buttons, each after the one before.
#[tokio::test]
async fn a_proposal_reads_question_change_answer() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let now = app.clock.now();
    let task = file(&app, ItemKind::Task, "Call the dentist", now).await;
    let mut change = no_change();
    change.ops.push(ChangeOp::Update {
        id: task,
        patch: ItemPatch {
            status: Some(ItemStatus::Done),
            ..ItemPatch::default()
        },
        reason: "the dream found it".into(),
    });
    proposal(
        &app,
        ProposalKind::Link,
        "Link the dentist task to Ivan",
        vec![task],
        change,
        Sensitivity::Normal,
        now,
    )
    .await;

    let text = page(&app, &token, "/inbox").await;
    let at = |needle: &str| {
        text.find(needle)
            .unwrap_or_else(|| panic!("{needle} is missing: {text}"))
    };
    let summary = at("<h3>Link the dentist task to Ivan</h3>");
    let kind = at("Link two items");
    let date = at("today 12:00");
    let change_line = at("status open → done");
    let evidence = at(&format!("href=\"/items/{task}\""));
    let accept = at(">Accept<");
    assert!(summary < kind, "the summary leads: {text}");
    assert!(kind < date, "the kind leads the date: {text}");
    assert!(date < change_line, "the date leads the change: {text}");
    assert!(change_line < evidence, "the change leads the items: {text}");
    assert!(evidence < accept, "the items lead the buttons: {text}");
}

/// a rename shows both titles on two lines, the changed one
/// first — the new title, then the muted "was: <old>". The engine's one-line
/// `rename "…" → "…"` is replaced, never parsed.
#[tokio::test]
async fn a_rename_shows_both_titles() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let now = app.clock.now();
    let task = file(&app, ItemKind::Task, "Call the dentist", now).await;
    let mut change = no_change();
    change.ops.push(ChangeOp::Update {
        id: task,
        patch: ItemPatch {
            title: Some("Call the dentist again".into()),
            ..ItemPatch::default()
        },
        reason: "the dream found it".into(),
    });
    proposal(
        &app,
        ProposalKind::Link,
        "rename",
        vec![task],
        change,
        Sensitivity::Normal,
        now,
    )
    .await;

    let text = page(&app, &token, "/inbox").await;
    let new_at = text.find("Call the dentist again").expect("the new title");
    let was_at = text
        .find("was: Call the dentist")
        .expect("the muted was line");
    assert!(new_at < was_at, "the changed line leads: {text}");
    assert!(
        !text.contains("rename \""),
        "the engine's line is replaced: {text}"
    );
}

/// a hidden card names nothing — "A sensitive proposal" / "A
/// sensitive question", the date and the button that turns the switch on and
/// comes back to `/inbox`; no summary, no title, no reason, no id, no button.
#[tokio::test]
async fn a_hidden_card_names_nothing() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let now = app.clock.now();
    let secret = file_sensitive(&app, "secret note", now).await;
    let id = proposal(
        &app,
        ProposalKind::Link,
        "secret summary",
        vec![secret],
        no_change(),
        Sensitivity::Sensitive,
        now,
    )
    .await;
    let secret_task = file_sensitive(&app, "secret task", now).await;
    ask(&app, AskSurface::Review, secret_task).await;

    let text = page(&app, &token, "/inbox").await;
    assert!(
        text.contains("<h3>A sensitive proposal</h3>")
            && text.contains("<h3>A sensitive question</h3>"),
        "the kind words stand as the heading: {text}"
    );
    assert!(
        text.contains("<p class=\"muted\"><time"),
        "the date in the muted line: {text}"
    );
    assert!(text.contains("today 12:00"), "the date: {text}");
    assert!(
        text.contains("action=\"/session/sensitive\""),
        "the turn-on form: {text}"
    );
    assert!(text.contains("name=\"on\" value=\"1\""), "{text}");
    assert!(text.contains("name=\"next\" value=\"/inbox\""), "{text}");
    assert!(
        text.contains(">Show sensitive things<"),
        "the button's words: {text}"
    );
    for hidden in [
        "secret summary",
        "secret note",
        "secret task",
        "the dream found it",
        &id.to_string(),
        &secret.to_string(),
        &secret_task.to_string(),
    ] {
        assert!(!text.contains(hidden), "{hidden} must not be named: {text}");
    }
    assert!(
        !text.contains(&format!("value=\"p:{id}:accept\"")),
        "no decision button: {text}"
    );
}

/// the items a proposal is about stand apart — a muted
/// "About:" with the links separated by commas, and a list of one link per
/// item when there are more than three.
#[tokio::test]
async fn the_evidence_links_stand_apart() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let now = app.clock.now();
    let one = file(&app, ItemKind::Note, "one", now).await;
    let two = file(&app, ItemKind::Note, "two", now).await;
    proposal(
        &app,
        ProposalKind::Link,
        "pair",
        vec![one, two],
        no_change(),
        Sensitivity::Normal,
        now,
    )
    .await;
    let mut many = Vec::new();
    for name in ["alpha", "beta", "gamma", "delta"] {
        many.push(file(&app, ItemKind::Note, name, now).await);
    }
    proposal(
        &app,
        ProposalKind::Link,
        "crowd",
        many.clone(),
        no_change(),
        Sensitivity::Normal,
        now,
    )
    .await;

    let text = page(&app, &token, "/inbox").await;
    let at = |needle: &str| {
        text.find(needle)
            .unwrap_or_else(|| panic!("{needle} is missing: {text}"))
    };
    let about = at("About: ");
    let first = at(&format!("href=\"/items/{one}\""));
    let comma = at("</a>, ");
    let second = at(&format!("href=\"/items/{two}\""));
    assert!(about < first && first < comma && comma < second, "{text}");
    // The four-item proposal: one link per li, no commas between them.
    assert!(
        text.contains(&format!(
            "<li><a href=\"/items/{}\">alpha</a></li>",
            many[0]
        )),
        "the list form: {text}"
    );
    assert!(
        text.contains(&format!(
            "<li><a href=\"/items/{}\">delta</a></li>",
            many[3]
        )),
        "the list form: {text}"
    );
}

/// "About:" stands only when items are named — none, no
/// such line at all; three, one comma-separated line; four, a list.
#[tokio::test]
async fn about_stands_only_when_items_are_named() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let now = app.clock.now();
    proposal(
        &app,
        ProposalKind::Link,
        "nothing named",
        vec![],
        no_change(),
        Sensitivity::Normal,
        now,
    )
    .await;
    let mut three = Vec::new();
    for name in ["alpha", "beta", "gamma"] {
        three.push(file(&app, ItemKind::Note, name, now).await);
    }
    proposal(
        &app,
        ProposalKind::Link,
        "trio",
        three.clone(),
        no_change(),
        Sensitivity::Normal,
        now,
    )
    .await;
    let mut four = Vec::new();
    for name in ["delta", "eps", "zeta", "eta"] {
        four.push(file(&app, ItemKind::Note, name, now).await);
    }
    proposal(
        &app,
        ProposalKind::Link,
        "quartet",
        four.clone(),
        no_change(),
        Sensitivity::Normal,
        now,
    )
    .await;

    let text = page(&app, &token, "/inbox").await;
    // The empty proposal adds no line: exactly two "About:" on the page.
    assert_eq!(
        text.matches("About:").count(),
        2,
        "the empty proposal shows no line: {text}"
    );
    // Three: one line, commas between the links.
    assert!(
        text.contains(&format!(
            "<a href=\"/items/{}\">alpha</a>, <a href=\"/items/{}\">beta</a>, <a href=\"/items/{}\">gamma</a>",
            three[0], three[1], three[2]
        )),
        "the three in one line: {text}"
    );
    // Four: the list form.
    assert!(
        text.contains(&format!("<li><a href=\"/items/{}\">eta</a></li>", four[3])),
        "the list form: {text}"
    );
}

/// both parts have something — both headings stand, in
/// order, Proposals first, neither hidden.
#[tokio::test]
async fn both_headings_stand_in_order() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let now = app.clock.now();
    let note = file(&app, ItemKind::Note, "evidence", now).await;
    proposal(
        &app,
        ProposalKind::Link,
        "idea",
        vec![note],
        no_change(),
        Sensitivity::Normal,
        now,
    )
    .await;
    let task = file(&app, ItemKind::Task, "Pay rent", now).await;
    ask(&app, AskSurface::Review, task).await;

    let text = page(&app, &token, "/inbox").await;
    let at = |needle: &str| {
        text.find(needle)
            .unwrap_or_else(|| panic!("{needle} is missing: {text}"))
    };
    let proposals = at("<h2>Proposals</h2>");
    let questions = at("<h2>Questions</h2>");
    assert!(proposals < questions, "Proposals stands first: {text}");
}

/// a proposal deferred before and offered again carries
/// the "Asked again" tag on its muted line.
#[tokio::test]
async fn a_deferred_proposal_says_asked_again() {
    let app = app().await;
    let now = app.clock.now();
    let note = file(&app, ItemKind::Note, "evidence", now).await;
    let id = proposal(
        &app,
        ProposalKind::Link,
        "idea",
        vec![note],
        no_change(),
        Sensitivity::Normal,
        now,
    )
    .await;
    letopis_engine::proposals::decide(&app.state.deps, id, ProposalDecision::NotNow)
        .await
        .expect("the deferral");
    // Past the seven-day wait, the deferred proposal is offered again. The
    // wait outlives the session, so the login comes after the advance.
    app.clock.advance(SignedDuration::from_hours(24 * 7 + 1));
    let (token, _csrf) = login(&app).await;

    let text = page(&app, &token, "/inbox").await;
    assert!(text.contains("Asked again"), "{text}");
    assert!(text.contains("idea"), "the proposal is back: {text}");
}

/// a patch with a title AND another field keeps the
/// engine's line — the rename's two-line form stands only for a title-only
/// patch, compared against a default patch, never against a field list.
#[tokio::test]
async fn a_patch_with_another_field_keeps_the_engine_line() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let now = app.clock.now();
    let task = file(&app, ItemKind::Task, "Call the dentist", now).await;
    let mut change = no_change();
    change.ops.push(ChangeOp::Update {
        id: task,
        patch: ItemPatch {
            title: Some("Call the dentist again".into()),
            status: Some(ItemStatus::Done),
            ..ItemPatch::default()
        },
        reason: "the dream found it".into(),
    });
    proposal(
        &app,
        ProposalKind::Link,
        "rename and close",
        vec![task],
        change,
        Sensitivity::Normal,
        now,
    )
    .await;

    let text = page(&app, &token, "/inbox").await;
    assert!(
        text.contains("rename &quot;Call the dentist&quot; → &quot;Call the dentist again&quot;, status open → done"),
        "the engine's line stands: {text}"
    );
    assert!(!text.contains("was: Call the dentist"), "{text}");
}
