//! Chat commands.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use async_trait::async_trait;
use common::Testbed;
use jiff::SignedDuration;
use letopis_core::change::{ChangeOp, ChangeSet, ItemDraft, ItemPatch, RunKind, UndoTarget};
use letopis_core::chat::{ButtonAction, Command};
use letopis_core::error::{ModelError, StoreError};
use letopis_core::golden::{GoldenKind, NewGoldenCase};
use letopis_core::item::{ItemKind, ItemStatus, Sensitivity};
use letopis_core::model::{ModelRequest, ModelResponse, ProviderStatus};
use letopis_core::pages::{
    ArchiveBy, BuiltIn, KnowledgePage, ME_OWNER_KEY, PageBlock, PageScope, PageSection,
};
use letopis_core::passive::{NewPassiveRecord, PassiveKind};
use letopis_core::ports::SettingsAdminError;
use letopis_core::ports::{
    ChangeLogRead, Clock, GoldenRepo, ItemRead, KnowledgeWrite, KvStore, Models, PageRead,
    PassiveRepo, PreferenceRepo, ProposalRepo, VocabularyRepo,
};
use letopis_core::prefs::VocabularyEntry;
use letopis_core::proposal::{NewProposal, ProposalKind, ProposalState};
use letopis_engine::commands::{Commands, Reply, lower_sensitivity};
use letopis_engine::error::EngineError;
use letopis_engine::undo::Undoer;
use letopis_testkit::{Hook, HookedStore};
use serde_json::json;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// A command with no options.
fn cmd(name: &str) -> Command {
    Command {
        name: name.to_string(),
        options: Vec::new(),
    }
}

/// A `/forget` command for the option `n`.
fn forget(n: &str) -> Command {
    Command {
        name: "forget".to_string(),
        options: vec![("n".to_string(), n.to_string())],
    }
}

/// Seeds one item as a `Filing` run (so the change log shows a filing) and returns its id.
async fn seed_run(tb: &Testbed, title: &str) -> letopis_core::ids::ItemId {
    let set = ChangeSet {
        run: RunKind::Filing,
        capture: None,
        ops: vec![ChangeOp::Create {
            draft: ItemDraft::new(ItemKind::Task, title),
            reason: "said".to_string(),
        }],
        role: None,
        model: None,
    };
    tb.store
        .apply(set, tb.clock.now())
        .await
        .unwrap()
        .created(0)
        .unwrap()
}

/// A `/preferences` that shows the numbering and the vocabulary; the empty state first.
#[tokio::test]
async fn preferences_lists_numbered_rules_and_vocabulary() {
    let tb = Testbed::new();
    let cmds = Commands::new(tb.deps());

    let empty = cmds.run(&cmd("preferences")).await.unwrap();
    assert_eq!(
        empty.text,
        "No preferences yet. Correct me and I'll remember."
    );

    tb.store
        .add_preference("Trip ideas are intentions", None, tb.clock.now())
        .await
        .unwrap();
    tb.clock.advance(SignedDuration::from_mins(1));
    tb.store
        .add_preference("Keep receipts short", None, tb.clock.now())
        .await
        .unwrap();
    tb.store
        .add_vocabulary(
            &VocabularyEntry {
                heard: "kubernetis".to_string(),
                right: "Kubernetes".to_string(),
            },
            tb.clock.now(),
        )
        .await
        .unwrap();

    let reply = cmds.run(&cmd("preferences")).await.unwrap();
    assert_eq!(
        reply.text,
        "1. Trip ideas are intentions\n2. Keep receipts short\nkubernetis → Kubernetes"
    );

    let unknown = cmds.run(&cmd("nope")).await.unwrap();
    assert_eq!(
        unknown.text,
        "I don't know /nope. Try /status, /undo, /preferences, /forget, /proposals, \
         /quality, /tests, /eval, /page, /settings, /trust, /untrust, /sensitivity."
    );
}

/// `/forget 2` deactivates the right one; `/forget 9` gives the error text.
#[tokio::test]
async fn forget_deactivates_the_numbered_preference() {
    let tb = Testbed::new();
    let first = tb
        .store
        .add_preference("First rule", None, tb.clock.now())
        .await
        .unwrap();
    tb.clock.advance(SignedDuration::from_mins(1));
    let second = tb
        .store
        .add_preference("Second rule", None, tb.clock.now())
        .await
        .unwrap();
    let cmds = Commands::new(tb.deps());

    let reply = cmds.run(&forget("2")).await.unwrap();
    assert_eq!(reply.text, "Forgot: \"Second rule\"");
    let active = tb.store.active_preferences().await.unwrap();
    assert!(active.iter().any(|p| p.id == first.id), "the first stays");
    assert!(
        !active.iter().any(|p| p.id == second.id),
        "the second is gone"
    );

    let reply = cmds.run(&forget("9")).await.unwrap();
    assert_eq!(reply.text, "There's no preference number 9.");
    assert_eq!(tb.store.active_preferences().await.unwrap().len(), 1);
}

/// `/undo` undoes the newest filing run; a second `/undo` undoes the next one;
/// with none left → "Nothing to undo."
#[tokio::test]
async fn undo_walks_back_through_the_runs() {
    let tb = Testbed::new();
    let first = seed_run(&tb, "Call Ivan").await;
    tb.clock.advance(SignedDuration::from_mins(1));
    let second = seed_run(&tb, "Buy milk").await;
    let cmds = Commands::new(tb.deps());

    let reply = cmds.run(&cmd("undo")).await.unwrap();
    assert!(reply.text.starts_with("Undone:"), "{}", reply.text);
    assert!(reply.text.contains("Buy milk"), "{}", reply.text);
    assert_eq!(
        tb.store.item(second).await.unwrap().unwrap().status,
        ItemStatus::Removed
    );

    let reply = cmds.run(&cmd("undo")).await.unwrap();
    assert!(reply.text.contains("Call Ivan"), "{}", reply.text);
    assert_eq!(
        tb.store.item(first).await.unwrap().unwrap().status,
        ItemStatus::Removed
    );

    let reply = cmds.run(&cmd("undo")).await.unwrap();
    assert_eq!(reply.text, "Nothing to undo.");
}

/// A `Models` fake that only scripts the provider status (`/status` reads it, never calls).
struct StatusedModels {
    providers: Vec<ProviderStatus>,
}

#[async_trait]
impl Models for StatusedModels {
    async fn complete(&self, _request: ModelRequest) -> Result<ModelResponse, ModelError> {
        Err(ModelError::Unavailable {
            tried: vec!["the status test never calls a model".to_string()],
            retry_at: None,
            backed_off: true,
        })
    }
    async fn status(&self) -> Vec<ProviderStatus> {
        self.providers.clone()
    }
}

/// `/status` lists providers from a scripted status and the last runs.
#[tokio::test]
async fn status_lists_providers_and_runs() {
    let tb = Testbed::new();
    let mut deps = tb.deps();
    deps.models = Arc::new(StatusedModels {
        providers: vec![
            ProviderStatus {
                name: "qwen".to_string(),
                up: true,
                trusted: true,
                detail: None,
            },
            ProviderStatus {
                name: "codex".to_string(),
                up: false,
                trusted: false,
                detail: Some("backed off until 14:20".to_string()),
            },
        ],
    });
    tb.save_enriched_capture("hello").await;
    tb.seed(ItemKind::Task, "Call Ivan").await;
    seed_run(&tb, "Buy milk").await;

    let reply = Commands::new(deps).run(&cmd("status")).await.unwrap();

    assert!(reply.text.contains("✓ qwen · trusted"), "{}", reply.text);
    assert!(!reply.text.contains("codex (backed off until 14:20) ·"));
    assert!(
        reply.text.contains("✗ codex (backed off until 14:20)"),
        "{}",
        reply.text
    );
    assert!(
        reply.text.contains("captures in the last 24 h: 1"),
        "{}",
        reply.text
    );
    assert!(reply.text.contains("live items: 2"), "{}", reply.text);
    assert!(reply.text.contains("- filing"), "{}", reply.text);
    assert!(reply.text.contains("1 change(s)"), "{}", reply.text);
}

/// `/status` shows the passive line — the count and the last client at its local
/// time — and omits it while there are no passive records.
#[tokio::test]
async fn status_shows_the_passive_line() {
    let tb = Testbed::new();
    let cmds = Commands::new(tb.deps());

    let empty = cmds.run(&cmd("status")).await.unwrap();
    assert!(!empty.text.contains("passive records"), "{}", empty.text);

    let record = |key: &str| NewPassiveRecord {
        kind: PassiveKind::Visit,
        key: key.to_string(),
        title: "A visit".to_string(),
        location: "https://example.com".to_string(),
        text: "hello".to_string(),
        at: tb.clock.now(),
        meta: serde_json::json!({}),
    };
    tb.store
        .upsert_passive("collector", &[record("v1"), record("v2")], tb.clock.now())
        .await
        .unwrap();

    let reply = cmds.run(&cmd("status")).await.unwrap();
    assert!(
        reply
            .text
            .contains("passive records: 2 · last collector 2026-12-08 12:00"),
        "{}",
        reply.text
    );
}

/// `/quality` renders the correction table — per (role, model, ISO
/// week) of the last four weeks: kept, edited, undone — plus the proposal rates.
#[tokio::test]
async fn quality_renders_the_correction_table() {
    let tb = Testbed::new();
    let now = tb.clock.now();
    let day = SignedDuration::from_hours(24);
    // An attributed filing run creates three tasks; one is edited the next day, one
    // undone the same day, one untouched (kept).
    let create = |title: &str| ChangeSet {
        run: RunKind::Filing,
        capture: None,
        ops: vec![ChangeOp::Create {
            draft: ItemDraft::new(ItemKind::Task, title),
            reason: "filed".to_string(),
        }],
        role: Some("quick_pass".to_string()),
        model: Some("scripted".to_string()),
    };
    let edited = tb
        .store
        .apply(create("Fix the welder pump"), now)
        .await
        .unwrap();
    let edit_item = edited.created(0).unwrap();
    let undone_run = tb
        .store
        .apply(create("Call the dentist"), now)
        .await
        .unwrap();
    tb.store
        .apply(create("Water the plants"), now)
        .await
        .unwrap();
    tb.store
        .apply(
            ChangeSet {
                run: RunKind::Filing,
                capture: None,
                ops: vec![ChangeOp::Update {
                    id: edit_item,
                    patch: ItemPatch {
                        title: Some("Fix the welder pump (again)".to_string()),
                        ..ItemPatch::default()
                    },
                    reason: "the owner corrects it".to_string(),
                }],
                role: Some("quick_pass".to_string()),
                model: Some("scripted".to_string()),
            },
            now.saturating_add(day).unwrap_or(now),
        )
        .await
        .unwrap();
    tb.store
        .undo(UndoTarget::Run(undone_run.run), now)
        .await
        .unwrap();
    // One decided proposal, so the rates line shows.
    let proposal = tb
        .store
        .add_proposal(
            NewProposal {
                kind: ProposalKind::Link,
                summary: "Link the dentist task to Ivan".to_string(),
                evidence: Vec::new(),
                change: ChangeSet::new(RunKind::Tidy, None),
                sensitivity: Sensitivity::Normal,
                source_run: None,
            },
            now,
        )
        .await
        .unwrap();
    tb.store
        .decide_proposal(proposal.id, ProposalState::Accepted, now)
        .await
        .unwrap();

    let reply = Commands::new(tb.deps()).run(&cmd("quality")).await.unwrap();
    assert!(
        reply.text.contains("quality (last 4 weeks)"),
        "{}",
        reply.text
    );
    assert!(
        reply
            .text
            .contains("2026-W50 quick_pass/scripted: 1 kept, 1 edited, 1 undone"),
        "the week's row: {}",
        reply.text
    );
    assert!(
        reply
            .text
            .contains("proposals: link 1 accepted, 0 rejected, 0 open"),
        "the proposal rates: {}",
        reply.text
    );
}

/// `/quality` with nothing to measure says so.
#[tokio::test]
async fn quality_with_nothing_to_measure_says_so() {
    let tb = Testbed::new();
    let reply = Commands::new(tb.deps()).run(&cmd("quality")).await.unwrap();
    assert_eq!(
        reply.text,
        "Nothing to measure yet: no model-filed items, no proposals."
    );
}

/// `/tests` lists the golden cases numbered oldest first, and
/// `/tests remove <n>` deletes one; an unknown number is told, not crashed on.
#[tokio::test]
async fn tests_lists_cases_and_remove_deletes_one() {
    let tb = Testbed::new();
    let case = |text: &str| NewGoldenCase {
        kind: GoldenKind::Filing,
        capture_text: text.to_string(),
        conversation: Vec::new(),
        items: Vec::new(),
        expected: Vec::new(),
        answer_note: None,
        sensitivity: Sensitivity::Normal,
        source_run: None,
    };
    tb.store
        .add_golden(case("rtx 4070 12gb"), tb.clock.now())
        .await
        .unwrap();
    tb.store
        .add_golden(case("from the expenses import"), tb.clock.now())
        .await
        .unwrap();
    let cmds = Commands::new(tb.deps());
    let reply = cmds.run(&cmd("tests")).await.unwrap();
    assert!(
        reply.text.contains("1. filing \"rtx 4070 12gb\""),
        "{}",
        reply.text
    );
    assert!(
        reply
            .text
            .contains("2. filing \"from the expenses import\""),
        "{}",
        reply.text
    );
    assert!(
        reply.text.contains("/tests remove <n> deletes one."),
        "{}",
        reply.text
    );
    // `/tests remove 1` — the subcommand flattened into its name and `n`.
    let remove = Command {
        name: "tests".to_string(),
        options: vec![
            ("remove".to_string(), String::new()),
            ("n".to_string(), "1".to_string()),
        ],
    };
    let reply = cmds.run(&remove).await.unwrap();
    assert_eq!(reply.text, "Removed test case #1: \"rtx 4070 12gb\"");
    let reply = cmds.run(&cmd("tests")).await.unwrap();
    assert!(
        reply
            .text
            .contains("1. filing \"from the expenses import\""),
        "the survivor keeps its place: {}",
        reply.text
    );
    // An unknown number is told, not crashed on.
    let bad = Command {
        name: "tests".to_string(),
        options: vec![
            ("remove".to_string(), String::new()),
            ("n".to_string(), "9".to_string()),
        ],
    };
    let reply = cmds.run(&bad).await.unwrap();
    assert!(
        reply.text.contains("There's no test case number 9."),
        "{}",
        reply.text
    );
}

/// `/tests` with no cases yet points at the button.
#[tokio::test]
async fn tests_with_no_cases_points_at_the_button() {
    let tb = Testbed::new();
    let reply = Commands::new(tb.deps()).run(&cmd("tests")).await.unwrap();
    assert_eq!(
        reply.text,
        "No test cases yet. Correct a filing and press Add to tests."
    );
}

/// `/tests` stays within Discord's message limit (1900): 30 cases with long
/// texts render to at most 1900 characters, the list ends with "…and N more" and
/// the footer still shows.
#[tokio::test]
async fn tests_stays_within_the_discord_limit() {
    let tb = Testbed::new();
    for i in 0..30 {
        let long = "x".repeat(200);
        let case = NewGoldenCase {
            kind: GoldenKind::Filing,
            capture_text: format!("{i}: {long}"),
            conversation: Vec::new(),
            items: Vec::new(),
            expected: Vec::new(),
            answer_note: None,
            sensitivity: Sensitivity::Normal,
            source_run: None,
        };
        tb.store.add_golden(case, tb.clock.now()).await.unwrap();
    }
    let reply = Commands::new(tb.deps()).run(&cmd("tests")).await.unwrap();
    let chars = reply.text.chars().count();
    assert!(chars <= 1900, "the reply is {chars} chars: {}", reply.text);
    assert!(
        reply.text.contains("…and "),
        "the list ends with …and N more: {}",
        reply.text
    );
    assert!(
        reply.text.contains("/tests remove <n> deletes one."),
        "the footer survives: {}",
        reply.text
    );
    let shown = reply
        .text
        .lines()
        .filter(|l| l.starts_with(|c: char| c.is_ascii_digit()))
        .count();
    assert!(shown < 30, "only some cases are listed: {shown}");
}

/// Creates a page on `scope` (optionally filled with `sections`), as the dream would.
async fn make_page(
    tb: &Testbed,
    question: &str,
    scope: PageScope,
    built_in: Option<BuiltIn>,
    sections: Vec<PageSection>,
) -> letopis_core::ids::PageId {
    let mut set = ChangeSet::new(RunKind::Page, None);
    set.ops.push(ChangeOp::CreatePage {
        question: question.to_string(),
        scope: scope.clone(),
        built_in,
        sensitivity: Sensitivity::Normal,
        reason: "test fixture".to_string(),
    });
    tb.store.apply(set, tb.clock.now()).await.unwrap();
    let page = tb
        .store
        .page_by_scope(&scope)
        .await
        .unwrap()
        .expect("the page");
    if !sections.is_empty() {
        let mut fill = ChangeSet::new(RunKind::Page, None);
        fill.ops.push(ChangeOp::UpdatePage {
            id: page.id,
            question: None,
            sections,
            sensitivity: Sensitivity::Normal,
            archived: false,
            refreshed_at: Some(tb.clock.now()),
            reason: "test fixture".to_string(),
        });
        tb.store.apply(fill, tb.clock.now()).await.unwrap();
    }
    page.id
}

/// A `/page` with no pages says what the command is for; with pages it lists them
/// numbered with the footer, `me` shows the user's page, a person's name finds the
/// person page, and an unknown name says so.
#[tokio::test]
async fn page_lists_and_shows() {
    let tb = Testbed::new();
    let cmds = Commands::new(tb.deps());

    let empty = cmds.run(&cmd("page")).await.unwrap();
    assert!(
        empty.text.starts_with("No pages yet."),
        "the empty state: {}",
        empty.text
    );

    make_page(
        &tb,
        "Who am I?",
        PageScope::Me,
        Some(BuiltIn::Me),
        Vec::new(),
    )
    .await;
    let mira = tb.seed(ItemKind::Person, "Mira").await;
    let hiking = tb.seed(ItemKind::Note, "Mira loves hiking").await;
    make_page(
        &tb,
        "Who is Mira to me?",
        PageScope::Person { item: mira },
        Some(BuiltIn::Person),
        vec![PageSection {
            name: "Likes".to_string(),
            blocks: vec![PageBlock::new("loves hiking", vec![hiking])],
        }],
    )
    .await;

    let list = cmds.run(&cmd("page")).await.unwrap();
    assert!(list.text.contains("pages:"), "{}", list.text);
    assert!(list.text.contains("Who am I? (me)"), "{}", list.text);
    assert!(
        list.text.contains("Who is Mira to me? (person)"),
        "{}",
        list.text
    );
    assert!(
        list.text
            .contains("/page show <name> shows one, /page archive <name> archives one."),
        "the footer: {}",
        list.text
    );

    let me = cmds
        .run(&Command {
            name: "page".to_string(),
            options: vec![
                ("show".to_string(), String::new()),
                ("name".to_string(), "me".to_string()),
            ],
        })
        .await
        .unwrap();
    assert!(me.text.contains("Who am I?"), "{}", me.text);
    assert!(me.text.contains("me page"), "{}", me.text);

    // The person page is found by the person's name, not only by its question.
    let by_name = cmds
        .run(&Command {
            name: "page".to_string(),
            options: vec![
                ("show".to_string(), String::new()),
                ("name".to_string(), "mira".to_string()),
            ],
        })
        .await
        .unwrap();
    assert!(
        by_name.text.contains("Who is Mira to me?"),
        "the person page by name: {}",
        by_name.text
    );
    assert!(by_name.text.contains("loves hiking"), "{}", by_name.text);

    let unknown = cmds
        .run(&Command {
            name: "page".to_string(),
            options: vec![
                ("show".to_string(), String::new()),
                ("name".to_string(), "nobody".to_string()),
            ],
        })
        .await
        .unwrap();
    assert!(
        unknown
            .text
            .contains("I don't have a page about \"nobody\". Try /page show to see what I keep."),
        "the unknown name points at the list subcommand (fix round 2, item 22): {}",
        unknown.text
    );
}

/// `/page show <name>`, as the adapters flatten it.
fn show_cmd(name: &str) -> Command {
    Command {
        name: "page".to_string(),
        options: vec![
            ("show".to_string(), String::new()),
            ("name".to_string(), name.to_string()),
        ],
    }
}

/// `/page show <name>`, unwrapped.
async fn show_page(cmds: &Commands, name: &str) -> Reply {
    cmds.run(&show_cmd(name)).await.unwrap()
}

/// `/page <owner name>` shows the user's page exactly as `me` does. Each
/// piece of the match has its own query: the stored title carries spaces (the
/// stored-side trim), the Latin "zhechka" meets the Cyrillic alias "Жечка" (only
/// `fold` makes them one name), and the spaces around the asked name (the
/// asked-side trim). With no me page yet, the user's name gets `me`'s "not yet"
/// reply, not a search miss.
#[tokio::test]
async fn page_shows_the_owners_page_by_title_and_alias() {
    let tb = Testbed::new();
    let cmds = Commands::new(tb.deps());
    // The title keeps its spaces: the store trims aliases, not titles.
    let mut draft = ItemDraft::new(ItemKind::Person, " Azhar ");
    draft.aliases = vec!["Жечка".to_string()];
    let owner = tb.seed_draft(draft).await;
    tb.store
        .kv_set(ME_OWNER_KEY, &json!({ "item": owner }))
        .await
        .unwrap();
    let fact = tb.seed(ItemKind::Note, "Matcha every morning").await;
    make_page(
        &tb,
        "Who am I?",
        PageScope::Me,
        Some(BuiltIn::Me),
        vec![PageSection {
            name: "Facts".to_string(),
            blocks: vec![PageBlock::new("drinks matcha", vec![fact])],
        }],
    )
    .await;
    let me = show_page(&cmds, "me").await;
    // A clean query against the spaced title: only the stored-side trim matches.
    let by_title = show_page(&cmds, "azhar").await;
    assert_eq!(
        by_title.text, me.text,
        "the title matches `me` once the stored spaces are trimmed"
    );
    // Latin for the Cyrillic alias: only `fold` makes them one name.
    let by_alias_latin = show_page(&cmds, "zhechka").await;
    assert_eq!(
        by_alias_latin.text, me.text,
        "the Latin query matches the Cyrillic alias"
    );
    // Spaces around the asked name: only the asked-side trim matches.
    let by_alias_spaces = show_page(&cmds, "  Жечка  ").await;
    assert_eq!(
        by_alias_spaces.text, me.text,
        "the alias matches `me` once the asked spaces are trimmed"
    );
    assert!(me.text.contains("Who am I?"), "{}", me.text);
    assert!(me.text.contains("me page"), "{}", me.text);
    // No me page yet: the user's name gets `me`'s reply, not a search miss.
    let tb2 = Testbed::new();
    let cmds2 = Commands::new(tb2.deps());
    let owner2 = tb2.seed(ItemKind::Person, "Azhar").await;
    tb2.store
        .kv_set(ME_OWNER_KEY, &json!({ "item": owner2 }))
        .await
        .unwrap();
    let no_page = show_page(&cmds2, "Azhar").await;
    assert_eq!(
        no_page.text,
        "I don't have your page yet — tell me something about yourself and it fills up.",
        "the owner's name with no page yet gets `me`'s reply"
    );
}

/// A failed read of the user in `/page <name>` is the command's
/// error, never "I don't have a page about …" — the kv read behind the user marker
/// refuses, and the user item read refuses; each error names the read that refused.
#[tokio::test]
async fn page_owner_read_failures_are_the_commands_error() {
    let tb = Testbed::new();
    let owner = tb.seed(ItemKind::Person, "Azhar").await;
    tb.store
        .kv_set(ME_OWNER_KEY, &json!({ "item": owner }))
        .await
        .unwrap();
    // The kv read behind the marker refuses.
    let mut deps = tb.deps();
    deps.store = Arc::new(HookedStore::new(tb.store.clone(), |name| {
        if name == "kv_get" {
            Hook::Fail(StoreError::Backend("the kv read refused".into()))
        } else {
            Hook::Pass
        }
    }));
    let error = Commands::new(deps)
        .run(&show_cmd("Azhar"))
        .await
        .unwrap_err();
    assert!(matches!(error, EngineError::Store(_)), "{error}");
    assert!(
        error.to_string().contains("kv"),
        "the kv read named: {error}"
    );
    // The user item read refuses: the kv read goes through, the marker is there,
    // and the first item read — the user's — is the one that fails.
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let mut deps = tb.deps();
    deps.store = Arc::new(HookedStore::new(tb.store.clone(), move |name| {
        if name == "item" && counter.fetch_add(1, Ordering::SeqCst) == 0 {
            Hook::Fail(StoreError::Backend("the owner item read refused".into()))
        } else {
            Hook::Pass
        }
    }));
    let error = Commands::new(deps)
        .run(&show_cmd("Azhar"))
        .await
        .unwrap_err();
    assert!(matches!(error, EngineError::Store(_)), "{error}");
    assert!(
        error.to_string().contains("owner item"),
        "the owner item read named: {error}"
    );
}

/// Two pages matched through their scope item's title come back in
/// `list_pages` order (newest update first) — the batched scope-item read keeps the
/// same order the per-page `item` reads had.
#[tokio::test]
async fn page_matching_by_scope_title_keeps_the_list_order() {
    let tb = Testbed::new();
    let cmds = Commands::new(tb.deps());
    let mira = tb.seed(ItemKind::Person, "Mira").await;
    tb.clock.advance(SignedDuration::from_secs(1));
    let mira_jr = tb.seed(ItemKind::Person, "Mira junior").await;
    make_page(
        &tb,
        "Who is she to me?",
        PageScope::Person { item: mira },
        Some(BuiltIn::Person),
        Vec::new(),
    )
    .await;
    tb.clock.advance(SignedDuration::from_secs(1));
    make_page(
        &tb,
        "Who is the junior?",
        PageScope::Person { item: mira_jr },
        Some(BuiltIn::Person),
        Vec::new(),
    )
    .await;

    let reply = cmds
        .run(&Command {
            name: "page".to_string(),
            options: vec![
                ("show".to_string(), String::new()),
                ("name".to_string(), "mira".to_string()),
            ],
        })
        .await
        .unwrap();

    assert!(
        reply.text.contains("2 pages match \"mira\":"),
        "both pages match: {}",
        reply.text
    );
    let lines: Vec<&str> = reply.text.lines().filter(|l| l.starts_with("- ")).collect();
    assert_eq!(lines.len(), 2, "both pages are listed: {}", reply.text);
    assert_eq!(lines[0], "- Who is the junior?", "newest update first");
    assert_eq!(lines[1], "- Who is she to me?", "then the older page");
}

/// `/page archive <name>` archives the page — a logged run, the sections kept — and
/// `/undo` brings it back; archiving twice says so.
#[tokio::test]
async fn page_archive_archives_and_undo_restores() {
    let tb = Testbed::new();
    let cmds = Commands::new(tb.deps());
    let car = tb.seed(ItemKind::Project, "The car").await;
    let scope = PageScope::Project { item: car };
    let belt = tb.seed(ItemKind::Task, "Change the belt").await;
    make_page(
        &tb,
        "What is going on with the car?",
        scope.clone(),
        None,
        vec![PageSection {
            name: "State".to_string(),
            blocks: vec![PageBlock::new("the belt is due", vec![belt])],
        }],
    )
    .await;

    let archive = Command {
        name: "page".to_string(),
        options: vec![
            ("archive".to_string(), String::new()),
            ("name".to_string(), "car".to_string()),
        ],
    };
    let reply = cmds.run(&archive).await.unwrap();
    assert!(
        reply.text.starts_with("Archived:"),
        "the archive reply: {}",
        reply.text
    );
    let page: KnowledgePage = tb.store.page_by_scope(&scope).await.unwrap().unwrap();
    assert!(page.archived, "the page is archived");
    assert_eq!(page.sections.len(), 1, "the sections are kept");
    assert_eq!(
        page.archived_by,
        Some(ArchiveBy::Owner),
        "the store keeps who archived it (fix round 1, item 7)"
    );
    // The run is logged, so /undo brings it back.
    let undo = cmds.run(&cmd("undo")).await.unwrap();
    assert!(undo.text.starts_with("Undone:"), "{}", undo.text);
    let page: KnowledgePage = tb.store.page_by_scope(&scope).await.unwrap().unwrap();
    assert!(!page.archived, "the undo restores the page");

    // Archiving it again works; archiving an already-archived page says so.
    cmds.run(&archive).await.unwrap();
    let again = cmds.run(&archive).await.unwrap();
    assert!(
        again.text.contains("already archived"),
        "the second archive: {}",
        again.text
    );

    // An unknown name says so, and points at /page show.
    let unknown = Command {
        name: "page".to_string(),
        options: vec![
            ("archive".to_string(), String::new()),
            ("name".to_string(), "nobody".to_string()),
        ],
    };
    let reply = cmds.run(&unknown).await.unwrap();
    assert!(
        reply.text.contains("Try /page show to see what I keep."),
        "the unknown-name archive reply: {}",
        reply.text
    );
}

/// `/page archive` whose write the store refuses says the page changed just now, and
/// leaves the page alone.
#[tokio::test]
async fn page_archive_says_the_page_changed_when_the_store_refuses() {
    let tb = Testbed::new();
    let car = tb.seed(ItemKind::Project, "The car").await;
    let scope = PageScope::Project { item: car };
    let page_id = make_page(
        &tb,
        "What is going on with the car?",
        scope.clone(),
        None,
        Vec::new(),
    )
    .await;
    let mut deps = tb.deps();
    deps.store = Arc::new(HookedStore::new(tb.store.clone(), |name| {
        if name == "apply_if_unchanged" {
            Hook::Fail(StoreError::Conflict("page changed just now".into()))
        } else {
            Hook::Pass
        }
    }));
    let cmds = Commands::new(deps);

    let reply = cmds
        .run(&Command {
            name: "page".to_string(),
            options: vec![
                ("archive".to_string(), String::new()),
                ("name".to_string(), "car".to_string()),
            ],
        })
        .await
        .unwrap();

    assert_eq!(
        reply.text, "That page changed just now. Try again.",
        "the refused archive says so and nothing else"
    );
    let page: KnowledgePage = tb.store.page(page_id).await.unwrap().unwrap();
    assert!(!page.archived, "the page stays live");
}

/// A settings admin that records what it was asked and answers with canned text.
#[derive(Default)]
struct FakeAdmin {
    calls: std::sync::Mutex<Vec<String>>,
}

#[async_trait]
impl letopis_core::ports::SettingsAdmin for FakeAdmin {
    async fn show(&self, section: Option<&str>) -> Result<String, SettingsAdminError> {
        self.calls.lock().unwrap().push(format!("show {section:?}"));
        Ok("shown".to_string())
    }
    async fn set(&self, path: &str, value: &str) -> Result<String, SettingsAdminError> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("set {path} {value}"));
        Ok("did set".to_string())
    }
    async fn history(&self, limit: u32) -> Result<String, SettingsAdminError> {
        self.calls.lock().unwrap().push(format!("history {limit}"));
        Ok("hist".to_string())
    }
    async fn undo(&self, id: &str) -> Result<String, SettingsAdminError> {
        self.calls.lock().unwrap().push(format!("undo {id}"));
        Err(SettingsAdminError("store down".to_string()))
    }
    async fn apply(&self) -> Result<String, SettingsAdminError> {
        self.calls.lock().unwrap().push("apply".to_string());
        Ok("applied".to_string())
    }
    async fn trust(&self, provider: &str, confirmed: bool) -> Result<String, SettingsAdminError> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("trust {provider} {confirmed}"));
        Ok(if confirmed { "trusted" } else { "warning" }.to_string())
    }
    async fn untrust(&self, provider: &str) -> Result<String, SettingsAdminError> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("untrust {provider}"));
        Ok("untrusted".to_string())
    }
}

fn trust_cmd(name: &str, options: &[(&str, &str)]) -> Command {
    Command {
        name: name.to_string(),
        options: options
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect(),
    }
}

/// `/trust` reaches the admin as confirmed only for `confirm:true`; `confirm:false` is the
/// warning and `/untrust` needs no confirmation.
#[tokio::test]
async fn trust_commands_reach_the_admin_and_confirm_false_does_not_confirm() {
    let tb = Testbed::new();
    let admin = Arc::new(FakeAdmin::default());
    let cmds = Commands::new(tb.deps()).with_settings(admin.clone());
    let warn = cmds
        .run(&trust_cmd(
            "trust",
            &[("provider", "codex"), ("confirm", "false")],
        ))
        .await
        .unwrap();
    assert_eq!(warn.text, "warning");
    let done = cmds
        .run(&trust_cmd(
            "trust",
            &[("provider", "codex"), ("confirm", "true")],
        ))
        .await
        .unwrap();
    assert_eq!(done.text, "trusted");
    let off = cmds
        .run(&trust_cmd("untrust", &[("provider", "codex")]))
        .await
        .unwrap();
    assert_eq!(off.text, "untrusted");
    assert_eq!(
        *admin.calls.lock().unwrap(),
        vec!["trust codex false", "trust codex true", "untrust codex"]
    );
}

fn settings_cmd(options: &[(&str, &str)]) -> Command {
    Command {
        name: "settings".to_string(),
        options: options
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect(),
    }
}

/// `/settings` reaches the admin with the flattened subcommand and its parameters; a store
/// failure is a reply, and without an admin the command says it is not available.
#[tokio::test]
async fn settings_routes_each_subcommand_to_the_admin() {
    let tb = Testbed::new();
    let admin = Arc::new(FakeAdmin::default());
    let cmds = Commands::new(tb.deps()).with_settings(admin.clone());
    let set = settings_cmd(&[("set", ""), ("key", "schedule.morning"), ("value", "07:00")]);
    assert_eq!(cmds.run(&set).await.unwrap().text, "did set");
    assert_eq!(
        cmds.run(&settings_cmd(&[("show", "")])).await.unwrap().text,
        "shown"
    );
    cmds.run(&settings_cmd(&[("show", ""), ("section", "schedule")]))
        .await
        .unwrap();
    assert_eq!(
        cmds.run(&settings_cmd(&[("history", "")]))
            .await
            .unwrap()
            .text,
        "hist"
    );
    let undo = cmds
        .run(&settings_cmd(&[("undo", ""), ("id", "abcdef12")]))
        .await
        .unwrap();
    assert_eq!(undo.text, "Settings failed: store down");
    assert_eq!(
        cmds.run(&settings_cmd(&[("apply", "")]))
            .await
            .unwrap()
            .text,
        "applied"
    );
    assert_eq!(
        *admin.calls.lock().unwrap(),
        vec![
            "set schedule.morning 07:00",
            "show None",
            "show Some(\"schedule\")",
            "history 10",
            "undo abcdef12",
            "apply"
        ]
    );
}

#[tokio::test]
async fn settings_without_an_admin_is_not_available() {
    let tb = Testbed::new();
    let cmds = Commands::new(tb.deps());
    let reply = cmds.run(&settings_cmd(&[("apply", "")])).await.unwrap();
    assert_eq!(reply.text, "Settings are not available here.");
}

/// Missing arguments and an unknown subcommand get a usage reply and never reach the admin;
/// a long admin answer or error is cut to the platform limit.
#[tokio::test]
async fn settings_usage_replies_and_the_reply_cap() {
    let tb = Testbed::new();
    let admin = Arc::new(FakeAdmin::default());
    let cmds = Commands::new(tb.deps()).with_settings(admin.clone());
    let no_value = cmds
        .run(&settings_cmd(&[("set", ""), ("key", "schedule.morning")]))
        .await
        .unwrap();
    assert!(
        no_value.text.starts_with("Which setting?"),
        "{}",
        no_value.text
    );
    let no_id = cmds.run(&settings_cmd(&[("undo", "")])).await.unwrap();
    assert!(no_id.text.starts_with("Which change?"), "{}", no_id.text);
    let none = cmds.run(&settings_cmd(&[])).await.unwrap();
    assert!(none.text.starts_with("Try /settings show"), "{}", none.text);
    assert!(admin.calls.lock().unwrap().is_empty());

    struct Long;
    #[async_trait]
    impl letopis_core::ports::SettingsAdmin for Long {
        async fn show(&self, _: Option<&str>) -> Result<String, SettingsAdminError> {
            Ok("x".repeat(5000))
        }
        async fn set(&self, _: &str, _: &str) -> Result<String, SettingsAdminError> {
            Err(SettingsAdminError("e".repeat(5000)))
        }
        async fn history(&self, _: u32) -> Result<String, SettingsAdminError> {
            Ok(String::new())
        }
        async fn undo(&self, _: &str) -> Result<String, SettingsAdminError> {
            Ok(String::new())
        }
        async fn apply(&self) -> Result<String, SettingsAdminError> {
            Ok(String::new())
        }
    }
    let cmds = Commands::new(tb.deps()).with_settings(Arc::new(Long));
    let shown = cmds.run(&settings_cmd(&[("show", "")])).await.unwrap();
    assert!(shown.text.chars().count() <= 1900 && shown.text.ends_with("… (cut)"));
    let failed = cmds
        .run(&settings_cmd(&[("set", ""), ("key", "a"), ("value", "b")]))
        .await
        .unwrap();
    assert!(failed.text.starts_with("Settings failed: "));
    assert!(failed.text.chars().count() <= 1900 && failed.text.ends_with("… (cut)"));
}

/// A status source that returns fixed lines.
struct FixedStatus(Vec<String>);

#[async_trait]
impl letopis_core::ports::StatusSource for FixedStatus {
    async fn status_lines(&self) -> Vec<String> {
        self.0.clone()
    }
}

/// `/status` appends every status source's lines, in the order the sources were added.
#[tokio::test]
async fn status_appends_the_status_sources_in_order() {
    let tb = Testbed::new();
    let commands = Commands::new(tb.deps())
        .with_status_source(Arc::new(FixedStatus(vec!["first source".to_string()])))
        .with_status_source(Arc::new(FixedStatus(vec![
            "second source a".to_string(),
            "second source b".to_string(),
        ])));

    let reply = commands.run(&cmd("status")).await.unwrap();

    let at = |needle: &str| {
        reply
            .text
            .find(needle)
            .unwrap_or_else(|| panic!("{}", reply.text))
    };
    assert!(at("first source") < at("second source a"));
    assert!(at("second source a") < at("second source b"));
    assert!(at("live items") < at("first source"), "{}", reply.text);
}

/// A `/sensitivity` command with the given options.
fn sensitivity_cmd(pairs: &[(&str, &str)]) -> Command {
    Command {
        name: "sensitivity".to_string(),
        options: pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect(),
    }
}

/// The list holds only the sensitive items that are not removed, numbered
/// newest first with the footer.
#[tokio::test]
async fn sensitivity_lists_only_sensitive_items_numbered() {
    let tb = Testbed::new();
    tb.seed_item(ItemKind::Note, "Old secret", Sensitivity::Sensitive)
        .await;
    tb.clock.advance(SignedDuration::from_mins(1));
    tb.seed(ItemKind::Note, "Plain note").await;
    tb.clock.advance(SignedDuration::from_mins(1));
    tb.seed_item(ItemKind::Note, "New secret", Sensitivity::Sensitive)
        .await;
    tb.clock.advance(SignedDuration::from_mins(1));
    let removed = tb.item_titled("Old secret").await.id;
    tb.set_status(removed, ItemStatus::Removed).await;

    let reply = Commands::new(tb.deps())
        .run(&cmd("sensitivity"))
        .await
        .unwrap();
    assert_eq!(
        reply.text,
        "sensitive items:\n1. note \"New secret\"\n/sensitivity <n> normal lowers one."
    );
    assert!(
        !reply.text.contains("Old secret"),
        "the removed one is out: {}",
        reply.text
    );
    assert!(
        !reply.text.contains("Plain note"),
        "the normal one is out: {}",
        reply.text
    );
}

/// With nothing marked sensitive, the command says so.
#[tokio::test]
async fn sensitivity_with_none_says_so() {
    let tb = Testbed::new();
    tb.seed(ItemKind::Note, "Plain note").await;
    let reply = Commands::new(tb.deps())
        .run(&cmd("sensitivity"))
        .await
        .unwrap();
    assert_eq!(reply.text, "Nothing is marked sensitive.");
}

/// A number with the `normal` level asks to confirm: the title, the confirm
/// button holding the item and its `updated_at`, and nothing changes.
#[tokio::test]
async fn a_number_and_normal_asks_to_confirm_and_changes_nothing() {
    let tb = Testbed::new();
    let secret = tb
        .seed_item(ItemKind::Note, "Private note", Sensitivity::Sensitive)
        .await;
    let seen = tb
        .store
        .item(secret)
        .await
        .unwrap()
        .unwrap()
        .updated_at
        .as_microsecond();
    let reply = Commands::new(tb.deps())
        .run(&sensitivity_cmd(&[("n", "1"), ("level", "normal")]))
        .await
        .unwrap();
    assert_eq!(
        reply.text,
        "Make \"Private note\" normal? Models and apps you have not trusted could then see it."
    );
    assert_eq!(reply.buttons.len(), 1, "the one confirm button");
    assert_eq!(reply.buttons[0].label, "Yes, make it normal");
    assert_eq!(
        reply.buttons[0].action,
        ButtonAction::LowerSensitivity { item: secret, seen }
    );
    assert_eq!(
        tb.store.item(secret).await.unwrap().unwrap().sensitivity,
        Sensitivity::Sensitive,
        "nothing changed"
    );
}

/// A bad number, a level that is not `normal`, or a level without a number:
/// the hint or the list, and nothing changes.
#[tokio::test]
async fn a_bad_number_or_level_changes_nothing() {
    let tb = Testbed::new();
    let secret = tb
        .seed_item(ItemKind::Note, "Private note", Sensitivity::Sensitive)
        .await;
    let cmds = Commands::new(tb.deps());
    let bad = cmds
        .run(&sensitivity_cmd(&[("n", "9"), ("level", "normal")]))
        .await
        .unwrap();
    assert_eq!(bad.text, "There is no sensitive item number 9.");
    let raised = cmds
        .run(&sensitivity_cmd(&[("n", "1"), ("level", "sensitive")]))
        .await
        .unwrap();
    assert_eq!(
        raised.text, "To make one normal: /sensitivity <n> normal",
        "raising is not offered"
    );
    let bare = cmds.run(&sensitivity_cmd(&[("n", "1")])).await.unwrap();
    assert_eq!(
        bare.text, "To make one normal: /sensitivity <n> normal",
        "a number without the level gets the hint"
    );
    let levelless = cmds
        .run(&sensitivity_cmd(&[("level", "normal")]))
        .await
        .unwrap();
    assert!(
        levelless.text.starts_with("sensitive items:"),
        "a level without a number lists: {}",
        levelless.text
    );
    assert_eq!(
        tb.store.item(secret).await.unwrap().unwrap().sensitivity,
        Sensitivity::Sensitive,
        "nothing changed"
    );
}

/// The confirm press lowers the item as one logged, undoable user run: the
/// item normal, the provenance untouched, the history reason the chat's own,
/// and the undo brings `Sensitive` back.
#[tokio::test]
async fn confirming_lowers_it_as_one_undoable_run() {
    let tb = Testbed::new();
    let secret = tb
        .seed_item(ItemKind::Note, "Private note", Sensitivity::Sensitive)
        .await;
    let before = tb.store.item(secret).await.unwrap().unwrap();
    let deps = tb.deps();
    let reply = lower_sensitivity(&deps, secret, before.updated_at.as_microsecond())
        .await
        .unwrap();
    assert_eq!(reply.text, "\"Private note\" is now normal.");
    assert_eq!(reply.buttons.len(), 1, "the Undo button");
    assert_eq!(reply.buttons[0].label, "Undo");
    let ButtonAction::Undo(UndoTarget::Run(run)) = reply.buttons[0].action else {
        panic!("the undo button: {:?}", reply.buttons[0].action);
    };
    let after = tb.store.item(secret).await.unwrap().unwrap();
    assert_eq!(after.sensitivity, Sensitivity::Normal);
    assert_eq!(
        after.provenance, before.provenance,
        "the provenance is untouched"
    );
    let rows = tb.store.run_changes(run).await.unwrap();
    let row = rows
        .iter()
        .find(|row| row.item == Some(secret))
        .expect("the change row");
    let ChangeOp::Update { reason, .. } = &row.op else {
        panic!("an update op: {:?}", row.op);
    };
    assert_eq!(reason, "lowered from chat");
    Undoer::new(tb.deps())
        .undo(UndoTarget::Run(run))
        .await
        .unwrap();
    assert_eq!(
        tb.store.item(secret).await.unwrap().unwrap().sensitivity,
        Sensitivity::Sensitive,
        "the undo restores the mark"
    );
}

/// An item that moved after the question: the press says so and changes
/// nothing. The clock advances before the touch, so `updated_at`
/// really moves.
#[tokio::test]
async fn confirming_after_the_item_changed_does_nothing() {
    let tb = Testbed::new();
    let secret = tb
        .seed_item(ItemKind::Note, "Private note", Sensitivity::Sensitive)
        .await;
    let seen = tb
        .store
        .item(secret)
        .await
        .unwrap()
        .unwrap()
        .updated_at
        .as_microsecond();
    tb.clock.advance(SignedDuration::from_hours(1));
    let touch = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Update {
            id: secret,
            patch: ItemPatch {
                body: Some("touched".to_string()),
                ..ItemPatch::default()
            },
            reason: "test fixture".to_string(),
        }],
        role: None,
        model: None,
    };
    tb.store.apply(touch, tb.clock.now()).await.unwrap();
    let reply = lower_sensitivity(&tb.deps(), secret, seen).await.unwrap();
    assert_eq!(
        reply.text,
        "\"Private note\" changed since I asked. Run /sensitivity again."
    );
    assert!(reply.buttons.is_empty(), "no button on the refusal");
    assert_eq!(
        tb.store.item(secret).await.unwrap().unwrap().sensitivity,
        Sensitivity::Sensitive,
        "nothing changed"
    );
}

/// A change between the press's read and the edit itself is a `Conflict`:
/// the press answers the same "changed since I asked" and changes nothing.
#[tokio::test]
async fn a_change_between_the_read_and_the_edit_is_a_conflict() {
    let tb = Testbed::new();
    let secret = tb
        .seed_item(ItemKind::Note, "Private note", Sensitivity::Sensitive)
        .await;
    let seen = tb
        .store
        .item(secret)
        .await
        .unwrap()
        .unwrap()
        .updated_at
        .as_microsecond();
    let touch = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Update {
            id: secret,
            patch: ItemPatch {
                body: Some("touched".to_string()),
                ..ItemPatch::default()
            },
            reason: "test fixture".to_string(),
        }],
        role: None,
        model: None,
    };
    let at = tb.clock.now() + SignedDuration::from_hours(1);
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let inner = tb.store.clone();
    let mut deps = tb.deps();
    deps.store = Arc::new(HookedStore::new(tb.store.clone(), move |name| {
        // The second `item` read is the edit's own: the item moves between
        // the press's read and the edit.
        if name == "item" && counter.fetch_add(1, Ordering::SeqCst) == 1 {
            let inner = inner.clone();
            let touch = touch.clone();
            Hook::Run(Box::pin(async move {
                inner.apply(touch, at).await.unwrap();
            }))
        } else {
            Hook::Pass
        }
    }));
    let reply = lower_sensitivity(&deps, secret, seen).await.unwrap();
    assert_eq!(
        reply.text,
        "\"Private note\" changed since I asked. Run /sensitivity again."
    );
    assert_eq!(
        tb.store.item(secret).await.unwrap().unwrap().sensitivity,
        Sensitivity::Sensitive,
        "nothing changed"
    );
}

/// Pressing twice: the second says the item is already normal.
#[tokio::test]
async fn confirming_twice_says_already_normal() {
    let tb = Testbed::new();
    let secret = tb
        .seed_item(ItemKind::Note, "Private note", Sensitivity::Sensitive)
        .await;
    let deps = tb.deps();
    let seen = tb
        .store
        .item(secret)
        .await
        .unwrap()
        .unwrap()
        .updated_at
        .as_microsecond();
    lower_sensitivity(&deps, secret, seen).await.unwrap();
    let seen = tb
        .store
        .item(secret)
        .await
        .unwrap()
        .unwrap()
        .updated_at
        .as_microsecond();
    let reply = lower_sensitivity(&deps, secret, seen).await.unwrap();
    assert_eq!(reply.text, "\"Private note\" is already normal.");
    assert!(reply.buttons.is_empty(), "no button on the answer");
}

/// A press on a gone or missing item says so.
#[tokio::test]
async fn a_missing_or_removed_item_is_gone() {
    let tb = Testbed::new();
    let deps = tb.deps();
    let missing = letopis_core::ids::ItemId::new();
    let reply = lower_sensitivity(&deps, missing, 0).await.unwrap();
    assert_eq!(reply.text, "That item is gone.");
    let secret = tb
        .seed_item(ItemKind::Note, "Private note", Sensitivity::Sensitive)
        .await;
    tb.set_status(secret, ItemStatus::Removed).await;
    let seen = tb
        .store
        .item(secret)
        .await
        .unwrap()
        .unwrap()
        .updated_at
        .as_microsecond();
    let reply = lower_sensitivity(&deps, secret, seen).await.unwrap();
    assert_eq!(
        reply.text, "That item is gone.",
        "the removed one is gone too"
    );
}

/// The number is read again when it arrives: an item marked sensitive between
/// the list and the number puts the question on the item that is at `n` now,
/// and pressing changes that one.
#[tokio::test]
async fn the_number_names_the_item_that_is_there_now() {
    let tb = Testbed::new();
    let first = tb
        .seed_item(ItemKind::Note, "Alpha", Sensitivity::Sensitive)
        .await;
    let list = Commands::new(tb.deps())
        .run(&cmd("sensitivity"))
        .await
        .unwrap();
    assert!(list.text.contains("1. note \"Alpha\""), "{}", list.text);
    // A second sensitive item arrives: number 1 is the new one now.
    tb.clock.advance(SignedDuration::from_mins(1));
    let second = tb
        .seed_item(ItemKind::Note, "Beta", Sensitivity::Sensitive)
        .await;
    let ask = Commands::new(tb.deps())
        .run(&sensitivity_cmd(&[("n", "1"), ("level", "normal")]))
        .await
        .unwrap();
    assert!(
        ask.text.contains("Beta"),
        "the question names the item at 1 now: {}",
        ask.text
    );
    let ButtonAction::LowerSensitivity { item, seen } = ask.buttons[0].action else {
        panic!("the confirm button: {:?}", ask.buttons[0].action);
    };
    assert_eq!(item, second, "the button holds the item at 1 now");
    let reply = lower_sensitivity(&tb.deps(), item, seen).await.unwrap();
    assert_eq!(reply.text, "\"Beta\" is now normal.");
    assert_eq!(
        tb.store.item(first).await.unwrap().unwrap().sensitivity,
        Sensitivity::Sensitive,
        "the older one stays sensitive"
    );
    assert_eq!(
        tb.store.item(second).await.unwrap().unwrap().sensitivity,
        Sensitivity::Normal
    );
}

/// The overflowing list is cut at the platform's limit: the reply stays within
/// the limit, the "…and N more" count is exact, the footer is the last line and a
/// title is cut at 60 characters with an ellipsis — and a number past the last
/// shown line still asks about that item, because the number reads the full list.
#[tokio::test]
async fn the_overflowing_list_cuts_with_an_exact_count_and_a_number_past_it_still_asks() {
    let tb = Testbed::new();
    const COUNT: usize = 30;
    let mut titles: Vec<String> = Vec::new();
    for i in 0..COUNT {
        // Cyrillic titles over the 60-character cap, each a different one.
        let title = format!("Тайная заметка номер {i}: {}", "я".repeat(80));
        tb.seed_item(ItemKind::Note, &title, Sensitivity::Sensitive)
            .await;
        titles.push(title);
        tb.clock.advance(SignedDuration::from_mins(1));
    }
    let cmds = Commands::new(tb.deps());
    let reply = cmds.run(&cmd("sensitivity")).await.unwrap();
    assert!(
        reply.text.chars().count() <= 1900,
        "the reply is {} chars",
        reply.text.chars().count()
    );
    assert_eq!(
        reply.text.lines().last(),
        Some("/sensitivity <n> normal lowers one."),
        "the footer is the last line"
    );
    let shown = reply
        .text
        .lines()
        .filter(|l| l.starts_with(|c: char| c.is_ascii_digit()))
        .count();
    assert!(shown < COUNT, "the list is cut: {shown} of {COUNT}");
    let more = reply
        .text
        .lines()
        .find(|l| l.starts_with("…and "))
        .expect("the …and N more line");
    let more_n: usize = more
        .strip_prefix("…and ")
        .and_then(|rest| rest.strip_suffix(" more"))
        .and_then(|count| count.parse().ok())
        .expect("the exact count");
    assert_eq!(more_n, COUNT - shown, "the count of what is not shown");
    // A title is cut at 60 characters with an ellipsis, never whole.
    let newest = &titles[COUNT - 1];
    let capped = format!("{}…", newest.chars().take(60).collect::<String>());
    assert!(
        reply.text.contains(&format!("\"{capped}\"")),
        "the title is cut at 60: {}",
        reply.text
    );
    assert!(!reply.text.contains(newest), "the whole title is out");
    // A number past the last shown line still asks about that item: the number
    // reads the full list, newest first, so it is the seeded item at COUNT - past.
    let past = shown + 5;
    let asked = &titles[COUNT - past];
    let ask = cmds
        .run(&sensitivity_cmd(&[
            ("n", &past.to_string()),
            ("level", "normal"),
        ]))
        .await
        .unwrap();
    assert!(
        ask.text.contains(&format!(
            "\"{}…\"",
            asked.chars().take(60).collect::<String>()
        )),
        "the number past the list still asks: {}",
        ask.text
    );
    let ButtonAction::LowerSensitivity { item, seen } = ask.buttons[0].action else {
        panic!("the confirm button: {:?}", ask.buttons[0].action);
    };
    let at = tb.item_titled(asked).await;
    assert_eq!(item, at.id, "the button holds the item at the number");
    assert_eq!(seen, at.updated_at.as_microsecond());
}

/// A sensitive item closed as Done stays visible in the list (`include_closed`),
/// numbered newest first beside the other visible one; the normal and the removed
/// ones stay out, and `n` 2 asks about the second — the Done one.
#[tokio::test]
async fn closed_sensitive_items_are_listed_and_numbered() {
    let tb = Testbed::new();
    let first = tb
        .seed_item(ItemKind::Note, "Alpha", Sensitivity::Sensitive)
        .await;
    tb.clock.advance(SignedDuration::from_mins(1));
    tb.set_status(first, ItemStatus::Done).await;
    tb.clock.advance(SignedDuration::from_mins(1));
    let _second = tb
        .seed_item(ItemKind::Note, "Beta", Sensitivity::Sensitive)
        .await;
    tb.clock.advance(SignedDuration::from_mins(1));
    let _plain = tb.seed(ItemKind::Note, "Plain").await;
    tb.clock.advance(SignedDuration::from_mins(1));
    let gone = tb
        .seed_item(ItemKind::Note, "Gone", Sensitivity::Sensitive)
        .await;
    tb.set_status(gone, ItemStatus::Removed).await;

    let cmds = Commands::new(tb.deps());
    let reply = cmds.run(&cmd("sensitivity")).await.unwrap();
    assert_eq!(
        reply.text,
        "sensitive items:\n1. note \"Beta\"\n2. note \"Alpha\"\n/sensitivity <n> normal lowers one.",
        "the two visible ones newest first, the Done one included, the removed one out"
    );
    let ask = cmds
        .run(&sensitivity_cmd(&[("n", "2"), ("level", "normal")]))
        .await
        .unwrap();
    let ButtonAction::LowerSensitivity { item, seen } = ask.buttons[0].action else {
        panic!("the confirm button: {:?}", ask.buttons[0].action);
    };
    assert_eq!(item, first, "the second is the Done one");
    let stored = tb.store.item(first).await.unwrap().unwrap();
    assert_eq!(seen, stored.updated_at.as_microsecond());
    assert_eq!(
        stored.status,
        ItemStatus::Done,
        "the Done one is still Done"
    );
}

/// The level matches `normal` in any ASCII case — `NORMAL` gets the question,
/// not the hint — and `n` 0, -1 and x each say there is no such number and
/// change nothing.
#[tokio::test]
async fn an_uppercase_level_gets_the_question_and_bad_numbers_change_nothing() {
    let tb = Testbed::new();
    let secret = tb
        .seed_item(ItemKind::Note, "Private note", Sensitivity::Sensitive)
        .await;
    let cmds = Commands::new(tb.deps());
    let ask = cmds
        .run(&sensitivity_cmd(&[("n", "1"), ("level", "NORMAL")]))
        .await
        .unwrap();
    assert_eq!(
        ask.text,
        "Make \"Private note\" normal? Models and apps you have not trusted could then see it.",
        "the uppercase level gets the question"
    );
    assert_eq!(ask.buttons.len(), 1, "the confirm button");
    for bad in ["0", "-1", "x"] {
        let reply = cmds
            .run(&sensitivity_cmd(&[("n", bad), ("level", "normal")]))
            .await
            .unwrap();
        assert_eq!(
            reply.text,
            format!("There is no sensitive item number {bad}."),
            "the bad number {bad} is refused by name"
        );
        assert!(
            reply.buttons.is_empty(),
            "the bad number {bad} gets no button"
        );
    }
    assert_eq!(
        tb.store.item(secret).await.unwrap().unwrap().sensitivity,
        Sensitivity::Sensitive,
        "nothing changed"
    );
}
