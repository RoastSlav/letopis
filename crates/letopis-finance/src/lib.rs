//! The Letopis finance plugin: read-only bank data through Enable Banking. This crate is a
//! library (everything) plus a thin binary that serves the plugin protocol on stdio.
//! Stdout is the protocol: nothing here prints to it.

pub mod clock;
pub mod commands;
pub mod config;
pub mod eb;
pub mod jwt;
pub mod plugin;
pub mod provider;
pub mod store;
pub mod sync;
pub mod tools;

pub use clock::{Clock, FixedClock, SystemClock};
pub use config::{Config, ConfigError};
pub use eb::EnableBankingClient;
pub use jwt::{JwtError, JwtSigner};
pub use plugin::FinancePlugin;
pub use provider::{Provider, ProviderError};
