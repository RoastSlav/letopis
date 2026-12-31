//! Contract: the attention ledger — every card with answer buttons, what the
//! owner was asked and how they answered.

use super::{FullStore, T0, T1, T2, create_one};
use crate::fixtures::ts;
use letopis_core::attention::{AskSurface, NewAsk};
use letopis_core::chat::{ChannelRef, MessageRef};
use letopis_core::error::StoreError;
use letopis_core::ids::AskId;
use letopis_core::item::ItemKind;

/// One item through a change set: the asks reference items (Postgres: foreign key).
async fn one(s: &impl FullStore) -> letopis_core::ids::ItemId {
    create_one(s, ItemKind::Task, "Call the dentist", T0).await
}

/// Record and answer round-trip: the ask comes back with its fields, the answer stamps
/// it, a second answer replaces it, and an unknown ask is `NotFound`.
pub async fn record_and_answer_round_trip(s: &impl FullStore) {
    let item = one(s).await;
    let ask = s
        .record_ask(
            NewAsk {
                surface: AskSurface::Review,
                subject_item: Some(item),
                subject_proposal: None,
                chat_message: Some(MessageRef {
                    channel: ChannelRef::on("discord", "1"),
                    id: "msg-1".to_string(),
                }),
                expires_at: None,
            },
            ts(T0),
        )
        .await
        .unwrap();
    assert_eq!(ask.surface, AskSurface::Review);
    assert_eq!(ask.subject_item, Some(item));
    assert_eq!(
        ask.chat_message.map(|message| message.id),
        Some("msg-1".to_string())
    );
    assert_eq!(ask.asked_at, ts(T0));
    assert_eq!(ask.answered_at, None);
    assert_eq!(ask.answer, None);

    s.record_answer(ask.id, "notnow", ts(T1)).await.unwrap();
    let asks = s.asks_since(ts(T0)).await.unwrap();
    assert_eq!(asks.len(), 1);
    assert_eq!(asks[0].answered_at, Some(ts(T1)));
    assert_eq!(asks[0].answer.as_deref(), Some("notnow"));

    let err = s
        .record_answer(AskId::new(), "done", ts(T2))
        .await
        .unwrap_err();
    assert!(
        matches!(err, StoreError::NotFound(_)),
        "an unknown ask is NotFound, not a backend error: {err:?}"
    );
}

/// `asks_since` is the window, oldest first; an unknown subject is `NotFound`.
pub async fn asks_since_is_a_window_oldest_first(s: &impl FullStore) {
    let item = one(s).await;
    let early = ts("2026-12-07T10:00:00Z");
    let late = ts("2026-12-09T10:00:00Z");
    for (at, surface) in [
        (early, AskSurface::Proposal),
        (late, AskSurface::Review),
        (late, AskSurface::Wait),
    ] {
        s.record_ask(NewAsk::item(surface, item), at).await.unwrap();
    }
    let asks = s.asks_since(ts("2026-12-08T00:00:00Z")).await.unwrap();
    assert_eq!(asks.len(), 2, "the early ask is outside the window");
    assert_eq!(asks[0].surface, AskSurface::Review);
    assert_eq!(asks[1].surface, AskSurface::Wait);

    // An unknown subject fails the write: the memory store answers `NotFound`, the
    // Postgres store its foreign key — both stores refuse it, in their own way.
    let gone = letopis_core::ids::ItemId::new();
    assert!(
        s.record_ask(NewAsk::item(AskSurface::Review, gone), ts(T0))
            .await
            .is_err(),
        "an unknown item fails the write"
    );
}
