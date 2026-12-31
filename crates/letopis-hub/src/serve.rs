//! `letopis serve`: the job worker (process, check, embed, morning, evening review,
//! dream, proposals, vault export), the scheduler and — when a Discord token is
//! configured — the Discord listener, all stopped by Ctrl-C or SIGTERM
//! (see ARCHITECTURE.md).

pub mod chat;
mod drain;
mod lanes;

use std::sync::Arc;

use jiff::{SignedDuration, Timestamp};
use letopis_chat::{BotApi, DiscordListener, TelegramChat, TelegramPoller};
use letopis_config::Config;
use letopis_core::ids::JobId;
use letopis_core::job::{JobKind, NewJob};
use letopis_core::ports::Clock;
use letopis_engine::deps::Deps;
use letopis_engine::undo::Undoer;

use crate::api;
use crate::app_chat;
use crate::build::Hub;
use crate::error::HubError;
use crate::eval;
use crate::handler::HubHandler;
use crate::plugins::{PluginRegistry, PluginRuntime, PluginStatus};
use crate::scheduler;

use crate::settings::SettingsReport;
use crate::settings_admin::HubSettingsAdmin;
use crate::settings_ops;
use crate::settings_status::{SettingsStatus, TrustStatus};
use crate::settings_watch;
use crate::web;
use lanes::{dream_lane, eval_lane, main_lane, plugin_lane};

/// Runs the hub until Ctrl-C or SIGTERM: the job worker and the scheduler,
/// racing the same signal, plus the Discord listener and the Telegram poller when
/// they are configured. The hub arrives already built — [`chat::build_for_serve`]
/// put the chat router over the configured platforms into it before the start — so
/// nothing is rebuilt here and the price refresh is queued once. The worker runs the
/// registered job kinds; the scheduler enqueues the daily jobs and the quarter-hourly
/// vault export.
///
/// # Errors
///
/// [`HubError::Engine`] when the worker or the scheduler stops with an error; they
/// log their own failures and usually only return on shutdown.
pub async fn serve(mut hub: Hub) -> Result<(), HubError> {
    let started_at = settings_ops::utc_clock().now();
    log_startup(&hub.config);
    log_settings(&hub.settings);
    // A quick-pass config change (model, provider or prompt) queues a
    // golden-set run — once, and only with at least three cases to measure.
    eval::check_on_start(&hub.deps, &hub.config).await?;
    // One embed job at startup: the vectors items need — filed before the
    // embedder was configured, or stale while it was down — are filled without
    // waiting for the next filing.
    enqueue_start_embed(&hub.deps).await;
    // Bound before anything long-lived starts: an address in use stops the start-up.
    let api = api::bind(hub.config.api.as_ref()).await?;
    let web = web::bind(hub.config.web.as_ref()).await?;
    // What the plugin directory holds and which plugins may start; `/status` shows it.
    let plugins = hub.plugins.clone();
    let telegram = telegram_settings(&hub.config)
        .map(|(token, owner_id)| (BotApi::new(TELEGRAM_API, &token), owner_id));
    if telegram.is_some() {
        tracing::info!("telegram: configured, the poller will run with the worker");
    }
    let token = hub.config.discord.token.expose().trim().to_string();
    if !app_chat::wants_chat_router(!token.is_empty(), telegram.is_some(), &hub.config) {
        run(hub, None, telegram, api, web, started_at, plugins).await?;
        return Ok(());
    }
    // `/settings` works through the hub's own settings commands; the hub build
    // stays out of it, so the admin is installed here, when a platform serves the hub.
    let admin =
        HubSettingsAdmin::from_config_file(Arc::new(hub.store.clone()), hub.config_path.clone())?;
    let trust_status = TrustStatus::from_config(&hub.config)?;
    hub.commands = hub
        .commands
        .with_settings(Arc::new(admin))
        .with_status_source(Arc::new(trust_status))
        .with_status_source(Arc::new(
            PluginStatus::new(plugins.clone())
                .with_last_runs(hub.deps.store.clone(), hub.deps.clock.time_zone()),
        ))
        .with_status_source(Arc::new(SettingsStatus::new(
            hub.settings.clone(),
            Arc::new(hub.store.clone()),
            started_at,
        )));
    let owner_id = hub.config.discord.owner_id;
    if !token.is_empty() {
        tracing::info!(
            owner_id,
            "discord: configured, the listener will run with the worker"
        );
    }
    let discord = (!token.is_empty()).then_some((token, owner_id));
    run(hub, discord, telegram, api, web, started_at, plugins).await
}

/// The Telegram Bot API base URL.
const TELEGRAM_API: &str = "https://api.telegram.org";

/// The Telegram token and the user's id, when `[telegram]` is configured with a token.
/// The "configured" log line lives in [`serve`], so it is logged once.
fn telegram_settings(config: &Config) -> Option<(String, i64)> {
    let telegram = config.telegram.as_ref()?;
    let token = telegram.token.expose().trim();
    if token.is_empty() {
        return None;
    }
    Some((token.to_string(), telegram.owner_id))
}

/// The worker and the scheduler, and the chat listeners that are wired: each is
/// `pending()` when absent, so one `select!` serves every combination. The hub's own
/// fields feed the lanes; the [`HubHandler`] for the listeners is built here, over the
/// hub's deps.
async fn run(
    hub: Hub,
    discord: Option<(String, u64)>,
    telegram: Option<(BotApi, i64)>,
    api: Option<tokio::net::TcpListener>,
    web: Option<tokio::net::TcpListener>,
    started_at: Timestamp,
    plugins: Arc<PluginRegistry>,
) -> Result<(), HubError> {
    // The plugins run under their own supervisors, outside the `select!` below: whichever
    // branch ends the hub, they are told to shut down afterwards and given a few seconds.
    let plugin_runtime = PluginRuntime::start(plugins.clone(), &hub);
    // Three lanes: the main worker runs the
    // interactive and daily jobs; the eval lane runs the golden-set run; the
    // dream lane runs the dream run (and old tidy jobs). A single sequential
    // worker would run one long job and block the jobs waiting behind it —
    // the interactive wait could never drain, and 15 Codex eval cases would
    // hold the user's captures for many minutes. Each worker claims only its
    // own kinds, so the lanes stay disjoint.
    let deps = hub.deps.clone();
    let recall_floor = hub
        .config
        .api
        .as_ref()
        .map_or(letopis_config::DEFAULT_RECALL_FLOOR, |api| api.recall_floor);
    let session_idle_minutes = hub
        .config
        .api
        .as_ref()
        .map_or(letopis_config::DEFAULT_SESSION_IDLE_MINUTES, |api| {
            api.session_idle_minutes
        });
    let allowed_hosts = hub
        .config
        .api
        .as_ref()
        .and_then(|api| api.allowed_hosts.clone());
    let watch_store = hub.store.clone();
    let api_state = letopis_api::ApiState::new(deps.clone())
        .with_recall_floor(recall_floor)
        .with_session_idle_minutes(session_idle_minutes)
        .with_allowed_hosts(allowed_hosts)
        .with_plugin_tools(Arc::new(crate::plugins::HubPluginTools::standard(
            plugins.clone(),
        )));
    // The web's one window into the hub: the seed provider, the
    // login service, the admin port and the state over them — see `web::state`.
    let web_state = web::state(&hub)?;
    let session_idle = SignedDuration::from_mins(i64::from(session_idle_minutes));
    let main_worker = main_lane(
        deps.clone(),
        hub.process,
        hub.check,
        hub.embed,
        hub.morning,
        hub.review,
        hub.vault_export,
        hub.pricing_refresh,
        hub.proposals,
        session_idle,
    );
    let eval_worker = eval_lane(deps.clone());
    let plugin_worker = plugin_lane(deps.clone(), plugins.clone());
    let dream_worker = dream_lane(deps.clone(), hub.dream, hub.tidy, &hub.config.dreaming);
    let handler = Arc::new(HubHandler::new(
        hub.intake,
        hub.commands,
        Undoer::new(deps.clone()),
        deps.chat.clone(),
        deps.clone(),
    ));
    // The app chat's inbound helper: what the user types or presses in the
    // chat page becomes the same `Inbound` events the platforms produce; the web state
    // carries it for the chat page's routes.
    let web_state = web_state.with_chat(Arc::new(letopis_web::chat::AppInbound::new(
        Arc::new(hub.store.clone()),
        handler.clone(),
        deps.clock.clone(),
    )));
    let discord_listener = async {
        match discord {
            Some((token, owner_id)) => {
                DiscordListener::run(&token, owner_id, handler.clone(), shutdown_signal()).await;
                tracing::info!("letopis serve: the Discord listener stopped");
            }
            None => std::future::pending::<()>().await,
        }
    };
    let telegram_listener = async {
        match telegram {
            Some((api, owner_id)) => {
                TelegramChat::new(api.clone()).register_menu().await;
                TelegramPoller::new(api, owner_id, handler.clone())
                    .run(shutdown_signal())
                    .await;
                tracing::info!("letopis serve: the Telegram poller stopped");
            }
            None => std::future::pending::<()>().await,
        }
    };
    // The restart drain: a restart request first lets the running jobs finish —
    // the lanes claim nothing new and end when no handler runs — while the listeners
    // stay up, for at most `drain::RESTART_DRAIN_LIMIT`. Ctrl-C/SIGTERM end the lanes
    // and the services as today, so only a restart request drains.
    let (drain_tx, drain_rx) = tokio::sync::watch::channel(false);
    let lanes = async {
        tokio::try_join!(
            main_worker.run_draining(shutdown_signal(), drain_rx.clone()),
            eval_worker.run_draining(shutdown_signal(), drain_rx.clone()),
            dream_worker.run_draining(shutdown_signal(), drain_rx.clone()),
            plugin_worker.run_draining(shutdown_signal(), drain_rx.clone()),
        )?;
        Ok(())
    };
    let services = async {
        tokio::select! {
        stopped = scheduler::run(deps.clone(), &hub.config.schedule, &hub.config.dreaming, &plugins, shutdown_signal()) => stopped?,
        stopped = api::serve(api, api_state, shutdown_signal()) => stopped?,
        stopped = web::serve(web, web_state, shutdown_signal()) => stopped?,
        () = discord_listener => {}
        () = telegram_listener => {}
        }
        Ok(())
    };
    // The watcher's own shutdown never resolves, so `restart` ends only on a restart
    // request: Ctrl-C/SIGTERM end the lanes and the services, not the restart.
    let restart = async {
        let result = settings_watch::run(
            &watch_store,
            started_at,
            settings_watch::POLL_INTERVAL,
            std::future::pending::<()>(),
        )
        .await;
        if result.is_ok() {
            // The kinds of the running jobs, never their payloads; an idle hub logs
            // nothing — there is nothing to wait for.
            let kinds: Vec<JobKind> = main_worker
                .running_kinds()
                .into_iter()
                .chain(eval_worker.running_kinds())
                .chain(dream_worker.running_kinds())
                .chain(plugin_worker.running_kinds())
                .collect();
            if !kinds.is_empty() {
                tracing::info!(
                    kinds = ?kinds,
                    "settings: restart requested; the hub waits for its running jobs before restarting (at most 10 minutes)"
                );
            }
        }
        result
    };
    let ended = drain::until_restart(
        lanes,
        services,
        restart,
        drain_tx,
        drain::RESTART_DRAIN_LIMIT,
    )
    .await;
    plugin_runtime.stop().await;
    tracing::info!("letopis serve: stopped");
    ended
}

/// Queues one embed job at startup, so vectors for items that need them are
/// filled without waiting for the next filing. The unique key (`embed`, the
/// one the filing step's embed job uses) keeps restarts from piling one up
/// while another is queued. With no embedder configured the job is a no-op,
/// as always. A failure is logged, not fatal. Returns the queued job when one
/// was queued, `None` when one already existed or the queue failed.
async fn enqueue_start_embed(deps: &Deps) -> Option<JobId> {
    match deps
        .store
        .enqueue(NewJob {
            kind: JobKind::embed(),
            payload: serde_json::json!({}),
            run_at: deps.clock.now(),
            unique_key: Some("embed".to_string()),
            max_attempts: 3,
        })
        .await
    {
        Ok(job) => job,
        Err(e) => {
            tracing::error!(error = %e, "could not enqueue the startup embed job");
            None
        }
    }
}

/// One line on where the settings came from, and a warning when the last good overlay is in
/// use. Never a value.
fn log_settings(settings: &SettingsReport) {
    tracing::info!(
        "settings: {} sections from the database",
        settings.db_sections.len()
    );
    if let Some(reason) = &settings.fallback {
        tracing::warn!(reason = %reason, "settings: the database settings failed, using the last good ones");
    }
}

/// Logs what the hub serves: the providers and the role chains, so a start says
/// in one line what is wired.
fn log_startup(config: &Config) {
    let providers: Vec<&str> = config.providers.keys().map(String::as_str).collect();
    let roles = &config.roles;
    tracing::info!(
        providers = ?providers,
        quick_pass = ?roles.quick_pass,
        check = ?roles.check,
        chat = ?roles.chat,
        vision = ?roles.vision,
        tidy = ?roles.tidy,
        grader = ?roles.grader,
        rerank = ?roles.rerank,
        "letopis serve: the worker and the scheduler are running"
    );
}

/// Resolves on Ctrl-C or SIGTERM, whichever comes first.
async fn shutdown_signal() {
    let ctrl_c = tokio::signal::ctrl_c();
    // SIGTERM is unix-only; elsewhere Ctrl-C is the only stop.
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(e) => {
                tracing::error!(error = %e, "could not listen for SIGTERM");
                std::future::pending::<()>().await;
            }
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pricing::PriceRefresh;
    use letopis_config::Dreaming;
    use letopis_engine::check::CheckCapture;
    use letopis_engine::dream::Dream;
    use letopis_engine::embed::EmbedItems;
    use letopis_engine::morning::Morning;
    use letopis_engine::process::ProcessCapture;
    use letopis_engine::proposals::Proposals;
    use letopis_engine::review::EveningReview;
    use letopis_engine::tidy::Tidy;
    use letopis_engine::vault_export::ExportVault;
    use letopis_testkit::{FakeClock, MemoryStore};
    use std::collections::BTreeMap;
    use std::time::Duration;

    use crate::testutil::{Unused, deps};

    /// The eval kind rides its own lane — not the
    /// main worker — with a timeout above the default 9 minutes and a lease
    /// above that.
    #[tokio::test]
    async fn eval_runs_on_its_own_lane_with_a_long_timeout() {
        let store = Arc::new(MemoryStore::new());
        let deps = deps(store.clone(), Arc::new(FakeClock::new()), "the lane test");
        let main = main_lane(
            deps.clone(),
            Arc::new(ProcessCapture::new(deps.clone(), None)),
            Arc::new(CheckCapture::new(deps.clone())),
            Arc::new(EmbedItems::new(deps.clone())),
            Arc::new(Morning::new(deps.clone())),
            Arc::new(EveningReview::new(deps.clone())),
            Arc::new(ExportVault::new(
                deps.clone(),
                Arc::new(Unused("the lane test")),
                Arc::new(Unused("the lane test")),
                Arc::new(Unused("the lane test")),
            )),
            Arc::new(PriceRefresh::new(
                store,
                Arc::new(Unused("the lane test")),
                "http://127.0.0.1:9/price-list".to_string(),
                false,
                deps.clock.clone(),
            )),
            Arc::new(Proposals::new(deps.clone())),
            SignedDuration::from_mins(15),
        );
        let registry = Arc::new(
            PluginRegistry::scan(&*deps.store, &letopis_config::Plugins::default())
                .await
                .unwrap(),
        );
        let plugin = plugin_lane(deps.clone(), registry);
        let eval = eval_lane(deps);
        // Plugin jobs ride their own lane too: on no other.
        assert_eq!(plugin.kinds(), vec![JobKind::plugin_job()]);
        assert!(!main.kinds().contains(&JobKind::plugin_job()));
        assert!(
            plugin.lease()
                > SignedDuration::from_secs(
                    i64::try_from(crate::plugins::RUN_TIMEOUT.as_secs()).unwrap_or(i64::MAX)
                ),
            "the plugin lane's lease outlives the job.run timeout"
        );
        assert!(!eval.kinds().contains(&JobKind::plugin_job()));
        let eval_kind = JobKind::eval();
        assert!(
            !main.kinds().contains(&eval_kind),
            "the eval kind is not on the main lane: {:?}",
            main.kinds()
        );
        assert_eq!(
            eval.kinds(),
            vec![eval_kind],
            "the eval lane runs the golden set and nothing else"
        );
        assert!(
            eval.timeout() > Duration::from_secs(9 * 60),
            "the eval lane's timeout is above the default 9 minutes: {:?}",
            eval.timeout()
        );
        assert!(
            eval.lease()
                > SignedDuration::from_secs(
                    i64::try_from(eval.timeout().as_secs()).unwrap_or(i64::MAX)
                ),
            "the lease is above the timeout"
        );
    }

    /// The main lane runs the image-description retry too, among the
    /// interactive and daily kinds.
    #[tokio::test]
    async fn the_main_lane_runs_describe_images() {
        let store = Arc::new(MemoryStore::new());
        let deps = deps(store.clone(), Arc::new(FakeClock::new()), "the lane test");
        let main = main_lane(
            deps.clone(),
            Arc::new(ProcessCapture::new(deps.clone(), None)),
            Arc::new(CheckCapture::new(deps.clone())),
            Arc::new(EmbedItems::new(deps.clone())),
            Arc::new(Morning::new(deps.clone())),
            Arc::new(EveningReview::new(deps.clone())),
            Arc::new(ExportVault::new(
                deps.clone(),
                Arc::new(Unused("the lane test")),
                Arc::new(Unused("the lane test")),
                Arc::new(Unused("the lane test")),
            )),
            Arc::new(PriceRefresh::new(
                store,
                Arc::new(Unused("the lane test")),
                "http://127.0.0.1:9/price-list".to_string(),
                false,
                deps.clock.clone(),
            )),
            Arc::new(Proposals::new(deps.clone())),
            SignedDuration::from_mins(15),
        );
        assert!(
            main.kinds().contains(&JobKind::describe_images()),
            "the main lane runs the image retry: {:?}",
            main.kinds()
        );
    }

    /// The Telegram client is built only when `[telegram]` is configured with a token.
    #[test]
    fn the_telegram_settings_need_its_section_and_a_token() {
        let base = "[general]\ntime_zone = \"UTC\"\ndata_dir = \"/d\"\n\
            [database]\nurl = \"postgres://x\"\n[discord]\ntoken = \"t\"\nowner_id = 1\n\
            [providers.q]\nkind = \"openai\"\nbase_url = \"http://127.0.0.1:9/v1\"\nmodel = \"m\"\nvision = true\n\
            [vault]\ndir = \"/d/v\"\n[speech]\nurl = \"http://127.0.0.1:9/s\"\nmodel = \"w\"\n\
            [reasoning]\n[roles]\nquick_pass = [\"q\"]\ncheck = [\"q\"]\nchat = [\"q\"]\n\
            vision = [\"q\"]\ntidy = [\"q\"]\n[schedule]\nmorning = \"08:30\"\nevening_review = \"19:00\"\n";
        let env = BTreeMap::new();
        let without = letopis_config::load_str(base, &env).unwrap();
        assert!(telegram_settings(&without).is_none());
        let with = letopis_config::load_str(
            &format!("{base}[telegram]\ntoken = \"1:abc\"\nowner_id = 5\n"),
            &env,
        )
        .unwrap();
        assert_eq!(telegram_settings(&with), Some(("1:abc".to_string(), 5)));
    }

    /// The start enqueues exactly one embed job; a second start while one is
    /// still queued adds none (the unique key does the work).
    #[tokio::test]
    async fn the_start_enqueues_one_embed_job_and_a_restart_adds_none() {
        let deps = deps(
            Arc::new(MemoryStore::new()),
            Arc::new(FakeClock::new()),
            "the lane test",
        );
        assert!(
            enqueue_start_embed(&deps).await.is_some(),
            "one embed job is enqueued at startup"
        );
        assert!(
            deps.store.seen("embed").await.unwrap(),
            "the job is in the queue under the embed key"
        );
        assert!(
            enqueue_start_embed(&deps).await.is_none(),
            "a second start while one is still queued adds none"
        );
    }

    /// The dream lane keeps its budget-based timeout and lease: the dreaming
    /// budget plus a margin, the lease five minutes above it.
    #[test]
    fn the_dream_lane_keeps_its_budget_based_timeout() {
        let deps = deps(
            Arc::new(MemoryStore::new()),
            Arc::new(FakeClock::new()),
            "the lane test",
        );
        let dreaming = Dreaming {
            quiet_start: jiff::civil::Time::new(1, 0, 0, 0).unwrap(),
            quiet_end: jiff::civil::Time::new(6, 0, 0, 0).unwrap(),
            enabled: true,
            max_model_calls: 20,
            max_minutes: 60,
        };
        let dream = Arc::new(Dream::new(
            deps.clone(),
            letopis_engine::dream::DreamSettings {
                quiet_start: dreaming.quiet_start,
                quiet_end: dreaming.quiet_end,
                enabled: dreaming.enabled,
                max_model_calls: dreaming.max_model_calls,
                max_minutes: dreaming.max_minutes,
            },
        ));
        let tidy = Arc::new(Tidy::new(deps.clone()));
        let lane = dream_lane(deps, dream, tidy, &dreaming);
        assert_eq!(lane.timeout(), Duration::from_secs(75 * 60));
        assert_eq!(lane.lease(), SignedDuration::from_secs(80 * 60));
    }
}
