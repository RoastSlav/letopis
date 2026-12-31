//! The Dreaming sample grader: the sample of last
//! night's all-Normal outputs, the unconfigured skip, and the bad-reply repair —
//! against the in-memory store, scripted models and a fake clock.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use async_trait::async_trait;
use common::Testbed;
use common::dream;
use letopis_core::change::{ChangeOp, ChangeSet, ItemDraft, ItemPatch, RunKind};
use letopis_core::error::StoreError;
use letopis_core::item::{ItemKind, Sensitivity, Topic};
use letopis_core::model::Role;
use letopis_core::ports::{Clock, JobQueue, KnowledgeWrite, KvStore, ProposalRepo};
use letopis_core::proposal::{NewProposal, ProposalKind};
use letopis_engine::dream::LAST_RUN_KEY;
use letopis_engine::dream::grader::sample;
use letopis_engine::dream::{
    Dream, DreamModule, DreamRun, DreamSettings, GraderModule, ModuleReport, TidyModule,
};
use letopis_engine::error::EngineError;
use letopis_testkit::fixtures::ts;
use letopis_testkit::{Hook, HookedStore};
use serde_json::{Value, json};
use std::sync::Arc;

/// The report key of the night the clock sits in.
const TONIGHT: &str = "dream:report:2026-12-09";

/// A night that wakes: the clock inside the quiet window, a last completed run an
/// hour ago, and a capture saved so the gate has something new to count.
async fn waking_night() -> Testbed {
    let tb = Testbed::new();
    tb.clock.set(ts(dream::INSIDE_WINDOW));
    tb.store
        .kv_set(LAST_RUN_KEY, &json!(dream::AN_HOUR_AGO))
        .await
        .unwrap();
    tb.save_enriched_capture("wake the night").await;
    tb
}

/// Seeds one proposal of `kind` over `evidence` at `sensitivity`, created now.
async fn seed_proposal(
    tb: &Testbed,
    kind: ProposalKind,
    summary: &str,
    evidence: Vec<letopis_core::ids::ItemId>,
    sensitivity: Sensitivity,
) {
    tb.store
        .add_proposal(
            NewProposal {
                kind,
                summary: summary.to_string(),
                evidence,
                change: ChangeSet::new(RunKind::Tidy, None),
                sensitivity,
                source_run: None,
            },
            tb.clock.now(),
        )
        .await
        .unwrap();
}

/// The grader's one call, if it made one.
fn grader_request(tb: &Testbed) -> Option<letopis_core::model::ModelRequest> {
    tb.models.requests_for(Role::Grader).into_iter().next()
}

/// A valid grading reply for `count` outputs, all scored 4.
fn grades_json(count: usize) -> Value {
    let grades: Vec<Value> = (1..=count)
        .map(|item| json!({"item": item, "score": 4, "reason": "a reasonable change"}))
        .collect();
    json!({"grades": grades})
}

/// Seven Normal outputs and two whose evidence is Sensitive — the
/// grader samples at most five (the cap), none of them Sensitive, and the request
/// goes out at Normal sensitivity.
#[tokio::test]
async fn the_sample_is_capped_and_sensitive_free() {
    let tb = waking_night().await;
    // Seven Normal proposals, over seven distinct Normal items.
    for index in 0..7 {
        let item = tb.seed(ItemKind::Note, &format!("normal {index}")).await;
        seed_proposal(
            &tb,
            ProposalKind::Link,
            &format!("link normal {index}"),
            vec![item],
            Sensitivity::Normal,
        )
        .await;
    }
    // Two Sensitive proposals, over two Sensitive items; their summaries carry
    // the SECRET marker, so a leaked Sensitive output is unmistakable.
    for index in 0..2 {
        let secret = tb
            .seed_item(
                ItemKind::Note,
                &format!("SECRET local {index}"),
                Sensitivity::Sensitive,
            )
            .await;
        seed_proposal(
            &tb,
            ProposalKind::Link,
            &format!("SECRET link {index}"),
            vec![secret],
            Sensitivity::Sensitive,
        )
        .await;
    }
    // The grader answers with five valid grades.
    tb.models.answer_json(Role::Grader, grades_json(5));

    Dream::new(tb.deps(), dream::dream_settings())
        .with_modules(vec![Arc::new(GraderModule::new(true))])
        .run(tb.clock.today())
        .await
        .unwrap();

    // One batch call, five outputs sampled (the cap), none of them Sensitive.
    assert_eq!(
        tb.models.requests_for(Role::Grader).len(),
        1,
        "one batch call for the whole sample"
    );
    let request = grader_request(&tb).expect("the grader called");
    assert_eq!(
        request.sensitivity,
        Sensitivity::Normal,
        "the request is Normal"
    );
    // Every one of the five sampled lines is one of the seven Normal proposals'
    // summaries — the Sensitive ones (whose summaries carry SECRET) never reach
    // the model, so no line is theirs and no line carries SECRET.
    let normal_summaries: Vec<String> = (0..7)
        .map(|index| format!("proposal (link): link normal {index}"))
        .collect();
    let sampled_lines: Vec<&str> = request
        .user
        .lines()
        .filter(|line| line.starts_with('['))
        .collect();
    assert_eq!(
        sampled_lines.len(),
        5,
        "at most five outputs are sampled: {:?}",
        sampled_lines
    );
    for line in sampled_lines {
        assert!(
            normal_summaries
                .iter()
                .any(|summary| line.ends_with(summary)),
            "a sampled line is a Normal output: {line}"
        );
    }
    assert!(
        !request.user.contains("SECRET"),
        "no Sensitive output is shown: {}",
        request.user
    );
    // The five grades ride into the night's report.
    let report = tb.store.kv_get(TONIGHT).await.unwrap().expect("the report");
    assert_eq!(
        report["grades"].as_array().map(Vec::len),
        Some(5),
        "the report carries the five grades: {report}"
    );
}

/// No grader model configured — the module is skipped with a reason
/// and makes no call.
#[tokio::test]
async fn an_unconfigured_grader_is_skipped_with_a_reason() {
    let tb = waking_night().await;

    Dream::new(tb.deps(), dream::dream_settings())
        .with_modules(vec![Arc::new(GraderModule::new(false))])
        .run(tb.clock.today())
        .await
        .unwrap();

    assert!(
        tb.models.requests().is_empty(),
        "an unconfigured grader makes no call: {:?}",
        tb.models.requests()
    );
    let report = tb.store.kv_get(TONIGHT).await.unwrap().expect("the report");
    assert_eq!(
        report["modules"],
        json!([{"name": "grader", "status": "skipped",
                "reason": "no grader model configured"}])
    );
}

/// A bad reply — one repair attempt, then the night gives up: two
/// calls in all, no grades stored, and the module reports it ran (quietly).
#[tokio::test]
async fn a_bad_reply_is_repaired_once_then_dropped() {
    let tb = waking_night().await;
    // One Normal proposal to grade.
    let item = tb.seed(ItemKind::Note, "normal").await;
    seed_proposal(
        &tb,
        ProposalKind::Link,
        "link the normal note",
        vec![item],
        Sensitivity::Normal,
    )
    .await;
    // Two bad replies: the first is not JSON, the repair is not either.
    tb.models.answer(Role::Grader, "I cannot grade this");
    tb.models.answer(Role::Grader, "still not JSON");

    Dream::new(tb.deps(), dream::dream_settings())
        .with_modules(vec![Arc::new(GraderModule::new(true))])
        .run(tb.clock.today())
        .await
        .unwrap();

    assert_eq!(
        tb.models.requests_for(Role::Grader).len(),
        2,
        "the original call and one repair"
    );
    let report = tb.store.kv_get(TONIGHT).await.unwrap().expect("the report");
    let modules = report["modules"].as_array().expect("the modules");
    assert_eq!(modules.len(), 1);
    assert_eq!(modules[0]["name"], json!("grader"));
    assert_eq!(
        modules[0]["status"],
        json!("ran"),
        "giving up for the night is not a failure"
    );
    assert_eq!(
        modules[0]["reason"],
        json!("grader: no grades"),
        "the report says no grades"
    );
    assert!(
        report.get("grades").is_none(),
        "no grades are stored: {report}"
    );
}

/// The grader is advisory — a grader that errored (its model
/// is down) does not hold the night: the watermark moves and the proposals job is
/// queued anyway, so the morning cards still go out.
#[tokio::test]
async fn an_errored_grader_does_not_hold_the_night() {
    let tb = waking_night().await;
    // One Normal proposal to grade, so the grader reaches its model call — and no
    // answer is queued: the call fails like a router whose providers are all down.
    let item = tb.seed(ItemKind::Note, "normal").await;
    seed_proposal(
        &tb,
        ProposalKind::Link,
        "link the normal note",
        vec![item],
        Sensitivity::Normal,
    )
    .await;
    // Tidy answers its one call and applies nothing.
    tb.models.answer_json(Role::Tidy, json!({}));

    Dream::new(tb.deps(), dream::dream_settings())
        .with_modules(vec![
            Arc::new(TidyModule::new()),
            Arc::new(GraderModule::new(true)),
        ])
        .run(tb.clock.today())
        .await
        .unwrap();

    // The watermark moved and the proposals job is queued: the advisory grader's
    // failure did not hold the night.
    assert_eq!(
        tb.store.kv_get(LAST_RUN_KEY).await.unwrap(),
        Some(json!(dream::INSIDE_WINDOW)),
        "the watermark moved past the failed grader"
    );
    assert!(
        tb.store.seen("proposals:2026-12-09").await.unwrap(),
        "the night queued the proposals job"
    );
    // The report says what happened: tidy ran, the grader failed.
    let report = tb.store.kv_get(TONIGHT).await.unwrap().expect("the report");
    let modules = report["modules"].as_array().expect("the modules");
    assert_eq!(modules[0]["name"], json!("tidy"));
    assert_eq!(modules[0]["status"], json!("ran"));
    assert_eq!(modules[1]["name"], json!("grader"));
    assert_eq!(modules[1]["status"], json!("failed"));
}

/// A grader the budget skipped — two calls it cannot spend,
/// its call plus the repair — does not hold the night either: the watermark moves and
/// the proposals job is queued.
#[tokio::test]
async fn a_budget_skipped_grader_does_not_hold_the_night() {
    let tb = waking_night().await;
    // An item changed tonight, so tidy has something to look over and spends its
    // one call (the capture alone leaves it nothing to do).
    tb.seed(ItemKind::Note, "A note from tonight").await;
    // Tidy answers its one call and applies nothing.
    tb.models.answer_json(Role::Tidy, json!({}));

    Dream::new(
        tb.deps(),
        DreamSettings {
            max_model_calls: 2,
            ..dream::dream_settings()
        },
    )
    .with_modules(vec![
        Arc::new(TidyModule::new()),
        Arc::new(GraderModule::new(true)),
    ])
    .run(tb.clock.today())
    .await
    .unwrap();

    // Tidy spent the first call; the grader needs two (call + repair) and has one
    // left: it is skipped — and still does not hold the night.
    assert_eq!(
        tb.store.kv_get(LAST_RUN_KEY).await.unwrap(),
        Some(json!(dream::INSIDE_WINDOW)),
        "the watermark moved past the skipped grader"
    );
    assert!(
        tb.store.seen("proposals:2026-12-09").await.unwrap(),
        "the night queued the proposals job"
    );
    let report = tb.store.kv_get(TONIGHT).await.unwrap().expect("the report");
    let modules = report["modules"].as_array().expect("the modules");
    assert_eq!(modules[1]["name"], json!("grader"));
    assert_eq!(modules[1]["status"], json!("skipped"));
    assert_eq!(modules[1]["reason"], json!("budget"));
}

/// A `MergeTopics` change is never sampled — it names no item the
/// all-Normal filter could vouch for (the row's item is the retagged one,
/// incidental to the merge itself).
#[tokio::test]
async fn a_topic_merge_is_never_sampled() {
    let tb = Testbed::new();
    tb.clock.set(ts(dream::INSIDE_WINDOW));
    // An item carrying the topic being merged away, so the merge writes a row.
    let mut draft = ItemDraft::new(ItemKind::Note, "A tagged note");
    draft.topics = vec![Topic::parse("old").unwrap()];
    tb.seed_draft(draft).await;
    // A tidy run merging "old" into "new".
    let mut set = ChangeSet::new(RunKind::Tidy, None);
    set.ops = vec![ChangeOp::MergeTopics {
        from: vec![Topic::parse("old").unwrap()],
        into: Topic::parse("new").unwrap(),
        reason: "the topics are the same".to_string(),
    }];
    tb.store.apply(set, tb.clock.now()).await.unwrap();

    // The window's lower bound is the run's start; these outputs were all made at
    // the clock's time, so `now` stands in for it — the op/sensitivity filters are
    // what keep them out, which is what these tests are about.
    let sampled = sample(&tb.deps(), tb.clock.now(), tb.clock.now())
        .await
        .unwrap();
    assert!(
        sampled.is_empty(),
        "a topic merge is never sampled: {sampled:?}"
    );
}

/// A `CreateCollection` change is never sampled either — its check
/// list is empty, and an empty check list would pass `.all()` vacuously.
#[tokio::test]
async fn a_collection_create_is_never_sampled() {
    let tb = Testbed::new();
    tb.clock.set(ts(dream::INSIDE_WINDOW));
    let mut set = ChangeSet::new(RunKind::Tidy, None);
    set.ops = vec![ChangeOp::CreateCollection {
        name: "Reading list".to_string(),
        sensitivity: Sensitivity::Normal,
        reason: "the owner keeps one".to_string(),
    }];
    tb.store.apply(set, tb.clock.now()).await.unwrap();

    // The window's lower bound is the run's start; these outputs were all made at
    // the clock's time, so `now` stands in for it — the op/sensitivity filters are
    // what keep them out, which is what these tests are about.
    let sampled = sample(&tb.deps(), tb.clock.now(), tb.clock.now())
        .await
        .unwrap();
    assert!(
        sampled.is_empty(),
        "a collection create is never sampled: {sampled:?}"
    );
}

/// A `Remove` change is never sampled — the item is gone
/// (removed), so there is nothing live to show the grader or verify against.
#[tokio::test]
async fn a_removal_is_never_sampled() {
    let tb = Testbed::new();
    tb.clock.set(ts(dream::INSIDE_WINDOW));
    let item = tb.seed(ItemKind::Note, "A duplicate note").await;
    let mut set = ChangeSet::new(RunKind::Tidy, None);
    set.ops = vec![ChangeOp::Remove {
        id: item,
        reason: "a duplicate of the kept note".to_string(),
    }];
    tb.store.apply(set, tb.clock.now()).await.unwrap();

    // The window's lower bound is the run's start; these outputs were all made at
    // the clock's time, so `now` stands in for it — the op/sensitivity filters are
    // what keep them out, which is what these tests are about.
    let sampled = sample(&tb.deps(), tb.clock.now(), tb.clock.now())
        .await
        .unwrap();
    assert!(
        sampled.is_empty(),
        "a removal is never sampled: {sampled:?}"
    );
}

/// The proposal's own sensitivity counts — a Sensitive proposal is
/// never sampled even when its evidence reads Normal.
#[tokio::test]
async fn a_sensitive_proposal_is_never_sampled_over_normal_evidence() {
    let tb = Testbed::new();
    tb.clock.set(ts(dream::INSIDE_WINDOW));
    let item = tb.seed(ItemKind::Note, "normal evidence").await;
    // A Sensitive proposal over a Normal item: its own level is the strictest.
    seed_proposal(
        &tb,
        ProposalKind::Link,
        "link the normal note privately",
        vec![item],
        Sensitivity::Sensitive,
    )
    .await;

    // The window's lower bound is the run's start; these outputs were all made at
    // the clock's time, so `now` stands in for it — the op/sensitivity filters are
    // what keep them out, which is what these tests are about.
    let sampled = sample(&tb.deps(), tb.clock.now(), tb.clock.now())
        .await
        .unwrap();
    assert!(
        sampled.is_empty(),
        "a Sensitive proposal is never sampled: {sampled:?}"
    );
}

/// The grader samples the tidy runs in one batch: a hooked store
/// that fails `run_changes` (the per-run read) leaves the sample the same —
/// the tidy run's update is still sampled, and its line names the item's
/// updated title, not the title it was filed with.
#[tokio::test]
async fn the_grader_samples_tidy_runs_in_one_batch() {
    let tb = Testbed::new();
    tb.clock.set(ts(dream::INSIDE_WINDOW));
    let note = tb.seed(ItemKind::Note, "a note to tidy").await;
    // A tidy run since the window's lower bound: one update on the note.
    let set = ChangeSet {
        run: RunKind::Tidy,
        capture: None,
        ops: vec![ChangeOp::Update {
            id: note,
            patch: ItemPatch {
                title: Some("a note to tidy v2".into()),
                ..ItemPatch::default()
            },
            reason: "the tidier kept it".to_string(),
        }],
        role: None,
        model: None,
    };
    tb.store.apply(set, tb.clock.now()).await.unwrap();

    // The store fails the per-run read; the batched read must go through.
    let mut deps = tb.deps();
    deps.store = Arc::new(HookedStore::new(tb.store.clone(), |name| {
        if name == "run_changes" {
            Hook::Fail(StoreError::Backend(
                "run_changes is down in this test".into(),
            ))
        } else {
            Hook::Pass
        }
    }));

    let sampled = sample(&deps, tb.clock.now(), ts(dream::AN_HOUR_AGO))
        .await
        .unwrap();
    assert_eq!(
        sampled.len(),
        1,
        "the tidy run's one update is sampled: {sampled:?}"
    );
    assert_eq!(sampled[0].number, 1);
    assert!(
        sampled[0].what.contains("a note to tidy v2"),
        "the line names the updated title: {:?}",
        sampled[0]
    );
}

/// The grader's stop at its 60-row change scan: the newer run's sixty updates on
/// Sensitive items come first (the runs are read newest first) and fill the cap;
/// the older run's one update on a Normal item is past the cap and never read, so
/// the sample stays empty. Without the stop the older run's row would be sampled;
/// with the runs in the wrong order its row would come first and be sampled too.
#[tokio::test]
async fn the_grader_takes_only_the_first_change_scan_rows() {
    let tb = Testbed::new();
    tb.clock.set(ts(dream::INSIDE_WINDOW));
    // Sixty Sensitive items fill the cap; one Normal item sits past it.
    let mut sensitive: Vec<letopis_core::ids::ItemId> = Vec::new();
    for index in 0..60 {
        sensitive.push(
            tb.seed_item(
                ItemKind::Note,
                &format!("SECRET note {index}"),
                Sensitivity::Sensitive,
            )
            .await,
        );
    }
    let kept = tb.seed(ItemKind::Note, "the kept note").await;
    // The older tidy run, inside the window: the one update on the Normal item.
    let older_set = ChangeSet {
        run: RunKind::Tidy,
        capture: None,
        ops: vec![ChangeOp::Update {
            id: kept,
            patch: ItemPatch {
                title: Some("the kept note v2".into()),
                ..ItemPatch::default()
            },
            reason: "tidied".to_string(),
        }],
        role: None,
        model: None,
    };
    tb.store
        .apply(older_set, ts("2026-12-08T23:00:00Z"))
        .await
        .unwrap();
    // The newer tidy run: sixty updates on the Sensitive items — read first,
    // and enough to fill the cap before the older run's row is reached.
    let ops: Vec<ChangeOp> = sensitive
        .iter()
        .map(|id| ChangeOp::Update {
            id: *id,
            patch: ItemPatch {
                title: Some("touched".into()),
                ..ItemPatch::default()
            },
            reason: "tidied".to_string(),
        })
        .collect();
    let newer_set = ChangeSet {
        run: RunKind::Tidy,
        capture: None,
        ops,
        role: None,
        model: None,
    };
    tb.store.apply(newer_set, tb.clock.now()).await.unwrap();

    let sampled = sample(&tb.deps(), tb.clock.now(), ts(dream::AN_HOUR_AGO))
        .await
        .unwrap();
    assert!(
        sampled.is_empty(),
        "the newest run fills the cap and its rows are all Sensitive: {sampled:?}"
    );
}

/// A module that creates one item and one proposal while the run runs: with the sample
/// window starting at the run's own start, that proposal is this night's output.
struct ProposalMaker;

#[async_trait]
impl DreamModule for ProposalMaker {
    fn name(&self) -> &'static str {
        "proposal_maker"
    }

    /// # Errors
    /// The store's failure travels.
    async fn run(&self, ctx: &mut DreamRun) -> Result<ModuleReport, EngineError> {
        let now = ctx.now();
        let set = ChangeSet {
            run: RunKind::User,
            capture: None,
            ops: vec![ChangeOp::Create {
                draft: ItemDraft::new(ItemKind::Note, "a note from the run"),
                reason: "the run needs something to propose about".to_string(),
            }],
            role: None,
            model: None,
        };
        let item = ctx
            .deps()
            .store
            .apply(set, now)
            .await?
            .created(0)
            .expect("a create makes an item");
        ctx.deps()
            .store
            .add_proposal(
                NewProposal {
                    kind: ProposalKind::Link,
                    summary: "a newer proposal".to_string(),
                    evidence: vec![item],
                    change: ChangeSet::new(RunKind::Tidy, None),
                    sensitivity: Sensitivity::Normal,
                    source_run: None,
                },
                now,
            )
            .await?;
        Ok(ModuleReport::default())
    }
}

/// The sample window starts at the dream run's own start —
/// a proposal created before the run is not this night's output (the watermark
/// stores the previous run's *start*, so it would let last night's outputs in).
/// Only the one made during the run is sampled.
#[tokio::test]
async fn only_outputs_made_during_the_run_are_sampled() {
    let tb = Testbed::new();
    // An hour before the run: an older proposal, created before the run starts.
    tb.clock.set(ts(dream::AN_HOUR_AGO));
    let old_item = tb.seed(ItemKind::Note, "an older note").await;
    seed_proposal(
        &tb,
        ProposalKind::Link,
        "an older proposal",
        vec![old_item],
        Sensitivity::Normal,
    )
    .await;
    // The run starts now: the watermark an hour back, a capture so the gate wakes.
    tb.clock.set(ts(dream::INSIDE_WINDOW));
    tb.store
        .kv_set(LAST_RUN_KEY, &json!(dream::AN_HOUR_AGO))
        .await
        .unwrap();
    tb.save_enriched_capture("wake the night").await;
    // The grader answers the one output it should see.
    tb.models.answer_json(Role::Grader, grades_json(1));

    Dream::new(tb.deps(), dream::dream_settings())
        .with_modules(vec![
            Arc::new(ProposalMaker),
            Arc::new(GraderModule::new(true)),
        ])
        .run(tb.clock.today())
        .await
        .unwrap();

    let request = grader_request(&tb).expect("the grader called");
    assert!(
        request.user.contains("a newer proposal"),
        "the proposal made during the run is sampled: {}",
        request.user
    );
    assert!(
        !request.user.contains("an older proposal"),
        "a proposal from before the run is not sampled: {}",
        request.user
    );
}

/// A module that always fails: non-advisory, so its
/// failure holds the night.
struct FailModule;

#[async_trait]
impl DreamModule for FailModule {
    fn name(&self) -> &'static str {
        "fail"
    }

    /// # Errors
    /// Always.
    async fn run(&self, _ctx: &mut DreamRun) -> Result<ModuleReport, EngineError> {
        Err(EngineError::Invalid("the module always fails".to_string()))
    }
}

/// An advisory grader that ran does not
/// excuse a failed non-advisory module — the night is held: the watermark stays
/// and no proposals job is queued.
#[tokio::test]
async fn a_failed_module_holds_the_night_even_when_the_grader_ran() {
    let tb = waking_night().await;

    Dream::new(tb.deps(), dream::dream_settings())
        .with_modules(vec![
            Arc::new(FailModule),
            Arc::new(GraderModule::new(true)),
        ])
        .run(tb.clock.today())
        .await
        .unwrap();

    // The watermark stayed where it was: a failed module holds the night.
    assert_eq!(
        tb.store.kv_get(LAST_RUN_KEY).await.unwrap(),
        Some(json!(dream::AN_HOUR_AGO)),
        "a failed module holds the night: the watermark stays"
    );
    assert!(
        !tb.store.seen("proposals:2026-12-09").await.unwrap(),
        "a held night queues no proposals job"
    );
    // The report says what happened: the module failed, the advisory grader ran.
    let report = tb.store.kv_get(TONIGHT).await.unwrap().expect("the report");
    let modules = report["modules"].as_array().expect("the modules");
    assert_eq!(modules[0]["name"], json!("fail"));
    assert_eq!(modules[0]["status"], json!("failed"));
    assert_eq!(modules[1]["name"], json!("grader"));
    assert_eq!(modules[1]["status"], json!("ran"));
}
