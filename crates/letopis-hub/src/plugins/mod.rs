//! The plugin host: finding plugins on disk, checking the user approved
//! them, running them under supervision, and answering what they call.

pub mod admin;
mod approve;
mod calls;
mod discover;
mod host;
mod job;
mod process;
mod registry;
pub mod run;
mod status;
mod supervise;
mod tools;

pub use approve::{ApproveError, approval_digest, approve_plugin};
pub use calls::{NOTICE_CAP, NOTICE_WINDOW, NoticeSink, Notices, PluginCalls};
pub use discover::{Found, Skipped, discover_all, find_plugin};
pub use host::PluginRuntime;
pub use job::{LAST_JOB_PREFIX, PluginJob, RUN_TIMEOUT, last_job_key};
pub use process::{INIT_TIMEOUT, Process, SHUTDOWN_TIMEOUT, SpawnError, SpawnSpec, spawn_and_init};
pub use registry::{PluginRegistry, PluginState};
pub use status::PluginStatus;
pub use supervise::{Backoff, HandlerFactory, Supervision, Supervisors};
pub use tools::{HubPluginTools, TOOL_MAX_BYTES, TOOL_TIMEOUT};
