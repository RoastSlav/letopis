//! The running plugin host: what `serve` starts and stops.

use std::sync::Arc;
use std::time::Duration;

use letopis_core::ports::PluginApprovalRepo;
use letopis_plugin_sdk::HostHandler;

use super::calls::{Notices, PluginCalls};
use super::registry::PluginRegistry;
use super::supervise::{Backoff, Supervision, Supervisors};
use crate::build::Hub;

/// How long `serve` waits for the plugins to shut down.
const STOP_WITHIN: Duration = Duration::from_secs(6);

/// Every enabled plugin under supervision.
pub struct PluginRuntime {
    supervisors: Supervisors,
}

impl PluginRuntime {
    /// Starts a supervisor for each plugin in `registry`, answering their calls through the
    /// hub's ports.
    pub fn start(registry: Arc<PluginRegistry>, hub: &Hub) -> Self {
        let deps = hub.deps.clone();
        let notices = Arc::new(Notices::default());
        let store: Arc<dyn PluginApprovalRepo> = hub.deps.store.clone();
        let shared = Arc::new(Supervision {
            registry,
            store,
            secrets: hub.secrets.clone(),
            data_dir: hub.config.general.data_dir.clone(),
            time_zone: hub
                .config
                .general
                .time_zone
                .iana_name()
                .unwrap_or("UTC")
                .to_string(),
            clock: hub.deps.clock.clone(),
            handler: Arc::new(move |found| {
                let handler: Arc<dyn HostHandler> = Arc::new(PluginCalls::new(
                    &found.name,
                    found.manifest.sensitive,
                    deps.clone(),
                    notices.clone(),
                ));
                handler
            }),
            backoff: Backoff::default(),
        });
        Self {
            supervisors: Supervisors::start(shared),
        }
    }

    /// Stops every plugin: each gets `shutdown`, then is killed; bounded to a few seconds.
    pub async fn stop(self) {
        self.supervisors.stop(STOP_WITHIN).await;
    }
}
