//! The settings lines of `/status`, through the core [`StatusSource`] port.

use std::sync::Arc;

use async_trait::async_trait;
use jiff::Timestamp;
use letopis_core::model::Role;
use letopis_core::ports::{SettingsRepo, StatusSource};

use crate::settings::SettingsReport;

/// Where the settings came from, whether the last good overlay is in use, and whether they
/// changed after this process started.
pub struct SettingsStatus {
    report: SettingsReport,
    store: Arc<dyn SettingsRepo>,
    started_at: Timestamp,
}

impl SettingsStatus {
    /// A source over what the loader did at start-up and the change log in `store`.
    pub fn new(
        report: SettingsReport,
        store: Arc<dyn SettingsRepo>,
        started_at: Timestamp,
    ) -> Self {
        Self {
            report,
            store,
            started_at,
        }
    }
}

#[async_trait]
impl StatusSource for SettingsStatus {
    /// The chat's lines, byte for byte: the changed line names the apply
    /// command.
    async fn status_lines(&self) -> Vec<String> {
        self.lines("settings changed since start — /settings apply")
            .await
    }
    /// The web's lines: the changed line names the restart, never the command.
    async fn web_status_lines(&self) -> Vec<String> {
        self.lines("settings changed since start; they take effect after a restart")
            .await
    }
}

impl SettingsStatus {
    /// The lines with `changed` as the changed-since-start line: the same facts on both surfaces, only this line differs.
    async fn lines(&self, changed: &str) -> Vec<String> {
        let mut lines = vec![format!(
            "settings: {} section{} from the database",
            self.report.db_sections.len(),
            if self.report.db_sections.len() == 1 {
                ""
            } else {
                "s"
            }
        )];
        if let Some(reason) = &self.report.fallback {
            lines.push(format!(
                "⚠ settings: using the last good overlay — {reason}; fix with /settings or the CLI"
            ));
        }
        // A failed read of the log only drops this line; /status still answers.
        let has_changed = match self.store.settings_history(1).await {
            Ok(rows) => rows.first().is_some_and(|c| c.at > self.started_at),
            Err(error) => {
                tracing::warn!(%error, "settings status: could not read the settings history");
                false
            }
        };
        if has_changed {
            lines.push(changed.to_string());
        }
        lines
    }
}

/// One warning per role whose chain has no trusted provider: sensitive items cannot
/// use that role. The grader is left out (the router refuses sensitive grader requests
/// anyway) and so is a role with no chain. The chains and trust are fixed until the next
/// restart, so the lines are worked out once.
pub struct TrustStatus {
    lines: Vec<String>,
}

impl TrustStatus {
    /// The warnings for `config`'s role chains and its providers' trust.
    ///
    /// # Errors
    ///
    /// [`crate::HubError::Provider`] when a provider cannot be built.
    pub fn from_config(config: &letopis_config::Config) -> Result<Self, crate::HubError> {
        let trust: std::collections::HashMap<String, bool> = crate::providers::providers(config)?
            .iter()
            .map(|provider| (provider.name().to_string(), provider.trusted()))
            .collect();
        let mut roles: Vec<(&str, bool)> = crate::providers::chains(config)
            .into_iter()
            .filter(|(role, chain)| *role != Role::Grader && !chain.is_empty())
            .map(|(role, chain)| {
                let any = chain.iter().any(|name| trust.get(name) == Some(&true));
                (role.as_str(), any)
            })
            .collect();
        roles.sort_unstable();
        let lines = roles
            .into_iter()
            .filter(|(_, any)| !any)
            .map(|(role, _)| format!("⚠ {role}: no trusted model — sensitive items can't use it"))
            .collect();
        Ok(Self { lines })
    }
}

#[async_trait]
impl StatusSource for TrustStatus {
    async fn status_lines(&self) -> Vec<String> {
        self.lines.clone()
    }
}
