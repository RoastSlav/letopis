//! filing an assistant session's owner messages in batches, with fake models.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::Testbed;
use jiff::{SignedDuration, Timestamp};
use letopis_core::capture::{Capture, CaptureSource};
use letopis_core::error::StoreError;
use letopis_core::ids::TurnId;
use letopis_core::job::{Job, JobKind, NewJob};
use letopis_core::ports::{CaptureRepo, Clock, JobQueue, KvStore, TurnRepo};
use letopis_core::turn::{Speaker, Turn};
use letopis_engine::api_session::FileSession;
use letopis_engine::worker::{JobFailure, JobHandler};
use letopis_testkit::{Hook, HookedStore};

const CHANNEL: &str = "api:hermes:s1";
const IDLE: SignedDuration = SignedDuration::from_mins(15);

fn minutes(n: i64) -> SignedDuration {
    SignedDuration::from_mins(n)
}

/// Stores a turn `ago` before the testbed's now.
async fn say(tb: &Testbed, speaker: Speaker, text: &str, ago: SignedDuration) {
    let at = tb.clock.now().checked_sub(ago).unwrap();
    let turn = Turn {
        id: TurnId::derived("hermes", "s1", &format!("{text}{at}")),
        channel: CHANNEL.to_string(),
        speaker,
        text: text.to_string(),
        capture: None,
        sensitivity: Default::default(),
        at,
    };
    tb.store.add_turn(&turn).await.unwrap();
}

/// A claimed-style `file_session` job; `ending` makes it the `session-end:` kind.
fn job(ending: bool) -> Job {
    let prefix = if ending { "session-end:" } else { "session:" };
    Job {
        id: letopis_core::ids::JobId::new(),
        kind: JobKind::file_session(),
        payload: serde_json::json!({ "channel": CHANNEL }),
        attempt: 1,
        max_attempts: 5,
        unique_key: Some(format!("{prefix}{CHANNEL}")),
    }
}

/// The captures the runs queued for processing, oldest first.
async fn filed(tb: &Testbed) -> Vec<Capture> {
    let mut out = Vec::new();
    let far = tb.clock.now().checked_add(minutes(600)).unwrap();
    while let Some(queued) = tb
        .store
        .claim(&[JobKind::process_capture()], far, minutes(10))
        .await
        .unwrap()
    {
        let id = queued.payload["capture"].as_str().unwrap().parse().unwrap();
        out.push(tb.store.capture(id).await.unwrap().unwrap());
    }
    out
}

fn handler(tb: &Testbed) -> FileSession {
    FileSession::new(tb.deps(), IDLE)
}

/// A quiet session's two owner turns become one `Api` capture on the session channel, in
/// order, without the assistant's line; the watermark moves and a second run files nothing.
#[tokio::test]
async fn a_quiet_session_is_filed_once() {
    let tb = Testbed::new();
    say(&tb, Speaker::User, "I switched to oat milk", minutes(40)).await;
    say(
        &tb,
        Speaker::Assistant,
        "Noted, oat milk it is",
        minutes(39),
    )
    .await;
    say(&tb, Speaker::User, "and I run on Sundays", minutes(30)).await;
    let h = handler(&tb);
    h.run(&job(false)).await.unwrap();
    let captures = filed(&tb).await;
    assert_eq!(captures.len(), 1);
    let capture = &captures[0].input;
    assert_eq!(capture.source, CaptureSource::Api);
    assert_eq!(capture.channel.as_deref(), Some(CHANNEL));
    assert_eq!(
        capture.raw_text,
        "I switched to oat milk\n\nand I run on Sundays"
    );
    let mark = tb
        .store
        .kv_get("api:session:api:hermes:s1")
        .await
        .unwrap()
        .unwrap();
    let until: Timestamp = mark["filed_until"].as_str().unwrap().parse().unwrap();
    assert_eq!(until, tb.clock.now().checked_sub(minutes(30)).unwrap());

    h.run(&job(false)).await.unwrap();
    assert!(filed(&tb).await.is_empty(), "nothing new, nothing filed");
}

/// A session with a turn younger than the idle time waits until that turn is 15 minutes
/// old and files nothing; a `session-end` job files at once despite the fresh turn.
#[tokio::test]
async fn a_fresh_session_waits_unless_it_ended() {
    let tb = Testbed::new();
    say(&tb, Speaker::User, "remember the dentist", minutes(20)).await;
    say(&tb, Speaker::Assistant, "Will do", minutes(5)).await;
    let h = handler(&tb);
    let newest = tb.clock.now().checked_sub(minutes(5)).unwrap();
    assert_eq!(
        h.run(&job(false)).await,
        Err(JobFailure::Wait(newest.checked_add(IDLE).unwrap()))
    );
    assert!(filed(&tb).await.is_empty());

    h.run(&job(true)).await.unwrap();
    let captures = filed(&tb).await;
    assert_eq!(captures.len(), 1);
    assert_eq!(captures[0].input.raw_text, "remember the dentist");
}

/// Assistant-only new turns file nothing but move the watermark past them.
#[tokio::test]
async fn assistant_turns_alone_are_never_filed() {
    let tb = Testbed::new();
    say(&tb, Speaker::Assistant, "Good morning", minutes(60)).await;
    handler(&tb).run(&job(false)).await.unwrap();
    assert!(filed(&tb).await.is_empty());
    let mark = tb.store.kv_get("api:session:api:hermes:s1").await.unwrap();
    assert!(mark.is_some(), "the watermark moved");
}

/// Three 5000-character messages become two captures, none over 8000 characters, with every
/// message whole and in order.
#[tokio::test]
async fn long_batches_are_split_between_messages() {
    let tb = Testbed::new();
    for (i, ch) in ['a', 'b', 'c'].into_iter().enumerate() {
        let text = ch.to_string().repeat(5000);
        say(&tb, Speaker::User, &text, minutes(60 - i as i64)).await;
    }
    handler(&tb).run(&job(false)).await.unwrap();
    let captures = filed(&tb).await;
    assert!(captures.len() >= 2);
    let texts: Vec<_> = captures.iter().map(|c| c.input.raw_text.as_str()).collect();
    assert!(texts.iter().all(|t| t.chars().count() <= 8000));
    assert_eq!(
        texts.join("\n\n"),
        format!(
            "{}\n\n{}\n\n{}",
            "a".repeat(5000),
            "b".repeat(5000),
            "c".repeat(5000)
        )
    );
}

/// The queue keeps the idle job unique: the handler enqueued by the endpoint can wait and
/// come back (the reschedule keeps its attempt count).
#[tokio::test]
async fn a_waiting_job_is_rescheduled_by_the_worker() {
    let tb = Testbed::new();
    say(&tb, Speaker::User, "hello there", minutes(1)).await;
    let mut worker = letopis_engine::worker::Worker::new(tb.deps());
    worker.register(JobKind::file_session(), std::sync::Arc::new(handler(&tb)));
    tb.store
        .enqueue(NewJob {
            kind: JobKind::file_session(),
            payload: serde_json::json!({ "channel": CHANNEL }),
            run_at: tb.clock.now(),
            unique_key: Some(format!("session:{CHANNEL}")),
            max_attempts: 5,
        })
        .await
        .unwrap();
    worker.run_once().await.unwrap();
    assert!(filed(&tb).await.is_empty());
    tb.clock.advance(minutes(15));
    worker.run_once().await.unwrap();
    assert_eq!(filed(&tb).await.len(), 1);
}

/// A turn that lands while the handler runs (here: when the watermark is written) is not
/// lost: the handler waits for it, and the next run files it.
#[tokio::test]
async fn a_turn_landing_during_the_run_is_filed_next() {
    let tb = Testbed::new();
    say(&tb, Speaker::User, "first thing", minutes(40)).await;
    let late_at = tb.clock.now().checked_sub(minutes(1)).unwrap();
    // The turn lands with the first key-value write of the run, just before it.
    let pending = std::sync::Arc::new(std::sync::Mutex::new(Some(Turn {
        id: TurnId::derived("hermes", "s1", "late"),
        channel: CHANNEL.to_string(),
        speaker: Speaker::User,
        text: "second thing".to_string(),
        capture: None,
        sensitivity: Default::default(),
        at: late_at,
    })));
    let inner = tb.store.clone();
    let store = std::sync::Arc::new(HookedStore::new(tb.store.clone(), move |name| {
        if name == "kv_set"
            && let Some(turn) = pending.lock().unwrap().take()
        {
            let inner = inner.clone();
            return Hook::Run(Box::pin(async move {
                inner.add_turn(&turn).await.unwrap();
            }));
        }
        Hook::Pass
    }));
    let mut deps = tb.deps();
    deps.store = store;
    let h = FileSession::new(deps, IDLE);
    assert_eq!(
        h.run(&job(false)).await,
        Err(JobFailure::Wait(late_at.checked_add(IDLE).unwrap()))
    );
    assert_eq!(filed(&tb).await.len(), 1);
    tb.clock.advance(minutes(15));
    h.run(&job(false)).await.unwrap();
    let captures = filed(&tb).await;
    // (`filed` may hand out the first capture's job again: its lease ran out as the clock moved.)
    let texts: Vec<_> = captures.iter().map(|c| c.input.raw_text.as_str()).collect();
    assert_eq!(texts.iter().filter(|t| **t == "second thing").count(), 1);
    assert!(
        texts
            .iter()
            .all(|t| !t.contains("first") || !t.contains("second"))
    );
}

/// A session capture whose filing marks something sensitive raises the session's owner
/// turns it was joined from (and the capture); the assistant's line and a plain filing stay
/// `Normal`.
#[tokio::test]
async fn a_sensitive_session_filing_raises_the_session_turns() {
    use letopis_core::item::Sensitivity;
    use letopis_core::model::Role;
    use letopis_engine::quick_pass::QuickPass;
    let tb = Testbed::new();
    say(&tb, Speaker::User, "my blood pressure is high", minutes(40)).await;
    say(&tb, Speaker::Assistant, "Noted", minutes(39)).await;
    handler(&tb).run(&job(false)).await.unwrap();
    let captures = filed(&tb).await;
    assert_eq!(captures.len(), 1);
    tb.models.answer_json(
        Role::QuickPass,
        serde_json::json!({
            "intent": "capture", "question": null,
            "items": [{
                "kind": "note", "title": "Blood pressure is high", "details": null,
                "person": null, "project": null, "strength": null, "waiting_on": null,
                "due": null, "url": null, "price": null, "topics": [], "sensitive": true
            }],
            "people": [], "projects": [], "updates": [], "preferences": [], "word_fixes": []
        }),
    );
    QuickPass::new(tb.deps())
        .file(captures[0].id)
        .await
        .unwrap();
    let turns = tb
        .store
        .recent_turns(CHANNEL, Timestamp::UNIX_EPOCH, 10)
        .await
        .unwrap();
    let level = |speaker: Speaker| {
        turns
            .iter()
            .find(|t| t.speaker == speaker)
            .unwrap()
            .sensitivity
    };
    assert_eq!(level(Speaker::User), Sensitivity::Sensitive);
    assert_eq!(level(Speaker::Assistant), Sensitivity::Normal);
    let capture = tb.store.capture(captures[0].id).await.unwrap().unwrap();
    assert_eq!(capture.input.sensitivity, Sensitivity::Sensitive);
}

/// The note of which turns a session capture came from is stored (with the capture and
/// its job, in one write; the contract test `a_queued_capture_has_its_job_and_note`
/// covers the store side) and is deleted once the filing is done.
#[tokio::test]
async fn the_session_turns_note_exists_at_enqueue_and_goes_after_filing() {
    use letopis_core::model::Role;
    use letopis_engine::quick_pass::QuickPass;
    let tb = Testbed::new();
    say(&tb, Speaker::User, "I switched to oat milk", minutes(40)).await;
    FileSession::new(tb.deps(), IDLE)
        .run(&job(false))
        .await
        .unwrap();
    let captures = filed(&tb).await;
    let key = format!("api:session-turns:{}", captures[0].id);
    assert!(tb.store.kv_get(&key).await.unwrap().is_some());
    tb.models.answer_json(
        Role::QuickPass,
        serde_json::json!({
            "intent": "capture", "question": null, "items": [],
            "people": [], "projects": [], "updates": [], "preferences": [], "word_fixes": []
        }),
    );
    QuickPass::new(tb.deps())
        .file(captures[0].id)
        .await
        .unwrap();
    assert!(tb.store.kv_get(&key).await.unwrap().is_none());
}

/// A backlog of 1200 owner turns — more than the read cap of 500 — is filed
/// from the oldest: every turn in order across the captures, and the watermark
/// sits at the newest turn. The old read took only the newest 500 and skipped
/// the rest silently.
#[tokio::test]
async fn a_backlog_over_the_read_cap_is_filed_from_the_oldest() {
    let tb = Testbed::new();
    let mut expected = Vec::new();
    for i in 0..1200 {
        let text = format!("turn {i}");
        expected.push(text.clone());
        say(&tb, Speaker::User, &text, minutes(1240 - i as i64)).await;
    }
    handler(&tb).run(&job(false)).await.unwrap();
    let captures = filed(&tb).await;
    let texts: Vec<&str> = captures
        .iter()
        .map(|capture| capture.input.raw_text.as_str())
        .collect();
    assert_eq!(
        texts.join("\n\n"),
        expected.join("\n\n"),
        "every turn, in order"
    );
    let mark = tb
        .store
        .kv_get("api:session:api:hermes:s1")
        .await
        .unwrap()
        .unwrap();
    let until: Timestamp = mark["filed_until"].as_str().unwrap().parse().unwrap();
    assert_eq!(
        until,
        tb.clock.now().checked_sub(minutes(41)).unwrap(),
        "the watermark is the newest turn"
    );
}

/// A chunk that fails in the second page: the retry starts after the last chunk
/// taken — the first page's capture and the second page's first chunk stand,
/// the watermark sits at the last chunk's last turn, and the retry files the
/// rest: nothing filed twice, nothing lost.
#[tokio::test]
async fn a_chunk_failing_in_the_second_page_retries_after_the_last_taken() {
    let tb = Testbed::new();
    let mut expected = Vec::new();
    for i in 0..1200 {
        // Turn 999 is long enough to split the second page into two chunks:
        // the short turns 500..998 fill one, turn 999 the next.
        let text = if i == 999 {
            "L".repeat(7900)
        } else {
            format!("turn {i}")
        };
        expected.push(text.clone());
        say(&tb, Speaker::User, &text, minutes(1240 - i as i64)).await;
    }
    // The third `save_capture_queued` fails: the first page's chunk and the
    // second page's first chunk go in, the second chunk does not.
    let counter = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counting = counter.clone();
    let store = std::sync::Arc::new(HookedStore::new(tb.store.clone(), move |name| {
        if name == "save_capture_queued"
            && counting.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 2
        {
            return Hook::Fail(StoreError::Backend("store blip".into()));
        }
        Hook::Pass
    }));
    let mut deps = tb.deps();
    deps.store = store;
    let h = FileSession::new(deps, IDLE);

    let result = h.run(&job(false)).await;
    assert!(matches!(result, Err(JobFailure::Retry(_))), "{result:?}");

    // The first page and the second page's first chunk stand: two captures,
    // turns 0..998, and the watermark at the last chunk's last turn (turn 998,
    // 242 minutes ago) — the mark never went past it, and it moved after the
    // chunk, not only after the page.
    let taken = filed(&tb).await;
    assert_eq!(
        taken.len(),
        2,
        "the first page and the second page's first chunk"
    );
    let taken_texts: Vec<&str> = taken
        .iter()
        .map(|capture| capture.input.raw_text.as_str())
        .collect();
    assert_eq!(
        taken_texts.join("\n\n"),
        expected[..999].join("\n\n"),
        "the taken turns, in order"
    );
    let mark = tb
        .store
        .kv_get("api:session:api:hermes:s1")
        .await
        .unwrap()
        .unwrap();
    let until: Timestamp = mark["filed_until"].as_str().unwrap().parse().unwrap();
    assert_eq!(
        until,
        tb.clock.now().checked_sub(minutes(242)).unwrap(),
        "the retry starts after the last chunk taken"
    );

    // The retry files the rest: every turn once, in order.
    h.run(&job(false)).await.unwrap();
    let rest = filed(&tb).await;
    let mut all = taken;
    all.extend(rest);
    let texts: Vec<String> = all
        .iter()
        .map(|capture| capture.input.raw_text.clone())
        .collect();
    assert_eq!(
        texts.join("\n\n"),
        expected.join("\n\n"),
        "every turn once, in order"
    );
}

/// 500 assistant turns fill the first page; the user turns after them sit on
/// the next page: they are filed, and the mark is at the newest turn. An
/// assistant-only page moves the mark past it.
#[tokio::test]
async fn assistant_turns_fill_a_page_and_the_owner_turns_after_it_are_filed() {
    let tb = Testbed::new();
    for i in 0..500 {
        say(
            &tb,
            Speaker::Assistant,
            &format!("reply {i}"),
            minutes(560 - i as i64),
        )
        .await;
    }
    say(&tb, Speaker::User, "first owner line", minutes(40)).await;
    say(&tb, Speaker::User, "second owner line", minutes(30)).await;
    handler(&tb).run(&job(false)).await.unwrap();
    let captures = filed(&tb).await;
    assert_eq!(captures.len(), 1, "one capture of the owner turns");
    assert_eq!(
        captures[0].input.raw_text,
        "first owner line\n\nsecond owner line"
    );
    let mark = tb
        .store
        .kv_get("api:session:api:hermes:s1")
        .await
        .unwrap()
        .unwrap();
    let until: Timestamp = mark["filed_until"].as_str().unwrap().parse().unwrap();
    assert_eq!(
        until,
        tb.clock.now().checked_sub(minutes(30)).unwrap(),
        "the mark is at the newest turn"
    );
}

/// Two owner turns with one `at`, too long for one chunk: the chunk boundary
/// falls inside the tie, so the mark does not move past the first chunk — when
/// the second capture's save fails once, the retry files both texts (the first
/// chunk may be filed twice; twice is better than never).
#[tokio::test]
async fn a_tied_turn_split_across_chunks_survives_a_failed_second_chunk() {
    let tb = Testbed::new();
    let at = tb.clock.now().checked_sub(minutes(40)).unwrap();
    let first = "F".repeat(7900);
    let second = "S".repeat(7900);
    // Both turns share one `at`; the pair is over the chunk cap, so each turn
    // is a chunk of its own.
    for (text, key) in [(first.as_str(), "t1"), (second.as_str(), "t2")] {
        tb.store
            .add_turn(&Turn {
                id: TurnId::derived("hermes", "s1", key),
                channel: CHANNEL.to_string(),
                speaker: Speaker::User,
                text: text.to_string(),
                capture: None,
                sensitivity: Default::default(),
                at,
            })
            .await
            .unwrap();
    }
    // The second `save_capture_queued` fails, once.
    let counter = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counting = counter.clone();
    let store = std::sync::Arc::new(HookedStore::new(tb.store.clone(), move |name| {
        if name == "save_capture_queued"
            && counting.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 1
        {
            return Hook::Fail(StoreError::Backend("store blip".into()));
        }
        Hook::Pass
    }));
    let mut deps = tb.deps();
    deps.store = store;
    let h = FileSession::new(deps, IDLE);

    let result = h.run(&job(false)).await;
    assert!(matches!(result, Err(JobFailure::Retry(_))), "{result:?}");
    let taken = filed(&tb).await;
    assert_eq!(taken.len(), 1, "the first chunk was filed");
    assert_eq!(taken[0].input.raw_text, first);

    h.run(&job(false)).await.unwrap();
    let all = filed(&tb).await;
    let texts: Vec<&str> = all
        .iter()
        .map(|capture| capture.input.raw_text.as_str())
        .collect();
    assert!(
        texts.contains(&second.as_str()),
        "the tied turn is filed after the retry: {texts:?}"
    );
    assert_eq!(
        texts.iter().filter(|text| **text == second).count(),
        1,
        "the tied turn is filed once: {texts:?}"
    );
    assert!(
        texts.contains(&first.as_str()),
        "the first chunk's turn is filed: {texts:?}"
    );
}

/// A turn newer than the run's newest lands while a later page is being read:
/// the page stops at the newest, so the run waits for the fresh turn instead
/// of filing it inside the run.
#[tokio::test]
async fn a_page_stops_at_the_newest_and_waits_for_a_fresh_turn() {
    let tb = Testbed::new();
    let mut expected: Vec<String> = Vec::new();
    for i in 0..600 {
        let text = format!("turn {i}");
        expected.push(text.clone());
        say(&tb, Speaker::User, &text, minutes(640 - i as i64)).await;
    }
    // The fresh turn lands with the run's first key-value write — after the
    // first page was read, before the second page is.
    let fresh_at = tb.clock.now().checked_sub(minutes(30)).unwrap();
    let pending = std::sync::Arc::new(std::sync::Mutex::new(Some(Turn {
        id: TurnId::derived("hermes", "s1", "fresh"),
        channel: CHANNEL.to_string(),
        speaker: Speaker::User,
        text: "fresh turn".to_string(),
        capture: None,
        sensitivity: Default::default(),
        at: fresh_at,
    })));
    let inner = tb.store.clone();
    let store = std::sync::Arc::new(HookedStore::new(tb.store.clone(), move |name| {
        if name == "kv_set"
            && let Some(turn) = pending.lock().unwrap().take()
        {
            let inner = inner.clone();
            return Hook::Run(Box::pin(async move {
                inner.add_turn(&turn).await.unwrap();
            }));
        }
        Hook::Pass
    }));
    let mut deps = tb.deps();
    deps.store = store;
    let h = FileSession::new(deps, IDLE);

    assert_eq!(
        h.run(&job(false)).await,
        Err(JobFailure::Wait(fresh_at.checked_add(IDLE).unwrap())),
        "the run waits for the fresh turn; the pages stop at the newest"
    );
    let pages = filed(&tb).await;
    let page_texts: Vec<&str> = pages
        .iter()
        .map(|capture| capture.input.raw_text.as_str())
        .collect();
    assert_eq!(
        page_texts.join("\n\n"),
        expected.join("\n\n"),
        "the two pages to the newest are filed, the fresh turn is not"
    );

    tb.clock.advance(minutes(15));
    h.run(&job(false)).await.unwrap();
    // (`filed` may hand out the first run's jobs again: their leases ran out as
    // the clock moved.) The captures together hold every turn once, in order.
    let captures = filed(&tb).await;
    expected.push("fresh turn".to_string());
    let texts: Vec<String> = captures
        .iter()
        .map(|capture| capture.input.raw_text.clone())
        .collect();
    assert_eq!(
        texts.join("\n\n"),
        expected.join("\n\n"),
        "every turn once, in order"
    );
}

/// A chunk joining a `Sensitive` owner turn is filed as a `Sensitive` capture, so its filing
/// request goes out at that level; a chunk of Normal turns stays Normal.
#[tokio::test]
async fn a_chunk_with_a_sensitive_turn_is_filed_sensitive() {
    let tb = Testbed::new();
    say(&tb, Speaker::User, "I like oat milk", minutes(60)).await;
    let at = tb.clock.now().checked_sub(minutes(50)).unwrap();
    tb.store
        .add_turn(&Turn {
            id: TurnId::new(),
            channel: CHANNEL.to_string(),
            speaker: Speaker::User,
            text: "my test results came back".to_string(),
            capture: None,
            sensitivity: letopis_core::item::Sensitivity::Sensitive,
            at,
        })
        .await
        .unwrap();
    handler(&tb).run(&job(false)).await.unwrap();
    let captures = filed(&tb).await;
    assert_eq!(captures.len(), 1);
    assert_eq!(
        captures[0].input.sensitivity,
        letopis_core::item::Sensitivity::Sensitive
    );
}
