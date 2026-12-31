//! Test support for the web crate: the shared app, request helpers, the
//! canned [`FakeAdmin`] and the unused fakes, shared by the tests in `tests/`
//! (shared by the page tests).

// Test code fails loudly on broken preconditions (same reason as the api tests' allow).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions; R6's ban is for library code"
)]
// The support is shared by more than one test binary; each binary sees only the
// part it uses (same reason as the api tests' support module).
#![allow(
    dead_code,
    reason = "shared test support: unused items in a binary are the other binaries' items"
)]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::http::HeaderValue;
use axum::http::Method;
use axum::http::header::{CONTENT_TYPE, COOKIE, HOST, ORIGIN, SET_COOKIE};
use axum::response::Response;
use http_body_util::BodyExt;
use jiff::Timestamp;
use letopis_core::admin::{
    AdminReply, BootstrapKind, ClientView, KeyLayer, KeyView, NewClientToken, PluginPreview,
    PluginView, ProviderView, SecretName, SectionSource, SectionView, SettingsChangeDiff,
    SettingsChangeView, SettingsDone, ValueKind, ValueType,
};
use letopis_core::api_client::{Scope, default_scopes};
use letopis_core::capture::FileRef;
use letopis_core::change::{RunKind, RunSummary};
use letopis_core::chat::{Inbound, InteractionRef, MessageRef, Outbound};
use letopis_core::error::{ChatError, FetchError, FileError, ModelError};
use letopis_core::ids::{JobId, RunId};
use letopis_core::job::{FailedJob, JobCount, JobKind, JobsOverview};
use letopis_core::model::{ProviderStatus, TranscribeHint};
use letopis_core::ports::{
    AdminError, AdminPort, AppOutbox, CallSpend, ChatGateway, Clock, FileStore, InboundHandler,
    PageFetcher, Transcriber, WebAuthRepo,
};
use letopis_core::status::{PassiveLast, StatusView};
use letopis_core::web_page::Page;
use letopis_engine::deps::{Deps, Store};
use letopis_testkit::{FakeClock, HookedStore, MemoryStore, ScriptedModels, fixtures};
use letopis_web::WebState;
use letopis_web::auth::password::{PasswordParams, hash_password};
use letopis_web::auth::service::AuthService;
use letopis_web::auth::session::SeedProvider;
use letopis_web::auth::totp::{Seed, code_at, step_of};
use letopis_web::chat::AppInbound;
use tower::ServiceExt;
use url::form_urlencoded;

/// A handler that does nothing: the tests that wire a chat route never send
/// anything (moved here with the state's chat test).
pub struct Noop;

#[async_trait]
impl InboundHandler for Noop {
    async fn handle(&self, _: Inbound) {}
}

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

#[async_trait]
impl ChatGateway for Unused {
    async fn send(&self, _: Outbound) -> Result<MessageRef, ChatError> {
        Err(ChatError::Refused("unused".into()))
    }
    async fn edit(&self, _: &MessageRef, _: Outbound) -> Result<(), ChatError> {
        Err(ChatError::Refused("unused".into()))
    }
    async fn react(&self, _: &MessageRef, _: &str) -> Result<(), ChatError> {
        Err(ChatError::Refused("unused".into()))
    }
    async fn unreact(&self, _: &MessageRef, _: &str) -> Result<(), ChatError> {
        Err(ChatError::Refused("unused".into()))
    }
    async fn respond(&self, _: &InteractionRef, _: Outbound) -> Result<(), ChatError> {
        Err(ChatError::Refused("unused".into()))
    }
    async fn acknowledge(&self, _: &InteractionRef) -> Result<(), ChatError> {
        Err(ChatError::Refused("unused".into()))
    }
}

/// Deps over the given store and clock, with the unused fakes for the ports the
/// web tests never reach.
pub fn deps(store: Arc<dyn Store>, clock: Arc<dyn Clock>) -> Deps {
    Deps {
        store,
        files: Arc::new(Unused),
        models: Arc::new(ScriptedModels::new()),
        transcriber: Arc::new(Unused),
        fetcher: Arc::new(Unused),
        clock,
        chat: Arc::new(Unused),
        embedder: None,
        notifier: None,
        home: Vec::new(),
        morning_on_first_message: false,
        morning_at: None,
        quiet_hours: None,
        attention: Default::default(),
    }
}

/// Web state over a memory store, a fake clock, scripted models, the unused
/// fakes and a default [`FakeAdmin`]. The login service carries `NoSeed`: the
/// tests that use this never log in.
pub fn state() -> WebState {
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(FakeClock::new());
    let auth = Arc::new(letopis_web::auth::service::AuthService::new(
        store.clone(),
        Arc::new(NoSeed),
        clock.clone(),
    ));
    WebState::new(deps(store, clock), auth, Arc::new(FakeAdmin::default()))
}

/// The user's password in these tests.
pub const PASSWORD: &str = "correct horse battery";

/// The fixed fake token the clients arms hand out: `lt_` + 64 `a`s —
/// the real shape (`lt_` + 64 lowercase hex), never a real secret.
pub const FAKE_CLIENT_TOKEN: &str = concat!(
    "lt_",
    "aaaaaaaaaaaaaaaa",
    "aaaaaaaaaaaaaaaa",
    "aaaaaaaaaaaaaaaa",
    "aaaaaaaaaaaaaaaa"
);

/// The RFC 4226 test key, base32: the seed every test uses.
pub const SEED_BASE32: &str = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";

/// The fixed seed (the RFC key).
pub fn seed() -> Seed {
    Seed::from_base32(SEED_BASE32).expect("the RFC key is valid base32")
}

/// The TOTP code for the clock's current step.
pub fn code_now(clock: &FakeClock) -> String {
    code_at(seed().bytes(), step_of(clock.now().as_second()))
}

/// A seed provider that always gives the fixed seed.
pub struct FixedSeed;

#[async_trait]
impl SeedProvider for FixedSeed {
    async fn seed(&self) -> Result<Option<Seed>, String> {
        Ok(Some(seed()))
    }
}

/// A seed provider that says no seed is stored.
pub struct NoSeed;

#[async_trait]
impl SeedProvider for NoSeed {
    async fn seed(&self) -> Result<Option<Seed>, String> {
        Ok(None)
    }
}

/// The password of [`PASSWORD`] hashed with the test parameters, seeded at the
/// clock's start.
pub async fn seed_credentials(store: &MemoryStore, clock: &FakeClock) {
    let hash = hash_password(PASSWORD, &PasswordParams::for_tests()).expect("hash the password");
    store
        .put_web_credentials(&hash, &[], clock.now())
        .await
        .expect("seed the credentials");
}

/// The fixed-seed auth service with the test password parameters over the store.
pub fn service(store: Arc<MemoryStore>, clock: Arc<FakeClock>) -> Arc<AuthService> {
    Arc::new(
        AuthService::new(store.clone(), Arc::new(FixedSeed), clock.clone())
            .with_params(PasswordParams::for_tests()),
    )
}

/// The web app under test: the router, the state behind it, the store and clock,
/// the auth service for assertions and the [`FakeAdmin`] behind the port.
pub struct App {
    /// The router under test.
    pub router: Router,
    /// The state behind the router.
    pub state: WebState,
    /// The memory store behind it.
    pub store: Arc<MemoryStore>,
    /// The fake clock behind it.
    pub clock: Arc<FakeClock>,
    /// The auth service behind it.
    pub service: Arc<AuthService>,
    /// The admin port behind it, with its canned answers.
    pub admin: Arc<FakeAdmin>,
}

/// The app: a memory store, a fake clock, the fixed seed and the test password
/// parameters, with the credentials ([`PASSWORD`]) seeded at the clock's start
/// and a default [`FakeAdmin`].
pub async fn app() -> App {
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(FakeClock::new());
    seed_credentials(&store, &clock).await;
    let service = service(store.clone(), clock.clone());
    parts(store, clock, service)
}

/// The app over the given parts: the router and state over them.
pub fn parts(store: Arc<MemoryStore>, clock: Arc<FakeClock>, service: Arc<AuthService>) -> App {
    let deps = deps(store.clone(), clock.clone());
    let admin = Arc::new(FakeAdmin::default());
    let state = WebState::new(deps, service.clone(), admin.clone());
    let router = letopis_web::router(state.clone());
    App {
        router,
        state,
        store,
        clock,
        service,
        admin,
    }
}

/// The app with the chat routes wired: the same parts as `app`, the state
/// over an [`AppInbound`] built over `handler` and `files`, and the router over it.
pub fn app_with_chat(app: &App, handler: Arc<dyn InboundHandler>, files: Arc<TestFiles>) -> App {
    app_with_outbox(app, app.store.clone(), handler, files)
}

/// The app with the chat routes wired over a given outbox: the
/// handler and the file store as in [`app_with_chat`], the outbox the caller brings —
/// a test that needs a store failure wraps the memory store in one.
pub fn app_with_outbox(
    app: &App,
    outbox: Arc<dyn AppOutbox>,
    handler: Arc<dyn InboundHandler>,
    files: Arc<TestFiles>,
) -> App {
    let inbound = Arc::new(AppInbound::new(outbox, handler, app.clock.clone()));
    let mut deps = deps(app.store.clone(), app.clock.clone());
    deps.files = files;
    let state = WebState::new(deps, app.service.clone(), app.admin.clone()).with_chat(inbound);
    let router = letopis_web::router(state.clone());
    App {
        router,
        state,
        store: app.store.clone(),
        clock: app.clock.clone(),
        service: app.service.clone(),
        admin: app.admin.clone(),
    }
}

/// The app over a hooked store: the same parts as [`app_with_outbox`],
/// the state over the store the test hooked — a [`HookedStore`] wrapping the app's
/// memory store — and the auth still on `app.store`: the login service keeps the
/// original store, so a session logs in as usual.
pub fn app_with_store(app: &App, store: Arc<HookedStore>) -> App {
    let deps = deps(store, app.clock.clone());
    let state = WebState::new(deps, app.service.clone(), app.admin.clone());
    let router = letopis_web::router(state.clone());
    App {
        router,
        state,
        store: app.store.clone(),
        clock: app.clock.clone(),
        service: app.service.clone(),
        admin: app.admin.clone(),
    }
}

/// The app's parts over a state the test built itself: the
/// router over it and the parts as they are.
pub fn with_router(app: &App, state: WebState) -> App {
    App {
        router: letopis_web::router(state.clone()),
        state,
        store: app.store.clone(),
        clock: app.clock.clone(),
        service: app.service.clone(),
        admin: app.admin.clone(),
    }
}

/// A file store the tests fill by hand: the bytes behind each SHA-256, so
/// the file route can serve one and refuse the rest.
#[derive(Default)]
pub struct TestFiles {
    files: Mutex<BTreeMap<String, Vec<u8>>>,
}

impl TestFiles {
    /// Stores `bytes` and answers its SHA-256, the way the real store does.
    pub async fn put(
        &self,
        bytes: Vec<u8>,
        mime: &str,
        name: Option<&str>,
    ) -> Result<FileRef, FileError> {
        let sha = sha256_hex(&bytes);
        let size = u64::try_from(bytes.len()).unwrap_or(0);
        self.files.lock().unwrap().insert(sha.clone(), bytes);
        Ok(FileRef {
            sha256: sha,
            mime: mime.to_string(),
            name: name.map(str::to_string),
            bytes: size,
            duration_secs: None,
        })
    }
}

#[async_trait]
impl FileStore for TestFiles {
    async fn put(
        &self,
        bytes: &[u8],
        mime: &str,
        name: Option<&str>,
    ) -> Result<FileRef, FileError> {
        self.put(bytes.to_vec(), mime, name).await
    }
    async fn get(&self, sha: &str) -> Result<Vec<u8>, FileError> {
        self.files
            .lock()
            .unwrap()
            .get(sha)
            .cloned()
            .ok_or_else(|| FileError::NotFound(sha.to_string()))
    }
}

/// The lowercase hex SHA-256 of `bytes`.
fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

/// One request through the app with `Host: letopis.test` and
/// `Origin: http://letopis.test` added — the origin guard's match.
pub async fn send(app: &Router, request: Request) -> Response {
    let mut request = request;
    request
        .headers_mut()
        .insert(HOST, HeaderValue::from_static("letopis.test"));
    request
        .headers_mut()
        .insert(ORIGIN, HeaderValue::from_static("http://letopis.test"));
    app.clone()
        .oneshot(request)
        .await
        .expect("the router answers")
}

/// One request through the app without the default headers: the tests that
/// remove `Host` or `Origin` (the origin guard's refusals).
pub async fn send_bare(app: &Router, request: Request) -> Response {
    app.clone()
        .oneshot(request)
        .await
        .expect("the router answers")
}

/// The response body as text.
pub async fn body_text(response: Response) -> String {
    String::from_utf8(
        response
            .into_body()
            .collect()
            .await
            .expect("the body")
            .to_bytes()
            .to_vec(),
    )
    .expect("utf-8")
}

/// The response body as JSON: the chat routes answer JSON only.
pub async fn json_of(response: Response) -> serde_json::Value {
    serde_json::from_str(&body_text(response).await).expect("the answer is JSON")
}

/// The session token from the response's `Set-Cookie`, if it set one.
pub fn session_cookie_value(response: &Response) -> Option<String> {
    let value = response.headers().get(SET_COOKIE)?.to_str().ok()?;
    let value = value.strip_prefix("__Host-letopis_session=")?;
    Some(value.split(';').next()?.trim().to_string())
}

/// A form-encoded request body.
pub fn form_body(fields: &[(&str, &str)]) -> String {
    let mut serialized = form_urlencoded::Serializer::new(String::new());
    for (name, value) in fields {
        serialized.append_pair(name, value);
    }
    serialized.finish()
}

/// A `POST /login` with the seeded password, the clock's code and the redirect
/// target `next`.
pub fn login_request(password: &str, code: &str, next: &str) -> Request {
    Request::builder()
        .method(Method::POST)
        .uri("/login")
        .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(form_body(&[
            ("password", password),
            ("code", code),
            ("next", next),
        ])))
        .unwrap()
}

/// A `POST /login` that already carries an old session cookie.
pub fn login_request_with(old: &str, password: &str, code: &str, next: &str) -> Request {
    let mut request = login_request(password, code, next);
    request.headers_mut().insert(
        COOKIE,
        HeaderValue::from_str(&format!("__Host-letopis_session={old}")).unwrap(),
    );
    request
}

/// A request with the session cookie and a form body.
pub fn cookie_form(token: &str, method: Method, uri: &str, body: &str) -> Request {
    Request::builder()
        .method(method)
        .uri(uri)
        .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
        .header(
            COOKIE,
            HeaderValue::from_str(&format!("__Host-letopis_session={token}")).unwrap(),
        )
        .body(Body::from(body.to_string()))
        .unwrap()
}

/// The session's CSRF token from a page's hidden `csrf` input.
pub fn csrf_of(page: &str) -> Option<String> {
    let rest = page.split_once("name=\"csrf\" value=\"")?.1;
    Some(rest.split_once('"')?.0.to_string())
}

/// Log in through `POST /login` with the seeded password and the clock's code,
/// then read the session's CSRF token from the next page's hidden `csrf` input.
/// Returns the session cookie value and the CSRF token.
pub async fn login(app: &App) -> (String, String) {
    let response = send(
        &app.router,
        login_request(PASSWORD, &code_now(&app.clock), "/"),
    )
    .await;
    let token = session_cookie_value(&response).expect("the login set a cookie");
    let page = body_text(send(&app.router, cookie_form(&token, Method::GET, "/", "")).await).await;
    let csrf = csrf_of(&page).expect("the page carries the csrf token");
    (token, csrf)
}

/// A minimal empty [`StatusView`]: [`CallSpend`] has no `Default`, so it is
/// built field by field.
pub fn empty_status() -> StatusView {
    StatusView {
        at: Timestamp::UNIX_EPOCH,
        providers: Vec::new(),
        captures_24h: 0,
        live_items: 0,
        passive: None,
        spend: CallSpend {
            micro_usd: 0,
            unpriced: 0,
            failed_unpriced: 0,
        },
        recent_runs: Vec::new(),
        jobs: JobsOverview {
            counts: Vec::new(),
            failed: Vec::new(),
        },
        unprocessed: 0,
        notes: Vec::new(),
    }
}

/// The failed job's error text in [`view`]: over 200 characters, so the page
/// tests can prove the cut ( proves the escaping with a markup error of
/// its own).
pub const FAILED_ERROR: &str = concat!(
    "provider refused: rate limit exceeded, retry later. ",
    "provider refused: rate limit exceeded, retry later. ",
    "provider refused: rate limit exceeded, retry later. ",
    "provider refused: rate limit exceeded, retry later."
);

/// The [`StatusView`] of the page tests, every section filled: one provider up
/// and trusted, one down and untrusted with its detail, the counts, a passive
/// line, spend with both optional parts, a busy queue with one failed job, two
/// runs (one undone), two notes. The times sit at the fake clock's start, so
/// local time in Sofia is `2026-12-08 12:00`.
pub fn view() -> StatusView {
    StatusView {
        at: fixtures::ts("2026-12-08T10:00:00Z"),
        providers: vec![
            ProviderStatus {
                name: "codex".into(),
                up: true,
                trusted: true,
                detail: None,
            },
            ProviderStatus {
                name: "litellm".into(),
                up: false,
                trusted: false,
                detail: Some("out of quota until 14:00".into()),
            },
        ],
        captures_24h: 3,
        live_items: 12,
        passive: Some(PassiveLast {
            count: 7,
            client: "collect".into(),
            at: fixtures::ts("2026-12-08T09:30:00Z"),
        }),
        spend: CallSpend {
            micro_usd: 1_234_567,
            unpriced: 2,
            failed_unpriced: 1,
        },
        recent_runs: vec![
            RunSummary {
                run: RunId::new(),
                kind: RunKind::Filing,
                capture: None,
                changes: 2,
                at: fixtures::ts("2026-12-08T09:00:00Z"),
                undone: false,
            },
            RunSummary {
                run: RunId::new(),
                kind: RunKind::WordFix,
                capture: None,
                changes: 1,
                at: fixtures::ts("2026-12-08T08:00:00Z"),
                undone: true,
            },
        ],
        jobs: JobsOverview {
            counts: vec![JobCount {
                kind: JobKind::process_capture(),
                queued: 1,
                running: 2,
                done: 4,
                failed: 1,
            }],
            failed: vec![FailedJob {
                id: JobId::new(),
                kind: JobKind::embed(),
                error: FAILED_ERROR.to_string(),
                attempts: 3,
                max_attempts: 5,
                at: fixtures::ts("2026-12-08T09:45:00Z"),
            }],
        },
        unprocessed: 0,
        notes: vec![
            "trust: 1 provider trusted".to_string(),
            "plugins: finance ok".to_string(),
        ],
    }
}

/// One settings key as the AI tasks tests build it: `ty` says the
/// type, `value` the leaf's text, `items` the scalar items of a list. Plain,
/// file layer — the page reads only the type, the path and these two.
pub fn key(path: &str, ty: ValueType, value: &str, items: &[&str]) -> KeyView {
    KeyView {
        path: path.into(),
        value: value.into(),
        kind: ValueKind::Plain,
        layer: KeyLayer::File,
        ty,
        items: items.iter().map(|item| item.to_string()).collect(),
    }
}

/// One settings section with the given keys: the shape the hub's
/// section list answers, file layer, no bootstrap.
pub fn section(name: &str, keys: Vec<KeyView>) -> SectionView {
    SectionView {
        name: name.into(),
        source: SectionSource::File,
        bootstrap: BootstrapKind::No,
        keys,
    }
}

/// An empty [`PluginPreview`]: the fake's default preview answer, every
/// field empty.
fn empty_preview() -> PluginPreview {
    PluginPreview {
        name: String::new(),
        version: String::new(),
        description: String::new(),
        program: String::new(),
        command: Vec::new(),
        sensitive: false,
        secrets: Vec::new(),
        network: Vec::new(),
        jobs: Vec::new(),
        tools: Vec::new(),
        commands: Vec::new(),
        digest: String::new(),
    }
}

/// One `change_client_scopes` call: the client's name, the scopes to add and the
/// ones to remove.
type ScopesCall = (String, Vec<Scope>, Vec<Scope>);

/// The hub's admin port over canned answers: each answer is kept as a
/// `Result`, so tests can use a failing port; every call is logged. The mutating
/// arms carry a canned [`AdminReply`] per call and a log of their
/// arguments. The history arms add the diffs, the undo and the
/// step-up question; the apply arm the restart request.
pub struct FakeAdmin {
    status: Mutex<Result<StatusView, AdminError>>,
    /// The monthly soft budget in USD: the default is the
    /// engine's default of $20, the tests set the rest.
    monthly_budget: Mutex<Result<f64, AdminError>>,
    sections: Mutex<Result<Vec<SectionView>, AdminError>>,
    /// How many settings changes wait for a restart: the number the
    /// bar reads, 0 by default so no test sees a bar unless it sets one; the
    /// failure set can fail the read like any other read.
    pending: Mutex<Result<usize, AdminError>>,
    history: Mutex<Result<Vec<SettingsChangeView>, AdminError>>,
    diffs: Mutex<Result<Vec<SettingsChangeDiff>, AdminError>>,
    calls: Mutex<Vec<&'static str>>,
    // The failing reads: the method names that answer `AdminError("boom")`.
    fail: Mutex<BTreeSet<&'static str>>,
    set_reply: Mutex<AdminReply<SettingsDone>>,
    unset_reply: Mutex<AdminReply<SettingsDone>>,
    undo_reply: Mutex<AdminReply<String>>,
    stepup_reply: Mutex<AdminReply<bool>>,
    apply_reply: Mutex<AdminReply<String>>,
    set_calls: Mutex<Vec<(String, String)>>,
    unset_calls: Mutex<Vec<String>>,
    diff_calls: Mutex<Vec<u32>>,
    undo_calls: Mutex<Vec<String>>,
    stepup_calls: Mutex<Vec<String>>,
    apply_calls: Mutex<usize>,
    providers: Mutex<Result<Vec<ProviderView>, AdminError>>,
    trust_reply: Mutex<AdminReply<String>>,
    untrust_reply: Mutex<AdminReply<String>>,
    trust_calls: Mutex<Vec<(String, bool)>>,
    untrust_calls: Mutex<Vec<String>>,
    // The API clients: canned answers per mutating call, a log of the
    // arguments, and the fixed fake token ([`FAKE_CLIENT_TOKEN`]).
    clients: Mutex<Result<Vec<ClientView>, AdminError>>,
    add_reply: Mutex<AdminReply<NewClientToken>>,
    revoke_reply: Mutex<AdminReply<String>>,
    scopes_reply: Mutex<AdminReply<BTreeSet<Scope>>>,
    trust_client_reply: Mutex<AdminReply<String>>,
    plugin_names: Mutex<Result<Vec<String>, AdminError>>,
    add_calls: Mutex<Vec<(String, bool, Vec<Scope>)>>,
    revoke_calls: Mutex<Vec<String>>,
    scopes_calls: Mutex<Vec<ScopesCall>>,
    trust_client_calls: Mutex<Vec<(String, bool)>>,
    // The secrets page: the names and dates canned per call, and a
    // value string held in the fake only — the page tests assert it never
    // reaches a page, because the port has no field for one.
    secret_names: Mutex<Result<Vec<SecretName>, AdminError>>,
    planted_value: Mutex<String>,
    // The plugins page: the plugin views canned per call.
    plugins: Mutex<Result<Vec<PluginView>, AdminError>>,
    // The plugin actions: the canned preview (a `Done` preview or
    // a `Refused` text or an `Err`), the two mutating replies and a log of
    // their arguments.
    preview: Mutex<Result<AdminReply<PluginPreview>, AdminError>>,
    approve_reply: Mutex<AdminReply<String>>,
    set_enabled_reply: Mutex<AdminReply<SettingsDone>>,
    preview_calls: Mutex<Vec<String>>,
    approve_calls: Mutex<Vec<(String, String)>>,
    set_enabled_calls: Mutex<Vec<(String, bool)>>,
}

impl Default for FakeAdmin {
    fn default() -> Self {
        Self {
            status: Mutex::new(Ok(empty_status())),
            monthly_budget: Mutex::new(Ok(20.0)),
            sections: Mutex::new(Ok(Vec::new())),
            pending: Mutex::new(Ok(0)),
            history: Mutex::new(Ok(Vec::new())),
            diffs: Mutex::new(Ok(Vec::new())),
            calls: Mutex::new(Vec::new()),
            fail: Mutex::new(BTreeSet::new()),
            set_reply: Mutex::new(AdminReply::Done(SettingsDone {
                text: "saved".into(),
                change: None,
            })),
            unset_reply: Mutex::new(AdminReply::Done(SettingsDone {
                text: "unset".into(),
                change: None,
            })),
            undo_reply: Mutex::new(AdminReply::Done("undone".into())),
            stepup_reply: Mutex::new(AdminReply::Done(false)),
            apply_reply: Mutex::new(AdminReply::Done("restart requested".into())),
            set_calls: Mutex::new(Vec::new()),
            unset_calls: Mutex::new(Vec::new()),
            diff_calls: Mutex::new(Vec::new()),
            undo_calls: Mutex::new(Vec::new()),
            stepup_calls: Mutex::new(Vec::new()),
            apply_calls: Mutex::new(0),
            providers: Mutex::new(Ok(Vec::new())),
            trust_reply: Mutex::new(AdminReply::Done("trusted".into())),
            untrust_reply: Mutex::new(AdminReply::Done("untrusted".into())),
            trust_calls: Mutex::new(Vec::new()),
            untrust_calls: Mutex::new(Vec::new()),
            clients: Mutex::new(Ok(Vec::new())),
            add_reply: Mutex::new(AdminReply::Done(NewClientToken::new(
                "hermes",
                FAKE_CLIENT_TOKEN,
            ))),
            revoke_reply: Mutex::new(AdminReply::Done("revoked hermes".into())),
            scopes_reply: Mutex::new(AdminReply::Done(default_scopes())),
            trust_client_reply: Mutex::new(AdminReply::Done("hermes is now trusted".into())),
            plugin_names: Mutex::new(Ok(Vec::new())),
            add_calls: Mutex::new(Vec::new()),
            revoke_calls: Mutex::new(Vec::new()),
            scopes_calls: Mutex::new(Vec::new()),
            trust_client_calls: Mutex::new(Vec::new()),
            secret_names: Mutex::new(Ok(Vec::new())),
            planted_value: Mutex::new(String::new()),
            plugins: Mutex::new(Ok(Vec::new())),
            preview: Mutex::new(Ok(AdminReply::Done(empty_preview()))),
            approve_reply: Mutex::new(AdminReply::Done(
                "approved alpha; it starts after a restart".into(),
            )),
            set_enabled_reply: Mutex::new(AdminReply::Done(SettingsDone {
                text: "set plugins.alpha.enabled. It takes effect after a restart.".into(),
                change: None,
            })),
            preview_calls: Mutex::new(Vec::new()),
            approve_calls: Mutex::new(Vec::new()),
            set_enabled_calls: Mutex::new(Vec::new()),
        }
    }
}

impl FakeAdmin {
    /// Make the listed read methods answer [`AdminError`]("boom"): the
    /// names are the read arms' method names — `"providers"`, `"clients"`,
    /// `"sections"`, `"plugins"` and the rest. added
    /// `"set_setting"`, so the add path's store failure has a test; the other
    /// mutating arms never fail.
    pub fn set_fail(&self, names: &[&'static str]) {
        *self.fail.lock().unwrap() = names.iter().copied().collect();
    }
    /// The read arms' gate: an `Err` when the method is in the fail set.
    fn fail_check(&self, name: &'static str) -> Result<(), AdminError> {
        if self.fail.lock().unwrap().contains(name) {
            Err(AdminError("boom".to_string()))
        } else {
            Ok(())
        }
    }
    /// Set the canned status (an `Ok` view or an `Err`).
    pub fn set_status(&self, status: Result<StatusView, AdminError>) {
        *self.status.lock().unwrap() = status;
    }
    /// Set the monthly budget the usage page reads: an `Ok`
    /// amount in USD or an `Err`.
    pub fn set_monthly_budget(&self, budget: Result<f64, AdminError>) {
        *self.monthly_budget.lock().unwrap() = budget;
    }
    /// Set the canned sections (a `Ok` list or an `Err`).
    pub fn set_sections(&self, sections: Result<Vec<SectionView>, AdminError>) {
        *self.sections.lock().unwrap() = sections;
    }
    /// Set how many settings changes wait for a restart: an `Ok`
    /// count or an `Err`. The default is 0, so no page shows the bar unless a
    /// test sets a number.
    pub fn set_pending(&self, pending: Result<usize, AdminError>) {
        *self.pending.lock().unwrap() = pending;
    }
    /// Set the canned history (a `Ok` list or an `Err`).
    pub fn set_history(&self, history: Result<Vec<SettingsChangeView>, AdminError>) {
        *self.history.lock().unwrap() = history;
    }
    /// Set the canned diffs (a `Ok` list or an `Err`).
    pub fn set_diffs(&self, diffs: Result<Vec<SettingsChangeDiff>, AdminError>) {
        *self.diffs.lock().unwrap() = diffs;
    }
    /// Set the canned answer of `set_setting` (carries
    /// the change log row's id).
    pub fn canned_set_reply(&self, reply: AdminReply<SettingsDone>) {
        *self.set_reply.lock().unwrap() = reply;
    }
    /// Set the canned answer of `unset_setting` (carries
    /// the change log row's id).
    pub fn canned_unset_reply(&self, reply: AdminReply<SettingsDone>) {
        *self.unset_reply.lock().unwrap() = reply;
    }
    /// Set the canned answer of `undo_setting`.
    pub fn canned_undo_reply(&self, reply: AdminReply<String>) {
        *self.undo_reply.lock().unwrap() = reply;
    }
    /// Set the canned answer of `undo_needs_stepup`.
    pub fn canned_stepup_answer(&self, reply: AdminReply<bool>) {
        *self.stepup_reply.lock().unwrap() = reply;
    }
    /// Set the canned answer of `apply_settings`.
    pub fn canned_apply_reply(&self, reply: AdminReply<String>) {
        *self.apply_reply.lock().unwrap() = reply;
    }
    /// Every `set_setting` call as `(path, raw)`, in order.
    pub fn set_call_log(&self) -> Vec<(String, String)> {
        self.set_calls.lock().unwrap().clone()
    }
    /// Every `unset_setting` call's path, in order.
    pub fn unset_call_log(&self) -> Vec<String> {
        self.unset_calls.lock().unwrap().clone()
    }
    /// Every `settings_diffs` call's limit, in order.
    pub fn diff_call_log(&self) -> Vec<u32> {
        self.diff_calls.lock().unwrap().clone()
    }
    /// Every `undo_setting` call's change id, in order.
    pub fn undo_call_log(&self) -> Vec<String> {
        self.undo_calls.lock().unwrap().clone()
    }
    /// Every `undo_needs_stepup` call's change id, in order.
    pub fn stepup_call_log(&self) -> Vec<String> {
        self.stepup_calls.lock().unwrap().clone()
    }
    /// How many `apply_settings` calls were received: the call takes
    /// no arguments, so the log is the count.
    pub fn apply_call_log(&self) -> usize {
        *self.apply_calls.lock().unwrap()
    }
    /// Set the canned providers: an `Ok` list or an `Err`.
    pub fn set_providers(&self, providers: Result<Vec<ProviderView>, AdminError>) {
        *self.providers.lock().unwrap() = providers;
    }
    /// Set the canned answer of `trust_provider`.
    pub fn canned_trust_reply(&self, reply: AdminReply<String>) {
        *self.trust_reply.lock().unwrap() = reply;
    }
    /// Set the canned answer of `untrust_provider`.
    pub fn canned_untrust_reply(&self, reply: AdminReply<String>) {
        *self.untrust_reply.lock().unwrap() = reply;
    }
    /// Every `trust_provider` call as `(name, confirmed)`, in order.
    pub fn trust_call_log(&self) -> Vec<(String, bool)> {
        self.trust_calls.lock().unwrap().clone()
    }
    /// Every `untrust_provider` call's name, in order.
    pub fn untrust_call_log(&self) -> Vec<String> {
        self.untrust_calls.lock().unwrap().clone()
    }
    /// Set the canned clients: an `Ok` list or an `Err`.
    pub fn set_clients(&self, clients: Result<Vec<ClientView>, AdminError>) {
        *self.clients.lock().unwrap() = clients;
    }
    /// Set the canned answer of `add_client`.
    pub fn canned_add_client_reply(&self, reply: AdminReply<NewClientToken>) {
        *self.add_reply.lock().unwrap() = reply;
    }
    /// Set the canned answer of `revoke_client`.
    pub fn canned_revoke_client_reply(&self, reply: AdminReply<String>) {
        *self.revoke_reply.lock().unwrap() = reply;
    }
    /// Set the canned answer of `change_client_scopes`.
    pub fn canned_scopes_reply(&self, reply: AdminReply<BTreeSet<Scope>>) {
        *self.scopes_reply.lock().unwrap() = reply;
    }
    /// Set the canned answer of `set_client_trusted`.
    pub fn canned_trust_client_reply(&self, reply: AdminReply<String>) {
        *self.trust_client_reply.lock().unwrap() = reply;
    }
    /// Set the canned plugin names: an `Ok` list or an `Err`.
    pub fn set_plugin_names(&self, names: Result<Vec<String>, AdminError>) {
        *self.plugin_names.lock().unwrap() = names;
    }
    /// Set the canned secret names: an `Ok` list or an `Err`.
    pub fn set_secret_names(&self, names: Result<Vec<SecretName>, AdminError>) {
        *self.secret_names.lock().unwrap() = names;
    }
    /// Set the canned plugin views: an `Ok` list or an `Err`.
    pub fn set_plugins(&self, plugins: Result<Vec<PluginView>, AdminError>) {
        *self.plugins.lock().unwrap() = plugins;
    }
    /// Hold `value` in the fake only: the secrets page tests plant a
    /// value string here and assert no page ever holds it — the port has no
    /// field for a secret value, so it cannot leave the fake.
    pub fn plant_secret_value(&self, value: &str) {
        *self.planted_value.lock().unwrap() = value.to_string();
    }
    /// Set the canned answer of `plugin_preview`: a `Done` preview,
    /// a `Refused` text or an `Err`.
    pub fn set_preview(&self, preview: Result<AdminReply<PluginPreview>, AdminError>) {
        *self.preview.lock().unwrap() = preview;
    }
    /// Set the canned answer of `plugin_approve`.
    pub fn canned_approve_reply(&self, reply: AdminReply<String>) {
        *self.approve_reply.lock().unwrap() = reply;
    }
    /// Set the canned answer of `plugin_set_enabled` (the reply
    /// carries the change log row's id).
    pub fn canned_set_enabled_reply(&self, reply: AdminReply<SettingsDone>) {
        *self.set_enabled_reply.lock().unwrap() = reply;
    }
    /// Every `plugin_preview` call's name, in order.
    pub fn preview_call_log(&self) -> Vec<String> {
        self.preview_calls.lock().unwrap().clone()
    }
    /// Every `plugin_approve` call as `(name, digest)`, in order.
    pub fn approve_call_log(&self) -> Vec<(String, String)> {
        self.approve_calls.lock().unwrap().clone()
    }
    /// Every `plugin_set_enabled` call as `(name, enabled)`, in order.
    pub fn set_enabled_call_log(&self) -> Vec<(String, bool)> {
        self.set_enabled_calls.lock().unwrap().clone()
    }
    /// Every `add_client` call as `(name, trusted, scopes)`, in order.
    pub fn add_client_call_log(&self) -> Vec<(String, bool, Vec<Scope>)> {
        self.add_calls.lock().unwrap().clone()
    }
    /// Every `revoke_client` call's name, in order.
    pub fn revoke_client_call_log(&self) -> Vec<String> {
        self.revoke_calls.lock().unwrap().clone()
    }
    /// Every `change_client_scopes` call as `(name, add, remove)`, in order.
    pub fn scopes_call_log(&self) -> Vec<ScopesCall> {
        self.scopes_calls.lock().unwrap().clone()
    }
    /// Every `set_client_trusted` call as `(name, trusted)`, in order.
    pub fn trust_client_call_log(&self) -> Vec<(String, bool)> {
        self.trust_client_calls.lock().unwrap().clone()
    }
    /// The name of the last call received, if any.
    pub fn last_call(&self) -> Option<&'static str> {
        self.calls.lock().unwrap().last().copied()
    }
    /// Every call received, in order: a test asks
    /// whether a page read a port at all.
    pub fn calls_log(&self) -> Vec<&'static str> {
        self.calls.lock().unwrap().clone()
    }
    /// How many calls were received.
    pub fn calls_len(&self) -> usize {
        self.calls.lock().unwrap().len()
    }
}

#[async_trait]
impl AdminPort for FakeAdmin {
    async fn status(&self) -> Result<StatusView, AdminError> {
        self.calls.lock().unwrap().push("status");
        self.fail_check("status")?;
        self.status.lock().unwrap().clone()
    }
    async fn monthly_budget_usd(&self) -> Result<f64, AdminError> {
        self.calls.lock().unwrap().push("monthly_budget_usd");
        self.fail_check("monthly_budget_usd")?;
        self.monthly_budget.lock().unwrap().clone()
    }
    async fn sections(&self) -> Result<Vec<SectionView>, AdminError> {
        self.calls.lock().unwrap().push("sections");
        self.fail_check("sections")?;
        self.sections.lock().unwrap().clone()
    }
    async fn settings_history(&self, _limit: u32) -> Result<Vec<SettingsChangeView>, AdminError> {
        self.calls.lock().unwrap().push("settings_history");
        self.fail_check("settings_history")?;
        self.history.lock().unwrap().clone()
    }
    async fn set_setting(
        &self,
        path: &str,
        raw: &str,
    ) -> Result<AdminReply<SettingsDone>, AdminError> {
        self.calls.lock().unwrap().push("set_setting");
        self.fail_check("set_setting")?;
        self.set_calls
            .lock()
            .unwrap()
            .push((path.to_string(), raw.to_string()));
        Ok(self.set_reply.lock().unwrap().clone())
    }
    async fn unset_setting(&self, path: &str) -> Result<AdminReply<SettingsDone>, AdminError> {
        self.calls.lock().unwrap().push("unset_setting");
        self.unset_calls.lock().unwrap().push(path.to_string());
        Ok(self.unset_reply.lock().unwrap().clone())
    }
    async fn settings_diffs(&self, limit: u32) -> Result<Vec<SettingsChangeDiff>, AdminError> {
        self.calls.lock().unwrap().push("settings_diffs");
        self.fail_check("settings_diffs")?;
        self.diff_calls.lock().unwrap().push(limit);
        self.diffs.lock().unwrap().clone()
    }
    async fn undo_setting(&self, change: &str) -> Result<AdminReply<String>, AdminError> {
        self.calls.lock().unwrap().push("undo_setting");
        self.undo_calls.lock().unwrap().push(change.to_string());
        Ok(self.undo_reply.lock().unwrap().clone())
    }
    async fn undo_needs_stepup(&self, change: &str) -> Result<AdminReply<bool>, AdminError> {
        self.calls.lock().unwrap().push("undo_needs_stepup");
        self.stepup_calls.lock().unwrap().push(change.to_string());
        Ok(self.stepup_reply.lock().unwrap().clone())
    }
    async fn apply_settings(&self) -> Result<AdminReply<String>, AdminError> {
        self.calls.lock().unwrap().push("apply_settings");
        *self.apply_calls.lock().unwrap() += 1;
        Ok(self.apply_reply.lock().unwrap().clone())
    }
    async fn pending_settings_changes(&self) -> Result<usize, AdminError> {
        self.calls.lock().unwrap().push("pending_settings_changes");
        self.fail_check("pending_settings_changes")?;
        self.pending.lock().unwrap().clone()
    }
    async fn providers(&self) -> Result<Vec<ProviderView>, AdminError> {
        self.calls.lock().unwrap().push("providers");
        self.fail_check("providers")?;
        self.providers.lock().unwrap().clone()
    }
    async fn trust_provider(
        &self,
        name: &str,
        confirmed: bool,
    ) -> Result<AdminReply<String>, AdminError> {
        self.calls.lock().unwrap().push("trust_provider");
        self.trust_calls
            .lock()
            .unwrap()
            .push((name.to_string(), confirmed));
        Ok(self.trust_reply.lock().unwrap().clone())
    }
    async fn untrust_provider(&self, name: &str) -> Result<AdminReply<String>, AdminError> {
        self.calls.lock().unwrap().push("untrust_provider");
        self.untrust_calls.lock().unwrap().push(name.to_string());
        Ok(self.untrust_reply.lock().unwrap().clone())
    }
    async fn clients(&self) -> Result<Vec<ClientView>, AdminError> {
        self.calls.lock().unwrap().push("clients");
        self.fail_check("clients")?;
        self.clients.lock().unwrap().clone()
    }
    async fn add_client(
        &self,
        name: &str,
        trusted: bool,
        scopes: &BTreeSet<Scope>,
    ) -> Result<AdminReply<NewClientToken>, AdminError> {
        self.calls.lock().unwrap().push("add_client");
        self.add_calls.lock().unwrap().push((
            name.to_string(),
            trusted,
            scopes.iter().cloned().collect(),
        ));
        Ok(self.add_reply.lock().unwrap().clone())
    }
    async fn revoke_client(&self, name: &str) -> Result<AdminReply<String>, AdminError> {
        self.calls.lock().unwrap().push("revoke_client");
        self.revoke_calls.lock().unwrap().push(name.to_string());
        Ok(self.revoke_reply.lock().unwrap().clone())
    }
    async fn change_client_scopes(
        &self,
        name: &str,
        add: &[Scope],
        remove: &[Scope],
    ) -> Result<AdminReply<BTreeSet<Scope>>, AdminError> {
        self.calls.lock().unwrap().push("change_client_scopes");
        self.scopes_calls
            .lock()
            .unwrap()
            .push((name.to_string(), add.to_vec(), remove.to_vec()));
        Ok(self.scopes_reply.lock().unwrap().clone())
    }
    async fn set_client_trusted(
        &self,
        name: &str,
        trusted: bool,
    ) -> Result<AdminReply<String>, AdminError> {
        self.calls.lock().unwrap().push("set_client_trusted");
        self.trust_client_calls
            .lock()
            .unwrap()
            .push((name.to_string(), trusted));
        Ok(self.trust_client_reply.lock().unwrap().clone())
    }
    async fn plugin_names(&self) -> Result<Vec<String>, AdminError> {
        self.calls.lock().unwrap().push("plugin_names");
        self.fail_check("plugin_names")?;
        self.plugin_names.lock().unwrap().clone()
    }
    async fn secret_names(&self) -> Result<Vec<SecretName>, AdminError> {
        self.calls.lock().unwrap().push("secret_names");
        self.fail_check("secret_names")?;
        self.secret_names.lock().unwrap().clone()
    }
    async fn plugins(&self) -> Result<Vec<PluginView>, AdminError> {
        self.calls.lock().unwrap().push("plugins");
        self.fail_check("plugins")?;
        self.plugins.lock().unwrap().clone()
    }
    async fn plugin_preview(&self, name: &str) -> Result<AdminReply<PluginPreview>, AdminError> {
        self.calls.lock().unwrap().push("plugin_preview");
        self.fail_check("plugin_preview")?;
        self.preview_calls.lock().unwrap().push(name.to_string());
        self.preview.lock().unwrap().clone()
    }
    async fn plugin_approve(
        &self,
        name: &str,
        digest: &str,
    ) -> Result<AdminReply<String>, AdminError> {
        self.calls.lock().unwrap().push("plugin_approve");
        self.approve_calls
            .lock()
            .unwrap()
            .push((name.to_string(), digest.to_string()));
        Ok(self.approve_reply.lock().unwrap().clone())
    }
    async fn plugin_set_enabled(
        &self,
        name: &str,
        enabled: bool,
    ) -> Result<AdminReply<SettingsDone>, AdminError> {
        self.calls.lock().unwrap().push("plugin_set_enabled");
        self.set_enabled_calls
            .lock()
            .unwrap()
            .push((name.to_string(), enabled));
        Ok(self.set_enabled_reply.lock().unwrap().clone())
    }
}
