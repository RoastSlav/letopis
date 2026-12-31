//! Person aliases: the quick pass stores the other names a message uses for a
//! person, a later message that only uses an alias resolves to the same person, the
//! alias update is logged and undoable, KNOWN PEOPLE shows the aliases, and filing never
//! merges two existing people.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::Testbed;
use letopis_core::change::{ChangeOp, ItemDraft, Relation, UndoTarget};
use letopis_core::item::ItemKind;
use letopis_core::model::Role;
use letopis_core::ports::{ChangeLogRead, Clock, ItemQuery, ItemRead, KnowledgeWrite};
use letopis_engine::quick_pass::QuickPass;
use letopis_testkit::filing::FilingReply;
use serde_json::json;

/// A people-only reply for the quick pass.
fn people_reply(people: serde_json::Value) -> serde_json::Value {
    FilingReply::new("capture").people(people).build()
}

/// The one Person item, whatever its title; panics when there is not exactly one.
async fn the_person(tb: &Testbed) -> letopis_core::item::Item {
    let items = tb
        .store
        .list_items(&ItemQuery {
            include_closed: true,
            ..Default::default()
        })
        .await
        .unwrap();
    let people: Vec<_> = items
        .into_iter()
        .filter(|i| i.kind == ItemKind::Person)
        .collect();
    assert_eq!(people.len(), 1, "exactly one person, got {people:?}");
    people.into_iter().next().unwrap()
}

/// "my brother Ivan" files Ivan with the alias "my brother": the message's other name
/// for the person rides on the create, logged and undoable like any other change.
#[tokio::test]
async fn a_new_person_keeps_the_aliases_the_message_used() {
    let tb = Testbed::new();
    tb.models.answer_json(
        Role::QuickPass,
        people_reply(json!([
            { "name": "Ivan", "facts": [], "aliases": ["my brother", "Ваньо"] }
        ])),
    );
    let (_, run) = tb.file("my brother Ivan is coming over").await;
    assert!(run.is_some(), "the filing changed something");

    let ivan = the_person(&tb).await;
    assert_eq!(ivan.title, "Ivan");
    assert_eq!(
        ivan.aliases,
        vec!["my brother".to_string(), "Ваньо".to_string()]
    );

    // The alias update is part of the logged run: undoing it takes the person out of
    // the live items again (an item is never hard-deleted, so it stays as removed).
    tb.store
        .undo(UndoTarget::Run(run.unwrap()), tb.clock.now())
        .await
        .unwrap();
    let live = tb.store.list_items(&ItemQuery::default()).await.unwrap();
    assert!(
        live.iter().all(|i| i.kind != ItemKind::Person),
        "undoing the filing took the person and their aliases out of the live items: {live:?}"
    );
}

/// A later message that only uses the alias files on the same person: "my brother likes
/// chess" resolves through the alias to Ivan, and no second person appears.
#[tokio::test]
async fn an_alias_resolves_to_the_same_person() {
    let tb = Testbed::new();
    tb.models.answer_json(
        Role::QuickPass,
        people_reply(json!([
            { "name": "Ivan", "facts": [], "aliases": ["my brother"] }
        ])),
    );
    tb.models.answer_json(
        Role::QuickPass,
        people_reply(json!([
            { "name": "my brother", "facts": ["likes chess"], "aliases": [] }
        ])),
    );
    tb.file("my brother Ivan is coming over").await;
    tb.file("my brother likes chess").await;

    let ivan = the_person(&tb).await;
    assert_eq!(ivan.title, "Ivan", "no second person was made");
    assert_eq!(ivan.aliases, vec!["my brother".to_string()]);
    assert!(
        ivan.body.contains("likes chess"),
        "the fact landed on Ivan's body: {}",
        ivan.body
    );
}

/// An alias the message teaches for a person the store already knows is added with a
/// logged update — and undoing that run removes the alias again.
#[tokio::test]
async fn undoing_the_alias_update_removes_the_alias() {
    let tb = Testbed::new();
    let ivan_id = tb.seed(ItemKind::Person, "Ivan").await;
    tb.models.answer_json(
        Role::QuickPass,
        people_reply(json!([
            { "name": "Ivan", "facts": [], "aliases": ["my brother", "Ваньо"] }
        ])),
    );
    let (_, run) = tb.file("my brother Ivan, aka Ваньо").await;
    let ivan = tb.store.item(ivan_id).await.unwrap().unwrap();
    assert_eq!(
        ivan.aliases,
        vec!["my brother".to_string(), "Ваньо".to_string()]
    );

    tb.store
        .undo(
            UndoTarget::Run(run.expect("the filing applied")),
            tb.clock.now(),
        )
        .await
        .unwrap();
    let ivan = tb.store.item(ivan_id).await.unwrap().unwrap();
    assert!(
        ivan.aliases.is_empty(),
        "undo put the aliases back to what they were: {:?}",
        ivan.aliases
    );
}

/// KNOWN PEOPLE shows the aliases, so the model sees "Ivan (also: my brother)" and
/// keeps filing on the same person.
#[tokio::test]
async fn known_people_show_the_aliases() {
    let tb = Testbed::new();
    let mut draft = ItemDraft::new(ItemKind::Person, "Ivan");
    draft.aliases = vec!["my brother".to_string()];
    tb.seed_draft(draft).await;
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "chitchat", "question": null, "items": [], "people": [],
            "projects": [], "updates": [], "preferences": [], "word_fixes": []
        }),
    );
    let id = tb.save_enriched_capture("hey").await;
    QuickPass::new(tb.deps()).file(id).await.unwrap();

    let request = &tb.models.requests_for(Role::QuickPass)[0];
    assert!(
        request.user.contains("Ivan (also: my brother)"),
        "KNOWN PEOPLE shows the alias, got:\n{}",
        request.user
    );
}

/// Filing never merges two existing people: a message about "Ivan Petrov" updates only
/// that person — no Remove, no same-as link, the other "Ivan" untouched: merging is a
/// proposal, never a silent filing change.
#[tokio::test]
async fn filing_never_merges_two_existing_people() {
    let tb = Testbed::new();
    let ivan_id = tb.seed(ItemKind::Person, "Ivan").await;
    let petrov_id = tb
        .seed_with_body(ItemKind::Person, "Ivan Petrov", "The neighbour.")
        .await;
    tb.models.answer_json(
        Role::QuickPass,
        people_reply(json!([
            { "name": "Ivan Petrov", "facts": ["likes tea"], "aliases": [] }
        ])),
    );
    let (_, run) = tb.file("my neighbour Ivan Petrov likes tea").await;

    // Both people are still there, open, with their own identities.
    let ivan = tb.store.item(ivan_id).await.unwrap().unwrap();
    let petrov = tb.store.item(petrov_id).await.unwrap().unwrap();
    assert_eq!(ivan.title, "Ivan");
    assert!(
        ivan.body.is_empty(),
        "the other Ivan was not touched: {}",
        ivan.body
    );
    assert_eq!(petrov.title, "Ivan Petrov");
    assert!(petrov.body.contains("likes tea"), "body: {}", petrov.body);

    // The run holds no remove and no merge-shaped link: only the update.
    let changes = tb
        .store
        .run_changes(run.expect("the filing applied"))
        .await
        .unwrap();
    for change in &changes {
        match &change.op {
            ChangeOp::Remove { id, .. } => {
                panic!("filing removed an item: {id}");
            }
            ChangeOp::Link {
                relation: Relation::SameAs,
                ..
            } => panic!("filing linked two people as the same"),
            other => {
                assert!(
                    !matches!(other, ChangeOp::Update { id, .. } if id == &ivan_id),
                    "filing updated the wrong person"
                );
            }
        }
    }
    // And the update named the right person.
    assert!(
        changes
            .iter()
            .any(|c| matches!(&c.op, ChangeOp::Update { id, .. } if id == &petrov_id))
    );
}

/// No auto-merge anywhere: a message in Cyrillic files on the existing Latin-script
/// person through the fold — no duplicate person is made, no other person is touched,
/// and the run holds no remove and no same-as link (merging itself is a proposal,
/// never a silent filing change).
#[tokio::test]
async fn a_cyrillic_message_files_on_the_latin_person_without_merging() {
    let tb = Testbed::new();
    let ivan_id = tb.seed(ItemKind::Person, "Ivan").await;
    let maria_id = tb.seed(ItemKind::Person, "Maria").await;
    tb.models.answer_json(
        Role::QuickPass,
        people_reply(json!([
            { "name": "Иван", "facts": ["likes chess"], "aliases": [] }
        ])),
    );
    let (_, run) = tb.file("Иван играе шах").await;

    // Exactly the two seeded people: the fold resolved "Иван" to "Ivan", it did not
    // make a third person or merge the two.
    let people = tb
        .store
        .list_items(&ItemQuery {
            kinds: vec![ItemKind::Person],
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(people.len(), 2, "no duplicate person was made: {people:?}");
    let ivan = tb.store.item(ivan_id).await.unwrap().unwrap();
    assert!(
        ivan.body.contains("likes chess"),
        "the fact landed on Ivan: {}",
        ivan.body
    );
    let maria = tb.store.item(maria_id).await.unwrap().unwrap();
    assert!(
        maria.body.is_empty(),
        "Maria was not touched: {}",
        maria.body
    );

    // The run holds no remove and no merge-shaped link, and updated the right person.
    let changes = tb
        .store
        .run_changes(run.expect("the filing applied"))
        .await
        .unwrap();
    for change in &changes {
        assert!(
            !matches!(&change.op, ChangeOp::Remove { .. }),
            "filing removed an item: {:?}",
            change.op
        );
        assert!(
            !matches!(
                &change.op,
                ChangeOp::Link {
                    relation: Relation::SameAs,
                    ..
                }
            ),
            "filing merged two people: {:?}",
            change.op
        );
    }
    assert!(
        changes
            .iter()
            .any(|c| matches!(&c.op, ChangeOp::Update { id, .. } if id == &ivan_id))
    );
}

/// "Ivan" and "Иван" in one message make one new person, not two — the builder's
/// key is the fold, not the ASCII lowercase.
#[tokio::test]
async fn two_scripts_in_one_message_make_one_new_person() {
    let tb = Testbed::new();
    tb.models.answer_json(
        Role::QuickPass,
        people_reply(json!([
            { "name": "Ivan", "facts": [], "aliases": [] },
            { "name": "Иван", "facts": [], "aliases": [] }
        ])),
    );
    tb.file("Ivan and Иван are here").await;
    let people = tb
        .store
        .list_items(&ItemQuery {
            kinds: vec![ItemKind::Person],
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(people.len(), 1, "one person, got {people:?}");
    assert_eq!(people[0].title, "Ivan", "the first spelling is the title");
}

/// A seed draft for a person with aliases (a user-run create, like `seed`).
fn person_seed(title: &str, aliases: &[&str]) -> ItemDraft {
    let mut draft = ItemDraft::new(ItemKind::Person, title);
    draft.aliases = aliases.iter().map(|a| a.to_string()).collect();
    draft
}

/// Two people carrying the same alias — the filing picks neither
/// and makes no third person, but the fact is not dropped either: it stays as a note
/// linked to nobody, and the receipt names both candidates.
#[tokio::test]
async fn a_shared_alias_files_nowhere_and_the_receipt_names_both() {
    let tb = Testbed::new();
    tb.seed_draft(person_seed("Ivan", &["my brother", "Ваньо"]))
        .await;
    tb.seed_draft(person_seed("Ivan Petrov", &["my brother"]))
        .await;
    tb.models.answer_json(
        Role::QuickPass,
        people_reply(json!([
            { "name": "my brother", "facts": ["likes chess"], "aliases": [] }
        ])),
    );
    let id = tb.save_enriched_capture("my brother likes chess").await;
    let outcome = QuickPass::new(tb.deps()).file(id).await.unwrap();

    let people = tb
        .store
        .list_items(&ItemQuery {
            kinds: vec![ItemKind::Person],
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(people.len(), 2, "no third person and no merge: {people:?}");
    for person in &people {
        assert!(
            !person.body.contains("likes chess"),
            "the fact went to the wrong person {}: {}",
            person.title,
            person.body
        );
    }
    // The fact is kept — a note linked to nobody, logged like any filing.
    let notes = tb
        .store
        .list_items(&ItemQuery {
            kinds: vec![ItemKind::Note],
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(notes.len(), 1, "the fact stayed as one note: {notes:?}");
    assert_eq!(notes[0].body, "likes chess");
    assert_eq!(notes[0].person, None, "the note is linked to nobody");
    assert!(
        outcome
            .summary
            .created
            .contains(&(ItemKind::Note, "likes chess".to_string())),
        "the summary lists the kept note: {:?}",
        outcome.summary.created
    );
    // One receipt line names both candidates — starting with the name the user used,
    // and showing Ivan by his other alias, never the shared one.
    let line = outcome
        .summary
        .warnings
        .iter()
        .find(|w| w.contains("Not sure which"))
        .unwrap_or_else(|| {
            panic!(
                "no ambiguity receipt line in {:?}",
                outcome.summary.warnings
            )
        });
    assert!(
        line.starts_with("Not sure which 'my brother':"),
        "the line starts with the name used: {line}"
    );
    assert!(line.contains("Ivan (also: Ваньо)"), "{line}");
    assert!(line.contains("Ivan Petrov"), "{line}");
    assert!(
        !line.contains("(also: my brother"),
        "the shared alias does not tell them apart: {line}"
    );
    assert!(line.contains("tell me and I'll fix it"), "{line}");
}

/// "Ivan" and "Иван" as two titles fold together — the same rule: no wrong
/// filing, the receipt names both.
#[tokio::test]
async fn colliding_titles_file_nowhere_and_the_receipt_names_both() {
    let tb = Testbed::new();
    tb.seed(ItemKind::Person, "Ivan").await;
    tb.seed(ItemKind::Person, "Иван").await;
    tb.models.answer_json(
        Role::QuickPass,
        people_reply(json!([
            { "name": "Иван", "facts": ["likes chess"], "aliases": [] }
        ])),
    );
    let id = tb.save_enriched_capture("Иван играе шах").await;
    let outcome = QuickPass::new(tb.deps()).file(id).await.unwrap();

    let people = tb
        .store
        .list_items(&ItemQuery {
            kinds: vec![ItemKind::Person],
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(people.len(), 2, "no third person: {people:?}");
    for person in &people {
        assert!(
            !person.body.contains("likes chess"),
            "{} was touched",
            person.title
        );
    }
    let line = outcome
        .summary
        .warnings
        .iter()
        .find(|w| w.contains("Not sure which"))
        .unwrap_or_else(|| {
            panic!(
                "no ambiguity receipt line in {:?}",
                outcome.summary.warnings
            )
        });
    assert!(line.contains("Ivan") && line.contains("Иван"), "{line}");
}

/// An item whose person name is ambiguous keeps its fact — the item is created,
/// its person link stays empty, and the receipt names the candidates.
#[tokio::test]
async fn an_ambiguous_item_person_link_stays_empty() {
    let tb = Testbed::new();
    tb.seed_draft(person_seed("Ivan", &["my brother"])).await;
    tb.seed_draft(person_seed("Ivan Petrov", &["my brother"]))
        .await;
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null,
            "items": [{
                "kind": "task", "title": "Buy tea for my brother", "details": null,
                "person": "my brother", "project": null, "strength": null, "waiting_on": null,
                "due": null, "url": null, "price": null, "topics": []
            }],
            "people": [], "projects": [], "updates": [], "preferences": [], "word_fixes": []
        }),
    );
    let id = tb.save_enriched_capture("buy tea for my brother").await;
    let outcome = QuickPass::new(tb.deps()).file(id).await.unwrap();

    let task = tb
        .store
        .list_items(&ItemQuery::default())
        .await
        .unwrap()
        .into_iter()
        .find(|item| item.kind == ItemKind::Task)
        .expect("the task is kept");
    assert_eq!(task.person, None, "the person link stays empty");
    assert!(
        outcome
            .summary
            .created
            .contains(&(ItemKind::Task, "Buy tea for my brother".to_string()))
    );
    assert!(
        outcome
            .summary
            .warnings
            .iter()
            .any(|w| w.contains("Not sure which")),
        "the receipt names the candidates: {:?}",
        outcome.summary.warnings
    );
}

/// KNOWN PEOPLE marks the people whose name is shared, so the model uses the
/// full name instead of the shared one.
#[tokio::test]
async fn known_people_mark_the_shared_name() {
    let tb = Testbed::new();
    tb.seed_draft(person_seed("Ivan", &["my brother"])).await;
    tb.seed_draft(person_seed("Ivan Petrov", &["my brother"]))
        .await;
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "chitchat", "question": null, "items": [], "people": [],
            "projects": [], "updates": [], "preferences": [], "word_fixes": []
        }),
    );
    let id = tb.save_enriched_capture("hey").await;
    QuickPass::new(tb.deps()).file(id).await.unwrap();

    let request = &tb.models.requests_for(Role::QuickPass)[0];
    assert!(
        request
            .user
            .contains("Ivan (also: my brother) — name shared with Ivan Petrov"),
        "the shared name is marked, got:\n{}",
        request.user
    );
}

/// An ambiguous owner name marks nobody — the placeholder owner
/// is not made and the kv marker stays empty — but the user's fact is not dropped: it
/// stays as a note linked to nobody until the user says who they meant.
#[tokio::test]
async fn an_ambiguous_owner_name_marks_nobody() {
    use letopis_core::ports::KvStore;
    let tb = Testbed::new();
    tb.seed_draft(person_seed("Ivan", &["my brother"])).await;
    tb.seed_draft(person_seed("Ivan Petrov", &["my brother"]))
        .await;
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null, "items": [], "people": [], "projects": [],
            "updates": [], "preferences": [], "word_fixes": [],
            "self": { "name": "my brother", "facts": ["is 1.85 m"] }
        }),
    );
    let id = tb.save_enriched_capture("my brother is 1.85 m").await;
    let outcome = QuickPass::new(tb.deps()).file(id).await.unwrap();

    let items = tb.store.list_items(&ItemQuery::default()).await.unwrap();
    assert_eq!(
        items.len(),
        3,
        "the two people and the kept note, no placeholder owner: {items:?}"
    );
    let people = items
        .iter()
        .filter(|item| item.kind == ItemKind::Person)
        .count();
    assert_eq!(people, 2, "no placeholder owner was made");
    // The fact is kept — a note linked to nobody.
    let note = items
        .iter()
        .find(|item| item.kind == ItemKind::Note)
        .expect("the fact stayed as a note");
    assert_eq!(note.body, "is 1.85 m");
    assert_eq!(note.person, None, "the note is linked to nobody");
    assert!(
        tb.store
            .kv_get(letopis_core::pages::ME_OWNER_KEY)
            .await
            .unwrap()
            .is_none(),
        "the owner marker stays empty"
    );
    assert!(
        outcome
            .summary
            .warnings
            .iter()
            .any(|w| w.contains("Not sure which")),
        "the receipt names the candidates: {:?}",
        outcome.summary.warnings
    );
}

/// An alias another person already carries is not added to this one — filing
/// never creates the collision — and the summary says it was skipped.
#[tokio::test]
async fn an_alias_another_person_carries_is_not_added() {
    let tb = Testbed::new();
    let ivan = tb.seed_draft(person_seed("Ivan", &["Vanio"])).await;
    let maria = tb.seed(ItemKind::Person, "Maria").await;
    tb.models.answer_json(
        Role::QuickPass,
        people_reply(json!([
            { "name": "Maria", "facts": [], "aliases": ["Vanio", "Vanya"] }
        ])),
    );
    let id = tb
        .save_enriched_capture("Maria is also called Vanio and Vanya")
        .await;
    let outcome = QuickPass::new(tb.deps()).file(id).await.unwrap();

    let maria_item = tb.store.item(maria).await.unwrap().unwrap();
    assert_eq!(
        maria_item.aliases,
        vec!["Vanya".to_string()],
        "only the name nobody carries was added"
    );
    let ivan_item = tb.store.item(ivan).await.unwrap().unwrap();
    assert_eq!(
        ivan_item.aliases,
        vec!["Vanio".to_string()],
        "the other person's alias is untouched"
    );
    assert!(
        outcome
            .summary
            .warnings
            .iter()
            .any(|w| w.contains("Vanio") && w.contains("Maria")),
        "the summary notes the skip: {:?}",
        outcome.summary.warnings
    );
}

/// A new person does not take an alias another person already carries either.
#[tokio::test]
async fn a_new_person_does_not_take_a_carried_alias() {
    let tb = Testbed::new();
    tb.seed_draft(person_seed("Ivan", &["my brother"])).await;
    tb.models.answer_json(
        Role::QuickPass,
        people_reply(json!([
            { "name": "Vanya", "facts": [], "aliases": ["my brother", "Vanya Ivanov"] }
        ])),
    );
    let id = tb
        .save_enriched_capture("Vanya Ivanov, not to be confused with my brother")
        .await;
    let outcome = QuickPass::new(tb.deps()).file(id).await.unwrap();

    let vanya = tb
        .store
        .list_items(&ItemQuery {
            kinds: vec![ItemKind::Person],
            ..Default::default()
        })
        .await
        .unwrap()
        .into_iter()
        .find(|item| item.title == "Vanya")
        .expect("Vanya was created");
    assert_eq!(
        vanya.aliases,
        vec!["Vanya Ivanov".to_string()],
        "the carried alias was not taken"
    );
    assert!(
        outcome
            .summary
            .warnings
            .iter()
            .any(|w| w.contains("my brother")),
        "the summary notes the skip: {:?}",
        outcome.summary.warnings
    );
}

/// When the person matches through an alias, the summary names the person's
/// title, not the alias the message used.
#[tokio::test]
async fn the_summary_names_the_title_when_an_alias_matched() {
    let tb = Testbed::new();
    tb.seed_draft(person_seed("Ivan", &["my brother"])).await;
    tb.models.answer_json(
        Role::QuickPass,
        people_reply(json!([
            { "name": "my brother", "facts": ["likes chess"], "aliases": [] }
        ])),
    );
    let id = tb.save_enriched_capture("my brother likes chess").await;
    let outcome = QuickPass::new(tb.deps()).file(id).await.unwrap();
    assert_eq!(
        outcome.summary.updated,
        vec!["Ivan".to_string()],
        "the summary names the title, not the alias"
    );
}

/// KNOWN PEOPLE is bounded — at most four aliases per person (most recently added
/// first) and a total character budget with a line saying when it was cut. The filing's
/// matching still uses every alias; only the prompt section is bounded.
#[tokio::test]
async fn known_people_are_bounded_in_aliases_and_characters() {
    let tb = Testbed::new();
    // Thirty people with long aliases, seeded in order (the clock moves, so the list is
    // deterministic: most recently updated first)…
    for n in 0..30 {
        let mut draft = ItemDraft::new(ItemKind::Person, format!("Person {n:02}"));
        draft.aliases = (0..4)
            .map(|a| format!("long alias {a} of person {n:02} {}", "x".repeat(30)))
            .collect();
        tb.seed_draft(draft).await;
        tb.clock.advance(jiff::SignedDuration::from_mins(1));
    }
    // …and one person with six aliases, seeded last so it leads the list.
    let mut many = ItemDraft::new(ItemKind::Person, "Many aliases");
    for i in 0..6 {
        many.aliases.push(format!("alias {i}"));
    }
    tb.seed_draft(many).await;

    let id = tb.save_enriched_capture("hey").await;
    let capture = tb.load(id).await;
    let ctx = letopis_engine::context::assemble(&tb.deps(), &capture)
        .await
        .unwrap();

    // Four aliases, most recently added first; the older ones are not shown.
    let many_line = ctx
        .people
        .iter()
        .find(|line| line.starts_with("Many aliases"))
        .expect("the person is shown");
    assert!(
        many_line.contains("alias 5, alias 4, alias 3, alias 2"),
        "the four newest, newest first: {many_line}"
    );
    assert!(
        !many_line.contains("alias 1") && !many_line.contains("alias 0"),
        "the older aliases are not shown: {many_line}"
    );
    // The character budget cuts the section, and the cut is said.
    let notice = ctx.people.last().expect("a notice");
    assert!(notice.contains("more people not shown"), "{notice}");
    assert!(notice.contains("6000"), "{notice}");
    assert!(
        ctx.people.len() < 31,
        "the budget cut the section: {} lines",
        ctx.people.len()
    );
}

/// One receipt line per ambiguous name per message — the same name
/// in a people entry and in an item's "person" warns once, not twice.
#[tokio::test]
async fn one_receipt_line_per_ambiguous_name() {
    let tb = Testbed::new();
    tb.seed_draft(person_seed("Ivan", &["my brother"])).await;
    tb.seed_draft(person_seed("Ivan Petrov", &["my brother"]))
        .await;
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null,
            "items": [{
                "kind": "task", "title": "Buy tea for my brother", "details": null,
                "person": "my brother", "project": null, "strength": null, "waiting_on": null,
                "due": null, "url": null, "price": null, "topics": []
            }],
            "people": [{ "name": "my brother", "facts": ["likes chess"], "aliases": [] }],
            "projects": [], "updates": [], "preferences": [], "word_fixes": []
        }),
    );
    let id = tb
        .save_enriched_capture("my brother likes chess, buy tea for my brother")
        .await;
    let outcome = QuickPass::new(tb.deps()).file(id).await.unwrap();

    let lines: Vec<&String> = outcome
        .summary
        .warnings
        .iter()
        .filter(|w| w.contains("Not sure which"))
        .collect();
    assert_eq!(
        lines.len(),
        1,
        "one line per ambiguous name, got {:?}: {:?}",
        lines,
        outcome.summary.warnings
    );
    // Both facts are still kept: the note from the people entry and the task, unlinked.
    let items = tb
        .store
        .list_items(&ItemQuery {
            kinds: vec![ItemKind::Note, ItemKind::Task],
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(items.len(), 2, "the note and the task: {items:?}");
    assert!(items.iter().all(|item| item.person.is_none()));
}

/// Many people sharing one alias cannot blow the KNOWN PEOPLE
/// budget or panic on its arithmetic — the "name shared with" list is capped and the
/// budget is saturating; the section stays within budget and says when it was cut.
#[tokio::test]
async fn a_shared_alias_cannot_overflow_the_people_budget() {
    let tb = Testbed::new();
    // Sixty people (the list cap) with long titles, all carrying one shared alias.
    for n in 0..60 {
        let mut draft = ItemDraft::new(ItemKind::Person, format!("{}{}", "P".repeat(118), n));
        draft.aliases = vec!["team".to_string()];
        tb.seed_draft(draft).await;
        tb.clock.advance(jiff::SignedDuration::from_mins(1));
    }
    let id = tb.save_enriched_capture("hey").await;
    let capture = tb.load(id).await;
    let ctx = letopis_engine::context::assemble(&tb.deps(), &capture)
        .await
        .unwrap();

    // The cut is said…
    let notice = ctx.people.last().expect("a notice");
    assert!(notice.contains("more people not shown"), "{notice}");
    let shown_lines = &ctx.people[..ctx.people.len() - 1];
    // …the "name shared with" lists are capped…
    for line in shown_lines {
        assert!(
            line.matches(',').count() <= 3,
            "the shared list is capped: {line}"
        );
        assert!(line.contains(" and "), "the rest are counted: {line}");
    }
    // …and the section stays within its character budget.
    let shown: usize = shown_lines.iter().map(|line| line.chars().count()).sum();
    assert!(shown <= 6000, "the section fits the budget: {shown}");
}

/// Renaming a person by number keeps the old title as an alias (fix):
/// the update sets the title, the engine keeps the old name, and the person is
/// found by both names.
#[tokio::test]
async fn renaming_a_person_by_number_keeps_the_old_title_as_alias() {
    let tb = Testbed::new();
    let brother_id = tb.seed(ItemKind::Person, "my brother").await;
    tb.models
        .answer_json(Role::Mentions, json!({"mentions": []}));
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null,
            "items": [],
            "people": [],
            "projects": [],
            "updates": [{ "item": 1, "title": "Ivan" }],
            "verdicts": [],
            "preferences": [], "word_fixes": []
        }),
    );
    let id = tb.save_enriched_capture("my brother's name is Ivan").await;
    let outcome = QuickPass::new(tb.deps()).file(id).await.unwrap();
    assert!(outcome.run.is_some(), "the rename applied");
    assert!(
        !outcome
            .summary
            .warnings
            .iter()
            .any(|w| w.contains("already another person's")),
        "rename should not warn about a name conflict: {:?}",
        outcome.summary.warnings
    );

    let person = the_person(&tb).await;
    assert_eq!(person.id, brother_id, "the same person, not a duplicate");
    assert_eq!(person.title, "Ivan");
    assert!(
        person.aliases.iter().any(|a| a == "my brother"),
        "the old name is kept as an alias: {:?}",
        person.aliases
    );

    // Found by both names.
    let known = letopis_engine::filing::Known::new(
        tb.store
            .list_items(&ItemQuery {
                kinds: vec![ItemKind::Person],
                include_closed: true,
                ..Default::default()
            })
            .await
            .unwrap(),
    );
    assert!(known.person("Ivan").one().is_some(), "found by new name");
    assert!(
        known.person("my brother").one().is_some(),
        "found by old name"
    );
}

/// A new person whose alias equals another person's title is not a rename: it
/// creates a new person, warns, and renames nobody.
#[tokio::test]
async fn a_new_person_with_another_persons_title_as_alias_warns_and_renames_nobody() {
    let tb = Testbed::new();
    let brother_id = tb.seed(ItemKind::Person, "my brother").await;
    tb.models
        .answer_json(Role::Mentions, json!({"mentions": []}));
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null,
            "items": [],
            "people": [{ "name": "Ivan", "facts": [], "aliases": ["my brother"] }],
            "projects": [], "updates": [],
            "verdicts": [{"item": 1, "verdict": "unrelated"}],
            "preferences": [], "word_fixes": []
        }),
    );
    let id = tb.save_enriched_capture("met Ivan (not my brother)").await;
    let outcome = QuickPass::new(tb.deps()).file(id).await.unwrap();
    assert!(outcome.run.is_some(), "the new person was created");

    let people = tb
        .store
        .list_items(&ItemQuery {
            kinds: vec![ItemKind::Person],
            include_closed: true,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(
        people.len(),
        2,
        "a new person was created, nobody renamed: {people:?}"
    );
    let brother = people.iter().find(|p| p.id == brother_id).unwrap();
    assert_eq!(
        brother.title, "my brother",
        "the original person was not renamed"
    );
    let ivan = people.iter().find(|p| p.title == "Ivan").unwrap();
    assert!(
        !ivan.aliases.iter().any(|a| a == "my brother"),
        "the carried alias was not taken: {:?}",
        ivan.aliases
    );
    assert!(
        outcome
            .summary
            .warnings
            .iter()
            .any(|w| w.contains("already another person's")),
        "the conflict is warned: {:?}",
        outcome.summary.warnings
    );
}
