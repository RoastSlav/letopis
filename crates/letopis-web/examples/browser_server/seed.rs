//! The seed data for the browser server: fills the memory store and the fake
//! admin with the items and their links, the due tasks, the people and their
//! pages, the collections and the filing switch. The environment gates are
//! taken as parameters.

use letopis_core::change::{ChangeOp, ChangeSet, RunKind};
use letopis_core::item::{ItemKind, Sensitivity};
use letopis_core::ports::{Clock, KnowledgeWrite};

use crate::support;

/// The ids the harness's control routes and the admin seed hand around: the
/// first filing run, the item the "removed" run took, and the three items the
/// first run created.
#[derive(Default)]
pub struct Ids {
    /// The first filing run's id, as text.
    pub first_run: String,
    /// The id of the item the third run removed, as text.
    pub removed_id: String,
    /// The "Buy oat milk" note the first run created.
    pub oat: letopis_core::ids::ItemId,
    /// The "Renew the passport" task the first run created.
    pub passport: letopis_core::ids::ItemId,
    /// The "SECRET-TITLE-XYZ" note the first run created.
    pub secret: letopis_core::ids::ItemId,
}

/// Fill the store and the fake admin with the harness's data: the settings'
/// canned replies, the items and their links, the due tasks, the people and
/// their pages, the collections. `many_due` adds the extra due tasks the
/// "show all" check needs.
pub async fn fill(app: &support::App, many_due: bool) -> Ids {
    let now = app.clock.now();
    app.admin.set_monthly_budget(Ok(0.8));
    {
        use letopis_core::admin::{AdminReply, SettingsDone};
        use std::str::FromStr;
        let done = |text: &str| {
            AdminReply::Done(SettingsDone {
                text: text.into(),
                change: Some(
                    letopis_core::ids::ChangeId::from_str("019b2c6e-7b0a-7c5d-8e4f-a1b2c3d4e5f6")
                        .unwrap()
                        .0,
                ),
            })
        };
        app.admin.canned_set_reply(done(
            "Saved budget.monthly_usd. Apply the settings to use it.",
        ));
        app.admin.canned_unset_reply(done(
            "Removed budget.monthly_usd. Apply the settings to use it.",
        ));
        app.admin
            .canned_set_enabled_reply(done("set plugins.finance.enabled"));
    }
    let mut set = ChangeSet::new(RunKind::Filing, None);
    let mut secret_op = letopis_testkit::fixtures::create(
        ItemKind::Note,
        "SECRET-TITLE-XYZ",
        &["secret-topic", "shared"],
    );
    if let ChangeOp::Create { draft, .. } = &mut secret_op {
        draft.sensitivity = Sensitivity::Sensitive;
    }
    let mut oat_op = letopis_testkit::fixtures::create(
        ItemKind::Note,
        "Buy oat milk <b>bold?</b>",
        &["groceries", "shared"],
    );
    if let ChangeOp::Create { draft, .. } = &mut oat_op {
        draft.body = "## Shopping\n\nGet **oat milk** and *bread* from the [market](https://example.org/market).\n\n- one item\n- two `code` item\n\n1. first\n2. second\n\n> a quote line\n\n```\nlet x = <tag>;\n```\n\nHostile: <script>alert(1)</script> [click](javascript:alert(2)) [ent](&#106;avascript:alert(3)) <img src=x onerror=alert(4)>"
            .into();
    }
    set.ops = vec![
        oat_op,
        letopis_testkit::fixtures::create(ItemKind::Task, "Renew the passport", &["admin"]),
        secret_op,
        ChangeOp::Link {
            from: letopis_core::change::ItemRef::New(0),
            to: letopis_core::change::ItemRef::New(2),
            relation: letopis_core::change::Relation::About,
            reason: "seed link".into(),
        },
        ChangeOp::Link {
            from: letopis_core::change::ItemRef::New(1),
            to: letopis_core::change::ItemRef::New(0),
            relation: letopis_core::change::Relation::For,
            reason: "seed link 2".into(),
        },
        ChangeOp::Link {
            from: letopis_core::change::ItemRef::New(1),
            to: letopis_core::change::ItemRef::New(2),
            relation: letopis_core::change::Relation::WaitsFor,
            reason: "Renew the passport waits for SECRET-TITLE-XYZ".into(),
        },
    ];
    let first = app.store.apply(set, now).await.expect("apply");
    let mut set2 = ChangeSet::new(RunKind::WordFix, None);
    set2.ops = vec![letopis_testkit::fixtures::create(
        ItemKind::Note,
        "Second run note",
        &["groceries"],
    )];
    app.store.apply(set2, now).await.expect("apply 2");
    let mut set3 = ChangeSet::new(RunKind::User, None);
    set3.ops = vec![letopis_testkit::fixtures::create(
        ItemKind::Note,
        "WEBCHECK-REMOVED",
        &["groceries"],
    )];
    let third = app.store.apply(set3, now).await.expect("apply 3");
    let mut set4 = ChangeSet::new(RunKind::User, None);
    set4.ops = vec![ChangeOp::Remove {
        id: third.created(0).expect("third"),
        reason: "gone".into(),
    }];
    app.store.apply(set4, now).await.expect("apply 4");
    {
        // Due things for the start page: today (task, event with a time, a
        // sensitive one), overdue, and enough to pass the limit.
        let mut due = ChangeSet::new(RunKind::Filing, None);
        let mk = |kind: ItemKind, title: &str, day: &str, time: Option<&str>, hidden: bool| {
            let mut op = letopis_testkit::fixtures::create(kind, title, &["admin"]);
            if let ChangeOp::Create { draft, .. } = &mut op {
                draft.due = Some(day.parse().expect("date"));
                draft.due_time = time.map(|t| t.parse().expect("time"));
                if hidden {
                    draft.sensitivity = Sensitivity::Sensitive;
                }
            }
            op
        };
        due.ops = vec![
            mk(
                ItemKind::Task,
                "Pay the electricity bill",
                "2026-12-08",
                None,
                false,
            ),
            mk(
                ItemKind::Event,
                "Dentist, bring the X-ray pictures from the last visit and the insurance card",
                "2026-12-08",
                Some("16:30"),
                false,
            ),
            mk(ItemKind::Task, "SECRET-DUE-TODAY", "2026-12-08", None, true),
            mk(
                ItemKind::Task,
                "Return the library books",
                "2026-12-05",
                None,
                false,
            ),
            mk(ItemKind::Task, "SECRET-OVERDUE", "2026-12-04", None, true),
            mk(
                ItemKind::Task,
                "Due tomorrow, not today",
                "2026-12-09",
                None,
                false,
            ),
        ];
        if many_due {
            for n in 1..=9 {
                due.ops.push(mk(
                    ItemKind::Task,
                    &format!("Small thing {n}"),
                    "2026-12-08",
                    None,
                    false,
                ));
            }
        }
        let due_applied = app.store.apply(due, now).await.expect("due things");
        // The undo fixture: the electricity task, then one user
        // run that changes three of its fields — the log's undo has one change
        // to take back, a whole run to take back and the old values to bring
        // back. No new item: the lists keep their counts.
        let electricity = due_applied.created(0).expect("the electricity task");
        let mut changes = ChangeSet::new(RunKind::User, None);
        changes.ops = vec![
            ChangeOp::Update {
                id: electricity,
                patch: letopis_core::change::ItemPatch {
                    title: Some("the second title".into()),
                    ..Default::default()
                },
                reason: "seed".into(),
            },
            ChangeOp::Update {
                id: electricity,
                patch: letopis_core::change::ItemPatch {
                    body: Some("the second body".into()),
                    ..Default::default()
                },
                reason: "seed".into(),
            },
            ChangeOp::Update {
                id: electricity,
                patch: letopis_core::change::ItemPatch {
                    waiting_on: Some(Some("the seed waits".into())),
                    ..Default::default()
                },
                reason: "seed".into(),
            },
        ];
        app.store
            .apply(changes, now)
            .await
            .expect("the undo fixture's run");
    }
    let removed_id = third.created(0).expect("third").to_string();
    let first_run = first.run.to_string();
    let ids = Ids {
        first_run,
        removed_id,
        oat: first.created(0).expect("oat"),
        passport: first.created(1).expect("passport"),
        secret: first.created(2).expect("secret"),
    };
    {
        use letopis_core::pages::PageScope;
        let passport = ids.passport;
        let mut who = letopis_testkit::fixtures::create(ItemKind::Person, "SECRET-PERSON", &[]);
        if let ChangeOp::Create { draft, .. } = &mut who {
            draft.sensitivity = Sensitivity::Sensitive;
        }
        let mut set = ChangeSet::new(RunKind::User, None);
        set.ops = vec![
            who,
            letopis_testkit::fixtures::create(ItemKind::Person, "Plain Person", &[]),
        ];
        let people = app.store.apply(set, now).await.expect("people");
        let mut set = ChangeSet::new(RunKind::Page, None);
        for (i, name) in ["SECRET-PERSON", "Plain Person"].iter().enumerate() {
            set.ops.push(ChangeOp::CreatePage {
                question: format!("What do I know about {name}?"),
                scope: PageScope::Person {
                    item: people.created(i).expect("person"),
                },
                built_in: None,
                sensitivity: Sensitivity::Normal,
                reason: "seed".into(),
            });
        }
        app.store.apply(set, now).await.expect("person pages");
        let mut set = ChangeSet::new(RunKind::User, None);
        set.ops = vec![
            ChangeOp::CreateCollection {
                name: "SECRET-COLLECTION".into(),
                sensitivity: Sensitivity::Sensitive,
                reason: "seed".into(),
            },
            ChangeOp::CreateCollection {
                name: "Plain collection".into(),
                sensitivity: Sensitivity::Normal,
                reason: "seed".into(),
            },
        ];
        app.store.apply(set, now).await.expect("collections");
        use letopis_core::ports::ItemRead;
        let all = app.store.collections().await.expect("collections");
        let mut set = ChangeSet::new(RunKind::User, None);
        for (c, _) in &all {
            set.ops.push(ChangeOp::AddToCollection {
                item: letopis_core::change::ItemRef::Existing(passport),
                collection: letopis_core::change::CollectionRef::Existing(c.id),
                sensitivity: Sensitivity::Normal,
                reason: format!("put into {}", c.name),
            });
        }
        app.store.apply(set, now).await.expect("members");
    }
    ids
}

/// The filing switch: a message filed into one task, then retitled by
/// the check an hour later; returns the filing run's id, which `/__filing`
/// hands back.
pub async fn filing(app: &support::App) -> String {
    use letopis_core::capture::{CaptureKind, CaptureSource, NewCapture};
    use letopis_core::ports::CaptureRepo;
    let now = app.clock.now();
    let capture = app
        .store
        .save_capture(
            NewCapture {
                source: CaptureSource::Cli,
                kind: CaptureKind::Text,
                raw_text: "water the plants".into(),
                files: vec![],
                said_at: now,
                channel: None,
                imported_from: None,
                sensitivity: Sensitivity::Normal,
            },
            now,
        )
        .await
        .expect("capture");
    let mut set = ChangeSet::new(RunKind::Filing, Some(capture.id));
    set.ops = vec![letopis_testkit::fixtures::create(
        ItemKind::Task,
        "Water the plants",
        &["home"],
    )];
    let filed = app.store.apply(set, now).await.expect("filing");
    let item = filed.created(0).expect("item");
    let mut fix = ChangeSet::new(RunKind::Check, Some(capture.id));
    fix.ops = vec![ChangeOp::Update {
        id: item,
        patch: letopis_core::change::ItemPatch {
            title: Some("Water the balcony plants".into()),
            ..Default::default()
        },
        reason: "the check".into(),
    }];
    app.store
        .apply(fix, now + jiff::SignedDuration::from_mins(1))
        .await
        .expect("check");
    filed.run.to_string()
}
