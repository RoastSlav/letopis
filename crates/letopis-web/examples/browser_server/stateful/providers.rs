//! The providers side of the stateful admin port: the
//! AI providers as the trust page reads them. Trust and untrust are settings
//! writes — they log a change, stand undoable and raise the pending bar — but
//! the card's trusted flag comes from the running list (the real port's
//! `providers_view` reads the running router), so it flips only after the
//! apply. The refusals follow the real port's stated words: confirmation
//! missing, unknown provider.

use std::sync::Mutex;

use letopis_core::admin::{ProviderView, SectionView};

/// The providers state: the running list the page reads, whose trusted flags
/// move only when [`Providers::apply_trust`] runs over the written sections.
pub struct Providers {
    list: Mutex<Vec<ProviderView>>,
    /// The trusted flags as the running hub started with
    /// (a provider whose written key is gone — an undone trust —
    /// falls back to them at the apply, the way the real restart reads the
    /// config the undo restored.
    start: Vec<(String, bool)>,
}

impl Providers {
    /// New over the fake's canned providers: their flags are the fallback.
    pub fn new(list: Vec<ProviderView>) -> Providers {
        let start = list
            .iter()
            .map(|entry| (entry.name.clone(), entry.trusted))
            .collect();
        Providers {
            list: Mutex::new(list),
            start,
        }
    }

    /// Every provider, as the running hub stands: the trust writes wait for
    /// the apply to reach this list.
    pub fn list(&self) -> Vec<ProviderView> {
        self.list.lock().unwrap().clone()
    }

    /// The trusted flags as the running hub started with (a): the
    /// settings' trust guard reads them where a provider holds no written key,
    /// the way the real guard reads the config file under the stored overlay.
    pub fn start_flags(&self) -> Vec<(String, bool)> {
        self.start.clone()
    }

    /// Whether the running list names the provider; an unknown name is the
    /// real trust's refusal's subject (`no provider named {name}`).
    pub fn knows(&self, name: &str) -> bool {
        self.list
            .lock()
            .unwrap()
            .iter()
            .any(|entry| entry.name == name)
    }

    /// Sync the running trusted flags from the written `providers.<name>.
    /// trusted` keys: the apply is the restart, and the card stands on what
    /// the sections hold then. A provider with no written key falls back to
    /// its start flag (a).
    pub fn apply_trust(&self, sections: &[SectionView]) {
        let Some(section) = sections.iter().find(|entry| entry.name == "providers") else {
            return;
        };
        let mut list = self.list.lock().unwrap();
        for entry in list.iter_mut() {
            let prefix = format!("providers.{}.trusted", entry.name);
            let written = section
                .keys
                .iter()
                .find(|key| key.path == prefix)
                .map(|key| key.value == "true");
            let fallback = self
                .start
                .iter()
                .find(|(name, _)| *name == entry.name)
                .map_or(entry.trusted, |(_, flag)| *flag);
            entry.trusted = written.unwrap_or(fallback);
        }
    }
}
