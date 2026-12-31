//! The registry: one entry per enabled plugin with its manifest, whether it may start, how
//! its process is doing and the live connection.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{PoisonError, RwLock};

use letopis_config::{PluginEntry, Plugins};
use letopis_core::error::StoreError;
use letopis_core::ports::PluginApprovalRepo;
use letopis_plugin_sdk::{Connection, Manifest};
use tracing::warn;

use super::approve::approval_digest;
use super::discover::{Found, find_plugin};
use crate::scheduler::PluginSchedule;

/// Whether an enabled plugin may start, and how its process is doing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PluginState {
    /// Found, and its approval digest matches; not started yet.
    Approved,
    /// Found, but never approved or the manifest or program changed since.
    NotApproved,
    /// Not usable; the reason is one line for `/status`.
    Skipped(String),
    /// The process is being started and initialized.
    Starting,
    /// Initialized and running.
    Running,
    /// A declared secret is not stored; the plugin is not started. Holds the secret's name.
    MissingSecret(String),
    /// The last start or run failed; the supervisor retries after a delay.
    Failed {
        /// What went wrong, in one line.
        error: String,
        /// How many restarts have been tried.
        restarts: u32,
    },
}

impl PluginState {
    /// The words `/status` shows after `plugin <name>:`.
    pub fn label(&self) -> String {
        match self {
            Self::Approved => "approved".to_string(),
            Self::NotApproved => "not approved".to_string(),
            Self::Skipped(reason) => format!("skipped: {reason}"),
            Self::Starting => "starting".to_string(),
            Self::Running => "running".to_string(),
            Self::MissingSecret(name) => format!("missing secret {name}"),
            Self::Failed { error, restarts } => {
                format!("failed: {error} (restarts: {restarts})")
            }
        }
    }
}

struct Entry {
    found: Option<Found>,
    config: PluginEntry,
    state: PluginState,
    connection: Option<Connection>,
}

/// What the hub knows about its enabled plugins.
pub struct PluginRegistry {
    dir: Option<PathBuf>,
    entries: RwLock<BTreeMap<String, Entry>>,
}

impl PluginRegistry {
    /// Looks at every enabled plugin in `config`: finds it under `plugins.dir`, compares the
    /// hash of its program with the approval, and logs a warning for each one that cannot
    /// start. Plugins that are not enabled are left out.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the approvals cannot be read.
    pub async fn scan(
        store: &dyn PluginApprovalRepo,
        config: &Plugins,
    ) -> Result<Self, StoreError> {
        let mut entries = BTreeMap::new();
        for (name, entry) in config.entries.iter().filter(|(_, e)| e.enabled) {
            let (found, state) = evaluate(store, config.dir.as_deref(), name).await?;
            if state != PluginState::Approved {
                warn!(plugin = %name, "plugin not started: {}", state.label());
            }
            entries.insert(
                name.clone(),
                Entry {
                    found,
                    config: entry.clone(),
                    state,
                    connection: None,
                },
            );
        }
        Ok(Self {
            dir: config.dir.clone(),
            entries: RwLock::new(entries),
        })
    }

    /// Looks at the plugin on disk again, right before a (re)spawn: finds it, digests the
    /// manifest and program and compares with the approval. The entry's state and its
    /// [`Found`] are refreshed; the fresh [`Found`] comes back only when the plugin is
    /// approved now, so what is started is exactly what was digested.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the approvals cannot be read.
    pub async fn recheck(
        &self,
        store: &dyn PluginApprovalRepo,
        name: &str,
    ) -> Result<Option<Found>, StoreError> {
        let (found, state) = evaluate(store, self.dir.as_deref(), name).await?;
        let approved = (state == PluginState::Approved)
            .then(|| found.clone())
            .flatten();
        if let Some(entry) = self.write().get_mut(name) {
            entry.found = found;
            entry.state = state;
        }
        Ok(approved)
    }

    /// Records how the plugin's process is doing.
    pub fn set_state(&self, name: &str, state: PluginState) {
        if let Some(entry) = self.write().get_mut(name) {
            entry.state = state;
        }
    }

    /// Records (or clears) the live connection of a plugin.
    pub fn set_connection(&self, name: &str, connection: Option<Connection>) {
        if let Some(entry) = self.write().get_mut(name) {
            entry.connection = connection;
        }
    }

    /// The live connection of a running plugin, for the callers that use its jobs, tools and
    /// commands.
    pub fn connection(&self, name: &str) -> Option<Connection> {
        self.read().get(name).and_then(|e| e.connection.clone())
    }

    /// Names of the plugins the supervisors should run: enabled ones, whatever their state
    /// (a supervisor rechecks before every start).
    pub fn names(&self) -> Vec<String> {
        self.read().keys().cloned().collect()
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, BTreeMap<String, Entry>> {
        self.entries.write().unwrap_or_else(PoisonError::into_inner)
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, BTreeMap<String, Entry>> {
        self.entries.read().unwrap_or_else(PoisonError::into_inner)
    }

    /// The parsed manifest of an enabled plugin that was found.
    pub fn manifest(&self, name: &str) -> Option<Manifest> {
        self.read()
            .get(name)
            .and_then(|e| e.found.as_ref())
            .map(|f| f.manifest.clone())
    }

    /// The state of an enabled plugin.
    pub fn state(&self, name: &str) -> Option<PluginState> {
        self.read().get(name).map(|e| e.state.clone())
    }

    /// The config entry of an enabled plugin.
    pub fn config(&self, name: &str) -> Option<PluginEntry> {
        self.read().get(name).map(|e| e.config.clone())
    }

    /// The plugins that may start now: enabled, found and approved, by name.
    pub fn startable(&self) -> Vec<Found> {
        self.read()
            .values()
            .filter(|e| e.state == PluginState::Approved)
            .filter_map(|e| e.found.clone())
            .collect()
    }

    /// The plugins whose jobs may be queued: enabled, found and past the approval check at
    /// their last start (any state but not approved, skipped or missing a secret), with the
    /// manifest's jobs. Read from the cached state; nothing is hashed here.
    pub fn schedules(&self) -> Vec<PluginSchedule> {
        self.read()
            .iter()
            .filter(|(_, e)| {
                !matches!(
                    e.state,
                    PluginState::NotApproved
                        | PluginState::Skipped(_)
                        | PluginState::MissingSecret(_)
                )
            })
            .filter_map(|(name, e)| {
                let manifest = &e.found.as_ref()?.manifest;
                Some(PluginSchedule {
                    name: name.clone(),
                    jobs: manifest
                        .jobs
                        .iter()
                        .map(|j| (j.name.clone(), j.every_minutes))
                        .collect(),
                })
            })
            .filter(|s| !s.jobs.is_empty())
            .collect()
    }

    /// One line per enabled plugin for `/status`: `plugin <name>: <state>`.
    pub fn status_lines(&self) -> Vec<String> {
        self.read()
            .iter()
            .map(|(name, e)| format!("plugin {name}: {}", e.state.label()))
            .collect()
    }
}

/// Finds the plugin and compares its digest with the approval.
async fn evaluate(
    store: &dyn PluginApprovalRepo,
    dir: Option<&std::path::Path>,
    name: &str,
) -> Result<(Option<Found>, PluginState), StoreError> {
    let Some(root) = dir else {
        return Ok((None, PluginState::Skipped("plugins.dir is not set".into())));
    };
    Ok(match find_plugin(root, name) {
        Err(reason) => (None, PluginState::Skipped(reason)),
        Ok(found) => {
            let state = check_approval(store, &found).await?;
            (Some(found), state)
        }
    })
}

/// Approved when the stored hash equals the hash of the program on disk now.
async fn check_approval(
    store: &dyn PluginApprovalRepo,
    found: &Found,
) -> Result<PluginState, StoreError> {
    let Some(approval) = store.plugin_approval(&found.name).await? else {
        return Ok(PluginState::NotApproved);
    };
    Ok(match approval_digest(found).await {
        Ok(hash) if hash == approval.sha256 => PluginState::Approved,
        Ok(_) => PluginState::NotApproved,
        Err(e) => PluginState::Skipped(format!("cannot read the program: {}", e.kind())),
    })
}
