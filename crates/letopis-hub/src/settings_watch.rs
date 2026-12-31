//! The restart watcher: `settings apply` leaves a flag in the key-value store; the
//! running hub notices it and exits cleanly, and compose brings it back with the new settings.

use std::time::Duration;

use jiff::Timestamp;
use letopis_core::ports::KvStore;

use crate::error::HubError;
use crate::settings_ops::RESTART_REQUESTED_KEY;

/// How often the production hub looks for the flag.
pub const POLL_INTERVAL: Duration = Duration::from_secs(10);

/// Polls the restart flag every `interval`. A flag set after `started_at` is deleted and ends
/// the task with `Ok(())` (which ends `serve`); a flag from before this process started, or one
/// that is not a time, is deleted silently. Returns `Ok(())` on `shutdown` too. A store failure
/// on one poll is logged and tried again next time.
///
/// # Errors
///
/// Never today; the result type matches the other tasks `serve` races.
pub async fn run(
    store: &dyn KvStore,
    started_at: Timestamp,
    interval: Duration,
    shutdown: impl std::future::Future<Output = ()>,
) -> Result<(), HubError> {
    tokio::pin!(shutdown);
    let mut ticker = tokio::time::interval(interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            () = &mut shutdown => return Ok(()),
            _ = ticker.tick() => {}
        }
        match poll(store, started_at).await {
            Ok(true) => {
                tracing::info!("settings: restart requested");
                return Ok(());
            }
            Ok(false) => {}
            Err(err) => tracing::warn!(error = %err, "settings: could not check the restart flag"),
        }
    }
}

/// One look at the flag: `true` when a restart was asked for after `started_at`.
async fn poll(store: &dyn KvStore, started_at: Timestamp) -> Result<bool, HubError> {
    let Some(flag) = store.kv_get(RESTART_REQUESTED_KEY).await? else {
        return Ok(false);
    };
    store.kv_delete(RESTART_REQUESTED_KEY).await?;
    let requested = flag.as_str().and_then(|s| s.parse::<Timestamp>().ok());
    Ok(requested.is_some_and(|at| at > started_at))
}
