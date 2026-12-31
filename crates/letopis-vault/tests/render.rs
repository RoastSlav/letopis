//! Rendering tests: snapshots of the note kinds, duplicate-title suffixes and
//! unsafe characters. Items carry fixed ids and timestamps, so snapshots never drift.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "integration tests: clippy.toml's allow-unwrap-in-tests does not cover tests/ helpers"
)]

use jiff::Timestamp;
use letopis_core::change::Relation;
use letopis_core::ids::ItemId;
use letopis_core::item::{Item, ItemKind, Origin, Provenance, Sensitivity, Topic};
use letopis_core::ports::LinkInfo;
use letopis_core::repeat::{Repeat, RepeatRule};
use letopis_vault::render::{item_note, render_all, safe_title};

/// 2026-01-01T00:00:00Z: every item timestamp, so snapshots stay stable.
fn ts() -> Timestamp {
    Timestamp::from_second(1_767_225_600).unwrap()
}

/// 2026-01-10: the day the vault is rendered for, fixed so the computed
/// next occurrences in the notes stay stable too.
fn today() -> jiff::civil::Date {
    jiff::civil::Date::new(2026, 1, 10).unwrap()
}

/// A fixed item id from its last digits (UUIDv7-shaped, so it parses and sorts).
fn id(n: u128) -> ItemId {
    format!("00000000-0000-7000-8000-{n:012}").parse().unwrap()
}

/// An item of `kind` titled `title`, with the fixed id `id(n)` and no extras.
fn item(kind: ItemKind, title: &str, n: u128) -> Item {
    Item {
        id: id(n),
        kind,
        title: title.to_string(),
        body: String::new(),
        url: None,
        price: None,
        status: kind.default_status(),
        strength: None,
        due: None,
        due_time: None,
        acquired: None,
        warranty_until: None,
        repeat: None,
        waiting_on: None,
        aliases: Vec::new(),
        project: None,
        person: None,
        topics: Vec::new(),
        provenance: Provenance::Stated,
        origin: Origin::Said,
        dormant: false,
        dormant_since: None,
        sensitivity: Sensitivity::Normal,
        captures: Vec::new(),
        created_at: ts(),
        updated_at: ts(),
    }
}

/// One link from `from` to `to`, "about".
fn link(from: u128, to: u128) -> LinkInfo {
    LinkInfo {
        relation: Relation::About,
        from: id(from),
        to: id(to),
    }
}

/// A task in a project, for a person, with every optional field: the full frontmatter and
/// the body lines (For, Part of, Related, tags).
#[test]
fn a_task_in_a_project() {
    let mut task = item(ItemKind::Task, "Buy milk", 1);
    task.body = "2 litres, semi-skimmed".to_string();
    task.project = Some(id(2));
    task.person = Some(id(3));
    task.price = Some("2 €: cheap".to_string());
    task.url = Some("https://shop.example/milk".to_string());
    task.due = Some(jiff::civil::Date::new(2026, 1, 15).unwrap());
    task.topics = vec![Topic::parse("home lab").unwrap()];
    let links = [("Ivan".to_string(), "People/Ivan".to_string())];

    let (path, markdown) = item_note(&task, Some("Home lab"), Some("Ivan"), &links, today());

    assert_eq!(path, "Projects/Home lab/Tasks/Buy milk.md");
    insta::assert_snapshot!(markdown);
}

/// A person note lists the items that are for or about them, as wiki links.
#[test]
fn a_person_note_lists_its_items() {
    let person = item(ItemKind::Person, "Ivan", 1);
    let mut task = item(ItemKind::Task, "Call Ivan", 2);
    task.person = Some(id(1));
    let mut note = item(ItemKind::Note, "Ivan's number", 3);
    note.person = Some(id(1));

    let notes = render_all(&[person, task, note], &[], today());

    let person_note = notes
        .iter()
        .find(|(path, _)| path == "People/Ivan.md")
        .expect("the person note is at People/Ivan.md");
    insta::assert_snapshot!(person_note.1);
}

/// A project note lists its items, and its items carry the project in their path.
#[test]
fn a_project_note_lists_its_items() {
    let project = item(ItemKind::Project, "Home lab", 1);
    let mut task = item(ItemKind::Task, "Set up the NAS", 2);
    task.project = Some(id(1));
    let mut intention = item(ItemKind::Intention, "Back up the photos", 3);
    intention.project = Some(id(1));

    let notes = render_all(&[project, task, intention], &[], today());

    let paths: Vec<&str> = notes.iter().map(|(path, _)| path.as_str()).collect();
    assert_eq!(
        paths,
        vec![
            "Projects/Home lab/Home lab.md",
            "Projects/Home lab/Intentions/Back up the photos.md",
            "Projects/Home lab/Tasks/Set up the NAS.md",
        ]
    );
    let project_note = notes
        .iter()
        .find(|(path, _)| path == "Projects/Home lab/Home lab.md")
        .expect("the project note");
    insta::assert_snapshot!(project_note.1);
}

/// Two items with the same safe title in the same folder: the first id keeps the plain
/// name, the second gets ` (2)` (in id order).
#[test]
fn duplicate_titles_get_suffixes() {
    let first = item(ItemKind::Task, "Buy milk", 1);
    let second = item(ItemKind::Task, "Buy milk", 2);

    let notes = render_all(&[second, first], &[], today());

    let paths: Vec<&str> = notes.iter().map(|(path, _)| path.as_str()).collect();
    assert_eq!(paths, vec!["Tasks/Buy milk (2).md", "Tasks/Buy milk.md"]);
    let plain = notes
        .iter()
        .find(|(path, _)| path == "Tasks/Buy milk.md")
        .expect("the plain name");
    assert!(
        plain.1.contains("000000000001"),
        "the first id keeps the plain name, got:\n{}",
        plain.1
    );
}

/// Links render as wiki links in both directions; links to items outside the batch are
/// skipped.
#[test]
fn related_items_become_wiki_links() {
    let task = item(ItemKind::Task, "Fix the shelf", 1);
    let person = item(ItemKind::Person, "Ivan", 2);

    // The task links to Ivan (in the batch) and to item 4 (not in the batch).
    let notes = render_all(&[task, person], &[link(1, 2), link(1, 4)], today());

    let task_note = notes
        .iter()
        .find(|(path, _)| path == "Tasks/Fix the shelf.md")
        .expect("the task note");
    assert!(
        task_note.1.contains("- [[People/Ivan|Ivan]]"),
        "the linked person is a wiki link, got:\n{}",
        task_note.1
    );
    assert!(
        !task_note.1.contains("000000000004"),
        "a link to an item outside the batch is skipped, got:\n{}",
        task_note.1
    );
}

/// Unsafe characters become `-`, the title is trimmed and cut to 80 characters; an empty
/// result is `untitled`.
#[test]
fn unsafe_characters_become_dashes() {
    assert_eq!(safe_title(r#"a/b\c:d*e?f"g<h>i|j"#), "a-b-c-d-e-f-g-h-i-j");
    assert_eq!(safe_title("  spaced  "), "spaced");
    let long = "x".repeat(100);
    assert_eq!(safe_title(&long).chars().count(), 80);
    assert_eq!(safe_title("  "), "untitled");
}

/// A repeating date's note carries the recurrence line — the rule in words
/// with the anchor's day and month, and the next occurrence computed from the day
/// the vault is rendered for (Feb 29 clamps to Feb 28 here). A one-off date
/// carries no line.
#[test]
fn a_repeating_date_shows_its_rule_and_next_occurrence() {
    let mut birthday = item(ItemKind::Event, "Mira's birthday", 1);
    birthday.due = Some(jiff::civil::Date::new(2024, 2, 29).unwrap());
    birthday.repeat = Some(Repeat {
        rule: RepeatRule::Yearly,
        end: None,
        lead_days: None,
    });
    let mut one_off = item(ItemKind::Event, "Secret Santa", 2);
    one_off.due = Some(jiff::civil::Date::new(2026, 12, 20).unwrap());

    let (path, markdown) = item_note(&birthday, None, None, &[], today());

    assert_eq!(path, "Events/Mira's birthday.md");
    assert!(
        markdown.contains("Every year on 29 February (next: 2026-02-28)."),
        "the rule and the clamped next occurrence, got:\n{markdown}"
    );
    // The line sits between the title and the body sections.
    let notes = render_all(&[birthday, one_off], &[], today());
    let one_off_note = notes
        .iter()
        .find(|(p, _)| p == "Events/Secret Santa.md")
        .expect("the one-off note");
    assert!(
        !one_off_note.1.contains("(next:"),
        "a one-off date carries no recurrence line, got:\n{}",
        one_off_note.1
    );
}

/// The time of day a dated item carries goes into the front matter as HH:MM, so a
/// note that says "landlord meeting on 15 Jan" also says when; an item without a
/// time carries no line.
#[test]
fn a_time_of_day_goes_into_the_front_matter() {
    let mut meeting = item(ItemKind::Event, "Landlord meeting", 1);
    meeting.due = Some(jiff::civil::Date::new(2026, 1, 15).unwrap());
    meeting.due_time = Some(jiff::civil::Time::new(10, 0, 0, 0).unwrap());
    let plain = item(ItemKind::Event, "Secret Santa", 2);

    let (_, markdown) = item_note(&meeting, None, None, &[], today());
    assert!(
        markdown.contains("due: 2026-01-15\ndue_time: 10:00\n"),
        "the date and its time side by side, got:\n{markdown}"
    );

    let (_, plain_markdown) = item_note(&plain, None, None, &[], today());
    assert!(
        !plain_markdown.contains("due_time"),
        "no time, no line, got:\n{plain_markdown}"
    );
}

/// The rule's words for every shape — monthly names its anchor day, every-N
/// counts its unit from its anchor day and month — and a
/// recurrence that has ended carries no line.
#[test]
fn every_rule_shape_gets_its_words() {
    let mut monthly = item(ItemKind::Event, "Vignette", 1);
    monthly.due = Some(jiff::civil::Date::new(2026, 1, 31).unwrap());
    monthly.repeat = Some(Repeat {
        rule: RepeatRule::Monthly,
        end: None,
        lead_days: None,
    });
    let mut quarterly = item(ItemKind::Event, "Inspection", 2);
    quarterly.due = Some(jiff::civil::Date::new(2025, 1, 31).unwrap());
    quarterly.repeat = Some(Repeat {
        rule: RepeatRule::Every {
            unit: letopis_core::repeat::RepeatUnit::Months,
            n: 3,
        },
        end: None,
        lead_days: None,
    });
    let mut ended = item(ItemKind::Event, "Past renewal", 3);
    ended.due = Some(jiff::civil::Date::new(2025, 1, 1).unwrap());
    ended.repeat = Some(Repeat {
        rule: RepeatRule::Yearly,
        end: Some(jiff::civil::Date::new(2025, 12, 31).unwrap()),
        lead_days: None,
    });

    let notes = render_all(&[monthly, quarterly, ended], &[], today());
    let note = |title: &str| {
        notes
            .iter()
            .find(|(p, _)| p == &format!("Events/{title}.md"))
            .unwrap_or_else(|| panic!("the note for {title}"))
            .1
            .clone()
    };
    assert!(
        note("Vignette").contains("Every month on day 31 (next: 2026-01-31)."),
        "the monthly line, got:\n{}",
        note("Vignette")
    );
    assert!(
        note("Inspection").contains("Every 3 months from 31 January (next: 2026-01-31)."),
        "the every-3-months line names where the count starts, got:\n{}",
        note("Inspection")
    );
    assert!(
        !note("Past renewal").contains("(next:"),
        "an ended recurrence carries no line, got:\n{}",
        note("Past renewal")
    );
}

/// A thing's note lives at `Things/<title>.md` and carries its specs as the
/// body, its price, acquisition and warranty dates and its status in the frontmatter,
/// and whose/for it is as the body's person line.
#[test]
fn a_thing_note_carries_its_specs_price_and_dates() {
    let mut thing = item(ItemKind::Thing, "The Pi 5", 1);
    thing.body = "RAM: 8 GB\nCase: official".to_string();
    thing.price = Some("85 €".to_string());
    thing.person = Some(id(2));
    thing.acquired = Some(jiff::civil::Date::new(2024, 5, 1).unwrap());
    thing.warranty_until = Some(jiff::civil::Date::new(2026, 5, 1).unwrap());

    let (path, markdown) = item_note(&thing, None, Some("Ivan"), &[], today());

    assert_eq!(path, "Things/The Pi 5.md");
    for expected in [
        "kind: thing",
        "status: owned",
        "price: 85 €",
        "acquired: 2024-05-01",
        "warranty_until: 2026-05-01",
        "RAM: 8 GB\nCase: official",
        "For: Ivan",
    ] {
        assert!(
            markdown.contains(expected),
            "the note carries {expected:?}, got:\n{markdown}"
        );
    }
}
