//! The composition root (rule R5): the [`Config`] in, the adapters and engine services out.

use std::path::PathBuf;
use std::sync::Arc;

use crate::plugins::PluginRegistry;
use letopis_config::{Config, SecretValues};
use letopis_core::ports::{ChatGateway, Clock, FileStore};
use letopis_engine::answer::Bayun;
use letopis_engine::check::CheckCapture;
use letopis_engine::commands::Commands;
use letopis_engine::deps::{Deps, Store};
use letopis_engine::dream::{Dream, DreamSettings};
use letopis_engine::embed::EmbedItems;
use letopis_engine::intake::Intake;
use letopis_engine::morning::Morning;
use letopis_engine::process::ProcessCapture;
use letopis_engine::proposals::Proposals;
use letopis_engine::review::EveningReview;
use letopis_engine::tidy::Tidy;
use letopis_engine::vault_export::ExportVault;
use letopis_fetch::{FetchSettings, HttpFetcher};
use letopis_store::PgStore;
use serde_json::{Map, Value};

use crate::clock::SystemClock;
use crate::error::HubError;
use crate::files::LocalFileStore;
use crate::pricing::{PriceRefresh, queue_startup_refresh};
use crate::settings::{Loaded, SettingsReport};
use crate::source::Source;

mod adapters;
use adapters::{embedder, notifier};

mod steps;

/// Installs the rustls ring crypto provider for the process: the one helper in
/// [`letopis_llm::ring_provider`], which the llm tests also use. reqwest is
/// built with `rustls-no-provider` (R10), so every HTTP client built afterwards needs
/// one. Installing a provider that is already set is harmless — the call just reports
/// it.
pub fn install_tls_provider() {
    letopis_llm::ring_provider();
}

/// The file store under `<data_dir>/files`: one expression, used by the hub's deps and
/// by the chat gateways, so both ends of a file share one store.
pub(crate) fn file_store(config: &Config) -> Arc<dyn FileStore> {
    Arc::new(LocalFileStore::new(config.general.data_dir.join("files")))
}

/// Everything the hub runs with: the engine services, the store and the config.
pub struct Hub {
    /// The ports every engine service takes.
    pub deps: Deps,
    /// Saving captures and queueing them.
    pub intake: Intake,
    /// The `process_capture` handler.
    pub process: Arc<ProcessCapture>,
    /// The `check_capture` handler.
    pub check: Arc<CheckCapture>,
    /// The `embed` handler.
    pub embed: Arc<EmbedItems>,
    /// The `morning` handler: today's anchors, once a day, to the user's
    /// channel and — when a notifier is set — as an ntfy push.
    pub morning: Arc<Morning>,
    /// The `evening_review` handler: a few self-contained cards
    /// about this week, each with Done / Not now / Not doing it buttons.
    pub review: Arc<EveningReview>,
    /// The `tidy` handler: the nightly pass that refiles, merges topics and
    /// merges duplicates as one undoable `Tidy` run. Tidy runs inside the
    /// dream job; the handler stays for jobs queued before tidy moved into the
    /// dream job.
    pub tidy: Arc<Tidy>,
    /// The `dream` handler: the nightly dreaming run — the wake gate
    /// and the dream modules, tidy first.
    pub dream: Arc<Dream>,
    /// The `export_vault` handler: the vault is regenerated every 15 minutes and
    /// after every process and check job.
    pub vault_export: Arc<ExportVault>,
    /// The `pricing_refresh` handler: the daily LiteLLM price-list download,
    /// opt-out through `[pricing] litellm`.
    pub pricing_refresh: Arc<PriceRefresh>,
    /// The `proposals` handler: the open proposal cards, up to 3, to the
    /// owner's home channel.
    pub proposals: Arc<Proposals>,
    /// The answers service, which also answers questions asked in captures (the engine's
    /// `Answering` port).
    pub bayun: Arc<Bayun>,
    /// What the plugin directory holds; Bayun's plugin tools and the supervisors share it.
    pub plugins: Arc<PluginRegistry>,
    /// Chat commands (`/status`, `/undo`, `/preferences`, `/forget`).
    pub commands: Commands,
    /// The PostgreSQL store itself, for `migrate` and direct queries.
    pub store: PgStore,
    /// The configuration the hub was built from.
    pub config: Config,
    /// What the settings loader did (the database sections, a fallback to the last good
    /// overlay); empty for a hub built straight from a [`Config`].
    pub settings: SettingsReport,
    /// The config file the settings were loaded from; empty for a hub built straight from a
    /// [`Config`].
    pub config_path: PathBuf,
    /// The decrypted stored secrets (empty for a hub built straight from a [`Config`]); the
    /// plugin host hands plugins the ones they declare. Never printed.
    pub secrets: Arc<SecretValues>,
    /// The sections the settings loader built the configuration from:
    /// the stored overlay, or the last good one when the fallback ran; empty for
    /// a hub built straight from a [`Config`]. The web's admin port counts the
    /// settings changes waiting for a restart against it.
    pub loaded_sections: Map<String, Value>,
}

impl Hub {
    /// Builds every adapter and engine service from `config` (rule R5): the store (with
    /// migrations), the file store under `<data_dir>/files`, the model providers and the
    /// router (which prices every call, and guards the monthly budget through
    /// the engine's [`BudgetGuard`]), the embedder (when configured), the
    /// transcriber (work dir `<data_dir>/tmp`), the fetcher, the `pricing_refresh` job
    /// the vault writer and the `export_vault` job under the vault dir, the
    /// ntfy notifier (when configured), and the services over them.
    /// `chat` is where receipts and answers go; the CLI passes a
    /// [`NullChat`](crate::NullChat).
    ///
    /// # Errors
    ///
    /// [`HubError::Database`] when the database cannot be reached or migrated;
    /// [`HubError::Provider`], [`HubError::Models`] or [`HubError::Fetcher`] when an
    /// adapter cannot be built; anything the services themselves report.
    pub async fn build(config: Config, chat: Arc<dyn ChatGateway>) -> Result<Self, HubError> {
        let clock = Arc::new(SystemClock::new(config.general.time_zone.clone()));
        Self::build_with(config, chat, clock).await
    }

    /// [`Hub::build`] with a given clock: the simulation (`letopis sim`) builds the
    /// hub over a [`SimClock`](crate::clock::SimClock) it can move, so every service,
    /// the scheduler and the worker read the simulated time through the same port
    /// (rule R14). `build` keeps today's behaviour: the system clock.
    ///
    /// # Errors
    ///
    /// As [`Hub::build`].
    pub async fn build_with(
        config: Config,
        chat: Arc<dyn ChatGateway>,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, HubError> {
        Self::build_with_ports(config, chat, clock, |deps| deps).await
    }

    /// [`Hub::build_with`] with a hook over the ports: `wrap` runs on the `Deps`
    /// right after they are made and **before any service is constructed**, so every
    /// service (and the hub's own `deps`) sees the wrapped ports. The simulation uses
    /// it to put its fault decorators around the model, transcription and chat ports.
    ///
    /// # Errors
    ///
    /// As [`Hub::build`].
    pub async fn build_with_ports(
        config: Config,
        chat: Arc<dyn ChatGateway>,
        clock: Arc<dyn Clock>,
        wrap: impl FnOnce(Deps) -> Deps,
    ) -> Result<Self, HubError> {
        let source = Source::connect(&config).await?;
        Self::build_inner(config, source, chat, clock, wrap, true).await
    }

    /// [`Hub::build_with_ports`] for a read-only run (`letopis preview`): the startup
    /// price-list refresh is **not** queued, so building the hub writes no job. (The
    /// store still applies pending migrations, as every build does.)
    ///
    /// # Errors
    ///
    /// As [`Hub::build`].
    pub async fn build_read_only(
        config: Config,
        chat: Arc<dyn ChatGateway>,
        clock: Arc<dyn Clock>,
        wrap: impl FnOnce(Deps) -> Deps,
    ) -> Result<Self, HubError> {
        let source = Source::connect(&config).await?;
        Self::build_inner(config, source, chat, clock, wrap, false).await
    }

    /// Builds the hub over what [`load_config`](crate::settings::load_config) returned: the
    /// same connected store (no second pool) and the settings report, with the system clock.
    ///
    /// # Errors
    ///
    /// As [`Hub::build`], except the database is already connected.
    pub async fn build_from(loaded: Loaded, chat: Arc<dyn ChatGateway>) -> Result<Self, HubError> {
        Self::build_from_inner(loaded, chat, true).await
    }

    /// [`Hub::build_from`] without the startup price-list refresh: the queue is left
    /// untouched. `letopis plugin run` needs the config but must not write a job.
    ///
    /// # Errors
    ///
    /// As [`Hub::build_from`], except the database is already connected.
    pub async fn build_from_without_refresh(
        loaded: Loaded,
        chat: Arc<dyn ChatGateway>,
    ) -> Result<Self, HubError> {
        Self::build_from_inner(loaded, chat, false).await
    }

    /// The build behind [`Hub::build_from`] and [`Hub::build_from_without_refresh`];
    /// `startup_refresh` says whether the startup refresh may be queued.
    async fn build_from_inner(
        loaded: Loaded,
        chat: Arc<dyn ChatGateway>,
        startup_refresh: bool,
    ) -> Result<Self, HubError> {
        let clock = Arc::new(SystemClock::new(loaded.config.general.time_zone.clone()));
        let source = Source {
            store: loaded.store,
            settings: loaded.report,
            config_path: loaded.path,
            secrets: loaded.secrets,
            sections: loaded.sections,
        };
        Self::build_inner(
            loaded.config,
            source,
            chat,
            clock,
            |deps| deps,
            startup_refresh,
        )
        .await
    }

    /// The one build behind the public builders; `startup_refresh` says whether the
    /// startup price-list refresh may be queued. The adapters and the services are the
    /// steps in [`steps`]; the order they are built in is the order they were in before.
    async fn build_inner(
        config: Config,
        source: Source,
        chat: Arc<dyn ChatGateway>,
        clock: Arc<dyn Clock>,
        wrap: impl FnOnce(Deps) -> Deps,
        startup_refresh: bool,
    ) -> Result<Self, HubError> {
        // reqwest needs a crypto provider before any client is built.
        install_tls_provider();
        let Source {
            store,
            settings,
            config_path,
            secrets,
            sections,
        } = source;
        // A missing or stale price table is refreshed once at
        // startup. The unique key is the daily job's, so a refresh already queued or
        // run today is not doubled.
        if startup_refresh {
            queue_startup_refresh(&store, &*clock).await;
        }
        // One fetcher for page fetching and the price-list refresh.
        let fetcher = HttpFetcher::new(FetchSettings::default())?;
        let notifier = notifier(&config)?;
        // The store as one object, shared by the engine services and the budget
        // guard.
        let store_arc: Arc<dyn Store> = Arc::new(store.clone());
        let budget_gate = steps::budget_gate(&config, &store_arc, &clock, &chat, &notifier);
        let models = steps::models(&config, &store, &clock, budget_gate)?;
        let pricing_refresh = steps::pricing_refresh(&config, &store, &fetcher, &clock);
        let deps = wrap(Deps {
            store: store_arc,
            files: file_store(&config),
            models,
            transcriber: Arc::new(steps::transcriber(&config)?),
            fetcher: Arc::new(fetcher),
            clock,
            chat,
            embedder: embedder(&config)?,
            notifier: notifier.clone(),
            // `[channels] home` as `<platform>:owner` refs: the config has no channel
            // id, and each gateway resolves the ref to the user's own conversation.
            home: crate::home::home_refs(&config),
            morning_on_first_message: config.schedule.morning_on_first_message,
            // The proposal cards the dream night queues go out at the morning-message
            // time, not during the night.
            morning_at: Some(config.schedule.morning),
            quiet_hours: Some((config.dreaming.quiet_start, config.dreaming.quiet_end)),
            // The daily asking budget: the engine cannot depend on
            // `letopis-config`, so the plain numbers are copied here.
            attention: steps::attention(&config),
        });
        // The ports hook runs here, before any service is constructed: every service
        // (and the hub's own `deps`) sees the wrapped ports.
        let plugins = Arc::new(PluginRegistry::scan(&*deps.store, &config.plugins).await?);
        let bayun = steps::bayun(&deps, &config, plugins.clone())?;
        let vault_export = steps::vault_export(&config, &deps);
        let dream_modules = steps::dream_modules(&config);
        Ok(Self {
            intake: Intake::new(deps.clone()),
            process: Arc::new(ProcessCapture::new(deps.clone(), Some(bayun.clone()))),
            check: Arc::new(CheckCapture::new(deps.clone())),
            embed: Arc::new(EmbedItems::new(deps.clone())),
            morning: Arc::new(Morning::new(deps.clone())),
            review: Arc::new(EveningReview::new(deps.clone())),
            tidy: Arc::new(Tidy::new(deps.clone())),
            dream: Arc::new(
                Dream::new(
                    deps.clone(),
                    DreamSettings {
                        quiet_start: config.dreaming.quiet_start,
                        quiet_end: config.dreaming.quiet_end,
                        enabled: config.dreaming.enabled,
                        max_model_calls: config.dreaming.max_model_calls,
                        max_minutes: config.dreaming.max_minutes,
                    },
                )
                .with_modules(dream_modules),
            ),
            vault_export,
            pricing_refresh,
            proposals: Arc::new(Proposals::new(deps.clone())),
            bayun,
            plugins,
            commands: Commands::new(deps.clone()),
            store,
            config,
            settings,
            config_path,
            secrets,
            loaded_sections: sections,
            deps,
        })
    }
}
