//! Contract: the asks of one chat message — the evening review is one message
//! with an ask per card, and a button press finds its message's asks. An ask knows its
//! chat: the same message number on another platform is another message.

use super::{FullStore, T0, T1, create_one};
use crate::fixtures::ts;
use letopis_core::attention::{AskSurface, NewAsk};
use letopis_core::chat::{ChannelRef, MessageRef};
use letopis_core::item::ItemKind;

/// The channel the test's messages live on.
fn channel() -> ChannelRef {
    ChannelRef::on("discord", "1")
}

/// An ask about `item` that went out as `message`.
fn ask(item: letopis_core::ids::ItemId, message: Option<&str>) -> NewAsk {
    NewAsk {
        chat_message: message.map(|id| MessageRef {
            channel: channel(),
            id: id.to_string(),
        }),
        ..NewAsk::item(AskSurface::Review, item)
    }
}

/// `asks_for_message` returns exactly the asks of that message — oldest first, asks
/// recorded at the same instant in the order they were recorded, answers included — and
/// an empty list for an unknown message or for asks with no message.
pub async fn asks_for_message_returns_one_messages_asks_in_order(s: &impl FullStore) {
    let a = create_one(s, ItemKind::Task, "Call the dentist", T0).await;
    let b = create_one(s, ItemKind::Task, "Book the car", T0).await;
    let c = create_one(s, ItemKind::Task, "Pay the rent", T0).await;
    let d = create_one(s, ItemKind::Task, "Water the plants", T0).await;
    let first = s.record_ask(ask(a, Some("msg-1")), ts(T0)).await.unwrap();
    s.record_ask(ask(b, Some("msg-1")), ts(T0)).await.unwrap();
    s.record_ask(ask(c, Some("msg-1")), ts(T0)).await.unwrap();
    s.record_ask(ask(d, Some("msg-2")), ts(T0)).await.unwrap();
    s.record_ask(ask(d, None), ts(T0)).await.unwrap();
    s.record_answer(first.id, "notnow", ts(T1)).await.unwrap();

    let asks = s
        .asks_for_message(&MessageRef {
            channel: channel(),
            id: "msg-1".to_string(),
        })
        .await
        .unwrap();
    let items: Vec<_> = asks.iter().map(|ask| ask.subject_item).collect();
    assert_eq!(
        items,
        vec![Some(a), Some(b), Some(c)],
        "the message's asks, in recording order"
    );
    assert_eq!(asks[0].answer.as_deref(), Some("notnow"), "answers show");
    assert_eq!(asks[1].answer, None);

    assert_eq!(
        s.asks_for_message(&MessageRef {
            channel: channel(),
            id: "msg-2".to_string(),
        })
        .await
        .unwrap()
        .len(),
        1
    );
    assert!(
        s.asks_for_message(&MessageRef {
            channel: channel(),
            id: "msg-3".to_string(),
        })
        .await
        .unwrap()
        .is_empty()
    );
    assert!(
        s.asks_for_message(&MessageRef {
            channel: channel(),
            id: String::new(),
        })
        .await
        .unwrap()
        .is_empty()
    );
}

/// Two asks with the same message id on different platforms are found separately: a press on an app card must not answer an old Telegram message's
/// asks, and the two messages never mix.
pub async fn asks_for_message_finds_the_same_id_per_channel(s: &impl FullStore) {
    let a = create_one(s, ItemKind::Task, "Call the dentist", T0).await;
    let b = create_one(s, ItemKind::Task, "Book the car", T0).await;
    let app = MessageRef {
        channel: ChannelRef::app("owner"),
        id: "1".to_string(),
    };
    let telegram = MessageRef {
        channel: ChannelRef::on("telegram", "1"),
        id: "1".to_string(),
    };
    s.record_ask(
        NewAsk {
            chat_message: Some(app.clone()),
            ..NewAsk::item(AskSurface::Review, a)
        },
        ts(T0),
    )
    .await
    .unwrap();
    s.record_ask(
        NewAsk {
            chat_message: Some(telegram.clone()),
            ..NewAsk::item(AskSurface::Review, b)
        },
        ts(T0),
    )
    .await
    .unwrap();
    let asks = s.asks_for_message(&app).await.unwrap();
    assert_eq!(asks.len(), 1, "only the app ask");
    assert_eq!(asks[0].subject_item, Some(a));
    let asks = s.asks_for_message(&telegram).await.unwrap();
    assert_eq!(asks.len(), 1, "only the Telegram ask");
    assert_eq!(asks[0].subject_item, Some(b));
}
