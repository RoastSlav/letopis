//! The plugins side of the stateful admin port: the plugins as
//! the plugins page reads them. Approving and enabling change what the reads
//! return — the card's state tag stands on the reloaded page. The refusals
//! follow the real port's stated rules: an unknown plugin and a stale digest —
//! an approval must carry the digest the review page last previewed for that
//! plugin, never one recomputed or made up.

use std::collections::HashMap;
use std::sync::Mutex;

use letopis_core::admin::{AdminReply, PluginApprovalState, PluginView};
use letopis_core::ports::AdminError;

/// The plugins state: the list the page reads, and the digest each plugin was
/// last previewed with.
pub struct Plugins {
    list: Mutex<Vec<PluginView>>,
    digests: Mutex<HashMap<String, String>>,
}

impl Plugins {
    /// New over the fake's canned plugins.
    pub fn new(list: Vec<PluginView>) -> Plugins {
        Plugins {
            list: Mutex::new(list),
            digests: Mutex::new(HashMap::new()),
        }
    }

    /// Every plugin, as it stands after the writes.
    pub fn list(&self) -> Vec<PluginView> {
        self.list.lock().unwrap().clone()
    }

    /// Remember the digest the review page previewed for `name`.
    pub fn remember_preview(&self, name: &str, digest: &str) {
        self.digests
            .lock()
            .unwrap()
            .insert(name.to_string(), digest.to_string());
    }

    /// The plugin's `enabled` flag, when the list holds it.
    pub fn enabled_flag(&self, name: &str) -> Option<bool> {
        self.list
            .lock()
            .unwrap()
            .iter()
            .find(|plugin| plugin.name == name)
            .map(|plugin| plugin.enabled)
    }

    /// Store `digest` as the approval of `name` and mark it approved. An
    /// unknown plugin is a refusal; a digest that is not the one last previewed
    /// is the stale-fingerprint refusal, the real port's own words — and a
    /// plugin never previewed has no digest to match, so it refuses too: the real approve compares the digest against the
    /// plugin's files, never against "no review yet".
    pub fn approve(&self, name: &str, digest: &str) -> Result<AdminReply<String>, AdminError> {
        let mut list = self.list.lock().unwrap();
        let Some(plugin) = list.iter_mut().find(|plugin| plugin.name == name) else {
            return Ok(AdminReply::Refused(format!(
                "plugin: `{name}`: cannot read plugin.toml: entity not found"
            )));
        };
        let previewed = self.digests.lock().unwrap().get(name).cloned();
        if previewed.as_deref() != Some(digest) {
            return Ok(AdminReply::Refused(
                "plugin: the plugin's files changed since you reviewed them; review it again"
                    .into(),
            ));
        }
        plugin.approval = PluginApprovalState::Approved;
        self.digests
            .lock()
            .unwrap()
            .insert(name.to_string(), digest.to_string());
        // The real approve's words: an on plugin starts
        // after the restart, an off one is nudged to turn it on.
        let words = if plugin.enabled {
            "it starts after a restart"
        } else {
            "turn it on and restart to start it"
        };
        Ok(AdminReply::Done(format!("approved {name}; {words}")))
    }

    /// Flip the plugin's `enabled` flag; the old flag comes back for the log
    /// and the undo. An unknown plugin is a refusal, with its words.
    pub fn set_enabled_flag(&self, name: &str, enabled: bool) -> Result<bool, String> {
        let mut list = self.list.lock().unwrap();
        let Some(plugin) = list.iter_mut().find(|plugin| plugin.name == name) else {
            return Err(format!(
                "plugin: `{name}`: cannot read plugin.toml: entity not found"
            ));
        };
        let old = plugin.enabled;
        plugin.enabled = enabled;
        Ok(old)
    }
}
