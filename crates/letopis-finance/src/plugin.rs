//! The plugin the host talks to.

use std::sync::Arc;

use std::path::Path;

use async_trait::async_trait;
use jiff::Timestamp;
use jiff::tz::TimeZone;
use letopis_plugin_sdk::protocol::InitializeParams;
use letopis_plugin_sdk::{HostHandle, Info, Plugin, PluginError};
use serde_json::{Map, Value};

use crate::clock::Clock;
use crate::commands::{self, Ctx};
use crate::config::Config;
use crate::eb::EnableBankingClient;
use crate::jwt::JwtSigner;
use crate::provider::Provider;
use crate::store::Store;
use crate::sync::{HostCaptures, HostSink, JOB_FETCH_LIMIT, from_config, run_batch};
use crate::tools;

/// The name of the secret holding the application's private key (PEM text).
pub const KEY_SECRET: &str = "enable_banking_key";

/// What `initialize` set up.
struct Ready {
    signer: Option<Arc<JwtSigner>>,
    host: HostHandle,
    ctx: Ctx,
}

/// The finance plugin.
pub struct FinancePlugin {
    clock: Arc<dyn Clock>,
    provider: Option<Arc<dyn Provider>>,
    ready: Option<Ready>,
}

impl FinancePlugin {
    /// A plugin that reads the time from `clock`.
    pub fn new(clock: Arc<dyn Clock>) -> Self {
        Self {
            clock,
            provider: None,
            ready: None,
        }
    }

    /// A plugin that talks to `provider` instead of Enable Banking (tests); `initialize` then
    /// needs no key.
    pub fn with_provider(provider: Arc<dyn Provider>, clock: Arc<dyn Clock>) -> Self {
        Self {
            clock,
            provider: Some(provider),
            ready: None,
        }
    }

    /// The validated config, once initialized.
    pub fn config(&self) -> Option<&Config> {
        self.ready.as_ref().map(|r| &r.ctx.config)
    }

    /// The token signer, once initialized.
    pub fn signer(&self) -> Option<&Arc<JwtSigner>> {
        self.ready.as_ref().and_then(|r| r.signer.as_ref())
    }

    /// The host handle, once initialized.
    pub fn host(&self) -> Option<&HostHandle> {
        self.ready.as_ref().map(|r| &r.host)
    }
}

#[async_trait]
impl Plugin for FinancePlugin {
    /// Validates the config and the key, opens the store; makes no network call. The caller
    /// must have installed the process's rustls crypto provider first (the binary's `main`
    /// does), because building the HTTP client needs it.
    async fn initialize(
        &mut self,
        init: InitializeParams,
        host: HostHandle,
    ) -> Result<Info, PluginError> {
        let config =
            Config::from_map(&init.config).map_err(|e| PluginError::failure(e.to_string()))?;
        let (provider, signer) = match &self.provider {
            Some(p) => (Arc::clone(p), None),
            None => {
                let pem = init.secrets.get(KEY_SECRET).ok_or_else(|| {
                    PluginError::failure(format!("secret `{KEY_SECRET}` is missing"))
                })?;
                let signer = Arc::new(
                    JwtSigner::new(
                        &config.application_id.to_string(),
                        pem,
                        Arc::clone(&self.clock),
                    )
                    .map_err(|e| PluginError::failure(format!("secret `{KEY_SECRET}`: {e}")))?,
                );
                let client = EnableBankingClient::new(config.api_base.clone(), Arc::clone(&signer))
                    .map_err(|e| PluginError::failure(e.to_string()))?;
                (Arc::new(client) as Arc<dyn Provider>, Some(signer))
            }
        };
        let store = Store::open(Path::new(&init.data_dir))
            .await
            .map_err(|e| PluginError::failure(e.to_string()))?;
        let tz: TimeZone = TimeZone::get(&init.time_zone)
            .map_err(|_| PluginError::failure("the time zone is not valid"))?;
        self.ready = Some(Ready {
            signer,
            host: host.clone(),
            ctx: Ctx {
                config,
                provider,
                store,
                clock: Arc::clone(&self.clock),
                tz,
                captures: Some(HostCaptures::new(host)),
            },
        });
        Ok(Info {
            name: "finance".into(),
            version: env!("CARGO_PKG_VERSION").into(),
        })
    }

    /// Runs one of the user's setup commands.
    async fn run_command(&self, command: &str, args: Vec<String>) -> Result<String, PluginError> {
        let ready = self
            .ready
            .as_ref()
            .ok_or_else(|| PluginError::failure("the plugin is not initialized"))?;
        commands::run(&ready.ctx, command, args).await
    }

    /// Calls one of the read-only money tools; the answer ends with the coverage footer.
    async fn call_tool(&self, tool: &str, args: Map<String, Value>) -> Result<String, PluginError> {
        let ready = self
            .ready
            .as_ref()
            .ok_or_else(|| PluginError::failure("the plugin is not initialized"))?;
        tools::run_tool(&ready.ctx, tool, args).await
    }

    /// Runs the `sync` job: one pass over the accounts within the day's budget; the notices
    /// go to the user through the host.
    async fn run_job(&self, job: &str, now: Timestamp) -> Result<String, PluginError> {
        let ready = self
            .ready
            .as_ref()
            .ok_or_else(|| PluginError::failure("the plugin is not initialized"))?;
        match job {
            "sync" => {
                let sink = HostSink::new(&ready.host);
                let money = from_config(&ready.ctx.config, &ready.ctx.captures);
                let outcome = run_batch(
                    &ready.ctx.store,
                    &*ready.ctx.provider,
                    now,
                    &ready.ctx.tz,
                    JOB_FETCH_LIMIT,
                    None,
                    &sink,
                    money.as_ref(),
                )
                .await
                .map_err(|e| PluginError::failure(e.to_string()))?;
                Ok(outcome.summary())
            }
            other => Err(PluginError::failure(format!("unknown job `{other}`"))),
        }
    }
}
