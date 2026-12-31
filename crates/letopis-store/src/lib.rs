//! PostgreSQL adapters for the store ports in `letopis_core::ports` (see ARCHITECTURE.md).

mod api_clients;
mod app_chat;
mod attention;
#[cfg(test)]
mod capture_repair_tests;
mod captures;
mod changelog;
#[cfg(test)]
mod channel_prefix_tests;
mod collections;
mod error;
mod evidence;
mod golden;
mod items;
mod jobs;
mod knowledge;
mod kv;
mod locks;
mod mentions;
mod pages;
mod passive;
mod plugins;
mod pool;
mod proposals;
mod review;
mod search;
mod secrets;
#[cfg(test)]
mod sensitivity_tests;
mod settings;
mod simple;
mod sql;
mod test_db;
mod time;
mod turns;
mod undo;
#[cfg(test)]
mod undo_backfill_tests;
mod usage;
mod web_auth;

pub use pool::PgStore;
pub use test_db::TestDatabase;
