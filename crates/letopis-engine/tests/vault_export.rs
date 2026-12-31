//! The `export_vault` job: three items become three files, removing an item
//! removes its file, a second export with no changes writes nothing, `sensitive` items
//! never reach the vault, and only Letopis's own files are ever removed.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "integration tests: clippy.toml's allow-unwrap-in-tests does not cover tests/ helpers"
)]

mod common;

use async_trait::async_trait;
use common::Testbed;
use letopis_core::change::{ChangeOp, ChangeSet, ItemDraft, ItemRef, Relation, RunKind};
use letopis_core::error::{FileError, StoreError};
use letopis_core::ids::{ItemId, JobId};
use letopis_core::item::{Item, ItemKind, Sensitivity};
use letopis_core::job::{Job, JobKind};
use letopis_core::pages::{KnowledgePage, PageScope};
use letopis_core::ports::{Clock, KnowledgeWrite, LinkInfo, PageRead, VaultWriter};
use letopis_engine::vault_export::{BANNER_PHRASE, ExportVault, NoteRenderer, PageNoteRenderer};
use letopis_engine::worker::JobHandler;
use letopis_testkit::{Hook, HookedStore};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

/// A renderer for tests: one note per item at `Notes/<title>.md`, carrying the two
/// markers the export uses to tell its files from hand-written ones (the frontmatter
/// `id:` and the banner phrase), the links ignored.
#[derive(Debug, Default)]
struct TestRenderer;

impl NoteRenderer for TestRenderer {
    fn render_all(
        &self,
        items: &[Item],
        _links: &[LinkInfo],
        _today: jiff::civil::Date,
    ) -> Vec<(String, String)> {
        items
            .iter()
            .map(|item| {
                (
                    format!("Notes/{}.md", item.title),
                    format!(
                        "---\nid: {}\n---\n\n> {BANNER_PHRASE}\n\n# {}\n",
                        item.id, item.title
                    ),
                )
            })
            .collect()
    }
}

/// A page renderer for tests: person pages at `Pages/People/<title>.md`, everything
/// else at `Pages/<question>.md`, with the two markers, so the export's stale-file
/// removal sees them like any note. The titles come from the caller, like the real
/// renderer's — and a scope item with no title (a `Sensitive` one)
/// falls back to "untitled", so the test sees the leak when there is one.
#[derive(Debug, Default)]
struct TestPageRenderer;

impl PageNoteRenderer for TestPageRenderer {
    fn render_pages(
        &self,
        pages: &[KnowledgePage],
        titles: &BTreeMap<ItemId, String>,
    ) -> Vec<(String, String)> {
        pages
            .iter()
            .map(|page| {
                let (dir, name) = match &page.scope {
                    PageScope::Person { item } => (
                        "Pages/People",
                        titles
                            .get(item)
                            .cloned()
                            .unwrap_or_else(|| "untitled".to_string()),
                    ),
                    _ => ("Pages", page.question.clone()),
                };
                (
                    format!("{dir}/{name}.md"),
                    format!(
                        "---\nid: {}\n---\n\n> {BANNER_PHRASE}\n\n# {name}\n",
                        page.id
                    ),
                )
            })
            .collect()
    }
}

/// An in-memory [`VaultWriter`]: the files in a map. A write counts only when the content
/// changed, like the real writer — the port contract is "write if changed".
#[derive(Debug, Default)]
struct MemoryVault {
    state: Mutex<MemoryVaultState>,
}

#[derive(Debug, Default)]
struct MemoryVaultState {
    files: BTreeMap<String, String>,
    writes: usize,
}

impl MemoryVault {
    /// The files as they stand: path to contents.
    fn files(&self) -> BTreeMap<String, String> {
        self.state.lock().unwrap().files.clone()
    }

    /// How many writes changed content so far.
    fn writes(&self) -> usize {
        self.state.lock().unwrap().writes
    }
}

#[async_trait]
impl VaultWriter for MemoryVault {
    async fn write(&self, path: &str, contents: &str) -> Result<(), FileError> {
        let mut state = self.state.lock().unwrap();
        if state
            .files
            .get(path)
            .is_some_and(|existing| existing == contents)
        {
            return Ok(()); // unchanged bytes: not a write
        }
        state.files.insert(path.to_string(), contents.to_string());
        state.writes += 1;
        Ok(())
    }

    async fn read(&self, path: &str) -> Result<Option<String>, FileError> {
        Ok(self.state.lock().unwrap().files.get(path).cloned())
    }

    async fn remove(&self, path: &str) -> Result<(), FileError> {
        self.state.lock().unwrap().files.remove(path);
        Ok(())
    }

    async fn list(&self) -> Result<Vec<String>, FileError> {
        Ok(self.state.lock().unwrap().files.keys().cloned().collect())
    }
}

/// A handler over the testbed's deps and a fresh in-memory vault, which is returned so
/// the test can look at it.
fn handler(testbed: &Testbed) -> (ExportVault, Arc<MemoryVault>) {
    let vault = Arc::new(MemoryVault::default());
    let handler = ExportVault::new(
        testbed.deps(),
        Arc::new(TestRenderer),
        Arc::new(TestPageRenderer),
        Arc::clone(&vault) as Arc<dyn VaultWriter>,
    );
    (handler, vault)
}

/// Runs the export job once.
async fn export(handler: &ExportVault) {
    let job = Job {
        id: JobId::new(),
        kind: JobKind::export_vault(),
        payload: serde_json::json!({}),
        attempt: 1,
        max_attempts: 3,
        unique_key: None,
    };
    handler.run(&job).await.expect("the export ran");
}

/// Marks an item removed, as a tidy pass or undo would.
async fn remove_item(testbed: &Testbed, id: ItemId) {
    let set = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Remove {
            id,
            reason: "test fixture".to_string(),
        }],
        role: None,
        model: None,
    };
    testbed.store.apply(set, testbed.clock.now()).await.unwrap();
}

/// Creates a page on `scope` at `sensitivity`, as the dream would.
async fn seed_page(testbed: &Testbed, question: &str, scope: PageScope, sensitivity: Sensitivity) {
    let mut set = ChangeSet::new(RunKind::Page, None);
    set.ops.push(ChangeOp::CreatePage {
        question: question.to_string(),
        scope,
        built_in: None,
        sensitivity,
        reason: "test fixture".to_string(),
    });
    testbed.store.apply(set, testbed.clock.now()).await.unwrap();
}

/// Pages reach the vault too: a live page becomes a file under `Pages/`, and a
/// `sensitive` page never does — even live.
#[tokio::test]
async fn pages_reach_the_vault_and_sensitive_pages_never() {
    let testbed = Testbed::new();
    seed_page(&testbed, "Who am I?", PageScope::Me, Sensitivity::Normal).await;
    seed_page(
        &testbed,
        "Private thing",
        PageScope::Query {
            text: "private".to_string(),
        },
        Sensitivity::Sensitive,
    )
    .await;

    let (handler, vault) = handler(&testbed);
    export(&handler).await;

    let files = vault.files();
    assert!(
        files.contains_key("Pages/Who am I?.md"),
        "the live page has a file, got: {:?}",
        files.keys().collect::<Vec<_>>()
    );
    assert!(
        !files.contains_key("Pages/Private thing.md"),
        "the sensitive page never reaches the vault"
    );
}

/// A page that turns `sensitive` loses its file on the next export: the page is a
/// Letopis file (the two markers), so the stale-file removal takes it.
#[tokio::test]
async fn a_page_turning_sensitive_loses_its_file() {
    let testbed = Testbed::new();
    seed_page(&testbed, "Who am I?", PageScope::Me, Sensitivity::Normal).await;
    let (handler, vault) = handler(&testbed);
    export(&handler).await;
    assert!(vault.files().contains_key("Pages/Who am I?.md"));

    // The page turns sensitive: a user run, like the dream's sensitivity rule would.
    let page = testbed
        .store
        .page_by_scope(&PageScope::Me)
        .await
        .unwrap()
        .expect("the page");
    let mut set = ChangeSet::new(RunKind::Page, None);
    set.ops.push(ChangeOp::UpdatePage {
        id: page.id,
        question: None,
        sections: Vec::new(),
        sensitivity: Sensitivity::Sensitive,
        archived: false,
        refreshed_at: None,
        reason: "the items behind it turned sensitive".to_string(),
    });
    testbed.store.apply(set, testbed.clock.now()).await.unwrap();

    export(&handler).await;
    assert!(
        !vault.files().contains_key("Pages/Who am I?.md"),
        "the stale page file is gone, got: {:?}",
        vault.files().keys().collect::<Vec<_>>()
    );
}

/// A `Sensitive` person's page never reaches the vault: the read raises a Normal page
/// about them to their level, so it is left out, and their title appears in no
/// file's path, content or link.
#[tokio::test]
async fn a_sensitive_persons_title_never_reaches_the_vault() {
    let testbed = Testbed::new();
    // The Sensitive person: the export's item filter keeps their own note out.
    let mut draft = ItemDraft::new(ItemKind::Person, "Ivan the Mechanic");
    draft.sensitivity = Sensitivity::Sensitive;
    let mut set = ChangeSet::new(RunKind::User, None);
    set.ops.push(ChangeOp::Create {
        draft,
        reason: "test fixture".to_string(),
    });
    let ivan = testbed
        .store
        .apply(set, testbed.clock.now())
        .await
        .unwrap()
        .created(0)
        .expect("the person");

    // A Normal page about them: the read raises it to their level, so the export
    // leaves it out — the dream would have made it Sensitive anyway.
    seed_page(
        &testbed,
        "Who is this person to me?",
        PageScope::Person { item: ivan },
        Sensitivity::Normal,
    )
    .await;

    let (handler, vault) = handler(&testbed);
    export(&handler).await;

    let files = vault.files();
    assert!(
        !files.keys().any(|path| path.starts_with("Pages/People/")),
        "the page about a sensitive person is not exported, got: {:?}",
        files.keys().collect::<Vec<_>>()
    );
    for (path, content) in &files {
        assert!(
            !path.contains("Ivan"),
            "the title is not in the path {path}"
        );
        assert!(
            !content.contains("Ivan"),
            "the title is not in {path}: {content}"
        );
    }
}

/// Three live items become three files.
#[tokio::test]
async fn three_items_become_three_files() {
    let testbed = Testbed::new();
    testbed.seed(ItemKind::Task, "Buy milk").await;
    testbed.seed(ItemKind::Note, "Ivan's number").await;
    testbed.seed(ItemKind::Project, "Home lab").await;

    let (handler, vault) = handler(&testbed);
    export(&handler).await;

    let files = vault.files();
    let mut paths: Vec<&str> = files.keys().map(String::as_str).collect();
    paths.sort_unstable();
    assert_eq!(
        paths,
        vec![
            "Notes/Buy milk.md",
            "Notes/Home lab.md",
            "Notes/Ivan's number.md",
        ]
    );
    assert_eq!(vault.writes(), 3);
}

/// Removing an item and exporting again removes its file; the others stay.
#[tokio::test]
async fn removing_an_item_removes_its_file() {
    let testbed = Testbed::new();
    let gone = testbed.seed(ItemKind::Task, "Buy milk").await;
    testbed.seed(ItemKind::Note, "Ivan's number").await;
    testbed.seed(ItemKind::Project, "Home lab").await;

    let (handler, vault) = handler(&testbed);
    export(&handler).await;
    assert_eq!(vault.files().len(), 3);

    remove_item(&testbed, gone).await;
    export(&handler).await;

    let files = vault.files();
    assert!(
        !files.contains_key("Notes/Buy milk.md"),
        "the removed item's file is gone, got: {:?}",
        files.keys().collect::<Vec<_>>()
    );
    assert_eq!(files.len(), 2);
}

/// A second export with nothing changed writes nothing: the rendering is deterministic
/// and the writer skips unchanged bytes.
#[tokio::test]
async fn a_second_export_without_changes_writes_nothing() {
    let testbed = Testbed::new();
    testbed.seed(ItemKind::Task, "Buy milk").await;
    testbed.seed(ItemKind::Note, "Ivan's number").await;

    let (handler, vault) = handler(&testbed);
    export(&handler).await;
    assert_eq!(vault.writes(), 2);
    let files = vault.files();

    export(&handler).await;
    assert_eq!(vault.writes(), 2, "no write on an unchanged export");
    assert_eq!(vault.files(), files);
}

/// `sensitive` items never reach the vault: they get no file, even when live.
#[tokio::test]
async fn sensitive_items_never_reach_the_vault() {
    let testbed = Testbed::new();
    testbed
        .seed_item(ItemKind::Note, "Private note", Sensitivity::Sensitive)
        .await;
    testbed.seed(ItemKind::Note, "Public note").await;

    let (handler, vault) = handler(&testbed);
    export(&handler).await;

    let files = vault.files();
    assert_eq!(
        files.keys().map(String::as_str).collect::<Vec<_>>(),
        vec!["Notes/Public note.md"]
    );
}

/// Only Letopis's files are removed: hand-written notes survive an export that does not
/// render them — plain, frontmatter without `id`, and the Zettel case with `id:` but no
/// banner — while a previously exported file whose item is gone is removed.
#[tokio::test]
async fn only_letopis_files_are_removed() {
    let testbed = Testbed::new();
    let gone = testbed.seed(ItemKind::Task, "Buy milk").await;
    let (handler, vault) = handler(&testbed);
    export(&handler).await;

    // The user writes their own notes into the vault: one plain, one with frontmatter
    // but no `id`, and one Zettel-style note with an `id` but no banner.
    vault
        .write(
            "Notes/mine.md",
            "# My own note\n\nHand written, no frontmatter.\n",
        )
        .await
        .unwrap();
    vault
        .write(
            "Notes/other.md",
            "---\ntitle: another one\n---\n\n# Another one\n",
        )
        .await
        .unwrap();
    vault
        .write(
            "Notes/zettel.md",
            "---\nid: 20241201\n---\n\n# A Zettel note\n\nAn id, but no banner.\n",
        )
        .await
        .unwrap();
    // And one of Letopis's items goes away.
    remove_item(&testbed, gone).await;
    export(&handler).await;

    let files = vault.files();
    let paths: Vec<&str> = files.keys().map(String::as_str).collect();
    assert!(
        paths.contains(&"Notes/mine.md"),
        "the hand-written note survives, got: {paths:?}"
    );
    assert!(
        paths.contains(&"Notes/other.md"),
        "the frontmatter note without the marker survives, got: {paths:?}"
    );
    assert!(
        paths.contains(&"Notes/zettel.md"),
        "the Zettel note with an id but no banner survives, got: {paths:?}"
    );
    assert!(
        !paths.contains(&"Notes/Buy milk.md"),
        "the removed item's marked file is gone, got: {paths:?}"
    );
    assert_eq!(paths.len(), 3);
}

/// A [`NoteRenderer`] that records the links it was handed, so a test can assert
/// what the export gave the renderer.
struct LinkRecorder(Arc<Mutex<Vec<LinkInfo>>>);

impl NoteRenderer for LinkRecorder {
    fn render_all(
        &self,
        items: &[Item],
        links: &[LinkInfo],
        _today: jiff::civil::Date,
    ) -> Vec<(String, String)> {
        self.0.lock().unwrap().extend_from_slice(links);
        items
            .iter()
            .map(|item| {
                (
                    format!("Notes/{}.md", item.title),
                    format!(
                        "---\nid: {}\n---\n\n> {BANNER_PHRASE}\n\n# {}\n",
                        item.id, item.title
                    ),
                )
            })
            .collect()
    }
}

/// The export reads every item's links in one batch: a hooked store that fails
/// `links` (the per-item read) still exports, and the renderer receives the one
/// link between the two items, once — the batch replaced the per-item loop and
/// the de-duplication pass without changing what the renderer sees.
#[tokio::test]
async fn the_vault_export_reads_links_in_one_batch() {
    let testbed = Testbed::new();
    let laptop = testbed.seed(ItemKind::Note, "work laptop").await;
    let cable = testbed.seed(ItemKind::Note, "blue cable").await;
    let set = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Link {
            from: ItemRef::Existing(laptop),
            to: ItemRef::Existing(cable),
            relation: Relation::About,
            reason: "test fixture".to_string(),
        }],
        role: None,
        model: None,
    };
    testbed.store.apply(set, testbed.clock.now()).await.unwrap();

    // The store fails the per-item read; the batched read must go through.
    let mut deps = testbed.deps();
    deps.store = Arc::new(HookedStore::new(testbed.store.clone(), |name| {
        if name == "links" {
            Hook::Fail(StoreError::Backend("links is down in this test".into()))
        } else {
            Hook::Pass
        }
    }));
    let seen = Arc::new(Mutex::new(Vec::<LinkInfo>::new()));
    let handler = ExportVault::new(
        deps,
        Arc::new(LinkRecorder(Arc::clone(&seen))),
        Arc::new(TestPageRenderer),
        Arc::new(MemoryVault::default()) as Arc<dyn VaultWriter>,
    );
    export(&handler).await;

    assert_eq!(
        *seen.lock().unwrap(),
        vec![LinkInfo {
            relation: Relation::About,
            from: laptop,
            to: cable
        }],
        "the one link between the two items, once"
    );
}
