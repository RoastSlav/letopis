//! The hub's real seed provider: opens the sealed `web_totp` secret
//! on every login, so `letopis web reset` takes effect without a restart. The
//! store is read on every call; no error text carries a secret byte —
//! the login answers any error here as unavailable.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use letopis_config::ConfigError;
use letopis_core::ports::{Clock, SecretRepo, WebAuthRepo};
use letopis_web::auth::recovery::RecoveryKey;
use letopis_web::auth::service::AuthService;
use letopis_web::auth::session::SeedProvider;
use letopis_web::auth::totp::Seed;
use secrecy::ExposeSecret;

use crate::error::HubError;
use crate::secret_box::MasterKey;

/// The name the sealed web login seed lives under: the plaintext is the seed's
/// base32 text, sealed with the master key like any secret. `letopis secret rm
/// web_totp` would disable the login.
pub const SEED_SECRET: &str = "web_totp";

/// The seed provider over the sealed secret: `None` key with no stored secret
/// is the "not set up" shape (`Ok(None)`); a stored secret with no key, a wrong
/// key or a damaged value is a fixed-text error.
pub struct HubSeed {
    store: Arc<dyn SecretRepo>,
    key: Option<MasterKey>,
}

impl HubSeed {
    /// A provider over `store` with `key` (the master key, when the bootstrap
    /// names one).
    pub fn new(store: Arc<dyn SecretRepo>, key: Option<MasterKey>) -> Self {
        Self { store, key }
    }

    /// The keyed recovery-code hash's key for this hub: the master
    /// key's derivation, `None` when no master key is named or none could be
    /// derived. The web crate never sees the master key itself.
    pub fn recovery_key(&self) -> Option<RecoveryKey> {
        self.key.as_ref().and_then(MasterKey::recovery_key)
    }

    /// A provider for the running hub: the master key the config file at
    /// `config_path` names in its bootstrap, over `store`. The file is read
    /// once here; the store on every [`SeedProvider::seed`] call.
    ///
    /// # Errors
    ///
    /// [`HubError::Config`] when the file cannot be read or its bootstrap is
    /// wrong; [`HubError::Secret`] when the master key cannot be read.
    pub fn from_config_file(
        store: Arc<dyn SecretRepo>,
        config_path: PathBuf,
    ) -> Result<Self, HubError> {
        let text = std::fs::read_to_string(&config_path).map_err(|err| ConfigError::Read {
            path: config_path.display().to_string(),
            message: err.to_string(),
        })?;
        let env: BTreeMap<String, String> = std::env::vars().collect();
        let bootstrap = letopis_config::load_bootstrap_str(&text, &env)?;
        let key = bootstrap
            .master_key
            .as_ref()
            .map(MasterKey::from_secret)
            .transpose()?;
        Ok(Self::new(store, key))
    }
}

#[async_trait]
impl SeedProvider for HubSeed {
    /// The stored seed, read from the store on every call: `Ok(None)` when no
    /// secret is stored; otherwise one of the four fixed-text errors below,
    /// never a secret byte.
    async fn seed(&self) -> Result<Option<Seed>, String> {
        let sealed = self
            .store
            .secret(SEED_SECRET)
            .await
            .map_err(|_| "cannot read the web login seed".to_string())?;
        let Some(sealed) = sealed else {
            return Ok(None);
        };
        let Some(key) = &self.key else {
            return Err("no master key".to_string());
        };
        let opened = key
            .open(&sealed)
            .map_err(|_| "cannot open the web login seed")?;
        Seed::from_base32(opened.expose_secret())
            .map(Some)
            .map_err(|_| "the stored web login seed is damaged".to_string())
    }
}

/// The hub's one place that builds the login service: the service
/// over `repo`, `seeds` and `clock`, with the recovery key wired when the seed
/// names a master key. Every hub service goes through here, so a missed wiring
/// cannot leave every new recovery code failing in production with all tests
/// green.
pub fn auth_service(
    repo: Arc<dyn WebAuthRepo>,
    seeds: HubSeed,
    clock: Arc<dyn Clock>,
) -> AuthService {
    let recovery_key = seeds.recovery_key();
    let mut service = AuthService::new(repo, Arc::new(seeds), clock);
    if let Some(key) = recovery_key {
        service = service.with_recovery_key(key);
    }
    service
}
