//! The hub runtime: wires adapters into engine services, runs the job worker and the scheduler
//! (see ARCHITECTURE.md). Composition root with the `letopis` binary (rule R5).

pub mod admin;
pub mod api;
pub mod app_chat;
pub mod apply_plan;
pub mod build;
pub mod chat_router;
pub mod clients;
pub mod clock;
pub mod error;
pub mod eval;
pub mod files;
pub mod handler;
pub mod home;
pub mod null_chat;
pub mod passive;
pub mod plugins;
pub mod preview;
pub mod pricing;
pub mod recording_chat;
pub mod runs;
pub mod scheduler;
pub mod secret_box;
pub mod secret_ops;
pub mod serve;
pub mod settings;
pub mod settings_admin;
pub mod settings_diff;
pub mod settings_import;
pub mod settings_log;
pub mod settings_ops;
pub mod settings_path;
pub mod settings_status;
pub mod settings_trust;
pub mod settings_view;
pub mod settings_watch;
pub mod sim;
pub mod web;
pub mod web_ops;
pub mod web_seed;

// The model-side adapter builders.
mod providers;
mod source;

#[cfg(test)]
mod testutil;

pub use build::{Hub, install_tls_provider};
pub use chat_router::ChatRouter;
pub use clock::{SimClock, SystemClock};
pub use error::HubError;
pub use handler::HubHandler;
pub use pricing::{PriceListSource, PriceRefresh, refresh_needed};
pub use recording_chat::{Event, Kind, LoggedButton, RecordingChat};
// The binary may not depend on the engine directly (R1), so the intake type it needs
// travels through the hub.
pub use letopis_engine::intake::Incoming;
pub use null_chat::NullChat;
