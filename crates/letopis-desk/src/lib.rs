//! The desktop push-to-talk helper (`letopis-desk`): records the microphone with
//! `pw-record` while a key is held and sends it to the hub's `/v1/voice`.
//! Its only internal dependency is `letopis-client` (ARCHITECTURE.md §2): a sibling of
//! `letopis-collect`, it shares no code with the hub. All logic lives in the lib so
//! tests can call it in-process; the thin binary only wires the CLI.

pub mod cli;
pub mod config;
pub mod follow;
pub mod notify;
pub mod output;
pub mod proc;
pub mod ptt;
pub mod spawn;
pub mod tls;
pub mod upload;
