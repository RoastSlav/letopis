//! The restart drain: when the settings watcher asks for a restart, the hub
//! first lets its running jobs finish — the lanes claim nothing new and end as soon as
//! no handler runs — while the web, API and chat listeners stay up and keep serving,
//! for at most [`RESTART_DRAIN_LIMIT`]. A job still running at the limit is cancelled,
//! as today, and comes back after its lease.

use std::future::Future;
use std::time::Duration;

use tokio::sync::watch;

use crate::error::HubError;

/// How long a restart waits for the running jobs: above the main lane's 9-minute
/// handler timeout, so an idle hub restarts in about 10 seconds and a running job
/// finishes first. A longer job (dream, eval) is cancelled at the limit, as today.
pub(super) const RESTART_DRAIN_LIMIT: Duration = Duration::from_secs(10 * 60);

/// Runs the hub until it ends. `lanes` (the workers) and `services` (the listeners)
/// race as today: whichever ends first ends the hub. When `restart` returns `Ok` — a
/// restart request — the hub sets `drain`, waits for `lanes` while still polling
/// `services` (the listeners lose no events), at most `limit`; at the limit the lanes
/// are cancelled with a warning. An `Err` from `restart` ends at once with it, and
/// `services` ending during the wait ends the hub with its result.
///
/// # Errors
///
/// Whatever `lanes`, `services` or `restart` returned; the limit itself is `Ok`.
pub(super) async fn until_restart<L, S, R>(
    lanes: L,
    services: S,
    restart: R,
    drain: watch::Sender<bool>,
    limit: Duration,
) -> Result<(), HubError>
where
    L: Future<Output = Result<(), HubError>>,
    S: Future<Output = Result<(), HubError>>,
    R: Future<Output = Result<(), HubError>>,
{
    tokio::pin!(lanes);
    tokio::pin!(services);
    tokio::pin!(restart);
    tokio::select! {
        lanes_result = &mut lanes => lanes_result,
        services_result = &mut services => services_result,
        restart_result = &mut restart => match restart_result {
            Ok(()) => drain_wait(&mut lanes, &mut services, &drain, limit).await,
            Err(error) => Err(error),
        },
    }
}

/// The wait after a restart request: `drain` is set, the lanes end when no handler
/// runs, `services` is still polled so the listeners keep serving, and `limit` cancels
/// what is left.
async fn drain_wait<L, S>(
    lanes: &mut L,
    services: &mut S,
    drain: &watch::Sender<bool>,
    limit: Duration,
) -> Result<(), HubError>
where
    L: Future<Output = Result<(), HubError>> + Unpin,
    S: Future<Output = Result<(), HubError>> + Unpin,
{
    // A send with no receiver fails; there is nothing to report — without receivers
    // the lanes would end on their own.
    let _ = drain.send(true);
    let deadline = tokio::time::sleep(limit);
    tokio::select! {
        lanes_result = lanes => lanes_result,
        services_result = services => services_result,
        _ = deadline => {
            tracing::warn!("settings: jobs still running after the restart wait; cancelling them");
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::sync::Notify;

    /// A restart waits for the lanes and keeps serving: the services future records
    /// that it was polled after the drain flag, and the lanes end once it has. If the
    /// wait stopped polling services, the record never happens and the lanes never end.
    #[tokio::test]
    async fn a_restart_waits_for_the_lanes_and_keeps_serving() {
        let (drain_tx, drain_rx) = watch::channel(false);
        let saw_drain = Arc::new(AtomicBool::new(false));
        let notify = Arc::new(Notify::new());
        let rx = drain_rx.clone();
        let saw_for_services = saw_drain.clone();
        let notify_for_services = notify.clone();
        let services = async move {
            loop {
                tokio::time::sleep(Duration::from_millis(1)).await;
                if *rx.borrow() && !saw_for_services.swap(true, Ordering::SeqCst) {
                    notify_for_services.notify_waiters();
                }
            }
        };
        let lanes = async move {
            notify.notified().await;
            Ok(())
        };
        let restart = async { Ok(()) };
        let result = tokio::time::timeout(
            Duration::from_secs(5),
            until_restart(lanes, services, restart, drain_tx, Duration::from_secs(2)),
        )
        .await
        .expect("the hub ends when the lanes finish during the wait");
        assert!(result.is_ok(), "the hub ends Ok once the lanes drain");
        assert!(
            saw_drain.load(Ordering::SeqCst),
            "services was polled after the drain flag"
        );
    }

    /// A restart gives up at the limit: the lanes never finish, the wait ends at the
    /// short limit and the hub ends Ok, the lanes cancelled. Without the limit the
    /// pending lanes would hold the hub forever and the timeout would fire.
    #[tokio::test]
    async fn a_restart_gives_up_at_the_limit() {
        let (drain_tx, drain_rx) = watch::channel(false);
        drop(drain_rx);
        let lanes = std::future::pending::<Result<(), HubError>>();
        let services = std::future::pending::<Result<(), HubError>>();
        let restart = async { Ok(()) };
        let result = tokio::time::timeout(
            Duration::from_secs(5),
            until_restart(
                lanes,
                services,
                restart,
                drain_tx,
                Duration::from_millis(50),
            ),
        )
        .await
        .expect("the limit ends the wait");
        assert!(
            result.is_ok(),
            "the hub ends Ok at the limit, the lanes cancelled"
        );
    }

    /// Services ending ends the hub without draining: the services future resolves
    /// first, the hub ends with its result, and no drain flag was ever sent.
    #[tokio::test]
    async fn services_ending_ends_the_hub_without_draining() {
        let (drain_tx, drain_rx) = watch::channel(false);
        let lanes = std::future::pending::<Result<(), HubError>>();
        let services = async { Ok(()) };
        let restart = std::future::pending::<Result<(), HubError>>();
        let result = tokio::time::timeout(
            Duration::from_secs(5),
            until_restart(lanes, services, restart, drain_tx, Duration::from_secs(2)),
        )
        .await
        .expect("services ending ends the hub at once");
        assert!(result.is_ok(), "the hub ends with services' result");
        assert!(!*drain_rx.borrow(), "no drain was requested");
    }

    /// A failed restart ends the hub at once with its error, and no drain was sent.
    #[tokio::test]
    async fn a_failed_restart_ends_the_hub_at_once() {
        let (drain_tx, drain_rx) = watch::channel(false);
        let lanes = std::future::pending::<Result<(), HubError>>();
        let services = std::future::pending::<Result<(), HubError>>();
        let restart = async { Err(HubError::Settings("watcher failed".to_string())) };
        let result = tokio::time::timeout(
            Duration::from_secs(5),
            until_restart(lanes, services, restart, drain_tx, Duration::from_secs(2)),
        )
        .await
        .expect("a failed restart ends the hub at once");
        let error = result.unwrap_err();
        assert!(error.to_string().contains("watcher failed"), "{error}");
        assert!(!*drain_rx.borrow(), "no drain was requested");
    }

    /// The lanes ending first ends the hub without draining: today's behaviour — the
    /// workers ending end the hub, whatever the watcher would have said.
    #[tokio::test]
    async fn lanes_ending_first_ends_the_hub_without_draining() {
        let (drain_tx, drain_rx) = watch::channel(false);
        let lanes = async { Ok(()) };
        let services = std::future::pending::<Result<(), HubError>>();
        let restart = std::future::pending::<Result<(), HubError>>();
        let result = tokio::time::timeout(
            Duration::from_secs(5),
            until_restart(lanes, services, restart, drain_tx, Duration::from_secs(2)),
        )
        .await
        .expect("the lanes ending ends the hub at once");
        assert!(result.is_ok(), "the hub ends with the lanes' result");
        assert!(!*drain_rx.borrow(), "no drain was requested");
    }

    /// Services ending during the drain wait ends the hub at once with its result —
    /// that is SIGTERM: the wait does not hold the hub. The services future ends only
    /// after the drain flag is set, so the wait is what ends it; the 10 s budget is
    /// below the 60 s limit, so a wait that ignored services would fail it.
    #[tokio::test]
    async fn services_ending_during_the_wait_ends_the_hub() {
        let (drain_tx, drain_rx) = watch::channel(false);
        let rx = drain_rx.clone();
        let lanes = std::future::pending::<Result<(), HubError>>();
        let services = async move {
            let mut rx = rx;
            while !*rx.borrow() {
                if rx.changed().await.is_err() {
                    return Err(HubError::Settings("sender gone".into()));
                }
            }
            Ok(())
        };
        let restart = async { Ok(()) };
        let result = tokio::time::timeout(
            Duration::from_secs(10),
            until_restart(lanes, services, restart, drain_tx, Duration::from_secs(60)),
        )
        .await
        .expect("services ending during the wait ends the hub at once");
        assert!(result.is_ok(), "the hub ends with services' result");
    }
}
