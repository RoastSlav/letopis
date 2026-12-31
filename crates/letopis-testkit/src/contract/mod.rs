//! The store contract: tests every store implementation must pass.
//!
//! Use [`store_contract_tests!`](crate::store_contract_tests) in a test file of the crate that
//! implements the store, with an async block that makes a fresh, empty store (or `None` to skip,
//! for example when no test database is configured):
//!
//! ```ignore
//! letopis_testkit::store_contract_tests!(async { Some(MemoryStore::new()) });
//! ```
//!
//! These tests are the specification. Implementations change to pass them; the tests don't
//! change to pass an implementation.

pub mod api_clients;
pub mod app_chat;
pub mod attention;
pub mod attention_messages;
pub mod calls;
pub mod captures;
pub mod collections;
pub mod golden;
pub mod jobs;
pub mod knowledge;
pub mod mentions;
pub mod metrics;
pub mod misc;
pub mod pages;
pub mod passive;
pub mod plugins;
pub mod proposals;
pub mod review;
pub mod search;
pub mod secrets;
pub mod settings;
pub mod vocab;
pub mod web_auth;

mod macros;

use crate::fixtures::{create, ts};
use letopis_core::change::{AppliedRun, ChangeOp, ChangeSet, RunKind};
use letopis_core::ids::ItemId;
use letopis_core::item::ItemKind;
use letopis_core::ports::{
    ApiClientRepo, AppOutbox, AttentionRepo, CaptureRepo, ChangeLogRead, GoldenRepo, ItemRead,
    JobQueue, KnowledgeWrite, KvStore, MentionRepo, ModelCallLog, ModelCallStats, PageRead,
    PassiveRepo, PluginApprovalRepo, PreferenceRepo, ProposalRepo, ReviewRepo, Search, SecretRepo,
    SettingsRepo, TurnRepo, VocabularyRepo, WebAuthRepo,
};

/// The shared test timestamps: one hour apart on 2026-12-08.
pub(crate) const T0: &str = "2026-12-08T10:00:00Z";
pub(crate) const T1: &str = "2026-12-08T11:00:00Z";
pub(crate) const T2: &str = "2026-12-08T12:00:00Z";
pub(crate) const T3: &str = "2026-12-08T13:00:00Z";

/// Apply `ops` as a run of `run` at `at` and return the applied run; a store error
/// fails the test (contract tests fail loudly on broken preconditions).
pub(crate) async fn apply_ops(
    s: &impl FullStore,
    run: RunKind,
    ops: Vec<ChangeOp>,
    at: &str,
) -> AppliedRun {
    let set = ChangeSet {
        run,
        capture: None,
        ops,
        role: None,
        model: None,
    };
    s.apply(set, ts(at)).await.unwrap()
}

/// File one item of `kind` titled `title` at `at` through a filing run and return
/// its id.
pub(crate) async fn create_one(
    s: &impl FullStore,
    kind: ItemKind,
    title: &str,
    at: &str,
) -> ItemId {
    apply_ops(s, RunKind::Filing, vec![create(kind, title, &[])], at)
        .await
        .created(0)
        .expect("created")
}

/// Every store port together.
pub trait FullStore:
    CaptureRepo
    + ItemRead
    + KnowledgeWrite
    + ChangeLogRead
    + PreferenceRepo
    + VocabularyRepo
    + TurnRepo
    + Search
    + JobQueue
    + ReviewRepo
    + MentionRepo
    + ProposalRepo
    + GoldenRepo
    + PageRead
    + PassiveRepo
    + KvStore
    + ModelCallLog
    + ModelCallStats
    + AttentionRepo
    + ApiClientRepo
    + SettingsRepo
    + SecretRepo
    + PluginApprovalRepo
    + WebAuthRepo
    + AppOutbox
{
}

impl<T> FullStore for T where
    T: CaptureRepo
        + ItemRead
        + KnowledgeWrite
        + ChangeLogRead
        + PreferenceRepo
        + VocabularyRepo
        + TurnRepo
        + Search
        + JobQueue
        + ReviewRepo
        + MentionRepo
        + ProposalRepo
        + GoldenRepo
        + PageRead
        + PassiveRepo
        + KvStore
        + ModelCallLog
        + ModelCallStats
        + AttentionRepo
        + ApiClientRepo
        + SettingsRepo
        + SecretRepo
        + PluginApprovalRepo
        + WebAuthRepo
        + AppOutbox
{
}
