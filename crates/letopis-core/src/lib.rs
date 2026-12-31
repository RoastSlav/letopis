//! Letopis domain types, the change-set model and ports (see ARCHITECTURE.md).
//!
//! This crate is pure: it does no I/O and depends on no runtime (rule R2). Adapters implement
//! the traits in [`ports`]; the engine uses them.

pub mod admin;
pub mod aliases;
pub mod api_client;
pub mod attention;
pub mod capture;
pub mod change;
pub mod chat;
pub mod collection;
pub mod error;
pub mod golden;
pub mod ids;
pub mod item;
pub mod job;
pub mod model;
pub mod pages;
pub mod passive;
pub mod ports;
pub mod prefs;
pub mod pricing;
pub mod proposal;
pub mod quality;
pub mod repeat;
pub mod review;
pub mod search;
pub mod settings;
pub mod status;
pub mod turn;
pub mod web_auth;
pub mod web_page;

pub use error::{ChatError, DomainError, FetchError, FileError, ModelError, StoreError};
pub use ids::{
    BlockId, CaptureId, ChangeId, ItemId, JobId, PageId, PreferenceId, ProposalId, RunId, TurnId,
};
