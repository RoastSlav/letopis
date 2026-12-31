//! The web UI inside `letopis serve`: binding the configured address, building the
//! web's state over the hub and running [`letopis_web`] next to the worker.

use std::future::Future;
use std::sync::Arc;

use letopis_config::Web;
use tokio::net::TcpListener;

use crate::build::Hub;
use crate::error::HubError;
use crate::settings_admin::HubSettingsAdmin;

/// The web's one window into the hub: the real seed provider —
/// the sealed `web_totp` secret, opened on every login, so `letopis web reset` takes
/// effect without a restart — the login service, the admin port and the state over
/// them. The status reader is taken here, before `hub.commands` moves into the
/// handler; the settings admin over the store and the config file; the models port
/// feeds the trust page's provider states, the client store and clock the
/// clients page's six methods, the sections loaded at start the pending
/// count of the bar, and the store, config file and clock the secrets and
/// plugins pages.
///
/// # Errors
///
/// [`HubError::Config`] when the config file cannot be read, [`HubError::Secret`]
/// when the master key cannot be read.
pub fn state(hub: &Hub) -> Result<letopis_web::WebState, HubError> {
    let seeds = crate::web_seed::HubSeed::from_config_file(
        Arc::new(hub.store.clone()),
        hub.config_path.clone(),
    )?;
    // The one wiring: the recovery key goes with the seed provider,
    // so a new recovery code works through this service.
    let web_auth = Arc::new(crate::web_seed::auth_service(
        Arc::new(hub.store.clone()),
        seeds,
        hub.deps.clock.clone(),
    ));
    let web_admin: Arc<dyn letopis_core::ports::AdminPort> = Arc::new(
        crate::admin::HubAdmin::new(
            Arc::new(HubSettingsAdmin::from_config_file(
                Arc::new(hub.store.clone()),
                hub.config_path.clone(),
            )?),
            hub.commands.status_reader(),
            hub.config.budget.monthly_usd,
        )
        .with_models(hub.deps.models.clone())
        .with_clients(Arc::new(hub.store.clone()), hub.deps.clock.clone())
        .with_loaded_sections(hub.loaded_sections.clone())
        .with_plugins(
            Arc::new(hub.store.clone()),
            Arc::new(hub.store.clone()),
            hub.config_path.clone(),
            hub.deps.clock.clone(),
        ),
    );
    Ok(letopis_web::WebState::new(
        hub.deps.clone(),
        web_auth,
        web_admin,
    ))
}

/// Binds the configured web address, or `None` when there is no `[web]` section. A
/// bind failure is a start-up error naming the address, never a silently missing UI.
///
/// # Errors
///
/// [`HubError::Web`] when the address cannot be bound.
pub async fn bind(web: Option<&Web>) -> Result<Option<TcpListener>, HubError> {
    let Some(web) = web else {
        return Ok(None);
    };
    let listener = TcpListener::bind(web.listen)
        .await
        .map_err(|e| HubError::Web(format!("cannot listen on {}: {e}", web.listen)))?;
    tracing::info!(listen = %web.listen, "web: listening");
    Ok(Some(listener))
}

/// Serves the web UI on `listener` until `shutdown` resolves. With no listener (no
/// `[web]` section) it never finishes, so the caller's `select!` is not cut short.
///
/// # Errors
///
/// [`HubError::Web`] when the server's socket fails.
pub async fn serve(
    listener: Option<TcpListener>,
    state: letopis_web::WebState,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<(), HubError> {
    let Some(listener) = listener else {
        return std::future::pending().await;
    };
    letopis_web::serve(listener, state, shutdown)
        .await
        .map_err(|e| HubError::Web(e.to_string()))
}
