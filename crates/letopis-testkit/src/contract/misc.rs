//! Contract: preferences, vocabulary, turns and the small kv state.

use super::FullStore;
use crate::fixtures::{text_capture, ts};
use letopis_core::ids::TurnId;
use letopis_core::item::Sensitivity;
use letopis_core::prefs::VocabularyEntry;
use letopis_core::turn::{Speaker, Turn};

/// Preferences are listed oldest first; deactivated ones disappear.
pub async fn preferences(s: &impl FullStore) {
    let a = s
        .add_preference(
            "Trips are intentions in Trips",
            None,
            ts("2026-12-08T10:00:00Z"),
        )
        .await
        .unwrap();
    let b = s
        .add_preference(
            "Car stuff goes under The car",
            None,
            ts("2026-12-08T11:00:00Z"),
        )
        .await
        .unwrap();
    let texts: Vec<_> = s
        .active_preferences()
        .await
        .unwrap()
        .into_iter()
        .map(|p| p.text)
        .collect();
    assert_eq!(texts, [a.text.clone(), b.text.clone()]);
    s.deactivate_preference(a.id).await.unwrap();
    let active = s.active_preferences().await.unwrap();
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].id, b.id);
    assert!(active[0].active);
}

/// Adding the same misheard word again (any case) replaces its right form.
pub async fn vocabulary_replaces_same_heard(s: &impl FullStore) {
    let e = |h: &str, r: &str| VocabularyEntry {
        heard: h.into(),
        right: r.into(),
    };
    s.add_vocabulary(&e("Kubernetis", "Kubernetes"), ts("2026-12-08T10:00:00Z"))
        .await
        .unwrap();
    s.add_vocabulary(&e("QN4", "Qwen4"), ts("2026-12-08T10:01:00Z"))
        .await
        .unwrap();
    s.add_vocabulary(&e("qn4", "Qwen 4"), ts("2026-12-08T10:02:00Z"))
        .await
        .unwrap();
    let all = s.vocabulary().await.unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!(all[1].right, "Qwen 4");
}

/// The window is per channel, from `since`, oldest first, keeping the newest `limit`.
pub async fn turns_window(s: &impl FullStore) {
    for (i, at) in ["09:00", "10:00", "11:00", "12:00"].into_iter().enumerate() {
        let turn = Turn {
            id: TurnId::new(),
            channel: "dm".into(),
            speaker: if i % 2 == 0 {
                Speaker::User
            } else {
                Speaker::Bayun
            },
            text: format!("t{i}"),
            capture: None,
            sensitivity: Default::default(),
            at: ts(&format!("2026-12-08T{at}:00Z")),
        };
        s.add_turn(&turn).await.unwrap();
    }
    let other = Turn {
        id: TurnId::new(),
        channel: "other".into(),
        speaker: Speaker::User,
        text: "elsewhere".into(),
        capture: None,
        sensitivity: Default::default(),
        at: ts("2026-12-08T11:30:00Z"),
    };
    s.add_turn(&other).await.unwrap();
    let w = s
        .recent_turns("dm", ts("2026-12-08T09:30:00Z"), 2)
        .await
        .unwrap();
    let texts: Vec<_> = w.iter().map(|t| t.text.as_str()).collect();
    assert_eq!(texts, ["t2", "t3"]);
}

/// `recent_turns_excluding` reads every channel but the `api:`-prefixed and the exactly named
/// ones, oldest first, the newest `limit` of them.
pub async fn recent_turns_excluding_skips_prefixes_and_exact_names(s: &impl FullStore) {
    for (i, channel) in [
        "discord:1",
        "api:hermes:one",
        "eval",
        "cli",
        "telegram:2",
        "evaluation",
    ]
    .into_iter()
    .enumerate()
    {
        let turn = Turn {
            id: TurnId::new(),
            channel: channel.into(),
            speaker: Speaker::User,
            text: channel.into(),
            capture: None,
            sensitivity: Default::default(),
            at: ts(&format!("2026-12-08T0{}:00:00Z", i + 1)),
        };
        s.add_turn(&turn).await.unwrap();
    }
    let since = ts("2026-12-08T00:00:00Z");
    let got = s
        .recent_turns_excluding(&["api:"], &["eval", "cli"], since, 10)
        .await
        .unwrap();
    let texts: Vec<_> = got.iter().map(|t| t.text.as_str()).collect();
    assert_eq!(texts, ["discord:1", "telegram:2", "evaluation"]);
    let newest = s
        .recent_turns_excluding(&["api:"], &["eval", "cli"], since, 2)
        .await
        .unwrap();
    let texts: Vec<_> = newest.iter().map(|t| t.text.as_str()).collect();
    assert_eq!(texts, ["telegram:2", "evaluation"]);
}

/// An assistant app's reply is a turn of its own speaker (migration 0024 widens the check).
pub async fn an_assistant_turn_is_stored_and_read_back(s: &impl FullStore) {
    let turn = Turn {
        id: TurnId::new(),
        channel: "api:hermes:one".into(),
        speaker: Speaker::Assistant,
        text: "Which GPU?".into(),
        capture: None,
        sensitivity: Default::default(),
        at: ts("2026-12-08T09:00:00Z"),
    };
    s.add_turn(&turn).await.unwrap();
    let w = s
        .recent_turns("api:hermes:one", ts("2026-12-08T08:00:00Z"), 5)
        .await
        .unwrap();
    assert_eq!(w, vec![turn]);
}

/// `add_turn_once` stores a turn the first time and answers `false` the second, leaving one row.
pub async fn add_turn_once_keeps_one_row(s: &impl FullStore) {
    let turn = Turn {
        id: TurnId::derived("hermes", "one", "k1"),
        channel: "api:hermes:one".into(),
        speaker: Speaker::User,
        text: "remember that".into(),
        capture: None,
        sensitivity: Default::default(),
        at: ts("2026-12-08T09:00:00Z"),
    };
    assert!(s.add_turn_once(&turn).await.unwrap());
    let again = Turn {
        text: "changed".into(),
        ..turn.clone()
    };
    assert!(!s.add_turn_once(&again).await.unwrap());
    let w = s
        .recent_turns("api:hermes:one", ts("2026-12-08T08:00:00Z"), 5)
        .await
        .unwrap();
    assert_eq!(w, vec![turn]);
}

fn turn_on(capture: Option<letopis_core::CaptureId>, text: &str, s: Sensitivity) -> Turn {
    Turn {
        id: TurnId::new(),
        channel: "dm".into(),
        speaker: Speaker::User,
        text: text.into(),
        capture,
        sensitivity: s,
        at: ts("2026-12-08T09:00:00Z"),
    }
}

async fn turn_sensitivities(s: &impl FullStore) -> Vec<(String, Sensitivity)> {
    let turns = s
        .recent_turns("dm", ts("2026-12-08T08:00:00Z"), 20)
        .await
        .unwrap();
    let mut out: Vec<_> = turns.into_iter().map(|t| (t.text, t.sensitivity)).collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// A turn stored `Sensitive` reads back `Sensitive`; `Normal` stays `Normal`.
pub async fn a_turn_keeps_its_sensitivity(s: &impl FullStore) {
    let hot = turn_on(None, "hot", Sensitivity::Sensitive);
    let cool = turn_on(None, "cool", Sensitivity::Normal);
    s.add_turn(&hot).await.unwrap();
    assert!(s.add_turn_once(&cool).await.unwrap());
    let got = s
        .recent_turns("dm", ts("2026-12-08T08:00:00Z"), 5)
        .await
        .unwrap();
    assert!(got.contains(&hot) && got.contains(&cool));
    let before = s
        .turns_before("dm", ts("2026-12-08T10:00:00Z"), 5)
        .await
        .unwrap();
    assert!(
        before
            .iter()
            .any(|t| t.sensitivity == Sensitivity::Sensitive)
    );
}

/// Raising by capture touches only that capture's `Normal` turns, and never lowers.
pub async fn raising_turns_by_capture_is_scoped_and_raise_only(s: &impl FullStore) {
    let mut ids = Vec::new();
    for text in ["one", "two"] {
        let saved = s
            .save_capture(
                text_capture(text, ts("2026-12-08T09:00:00Z")),
                ts("2026-12-08T09:00:01Z"),
            )
            .await
            .unwrap();
        ids.push(saved.id);
    }
    let (one, two) = (ids[0], ids[1]);
    s.add_turn(&turn_on(Some(one), "a-one", Sensitivity::Normal))
        .await
        .unwrap();
    s.add_turn(&turn_on(Some(one), "b-one-hot", Sensitivity::Sensitive))
        .await
        .unwrap();
    s.add_turn(&turn_on(Some(two), "c-two", Sensitivity::Normal))
        .await
        .unwrap();
    s.add_turn(&turn_on(None, "d-none", Sensitivity::Normal))
        .await
        .unwrap();
    assert_eq!(s.raise_turn_sensitivity(one).await.unwrap(), 1);
    assert_eq!(s.raise_turn_sensitivity(one).await.unwrap(), 0);
    assert_eq!(
        turn_sensitivities(s).await,
        vec![
            ("a-one".to_string(), Sensitivity::Sensitive),
            ("b-one-hot".to_string(), Sensitivity::Sensitive),
            ("c-two".to_string(), Sensitivity::Normal),
            ("d-none".to_string(), Sensitivity::Normal),
        ]
    );
}

/// Raising by id touches only the listed `Normal` turns.
pub async fn raising_turns_by_id_is_scoped(s: &impl FullStore) {
    let a = turn_on(None, "a", Sensitivity::Normal);
    let b = turn_on(None, "b", Sensitivity::Normal);
    s.add_turn(&a).await.unwrap();
    s.add_turn(&b).await.unwrap();
    assert_eq!(s.raise_turns_sensitivity(&[a.id]).await.unwrap(), 1);
    assert_eq!(s.raise_turns_sensitivity(&[a.id]).await.unwrap(), 0);
    assert_eq!(s.raise_turns_sensitivity(&[]).await.unwrap(), 0);
    assert_eq!(
        turn_sensitivities(s).await,
        vec![
            ("a".to_string(), Sensitivity::Sensitive),
            ("b".to_string(), Sensitivity::Normal),
        ]
    );
}

/// Raising a capture lifts a `Normal` one once, leaves others alone, and reports unknown ids as
/// unchanged.
pub async fn raising_a_capture_is_raise_only(s: &impl FullStore) {
    let mut hot = text_capture("hot", ts("2026-12-08T09:00:00Z"));
    hot.sensitivity = Sensitivity::Sensitive;
    let hot = s
        .save_capture(hot, ts("2026-12-08T09:00:01Z"))
        .await
        .unwrap();
    let cool = s
        .save_capture(
            text_capture("cool", ts("2026-12-08T09:01:00Z")),
            ts("2026-12-08T09:01:01Z"),
        )
        .await
        .unwrap();
    let other = s
        .save_capture(
            text_capture("other", ts("2026-12-08T09:02:00Z")),
            ts("2026-12-08T09:02:01Z"),
        )
        .await
        .unwrap();
    assert!(s.raise_capture_sensitivity(cool.id).await.unwrap());
    assert!(!s.raise_capture_sensitivity(cool.id).await.unwrap());
    assert!(!s.raise_capture_sensitivity(hot.id).await.unwrap());
    assert!(
        !s.raise_capture_sensitivity(letopis_core::CaptureId::new())
            .await
            .unwrap()
    );
    let level = |c: Option<letopis_core::capture::Capture>| c.unwrap().input.sensitivity;
    assert_eq!(
        level(s.capture(cool.id).await.unwrap()),
        Sensitivity::Sensitive
    );
    assert_eq!(
        level(s.capture(hot.id).await.unwrap()),
        Sensitivity::Sensitive
    );
    assert_eq!(
        level(s.capture(other.id).await.unwrap()),
        Sensitivity::Normal
    );
}

/// `turns_after` gives the oldest `limit` turns strictly after `after`, oldest
/// first, plus every further turn with the same `at` as the last of them; turns
/// sharing an `at` come in the order of their ids, whatever order they were
/// saved in. A `limit` past the end gives every turn after the mark. `limit` 0
/// gives nothing.
pub async fn turns_after_returns_the_oldest_and_keeps_ties_together(s: &impl FullStore) {
    let turn = |id: TurnId, channel: &str, at: &str, text: &str| Turn {
        id,
        channel: channel.into(),
        speaker: Speaker::User,
        text: text.into(),
        capture: None,
        sensitivity: Default::default(),
        at: ts(at),
    };
    // Before the mark, and a turn exactly at it: never come back.
    s.add_turn(&turn(TurnId::new(), "dm", "2026-12-08T09:00:00Z", "before"))
        .await
        .unwrap();
    s.add_turn(&turn(
        TurnId::new(),
        "dm",
        "2026-12-08T09:30:00Z",
        "at-mark",
    ))
    .await
    .unwrap();
    // The tie at 10:00: two turns share one `at`, saved the other way round —
    // the larger id first — so the order can only come from the ids.
    let ids = [
        TurnId::derived("dm", "tie", "a"),
        TurnId::derived("dm", "tie", "b"),
    ];
    let (smaller, larger) = if ids[0] < ids[1] {
        (ids[0], ids[1])
    } else {
        (ids[1], ids[0])
    };
    s.add_turn(&turn(larger, "dm", "2026-12-08T10:00:00Z", "tied-larger"))
        .await
        .unwrap();
    s.add_turn(&turn(smaller, "dm", "2026-12-08T10:00:00Z", "tied-smaller"))
        .await
        .unwrap();
    let later = turn(TurnId::new(), "dm", "2026-12-08T11:00:00Z", "later");
    s.add_turn(&later).await.unwrap();
    s.add_turn(&turn(
        TurnId::new(),
        "other",
        "2026-12-08T10:30:00Z",
        "elsewhere",
    ))
    .await
    .unwrap();
    // A second tie at 12:00, saved the natural way round — the smaller id first.
    // With the first tie saved the other way round, a store that loses the `, id`
    // order fails on one of the two ties, whichever way it falls back.
    let ids2 = [
        TurnId::derived("dm", "tie2", "a"),
        TurnId::derived("dm", "tie2", "b"),
    ];
    let (smaller2, larger2) = if ids2[0] < ids2[1] {
        (ids2[0], ids2[1])
    } else {
        (ids2[1], ids2[0])
    };
    s.add_turn(&turn(
        smaller2,
        "dm",
        "2026-12-08T12:00:00Z",
        "tied2-smaller",
    ))
    .await
    .unwrap();
    s.add_turn(&turn(larger2, "dm", "2026-12-08T12:00:00Z", "tied2-larger"))
        .await
        .unwrap();

    assert!(
        s.turns_after("dm", ts("2026-12-08T09:30:00Z"), 0)
            .await
            .unwrap()
            .is_empty(),
        "limit 0 gives nothing"
    );
    // The oldest one is the first of the tie; the tie is kept whole, in the
    // order of the ids.
    let one = s
        .turns_after("dm", ts("2026-12-08T09:30:00Z"), 1)
        .await
        .unwrap();
    assert_eq!(one.len(), 2, "the cut keeps the tie at 10:00 whole");
    let got: Vec<TurnId> = one.iter().map(|t| t.id).collect();
    assert_eq!(got, vec![smaller, larger], "tied turns come in id order");
    // A cut at the tie's end keeps exactly the tie.
    let two = s
        .turns_after("dm", ts("2026-12-08T09:30:00Z"), 2)
        .await
        .unwrap();
    let got: Vec<TurnId> = two.iter().map(|t| t.id).collect();
    assert_eq!(got, vec![smaller, larger], "the cut stops before `later`");
    // Oldest first: the tie, then the 11:00 turn — a newest-first store would
    // put `later` at the front.
    let three = s
        .turns_after("dm", ts("2026-12-08T09:30:00Z"), 3)
        .await
        .unwrap();
    let got: Vec<TurnId> = three.iter().map(|t| t.id).collect();
    assert_eq!(got.len(), 3, "the strict `after` keeps `at-mark` out");
    assert_eq!(got[2], later.id, "the oldest come first");
    // A limit past the end gives every turn after the mark — the `'infinity'`
    // bound carries the tail: on Postgres a NULL bound drops everything.
    let ten = s
        .turns_after("dm", ts("2026-12-08T09:30:00Z"), 10)
        .await
        .unwrap();
    let got: Vec<TurnId> = ten.iter().map(|t| t.id).collect();
    assert_eq!(
        got,
        vec![smaller, larger, later.id, smaller2, larger2],
        "a limit past the end gives all five"
    );
}

/// The batched kv read: the keys that exist come back with their values, in any
/// order, each existing key **once** even when asked twice; a key with no value is
/// left out, an empty ask gives nothing.
pub async fn kv_get_many_returns_the_keys_that_exist(s: &impl FullStore) {
    assert!(
        s.kv_get_many(&[]).await.unwrap().is_empty(),
        "an empty ask gives nothing"
    );
    s.kv_set("m6b3:alpha", &serde_json::json!({"v": "alpha"}))
        .await
        .unwrap();
    s.kv_set("m6b3:beta", &serde_json::json!(["beta"]))
        .await
        .unwrap();
    let keys: Vec<String> = vec![
        "m6b3:alpha".to_string(),
        "m6b3:missing".to_string(),
        "m6b3:beta".to_string(),
        "m6b3:alpha".to_string(),
    ];
    let mut got = s.kv_get_many(&keys).await.unwrap();
    got.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        got.len(),
        2,
        "each existing key once, even asked twice: {got:?}"
    );
    assert_eq!(
        got[0],
        ("m6b3:alpha".to_string(), serde_json::json!({"v": "alpha"}))
    );
    assert_eq!(
        got[1],
        ("m6b3:beta".to_string(), serde_json::json!(["beta"]))
    );
}
