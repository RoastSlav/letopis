//! The `/settings` command: the settings from chat, through the [`SettingsAdmin`] port
//! (the hub implements it over the same functions the command line uses). The adapter
//! flattens the subcommands: `/settings set key:schedule.morning value:07:00` arrives as
//! `set`, `key`, `value`. No secret value travels through here.

use super::{REPLY_LIMIT, Reply, text};
use letopis_core::chat::Command;
use letopis_core::ports::SettingsAdmin;
use std::sync::Arc;

/// How many changes `/settings history` lists.
const HISTORY_LIMIT: u32 = 10;

/// What `/settings` says without a settings admin wired in.
const NOT_AVAILABLE: &str = "Settings are not available here.";

/// What `/settings` takes.
const USAGE: &str = "Try /settings show [section], /settings set <key> <value>, \
                     /settings history, /settings undo <id> or /settings apply.";

/// Runs one `/settings` command.
pub(super) async fn run(admin: Option<&Arc<dyn SettingsAdmin>>, cmd: &Command) -> Reply {
    let Some(admin) = admin else {
        return text(NOT_AVAILABLE);
    };
    let sub = cmd
        .options
        .iter()
        .find(|(name, _)| matches!(name.as_str(), "show" | "set" | "history" | "undo" | "apply"))
        .map(|(name, _)| name.as_str());
    let result = match sub {
        Some("show") => admin.show(option(cmd, "section")).await,
        Some("set") => match (option(cmd, "key"), option(cmd, "value")) {
            (Some(key), Some(value)) => admin.set(key, value).await,
            _ => return text("Which setting? Try /settings set schedule.morning 07:00."),
        },
        Some("history") => admin.history(HISTORY_LIMIT).await,
        Some("undo") => match option(cmd, "id") {
            Some(id) => admin.undo(id).await,
            None => return text("Which change? Give the id from /settings history."),
        },
        Some("apply") => admin.apply().await,
        _ => return text(USAGE),
    };
    let reply = result.unwrap_or_else(|err| format!("Settings failed: {err}"));
    text(cap(reply))
}

/// Keeps a reply inside the platform's message limit.
fn cap(reply: String) -> String {
    if reply.chars().count() <= REPLY_LIMIT {
        return reply;
    }
    let mut cut: String = reply.chars().take(REPLY_LIMIT - 10).collect();
    cut.push_str("\n… (cut)");
    cut
}

fn option<'a>(cmd: &'a Command, name: &str) -> Option<&'a str> {
    cmd.options
        .iter()
        .find(|(n, _)| n == name)
        .map(|(_, v)| v.as_str())
        .filter(|v| !v.trim().is_empty())
}
