//! What a plugin may ask of the hub: add a capture, notify the user, log a line.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Mutex, PoisonError};

use async_trait::async_trait;
use jiff::{SignedDuration, Timestamp};
use letopis_core::capture::CaptureSource;
use letopis_core::chat::{ChannelRef, Outbound};
use letopis_core::ids::CaptureId;
use letopis_core::item::Sensitivity;
use letopis_engine::api_writes::{check_key, check_text};
use letopis_engine::deps::Deps;
use letopis_engine::home::send_home;
use letopis_engine::intake::{Incoming, Intake};
use letopis_engine::layout::escape;
use letopis_plugin_sdk::HostHandler;
use letopis_plugin_sdk::protocol::{
    CODE_BAD_PARAMS, CODE_FAILURE, CaptureAddParams, CaptureAddResult, LogLevel, LogParams,
    NotifyParams, RpcError,
};
use tracing::{debug, error, info, warn};

/// Notices one plugin may send per window.
pub const NOTICE_CAP: usize = 10;
/// The window the cap counts over.
pub const NOTICE_WINDOW: SignedDuration = SignedDuration::from_hours(1);

/// Serialises the check-then-save of a plugin capture key inside this process. The API has its
/// own lock and its own keys.
static KEY_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Per plugin, when its recent notices were sent. Shared by every start of a plugin, so a
/// restart does not clear the count.
#[derive(Default)]
pub struct Notices {
    sent: Mutex<BTreeMap<String, VecDeque<Timestamp>>>,
}

impl Notices {
    /// Counts one notice from `plugin` at `now`; false (and nothing counted) when the plugin
    /// has already sent [`NOTICE_CAP`] within [`NOTICE_WINDOW`].
    fn allow(&self, plugin: &str, now: Timestamp) -> bool {
        let mut all = self.sent.lock().unwrap_or_else(PoisonError::into_inner);
        let times = all.entry(plugin.to_string()).or_default();
        while times
            .front()
            .is_some_and(|t| now.duration_since(*t) >= NOTICE_WINDOW)
        {
            times.pop_front();
        }
        if times.len() >= NOTICE_CAP {
            return false;
        }
        times.push_back(now);
        true
    }
}

/// Zero-width space: invisible, and it breaks a mention or a link without a backslash
/// (Telegram would show backslashes).
const ZWSP: char = '\u{200B}';

/// `text` with the pieces that make a live mention or link broken up: after `@`, inside
/// `<@`, `<#` and `<:`, and between `]` and `(`.
fn neutralise(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        out.push(c);
        match (c, chars.peek()) {
            ('@', _) => out.push(ZWSP),
            ('<', Some('@' | '#' | ':')) => out.push(ZWSP),
            (']', Some('(')) => out.push(ZWSP),
            _ => {}
        }
    }
    out
}

/// Where a plugin's notices go once they passed the cap.
#[async_trait]
pub trait NoticeSink: Send + Sync {
    /// Delivers `text` from plugin `plugin` to the user.
    ///
    /// # Errors
    ///
    /// A one-line reason the notice could not be delivered.
    async fn deliver(&self, plugin: &str, text: &str) -> Result<(), String>;
}

/// The hub's sink: the user's home channels.
struct HomeNotices {
    deps: Deps,
}

#[async_trait]
impl NoticeSink for HomeNotices {
    async fn deliver(&self, plugin: &str, text: &str) -> Result<(), String> {
        if self.deps.home.is_empty() {
            return Err("no home channel".into());
        }
        let text = format!("**{}:** {}", escape(plugin), escape(&neutralise(text)));
        send_home(&*self.deps.chat, &self.deps.home, |home: &ChannelRef| {
            Outbound::text(home.clone(), text.clone())
        })
        .await
        .map_err(|e| format!("no home channel took the notice: {e}"))?;
        Ok(())
    }
}

/// The hub's answers to one plugin's calls.
pub struct PluginCalls {
    name: String,
    sensitive: bool,
    deps: Deps,
    notices: std::sync::Arc<Notices>,
    sink: std::sync::Arc<dyn NoticeSink>,
}

impl PluginCalls {
    /// The handler for plugin `name`; its captures are `Sensitive` when `sensitive` (the
    /// manifest's `sensitive`).
    pub fn new(name: &str, sensitive: bool, deps: Deps, notices: std::sync::Arc<Notices>) -> Self {
        let sink = std::sync::Arc::new(HomeNotices { deps: deps.clone() });
        Self::with_sink(name, sensitive, deps, notices, sink)
    }

    /// [`PluginCalls::new`] with the notices going to `sink` instead of the home channels
    /// (a command run from the command line prints them).
    pub fn with_sink(
        name: &str,
        sensitive: bool,
        deps: Deps,
        notices: std::sync::Arc<Notices>,
        sink: std::sync::Arc<dyn NoticeSink>,
    ) -> Self {
        Self {
            name: name.to_string(),
            sensitive,
            deps,
            notices,
            sink,
        }
    }
}

fn bad(e: impl std::fmt::Display) -> RpcError {
    RpcError::new(CODE_BAD_PARAMS, e.to_string())
}

fn failure(e: impl std::fmt::Display) -> RpcError {
    RpcError::new(CODE_FAILURE, e.to_string())
}

#[async_trait]
impl HostHandler for PluginCalls {
    async fn capture_add(&self, params: CaptureAddParams) -> Result<CaptureAddResult, RpcError> {
        check_text("text", &params.text).map_err(bad)?;
        check_key(&params.key).map_err(bad)?;
        let kv = format!("plugin:capture:{}:{}", self.name, params.key);
        let _guard = KEY_LOCK.lock().await;
        let known = self.deps.store.kv_get(&kv).await.map_err(failure)?;
        if let Some(id) = known
            .as_ref()
            .and_then(|v| v.get("capture"))
            .and_then(|v| serde_json::from_value::<CaptureId>(v.clone()).ok())
        {
            return Ok(CaptureAddResult {
                capture: id.to_string(),
                duplicate: true,
            });
        }
        let incoming = Incoming {
            source: CaptureSource::Plugin,
            text: params.text,
            uploads: Vec::new(),
            channel: Some(format!("plugin:{}", self.name)),
            sensitivity: if self.sensitive {
                Sensitivity::Sensitive
            } else {
                Sensitivity::Normal
            },
            message: None,
            source_turns: Vec::new(),
        };
        let capture = Intake::new(self.deps.clone())
            .take_at(incoming, params.said_at)
            .await
            .map_err(failure)?;
        self.deps
            .store
            .kv_set(&kv, &serde_json::json!({ "capture": capture.id }))
            .await
            .map_err(failure)?;
        Ok(CaptureAddResult {
            capture: capture.id.to_string(),
            duplicate: false,
        })
    }

    async fn notify(&self, params: NotifyParams) -> Result<(), RpcError> {
        if params.text.trim().is_empty() {
            return Err(bad("text must not be empty"));
        }
        if !self.notices.allow(&self.name, self.deps.clock.now()) {
            return Err(failure("notice limit reached"));
        }
        self.sink
            .deliver(&self.name, &params.text)
            .await
            .map_err(failure)
    }

    async fn log(&self, params: LogParams) {
        let plugin = &self.name;
        match params.level {
            LogLevel::Error => error!(plugin = %plugin, "{}", params.message),
            LogLevel::Warn => warn!(plugin = %plugin, "{}", params.message),
            LogLevel::Info => info!(plugin = %plugin, "{}", params.message),
            LogLevel::Debug => debug!(plugin = %plugin, "{}", params.message),
        }
    }
}
