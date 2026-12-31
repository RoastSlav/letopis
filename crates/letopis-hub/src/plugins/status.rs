//! The plugin lines of `/status`, through the core [`StatusSource`] port.

use std::sync::Arc;

use async_trait::async_trait;
use jiff::Timestamp;
use jiff::tz::TimeZone;
use letopis_core::ports::{KvStore, StatusSource};

use super::job::LAST_JOB_PREFIX;
use super::registry::PluginRegistry;

/// How many characters of a job's summary `/status` shows.
const SUMMARY_CUT: usize = 80;

/// One `plugin <name>: <state>` line per enabled plugin, then one line per plugin job that
/// has run.
pub struct PluginStatus {
    registry: Arc<PluginRegistry>,
    last_runs: Option<(Arc<dyn KvStore>, TimeZone)>,
}

impl PluginStatus {
    /// A source over `registry`.
    pub fn new(registry: Arc<PluginRegistry>) -> Self {
        Self {
            registry,
            last_runs: None,
        }
    }

    /// Also shows each job's last run, read from `store`, with its time in `tz`.
    #[must_use]
    pub fn with_last_runs(mut self, store: Arc<dyn KvStore>, tz: TimeZone) -> Self {
        self.last_runs = Some((store, tz));
        self
    }
}

/// `plugin <name> <job>: ok|failed HH:MM — <summary cut to 80 characters>`.
fn job_line(name: &str, job: &str, value: &serde_json::Value, tz: &TimeZone) -> Option<String> {
    let ok = value.get("ok")?.as_bool()?;
    let at: Timestamp = serde_json::from_value(value.get("at")?.clone()).ok()?;
    let summary = value.get("summary").and_then(|s| s.as_str()).unwrap_or("");
    let cut: String = summary.chars().take(SUMMARY_CUT).collect();
    let dots = if summary.chars().count() > SUMMARY_CUT {
        "…"
    } else {
        ""
    };
    let when = at.to_zoned_datetime(tz.clone()).strftime("%H:%M");
    let state = if ok { "ok" } else { "failed" };
    Some(format!("plugin {name} {job}: {state} {when} — {cut}{dots}"))
}

#[async_trait]
impl StatusSource for PluginStatus {
    async fn status_lines(&self) -> Vec<String> {
        let mut lines = self.registry.status_lines();
        let Some((store, tz)) = &self.last_runs else {
            return lines;
        };
        let Ok(keys) = store.kv_keys(LAST_JOB_PREFIX).await else {
            return lines;
        };
        for key in keys {
            let Some(rest) = key.strip_prefix(LAST_JOB_PREFIX) else {
                continue;
            };
            let Some((name, job)) = rest.split_once(':') else {
                continue;
            };
            if self.registry.state(name).is_none() {
                continue;
            }
            if let Ok(Some(value)) = store.kv_get(&key).await
                && let Some(line) = job_line(name, job, &value, tz)
            {
                lines.push(line);
            }
        }
        lines
    }
}
