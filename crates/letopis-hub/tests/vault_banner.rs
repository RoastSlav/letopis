//! The engine's banner phrase and the vault's banner must say the same thing: the export
//! removes a file only when it carries both the frontmatter `id:` and the phrase. The
//! phrase lives in the engine because the engine may not depend on the vault crate
//! (rule R1); this hub test, where both crates are visible, pins the two together.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "integration tests: clippy.toml's allow-unwrap-in-tests does not cover tests/ helpers"
)]

use letopis_core::item::{Item, ItemKind, ItemStatus, Origin, Provenance, Sensitivity};
use letopis_engine::vault_export::BANNER_PHRASE;
use letopis_testkit::fixtures;
use letopis_vault::render::{BANNER, render_all};

#[test]
fn the_engine_phrase_is_part_of_the_vault_banner() {
    assert!(
        BANNER.contains(BANNER_PHRASE),
        "the vault banner {BANNER:?} must contain the engine phrase {BANNER_PHRASE:?}"
    );
}

/// A rendered note carries the phrase, so the export recognises its own files.
#[test]
fn a_rendered_note_carries_the_phrase() {
    let item = Item {
        id: "00000000-0000-7000-8000-000000000001".parse().unwrap(),
        kind: ItemKind::Note,
        title: "A note".to_string(),
        body: String::new(),
        url: None,
        price: None,
        status: ItemStatus::Open,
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
        created_at: fixtures::ts("2026-01-01T00:00:00Z"),
        updated_at: fixtures::ts("2026-01-01T00:00:00Z"),
    };

    let notes = render_all(&[item], &[], jiff::civil::Date::new(2026, 1, 10).unwrap());
    assert_eq!(notes.len(), 1);
    assert!(
        notes[0].1.contains(BANNER_PHRASE),
        "the rendered note carries the phrase, got:\n{}",
        notes[0].1
    );
}
