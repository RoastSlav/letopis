//! `/trust provider:<n> confirm:<bool>` and `/untrust provider:<n>`: which models may
//! receive sensitive personal data, through the [`SettingsAdmin`] port. `/trust` without
//! `confirm:true` only shows the warning.

use super::{Reply, text};
use letopis_core::chat::Command;
use letopis_core::ports::SettingsAdmin;
use std::sync::Arc;

/// Runs one `/trust` or `/untrust` command.
pub(super) async fn run(admin: Option<&Arc<dyn SettingsAdmin>>, cmd: &Command) -> Reply {
    let Some(admin) = admin else {
        return text("Settings are not available here.");
    };
    let option = |name: &str| {
        cmd.options
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.trim())
            .filter(|v| !v.is_empty())
    };
    let Some(provider) = option("provider") else {
        return text("Which provider? Try /trust provider:codex confirm:true.");
    };
    let result = if cmd.name == "untrust" {
        admin.untrust(provider).await
    } else {
        admin
            .trust(provider, option("confirm") == Some("true"))
            .await
    };
    text(result.unwrap_or_else(|err| format!("Trust failed: {err}")))
}
