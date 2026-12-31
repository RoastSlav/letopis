//! The page notes' rendering tests: the paths (Me, People, the areas that
//! exist in the data, Archive), the index's groups, the duplicate-stem suffixes and the
//! two markers the export's stale-file removal reads. Pages carry fixed ids and
//! timestamps, so the output never drifts.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "integration tests: clippy.toml's allow-unwrap-in-tests does not cover tests/ helpers"
)]

use jiff::Timestamp;
use letopis_core::ids::{ItemId, PageId};
use letopis_core::item::Sensitivity;
use letopis_core::pages::{BuiltIn, KnowledgePage, PageBlock, PageScope, PageSection};
use letopis_vault::pages::page_notes;
use letopis_vault::render::BANNER;
use std::collections::BTreeMap;

/// 2026-01-01T00:00:00Z: every page timestamp, so the output stays stable.
fn ts() -> Timestamp {
    Timestamp::from_second(1_767_225_600).unwrap()
}

/// A fixed page id from its last digits (UUIDv7-shaped, so it parses and sorts).
fn id(n: u128) -> PageId {
    format!("00000000-0000-7000-8000-{n:012}").parse().unwrap()
}

/// A fixed item id from its last digits.
fn item_id(n: u128) -> ItemId {
    format!("00000000-0000-7000-8000-{n:012}").parse().unwrap()
}

/// A page of `question` on `scope`, with one section and one block citing item 9.
fn page(question: &str, scope: PageScope, n: u128) -> KnowledgePage {
    KnowledgePage {
        id: id(n),
        question: question.to_string(),
        scope,
        built_in: None,
        sections: vec![PageSection {
            name: "Likes".to_string(),
            blocks: vec![PageBlock::new("a block", vec![item_id(9)])],
        }],
        sensitivity: Sensitivity::Normal,
        archived: false,
        archived_by: None,
        refreshed_at: Some(ts()),
        version: 1,
        created_at: ts(),
        updated_at: ts(),
    }
}

/// The note at `path`, from the rendered notes.
fn note_at<'a>(notes: &'a [(String, String)], path: &str) -> &'a str {
    notes
        .iter()
        .find(|(note_path, _)| note_path == path)
        .map(|(_, markdown)| markdown.as_str())
        .unwrap_or_else(|| {
            panic!(
                "no note at {path}; got {:?}",
                notes.iter().map(|(p, _)| p).collect::<Vec<_>>()
            )
        })
}

/// The me page lands on `Pages/Me.md`, with the two markers and the built-in kind.
#[test]
fn the_me_page_lands_on_pages_me() {
    let mut me = page("Who am I?", PageScope::Me, 1);
    me.built_in = Some(BuiltIn::Me);
    let notes = page_notes(&[me], &BTreeMap::new());
    let note = note_at(&notes, "Pages/Me.md");
    assert!(
        note.starts_with("---\nid: "),
        "the frontmatter carries the id: {note}"
    );
    assert!(note.contains("built_in: me"), "the built-in kind is there");
    assert!(note.contains(BANNER), "the banner is there");
    assert!(note.contains("# Who am I?"), "the question is the title");
    assert!(note.contains("- a block"), "the block is there");
    // The index lists it first, under no group.
    let index = note_at(&notes, "Pages/Index.md");
    assert!(
        index.contains("- [[Pages/Me|Me]] — Who am I?"),
        "the index line: {index}"
    );
}

/// A person page lands under `Pages/People/<name>` and links to the person's note.
#[test]
fn person_pages_live_under_people() {
    let mira = item_id(2);
    let mut titles = BTreeMap::new();
    titles.insert(mira, "Mira".to_string());
    let page = page("Who is Mira to me?", PageScope::Person { item: mira }, 1);
    let notes = page_notes(&[page], &titles);
    let note = note_at(&notes, "Pages/People/Mira.md");
    assert!(
        note.contains("About: [[People/Mira|Mira]]"),
        "the link to the person's note: {note}"
    );
    let index = note_at(&notes, "Pages/Index.md");
    assert!(
        index.contains("## People\n- [[Pages/People/Mira|Mira]] — Who is Mira to me?"),
        "the People group: {index}"
    );
}

/// A project page lands under its area as it exists in the data, and links to the
/// project's note.
#[test]
fn project_pages_live_under_their_area() {
    let car = item_id(3);
    let mut titles = BTreeMap::new();
    titles.insert(car, "The car".to_string());
    let page = page(
        "What is going on with the car?",
        PageScope::Project { item: car },
        1,
    );
    let notes = page_notes(&[page], &titles);
    let note = note_at(&notes, "Pages/The car/What is going on with the car-.md");
    assert!(
        note.contains("Part of: [[Projects/The car/The car|The car]]"),
        "the link to the project's note: {note}"
    );
}

/// An archived page lands under `Pages/Archive/` and the index's Archive group — kept,
/// searchable, not gone (the archive is a state, not a deletion).
#[test]
fn archived_pages_live_under_archive() {
    let mut gone = page(
        "What waits on money?",
        PageScope::WaitingOn {
            value: "money".to_string(),
        },
        1,
    );
    gone.archived = true;
    let notes = page_notes(&[gone], &BTreeMap::new());
    let note = note_at(&notes, "Pages/Archive/What waits on money-.md");
    assert!(
        note.contains("archived: true"),
        "the frontmatter says so: {note}"
    );
    let index = note_at(&notes, "Pages/Index.md");
    assert!(
        index.contains("## Archive\n- [[Pages/Archive/What waits on money-|"),
        "the Archive group: {index}"
    );
}

/// The index groups the pages: the me page first, then People, then the areas sorted,
/// then the pages without an area, then the archive last.
#[test]
fn the_index_groups_pages() {
    let mira = item_id(2);
    let car = item_id(3);
    let mut titles = BTreeMap::new();
    titles.insert(mira, "Mira".to_string());
    titles.insert(car, "The car".to_string());
    let pages = vec![
        {
            let mut me = page("Who am I?", PageScope::Me, 1);
            me.built_in = Some(BuiltIn::Me);
            me
        },
        page("Who is Mira to me?", PageScope::Person { item: mira }, 2),
        page(
            "What is going on with the car?",
            PageScope::Project { item: car },
            3,
        ),
        page(
            "What waits on money?",
            PageScope::WaitingOn {
                value: "money".to_string(),
            },
            4,
        ),
        {
            let mut gone = page(
                "An old thing",
                PageScope::Query {
                    text: "old".to_string(),
                },
                5,
            );
            gone.archived = true;
            gone
        },
    ];
    let notes = page_notes(&pages, &titles);
    let index = note_at(&notes, "Pages/Index.md");
    let me_at = index.find("- [[Pages/Me|Me]]").expect("the me line");
    let people_at = index.find("## People").expect("the People group");
    let other_at = index.find("## Other pages").expect("the other pages group");
    let car_at = index.find("## The car").expect("the car area");
    let archive_at = index.find("## Archive").expect("the Archive group");
    assert!(
        me_at < people_at && people_at < other_at && other_at < car_at && car_at < archive_at,
        "the groups are in order (areas sorted by name, archive last): {index}"
    );
}

/// Two pages whose stems collide get numbered names, in id order, and neither takes the
/// index's own path.
#[test]
fn identical_stems_get_numbered_names() {
    let scope = PageScope::WaitingOn {
        value: "money".to_string(),
    };
    let pages = vec![
        page("What waits on money?", scope.clone(), 2),
        page("What waits on money?", scope, 1),
        page(
            "Index",
            PageScope::Query {
                text: "index".to_string(),
            },
            3,
        ),
    ];
    let notes = page_notes(&pages, &BTreeMap::new());
    let paths: Vec<&str> = notes.iter().map(|(path, _)| path.as_str()).collect();
    assert!(
        paths.contains(&"Pages/What waits on money-.md"),
        "the first keeps the plain name: {paths:?}"
    );
    assert!(
        paths.contains(&"Pages/What waits on money- (2).md"),
        "the second is numbered: {paths:?}"
    );
    assert!(
        paths.contains(&"Pages/Index (2).md"),
        "the page named Index yields the index's path: {paths:?}"
    );
    assert!(
        paths.contains(&"Pages/Index.md"),
        "the index itself is there"
    );
}
