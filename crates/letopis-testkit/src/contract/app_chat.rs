//! Contract: the web chat outbox, the conversation the user's chat page polls.

use super::{FullStore, T0, T1, T2, T3};
use crate::fixtures::ts;
use letopis_core::chat::{AnswerLine, Button, ButtonAction, ChannelRef, LineKind};
use letopis_core::error::StoreError;
use letopis_core::ports::{AppDirection, NewAppMessage};

/// The user's web chat conversation.
const CHANNEL: &str = "app:owner";

/// One message of `direction` with text `text` in `channel`.
fn message(channel: &str, text: &str) -> NewAppMessage {
    NewAppMessage {
        channel: ChannelRef(channel.to_string()),
        direction: AppDirection::Out,
        text: text.to_string(),
        buttons: Vec::new(),
        lines: Vec::new(),
        images: Vec::new(),
        reply_to: None,
    }
}

/// The ids of rows, in the order they came back.
fn ids(rows: &[letopis_core::ports::AppMessage]) -> Vec<i64> {
    rows.iter().map(|row| row.id).collect()
}

/// A button whose action is a proposal decision.
fn proposal_button(label: &str) -> Button {
    Button {
        label: label.to_string(),
        action: ButtonAction::Proposal {
            id: letopis_core::ids::ProposalId::new(),
            action: letopis_core::proposal::ProposalDecision::Accept,
        },
    }
}

/// A message writes a row and reads back as stored.
pub async fn add_then_read_back(s: &impl FullStore) {
    let added = s
        .add_app_message(message(CHANNEL, "the bike is in the garage"), ts(T0))
        .await
        .unwrap();
    assert_eq!(added.channel, ChannelRef(CHANNEL.to_string()));
    assert_eq!(added.direction, AppDirection::Out);
    assert_eq!(added.text, "the bike is in the garage");
    assert!(added.reactions.is_empty());
    let got = s.app_message(added.id).await.unwrap().expect("the row");
    assert_eq!(got, added);
}

/// Ids and seqs only grow, in the order the rows were written.
pub async fn ids_and_seqs_only_grow(s: &impl FullStore) {
    let mut rows = Vec::new();
    for text in ["one", "two", "three"] {
        rows.push(
            s.add_app_message(message(CHANNEL, text), ts(T0))
                .await
                .unwrap(),
        );
    }
    for pair in rows.windows(2) {
        assert!(pair[1].id > pair[0].id, "the id grows");
        assert!(pair[1].seq > pair[0].seq, "the seq grows");
    }
    let last = rows.last().expect("three rows").seq;
    assert_eq!(s.app_max_seq(CHANNEL).await.unwrap(), last);
}

/// An edit replaces the text and the buttons and takes a new `seq`; `text: None` keeps the
/// lines, a text edit clears them.
pub async fn edit_replaces_text_and_buttons_and_bumps_seq(s: &impl FullStore) {
    let mut with_lines = message(CHANNEL, "before");
    with_lines.lines = vec![AnswerLine {
        kind: LineKind::Idea,
        text: "an idea".to_string(),
    }];
    let row = s.add_app_message(with_lines.clone(), ts(T0)).await.unwrap();
    let buttons = [proposal_button("Accept")];
    s.edit_app_message(row.id, Some("after"), &buttons, ts(T1))
        .await
        .unwrap();
    let edited = s.app_message(row.id).await.unwrap().expect("the row");
    assert_eq!(edited.text, "after");
    assert!(
        edited.lines.is_empty(),
        "a text edit makes the text the truth"
    );
    assert_eq!(edited.buttons, buttons);
    assert!(edited.seq > row.seq, "the edit takes a new seq");
    assert_eq!(edited.at, ts(T0), "the write time stays");
    assert_eq!(edited.updated_at, ts(T1));

    // `text: None` keeps the text and the lines, and spends the buttons.
    s.edit_app_message(row.id, None, &[], ts(T2)).await.unwrap();
    let edited = s.app_message(row.id).await.unwrap().expect("the row");
    assert_eq!(edited.text, "after");
    assert!(edited.lines.is_empty());
    assert!(
        edited.buttons.is_empty(),
        "an empty list spends the buttons"
    );
    assert!(edited.seq > row.seq);
}

/// An edit with no new text keeps what the row already says, lines and all.
pub async fn an_empty_edit_text_keeps_the_text(s: &impl FullStore) {
    let mut input = message(CHANNEL, "kept as it is");
    input.lines = vec![AnswerLine {
        kind: LineKind::Estimate,
        text: "usually around 15 €".to_string(),
    }];
    let row = s.add_app_message(input.clone(), ts(T0)).await.unwrap();
    s.edit_app_message(row.id, None, &[], ts(T1)).await.unwrap();
    let edited = s.app_message(row.id).await.unwrap().expect("the row");
    assert_eq!(edited.text, "kept as it is");
    assert_eq!(
        edited.lines, input.lines,
        "a `text: None` edit keeps the lines"
    );
    assert!(edited.seq > row.seq, "the edit still takes a new seq");
    assert_eq!(edited.updated_at, ts(T1));
}

/// A reaction is added once and removed; taking off one that is not there is no error. Every
/// reaction change takes a new `seq` and comes back in `app_messages_after`, so a poller that
/// remembers the highest `seq` it saw never misses one.
pub async fn reactions_add_once_and_remove(s: &impl FullStore) {
    let row = s
        .add_app_message(message(CHANNEL, "react to me"), ts(T0))
        .await
        .unwrap();
    s.set_app_reaction(row.id, "✅", true, ts(T1))
        .await
        .unwrap();
    s.set_app_reaction(row.id, "✅", true, ts(T1))
        .await
        .unwrap();
    let reacted = s.app_message(row.id).await.unwrap().expect("the row");
    assert_eq!(reacted.reactions, vec!["✅".to_string()]);
    assert!(reacted.seq > row.seq, "the reaction takes a new seq");
    assert_eq!(reacted.updated_at, ts(T1));
    assert_eq!(
        ids(&s.app_messages_after(CHANNEL, row.seq, 500).await.unwrap()),
        vec![row.id],
        "the poller sees the reaction"
    );

    let added = reacted.seq;
    s.set_app_reaction(row.id, "✅", false, ts(T2))
        .await
        .unwrap();
    let removed = s.app_message(row.id).await.unwrap().expect("the row");
    assert!(removed.reactions.is_empty());
    assert!(removed.seq > added, "taking one off takes a new seq too");
    assert_eq!(removed.updated_at, ts(T2));
    assert_eq!(
        ids(&s.app_messages_after(CHANNEL, added, 500).await.unwrap()),
        vec![row.id]
    );

    // Taking off one that is not there is no error.
    s.set_app_reaction(row.id, "❌", false, ts(T3))
        .await
        .unwrap();
    let last = s.app_message(row.id).await.unwrap().expect("the row");
    assert!(last.reactions.is_empty());
}

/// `after` gives the rows changed or added since `after_seq`, oldest first: an edit of an old
/// row brings it back.
pub async fn after_returns_new_and_changed_rows_oldest_first(s: &impl FullStore) {
    let a = s
        .add_app_message(message(CHANNEL, "a"), ts(T0))
        .await
        .unwrap();
    let b = s
        .add_app_message(message(CHANNEL, "b"), ts(T0))
        .await
        .unwrap();
    s.edit_app_message(a.id, Some("a edited"), &[], ts(T1))
        .await
        .unwrap();
    let all = s.app_messages_after(CHANNEL, 0, 500).await.unwrap();
    let ids: Vec<i64> = all.iter().map(|m| m.id).collect();
    assert_eq!(
        ids,
        vec![b.id, a.id],
        "oldest seq first: the edit gave `a` the newest seq"
    );
    let changed = s.app_messages_after(CHANNEL, b.seq, 500).await.unwrap();
    let ids: Vec<i64> = changed.iter().map(|m| m.id).collect();
    assert_eq!(ids, vec![a.id], "only the edited row is back");
    assert_eq!(changed[0].text, "a edited");
}

/// `recent` is the newest `limit` rows in conversation order.
pub async fn recent_is_the_newest_n_in_conversation_order(s: &impl FullStore) {
    let mut ids = Vec::new();
    for text in ["one", "two", "three", "four"] {
        let row = s
            .add_app_message(message(CHANNEL, text), ts(T0))
            .await
            .unwrap();
        ids.push(row.id);
    }
    let recent = s.app_messages_recent(CHANNEL, 2).await.unwrap();
    let got: Vec<i64> = recent.iter().map(|m| m.id).collect();
    assert_eq!(got, ids[2..], "the last two, oldest first");
    let all = s.app_messages_recent(CHANNEL, 500).await.unwrap();
    let got: Vec<i64> = all.iter().map(|m| m.id).collect();
    assert_eq!(got, ids);
}

/// `before` is the channel's newest `limit` rows below `before_id` — the row with
/// that id is not among them — in conversation order (id ascending); another
/// channel's rows never join.
pub async fn before_is_exclusive_and_takes_the_newest(s: &impl FullStore) {
    let mut expected = Vec::new();
    for text in ["one", "two", "three", "four", "five"] {
        let row = s
            .add_app_message(message(CHANNEL, text), ts(T0))
            .await
            .unwrap();
        expected.push(row.id);
    }
    let there = s
        .add_app_message(message("app:s2", "there"), ts(T0))
        .await
        .unwrap();

    // The newest two below `expected[3]`, oldest first, and that row itself is out.
    let rows = s
        .app_messages_before(CHANNEL, expected[3], 2)
        .await
        .unwrap();
    assert_eq!(ids(&rows), vec![expected[1], expected[2]]);
    assert!(
        rows.iter().all(|row| row.id < expected[3]),
        "before is exclusive: the row with that id is not returned"
    );
    // A big limit takes every older row, still ascending.
    let all = s
        .app_messages_before(CHANNEL, expected[4], 500)
        .await
        .unwrap();
    assert_eq!(ids(&all), expected[0..4]);
    // A limit of 0 means one row, not none — the clamp every read shares.
    let one = s
        .app_messages_before(CHANNEL, expected[3], 0)
        .await
        .unwrap();
    assert_eq!(ids(&one), vec![expected[2]], "a limit of 0 means one row");
    // Below the channel's first row: nothing.
    assert!(
        s.app_messages_before(CHANNEL, expected[0], 10)
            .await
            .unwrap()
            .is_empty()
    );
    // Another channel's rows only.
    let other = s
        .app_messages_before("app:s2", there.id + 1, 10)
        .await
        .unwrap();
    assert_eq!(ids(&other), vec![there.id]);
}

/// One key files once: the same key in one channel gives the row it
/// filed back and says it was known; another key files another row; no key works
/// as [`add_app_message`](letopis_core::ports::AppOutbox::add_app_message) does.
pub async fn the_same_key_gives_the_same_row(s: &impl FullStore) {
    let (first, known) = s
        .add_app_message_keyed(message(CHANNEL, "once"), Some("k1"), ts(T0))
        .await
        .unwrap();
    assert!(!known, "the first send files the row");
    let (second, known) = s
        .add_app_message_keyed(message(CHANNEL, "once"), Some("k1"), ts(T1))
        .await
        .unwrap();
    assert!(known, "the second send knows the key");
    assert_eq!(second.id, first.id, "the same row comes back");
    assert_eq!(second.text, "once", "the filed words stay");
    let (other, known) = s
        .add_app_message_keyed(message(CHANNEL, "twice"), Some("k2"), ts(T1))
        .await
        .unwrap();
    assert!(!known, "another key is another row");
    assert_ne!(other.id, first.id);
    let (plain, known) = s
        .add_app_message_keyed(message(CHANNEL, "plain"), None, ts(T1))
        .await
        .unwrap();
    assert!(!known);
    let (again, known) = s
        .add_app_message_keyed(message(CHANNEL, "plain"), None, ts(T2))
        .await
        .unwrap();
    assert!(!known, "no key files every time, as today");
    assert_ne!(again.id, plain.id);
}

/// The key belongs to its channel: the same key in another channel is
/// another row, and each channel's key is known only there.
pub async fn the_same_key_in_another_channel_is_another_row(s: &impl FullStore) {
    let (here, known) = s
        .add_app_message_keyed(message(CHANNEL, "same words"), Some("k"), ts(T0))
        .await
        .unwrap();
    assert!(!known);
    let (there, known) = s
        .add_app_message_keyed(message("app:s2", "same words"), Some("k"), ts(T0))
        .await
        .unwrap();
    assert!(!known, "the other channel files its own row");
    assert_ne!(here.id, there.id);
    let (again, known) = s
        .add_app_message_keyed(message(CHANNEL, "same words"), Some("k"), ts(T1))
        .await
        .unwrap();
    assert!(known);
    assert_eq!(again.id, here.id, "the key is known in its own channel");
}

/// Nothing is lost between filing and handling: a row filed with a key
/// reads unhandled until it is marked, and a resend gives the same row back — the
/// caller runs the handler again on an unhandled row and not on a handled one.
pub async fn a_row_that_was_never_handled_is_handled_on_resend(s: &impl FullStore) {
    let (row, known) = s
        .add_app_message_keyed(message(CHANNEL, "the words"), Some("k"), ts(T0))
        .await
        .unwrap();
    assert!(!known);
    assert_eq!(row.handled_at, None, "a filed row is not handled yet");
    let (resend, known) = s
        .add_app_message_keyed(message(CHANNEL, "the words"), Some("k"), ts(T1))
        .await
        .unwrap();
    assert!(known);
    assert_eq!(resend.id, row.id, "the resend is the filed row again");
    assert_eq!(resend.handled_at, None, "still never handled");
    s.mark_app_message_handled(row.id, ts(T2)).await.unwrap();
    let (handled, known) = s
        .add_app_message_keyed(message(CHANNEL, "the words"), Some("k"), ts(T2))
        .await
        .unwrap();
    assert!(known);
    assert_eq!(handled.id, row.id);
    assert_eq!(
        handled.handled_at,
        Some(ts(T2)),
        "marked once the handler ran"
    );
    assert!(matches!(
        s.mark_app_message_handled(999_999, ts(T3)).await,
        Err(StoreError::NotFound(_))
    ));
}

/// One conversation does not see another's rows.
pub async fn channels_are_separate(s: &impl FullStore) {
    let here = s
        .add_app_message(message(CHANNEL, "here"), ts(T0))
        .await
        .unwrap();
    let there = s
        .add_app_message(message("app:s2", "there"), ts(T0))
        .await
        .unwrap();
    assert_ne!(here.id, there.id);
    let rows = s.app_messages_after(CHANNEL, 0, 500).await.unwrap();
    let got: Vec<i64> = rows.iter().map(|m| m.id).collect();
    assert_eq!(got, vec![here.id]);
    let rows = s.app_messages_recent("app:s2", 500).await.unwrap();
    let got: Vec<i64> = rows.iter().map(|m| m.id).collect();
    assert_eq!(got, vec![there.id]);
    assert_eq!(s.app_max_seq("app:s2").await.unwrap(), there.seq);
}

/// An empty channel has no highest seq.
pub async fn max_seq_is_zero_when_empty(s: &impl FullStore) {
    assert_eq!(s.app_max_seq(CHANNEL).await.unwrap(), 0);
    assert!(
        s.app_messages_after(CHANNEL, 0, 500)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(s.app_messages_recent(CHANNEL, 10).await.unwrap().is_empty());
}

/// An unknown id reads as `None`, and edits and reactions on it are not found. A write that
/// finds no row spends no `seq`, so the next message still gets a greater one.
pub async fn unknown_ids_are_not_found(s: &impl FullStore) {
    assert!(s.app_message(999_999).await.unwrap().is_none());
    let before = s.app_max_seq(CHANNEL).await.unwrap();
    assert!(matches!(
        s.edit_app_message(999_999, Some("no"), &[], ts(T0)).await,
        Err(StoreError::NotFound(_))
    ));
    assert!(matches!(
        s.set_app_reaction(999_999, "✅", true, ts(T0)).await,
        Err(StoreError::NotFound(_))
    ));
    assert_eq!(
        s.app_max_seq(CHANNEL).await.unwrap(),
        before,
        "a failed write spends no seq"
    );
    let next = s
        .add_app_message(message(CHANNEL, "the next one"), ts(T1))
        .await
        .unwrap();
    assert!(next.seq > before, "the next message gets a greater seq");
    assert_eq!(
        next.seq,
        before + 1,
        "and it is the one right after: the failed write spent no seq"
    );
}

/// Only `app:<local>` is a chat channel: 1-40 characters of `A-Za-z0-9_-`.
pub async fn a_bad_channel_is_invalid(s: &impl FullStore) {
    for channel in [
        "discord:1",
        "app:",
        "app:a b",
        &"a".repeat(41),
        "api:hermes:s1",
    ] {
        let error = s
            .add_app_message(message(channel, "no"), ts(T0))
            .await
            .expect_err("not an app channel");
        assert!(
            matches!(error, StoreError::Invalid(_)),
            "{channel} is refused as invalid, got {error:?}"
        );
    }
}

/// A limit of 0 means one row, not none; a big one is capped at 500 rows.
pub async fn limits_are_clamped(s: &impl FullStore) {
    let row = s
        .add_app_message(message(CHANNEL, "one row at least"), ts(T0))
        .await
        .unwrap();
    let rows = s.app_messages_after(CHANNEL, 0, 0).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, row.id);
    let rows = s.app_messages_recent(CHANNEL, 0).await.unwrap();
    assert_eq!(rows.len(), 1);

    for i in 0..500 {
        s.add_app_message(message(CHANNEL, &format!("row {i}")), ts(T0))
            .await
            .unwrap();
    }
    let rows = s.app_messages_recent(CHANNEL, 1000).await.unwrap();
    assert_eq!(rows.len(), 500, "the read is capped at 500 rows");
    let rows = s.app_messages_after(CHANNEL, 0, 1000).await.unwrap();
    assert_eq!(rows.len(), 500, "so is the change poll");
}

/// Buttons, answer lines and image hashes survive the round trip.
pub async fn buttons_lines_and_images_round_trip(s: &impl FullStore) {
    let mut message = message(CHANNEL, "pick one");
    message.buttons = vec![proposal_button("Accept"), proposal_button("Not now")];
    message.lines = vec![
        AnswerLine {
            kind: LineKind::Stored,
            text: "the bike is in the garage".to_string(),
        },
        AnswerLine {
            kind: LineKind::Estimate,
            text: "usually around 15 €".to_string(),
        },
        AnswerLine {
            kind: LineKind::Idea,
            text: "a soldering kit".to_string(),
        },
    ];
    message.images = vec!["ab".repeat(32), "cd".repeat(32)];
    let added = s.add_app_message(message.clone(), ts(T0)).await.unwrap();
    let got = s.app_message(added.id).await.unwrap().expect("the row");
    assert_eq!(got.buttons, message.buttons);
    assert_eq!(got.lines, message.lines);
    assert_eq!(got.images, message.images);
}
