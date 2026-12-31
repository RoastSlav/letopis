//! Update-family apply tests: field rewrites and clears, aliases, the confirmed-item
//! refusal and the recurring-date round trip.

use super::super::{one, update};
use crate::contract::{FullStore, T0, T1, T2, T3, apply_ops};
use crate::fixtures::{topic, ts};
use letopis_core::change::{ChangeOp, ChangeSet, ItemDraft, ItemPatch, RunKind, UndoTarget};
use letopis_core::error::StoreError;
use letopis_core::item::{ItemKind, ItemStatus, Provenance, Strength};
use letopis_core::repeat::{Repeat, RepeatRule, RepeatUnit};

/// Updates rewrite fields, `Some(None)` clears optional fields, `updated_at` moves.
pub async fn update_rewrites_and_clears(s: &impl FullStore) {
    let mut draft = ItemDraft::new(ItemKind::Intention, "Compact telescope");
    draft.body = "Seen at a shop".into();
    draft.strength = Some(Strength::Someday);
    draft.waiting_on = Some("money".into());
    draft.due = Some("2026-12-20".parse().unwrap());
    draft.due_time = Some("10:00".parse().unwrap());
    let run = apply_ops(
        s,
        RunKind::Filing,
        vec![ChangeOp::Create {
            draft,
            reason: "r".into(),
        }],
        T0,
    )
    .await;
    let id = run.created(0).unwrap();
    let patch = ItemPatch {
        body: Some("Bought one second-hand".into()),
        status: Some(ItemStatus::Achieved),
        due: Some(None),
        waiting_on: Some(None),
        topics: Some(vec![topic("health"), topic("home")]),
        ..Default::default()
    };
    apply_ops(s, RunKind::Filing, vec![update(id, patch)], T1).await;
    let it = s.item(id).await.unwrap().unwrap();
    assert_eq!(it.body, "Bought one second-hand");
    assert_eq!(it.status, ItemStatus::Achieved);
    assert_eq!(it.due, None);
    assert_eq!(
        it.due_time, None,
        "clearing the anchor date clears its time of day"
    );
    assert_eq!(it.waiting_on, None);
    assert_eq!(
        it.strength,
        Some(Strength::Someday),
        "untouched fields stay"
    );
    assert_eq!(it.topics, vec![topic("health"), topic("home")]);
    assert_eq!(it.updated_at, ts(T1));
    assert_eq!(it.created_at, ts(T0));
}

/// Aliases ride on items — a create keeps them (the store normalizes: trimmed,
/// de-duplicated case-insensitively), an update replaces the list and caps it, and an
/// empty list clears it. Round-trips on every store.
pub async fn aliases_round_trip(s: &impl FullStore) {
    let mut draft = ItemDraft::new(ItemKind::Person, "Ivan");
    draft.aliases = vec![" my brother ".into(), "My Brother".into(), "Ваньо".into()];
    let run = apply_ops(
        s,
        RunKind::Filing,
        vec![ChangeOp::Create {
            draft,
            reason: "said".into(),
        }],
        T0,
    )
    .await;
    let id = run.created(0).unwrap();
    let item = s.item(id).await.unwrap().unwrap();
    assert_eq!(
        item.aliases,
        vec!["my brother".to_string(), "Ваньо".to_string()],
        "the create keeps the normalized aliases (trimmed, de-duplicated)"
    );
    // An update replaces the list and caps it (trim, cut to 60 chars, at most 16).
    let mut over = Vec::new();
    for i in 0..(letopis_core::aliases::MAX_ALIASES + 4) {
        over.push(format!("Alias {i}"));
    }
    over.push("x".repeat(letopis_core::aliases::MAX_ALIAS_CHARS + 10));
    let patch = ItemPatch {
        aliases: Some(over),
        ..Default::default()
    };
    apply_ops(s, RunKind::Filing, vec![update(id, patch)], T1).await;
    let replaced = s.item(id).await.unwrap().unwrap().aliases;
    assert_eq!(
        replaced.len(),
        letopis_core::aliases::MAX_ALIASES,
        "the update caps the list at 16 aliases"
    );
    assert!(
        replaced
            .iter()
            .all(|a| a.chars().count() <= letopis_core::aliases::MAX_ALIAS_CHARS),
        "every alias is at most 60 chars: {replaced:?}"
    );
    // …and an empty list clears it; an absent one leaves it alone.
    let cleared = apply_ops(
        s,
        RunKind::Filing,
        vec![update(
            id,
            ItemPatch {
                aliases: Some(Vec::new()),
                ..Default::default()
            },
        )],
        T2,
    )
    .await;
    assert!(s.item(id).await.unwrap().unwrap().aliases.is_empty());
    // Undoing the clearing update brings the aliases back — the before-image
    // rides in the change log, so the undo replays it on every store, Postgres included.
    s.undo(UndoTarget::Run(cleared.run), ts(T3)).await.unwrap();
    let restored = s.item(id).await.unwrap().unwrap();
    assert_eq!(
        restored.aliases, replaced,
        "undo of the clearing update brought the capped list back whole"
    );
    // Exact history: the create, the two updates and the undo's own row — four rows,
    // oldest first; the undone update stays in the history, marked.
    let history = s.item_history(id).await.unwrap();
    assert_eq!(
        history.len(),
        4,
        "create + two updates + the undo row: {history:?}"
    );
    assert!(matches!(history[0].op, ChangeOp::Create { .. }));
    assert!(matches!(history[1].op, ChangeOp::Update { .. }));
    assert!(matches!(history[2].op, ChangeOp::Update { .. }));
    assert!(
        history[2].undone_at.is_some(),
        "the undone update stays, marked"
    );
    assert_eq!(history[3].run_kind, RunKind::Undo);
}

/// The model never changes a confirmed item; the user can.
pub async fn confirmed_items_refuse_model_runs(s: &impl FullStore) {
    let id = one(s, ItemKind::Task, "Renew the passport", &[]).await;
    let confirm = ItemPatch {
        provenance: Some(Provenance::Confirmed),
        ..Default::default()
    };
    apply_ops(s, RunKind::User, vec![update(id, confirm)], T1).await;
    for run in [RunKind::Filing, RunKind::Check, RunKind::Tidy] {
        let patch = ItemPatch {
            title: Some("Something else".into()),
            ..Default::default()
        };
        let set = ChangeSet {
            run,
            capture: None,
            ops: vec![update(id, patch)],
            role: None,
            model: None,
        };
        let err = s.apply(set, ts(T2)).await.unwrap_err();
        assert!(matches!(err, StoreError::Conflict(_)), "{run:?}: {err:?}");
    }
    let patch = ItemPatch {
        status: Some(ItemStatus::Done),
        ..Default::default()
    };
    apply_ops(s, RunKind::User, vec![update(id, patch)], T2).await;
    assert_eq!(s.item(id).await.unwrap().unwrap().status, ItemStatus::Done);
}

/// A repeating date round-trips through the store — rule, optional end and
/// lead time exactly as filed — a patch replaces or clears it, and undoing the
/// change restores the old recurrence from the before-image. The computed next
/// occurrence follows the stored anchor: Feb 29 lands on Feb 28 in non-leap
/// years, month-end clamps, and a DST changeover never moves a day (civil dates).
pub async fn repeat_round_trips(s: &impl FullStore) {
    let yearly = Repeat {
        rule: RepeatRule::Yearly,
        end: Some("2030-03-12".parse().unwrap()),
        lead_days: Some(14),
    };
    let mut draft = ItemDraft::new(ItemKind::Event, "Mira's birthday");
    draft.due = Some("2024-02-29".parse().unwrap());
    draft.repeat = Some(yearly);
    let run = apply_ops(
        s,
        RunKind::Filing,
        vec![ChangeOp::Create {
            draft,
            reason: "said".into(),
        }],
        T0,
    )
    .await;
    let id = run.created(0).unwrap();
    let item = s.item(id).await.unwrap().unwrap();
    assert_eq!(item.repeat, Some(yearly), "the rule round-trips");
    assert_eq!(item.due, Some("2024-02-29".parse().unwrap()));
    // The computed occurrence follows the stored anchor.
    assert_eq!(
        item.next_occurrence("2027-01-01".parse().unwrap()),
        Some("2027-02-28".parse().unwrap()),
        "Feb 29 lands on Feb 28 in the non-leap year"
    );
    assert_eq!(
        item.next_occurrence("2028-01-01".parse().unwrap()),
        Some("2028-02-29".parse().unwrap()),
        "the leap year keeps Feb 29"
    );

    // A patch replaces the rule (monthly, no end, no lead) …
    let monthly = Repeat {
        rule: RepeatRule::Monthly,
        end: None,
        lead_days: None,
    };
    let changed = apply_ops(
        s,
        RunKind::User,
        vec![update(
            id,
            ItemPatch {
                repeat: Some(Some(monthly)),
                ..Default::default()
            },
        )],
        T1,
    )
    .await;
    let item = s.item(id).await.unwrap().unwrap();
    assert_eq!(item.repeat, Some(monthly));
    assert_eq!(
        item.next_occurrence("2026-02-01".parse().unwrap()),
        Some("2026-02-28".parse().unwrap()),
        "month-end clamps from the new rule"
    );

    // … undoing the change restores the yearly recurrence from the before-image.
    s.undo(UndoTarget::Run(changed.run), ts(T2)).await.unwrap();
    assert_eq!(
        s.item(id).await.unwrap().unwrap().repeat,
        Some(yearly),
        "undo restores the old recurrence"
    );

    // Clearing it leaves a one-off date.
    apply_ops(
        s,
        RunKind::User,
        vec![update(
            id,
            ItemPatch {
                repeat: Some(None),
                ..Default::default()
            },
        )],
        T3,
    )
    .await;
    assert_eq!(s.item(id).await.unwrap().unwrap().repeat, None);
    // A DST changeover (2026-03-29 in Bulgaria) never moves a civil date: the
    // stored anchor rolls over day by day across it.
    apply_ops(
        s,
        RunKind::User,
        vec![update(
            id,
            ItemPatch {
                due: Some(Some("2026-03-28".parse().unwrap())),
                repeat: Some(Some(Repeat {
                    rule: RepeatRule::Every {
                        unit: RepeatUnit::Days,
                        n: 1,
                    },
                    end: None,
                    lead_days: None,
                })),
                ..Default::default()
            },
        )],
        T3,
    )
    .await;
    let item = s.item(id).await.unwrap().unwrap();
    assert_eq!(
        item.next_occurrence("2026-03-29".parse().unwrap()),
        Some("2026-03-29".parse().unwrap()),
        "no skipped or doubled day across the changeover"
    );
}
