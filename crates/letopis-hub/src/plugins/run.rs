//! `letopis plugin run <name> <command> [args…]`: one plugin process of its own for
//! one declared command. It works whether or not a hub is running; the plugin must cope with
//! two processes on one data directory (`docs/plugins.md`).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use letopis_config::{Plugins, SecretValues};
use letopis_engine::deps::Deps;
use serde_json::Value;

use super::approve::approval_digest;
use super::calls::{NoticeSink, Notices, PluginCalls};
use super::discover::find_plugin;
use super::process::{SpawnSpec, spawn_and_init};
use super::supervise::declared_secrets;
use crate::build::Hub;
use crate::error::HubError;

/// How long a command may run.
pub const COMMAND_TIMEOUT: Duration = Duration::from_secs(300);

/// What a one-shot run needs from the built hub.
pub struct RunEnv {
    /// The ports the plugin's `capture.add` goes through.
    pub deps: Deps,
    /// The `[plugins]` section: the directory and each plugin's config.
    pub plugins: Plugins,
    /// `general.data_dir`; the plugin's own directory is `<data_dir>/plugins/<name>`.
    pub data_dir: PathBuf,
    /// The user's IANA zone.
    pub time_zone: String,
    /// The stored secrets.
    pub secrets: Arc<SecretValues>,
}

impl RunEnv {
    /// The environment of a built hub.
    pub fn from_hub(hub: &Hub) -> Self {
        Self {
            deps: hub.deps.clone(),
            plugins: hub.config.plugins.clone(),
            data_dir: hub.config.general.data_dir.clone(),
            time_zone: hub
                .config
                .general
                .time_zone
                .iana_name()
                .unwrap_or("UTC")
                .to_string(),
            secrets: hub.secrets.clone(),
        }
    }
}

fn plugin_error(message: impl Into<String>) -> HubError {
    HubError::Plugin(message.into())
}

/// Starts the plugin `name` on its own, runs `command` with `args` ([`COMMAND_TIMEOUT`]),
/// stops the process and returns the command's output. The plugin must be approved as it is on
/// disk now (enabled or not: setup commands come before enabling). Captures it adds are
/// stored; its notices go to `sink`.
///
/// # Errors
///
/// [`HubError::Plugin`] when the plugin is not usable, not approved, the command is not
/// declared (the text lists the declared ones), a declared secret is not stored, or the
/// process fails to start or the command fails; [`HubError::Database`] on store failure.
pub async fn run_command(
    env: &RunEnv,
    name: &str,
    command: &str,
    args: Vec<String>,
    sink: Arc<dyn NoticeSink>,
) -> Result<String, HubError> {
    let root = env
        .plugins
        .dir
        .as_ref()
        .ok_or_else(|| plugin_error("plugins.dir is not set in the config file"))?;
    let found =
        find_plugin(root, name).map_err(|reason| plugin_error(format!("`{name}`: {reason}")))?;
    if !found.manifest.commands.iter().any(|c| c.name == command) {
        let declared: Vec<&str> = found
            .manifest
            .commands
            .iter()
            .map(|c| c.name.as_str())
            .collect();
        let declared = if declared.is_empty() {
            "none".to_string()
        } else {
            declared.join(", ")
        };
        return Err(plugin_error(format!(
            "`{name}` has no command `{command}`; it declares: {declared}"
        )));
    }
    let approved = env.deps.store.plugin_approval(name).await?;
    let digest = approval_digest(&found)
        .await
        .map_err(|e| plugin_error(format!("cannot read the program of `{name}`: {}", e.kind())))?;
    if approved.is_none_or(|a| a.sha256 != digest) {
        return Err(plugin_error(format!(
            "`{name}` is not approved as it is on disk; run `letopis plugin approve {name}`"
        )));
    }
    let secrets = declared_secrets(&found, &env.secrets).map_err(|missing| {
        plugin_error(format!(
            "the secret `{missing}` that `{name}` declares is not stored"
        ))
    })?;
    let config = env
        .plugins
        .entries
        .get(name)
        .and_then(|e| serde_json::to_value(&e.config).ok())
        .and_then(|v| match v {
            Value::Object(map) => Some(map),
            _ => None,
        })
        .unwrap_or_default();
    let handler = PluginCalls::with_sink(
        name,
        found.manifest.sensitive,
        env.deps.clone(),
        Arc::new(Notices::default()),
        sink,
    );
    let spec = SpawnSpec {
        data_dir: env.data_dir.join("plugins").join(name),
        config,
        secrets,
        time_zone: env.time_zone.clone(),
        now: env.deps.clock.now(),
        found,
    };
    let process = spawn_and_init(spec, Arc::new(handler))
        .await
        .map_err(|e| plugin_error(format!("cannot start `{name}`: {e}")))?;
    let result = process
        .connection
        .run_command(command, args, COMMAND_TIMEOUT)
        .await;
    process.stop().await;
    result.map_err(|e| plugin_error(format!("`{name} {command}` failed: {e}")))
}
