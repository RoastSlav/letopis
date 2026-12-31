//! Supervision: one task per enabled plugin that starts it, watches it, restarts it with a
//! growing delay, and stops it when the hub does.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use letopis_config::SecretValues;
use letopis_core::ports::{Clock, PluginApprovalRepo};
use letopis_plugin_sdk::HostHandler;
use secrecy::ExposeSecret;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tracing::{info, warn};

use super::discover::Found;
use super::process::{SpawnSpec, spawn_and_init};
use super::registry::{PluginRegistry, PluginState};

/// Restart delays: the first, the largest, and how long a plugin must run well for the delay
/// to start over.
#[derive(Debug, Clone, Copy)]
pub struct Backoff {
    /// The delay before the first restart (1 s); each later one doubles.
    pub initial: Duration,
    /// The largest delay (5 min).
    pub max: Duration,
    /// A run at least this long resets the delay to `initial` (10 min).
    pub healthy: Duration,
}

impl Default for Backoff {
    fn default() -> Self {
        Self {
            initial: Duration::from_secs(1),
            max: Duration::from_secs(300),
            healthy: Duration::from_secs(600),
        }
    }
}

/// Builds the handler that answers a plugin's calls to the hub.
pub type HandlerFactory = Arc<dyn Fn(&Found) -> Arc<dyn HostHandler> + Send + Sync>;

/// What every supervisor shares.
pub struct Supervision {
    /// The registry the supervisors update.
    pub registry: Arc<PluginRegistry>,
    /// Where approvals are read, before every start.
    pub store: Arc<dyn PluginApprovalRepo>,
    /// The decrypted stored secrets; only the declared ones are handed out.
    pub secrets: Arc<SecretValues>,
    /// `<general.data_dir>`; a plugin's own directory is `<data_dir>/plugins/<name>`.
    pub data_dir: PathBuf,
    /// The user's IANA zone.
    pub time_zone: String,
    /// The clock `initialize` reads `now` from.
    pub clock: Arc<dyn Clock>,
    /// Builds the handler for each start.
    pub handler: HandlerFactory,
    /// The restart delays.
    pub backoff: Backoff,
}

/// The running supervisors.
pub struct Supervisors {
    stop: watch::Sender<bool>,
    tasks: Vec<JoinHandle<()>>,
}

impl Supervisors {
    /// Starts one supervisor per enabled plugin in the registry.
    pub fn start(shared: Arc<Supervision>) -> Self {
        let (stop, rx) = watch::channel(false);
        let tasks = shared
            .registry
            .names()
            .into_iter()
            .map(|name| tokio::spawn(supervise(name, shared.clone(), rx.clone())))
            .collect();
        Self { stop, tasks }
    }

    /// Tells every supervisor to stop (each plugin gets `shutdown`, then is killed) and waits
    /// for them for at most `within`; any still running after that are aborted, and their
    /// processes die with them (`kill_on_drop`).
    pub async fn stop(self, within: Duration) {
        let _ = self.stop.send(true);
        let deadline = Instant::now() + within;
        for mut task in self.tasks {
            if tokio::time::timeout_at(deadline, &mut task).await.is_err() {
                task.abort();
            }
        }
    }
}

/// Resolves when the stop signal is set or its sender is gone.
async fn stopped(rx: &mut watch::Receiver<bool>) {
    loop {
        if *rx.borrow() || rx.changed().await.is_err() {
            return;
        }
    }
}

/// Sleeps `delay` unless the hub stops first; true when it is stopping.
async fn sleep_or_stop(delay: Duration, rx: &mut watch::Receiver<bool>) -> bool {
    tokio::select! {
        () = tokio::time::sleep(delay) => false,
        () = stopped(rx) => true,
    }
}

/// The declared secrets with their values, or the name of the first one that is not stored.
pub(super) fn declared_secrets(
    found: &Found,
    stored: &SecretValues,
) -> Result<BTreeMap<String, String>, String> {
    let mut out = BTreeMap::new();
    for name in &found.manifest.secrets {
        let value = stored.get(name).ok_or_else(|| name.clone())?;
        out.insert(name.clone(), value.expose_secret().to_string());
    }
    Ok(out)
}

/// The plugin's `[plugins.<name>] config` as a JSON object.
fn json_config(shared: &Supervision, name: &str) -> serde_json::Map<String, serde_json::Value> {
    shared
        .registry
        .config(name)
        .and_then(|entry| serde_json::to_value(entry.config).ok())
        .and_then(|value| match value {
            serde_json::Value::Object(map) => Some(map),
            _ => None,
        })
        .unwrap_or_default()
}

/// One plugin's life: recheck, start, watch, restart, until the hub stops or the plugin
/// cannot be started any more (not approved, missing secret).
async fn supervise(name: String, shared: Arc<Supervision>, mut stop: watch::Receiver<bool>) {
    let mut delay = shared.backoff.initial;
    let mut restarts: u32 = 0;
    while !*stop.borrow() {
        // The approval digest is checked right before every spawn, so a restart never runs a
        // swapped program or an edited manifest.
        let found = match shared.registry.recheck(&*shared.store, &name).await {
            Ok(Some(found)) => found,
            Ok(None) => {
                let state = shared.registry.state(&name).map(|s| s.label());
                warn!(plugin = %name, "plugin not started: {}", state.unwrap_or_default());
                return;
            }
            Err(e) => {
                restarts += 1;
                let error = format!("cannot read the approvals: {e}");
                shared
                    .registry
                    .set_state(&name, PluginState::Failed { error, restarts });
                if sleep_or_stop(delay, &mut stop).await {
                    return;
                }
                delay = (delay * 2).min(shared.backoff.max);
                continue;
            }
        };
        let secrets = match declared_secrets(&found, &shared.secrets) {
            Ok(secrets) => secrets,
            Err(missing) => {
                warn!(plugin = %name, secret = %missing, "plugin not started: a declared secret is not stored");
                shared
                    .registry
                    .set_state(&name, PluginState::MissingSecret(missing));
                return;
            }
        };
        shared.registry.set_state(&name, PluginState::Starting);
        let spec = SpawnSpec {
            data_dir: shared.data_dir.join("plugins").join(&name),
            config: json_config(&shared, &name),
            secrets,
            time_zone: shared.time_zone.clone(),
            now: shared.clock.now(),
            found: found.clone(),
        };
        match spawn_and_init(spec, (shared.handler)(&found)).await {
            Err(e) => {
                restarts += 1;
                warn!(plugin = %name, error = %e, restarts, "plugin failed to start");
                shared.registry.set_state(
                    &name,
                    PluginState::Failed {
                        error: e.to_string(),
                        restarts,
                    },
                );
            }
            Ok(mut process) => {
                shared
                    .registry
                    .set_connection(&name, Some(process.connection.clone()));
                shared.registry.set_state(&name, PluginState::Running);
                info!(plugin = %name, "plugin running");
                let started = Instant::now();
                let closed = process.connection.clone();
                tokio::select! {
                    how = process.exited() => {
                        shared.registry.set_connection(&name, None);
                        process.connection.close();
                        restarts += 1;
                        warn!(plugin = %name, restarts, "plugin {how}");
                        shared.registry.set_state(
                            &name,
                            PluginState::Failed { error: how, restarts },
                        );
                        if started.elapsed() >= shared.backoff.healthy {
                            delay = shared.backoff.initial;
                        }
                    }
                    () = closed.closed() => {
                        // The plugin closed its stdout (or broke the protocol) but still
                        // runs: kill it and start it again like any other failure.
                        shared.registry.set_connection(&name, None);
                        process.kill().await;
                        restarts += 1;
                        warn!(plugin = %name, restarts, "plugin connection closed");
                        shared.registry.set_state(
                            &name,
                            PluginState::Failed { error: "connection closed".into(), restarts },
                        );
                        if started.elapsed() >= shared.backoff.healthy {
                            delay = shared.backoff.initial;
                        }
                    }
                    () = stopped(&mut stop) => {
                        shared.registry.set_connection(&name, None);
                        process.stop().await;
                        shared.registry.set_state(&name, PluginState::Approved);
                        return;
                    }
                }
            }
        }
        if sleep_or_stop(delay, &mut stop).await {
            return;
        }
        delay = (delay * 2).min(shared.backoff.max);
    }
}
