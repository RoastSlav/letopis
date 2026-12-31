//! What a [`Hub`](crate::Hub) is built over besides its config.

use std::path::PathBuf;
use std::sync::Arc;

use letopis_config::{Config, SecretValues};
use letopis_store::PgStore;
use serde_json::{Map, Value};

use crate::error::HubError;
use crate::settings::SettingsReport;

/// What a hub is built over besides the config: the connected store and where the settings
/// came from.
pub(crate) struct Source {
    pub store: PgStore,
    pub settings: SettingsReport,
    pub config_path: PathBuf,
    pub secrets: Arc<SecretValues>,
    /// The sections the settings were built from: empty for a hub
    /// built straight from a [`Config`], the stored or last good overlay for one
    /// built from a [`Loaded`](crate::settings::Loaded).
    pub sections: Map<String, Value>,
}

impl Source {
    /// A fresh connection (migrations run), with no settings report.
    pub(crate) async fn connect(config: &Config) -> Result<Self, HubError> {
        Ok(Self {
            store: PgStore::connect(config.database.url.expose()).await?,
            settings: SettingsReport::default(),
            config_path: PathBuf::new(),
            secrets: Arc::default(),
            sections: Map::new(),
        })
    }
}
