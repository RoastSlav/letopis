//! Filing test for the acquired verdict: buying something closes the matching want
//! and files the Thing with its price, linked to the same project.

use super::tests::{capture, ctx, reply, stored};
use super::*;
use crate::context::NumberedItem;
use jiff::tz::TimeZone;
use letopis_core::change::{ChangeOp, ItemRef, Relation};
use letopis_core::ids::ItemId;
use letopis_core::item::{ItemKind, ItemStatus};
use serde_json::json;
use std::collections::BTreeMap;

/// A bought/arrived matching want: the acquired verdict closes the want and the
/// engine files the thing with its price, linked to the same project.
#[test]
fn acquired_verdict_closes_want_and_creates_priced_thing_in_project() {
    let mut want = stored(ItemKind::Intention, "Buy new wipers for the Fabia", "");
    let project = ItemId::new();
    want.project = Some(project);

    let item = NumberedItem {
        id: want.id,
        kind: want.kind,
        title: want.title.clone(),
        line: format!("[1] intention \"{}\"", want.title),
    };
    let json = reply(json!({
        "intent": "capture", "question": null,
        "items": [],
        "people": [], "projects": [], "updates": [],
        "verdicts": [{
            "item": 1,
            "verdict": "acquired",
            "title": "Bosch Aerotwin wipers",
            "details": "front pair",
            "price": "18.90",
            "status": null,
            "acquired": null,
            "url": null
        }],
        "preferences": [], "word_fixes": []
    }));
    let (set, summary) = to_change_set_with(
        &json,
        &ctx(vec![item]),
        &capture("bought the wipers 18.90, bosch aerotwin"),
        &Known::default(),
        None,
        std::slice::from_ref(&want),
        &BTreeMap::new(),
        &TimeZone::UTC,
    )
    .unwrap();

    // The want is closed as achieved.
    assert!(
        summary
            .closed
            .iter()
            .any(|c| c.contains("Buy new wipers for the Fabia") && c.contains("achieved")),
        "want should be closed: {:?}",
        summary.closed
    );
    let mut saw_thing = false;
    let mut saw_close = false;
    let mut saw_link = false;
    let mut thing_ref = None;
    for (idx, op) in set.ops.iter().enumerate() {
        match op {
            ChangeOp::Create { draft, .. } if draft.kind == ItemKind::Thing => {
                saw_thing = true;
                assert_eq!(draft.title, "Bosch Aerotwin wipers");
                assert_eq!(draft.price.as_deref(), Some("18.90"));
                assert_eq!(draft.project, Some(ItemRef::Existing(project)));
                thing_ref = Some(ItemRef::New(idx));
            }
            ChangeOp::Update { id, patch, .. } if *id == want.id => {
                saw_close = true;
                assert_eq!(patch.status, Some(ItemStatus::Achieved));
            }
            ChangeOp::Link {
                from, to, relation, ..
            } if *to == ItemRef::Existing(want.id) && *relation == Relation::Replaces => {
                saw_link = true;
                if let Some(tr) = thing_ref {
                    assert_eq!(*from, tr);
                }
            }
            _ => {}
        }
    }
    assert!(saw_thing, "thing should be created: {:?}", set.ops);
    assert!(saw_close, "want should be updated/closed: {:?}", set.ops);
    assert!(saw_link, "thing should replace the want: {:?}", set.ops);
}
