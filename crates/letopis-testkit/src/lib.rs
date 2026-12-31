//! Fakes for tests: a fake clock, scripted models, fixtures, and the **store contract** —
//! one test suite that every store implementation must pass (the in-memory store lives in
//! `letopis-memory` and is re-exported here; the PostgreSQL store in `letopis-store`).
//! Dev-dependency only (rule R4).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code shipped as a library (dev-dependency only, R4): failing loudly with unwrap/expect/panic is what a test should do, so R6's ban doesn't apply here"
)]

pub mod clock;
pub mod contract;
pub mod filing;
pub mod fixtures;
pub mod hooked;
pub mod models;

pub use clock::FakeClock;
pub use contract::FullStore;
pub use filing::{FilingItem, FilingReply};
pub use hooked::{Hook, HookedStore};
// Re-exported so tests can keep using `letopis_testkit::MemoryStore`.
pub use letopis_memory::MemoryStore;
pub use models::ScriptedModels;
