//! Running one golden case: seed a fresh scratch store with what the
//! case carries — its items and its recent conversation — file the case's
//! message through the quick pass, and hand the items the run produced or
//! updated to the scorer. Nothing is written outside the scratch store: the
//! chat gateway is silent, there is no notifier, no embedder, no vault.

use crate::deps::Deps;
use crate::error::EngineError;
use crate::eval::ScratchStores;
use crate::eval::score::{Produced, score_case};
use crate::quick_pass::QuickPass;
use async_trait::async_trait;
use jiff::{SignedDuration, Timestamp};
use letopis_core::capture::{CaptureKind, CaptureSource, Enrichment, NewCapture};
use letopis_core::change::{ChangeOp, ChangeSet, ItemDraft, RunKind};
use letopis_core::chat::{ChannelRef, InteractionRef, MessageRef, Outbound};
use letopis_core::error::ChatError;
use letopis_core::golden::GoldenCase;
use letopis_core::ids::{ItemId, TurnId};
use letopis_core::item::ItemKind;
use letopis_core::ports::ChatGateway;
use letopis_core::turn::Turn;
use std::sync::Arc;

/// The channel the replayed conversation and capture live on in the scratch
/// store: a case carries no channel, and the quick pass shows the recent turns
/// of the capture's channel.
const EVAL_CHANNEL: &str = "eval";

/// What one case produced: its score and the first thing that is not perfect.
#[derive(Debug, Clone, PartialEq)]
pub struct CaseOutcome {
    /// 0–1 ([`score_case`](crate::eval::score::score_case)).
    pub score: f64,
    /// The first mismatching field, "missing item" or "extra item"; `None`
    /// when nothing is off.
    pub first_mismatch: Option<&'static str>,
}

/// Runs one case and scores it: a fresh scratch store from `scratch`, seeded
/// with the case's items (as user runs, so the model updates them instead of
/// re-filing them) and its recent conversation (minutes before the message, on
/// [`EVAL_CHANNEL`]), the case's message saved and filed through the quick
/// pass with the real `deps` models, and the produced items scored against the
/// expected result. Model calls carry the case's sensitivity: a `Sensitive`
/// case files at `Sensitive`, so only a local provider can answer.
///
/// # Errors
///
/// [`EngineError::Store`] when a scratch-store read or write fails,
/// [`EngineError::Model`] when the model call fails — including a budget
/// refusal, which the caller reports and stops on — and
/// [`EngineError::Invalid`] when the quick-pass prompt has no system/user
/// separator.
pub async fn run_case(
    deps: &Deps,
    scratch: &ScratchStores,
    case: &GoldenCase,
) -> Result<CaseOutcome, EngineError> {
    let now = deps.clock.now();
    let scratch_deps = Deps {
        store: scratch(),
        files: deps.files.clone(),
        models: deps.models.clone(),
        transcriber: deps.transcriber.clone(),
        fetcher: deps.fetcher.clone(),
        clock: deps.clock.clone(),
        chat: Arc::new(SilentChat),
        embedder: None,
        notifier: None,
        home: Vec::new(),
        morning_on_first_message: false,
        morning_at: None,
        quiet_hours: None,
        attention: Default::default(),
    };
    let seeded = seed_items(&scratch_deps, case, now).await?;
    seed_conversation(&scratch_deps, case, now).await?;
    let saved = scratch_deps
        .store
        .save_capture(
            NewCapture {
                source: CaptureSource::Discord,
                kind: CaptureKind::Text,
                raw_text: case.capture_text.clone(),
                files: Vec::new(),
                said_at: now,
                channel: Some(EVAL_CHANNEL.to_string()),
                imported_from: None,
                sensitivity: case.sensitivity,
            },
            now,
        )
        .await?;
    scratch_deps
        .store
        .set_enrichment(saved.id, &Enrichment::default())
        .await?;
    let outcome = QuickPass::new(scratch_deps.clone()).file(saved.id).await?;
    let produced = produced_items(&scratch_deps, &outcome, &seeded).await?;
    let seeded: Vec<(ItemKind, String)> = case
        .items
        .iter()
        .map(|item| (item.kind, item.title.clone()))
        .collect();
    let score = score_case(&case.expected, &produced, &seeded);
    Ok(CaseOutcome {
        score: score.score,
        first_mismatch: score.first_mismatch,
    })
}

/// Seeds the items the case refers to, as user runs at `now`, and returns their
/// `(id, case title)` pairs: the quick pass then updates them rather than
/// re-filing them, the context shows them, and the scorer knows which seeded
/// item each produced update is of.
async fn seed_items(
    deps: &Deps,
    case: &GoldenCase,
    now: Timestamp,
) -> Result<Vec<(ItemId, String)>, EngineError> {
    let mut seeded = Vec::with_capacity(case.items.len());
    for item in &case.items {
        let mut draft = ItemDraft::new(item.kind, item.title.clone());
        draft.status = Some(item.status);
        // The body, when the case carries one: a recall query
        // asks about what the item says, so the seeded item needs its details.
        draft.body = item.body.clone().unwrap_or_default();
        draft.due = item.due;
        draft.waiting_on = item.waiting_on.clone();
        draft.price = item.price.clone();
        draft.strength = item.strength;
        draft.url = item.url.clone();
        draft.sensitivity = case.sensitivity;
        let applied = deps
            .store
            .apply(
                ChangeSet {
                    run: RunKind::User,
                    capture: None,
                    ops: vec![ChangeOp::Create {
                        draft,
                        reason: "golden case seed".to_string(),
                    }],
                    role: None,
                    model: None,
                },
                now,
            )
            .await?;
        if let Some(id) = applied.created(0) {
            seeded.push((id, item.title.clone()));
        }
    }
    Ok(seeded)
}

/// Seeds the case's recent conversation, oldest first, one minute apart before
/// the message: the quick pass shows the turns of the capture's channel inside
/// its recent window.
async fn seed_conversation(
    deps: &Deps,
    case: &GoldenCase,
    now: Timestamp,
) -> Result<(), EngineError> {
    let turns = case.conversation.len();
    for (index, turn) in case.conversation.iter().enumerate() {
        let minutes_ago = u64::try_from(turns - index).unwrap_or(1);
        let secs = i64::try_from(minutes_ago.saturating_mul(60)).unwrap_or(i64::MAX);
        let at = now
            .saturating_sub(SignedDuration::from_secs(secs))
            .unwrap_or(now);
        deps.store
            .add_turn(&Turn {
                id: TurnId::new(),
                channel: EVAL_CHANNEL.to_string(),
                speaker: turn.speaker,
                text: turn.text.clone(),
                capture: None,
                sensitivity: Default::default(),
                at,
            })
            .await?;
    }
    Ok(())
}

/// The items the run produced or updated, in change order, as the scorer sees
/// them: project and person as titles, never ids (R12), the seeded flag and the
/// seeded item's case title so an expectation with an `update_of` only matches an
/// update of that very item. An empty change set (a question, chitchat) produces
/// nothing.
async fn produced_items(
    deps: &Deps,
    outcome: &crate::quick_pass::FilingOutcome,
    seeded: &[(ItemId, String)],
) -> Result<Vec<Produced>, EngineError> {
    let Some(run) = &outcome.run else {
        return Ok(Vec::new());
    };
    let records = deps.store.run_changes(run.run).await?;
    let ids = crate::golden::touched_ids(&records);
    let (items, titles) = crate::golden::with_ref_titles(deps, &ids).await?;
    // Project and person as titles (R12): the refs read, the titles shown.
    Ok(items
        .iter()
        .map(|item| {
            let seeded_title = seeded
                .iter()
                .find(|(id, _)| *id == item.id)
                .map(|(_, title)| title.clone());
            Produced {
                kind: item.kind,
                title: item.title.clone(),
                status: item.status,
                due: item.due,
                repeat: item.repeat,
                topics: item.topics.clone(),
                project: crate::golden::title_of(&titles, item.project),
                person: crate::golden::title_of(&titles, item.person),
                strength: item.strength,
                waiting_on: item.waiting_on.clone(),
                seeded: seeded_title.is_some(),
                seeded_title,
            }
        })
        .collect())
}

/// A chat gateway that drops everything: a case never sends the user
/// messages — the eval job sends its report over the real deps, not from
/// inside a case.
struct SilentChat;

#[async_trait]
impl ChatGateway for SilentChat {
    async fn send(&self, _message: Outbound) -> Result<MessageRef, ChatError> {
        Ok(MessageRef {
            channel: ChannelRef(EVAL_CHANNEL.to_string()),
            id: "eval".to_string(),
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
