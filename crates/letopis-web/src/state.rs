//! What the web handlers share.

use std::sync::Arc;

use letopis_core::ports::AdminPort;
use letopis_engine::deps::Deps;
use tokio::sync::Semaphore;

use crate::auth::service::AuthService;
use crate::chat::AppInbound;

/// How many login attempts may run at once: a fifth in flight is refused with
/// 429 until a slot frees.
const MAX_LOGIN_ATTEMPTS: usize = 4;

/// The process's start mark: 16 random bytes as 32 lowercase
/// hex. `None` when the random source fails — no `x-letopis-start` header and no
/// `data-start` on the wait page, and the restart script falls back to the
/// down-and-up rule. Never panics.
fn start_mark() -> Option<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).ok()?;
    Some(hex::encode(bytes))
}

/// What every web handler shares: the engine's dependencies, the login
/// service and the hub's admin port. The page
/// sources, the auth and the admin are fields here.
#[derive(Clone)]
pub struct WebState {
    /// The engine's dependencies: the store ports, the clock and the model ports.
    pub deps: Deps,
    /// The login service: sessions, the throttle, the seed.
    pub auth: Arc<AuthService>,
    /// The hub's read side: status, settings sections, settings history.
    pub admin: Arc<dyn AdminPort>,
    /// The login concurrency bound: at most [`MAX_LOGIN_ATTEMPTS`] logins in
    /// flight; the handler `try_acquire`s it (429 with `Retry-After: 5` when busy).
    logins: Arc<Semaphore>,
    /// The app chat's inbound helper: `None` until the hub wires it with
    /// [`with_chat`](Self::with_chat).
    chat: Option<Arc<AppInbound>>,
    /// The process's start mark: a random 128-bit hex, made once
    /// per process and kept by [`with_chat`](Self::with_chat). `None` when the
    /// random source failed — then no `x-letopis-start` header is sent and the
    /// wait page carries no mark; never a panic.
    start: Option<String>,
}

impl WebState {
    /// State over these dependencies, the login service and the admin port. The
    /// start mark is made here, once per process.
    pub fn new(deps: Deps, auth: Arc<AuthService>, admin: Arc<dyn AdminPort>) -> Self {
        Self {
            deps,
            auth,
            admin,
            logins: Arc::new(Semaphore::new(MAX_LOGIN_ATTEMPTS)),
            chat: None,
            start: start_mark(),
        }
    }

    /// The app chat's inbound helper, for the chat page's routes.
    #[must_use]
    pub fn with_chat(self, chat: Arc<AppInbound>) -> Self {
        Self {
            deps: self.deps,
            auth: self.auth,
            admin: self.admin,
            logins: self.logins,
            chat: Some(chat),
            start: self.start,
        }
    }

    /// The process's start mark: 32 lowercase hex, `None` when the random source
    /// failed. The health probe sends it as `x-letopis-start`; the wait page
    /// carries it as `data-start`.
    #[must_use]
    pub fn start_mark(&self) -> Option<&str> {
        self.start.as_deref()
    }

    /// The app chat's inbound helper, `None` until [`with_chat`](Self::with_chat).
    #[must_use]
    pub fn chat(&self) -> Option<&Arc<AppInbound>> {
        self.chat.as_ref()
    }

    /// The login concurrency semaphore, so tests can exhaust it: the handler
    /// takes one permit per login attempt.
    pub fn logins(&self) -> &Arc<Semaphore> {
        &self.logins
    }
}
