//! The web UI inside the hub: bind (and its failure), serve over real TCP, stop on shutdown.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for library code (same reason as the testkit's crate-level allow)"
)]

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use letopis_config::{Secret, Web};
use letopis_core::capture::FileRef;
use letopis_core::error::{FetchError, FileError, ModelError};
use letopis_core::model::TranscribeHint;
use letopis_core::ports::{Clock, FileStore, PageFetcher, Transcriber};
use letopis_core::web_page::Page;
use letopis_engine::deps::Deps;
use letopis_hub::NullChat;
use letopis_hub::secret_box::MasterKey;
use letopis_hub::web;
use letopis_hub::web_ops::{self, PasswordParams};
use letopis_hub::web_seed::{HubSeed, auth_service};
use letopis_testkit::{FakeClock, MemoryStore, ScriptedModels};
use letopis_web::auth::totp::{Seed, code_at, step_of};

/// Every port the web tests never reach.
struct Unused;

#[async_trait]
impl FileStore for Unused {
    async fn put(&self, _: &[u8], _: &str, _: Option<&str>) -> Result<FileRef, FileError> {
        Err(FileError::Io("unused".into()))
    }
    async fn get(&self, _: &str) -> Result<Vec<u8>, FileError> {
        Err(FileError::Io("unused".into()))
    }
}

#[async_trait]
impl Transcriber for Unused {
    async fn transcribe(
        &self,
        _: &[u8],
        _: &str,
        _: &TranscribeHint,
    ) -> Result<String, ModelError> {
        Err(ModelError::Call("unused".into()))
    }
}

#[async_trait]
impl PageFetcher for Unused {
    async fn fetch(&self, _: &str) -> Result<Page, FetchError> {
        Err(FetchError::Network {
            message: "unused".into(),
        })
    }
}

/// The admin port the web tests never reach: every read fails.
struct UnusedAdmin;

#[async_trait]
impl letopis_core::ports::AdminPort for UnusedAdmin {
    async fn status(
        &self,
    ) -> Result<letopis_core::status::StatusView, letopis_core::ports::AdminError> {
        Err(letopis_core::ports::AdminError("unused".into()))
    }
    async fn monthly_budget_usd(&self) -> Result<f64, letopis_core::ports::AdminError> {
        Err(letopis_core::ports::AdminError("unused".into()))
    }
    async fn sections(
        &self,
    ) -> Result<Vec<letopis_core::admin::SectionView>, letopis_core::ports::AdminError> {
        Err(letopis_core::ports::AdminError("unused".into()))
    }
    async fn settings_history(
        &self,
        _: u32,
    ) -> Result<Vec<letopis_core::admin::SettingsChangeView>, letopis_core::ports::AdminError> {
        Err(letopis_core::ports::AdminError("unused".into()))
    }
    async fn set_setting(
        &self,
        _: &str,
        _: &str,
    ) -> Result<
        letopis_core::admin::AdminReply<letopis_core::admin::SettingsDone>,
        letopis_core::ports::AdminError,
    > {
        Err(letopis_core::ports::AdminError("unused".into()))
    }
    async fn unset_setting(
        &self,
        _: &str,
    ) -> Result<
        letopis_core::admin::AdminReply<letopis_core::admin::SettingsDone>,
        letopis_core::ports::AdminError,
    > {
        Err(letopis_core::ports::AdminError("unused".into()))
    }
    async fn settings_diffs(
        &self,
        _: u32,
    ) -> Result<Vec<letopis_core::admin::SettingsChangeDiff>, letopis_core::ports::AdminError> {
        Err(letopis_core::ports::AdminError("unused".into()))
    }
    async fn undo_setting(
        &self,
        _: &str,
    ) -> Result<letopis_core::admin::AdminReply<String>, letopis_core::ports::AdminError> {
        Err(letopis_core::ports::AdminError("unused".into()))
    }
    async fn undo_needs_stepup(
        &self,
        _: &str,
    ) -> Result<letopis_core::admin::AdminReply<bool>, letopis_core::ports::AdminError> {
        Err(letopis_core::ports::AdminError("unused".into()))
    }
    async fn apply_settings(
        &self,
    ) -> Result<letopis_core::admin::AdminReply<String>, letopis_core::ports::AdminError> {
        Err(letopis_core::ports::AdminError("unused".into()))
    }
    async fn pending_settings_changes(&self) -> Result<usize, letopis_core::ports::AdminError> {
        Err(letopis_core::ports::AdminError("unused".into()))
    }
    async fn providers(
        &self,
    ) -> Result<Vec<letopis_core::admin::ProviderView>, letopis_core::ports::AdminError> {
        Err(letopis_core::ports::AdminError("unused".into()))
    }
    async fn trust_provider(
        &self,
        _: &str,
        _: bool,
    ) -> Result<letopis_core::admin::AdminReply<String>, letopis_core::ports::AdminError> {
        Err(letopis_core::ports::AdminError("unused".into()))
    }
    async fn untrust_provider(
        &self,
        _: &str,
    ) -> Result<letopis_core::admin::AdminReply<String>, letopis_core::ports::AdminError> {
        Err(letopis_core::ports::AdminError("unused".into()))
    }
    async fn clients(
        &self,
    ) -> Result<Vec<letopis_core::admin::ClientView>, letopis_core::ports::AdminError> {
        Err(letopis_core::ports::AdminError("unused".into()))
    }
    async fn add_client(
        &self,
        _: &str,
        _: bool,
        _: &std::collections::BTreeSet<letopis_core::api_client::Scope>,
    ) -> Result<
        letopis_core::admin::AdminReply<letopis_core::admin::NewClientToken>,
        letopis_core::ports::AdminError,
    > {
        Err(letopis_core::ports::AdminError("unused".into()))
    }
    async fn revoke_client(
        &self,
        _: &str,
    ) -> Result<letopis_core::admin::AdminReply<String>, letopis_core::ports::AdminError> {
        Err(letopis_core::ports::AdminError("unused".into()))
    }
    async fn change_client_scopes(
        &self,
        _: &str,
        _: &[letopis_core::api_client::Scope],
        _: &[letopis_core::api_client::Scope],
    ) -> Result<
        letopis_core::admin::AdminReply<
            std::collections::BTreeSet<letopis_core::api_client::Scope>,
        >,
        letopis_core::ports::AdminError,
    > {
        Err(letopis_core::ports::AdminError("unused".into()))
    }
    async fn set_client_trusted(
        &self,
        _: &str,
        _: bool,
    ) -> Result<letopis_core::admin::AdminReply<String>, letopis_core::ports::AdminError> {
        Err(letopis_core::ports::AdminError("unused".into()))
    }
    async fn plugin_names(&self) -> Result<Vec<String>, letopis_core::ports::AdminError> {
        Err(letopis_core::ports::AdminError("unused".into()))
    }
    async fn secret_names(
        &self,
    ) -> Result<Vec<letopis_core::admin::SecretName>, letopis_core::ports::AdminError> {
        Err(letopis_core::ports::AdminError("unused".into()))
    }
    async fn plugins(
        &self,
    ) -> Result<Vec<letopis_core::admin::PluginView>, letopis_core::ports::AdminError> {
        Err(letopis_core::ports::AdminError("unused".into()))
    }
    async fn plugin_preview(
        &self,
        _: &str,
    ) -> Result<
        letopis_core::admin::AdminReply<letopis_core::admin::PluginPreview>,
        letopis_core::ports::AdminError,
    > {
        Err(letopis_core::ports::AdminError("unused".into()))
    }
    async fn plugin_approve(
        &self,
        _: &str,
        _: &str,
    ) -> Result<letopis_core::admin::AdminReply<String>, letopis_core::ports::AdminError> {
        Err(letopis_core::ports::AdminError("unused".into()))
    }
    async fn plugin_set_enabled(
        &self,
        _: &str,
        _: bool,
    ) -> Result<
        letopis_core::admin::AdminReply<letopis_core::admin::SettingsDone>,
        letopis_core::ports::AdminError,
    > {
        Err(letopis_core::ports::AdminError("unused".into()))
    }
}

fn deps(store: Arc<MemoryStore>, clock: Arc<FakeClock>) -> Deps {
    Deps {
        store,
        files: Arc::new(Unused),
        models: Arc::new(ScriptedModels::new()),
        transcriber: Arc::new(Unused),
        fetcher: Arc::new(Unused),
        clock,
        chat: Arc::new(NullChat),
        embedder: None,
        notifier: None,
        home: Vec::new(),
        morning_on_first_message: false,
        morning_at: None,
        quiet_hours: None,
        attention: Default::default(),
    }
}

/// The web state the hub serves: the deps plus a login service over the same
/// store and clock, with `NoSeed`.
fn web_state() -> letopis_web::WebState {
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(FakeClock::new());
    let auth = Arc::new(letopis_web::auth::service::AuthService::new(
        store.clone(),
        Arc::new(letopis_web::auth::service::NoSeed),
        clock.clone(),
    ));
    letopis_web::WebState::new(deps(store, clock), auth, Arc::new(UnusedAdmin))
}

fn config(listen: &str) -> Web {
    Web {
        listen: listen.parse().unwrap(),
    }
}

/// No `[web]` section binds nothing.
#[tokio::test]
async fn no_section_binds_nothing() {
    assert!(web::bind(None).await.unwrap().is_none());
}

/// The bound server answers `GET /healthz` over real TCP and stops when the
/// shutdown future resolves.
#[tokio::test]
async fn serves_health_and_stops_on_shutdown() {
    letopis_hub::install_tls_provider();
    let listener = web::bind(Some(&config("127.0.0.1:0")))
        .await
        .unwrap()
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(web::serve(Some(listener), web_state(), async {
        let _ = stopped.await;
    }));
    let response = reqwest::get(format!("http://{addr}/healthz"))
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.text().await.unwrap(), "ok");
    stop.send(()).unwrap();
    let result = tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .expect("the server stops after the shutdown future resolves")
        .unwrap();
    assert!(result.is_ok());
}

/// An address already taken is a start-up error naming it, `HubError::Web`.
#[tokio::test]
async fn a_taken_address_is_a_startup_error_naming_it() {
    let first = web::bind(Some(&config("127.0.0.1:0")))
        .await
        .unwrap()
        .unwrap();
    let taken = first.local_addr().unwrap();
    let err = web::bind(Some(&config(&taken.to_string())))
        .await
        .unwrap_err();
    assert!(
        matches!(err, letopis_hub::HubError::Web(_)),
        "the error is HubError::Web: {err:?}"
    );
    assert!(err.to_string().contains(&taken.to_string()), "{err}");
}

/// `GET /` over the real socket redirects to the login page: 303 with a
/// `Location` starting `/login`, no redirect followed.
#[tokio::test]
async fn the_hub_web_server_redirects_the_root_to_login() {
    letopis_hub::install_tls_provider();
    let listener = web::bind(Some(&config("127.0.0.1:0")))
        .await
        .unwrap()
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(web::serve(Some(listener), web_state(), async {
        let _ = stopped.await;
    }));
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let response = client.get(format!("http://{addr}/")).send().await.unwrap();
    assert_eq!(response.status(), 303);
    let location = response
        .headers()
        .get(reqwest::header::LOCATION)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(location.starts_with("/login"), "{location}");
    stop.send(()).unwrap();
    let result = tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .expect("the server stops after the shutdown future resolves")
        .unwrap();
    assert!(result.is_ok());
}

/// A password of 12+ characters for the hub's init.
const PASSWORD: &str = "correct-horse-battery-staple";
/// A valid 64-hex master key.
const KEY_HEX: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
/// A second valid 64-hex key that cannot open what the first sealed.
const OTHER_KEY_HEX: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";

fn master_key(hex: &str) -> MasterKey {
    MasterKey::from_secret(&Secret::new(hex)).unwrap()
}

/// The seed line of an init text: the third line, trimmed.
fn seed_line_of(text: &str) -> String {
    text.lines()
        .nth(2)
        .expect("the seed line")
        .trim()
        .to_string()
}

/// A real login through the running hub: init through `web_ops`, serve, and
/// `POST /login` with a valid Origin answers 303 with a fresh session
/// cookie — the hub's seed provider works end to end.
#[tokio::test]
async fn a_login_through_the_running_hub_works() {
    letopis_hub::install_tls_provider();
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(FakeClock::new());
    let params = PasswordParams::for_tests();
    let text = web_ops::init(
        &*store,
        Some(&master_key(KEY_HEX)),
        &*clock,
        &params,
        PASSWORD,
    )
    .await
    .unwrap();
    let seed = Seed::from_base32(&seed_line_of(&text)).unwrap();
    let code = code_at(seed.bytes(), step_of(clock.now().as_second()));
    let service = Arc::new(auth_service(
        store.clone(),
        HubSeed::new(store.clone(), Some(master_key(KEY_HEX))),
        clock.clone(),
    ));
    let listener = web::bind(Some(&config("127.0.0.1:0")))
        .await
        .unwrap()
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(web::serve(
        Some(listener),
        letopis_web::WebState::new(deps(store, clock), service, Arc::new(UnusedAdmin)),
        async {
            let _ = stopped.await;
        },
    ));
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let response = client
        .post(format!("http://{addr}/login"))
        .header(reqwest::header::ORIGIN, format!("http://{addr}"))
        .header(
            reqwest::header::CONTENT_TYPE,
            "application/x-www-form-urlencoded",
        )
        .body(format!("password={PASSWORD}&code={code}&next=/"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 303);
    let cookie = response
        .headers()
        .get(reqwest::header::SET_COOKIE)
        .expect("the login set a cookie")
        .to_str()
        .unwrap();
    assert!(cookie.starts_with("__Host-letopis_session="), "{cookie}");
    stop.send(()).unwrap();
    let result = tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .expect("the server stops after the shutdown future resolves")
        .unwrap();
    assert!(result.is_ok());
}

/// A seed the master key cannot open is a 503 pointing at the docs: the
/// body says nothing about why and carries none of the seed or the key.
#[tokio::test]
async fn a_broken_seed_is_a_503_with_the_pointer_text() {
    letopis_hub::install_tls_provider();
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(FakeClock::new());
    let params = PasswordParams::for_tests();
    let text = web_ops::init(
        &*store,
        Some(&master_key(KEY_HEX)),
        &*clock,
        &params,
        PASSWORD,
    )
    .await
    .unwrap();
    let seed_base32 = seed_line_of(&text);
    // The hub with a key that cannot open the stored seed.
    let service = Arc::new(auth_service(
        store.clone(),
        HubSeed::new(store.clone(), Some(master_key(OTHER_KEY_HEX))),
        clock.clone(),
    ));
    let listener = web::bind(Some(&config("127.0.0.1:0")))
        .await
        .unwrap()
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(web::serve(
        Some(listener),
        letopis_web::WebState::new(deps(store, clock), service, Arc::new(UnusedAdmin)),
        async {
            let _ = stopped.await;
        },
    ));
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let response = client
        .post(format!("http://{addr}/login"))
        .header(reqwest::header::ORIGIN, format!("http://{addr}"))
        .header(
            reqwest::header::CONTENT_TYPE,
            "application/x-www-form-urlencoded",
        )
        .body(format!("password={PASSWORD}&code=123456&next=/"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 503);
    let body = response.text().await.unwrap();
    assert!(body.contains("Not available right now"), "{body}");
    assert!(body.contains("Try again in a moment."), "{body}");
    assert!(!body.contains(&seed_base32), "{body}");
    assert!(!body.contains(KEY_HEX), "{body}");
    assert!(!body.contains(OTHER_KEY_HEX), "{body}");
    stop.send(()).unwrap();
    let result = tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .expect("the server stops after the shutdown future resolves")
        .unwrap();
    assert!(result.is_ok());
}
