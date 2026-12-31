//! The plugin job handler: one run of a manifest job on the plugin's live connection.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use jiff::{SignedDuration, Timestamp};
use letopis_core::job::Job;
use letopis_engine::deps::Deps;
use letopis_engine::worker::{JobFailure, JobHandler};
use letopis_plugin_sdk::HostError;
use serde::Deserialize;
use tracing::{info, warn};

use super::registry::PluginRegistry;

/// How long `job.run` may take: under the plugin lane's 9-minute handler timeout.
pub const RUN_TIMEOUT: Duration = Duration::from_secs(8 * 60);
/// While the plugin is not running, the job comes back after this long.
const WAIT_STEP: SignedDuration = SignedDuration::from_mins(1);
/// A job whose slot started longer ago than this and still finds no running plugin is given
/// up; the next slot tries again.
const GIVE_UP_AFTER: SignedDuration = SignedDuration::from_mins(10);

/// What every key of a plugin job's last run starts with.
pub const LAST_JOB_PREFIX: &str = "plugin:last_job:";

/// The kv key holding a plugin job's last run: `{at, ok, summary}`.
#[must_use]
pub fn last_job_key(plugin: &str, job: &str) -> String {
    format!("{LAST_JOB_PREFIX}{plugin}:{job}")
}

#[derive(Deserialize)]
struct Payload {
    plugin: String,
    job: String,
    slot_start: Timestamp,
}

/// Runs `plugin_job` jobs; they ride their own lane, one at a time.
pub struct PluginJob {
    registry: Arc<PluginRegistry>,
    deps: Deps,
}

impl PluginJob {
    /// A handler over the registry's live connections.
    pub fn new(registry: Arc<PluginRegistry>, deps: Deps) -> Self {
        Self { registry, deps }
    }

    async fn record(&self, plugin: &str, job: &str, ok: bool, summary: &str) {
        let value = serde_json::json!({
            "at": self.deps.clock.now(),
            "ok": ok,
            "summary": summary,
        });
        if let Err(e) = self
            .deps
            .store
            .kv_set(&last_job_key(plugin, job), &value)
            .await
        {
            warn!(plugin, job, error = %e, "could not store the plugin job's last run");
        }
    }
}

#[async_trait]
impl JobHandler for PluginJob {
    async fn run(&self, job: &Job) -> Result<(), JobFailure> {
        let p: Payload = serde_json::from_value(job.payload.clone())
            .map_err(|e| JobFailure::GiveUp(format!("bad plugin job payload: {e}")))?;
        let now = self.deps.clock.now();
        let Some(connection) = self.registry.connection(&p.plugin) else {
            if now.duration_since(p.slot_start) > GIVE_UP_AFTER {
                warn!(plugin = %p.plugin, job = %p.job, "plugin not running; giving this slot up");
                return Err(JobFailure::GiveUp(format!(
                    "plugin {} is not running",
                    p.plugin
                )));
            }
            return Err(JobFailure::Wait(now + WAIT_STEP));
        };
        match connection.run_job(&p.job, now, RUN_TIMEOUT).await {
            Ok(summary) => {
                info!(plugin = %p.plugin, job = %p.job, "plugin job done: {summary}");
                self.record(&p.plugin, &p.job, true, &summary).await;
                Ok(())
            }
            Err(e) => {
                let why = match &e {
                    HostError::Remote { message, .. } => message.clone(),
                    other => other.to_string(),
                };
                warn!(plugin = %p.plugin, job = %p.job, "plugin job failed: {why}");
                self.record(&p.plugin, &p.job, false, &why).await;
                Err(JobFailure::Retry(why))
            }
        }
    }
}
