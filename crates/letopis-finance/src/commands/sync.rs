//! `sync [account n]`: fetches now, within the day's budget; prints one line per account
//! with its counts or the reason it was skipped. Notices are printed into the output, not
//! sent, and nothing is recorded as notified (the job path does that).

use std::sync::Mutex;

use letopis_plugin_sdk::PluginError;

use super::{Ctx, manage::index, store_err};
use crate::store::account_details;
use crate::sync::{CollectSink, MANUAL_FETCH_LIMIT, from_config, run_batch};

/// `sync [account n]`.
pub(super) async fn sync(ctx: &Ctx, args: &[String]) -> Result<String, PluginError> {
    let only = match args {
        [] => None,
        [n] => {
            let mut conn = ctx
                .store
                .pool()
                .acquire()
                .await
                .map_err(|e| store_err(e.into()))?;
            let accounts = account_details(&mut conn).await.map_err(store_err)?;
            Some(accounts[index(n, accounts.len(), "account")?].id.clone())
        }
        _ => {
            return Err(PluginError::failure("usage: sync [account n]"));
        }
    };
    let notices = Mutex::new(Vec::new());
    let money = from_config(&ctx.config, &ctx.captures);
    let outcome = run_batch(
        &ctx.store,
        &*ctx.provider,
        ctx.clock.now(),
        &ctx.tz,
        MANUAL_FETCH_LIMIT,
        only.as_deref(),
        &CollectSink::new(&notices),
        money.as_ref(),
    )
    .await
    .map_err(|e| PluginError::failure(e.to_string()))?;
    let mut out = String::new();
    let notices = notices.lock().unwrap_or_else(|e| e.into_inner());
    for line in outcome.lines.iter().chain(notices.iter()) {
        out.push_str(line);
        out.push('\n');
    }
    if out.is_empty() {
        out.push_str("Nothing to sync: no active account connection.\n");
    }
    Ok(out)
}
