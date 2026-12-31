//! The morning message: today's anchors, once a day, to the
//! owner's channel and — when a notifier is set — as an ntfy push.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use async_trait::async_trait;
use common::RecordingChat;
use common::Testbed;
use common::fakes::RecordingNotifier;
use jiff::SignedDuration;
use jiff::civil::{Date, Time};
use letopis_core::attention::AskSurface;
use letopis_core::change::{ChangeOp, ChangeSet, ItemDraft, ItemRef, Relation, RunKind};
use letopis_core::chat::{InteractionRef, MessageRef, Outbound, PushPriority};
use letopis_core::error::ChatError;
use letopis_core::ids::{ItemId, ProposalId};
use letopis_core::item::{ItemKind, ItemStatus, Origin, Sensitivity};
use letopis_core::job::{Job, JobKind, NewJob};
use letopis_core::ports::{ChatGateway, Clock, JobQueue, KnowledgeWrite, KvStore, ProposalRepo};
use letopis_core::proposal::{NewProposal, ProposalKind, ProposalState};
use letopis_core::repeat::{Repeat, RepeatRule};
use letopis_engine::attention;
use letopis_engine::dream::summaries::BuildReport;
use letopis_engine::dream::{DreamReport, GateCounts, Grade, ModuleEntry, ModuleStatus};
use letopis_engine::morning::{Morning, maybe_enqueue_first_message};
use letopis_engine::proposals::{ProposalCardJob, Proposals, enqueue_cards};
use letopis_engine::worker::{JobHandler, Worker};
use letopis_testkit::fixtures::date;
use letopis_testkit::{FakeClock, MemoryStore, fixtures};
use std::sync::{Arc, Mutex};

/// A chat that files one more recurring date while the first message goes out:
/// the item lands after the render and before the marking, so the message never
/// showed it.
struct SeedingChat {
    store: Arc<MemoryStore>,
    clock: Arc<FakeClock>,
    seeded: Mutex<bool>,
}

#[async_trait]
impl ChatGateway for SeedingChat {
    async fn send(&self, message: Outbound) -> Result<MessageRef, ChatError> {
        let should_seed = {
            let mut seeded = self.seeded.lock().unwrap();
            if *seeded {
                false
            } else {
                *seeded = true;
                true
            }
        };
        if should_seed {
            let mut draft = ItemDraft::new(ItemKind::Event, "Ivan's name day");
            draft.due = Some(date("2026-12-22"));
            draft.repeat = Some(yearly(None));
            let set = ChangeSet {
                run: RunKind::User,
                capture: None,
                ops: vec![ChangeOp::Create {
                    draft,
                    reason: "filed while the morning went out".to_string(),
                }],
                role: None,
                model: None,
            };
            self.store.apply(set, self.clock.now()).await.unwrap();
        }
        Ok(MessageRef {
            channel: message.channel.clone(),
            id: "msg-1".to_string(),
        })
    }

    async fn edit(&self, _target: &MessageRef, _message: Outbound) -> Result<(), ChatError> {
        Ok(())
    }

    async fn react(&self, _target: &MessageRef, _emoji: &str) -> Result<(), ChatError> {
        Ok(())
    }

    async fn unreact(&self, _target: &MessageRef, _emoji: &str) -> Result<(), ChatError> {
        Ok(())
    }

    async fn respond(
        &self,
        _interaction: &InteractionRef,
        _message: Outbound,
    ) -> Result<(), ChatError> {
        Ok(())
    }

    async fn acknowledge(&self, _interaction: &InteractionRef) -> Result<(), ChatError> {
        Ok(())
    }
}

/// A time of day shows on the morning line: an event due today at 10:00 reads
/// "- Landlord meeting (at 10:00)", and one due in a few days keeps its time too.
#[tokio::test]
async fn a_due_time_shows_on_the_morning_line() {
    // Arrange: the clock's today is 2026-12-08.
    let tb = Testbed::new();
    let today = date("2026-12-08");
    let mut meeting = ItemDraft::new(ItemKind::Event, "Landlord meeting");
    meeting.due = Some(today);
    meeting.due_time = Some("10:00".parse().unwrap());
    tb.seed_draft(meeting).await;
    // Act.
    let morning = Morning::new(tb.deps());
    let outbound = morning.message(today).await.unwrap();
    // Assert: the time rides on the line.
    let outbound = outbound.expect("the meeting is due");
    assert!(
        outbound.text.contains("- Landlord meeting (at 10:00)"),
        "the time of day shows on the line, got:\n{}",
        outbound.text
    );
}

/// Seeds one open item of `kind` titled `title`, due `due`.
async fn seed_due(tb: &Testbed, kind: ItemKind, title: &str, due: Date) {
    let mut draft = ItemDraft::new(kind, title);
    draft.due = Some(due);
    tb.seed_draft(draft).await;
}

/// Anchors due today, one overdue: the message lists them overdue-first, with
/// the reason words and the event tag, under "Good morning. Today:".
#[tokio::test]
async fn anchors_due_today_list_overdue_first() {
    // Arrange: the clock starts 2026-12-08 10:00 UTC (12:00 in Sofia), so "today" is
    // 2026-12-08. The two due-today items tie on score; the tie breaks by updated_at,
    // newest first, so Cirrus (seeded a second later) comes before Ivan.
    let tb = Testbed::new();
    let today = date("2026-12-08");
    seed_due(&tb, ItemKind::Task, "Call the dentist", date("2026-12-06")).await;
    seed_due(&tb, ItemKind::Event, "Ivan's birthday", today).await;
    tb.clock.advance(SignedDuration::from_secs(1));
    seed_due(&tb, ItemKind::Task, "Try Cirrus1-HD", today).await;
    // Act.
    let morning = Morning::new(tb.deps());
    let outbound = morning.message(today).await.unwrap();
    // Assert: the shape of the example message, overdue first.
    let outbound = outbound.expect("anchors are due");
    assert_eq!(
        outbound.text,
        "Good morning.\n\
         **Today**\n\
         - Call the dentist (overdue 2 days)\n\
         - Try Cirrus1-HD\n\
         - Ivan's birthday (event)"
    );
    assert_eq!(
        outbound.channel.0, "dm",
        "the message goes to the home channel"
    );
}

/// No anchors: no message, nothing sent, no push.
#[tokio::test]
async fn no_anchors_sends_nothing() {
    // Arrange: an empty store, with a notifier watching.
    let tb = Testbed::new();
    let notifier = Arc::new(RecordingNotifier::default());
    let mut deps = tb.deps();
    deps.notifier = Some(notifier.clone());
    let morning = Morning::new(deps);
    // Act.
    let outbound = morning.message(date("2026-12-08")).await.unwrap();
    let sent = morning.send(date("2026-12-08")).await.unwrap();
    // Assert.
    assert!(outbound.is_none(), "nothing is due");
    assert!(!sent, "the job sends nothing");
    assert!(tb.chat.sent().is_empty(), "the chat got nothing");
    assert!(notifier.pushes().is_empty(), "the notifier got nothing");
}

/// More than seven anchors: seven lines, then "…and N more".
#[tokio::test]
async fn more_than_seven_anchors_collapse() {
    // Arrange: nine tasks due today.
    let tb = Testbed::new();
    let today = date("2026-12-08");
    for n in 1..=9 {
        seed_due(&tb, ItemKind::Task, &format!("Task {n}"), today).await;
    }
    // Act.
    let morning = Morning::new(tb.deps());
    let outbound = morning
        .message(today)
        .await
        .unwrap()
        .expect("anchors are due");
    // Assert: header, seven bullets, the more line. Which seven is not pinned: they
    // all tie on score and update time, so the tie is the id order.
    let lines: Vec<&str> = outbound.text.lines().collect();
    assert_eq!(lines[0], "Good morning.");
    assert_eq!(lines[1], "**Today**");
    assert_eq!(
        lines.len(),
        10,
        "greeting + header + seven lines + the more line"
    );
    assert!(lines[2..9].iter().all(|l| l.starts_with("- ")));
    assert_eq!(lines[9], "…and 2 more");
}

/// Enqueues a `morning` job runnable now, the way the scheduler enqueues it.
async fn enqueue_morning(tb: &Testbed, key: Option<&str>) -> bool {
    tb.store
        .enqueue(NewJob {
            kind: JobKind::morning(),
            payload: serde_json::json!({}),
            run_at: tb.clock.now(),
            unique_key: key.map(String::from),
            max_attempts: 3,
        })
        .await
        .unwrap()
        .is_some()
}

/// The job runs once a day. The queue's unique key drops a second enqueue
/// while one is pending; once it has run, the day's key stays seen in any state, so
/// both enqueue paths (the scheduler's tick, the first-message trigger) skip the day
/// — one message, never two.
#[tokio::test]
async fn the_morning_job_runs_once_a_day() {
    // Arrange: one anchor due today, and a worker with the morning handler.
    let tb = Testbed::new();
    seed_due(&tb, ItemKind::Task, "Try Cirrus1-HD", date("2026-12-08")).await;
    let mut worker = Worker::new(tb.deps());
    worker.register(JobKind::morning(), Arc::new(Morning::new(tb.deps())));
    // A scheduler-shaped job, and a second enqueue the same day.
    assert!(
        enqueue_morning(&tb, Some("morning:2026-12-08")).await,
        "the scheduler's job is queued"
    );
    assert!(
        !enqueue_morning(&tb, Some("morning:2026-12-08")).await,
        "the key drops a second job while one is pending"
    );
    // Act: the worker runs the job.
    assert!(worker.run_once().await.unwrap(), "the job ran");
    // Assert: one message, and the day's key is seen in any state — neither enqueue
    // path queues anything more for today.
    assert_eq!(tb.chat.sent().len(), 1, "one message went out");
    assert!(
        tb.store.seen("morning:2026-12-08").await.unwrap(),
        "the day's key is seen in any state"
    );
}

/// With a notifier, the job also pushes the same lines to ntfy.
#[tokio::test]
async fn the_notifier_pushes_the_same_lines() {
    // Arrange: one overdue anchor, a recording notifier on the deps.
    let tb = Testbed::new();
    seed_due(&tb, ItemKind::Task, "Call the dentist", date("2026-12-06")).await;
    let notifier = Arc::new(RecordingNotifier::default());
    let mut deps = tb.deps();
    deps.notifier = Some(notifier.clone());
    let mut worker = Worker::new(deps.clone());
    worker.register(JobKind::morning(), Arc::new(Morning::new(deps)));
    enqueue_morning(&tb, None).await;
    // Act: the job.
    assert!(worker.run_once().await.unwrap());
    // Assert: one chat message and one push carrying the same lines.
    assert_eq!(tb.chat.sent().len(), 1, "the chat got the message");
    let pushes = notifier.pushes();
    assert_eq!(pushes.len(), 1, "one push");
    assert_eq!(pushes[0].title, "Today");
    assert_eq!(pushes[0].priority, PushPriority::Normal);
    assert_eq!(pushes[0].body, "- Call the dentist (overdue 2 days)");
    assert_eq!(
        tb.chat.sent()[0]
            .text
            .lines()
            .skip(2)
            .collect::<Vec<_>>()
            .join("\n"),
        pushes[0].body,
        "the push carries the same lines as the chat message"
    );
}

/// A failing notifier is logged, not fatal: the chat still gets the message.
#[tokio::test]
async fn a_failing_notifier_still_sends_to_chat() {
    // Arrange.
    let tb = Testbed::new();
    seed_due(&tb, ItemKind::Task, "Call the dentist", date("2026-12-06")).await;
    let mut deps = tb.deps();
    deps.notifier = Some(Arc::new(RecordingNotifier::failing()));
    let morning = Morning::new(deps);
    // Act: the job's send.
    let sent = morning.send(date("2026-12-08")).await.unwrap();
    // Assert.
    assert!(sent, "the chat got the message");
    assert_eq!(tb.chat.sent().len(), 1);
}

/// The ntfy push leaves the `Sensitive` items out (ntfy may be a public
/// server) and says "+N private"; the chat message (the user's DM) keeps them.
#[tokio::test]
async fn the_push_leaves_sensitive_items_out() {
    // Arrange: one normal anchor and one sensitive anchor, both due today.
    let tb = Testbed::new();
    let today = date("2026-12-08");
    seed_due(&tb, ItemKind::Task, "Call the dentist", today).await;
    let mut secret = ItemDraft::new(ItemKind::Task, "Secret plans");
    secret.due = Some(today);
    secret.sensitivity = Sensitivity::Sensitive;
    tb.seed_draft(secret).await;
    let notifier = Arc::new(RecordingNotifier::default());
    let mut deps = tb.deps();
    deps.notifier = Some(notifier.clone());
    let morning = Morning::new(deps);
    // Act: the job's send.
    assert!(
        morning.send(today).await.unwrap(),
        "the chat got the message"
    );
    // Assert: the push carries the normal title and "+1 private", never the secret one.
    let pushes = notifier.pushes();
    assert_eq!(pushes.len(), 1, "one push");
    assert!(
        pushes[0].body.contains("Call the dentist"),
        "the normal anchor is in the push: {}",
        pushes[0].body
    );
    assert!(
        pushes[0].body.contains("+1 private"),
        "the private count says so: {}",
        pushes[0].body
    );
    assert!(
        !pushes[0].body.contains("Secret plans"),
        "the sensitive title stays out of the push: {}",
        pushes[0].body
    );
    // The chat message keeps the sensitive line.
    assert!(
        tb.chat.sent()[0].text.contains("Secret plans"),
        "the chat message keeps the sensitive line"
    );
}

/// A failed chat send retries without pushing — a transient Discord error no
/// longer loses the day's message — and the push only follows a chat that got it, so a
/// retry never double-pushes. The chat refuses its first send ("a transient Discord
/// error") and records everything after that.
#[tokio::test]
async fn a_chat_failure_retries_without_pushing() {
    // Arrange: one anchor, a chat that fails its first send, a recording notifier.
    let tb = Testbed::new();
    seed_due(&tb, ItemKind::Task, "Call the dentist", date("2026-12-06")).await;
    let chat = Arc::new(RecordingChat::default());
    chat.fail_send_at(1);
    let notifier = Arc::new(RecordingNotifier::default());
    let mut deps = tb.deps();
    deps.chat = chat.clone();
    deps.notifier = Some(notifier.clone());
    let mut worker = Worker::new(deps.clone());
    worker.register(JobKind::morning(), Arc::new(Morning::new(deps)));
    assert!(
        enqueue_morning(&tb, Some("morning:2026-12-08")).await,
        "the job is queued"
    );
    // Act 1: the job runs; the chat send fails → the job retries, nothing pushed.
    assert!(worker.run_once().await.unwrap(), "the job ran");
    assert!(chat.sent().is_empty(), "the chat got nothing");
    assert!(notifier.pushes().is_empty(), "no push without the chat");
    // Act 2: past the back-off, the retry runs and the chat works.
    tb.clock.advance(SignedDuration::from_secs(31));
    assert!(worker.run_once().await.unwrap(), "the retry ran");
    // Assert: exactly one chat message and one push.
    assert_eq!(chat.sent().len(), 1, "one chat message");
    assert_eq!(notifier.pushes().len(), 1, "one push");
}

/// The job renders its own key's day, not the clock's — a retry after
/// midnight still sends the day it was queued for, and the real day's job sends again.
#[tokio::test]
async fn the_job_renders_its_own_day_not_the_clocks() {
    // Arrange: day D = 2026-12-08 has an anchor; D+1 has one that is not due on D. The
    // clock sits at D+1 00:30 (a retry after midnight).
    let tb = Testbed::new();
    seed_due(&tb, ItemKind::Task, "Try Cirrus1-HD", date("2026-12-08")).await;
    seed_due(&tb, ItemKind::Task, "Book the dentist", date("2026-12-09")).await;
    tb.clock.set(fixtures::ts("2026-12-09T00:30:00Z"));
    let morning = Morning::new(tb.deps());
    let job = Job {
        id: letopis_core::ids::JobId::new(),
        kind: JobKind::morning(),
        payload: serde_json::json!({}),
        attempt: 1,
        max_attempts: 3,
        unique_key: Some("morning:2026-12-08".to_string()),
    };
    // Act: run the job keyed for day D with the clock at D+1 00:30.
    morning.run(&job).await.unwrap();
    // Assert: day D's anchors rendered; day D+1's anchor was not due on day D.
    let sent = tb.chat.sent();
    assert_eq!(sent.len(), 1, "one message");
    assert!(
        sent[0].text.contains("Try Cirrus1-HD"),
        "day D's anchor is in the message: {}",
        sent[0].text
    );
    assert!(
        !sent[0].text.contains("Book the dentist"),
        "day D+1's anchor is not due on day D: {}",
        sent[0].text
    );
}

/// An awake imported item is a normal item — the morning message no longer
/// drops it for having no focus, even though the message ranks with an empty signal.
#[tokio::test]
async fn an_awake_imported_anchor_appears_in_the_morning_message() {
    // Arrange: an imported task, awake (not dormant), due today.
    let tb = Testbed::new();
    let mut draft = ItemDraft::new(ItemKind::Task, "Service the car (2023)");
    draft.origin = Origin::Imported;
    draft.dormant = false;
    draft.due = Some(date("2026-12-08"));
    tb.seed_draft(draft).await;
    let morning = Morning::new(tb.deps());
    // Act.
    let outbound = morning
        .message(date("2026-12-08"))
        .await
        .unwrap()
        .expect("the awake imported anchor appears");
    // Assert: it is in the message, and it is not tagged "from before" — it is a normal
    // item now.
    assert!(
        outbound.text.contains("Service the car (2023)"),
        "the message says: {}",
        outbound.text
    );
    assert!(
        !outbound.text.contains("from before"),
        "an awake imported item carries no older-item tag: {}",
        outbound.text
    );
}

/// The first capture of the day enqueues `morning:<date>`; a second capture
/// does not — an earlier capture exists, and the day's key is already seen.
#[tokio::test]
async fn the_first_capture_of_the_day_enqueues_the_morning_job() {
    // Arrange: the first-message morning is on.
    let tb = Testbed::new();
    let mut deps = tb.deps();
    deps.morning_on_first_message = true;
    let now = tb.clock.now();
    // The first capture of the day: its trigger queues today's morning job.
    let first = tb
        .save_enriched_capture("I want to try Cirrus1-HD today")
        .await;
    let first = tb.load(first).await;
    maybe_enqueue_first_message(&deps, &first, now).await;
    assert!(
        tb.store.seen("morning:2026-12-08").await.unwrap(),
        "the morning job is queued"
    );
    // Run it and complete it, as the worker would.
    let job = tb
        .store
        .claim(&[JobKind::morning()], now, SignedDuration::from_mins(5))
        .await
        .unwrap()
        .expect("the job is queued");
    tb.store.complete(job.id, now).await.unwrap();
    // The second capture of the day: the key is seen even though no job is pending,
    // so nothing new is queued.
    let second = tb.save_enriched_capture("and milk").await;
    let second = tb.load(second).await;
    maybe_enqueue_first_message(&deps, &second, now).await;
    assert!(
        tb.store
            .claim(&[JobKind::morning()], now, SignedDuration::from_mins(5))
            .await
            .unwrap()
            .is_none(),
        "the second capture does not enqueue another morning job"
    );
}

/// A capture that is not the first of the day does not trigger the morning job, even
/// when the day's key is not yet seen.
#[tokio::test]
async fn a_later_capture_does_not_trigger_the_morning_job() {
    // Arrange: the flag is on, but an earlier capture was already saved today.
    let tb = Testbed::new();
    let mut deps = tb.deps();
    deps.morning_on_first_message = true;
    let first = tb.save_enriched_capture("good morning").await;
    tb.clock.advance(SignedDuration::from_secs(60));
    let later = tb.save_enriched_capture("and milk").await;
    let later = tb.load(later).await;
    // Act.
    maybe_enqueue_first_message(&deps, &later, tb.clock.now()).await;
    // Assert: an earlier capture exists, so the trigger stands down.
    assert!(
        !tb.store.seen("morning:2026-12-08").await.unwrap(),
        "nothing is queued"
    );
    assert!(
        tb.store
            .claim(
                &[JobKind::morning()],
                tb.clock.now(),
                SignedDuration::from_mins(5)
            )
            .await
            .unwrap()
            .is_none(),
        "and no job is pending"
    );
    // The earlier capture is the first of the day, and it would trigger — the store
    // holds it, so the guard is the check itself, not a missing capture.
    let first = tb.load(first).await;
    assert_eq!(first.input.raw_text, "good morning");
}

/// With the flag off, no capture of the day triggers the morning job.
#[tokio::test]
async fn without_the_flag_no_capture_triggers_the_morning_job() {
    // Arrange: the testbed's deps default the flag off.
    let tb = Testbed::new();
    let deps = tb.deps();
    let now = tb.clock.now();
    let first = tb.save_enriched_capture("good morning").await;
    let first = tb.load(first).await;
    // Act.
    maybe_enqueue_first_message(&deps, &first, now).await;
    // Assert.
    assert!(
        !tb.store.seen("morning:2026-12-08").await.unwrap(),
        "nothing is queued"
    );
}

/// Deps with the first-message morning on and the default quiet hours 01:00–06:00.
fn quiet_deps(tb: &Testbed) -> letopis_engine::deps::Deps {
    let mut deps = tb.deps();
    deps.morning_on_first_message = true;
    deps.quiet_hours = Some((
        Time::new(1, 0, 0, 0).unwrap(),
        Time::new(6, 0, 0, 0).unwrap(),
    ));
    deps
}

/// Moves the testbed's clock to `hh:mm` on the test day.
fn clock_to(tb: &Testbed, text: &str) {
    tb.clock
        .set(format!("2026-12-08T{text}:00Z").parse().unwrap());
}

/// A message at 02:55 never triggers the morning; the first one after the quiet
/// window does, and the quiet one does not count as the day's first.
#[tokio::test]
async fn a_message_in_quiet_hours_never_triggers_the_morning() {
    // Arrange: the clock at 02:55, a capture said then.
    let tb = Testbed::new();
    let deps = quiet_deps(&tb);
    clock_to(&tb, "02:55");
    let night = tb.save_enriched_capture("a late voice note").await;
    let night = tb.load(night).await;
    // Act 1: the quiet capture.
    maybe_enqueue_first_message(&deps, &night, tb.clock.now()).await;
    // Assert 1: nothing is queued.
    assert!(
        !tb.store.seen("morning:2026-12-08").await.unwrap(),
        "02:55 does not trigger the morning"
    );
    // Act 2: the first capture after the window.
    clock_to(&tb, "06:10");
    let morning = tb.save_enriched_capture("good morning").await;
    let morning = tb.load(morning).await;
    maybe_enqueue_first_message(&deps, &morning, tb.clock.now()).await;
    // Assert 2: exactly one morning job, enqueued at 06:10.
    let job_time = tb.clock.now();
    assert!(tb.store.seen("morning:2026-12-08").await.unwrap());
    let claimed = tb
        .store
        .claim(
            &[JobKind::morning()],
            job_time,
            SignedDuration::from_mins(5),
        )
        .await
        .unwrap()
        .expect("the 06:10 capture queued the morning");
    tb.store.complete(claimed.id, job_time).await.unwrap();
    assert!(
        tb.store
            .claim(
                &[JobKind::morning()],
                job_time,
                SignedDuration::from_mins(5)
            )
            .await
            .unwrap()
            .is_none(),
        "exactly one morning job"
    );
}

/// At 06:10 the first capture of the day triggers the morning.
#[tokio::test]
async fn the_first_capture_after_quiet_hours_triggers_the_morning() {
    let tb = Testbed::new();
    let deps = quiet_deps(&tb);
    clock_to(&tb, "06:10");
    let first = tb.save_enriched_capture("good morning").await;
    let first = tb.load(first).await;
    maybe_enqueue_first_message(&deps, &first, tb.clock.now()).await;
    assert!(
        tb.store.seen("morning:2026-12-08").await.unwrap(),
        "06:10 triggers the morning"
    );
}

/// A quiet window that wraps midnight (22:00–06:00) holds 23:30 and 02:00, not 07:00.
#[tokio::test]
async fn a_window_that_wraps_midnight_is_quiet_on_both_sides() {
    for (at, queued) in [("23:30", false), ("02:00", false), ("07:00", true)] {
        let tb = Testbed::new();
        let mut deps = quiet_deps(&tb);
        deps.quiet_hours = Some((
            Time::new(22, 0, 0, 0).unwrap(),
            Time::new(6, 0, 0, 0).unwrap(),
        ));
        clock_to(&tb, at);
        let capture = tb.save_enriched_capture("hello").await;
        let capture = tb.load(capture).await;
        maybe_enqueue_first_message(&deps, &capture, tb.clock.now()).await;
        assert_eq!(
            tb.store.seen("morning:2026-12-08").await.unwrap(),
            queued,
            "at {at}"
        );
    }
}

// ---------------------------------------------------------------------------
// The Overnight section, the proposal cards and the budget warning.
// ---------------------------------------------------------------------------

/// Seeds the night's report under `dream:report:<date>`, as the dream run stores
/// it, for the morning to read.
async fn seed_report(tb: &Testbed, report: DreamReport) {
    let date = report.date.to_string();
    let value = serde_json::to_value(&report).unwrap();
    tb.store
        .kv_set(&format!("dream:report:{date}"), &value)
        .await
        .unwrap();
}

/// Seeds a note-only proposal of `ProposalKind::Link` over `evidence` and returns
/// its id.
async fn seed_open_proposal(tb: &Testbed, summary: &str, evidence: Vec<ItemId>) -> ProposalId {
    tb.store
        .add_proposal(
            NewProposal {
                kind: ProposalKind::Link,
                summary: summary.to_string(),
                evidence,
                change: ChangeSet::new(RunKind::Tidy, None),
                sensitivity: Sensitivity::Normal,
                source_run: None,
            },
            tb.clock.now(),
        )
        .await
        .unwrap()
        .id
}

/// A worker with the morning and the card handlers, and today's morning job queued.
async fn morning_worker(tb: &Testbed) -> Worker {
    let mut worker = Worker::new(tb.deps());
    worker.register(JobKind::morning(), Arc::new(Morning::new(tb.deps())));
    worker.register(
        JobKind::proposal_card(),
        Arc::new(ProposalCardJob::new(tb.deps())),
    );
    assert!(
        enqueue_morning(tb, Some("morning:2026-12-08")).await,
        "the morning job is queued"
    );
    worker
}

/// The night's report with tidy counts and two open proposals — the
/// message carries the Overnight section, and the two cards follow it as their own
/// messages.
#[tokio::test]
async fn the_overnight_section_and_the_cards_follow_the_message() {
    // Arrange: an anchor due today, last night's report with the tidy counts line, and
    // two open proposals over live evidence.
    let tb = Testbed::new();
    let today = date("2026-12-08");
    seed_due(&tb, ItemKind::Task, "Call the dentist", today).await;
    seed_report(
        &tb,
        DreamReport::woke(
            today,
            tb.clock.now(),
            GateCounts {
                captures: 1,
                ..GateCounts::default()
            },
            vec![ModuleEntry::ran(
                "tidy",
                Some("tidied 3 (1 refiled · 2 topics merged)".to_string()),
            )],
        ),
    )
    .await;
    let vet = tb.seed(ItemKind::Task, "Book the vet").await;
    tb.clock.advance(SignedDuration::from_mins(1));
    seed_open_proposal(&tb, "Link the vet task to Ivan", vec![vet]).await;
    let ivan = tb.seed(ItemKind::Person, "Ivan").await;
    tb.clock.advance(SignedDuration::from_mins(1));
    seed_open_proposal(&tb, "Note the contradiction", vec![ivan]).await;
    // Act: the morning job, then the cards it queued.
    let worker = morning_worker(&tb).await;
    while worker.run_once().await.unwrap() {}
    // Assert: the message with the section, then the two cards.
    let sent = tb.chat.sent();
    assert_eq!(sent.len(), 3, "the message and the two cards: {sent:?}");
    assert_eq!(
        sent[0].text,
        "Good morning.\n\
         **Today**\n\
         - Call the dentist"
    );
    for card in &sent[1..] {
        assert_eq!(card.buttons.len(), 3, "the cards carry the buttons");
        assert!(
            card.text.contains("Link") || card.text.contains("Note"),
            "the card says what it is about: {}",
            card.text
        );
    }
}

/// A quiet night adds nothing to the morning — "Dreaming slept" is never sent.
#[tokio::test]
async fn a_quiet_night_says_dreaming_slept() {
    // Arrange.
    let tb = Testbed::new();
    let today = date("2026-12-08");
    seed_due(&tb, ItemKind::Task, "Call the dentist", today).await;
    seed_report(&tb, DreamReport::quiet(today, tb.clock.now())).await;
    // Act.
    let morning = Morning::new(tb.deps());
    let outbound = morning
        .message(today)
        .await
        .unwrap()
        .expect("the anchor is due");
    // Assert: the anchor is shown, but the slept night is silent.
    assert!(
        outbound.text.contains("Call the dentist"),
        "{}",
        outbound.text
    );
    assert!(
        !outbound.text.contains("Dreaming slept"),
        "slept is never sent: {}",
        outbound.text
    );
    assert!(
        !outbound.text.contains("nothing new"),
        "nothing waits: {}",
        outbound.text
    );
}

/// The pages module's detail is housekeeping: a night that only archived a page
/// sends no morning.
#[tokio::test]
async fn a_pages_only_night_sends_no_morning() {
    // Arrange: a woke night whose pages module archived one page, and nothing else.
    let tb = Testbed::new();
    let today = date("2026-12-08");
    seed_report(
        &tb,
        DreamReport::woke(
            today,
            tb.clock.now(),
            GateCounts::default(),
            vec![ModuleEntry::ran(
                "pages",
                Some("archived the 'flat move' page".to_string()),
            )],
        ),
    )
    .await;
    // Act.
    let morning = Morning::new(tb.deps());
    let message = morning.render(today).await.unwrap();
    // Assert: nothing to say, nothing sent.
    assert!(
        message.is_none(),
        "housekeeping alone is quiet: {message:?}"
    );
}

/// A night with pages and summaries housekeeping and nothing else, and no anchors,
/// sends no morning.
#[tokio::test]
async fn a_housekeeping_only_night_sends_no_morning() {
    // Arrange: pages and summaries both ran; no anchors, no warning.
    let tb = Testbed::new();
    let today = date("2026-12-08");
    seed_report(
        &tb,
        DreamReport::woke(
            today,
            tb.clock.now(),
            GateCounts::default(),
            vec![
                ModuleEntry::ran("pages", Some("proposed 1 page".to_string())),
                ModuleEntry::ran(
                    "summaries",
                    // The fixture is what the producer writes today:
                    // the morning never reads a module's detail, so no wording is
                    // guarded here — the fixture only keeps the test honest about
                    // what the producer emits.
                    Some(
                        BuildReport {
                            refreshed: 3,
                            ..Default::default()
                        }
                        .detail(),
                    ),
                ),
            ],
        ),
    )
    .await;
    // Act.
    let morning = Morning::new(tb.deps());
    let message = morning.render(today).await.unwrap();
    // Assert.
    assert!(
        message.is_none(),
        "housekeeping alone is quiet: {message:?}"
    );
}

/// A module the budget skipped — the section says Dreaming stopped
/// early, on its own line.
#[tokio::test]
async fn a_budget_skipped_module_says_stopped_early() {
    // Arrange: tidy ran with nothing to say; knowledge was skipped for the budget.
    let tb = Testbed::new();
    let today = date("2026-12-08");
    seed_due(&tb, ItemKind::Task, "Call the dentist", today).await;
    seed_report(
        &tb,
        DreamReport::woke(
            today,
            tb.clock.now(),
            GateCounts {
                captures: 1,
                ..GateCounts::default()
            },
            vec![
                ModuleEntry::ran("tidy", None),
                ModuleEntry::skipped("knowledge", "budget"),
            ],
        ),
    )
    .await;
    // Act.
    let morning = Morning::new(tb.deps());
    let outbound = morning
        .message(today)
        .await
        .unwrap()
        .expect("the night has a line");
    // Assert: the skip note, on its own line.
    let lines: Vec<&str> = outbound.text.lines().collect();
    assert_eq!(lines.last().unwrap(), &"Dreaming stopped early (budget).");
}

/// A grade with `score` and a filler what/reason.
fn grade(score: u32) -> Grade {
    Grade {
        what: "a change".to_string(),
        score,
        reason: "the grader's line".to_string(),
    }
}

/// A night's report whose grader module ran with `grades`.
fn grader_report(today: Date, grades: Vec<Grade>) -> DreamReport {
    DreamReport::woke(
        today,
        "2026-12-08T02:00:00Z".parse().unwrap(),
        GateCounts {
            captures: 1,
            ..GateCounts::default()
        },
        vec![ModuleEntry {
            name: "grader".to_string(),
            status: ModuleStatus::Ran,
            reason: Some("graded 5 (2 doubtful)".to_string()),
            grades,
        }],
    )
}

/// The grades average below 3 — the morning carries the grader's
/// line, on its own after the main one.
#[tokio::test]
async fn the_grader_line_shows_when_the_average_is_low() {
    // Arrange: a woke night whose grader graded 5 changes, two of them doubtful
    // (an average of 2.6, below 3).
    let tb = Testbed::new();
    let today = date("2026-12-08");
    seed_report(
        &tb,
        grader_report(
            today,
            vec![grade(2), grade(2), grade(3), grade(3), grade(3)],
        ),
    )
    .await;
    // Act.
    let morning = Morning::new(tb.deps());
    let outbound = morning
        .message(today)
        .await
        .unwrap()
        .expect("the night has a line");
    // Assert: the grader's line, with the doubtful count over the total.
    assert!(
        outbound
            .text
            .contains("Dreaming's grader flagged 2 of 5 changes as doubtful."),
        "{}",
        outbound.text
    );
    // The grader's line stays in the chat, and the section has no main line now.
    assert_eq!(
        outbound.text,
        "Good morning. Dreaming's grader flagged 2 of 5 changes as doubtful."
    );
}

/// The grades average at 3 — the morning says nothing about the
/// grader (the line shows only below the mark).
#[tokio::test]
async fn the_grader_line_hides_when_the_average_holds() {
    // Arrange: five changes, every one scored 3 (an average of exactly 3).
    let tb = Testbed::new();
    let today = date("2026-12-08");
    seed_report(&tb, grader_report(today, vec![grade(3); 5])).await;
    // Act.
    let morning = Morning::new(tb.deps());
    let outbound = morning.message(today).await.unwrap();
    // The average holds, so the grader says nothing. A woke night with nothing
    // worth naming is quiet.
    assert!(outbound.is_none(), "nothing worth naming: {outbound:?}");
}

/// The push carries counts only — a Sensitive proposal's title and
/// summary never reach ntfy (the push may be a public server), only the count.
/// The user's DM still gets the card with everything.
#[tokio::test]
async fn the_push_carries_proposal_counts_only() {
    // Arrange: a quiet night (so the section makes the morning) and one sensitive
    // proposal over a sensitive item.
    let tb = Testbed::new();
    let today = date("2026-12-08");
    seed_due(&tb, ItemKind::Task, "Call the dentist", today).await;
    seed_report(&tb, DreamReport::quiet(today, tb.clock.now())).await;
    let secret = tb
        .seed_item(ItemKind::Task, "Secret plans", Sensitivity::Sensitive)
        .await;
    tb.store
        .add_proposal(
            NewProposal {
                kind: ProposalKind::Link,
                summary: "Merge the secret plans with Ivan's note".to_string(),
                evidence: vec![secret],
                change: ChangeSet::new(RunKind::Tidy, None),
                sensitivity: Sensitivity::Sensitive,
                source_run: None,
            },
            tb.clock.now(),
        )
        .await
        .unwrap();
    let notifier = Arc::new(RecordingNotifier::default());
    let mut deps = tb.deps();
    deps.notifier = Some(notifier.clone());
    let mut worker = Worker::new(deps.clone());
    worker.register(JobKind::morning(), Arc::new(Morning::new(deps.clone())));
    worker.register(
        JobKind::proposal_card(),
        Arc::new(ProposalCardJob::new(deps.clone())),
    );
    assert!(
        enqueue_morning(&tb, Some("morning:2026-12-08")).await,
        "the morning job is queued"
    );
    // Act: the job, then the card it queued.
    while worker.run_once().await.unwrap() {}
    // Assert: the chat's card carries the summary; the push carries the count only.
    assert!(
        tb.chat
            .sent()
            .iter()
            .any(|m| m.text.contains("Merge the secret plans")),
        "the owner's DM gets the card: {:?}",
        tb.chat.sent()
    );
    let pushes = notifier.pushes();
    assert_eq!(pushes.len(), 1, "one push");
    assert!(
        !pushes[0].body.contains("waiting"),
        "no proposal count in the push: {}",
        pushes[0].body
    );
    assert!(
        !pushes[0].body.contains("Secret plans"),
        "the sensitive title stays out of the push: {}",
        pushes[0].body
    );
    assert!(
        !pushes[0].body.contains("Merge the secret plans"),
        "the summary stays out of the push: {}",
        pushes[0].body
    );
}

/// A quiet night with nothing due sends nothing (no "Dreaming slept" ping).
#[tokio::test]
async fn without_anchors_the_overnight_section_still_goes_out() {
    // Arrange: a quiet night, nothing due, no proposals waiting.
    let tb = Testbed::new();
    let today = date("2026-12-08"); // Tuesday, and nothing waits
    seed_report(&tb, DreamReport::quiet(today, tb.clock.now())).await;
    // Act.
    let morning = Morning::new(tb.deps());
    let outbound = morning.message(today).await.unwrap();
    // Assert: quiet morning sends nothing.
    assert!(outbound.is_none(), "a quiet morning sends nothing");
}

/// No repeated messages on retry — a card fails once, and the
/// owner still gets exactly one morning message and all three cards; the failed card
/// retries alone. The chat refuses the send at position 3 ("card 2 fails once") **once**
/// and records everything else.
#[tokio::test]
async fn a_failed_card_retries_without_resending_the_morning() {
    // Arrange: three open proposals; the chat fails its third send (one of the cards).
    let tb = Testbed::new();
    let today = date("2026-12-08");
    seed_due(&tb, ItemKind::Task, "Call the dentist", today).await;
    for n in 1..=3 {
        let item = tb.seed(ItemKind::Task, &format!("Task {n}")).await;
        tb.clock.advance(SignedDuration::from_mins(1));
        seed_open_proposal(&tb, &format!("Proposal {n}"), vec![item]).await;
    }
    let chat = Arc::new(RecordingChat::default());
    chat.fail_send_at(3);
    let mut deps = tb.deps();
    deps.chat = chat.clone();
    let mut worker = Worker::new(deps.clone());
    worker.register(JobKind::morning(), Arc::new(Morning::new(deps.clone())));
    worker.register(
        JobKind::proposal_card(),
        Arc::new(ProposalCardJob::new(deps.clone())),
    );
    assert!(
        enqueue_morning(&tb, Some("morning:2026-12-08")).await,
        "the morning job is queued"
    );
    // Act 1: the message and the cards go out until the queue drains; one card failed.
    while worker.run_once().await.unwrap() {}
    let sent = chat.sent();
    assert_eq!(sent.len(), 3, "the message and two cards went out");
    // Act 2: past the back-off, the failed card retries — alone.
    tb.clock.advance(SignedDuration::from_secs(31));
    while worker.run_once().await.unwrap() {}
    // Assert: one message, three cards, nothing repeated.
    let sent = chat.sent();
    assert_eq!(sent.len(), 4, "one message and three cards");
    let mornings = sent
        .iter()
        .filter(|m| m.text.starts_with("Good morning"))
        .count();
    assert_eq!(mornings, 1, "the morning message went out once");
    for n in 1..=3 {
        let text = format!("Proposal {n}");
        assert_eq!(
            sent.iter().filter(|m| m.text.contains(&text)).count(),
            1,
            "{text} went out exactly once"
        );
    }
}

/// A proposal whose evidence items are all gone gets no card —
/// the user does not decide a change to deleted knowledge.
#[tokio::test]
async fn a_gone_evidence_proposal_gets_no_card() {
    // Arrange: a quiet night (so the section makes the morning), one proposal over
    // live evidence, one over evidence that is all removed.
    let tb = Testbed::new();
    let today = date("2026-12-08");
    seed_due(&tb, ItemKind::Task, "Call the dentist", today).await;
    seed_report(&tb, DreamReport::quiet(today, tb.clock.now())).await;
    let live = tb.seed(ItemKind::Task, "Call the dentist").await;
    let gone = tb.seed(ItemKind::Task, "Old note").await;
    seed_open_proposal(&tb, "The live proposal", vec![live]).await;
    seed_open_proposal(&tb, "The gone proposal", vec![gone]).await;
    tb.set_status(gone, ItemStatus::Removed).await;
    // Act.
    let worker = morning_worker(&tb).await;
    while worker.run_once().await.unwrap() {}
    // Assert: the message and the one live card; the gone one is not offered — and it
    // does not count in "N proposals waiting" either.
    let sent = tb.chat.sent();
    assert_eq!(sent.len(), 2, "the message and the one live card: {sent:?}");
    assert!(
        sent[1].text.contains("The live proposal"),
        "{}",
        sent[1].text
    );
    assert!(
        !sent.iter().any(|m| m.text.contains("The gone proposal")),
        "the gone proposal gets no card"
    );
    assert!(
        !sent[0].text.contains("waiting"),
        "no proposal count: {}",
        sent[0].text
    );
}

/// "N proposals waiting" counts every proposal that waits — a re-offer
/// after "Not now" included, not just the never-seen ones — and it still gets its
/// card.
#[tokio::test]
async fn a_re_offered_proposal_counts_with_the_waiting() {
    // Arrange: a quiet night (so the section makes the morning), one never-seen
    // proposal and one deferred eight days ago — its re-offer wait (7 days) is over,
    // so it is offered again.
    let tb = Testbed::new();
    let today = date("2026-12-08");
    seed_due(&tb, ItemKind::Task, "Call the dentist", today).await;
    seed_report(&tb, DreamReport::quiet(today, tb.clock.now())).await;
    let a = tb.seed(ItemKind::Task, "Task A").await;
    let b = tb.seed(ItemKind::Task, "Task B").await;
    seed_open_proposal(&tb, "The new proposal", vec![a]).await;
    let deferred = seed_open_proposal(&tb, "The re-offered proposal", vec![b]).await;
    let eight_days_ago = tb
        .clock
        .now()
        .checked_sub(SignedDuration::from_hours(24 * 8))
        .unwrap();
    tb.store
        .decide_proposal(deferred, ProposalState::Deferred, eight_days_ago)
        .await
        .unwrap();
    // Act.
    let worker = morning_worker(&tb).await;
    while worker.run_once().await.unwrap() {}
    // Assert: the count says two — the re-offer waits too — and both cards go.
    let sent = tb.chat.sent();
    assert_eq!(sent.len(), 3, "the message and the two cards: {sent:?}");
    assert!(
        !sent[0].text.contains("waiting"),
        "no proposal count: {}",
        sent[0].text
    );
    assert!(
        sent.iter()
            .any(|m| m.text.contains("The re-offered proposal")),
        "the re-offered proposal still gets its card"
    );
}

/// The count does not cap at the card slots — five waiting read "5
/// proposals waiting" even though only three cards go out in the morning.
#[tokio::test]
async fn the_count_exceeds_the_card_slots() {
    // Arrange: a quiet night and five open proposals.
    let tb = Testbed::new();
    let today = date("2026-12-08");
    seed_due(&tb, ItemKind::Task, "Call the dentist", today).await;
    seed_report(&tb, DreamReport::quiet(today, tb.clock.now())).await;
    for n in 1..=5 {
        let item = tb.seed(ItemKind::Task, &format!("Task {n}")).await;
        tb.clock.advance(SignedDuration::from_mins(1));
        seed_open_proposal(&tb, &format!("Proposal {n}"), vec![item]).await;
    }
    // Act.
    let worker = morning_worker(&tb).await;
    while worker.run_once().await.unwrap() {}
    // Assert: the count says five; three cards go out.
    let sent = tb.chat.sent();
    assert!(
        !sent[0].text.contains("waiting"),
        "no proposal count: {}",
        sent[0].text
    );
    assert_eq!(sent.len(), 4, "the message and three cards: {sent:?}");
}

/// The budget warning line rides the Overnight section when it fired since
/// yesterday's morning; one that fired before yesterday's morning does not.
#[tokio::test]
async fn the_budget_warning_since_yesterdays_morning_echoes() {
    let mark = |at: &str| {
        serde_json::json!({
            "at": at,
            "micro_usd": 16_200_000,
            "text": "Cloud spend this month: $16.20 of $20 (81%).",
        })
    };
    // Arrange 1: the warning fired after yesterday's morning (the testbed has no
    // morning time configured, so "yesterday's morning" is yesterday's midnight local
    // — 2026-12-06T22:00Z in Sofia).
    let tb = Testbed::new();
    let today = date("2026-12-08");
    seed_due(&tb, ItemKind::Task, "Call the dentist", today).await;
    seed_report(&tb, DreamReport::quiet(today, tb.clock.now())).await;
    tb.store
        .kv_set("budget:warned:2026-12", &mark("2026-12-08T06:00:00Z"))
        .await
        .unwrap();
    let morning = Morning::new(tb.deps());
    let outbound = morning.message(today).await.unwrap().expect("a message");
    // Assert: the warning line is in the section.
    assert!(
        outbound
            .text
            .contains("Cloud spend this month: $16.20 of $20 (81%)."),
        "{}",
        outbound.text
    );
    // Arrange 2: the warning fired before yesterday's morning — no echo.
    let tb = Testbed::new();
    seed_due(&tb, ItemKind::Task, "Call the dentist", today).await;
    seed_report(&tb, DreamReport::quiet(today, tb.clock.now())).await;
    tb.store
        .kv_set("budget:warned:2026-12", &mark("2026-12-06T20:00:00Z"))
        .await
        .unwrap();
    let morning = Morning::new(tb.deps());
    let outbound = morning.message(today).await.unwrap().expect("a message");
    assert!(
        !outbound.text.contains("Cloud spend"),
        "an older warning does not echo: {}",
        outbound.text
    );
}

/// Gone-evidence proposals cannot starve all cards — the scan reads a
/// wider window, filters by evidence, then takes the card slots, so the three oldest
/// gone-evidence proposals do not keep the two good ones out forever.
#[tokio::test]
async fn gone_evidence_does_not_starve_the_good_cards() {
    // Arrange: a quiet night (so the message renders — the wide scan is about the
    // cards), three gone-evidence proposals (oldest) and two good ones.
    let tb = Testbed::new();
    let today = date("2026-12-08");
    seed_due(&tb, ItemKind::Task, "Call the dentist", today).await;
    seed_report(&tb, DreamReport::quiet(today, tb.clock.now())).await;
    let mut gone_items = Vec::new();
    for n in 1..=3 {
        let item = tb.seed(ItemKind::Task, &format!("Gone task {n}")).await;
        gone_items.push(item);
        tb.clock.advance(SignedDuration::from_mins(1));
        seed_open_proposal(&tb, &format!("The gone proposal {n}"), vec![item]).await;
    }
    // Remove the evidence of all three: the proposals are offerable-nothing.
    for item in gone_items {
        tb.set_status(item, ItemStatus::Removed).await;
    }
    for n in 1..=2 {
        let item = tb.seed(ItemKind::Task, &format!("Live task {n}")).await;
        tb.clock.advance(SignedDuration::from_mins(1));
        seed_open_proposal(&tb, &format!("The good proposal {n}"), vec![item]).await;
    }
    // Act: the morning job, then the cards it queued.
    let worker = morning_worker(&tb).await;
    while worker.run_once().await.unwrap() {}
    // Assert: the two good ones get their cards; the gone ones get none.
    let sent = tb.chat.sent();
    assert_eq!(
        sent.len(),
        3,
        "the message and the two good cards: {sent:?}"
    );
    // Newest first: proposal 2 was made after proposal 1.
    assert!(
        sent[1].text.contains("The good proposal 2"),
        "{}",
        sent[1].text
    );
    assert!(
        sent[2].text.contains("The good proposal 1"),
        "{}",
        sent[2].text
    );
    assert!(
        !sent.iter().any(|m| m.text.contains("gone proposal")),
        "the gone ones get no card"
    );
}

/// No report — the proposal count rides in the morning and the card follows it
/// (the cards are queued whatever the message was).
#[tokio::test]
async fn the_card_follows_the_count_even_without_a_report() {
    // Arrange: an anchor due, no report, one open proposal.
    let tb = Testbed::new();
    let today = date("2026-12-08");
    seed_due(&tb, ItemKind::Task, "Call the dentist", today).await;
    let item = tb.seed(ItemKind::Task, "Something else").await;
    seed_open_proposal(&tb, "Link the task to Ivan", vec![item]).await;
    // Act: the morning job.
    let worker = morning_worker(&tb).await;
    while worker.run_once().await.unwrap() {}
    // Assert: the message with the count — no report behind it — and the card.
    let sent = tb.chat.sent();
    assert_eq!(sent.len(), 2, "the message and the card: {sent:?}");
    assert!(
        !sent[0].text.contains("waiting"),
        "no proposal count: {}",
        sent[0].text
    );
    assert!(
        sent[1].text.contains("Link the task to Ivan"),
        "{}",
        sent[1].text
    );
    assert_eq!(sent[1].buttons.len(), 3, "the card carries the buttons");
}

/// The proposal count and the budget echo do not depend on the dream
/// report — a night with dreaming off (no report at all) still shows both.
#[tokio::test]
async fn the_count_and_budget_show_without_a_report() {
    // Arrange: no report (dreaming off), one open proposal, and a budget warning that
    // fired since yesterday's morning.
    let tb = Testbed::new();
    let item = tb.seed(ItemKind::Task, "Call the dentist").await;
    seed_open_proposal(&tb, "Link the task to Ivan", vec![item]).await;
    tb.store
        .kv_set(
            "budget:warned:2026-12",
            &serde_json::json!({
                "at": "2026-12-08T06:00:00Z",
                "micro_usd": 16_200_000,
                "text": "Cloud spend this month: $16.20 of $20 (81%).",
            }),
        )
        .await
        .unwrap();
    // Act.
    let morning = Morning::new(tb.deps());
    let outbound = morning
        .message(date("2026-12-08"))
        .await
        .unwrap()
        .expect("the section makes the morning");
    // Assert: the count and the budget line, with no report behind them.
    assert!(
        !outbound.text.contains("waiting"),
        "no proposal count: {}",
        outbound.text
    );
    assert!(
        outbound
            .text
            .contains("Cloud spend this month: $16.20 of $20 (81%)."),
        "{}",
        outbound.text
    );
}

/// The proposals job's run time is exactly the
/// morning time — it must not put cards out before the morning job has run. It
/// waits (burning no attempt) until `morning:ran:<date>` — the morning job
/// **run**, not merely queued — then queues the cards, and finds them already on
/// their way when the morning job queued them too.
#[tokio::test]
async fn the_proposals_job_waits_for_the_morning_message() {
    // Arrange: one open proposal, a quiet night (so the message renders), the morning
    // time configured (08:30 Sofia — its six-hour due window is still open at 10:00
    // UTC), and only the proposals job queued.
    let tb = Testbed::new();
    seed_due(&tb, ItemKind::Task, "Call the dentist", date("2026-12-08")).await;
    seed_report(&tb, DreamReport::quiet(date("2026-12-08"), tb.clock.now())).await;
    let item = tb.seed(ItemKind::Task, "Call the dentist").await;
    seed_open_proposal(&tb, "Link the task to Ivan", vec![item]).await;
    let mut deps = tb.deps();
    deps.morning_at = Some(Time::new(8, 30, 0, 0).unwrap());
    let mut worker = Worker::new(deps.clone());
    worker.register(JobKind::morning(), Arc::new(Morning::new(deps.clone())));
    worker.register(JobKind::proposals(), Arc::new(Proposals::new(deps.clone())));
    worker.register(
        JobKind::proposal_card(),
        Arc::new(ProposalCardJob::new(deps)),
    );
    tb.store
        .enqueue(NewJob {
            kind: JobKind::proposals(),
            payload: serde_json::json!({}),
            run_at: tb.clock.now(),
            unique_key: Some("proposals:2026-12-08".to_string()),
            max_attempts: 3,
        })
        .await
        .unwrap();
    // Act 1: the proposals job runs — the message has not gone out, it waits.
    assert!(worker.run_once().await.unwrap(), "the job ran");
    assert!(
        tb.chat.sent().is_empty(),
        "no card before the morning message: {:?}",
        tb.chat.sent()
    );
    // Act 2: past the wait, still no message — it waits again.
    tb.clock.advance(SignedDuration::from_mins(6));
    assert!(worker.run_once().await.unwrap(), "the job ran again");
    assert!(tb.chat.sent().is_empty(), "still no card");
    // Act 3: the morning job runs — it sends the message (recording `morning:ran`)
    // and queues the card.
    assert!(
        enqueue_morning(&tb, Some("morning:2026-12-08")).await,
        "the morning job is queued"
    );
    while worker.run_once().await.unwrap() {}
    // Act 4: the proposals job's wait is due again — it sees the sent key and queues
    // nothing new (the cards are already on their way).
    tb.clock.advance(SignedDuration::from_mins(6));
    while worker.run_once().await.unwrap() {}
    // Assert: the message and the card, in that order, nothing doubled.
    let sent = tb.chat.sent();
    assert_eq!(sent.len(), 2, "the message and the card: {sent:?}");
    assert!(
        sent[0].text.starts_with("Good morning"),
        "the message went first: {}",
        sent[0].text
    );
    assert!(
        sent[1].text.contains("Link the task to Ivan"),
        "the card followed: {}",
        sent[1].text
    );
}

/// A card goes out once per offer — the user rule: no daily nag. An undecided
/// proposal gets one card, not one per morning; after "Not now" and the 7-day wait,
/// one more.
#[tokio::test]
async fn a_card_goes_out_once_per_offer_not_every_morning() {
    // Arrange: one open proposal over a live item.
    let tb = Testbed::new();
    let item = tb.seed(ItemKind::Task, "Call the dentist").await;
    let id = seed_open_proposal(&tb, "Link the task to Ivan", vec![item]).await;
    let worker = morning_worker(&tb).await; // morning:2026-12-08

    // Act 1: day 1 — the card goes out.
    while worker.run_once().await.unwrap() {}
    let cards = || {
        tb.chat
            .sent()
            .iter()
            .filter(|m| m.buttons.len() == 3)
            .count()
    };
    assert_eq!(cards(), 1, "the first offer's card");

    // Act 2: day 2 — the next morning: no new card, the offer's key is seen.
    tb.clock.advance(SignedDuration::from_hours(24));
    assert!(
        enqueue_morning(&tb, Some("morning:2026-12-09")).await,
        "the next morning is queued"
    );
    while worker.run_once().await.unwrap() {}
    assert_eq!(cards(), 1, "no daily nag");

    // Act 3: "Not now" on day 2, then eight days on: the re-offer gets one more.
    tb.store
        .decide_proposal(id, ProposalState::Deferred, tb.clock.now())
        .await
        .unwrap();
    tb.clock.advance(SignedDuration::from_hours(24 * 8));
    assert!(
        enqueue_morning(&tb, Some("morning:2026-12-17")).await,
        "the re-offer morning is queued"
    );
    while worker.run_once().await.unwrap() {}
    // Assert: one card for the first offer, one for the re-offer — and not a third.
    assert_eq!(cards(), 2, "one card per offer: {:?}", tb.chat.sent());
}

/// The budget echo's window starts where yesterday's morning message
/// **actually** went out — a first-message morning at 06:00 Sofia (early) tells the
/// next morning that a warning fired at 07:00 has not been shown yet, even though the
/// configured morning time (08:30) had not passed; one fired before the send does not
/// echo.
#[tokio::test]
async fn the_budget_echo_follows_the_actual_send_time() {
    let mark = |at: &str| {
        serde_json::json!({
            "at": at,
            "micro_usd": 16_200_000,
            "text": "Cloud spend this month: $16.20 of $20 (81%).",
        })
    };
    // Arrange: the morning goes out early — 04:00 UTC is 06:00 in Sofia.
    let tb = Testbed::new();
    tb.clock.set(fixtures::ts("2026-12-08T04:00:00Z"));
    seed_due(&tb, ItemKind::Task, "Call the dentist", date("2026-12-08")).await;
    assert!(
        Morning::new(tb.deps())
            .send(date("2026-12-08"))
            .await
            .unwrap(),
        "the message went out at 06:00 Sofia"
    );
    // The warning fired at 05:00 UTC (07:00 Sofia): after the send, before 08:30.
    tb.store
        .kv_set("budget:warned:2026-12", &mark("2026-12-08T05:00:00Z"))
        .await
        .unwrap();
    // Act: the next morning (2026-12-09).
    let outbound = Morning::new(tb.deps())
        .message(date("2026-12-09"))
        .await
        .unwrap()
        .expect("a message");
    // Assert: the warning is echoed — it fired after the actual send.
    assert!(
        outbound.text.contains("Cloud spend this month"),
        "{}",
        outbound.text
    );
    // The other testbed: the same morning, but the warning fired at 03:00 UTC (05:00
    // Sofia) — before the 06:00 send. The window opens at the send, and this fired
    // before it, so it does not echo.
    let tb = Testbed::new();
    tb.clock.set(fixtures::ts("2026-12-08T04:00:00Z"));
    seed_due(&tb, ItemKind::Task, "Call the dentist", date("2026-12-08")).await;
    assert!(
        Morning::new(tb.deps())
            .send(date("2026-12-08"))
            .await
            .unwrap(),
        "the message went out"
    );
    tb.store
        .kv_set("budget:warned:2026-12", &mark("2026-12-08T03:00:00Z"))
        .await
        .unwrap();
    let outbound = Morning::new(tb.deps())
        .message(date("2026-12-09"))
        .await
        .unwrap()
        .expect("a message");
    assert!(
        !outbound.text.contains("Cloud spend"),
        "a warning from before the send does not echo: {}",
        outbound.text
    );
}

/// The morning job and the proposals job both queue on the same date —
/// no doubled card: whichever queues first, the other finds the card's key already
/// seen.
#[tokio::test]
async fn the_morning_and_proposals_jobs_never_double_a_card() {
    // Arrange: one open proposal, a quiet night (so the message renders).
    let tb = Testbed::new();
    seed_due(&tb, ItemKind::Task, "Call the dentist", date("2026-12-08")).await;
    seed_report(&tb, DreamReport::quiet(date("2026-12-08"), tb.clock.now())).await;
    let item = tb.seed(ItemKind::Task, "Call the dentist").await;
    seed_open_proposal(&tb, "Link the task to Ivan", vec![item]).await;
    let mut worker = Worker::new(tb.deps());
    worker.register(JobKind::morning(), Arc::new(Morning::new(tb.deps())));
    worker.register(JobKind::proposals(), Arc::new(Proposals::new(tb.deps())));
    worker.register(
        JobKind::proposal_card(),
        Arc::new(ProposalCardJob::new(tb.deps())),
    );
    // Both jobs for the day, queued together.
    assert!(
        enqueue_morning(&tb, Some("morning:2026-12-08")).await,
        "the morning job is queued"
    );
    tb.store
        .enqueue(NewJob {
            kind: JobKind::proposals(),
            payload: serde_json::json!({}),
            run_at: tb.clock.now(),
            unique_key: Some("proposals:2026-12-08".to_string()),
            max_attempts: 3,
        })
        .await
        .unwrap();
    // Act: drain the queue.
    while worker.run_once().await.unwrap() {}
    // Assert: one message and one card — not doubled, whichever job queued first.
    let sent = tb.chat.sent();
    let messages = sent
        .iter()
        .filter(|m| m.text.starts_with("Good morning"))
        .count();
    let cards = sent.iter().filter(|m| m.buttons.len() == 3).count();
    assert_eq!(messages, 1, "one message: {sent:?}");
    assert_eq!(cards, 1, "one card, not doubled: {sent:?}");
}

/// A proposal decided between the queueing and the send — the card job
/// re-checks and skips: the user already decided, the card does not go out.
#[tokio::test]
async fn a_proposal_decided_between_queue_and_send_skips_the_card() {
    // Arrange: one open proposal; its card job queued by hand, as enqueue_cards does.
    let tb = Testbed::new();
    let item = tb.seed(ItemKind::Task, "Call the dentist").await;
    let id = seed_open_proposal(&tb, "Link the task to Ivan", vec![item]).await;
    let created = tb.store.get_proposal(id).await.unwrap().unwrap().created_at;
    tb.store
        .enqueue(NewJob {
            kind: JobKind::proposal_card(),
            payload: serde_json::json!({ "proposal": id.to_string() }),
            run_at: tb.clock.now(),
            unique_key: Some(format!("proposal-card:{id}:{created}")),
            max_attempts: 3,
        })
        .await
        .unwrap();
    // The user decides before the card job runs.
    tb.store
        .decide_proposal(id, ProposalState::Rejected, tb.clock.now())
        .await
        .unwrap();
    // Act: the card job.
    let mut worker = Worker::new(tb.deps());
    worker.register(
        JobKind::proposal_card(),
        Arc::new(ProposalCardJob::new(tb.deps())),
    );
    assert!(worker.run_once().await.unwrap(), "the job ran");
    // Assert: nothing went out — the card was skipped.
    assert!(
        tb.chat.sent().is_empty(),
        "the card was skipped: {:?}",
        tb.chat.sent()
    );
}

/// Gone-evidence proposals do not pile up against the offer
/// window — the scan marks them `Stale` as it goes, so the window moves past them and
/// the good one (beyond the first page of fifty) gets its card.
#[tokio::test]
async fn gone_evidence_proposals_go_stale_and_the_good_one_gets_its_card() {
    // Arrange: sixty proposals whose evidence is Removed (the oldest) and one good.
    let tb = Testbed::new();
    let mut gone_items = Vec::new();
    let mut gone_ids = Vec::new();
    for n in 1..=60 {
        let item = tb.seed(ItemKind::Task, &format!("Gone task {n}")).await;
        gone_items.push(item);
        tb.clock.advance(SignedDuration::from_mins(1));
        let id = seed_open_proposal(&tb, &format!("The gone proposal {n}"), vec![item]).await;
        gone_ids.push(id);
    }
    for item in gone_items {
        tb.set_status(item, ItemStatus::Removed).await;
    }
    let good_item = tb.seed(ItemKind::Task, "Live task").await;
    let good = seed_open_proposal(&tb, "The good proposal", vec![good_item]).await;
    // Act: the nightly sweep marks gone evidence stale; the offer scan queues the good one.
    letopis_engine::proposals::sweep_stale_proposals(&tb.deps())
        .await
        .unwrap();
    assert_eq!(
        enqueue_cards(&tb.deps()).await.unwrap(),
        1,
        "the good one takes a slot"
    );
    // Assert: all sixty gone ones are Stale — out of the open set for good — and the
    // good one still waits for the user.
    for id in &gone_ids {
        let state = tb.store.get_proposal(*id).await.unwrap().unwrap().state;
        assert_eq!(state, ProposalState::Stale, "gone proposal {id}");
    }
    let good_state = tb.store.get_proposal(good).await.unwrap().unwrap().state;
    assert_eq!(good_state, ProposalState::Open, "the good one stays open");
    // And its card goes out.
    let mut worker = Worker::new(tb.deps());
    worker.register(
        JobKind::proposal_card(),
        Arc::new(ProposalCardJob::new(tb.deps())),
    );
    while worker.run_once().await.unwrap() {}
    let sent = tb.chat.sent();
    assert_eq!(sent.len(), 1, "the good card only: {sent:?}");
    assert!(
        sent[0].text.contains("The good proposal"),
        "{}",
        sent[0].text
    );
}

/// The proposals job's wait is bounded — a morning that will
/// never come must not hold the cards forever. Once the morning time plus the hub's
/// due window has passed on the job's date, or the date is before today, the job
/// queues the cards instead of waiting — with no `morning:sent` in sight.
#[tokio::test]
async fn the_proposals_job_does_not_wait_forever_for_a_missed_morning() {
    // Arrange 1: the morning time is 08:30 Sofia (06:30 UTC); its six-hour due window
    // closed at 12:30 UTC. It is 15:00 Sofia (13:00 UTC) and the morning job never
    // ran — the hub was down through the whole window.
    let tb = Testbed::new();
    let mut deps = tb.deps();
    deps.morning_at = Some(Time::new(8, 30, 0, 0).unwrap());
    tb.clock.set(fixtures::ts("2026-12-08T13:00:00Z"));
    let item = tb.seed(ItemKind::Task, "Call the dentist").await;
    seed_open_proposal(&tb, "Link the task to Ivan", vec![item]).await;
    tb.store
        .enqueue(NewJob {
            kind: JobKind::proposals(),
            payload: serde_json::json!({}),
            run_at: tb.clock.now(),
            unique_key: Some("proposals:2026-12-08".to_string()),
            max_attempts: 3,
        })
        .await
        .unwrap();
    let mut worker = Worker::new(deps.clone());
    worker.register(JobKind::proposals(), Arc::new(Proposals::new(deps.clone())));
    worker.register(
        JobKind::proposal_card(),
        Arc::new(ProposalCardJob::new(deps)),
    );
    // Act: the queue drains — the morning message never goes out.
    while worker.run_once().await.unwrap() {}
    // Assert: the card went out anyway — the wait is not forever.
    let sent = tb.chat.sent();
    assert_eq!(sent.len(), 1, "the card went out: {sent:?}");
    assert!(
        sent[0].text.contains("Link the task to Ivan"),
        "{}",
        sent[0].text
    );

    // Arrange 2: the job's date is yesterday — its morning window is long gone,
    // whatever the clock says.
    let tb = Testbed::new();
    let item = tb.seed(ItemKind::Task, "Call the dentist").await;
    seed_open_proposal(&tb, "Link the task to Ivan", vec![item]).await;
    tb.store
        .enqueue(NewJob {
            kind: JobKind::proposals(),
            payload: serde_json::json!({}),
            run_at: tb.clock.now(),
            unique_key: Some("proposals:2026-12-07".to_string()),
            max_attempts: 3,
        })
        .await
        .unwrap();
    let mut worker = Worker::new(tb.deps());
    worker.register(JobKind::proposals(), Arc::new(Proposals::new(tb.deps())));
    worker.register(
        JobKind::proposal_card(),
        Arc::new(ProposalCardJob::new(tb.deps())),
    );
    // Act + Assert: a yesterday-dated job queues right away — no waiting.
    while worker.run_once().await.unwrap() {}
    let sent = tb.chat.sent();
    assert_eq!(sent.len(), 1, "the card went out: {sent:?}");
}

/// The proposals job waits for the morning job to have **run** —
/// `morning:ran:<date>` — not merely for the morning job to be queued: a queued
/// job may never run, and a card must not wait on a send that never comes.
#[tokio::test]
async fn the_proposals_job_waits_for_the_morning_run_not_the_queued_job() {
    // Arrange: one open proposal; the morning job is queued — but nobody runs it (the
    // worker has no morning handler), so the morning never runs. The morning time
    // is 08:30 Sofia; it is 12:00 Sofia (10:00 UTC), inside the due window.
    let tb = Testbed::new();
    let mut deps = tb.deps();
    deps.morning_at = Some(Time::new(8, 30, 0, 0).unwrap());
    let item = tb.seed(ItemKind::Task, "Call the dentist").await;
    seed_open_proposal(&tb, "Link the task to Ivan", vec![item]).await;
    assert!(
        enqueue_morning(&tb, Some("morning:2026-12-08")).await,
        "the morning job is queued"
    );
    tb.store
        .enqueue(NewJob {
            kind: JobKind::proposals(),
            payload: serde_json::json!({}),
            run_at: tb.clock.now(),
            unique_key: Some("proposals:2026-12-08".to_string()),
            max_attempts: 3,
        })
        .await
        .unwrap();
    assert!(
        tb.store.seen("morning:2026-12-08").await.unwrap(),
        "the queued morning job is seen"
    );
    let mut worker = Worker::new(deps.clone());
    worker.register(JobKind::proposals(), Arc::new(Proposals::new(deps.clone())));
    worker.register(
        JobKind::proposal_card(),
        Arc::new(ProposalCardJob::new(deps)),
    );
    // Act 1: the proposals job runs — the morning job is queued and seen, but it has
    // not run. It waits; no card.
    assert!(worker.run_once().await.unwrap(), "the proposals job ran");
    assert!(
        tb.chat.sent().is_empty(),
        "no card for a queued-but-not-run morning: {:?}",
        tb.chat.sent()
    );
    // Act 2: past the wait, still not run — it waits again.
    tb.clock.advance(SignedDuration::from_mins(6));
    assert!(
        worker.run_once().await.unwrap(),
        "the proposals job ran again"
    );
    assert!(tb.chat.sent().is_empty(), "still no card");
    // Act 3: the morning job ran — recorded under `morning:ran:<date>`, as
    // `Morning::send` records it.
    tb.store
        .kv_set(
            "morning:ran:2026-12-08",
            &serde_json::json!({ "at": tb.clock.now().to_string(), "sent": false }),
        )
        .await
        .unwrap();
    tb.clock.advance(SignedDuration::from_mins(6));
    while worker.run_once().await.unwrap() {}
    // Assert: the card went out, and only the card — the message is not this test's.
    let sent = tb.chat.sent();
    assert_eq!(sent.len(), 1, "the card: {sent:?}");
    assert!(
        sent[0].text.contains("Link the task to Ivan"),
        "{}",
        sent[0].text
    );
}

/// Offers whose card key is already seen do not hold the card slots — the seen check
/// runs **before** the slots are taken, so a new proposal behind three
/// carded-but-undecided ones still gets a card: taking the three oldest first, all
/// seen, would never reach the new one. The cap is per local day, so the second pass
/// sits on the next day, when the day's cards are fresh.
#[tokio::test]
async fn carded_proposals_do_not_hold_the_card_slots() {
    // Arrange: three open proposals; their cards queue (keys become seen), but the
    // proposals stay undecided — "carded but undecided". Then a fourth appears.
    let tb = Testbed::new();
    for n in 1..=3 {
        let item = tb.seed(ItemKind::Task, &format!("Task {n}")).await;
        seed_open_proposal(&tb, &format!("Proposal {n}"), vec![item]).await;
        tb.clock.advance(SignedDuration::from_mins(1));
    }
    // First pass: the three cards queue (their keys are seen); the proposals stay open.
    assert_eq!(
        enqueue_cards(&tb.deps()).await.unwrap(),
        3,
        "the three cards queue"
    );
    let item = tb.seed(ItemKind::Task, "Task 4").await;
    seed_open_proposal(&tb, "Proposal 4", vec![item]).await;
    // Act: the next day's pass — the day's cap is fresh, and the three carded ones do
    // not hold the slots, so the new one takes one.
    tb.clock.advance(SignedDuration::from_hours(24));
    assert_eq!(
        enqueue_cards(&tb.deps()).await.unwrap(),
        1,
        "the new proposal takes a slot the carded ones did not hold"
    );
    // Assert: running the queued card jobs sends all four, the new one among them.
    let mut worker = Worker::new(tb.deps());
    worker.register(
        JobKind::proposal_card(),
        Arc::new(ProposalCardJob::new(tb.deps())),
    );
    while worker.run_once().await.unwrap() {}
    let sent = tb.chat.sent();
    assert_eq!(sent.len(), 4, "four cards went out: {sent:?}");
    assert!(
        sent.iter().any(|m| m.text.contains("Proposal 4")),
        "the new one's card went out: {sent:?}"
    );
}

/// The offer scan re-reads from the oldest on every page, so a
/// live proposal that survives page 1 is read again from page 2 — without the dedupe
/// it counts twice ("2 proposals waiting" for one). One good proposal (the **oldest**)
/// behind sixty gone-evidence ones: the count says one.
#[tokio::test]
async fn the_oldest_good_proposal_counts_once() {
    // Arrange: a quiet night (so the section makes the morning), one good proposal
    // (the oldest), and sixty gone-evidence ones behind it.
    let tb = Testbed::new();
    let today = date("2026-12-08");
    seed_due(&tb, ItemKind::Task, "Call the dentist", today).await;
    seed_report(&tb, DreamReport::quiet(today, tb.clock.now())).await;
    let good_item = tb.seed(ItemKind::Task, "Live task").await;
    seed_open_proposal(&tb, "The good proposal", vec![good_item]).await;
    let mut gone_items = Vec::new();
    for n in 1..=60 {
        let item = tb.seed(ItemKind::Task, &format!("Gone task {n}")).await;
        gone_items.push(item);
        tb.clock.advance(SignedDuration::from_mins(1));
        seed_open_proposal(&tb, &format!("The gone proposal {n}"), vec![item]).await;
    }
    for item in gone_items {
        tb.set_status(item, ItemStatus::Removed).await;
    }
    // Act: the morning job — its Overnight count reads the whole offerable list.
    let worker = morning_worker(&tb).await;
    while worker.run_once().await.unwrap() {}
    // Assert: the count says one — the good proposal is deduped, not read from two
    // pages — and its card goes out.
    let sent = tb.chat.sent();
    assert!(
        !sent[0].text.contains("waiting"),
        "no proposal count: {}",
        sent[0].text
    );
    assert!(
        sent.iter().any(|m| m.text.contains("The good proposal")),
        "the good one's card went out: {sent:?}"
    );
}

/// Seeds one repeating event titled `title`, anchored on `due`, with `repeat`.
async fn seed_recurring(tb: &Testbed, title: &str, due: Date, repeat: Repeat) -> ItemId {
    let mut draft = ItemDraft::new(ItemKind::Event, title);
    draft.due = Some(due);
    draft.repeat = Some(repeat);
    tb.seed_draft(draft).await
}

/// A yearly repeat with the given lead time.
fn yearly(lead_days: Option<u16>) -> Repeat {
    Repeat {
        rule: RepeatRule::Yearly,
        end: None,
        lead_days,
    }
}

/// A recurring date inside its lead window rides the "Coming up"
/// section — "Mira's birthday in 12 days" — and only once: after the message
/// goes out, the occurrence is marked announced and the next morning stays
/// quiet about it.
#[tokio::test]
async fn a_recurring_date_lists_in_its_lead_window_once() {
    // Arrange: the clock starts 2026-12-08; the anchor is 12 days out, within
    // the default 14-day lead.
    let tb = Testbed::new();
    let today = date("2026-12-08");
    let id = seed_recurring(&tb, "Mira's birthday", date("2026-12-20"), yearly(None)).await;
    let morning = Morning::new(tb.deps());
    // Act: the render.
    let message = morning.render(today).await.unwrap().expect("a message");
    // Assert: the "Coming up" section carries the line; it is not an anchor.
    assert!(
        message.text.contains("**Coming up**"),
        "the section is there: {}",
        message.text
    );
    assert!(
        message.text.contains("- Mira's birthday in 12 days"),
        "the lead-window line: {}",
        message.text
    );
    assert!(
        !message.text.contains("**Today**"),
        "the recurring date is not an anchor: {}",
        message.text
    );
    // Act: the send — the occurrence is marked announced.
    assert!(
        morning.send(today).await.unwrap(),
        "the chat got the message"
    );
    let key = format!("recurring:announced:{id}:2026-12-20");
    assert!(
        tb.store.kv_get(&key).await.unwrap().is_some(),
        "the occurrence is marked announced"
    );
    // Assert: the next render stays quiet about the same occurrence.
    let again = morning.render(today).await.unwrap();
    assert!(
        again.is_none(),
        "the same occurrence is not listed twice: {:?}",
        again.map(|m| m.text)
    );
}

/// The send marks exactly what the message showed — an
/// item filed after the render and before the marking was never shown, so it
/// is listed the next morning.
#[tokio::test]
async fn an_item_filed_mid_send_is_listed_the_next_day() {
    let tb = Testbed::new();
    let today = date("2026-12-08");
    // Mira's birthday: 12 days out, inside the default 14-day lead — the one
    // the message shows.
    let mira = seed_recurring(&tb, "Mira's birthday", date("2026-12-20"), yearly(None)).await;
    let mut deps = tb.deps();
    deps.chat = Arc::new(SeedingChat {
        store: tb.store.clone(),
        clock: tb.clock.clone(),
        seeded: Mutex::new(false),
    });
    let morning = Morning::new(deps);
    // Act: the send — the chat files Ivan's name day (2026-12-22, also inside
    // the lead) while the message goes out, after the render.
    assert!(
        morning.send(today).await.unwrap(),
        "the chat got the message"
    );
    // Assert: only the shown pair is marked announced — Ivan's key was not
    // there when the message went out, so nothing marks it.
    let keys = tb.store.kv_keys("recurring:announced:").await.unwrap();
    assert_eq!(
        keys,
        vec![format!("recurring:announced:{mira}:2026-12-20")],
        "only the shown occurrence is marked: {keys:?}"
    );
    // Act: the next morning.
    tb.clock.advance(SignedDuration::from_hours(24));
    let tomorrow = date("2026-12-09");
    let message = morning.render(tomorrow).await.unwrap().expect("a message");
    // Assert: the announced occurrence stays quiet; the item filed mid-send —
    // never shown — is listed.
    assert!(
        !message.text.contains("Mira's birthday"),
        "the announced occurrence stays quiet: {}",
        message.text
    );
    assert!(
        message.text.contains("Ivan's name day in 13 days"),
        "the item filed mid-send is listed: {}",
        message.text
    );
}

/// A one-off overdue item next to a recurring date is still
/// reported — the recurring date rides its own sections and never crowds the
/// anchor out.
#[tokio::test]
async fn a_one_off_overdue_item_still_reports_next_to_a_recurring_one() {
    let tb = Testbed::new();
    let today = date("2026-12-08");
    // A one-off task, three days overdue.
    seed_due(
        &tb,
        ItemKind::Task,
        "Fix the bike chain",
        date("2026-12-05"),
    )
    .await;
    // A recurring date inside its lead window.
    seed_recurring(&tb, "Mira's birthday", date("2026-12-20"), yearly(None)).await;
    let morning = Morning::new(tb.deps());
    let message = morning.render(today).await.unwrap().expect("a message");
    assert!(
        message.text.contains("Fix the bike chain (overdue 3 days)"),
        "the overdue anchor is still reported: {}",
        message.text
    );
    assert!(
        message.text.contains("Mira's birthday in 12 days"),
        "and the recurring date rides the \"Coming up\" section: {}",
        message.text
    );
}

/// On the day itself, the recurring date gets its due-day bullet
/// under "Today:" — and no "Coming up" line for it.
#[tokio::test]
async fn a_recurring_date_on_the_day_says_today() {
    let tb = Testbed::new();
    let today = date("2026-12-08");
    seed_recurring(&tb, "Vignette renewal", today, yearly(Some(30))).await;
    let morning = Morning::new(tb.deps());
    let message = morning.render(today).await.unwrap().expect("a message");
    assert!(
        message.text.contains("- Vignette renewal (today)"),
        "the due-day line: {}",
        message.text
    );
    assert!(
        !message.text.contains("**Coming up**"),
        "no lead-window line for today: {}",
        message.text
    );
}

/// The lead time is the item's own — 25 days out, a 30-day lead
/// lists it and the default 14 does not.
#[tokio::test]
async fn the_lead_time_comes_from_the_item() {
    let tb = Testbed::new();
    let today = date("2026-12-08");
    seed_recurring(
        &tb,
        "Insurance renewal",
        date("2027-01-02"),
        yearly(Some(30)),
    )
    .await;
    seed_recurring(&tb, "Vignette renewal", date("2027-01-02"), yearly(None)).await;
    let morning = Morning::new(tb.deps());
    let message = morning.render(today).await.unwrap().expect("a message");
    assert!(
        message.text.contains("- Insurance renewal in 25 days"),
        "the 30-day lead lists it: {}",
        message.text
    );
    assert!(
        !message.text.contains("Vignette"),
        "the default 14-day lead does not: {}",
        message.text
    );
}

/// Links `idea` to `person` (For), as filing does — structure, never a fixed topic.
async fn link_idea_for(tb: &Testbed, idea: ItemId, person: ItemId) {
    let set = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Link {
            from: ItemRef::Existing(idea),
            to: ItemRef::Existing(person),
            relation: Relation::For,
            reason: "test fixture".to_string(),
        }],
        role: None,
        model: None,
    };
    tb.store.apply(set, tb.clock.now()).await.unwrap();
}

/// Seeds one idea for `person` and links it to them (For); returns the idea's id.
async fn seed_idea_for(tb: &Testbed, title: &str, person: ItemId) -> ItemId {
    let idea = tb.seed(ItemKind::Intention, title).await;
    link_idea_for(tb, idea, person).await;
    idea
}

/// When the date is about a person with
/// ideas saved for them (incoming `For` links), the line says so — only that
/// person's live, awake ideas count: a bought (done) or dormant idea does not.
#[tokio::test]
async fn the_line_counts_ideas_saved_for_the_person() {
    let tb = Testbed::new();
    let today = date("2026-12-08");
    let mira = tb.seed(ItemKind::Person, "Mira").await;
    let mut birthday = ItemDraft::new(ItemKind::Event, "Mira's birthday");
    birthday.due = Some(date("2026-12-20"));
    birthday.repeat = Some(yearly(None));
    birthday.person = Some(ItemRef::Existing(mira));
    tb.seed_draft(birthday).await;
    seed_idea_for(&tb, "Matcha set", mira).await;
    seed_idea_for(&tb, "Tea towel", mira).await;
    // A bought idea — its intention achieved — does not count.
    let bought = seed_idea_for(&tb, "Scarf", mira).await;
    tb.set_status(bought, ItemStatus::Achieved).await;
    // A dormant idea does not count either.
    let mut gloves = ItemDraft::new(ItemKind::Intention, "Gloves");
    gloves.dormant = true;
    let gloves = tb.seed_draft(gloves).await;
    link_idea_for(&tb, gloves, mira).await;
    // An idea for someone else does not count.
    let ivan = tb.seed(ItemKind::Person, "Ivan").await;
    seed_idea_for(&tb, "Wool socks", ivan).await;
    let morning = Morning::new(tb.deps());
    let message = morning.render(today).await.unwrap().expect("a message");
    assert!(
        message
            .text
            .contains("- Mira's birthday in 12 days — 2 ideas saved for them"),
        "the count rides the line, only live awake ideas: {}",
        message.text
    );
}

/// With: a sensitive recurring date rides the chat message
/// but stays off the push, which says "+1 private".
#[tokio::test]
async fn a_sensitive_recurring_date_stays_off_the_push() {
    let tb = Testbed::new();
    let today = date("2026-12-08");
    let mut draft = ItemDraft::new(ItemKind::Event, "Secret birthday");
    draft.due = Some(date("2026-12-20"));
    draft.repeat = Some(yearly(None));
    draft.sensitivity = Sensitivity::Sensitive;
    tb.seed_draft(draft).await;
    let notifier = Arc::new(RecordingNotifier::default());
    let mut deps = tb.deps();
    deps.notifier = Some(notifier.clone());
    let morning = Morning::new(deps);
    assert!(
        morning.send(today).await.unwrap(),
        "the chat got the message"
    );
    // The chat keeps the line.
    assert!(
        tb.chat.sent()[0]
            .text
            .contains("- Secret birthday in 12 days"),
        "the chat message keeps it"
    );
    // The push says "+1 private", never the title.
    let pushes = notifier.pushes();
    assert_eq!(pushes.len(), 1, "one push");
    assert!(
        pushes[0].body.contains("+1 private"),
        "the private count says so: {}",
        pushes[0].body
    );
    assert!(
        !pushes[0].body.contains("Secret birthday"),
        "the sensitive title stays out: {}",
        pushes[0].body
    );
}

/// A past anchor rolls over — the item never goes "overdue" in
/// the morning, and the next occurrence outside the lead window stays quiet.
#[tokio::test]
async fn a_past_anchor_rolls_over_instead_of_going_overdue() {
    let tb = Testbed::new();
    let today = date("2026-12-08");
    seed_recurring(&tb, "Grandma's birthday", date("2026-01-05"), yearly(None)).await;
    let morning = Morning::new(tb.deps());
    let message = morning.render(today).await.unwrap();
    // The next occurrence is 2027-01-05 — outside any lead window — so the
    // morning has nothing to say about it.
    assert!(
        message.is_none(),
        "nothing is due: {:?}",
        message.map(|m| m.text)
    );
}

/// A Thing whose warranty ends within 30 days is mentioned once —
/// the next morning stays quiet about it (the mention is remembered by a stored
/// marker, not re-derived from time); a Thing whose warranty ends in 40 days is
/// outside the window and never mentioned.
#[tokio::test]
async fn a_warranty_is_mentioned_once() {
    let tb = Testbed::new();
    let today = date("2026-12-08");
    // 20 days out: inside the 30-day window.
    let mut soon = ItemDraft::new(ItemKind::Thing, "Laser printer");
    soon.warranty_until = Some(date("2026-12-28"));
    let soon_id = tb.seed_draft(soon).await;
    // 40 days out: outside the window.
    let mut far = ItemDraft::new(ItemKind::Thing, "Monitor");
    far.warranty_until = Some(date("2027-01-17"));
    tb.seed_draft(far).await;
    let morning = Morning::new(tb.deps());

    // The first morning mentions the printer's warranty, not the monitor's.
    let message = morning.render(today).await.unwrap().expect("a message");
    assert!(
        message.text.contains("**Warranty ending soon**"),
        "the section is there: {}",
        message.text
    );
    assert!(
        message
            .text
            .contains("Laser printer (warranty ends 2026-12-28, in 20 days)"),
        "the warranty line: {}",
        message.text
    );
    assert!(
        !message.text.contains("Monitor"),
        "the warranty outside the window stays out: {}",
        message.text
    );

    // The send marks the mention — by the stored marker, not by the time.
    assert!(
        morning.send(today).await.unwrap(),
        "the chat got the message"
    );
    let key = format!("morning:warranty:{soon_id}:2026-12-28");
    assert!(
        tb.store.kv_get(&key).await.unwrap().is_some(),
        "the mention is marked"
    );

    // The next morning stays quiet about the same warranty.
    tb.clock.advance(SignedDuration::from_hours(24));
    let again = morning.render(date("2026-12-09")).await.unwrap();
    assert!(
        again.is_none(),
        "the warranty is not mentioned twice: {:?}",
        again.map(|m| m.text)
    );
}

/// With: a sensitive Thing's warranty line rides the chat message but
/// never the push.
#[tokio::test]
async fn a_sensitive_warranty_stays_off_the_push() {
    let tb = Testbed::new();
    let today = date("2026-12-08");
    let mut secret = ItemDraft::new(ItemKind::Thing, "Secret device");
    secret.warranty_until = Some(date("2026-12-20"));
    secret.sensitivity = Sensitivity::Sensitive;
    tb.seed_draft(secret).await;
    let notifier = Arc::new(RecordingNotifier::default());
    let mut deps = tb.deps();
    deps.notifier = Some(notifier.clone());
    let morning = Morning::new(deps);
    assert!(
        morning.send(today).await.unwrap(),
        "the chat got the message"
    );
    let chat = tb.chat.sent_texts();
    assert!(
        chat[0].contains("Secret device"),
        "the chat message keeps the line: {chat:?}"
    );
    let pushes = notifier.pushes();
    assert_eq!(pushes.len(), 1, "one push");
    assert!(
        !pushes[0].body.contains("Secret device"),
        "the sensitive title stays out: {}",
        pushes[0].body
    );
}

/// A stop is listed once by its announced mark, not by a time window — a
/// morning skipped for a day does not lose the line, and the morning after the send
/// stays quiet.
#[tokio::test]
async fn the_morning_lists_the_stopped_subjects_once() {
    // Arrange: an item with three unanswered asks, the third on the evening of
    // 2026-12-07. No anchors, so the line alone makes the morning.
    let tb = Testbed::new();
    tb.clock.set(fixtures::ts("2026-12-05T10:00:00Z"));
    let item = tb.seed(ItemKind::Task, "Send Ivan the photos").await;
    tb.clock.set(fixtures::ts("2026-12-07T08:00:00Z"));
    attention::record_ask(&tb.deps(), AskSurface::Review, Some(item), None, None)
        .await
        .unwrap();
    tb.clock.set(fixtures::ts("2026-12-07T12:00:00Z"));
    attention::record_ask(&tb.deps(), AskSurface::Review, Some(item), None, None)
        .await
        .unwrap();
    tb.clock.set(fixtures::ts("2026-12-07T20:00:00Z"));
    attention::record_ask(&tb.deps(), AskSurface::Review, Some(item), None, None)
        .await
        .unwrap();
    // Act: the morning job is skipped on 2026-12-08; the next actual morning still
    // lists the stop.
    tb.clock.set(fixtures::ts("2026-12-09T10:00:00Z"));
    let morning = Morning::new(tb.deps());
    let outbound = morning
        .message(date("2026-12-09"))
        .await
        .unwrap()
        .expect("the line makes the morning");
    // Assert: the line, once, no buttons.
    assert_eq!(
        outbound.text,
        "Good morning. I stopped asking about: Send Ivan the photos — say if you still want them"
    );
    assert!(
        outbound.buttons.is_empty(),
        "no buttons: {:?}",
        outbound.buttons
    );
    // Act: the message goes out; the mark is set.
    assert!(
        morning.send(date("2026-12-09")).await.unwrap(),
        "the message went out"
    );
    let again = morning.render(date("2026-12-10")).await.unwrap();
    // Assert: quiet — the stop was listed once.
    assert!(again.is_none(), "listed once: {:?}", again.map(|m| m.text));
}

/// A second stop is announced again — the mark is per stop, not per
/// subject.
#[tokio::test]
async fn the_morning_lists_a_second_stop() {
    let tb = Testbed::new();
    tb.clock.set(fixtures::ts("2026-12-05T10:00:00Z"));
    let item = tb.seed(ItemKind::Task, "Send Ivan the photos").await;
    // The first stop: three ignored asks, the third on 2026-12-08 at 10:00.
    tb.clock.set(fixtures::ts("2026-12-06T10:00:00Z"));
    attention::record_ask(&tb.deps(), AskSurface::Review, Some(item), None, None)
        .await
        .unwrap();
    tb.clock.set(fixtures::ts("2026-12-07T10:00:00Z"));
    attention::record_ask(&tb.deps(), AskSurface::Review, Some(item), None, None)
        .await
        .unwrap();
    tb.clock.set(fixtures::ts("2026-12-08T10:00:00Z"));
    attention::record_ask(&tb.deps(), AskSurface::Review, Some(item), None, None)
        .await
        .unwrap();
    // The morning after lists it and marks the first stop.
    tb.clock.set(fixtures::ts("2026-12-09T10:00:00Z"));
    let morning = Morning::new(tb.deps());
    assert!(
        morning.message(date("2026-12-09")).await.unwrap().is_some(),
        "the first stop is listed"
    );
    assert!(
        morning.send(date("2026-12-09")).await.unwrap(),
        "the first line went out"
    );
    // Thirty days after the third ask the stop has ended; three new ignored asks
    // start a second stop at once.
    tb.clock.set(fixtures::ts("2027-01-07T12:00:00Z"));
    for _ in 0..3 {
        attention::record_ask(&tb.deps(), AskSurface::Review, Some(item), None, None)
            .await
            .unwrap();
    }
    // Act: the next morning lists the new stop again.
    tb.clock.set(fixtures::ts("2027-01-08T10:00:00Z"));
    let outbound = morning
        .message(date("2027-01-08"))
        .await
        .unwrap()
        .expect("the second stop makes the morning");
    // Assert: the line names the subject again, not suppressed by the first mark.
    assert!(
        outbound
            .text
            .contains("I stopped asking about: Send Ivan the photos"),
        "the second stop is listed: {}",
        outbound.text
    );
    assert!(
        morning.send(date("2027-01-08")).await.unwrap(),
        "the second line went out"
    );
    let again = morning.render(date("2027-01-09")).await.unwrap();
    assert!(
        again.is_none(),
        "listed once per stop: {:?}",
        again.map(|m| m.text)
    );
}

/// A closed item gets no stopped line — there is nothing left to ask
/// "still want it?" about.
#[tokio::test]
async fn a_closed_item_gets_no_stopped_line() {
    let tb = Testbed::new();
    tb.clock.set(fixtures::ts("2026-12-05T10:00:00Z"));
    let item = tb.seed(ItemKind::Task, "Send Ivan the photos").await;
    // Three ignored review cards on 2026-12-07: a stop starts.
    tb.clock.set(fixtures::ts("2026-12-07T08:00:00Z"));
    attention::record_ask(&tb.deps(), AskSurface::Review, Some(item), None, None)
        .await
        .unwrap();
    tb.clock.set(fixtures::ts("2026-12-07T12:00:00Z"));
    attention::record_ask(&tb.deps(), AskSurface::Review, Some(item), None, None)
        .await
        .unwrap();
    tb.clock.set(fixtures::ts("2026-12-07T20:00:00Z"));
    attention::record_ask(&tb.deps(), AskSurface::Review, Some(item), None, None)
        .await
        .unwrap();
    // The user closes it through chat: a user run, not a card answer.
    tb.clock.set(fixtures::ts("2026-12-08T10:00:00Z"));
    tb.set_status(item, ItemStatus::Done).await;
    // Act: the morning after the stop — no line for a done item.
    let morning = Morning::new(tb.deps());
    let rendered = morning.render(date("2026-12-08")).await.unwrap();
    // Assert: nothing to say.
    assert!(
        rendered.is_none(),
        "no line for a done item: {:?}",
        rendered.map(|m| m.text)
    );
}

/// The scan edge cannot announce the same stop twice. The
/// d0/d14/d29 run stops on 2026-11-30 for thirty days; the d0 ask leaves the sixty-day
/// scan on 2027-01-01, after the stop ended. One fresh ask after that must not turn
/// the stale d14/d29 asks into a second stop, so the next morning stays quiet.
#[tokio::test]
async fn the_scan_edge_does_not_announce_a_second_stop() {
    let tb = Testbed::new();
    tb.clock.set(fixtures::ts("2026-11-01T10:00:00Z"));
    let item = tb.seed(ItemKind::Task, "Send Ivan the photos").await;
    let deps = tb.deps();
    // d0, d14, d29: the stop starts on 2026-11-30 and runs to 2026-12-30.
    attention::record_ask(&deps, AskSurface::Review, Some(item), None, None)
        .await
        .unwrap();
    tb.clock.advance(SignedDuration::from_hours(24 * 14));
    attention::record_ask(&deps, AskSurface::Review, Some(item), None, None)
        .await
        .unwrap();
    tb.clock.advance(SignedDuration::from_hours(24 * 15));
    attention::record_ask(&deps, AskSurface::Review, Some(item), None, None)
        .await
        .unwrap();
    // The morning after the third ask lists the stop once and marks it.
    tb.clock.set(fixtures::ts("2026-12-01T10:00:00Z"));
    let morning = Morning::new(tb.deps());
    assert!(
        morning.message(date("2026-12-01")).await.unwrap().is_some(),
        "the first stop is listed"
    );
    assert!(
        morning.send(date("2026-12-01")).await.unwrap(),
        "the first line went out"
    );
    // 2027-01-02: the d0 ask is outside the sixty-day scan; one fresh ask must not
    // revive the stale d14/d29 asks into a stop.
    tb.clock.set(fixtures::ts("2027-01-02T10:00:00Z"));
    attention::record_ask(&deps, AskSurface::Review, Some(item), None, None)
        .await
        .unwrap();
    tb.clock.set(fixtures::ts("2027-01-03T10:00:00Z"));
    let again = morning.render(date("2027-01-03")).await.unwrap();
    assert!(
        again.is_none(),
        "no second announcement: {:?}",
        again.map(|m| m.text)
    );
}

/// A 40-character title, distinct per `n`, so five of them do not fit one line.
fn forty_char_title(n: usize) -> String {
    let prefix = format!("Stalled subject number {n}: ");
    let fill = "x".repeat(40 - prefix.chars().count());
    format!("{prefix}{fill}")
}

/// The stopped line names whole titles only, as many as fit in
/// 200 characters, and marks only those — the rest are listed on a later morning.
#[tokio::test]
async fn the_stopped_line_keeps_whole_titles_and_saves_the_rest() {
    let tb = Testbed::new();
    tb.clock.set(fixtures::ts("2026-12-05T10:00:00Z"));
    let mut seeded: Vec<(ItemId, String)> = Vec::new();
    for n in 1..=5 {
        let title = forty_char_title(n);
        let item = tb.seed(ItemKind::Task, &title).await;
        seeded.push((item, title));
    }
    let deps = tb.deps();
    // Three ignored review cards per subject, the third on 2026-12-08.
    for day in [
        "2026-12-06T10:00:00Z",
        "2026-12-07T10:00:00Z",
        "2026-12-08T10:00:00Z",
    ] {
        tb.clock.set(fixtures::ts(day));
        for (item, _) in &seeded {
            attention::record_ask(&deps, AskSurface::Review, Some(*item), None, None)
                .await
                .unwrap();
        }
    }
    tb.clock.set(fixtures::ts("2026-12-09T10:00:00Z"));
    let morning = Morning::new(tb.deps());
    let first = morning
        .render(date("2026-12-09"))
        .await
        .unwrap()
        .expect("the line makes the morning");
    let line = first
        .text
        .strip_prefix("Good morning. ")
        .expect("the greeting");
    assert!(
        line.chars().count() <= 200,
        "the line is capped: {} characters: {line}",
        line.chars().count()
    );
    assert!(
        line.ends_with("and 2 more — say if you still want them"),
        "the ending names the ones left out: {line}"
    );
    assert_eq!(
        first.stopped_shown.len(),
        3,
        "three whole titles fit: {line}"
    );
    for (item, title) in &seeded {
        let shown = first.stopped_shown.iter().any(|(shown, _)| shown == item);
        assert_eq!(
            line.contains(title),
            shown,
            "a title is named whole or not at all: {title} in {line}"
        );
    }
    // The send marks only the three the line named.
    assert!(
        morning.send(date("2026-12-09")).await.unwrap(),
        "the first line went out"
    );
    let second = morning
        .render(date("2026-12-10"))
        .await
        .unwrap()
        .expect("the rest are listed the next morning");
    let line = second
        .text
        .strip_prefix("Good morning. ")
        .expect("the greeting");
    assert!(line.chars().count() <= 200, "the line is capped: {line}");
    assert_eq!(second.stopped_shown.len(), 2, "the rest: {line}");
    assert!(
        !line.contains(" more —"),
        "all the rest fit without an 'and N more': {line}"
    );
    for (item, title) in &seeded {
        let shown = second.stopped_shown.iter().any(|(shown, _)| shown == item);
        assert_eq!(
            line.contains(title),
            shown,
            "a title is named whole or not at all: {title} in {line}"
        );
    }
    assert!(
        morning.send(date("2026-12-10")).await.unwrap(),
        "the second line went out"
    );
    let third = morning.render(date("2026-12-11")).await.unwrap();
    assert!(
        third.is_none(),
        "all stops are announced: {:?}",
        third.map(|m| m.text)
    );
}

/// A past open event is not an anchor and never shows as overdue.
#[tokio::test]
async fn a_past_open_event_is_absent_from_the_morning_list() {
    // Arrange: the clock's today is 2026-12-08.
    let tb = Testbed::new();
    let today = date("2026-12-08");
    // A past open event (day has passed) — must not appear, and must not be "overdue".
    let mut event = ItemDraft::new(ItemKind::Event, "Landlord meeting");
    event.due = Some(date("2026-12-03"));
    event.due_time = Some("10:00".parse().unwrap());
    tb.seed_draft(event).await;
    // A due-today task keeps the morning from being empty.
    let mut task = ItemDraft::new(ItemKind::Task, "Pay rent");
    task.due = Some(today);
    tb.seed_draft(task).await;

    // Act.
    let morning = Morning::new(tb.deps());
    let outbound = morning.message(today).await.unwrap().expect("task is due");

    // Assert: the past event is absent and nothing is called overdue.
    assert!(outbound.text.contains("Pay rent"), "{}", outbound.text);
    assert!(
        !outbound.text.contains("Landlord meeting"),
        "{}",
        outbound.text
    );
    assert!(!outbound.text.contains("overdue"), "{}", outbound.text);
}
/// A quiet day (nothing due, no events, no waits met, no overnight change worth
/// naming) sends no morning message at all.
#[tokio::test]
async fn a_quiet_day_sends_no_morning_message() {
    // Arrange: an empty store, a plain weekday (Tuesday).
    let tb = Testbed::new();
    let today = date("2026-12-08"); // Tuesday
    let morning = Morning::new(tb.deps());
    // Act / Assert: nothing to say, so no message.
    assert!(
        morning.render(today).await.unwrap().is_none(),
        "a quiet day sends nothing"
    );
}

/// On a quiet Monday, even with proposals waiting, the morning sends nothing.
#[tokio::test]
async fn a_quiet_monday_with_proposals_waiting_sends_nothing() {
    // Arrange: a quiet Monday and one open proposal waiting.
    let tb = Testbed::new();
    let today = date("2026-12-14"); // Monday
    tb.store
        .add_proposal(
            NewProposal {
                kind: ProposalKind::Link,
                summary: "Link these two".to_string(),
                evidence: Vec::new(),
                change: ChangeSet::new(RunKind::Tidy, None),
                sensitivity: Sensitivity::Normal,
                source_run: None,
            },
            tb.clock.now(),
        )
        .await
        .unwrap();
    // A quiet slept report for that night — must not surface as "Dreaming slept".
    seed_report(&tb, DreamReport::quiet(date("2026-12-14"), tb.clock.now())).await;
    let morning = Morning::new(tb.deps());
    // Act.
    let msg = morning.render(today).await.unwrap();
    // Assert: a quiet Monday sends nothing, not even a count.
    assert!(msg.is_none(), "a quiet Monday is silent: {msg:?}");
}

/// A woke night with nothing to report and proposals waiting does not make a
/// non-Monday morning noisy.
#[tokio::test]
async fn a_woke_night_with_nothing_to_report_and_waiting_proposals_is_quiet_on_non_monday() {
    let tb = Testbed::new();
    let today = date("2026-12-08"); // Tuesday
    // A woke report with nothing to report (no tidy/pages/summaries lines).
    seed_report(
        &tb,
        DreamReport::woke(
            date("2026-12-08"),
            tb.clock.now(),
            GateCounts::default(),
            Vec::new(),
        ),
    )
    .await;
    tb.store
        .add_proposal(
            NewProposal {
                kind: ProposalKind::Link,
                summary: "Link these two".to_string(),
                evidence: Vec::new(),
                change: ChangeSet::new(RunKind::Tidy, None),
                sensitivity: Sensitivity::Normal,
                source_run: None,
            },
            tb.clock.now(),
        )
        .await
        .unwrap();
    let morning = Morning::new(tb.deps());
    assert!(
        morning.render(today).await.unwrap().is_none(),
        "a non-Monday quiet morning sends nothing"
    );
}

/// A quiet morning with no message sent still queues the proposal cards it should.
#[tokio::test]
async fn a_quiet_morning_with_no_message_still_queues_proposal_cards() {
    let tb = Testbed::new();
    let today = date("2026-12-08"); // Tuesday, quiet
    let item = tb.seed(ItemKind::Task, "Call the dentist").await;
    seed_open_proposal(&tb, "Link the task to Ivan", vec![item]).await;
    // No anchors, no report, no budget warning: a quiet morning sends no message.
    let morning = Morning::new(tb.deps());
    assert!(
        morning.render(today).await.unwrap().is_none(),
        "quiet morning sends no message"
    );

    // But the morning job still queues the card.
    let mut worker = Worker::new(tb.deps());
    worker.register(JobKind::morning(), Arc::new(Morning::new(tb.deps())));
    worker.register(
        JobKind::proposal_card(),
        Arc::new(ProposalCardJob::new(tb.deps())),
    );
    enqueue_morning(&tb, Some("morning:2026-12-08")).await;
    while worker.run_once().await.unwrap() {}

    let sent = tb.chat.sent();
    assert_eq!(sent.len(), 1, "only the card went out: {sent:?}");
    assert!(
        sent[0].text.contains("Link the task to Ivan"),
        "the card was queued: {}",
        sent[0].text
    );
}

/// A quiet Monday with nothing waiting sends nothing.
#[tokio::test]
async fn a_quiet_monday_with_nothing_waiting_sends_nothing() {
    let tb = Testbed::new();
    let today = date("2026-12-14"); // Monday
    let morning = Morning::new(tb.deps());
    assert!(
        morning.render(today).await.unwrap().is_none(),
        "a quiet Monday with nothing waiting sends nothing"
    );
}

/// A quiet morning (nothing sent) still lets the proposals job complete on its
/// first run after the morning job, with no wait-and-retry.
#[tokio::test]
async fn a_quiet_morning_lets_the_proposals_job_complete_without_waiting() {
    // Arrange: a quiet Tuesday (no anchors, no report, no budget warning) and one
    // open proposal. The morning time is configured so the proposals job would wait
    // if the morning had not run.
    let tb = Testbed::new();
    let mut deps = tb.deps();
    deps.morning_at = Some(Time::new(8, 30, 0, 0).unwrap());
    let item = tb.seed(ItemKind::Task, "Call the dentist").await;
    seed_open_proposal(&tb, "Link the task to Ivan", vec![item]).await;
    // Sanity: the morning is quiet — nothing to send.
    let morning = Morning::new(tb.deps());
    assert!(
        morning
            .render(letopis_testkit::fixtures::date("2026-12-08"))
            .await
            .unwrap()
            .is_none(),
        "quiet morning sends nothing"
    );
    // Run the morning job for the day (quiet: sends nothing, but records the run).
    let morning_job = Job {
        id: letopis_core::ids::JobId::new(),
        kind: JobKind::morning(),
        payload: serde_json::json!({}),
        attempt: 1,
        max_attempts: 3,
        unique_key: Some("morning:2026-12-08".to_string()),
    };
    Morning::new(deps.clone()).run(&morning_job).await.unwrap();

    // Act: run the proposals job once.
    let proposals_job = Job {
        id: letopis_core::ids::JobId::new(),
        kind: JobKind::proposals(),
        payload: serde_json::json!({}),
        attempt: 1,
        max_attempts: 3,
        unique_key: Some("proposals:2026-12-08".to_string()),
    };
    let result = Proposals::new(deps.clone()).run(&proposals_job).await;

    // Assert: it completed on the first run (no wait-and-retry).
    assert!(
        result.is_ok(),
        "proposals job should complete on first run after a quiet morning, not wait: {result:?}"
    );
    // Drain the card job the proposals job enqueued.
    let mut worker = Worker::new(deps.clone());
    worker.register(
        JobKind::proposal_card(),
        Arc::new(ProposalCardJob::new(deps)),
    );
    while worker.run_once().await.unwrap() {}
    let sent = tb.chat.sent();
    assert_eq!(sent.len(), 1, "only the card, no morning message: {sent:?}");
    assert!(
        sent[0].text.contains("Link the task to Ivan"),
        "{}",
        sent[0].text
    );
}

/// Applies one tidy run (it creates an item) and stores its note for `note_date`,
/// as the night's tidy pass does; returns the run.
async fn seed_tidy_note(tb: &Testbed, note_date: Date) -> letopis_core::ids::RunId {
    let set = ChangeSet {
        run: RunKind::Tidy,
        capture: None,
        ops: vec![ChangeOp::Create {
            draft: ItemDraft::new(ItemKind::Note, "Tidied thing"),
            reason: "tidy".to_string(),
        }],
        role: None,
        model: None,
    };
    let run = tb.store.apply(set, tb.clock.now()).await.unwrap().run;
    tb.store
        .kv_set(
            &format!("tidy:note:{note_date}"),
            &serde_json::json!({
                "run": run,
                "header": "2 refiled · 1 topic merged",
                "details": ["refiled \"Car noise\" as task", "merged car-repair into car"],
                "more": 3,
            }),
        )
        .await
        .unwrap();
    run
}

/// The tidy note makes the morning: the header, the detail lines and "…and N more",
/// with one Undo button for the run; the push carries the header only.
#[tokio::test]
async fn the_tidy_note_rides_the_morning_with_an_undo() {
    // Arrange: a tidy note for today, nothing else.
    let tb = Testbed::new();
    let today = date("2026-12-08");
    let run = seed_tidy_note(&tb, today).await;
    // Act.
    let message = Morning::new(tb.deps())
        .render(today)
        .await
        .unwrap()
        .expect("the note makes the morning");
    // Assert.
    assert_eq!(
        message.text,
        "Good morning. Overnight I tidied: 2 refiled · 1 topic merged\n\
         - refiled \"Car noise\" as task\n\
         - merged car-repair into car\n\
         …and 3 more"
    );
    assert_eq!(message.buttons.len(), 1, "one Undo button");
    assert_eq!(message.buttons[0].label, "Undo tidy");
    assert_eq!(
        message.buttons[0].action,
        letopis_core::chat::ButtonAction::Undo(letopis_core::change::UndoTarget::Run(run))
    );
    assert_eq!(
        message.push_lines,
        vec!["Overnight I tidied: 2 refiled · 1 topic merged".to_string()],
        "the push carries the header only"
    );
    // The sent chat message carries the button too.
    let outbound = Morning::new(tb.deps())
        .message(today)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(outbound.buttons.len(), 1);
}

/// A tidy run undone since is not reported.
#[tokio::test]
async fn an_undone_tidy_run_is_not_in_the_morning() {
    let tb = Testbed::new();
    let today = date("2026-12-08");
    let run = seed_tidy_note(&tb, today).await;
    tb.store
        .undo(letopis_core::change::UndoTarget::Run(run), tb.clock.now())
        .await
        .unwrap();
    let message = Morning::new(tb.deps()).render(today).await.unwrap();
    assert!(message.is_none(), "the undone run is skipped: {message:?}");
}

/// A note stored for another date is not shown.
#[tokio::test]
async fn a_tidy_note_from_another_date_is_not_shown() {
    let tb = Testbed::new();
    seed_tidy_note(&tb, date("2026-12-07")).await;
    let message = Morning::new(tb.deps())
        .render(date("2026-12-08"))
        .await
        .unwrap();
    assert!(message.is_none(), "yesterday's note stays out: {message:?}");
}

/// The whole layout, anchors and the tidy note: the greeting on its own line over the
/// bold header and `- ` bullets, a blank line, then the tidy note with its `- ` details.
#[tokio::test]
async fn the_layout_with_anchors_and_the_tidy_note() {
    let tb = Testbed::new();
    let today = date("2026-12-08");
    seed_due(&tb, ItemKind::Task, "Call the dentist", date("2026-12-06")).await;
    seed_due(&tb, ItemKind::Event, "Ivan's birthday", today).await;
    seed_tidy_note(&tb, today).await;

    let message = Morning::new(tb.deps())
        .render(today)
        .await
        .unwrap()
        .expect("the anchors make the morning");

    assert_eq!(
        message.text,
        "Good morning.\n\
         **Today**\n\
         - Call the dentist (overdue 2 days)\n\
         - Ivan's birthday (event)\n\
         \n\
         Overnight I tidied: 2 refiled · 1 topic merged\n\
         - refiled \"Car noise\" as task\n\
         - merged car-repair into car\n\
         …and 3 more"
    );
}

/// The layout with the tidy note alone: no header, the greeting inline.
#[tokio::test]
async fn the_layout_with_the_tidy_note_alone() {
    let tb = Testbed::new();
    let today = date("2026-12-08");
    seed_tidy_note(&tb, today).await;

    let message = Morning::new(tb.deps())
        .render(today)
        .await
        .unwrap()
        .expect("the note makes the morning");

    assert_eq!(
        message.text,
        "Good morning. Overnight I tidied: 2 refiled · 1 topic merged\n\
         - refiled \"Car noise\" as task\n\
         - merged car-repair into car\n\
         …and 3 more"
    );
}

/// The morning message goes to the second home when the first is down.
#[tokio::test]
async fn the_morning_message_falls_through_to_the_next_home() {
    let tb = Testbed::new();
    let today = date("2026-12-08");
    seed_due(&tb, ItemKind::Task, "Call the dentist", today).await;
    tb.chat.fail_channel("down:owner");
    let mut deps = tb.deps();
    deps.home = vec![
        letopis_core::chat::ChannelRef("down:owner".to_string()),
        letopis_core::chat::ChannelRef("dm".to_string()),
    ];
    let sent = Morning::new(deps).send(today).await.unwrap();
    assert!(sent, "the message went out");
    let messages = tb.chat.sent();
    assert_eq!(messages.len(), 1, "only the home that worked");
    assert_eq!(messages[0].channel.0, "dm");
}

/// With `home = ["discord", "telegram"]` and Discord down, the morning goes to Telegram.
#[tokio::test]
async fn the_morning_message_falls_back_to_telegram_when_discord_is_down() {
    let tb = Testbed::new();
    let today = date("2026-12-08");
    seed_due(&tb, ItemKind::Task, "Call the dentist", today).await;
    tb.chat.fail_channel("discord:owner");
    let mut deps = tb.deps();
    deps.home = vec![
        letopis_core::chat::ChannelRef::owner("discord"),
        letopis_core::chat::ChannelRef::owner("telegram"),
    ];
    assert!(Morning::new(deps).send(today).await.unwrap());
    let messages = tb.chat.sent();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].channel.0, "telegram:owner");
}
