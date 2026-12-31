//! The user's setup commands, run with `letopis plugin run finance <command> [args…]`.
//! Output is plain text for the terminal; it never contains session ids, codes, tokens or
//! full IBANs.

mod complete;
mod connect;
mod manage;
mod sync;

use std::sync::Arc;

use jiff::tz::TimeZone;
use letopis_plugin_sdk::PluginError;

use crate::clock::Clock;
use crate::config::Config;
use crate::provider::{Provider, ProviderError};
use crate::store::{Store, StoreError};
use crate::sync::HostCaptures;

/// What every command works with.
pub struct Ctx {
    /// The validated configuration.
    pub config: Config,
    /// The bank-data provider.
    pub provider: Arc<dyn Provider>,
    /// The plugin's database.
    pub store: Store,
    /// The time source.
    pub clock: Arc<dyn Clock>,
    /// The user's time zone: the fetch day is its day.
    pub tz: TimeZone,
    /// The host's `capture.add` port, once initialized; `None` in a tool-only context.
    pub captures: Option<HostCaptures>,
}

/// Runs the named command.
pub async fn run(ctx: &Ctx, command: &str, args: Vec<String>) -> Result<String, PluginError> {
    match command {
        "check" => connect::check(ctx).await,
        "banks" => connect::banks(ctx, &args).await,
        "connect" => connect::connect(ctx, &args).await,
        "complete" => complete::complete(ctx, &args).await,
        "sync" => sync::sync(ctx, &args).await,
        "accounts" => manage::accounts(ctx).await,
        "label" => manage::label(ctx, &args).await,
        "include" => manage::include(ctx, &args).await,
        "disconnect" => manage::disconnect(ctx, &args).await,
        "delete" => manage::delete(ctx, &args).await,
        other => Err(PluginError::failure(format!("unknown command `{other}`"))),
    }
}

pub(crate) fn provider_err(e: ProviderError) -> PluginError {
    PluginError::failure(e.to_string())
}

pub(crate) fn store_err(e: StoreError) -> PluginError {
    PluginError::failure(e.to_string())
}
