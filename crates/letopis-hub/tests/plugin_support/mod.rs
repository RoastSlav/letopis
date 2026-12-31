//! Helpers for the plugin host tests: the built echo plugin, a plugin directory holding it,
//! and a supervision over the in-memory store.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions"
)]
#![allow(dead_code, reason = "each test binary uses a part of these helpers")]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use jiff::Timestamp;
use letopis_config::{PluginEntry, Plugins, SecretValues};
use letopis_core::ports::Clock;
use letopis_hub::plugins::{Backoff, PluginRegistry, Supervision, Supervisors, approve_plugin};
use letopis_memory::MemoryStore;
use letopis_plugin_sdk::HostHandler;
use letopis_plugin_sdk::protocol::{
    CaptureAddParams, CaptureAddResult, LogParams, NotifyParams, RpcError,
};
use letopis_testkit::FakeClock;

/// The echo manifest the SDK ships.
const ECHO_MANIFEST: &str = include_str!("../../../letopis-plugin-sdk/echo/plugin.toml");

/// The built `letopis-plugin-echo`, found in the nearest directory above the test executable
/// that holds it (`target/<profile>/`; `CARGO_BIN_EXE_*` does not cross crates).
pub fn echo_bin() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    let found = exe
        .ancestors()
        .skip(1)
        .map(|dir| dir.join("letopis-plugin-echo"))
        .find(|bin| bin.is_file());
    found.unwrap_or_else(|| {
        panic!(
            "run cargo build -p letopis-plugin-sdk --bins (no letopis-plugin-echo above {})",
            exe.display()
        )
    })
}

/// `<root>/echo/` with the echo manifest (as `edit` rewrites its text) and the echo program
/// copied in.
pub fn plant_echo(root: &Path, edit: impl Fn(&str) -> String) {
    let dir = root.join("echo");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("plugin.toml"), edit(ECHO_MANIFEST)).unwrap();
    std::fs::copy(echo_bin(), dir.join("letopis-plugin-echo")).unwrap();
}

/// The `[plugins]` config with `echo` enabled and `config = { a = 1 }`.
pub fn echo_config(root: &Path) -> Plugins {
    let mut config = toml::Table::new();
    config.insert("a".into(), toml::Value::Integer(1));
    Plugins {
        dir: Some(root.to_path_buf()),
        entries: [(
            "echo".to_string(),
            PluginEntry {
                enabled: true,
                config,
            },
        )]
        .into(),
    }
}

/// Stored secrets with `echo_token = "tok-123"`.
pub fn echo_secrets() -> Arc<SecretValues> {
    let mut secrets = SecretValues::new();
    secrets.insert("echo_token".into(), "tok-123".to_string().into());
    // Stored but not declared by the echo manifest: the plugin must never see it.
    secrets.insert(
        "other_secret".into(),
        "other-secret-value".to_string().into(),
    );
    Arc::new(secrets)
}

/// Short restart delays for tests.
pub fn quick_backoff() -> Backoff {
    Backoff {
        initial: Duration::from_millis(20),
        max: Duration::from_millis(80),
        healthy: Duration::from_secs(60),
    }
}

/// A host handler that accepts everything and keeps nothing.
pub struct Quiet;

#[async_trait]
impl HostHandler for Quiet {
    async fn capture_add(&self, _: CaptureAddParams) -> Result<CaptureAddResult, RpcError> {
        Ok(CaptureAddResult {
            capture: "none".into(),
            duplicate: false,
        })
    }
    async fn notify(&self, _: NotifyParams) -> Result<(), RpcError> {
        Ok(())
    }
    async fn log(&self, _: LogParams) {}
}

/// What a running host test holds.
pub struct Rig {
    pub root: tempfile::TempDir,
    pub data: tempfile::TempDir,
    pub store: Arc<MemoryStore>,
    pub registry: Arc<PluginRegistry>,
    pub shared: Arc<Supervision>,
}

/// An approved echo plugin in a temp directory, its registry and a supervision whose handler
/// is `handler`. `secrets` are the stored secrets.
pub async fn rig(secrets: Arc<SecretValues>, handler: Arc<dyn HostHandler>) -> Rig {
    let root = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    plant_echo(root.path(), str::to_string);
    let store = Arc::new(MemoryStore::new());
    let at: Timestamp = "2026-12-19T10:00:00Z".parse().unwrap();
    approve_plugin(&*store, root.path(), "echo", at)
        .await
        .unwrap();
    let registry = Arc::new(
        PluginRegistry::scan(&*store, &echo_config(root.path()))
            .await
            .unwrap(),
    );
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::new());
    let shared = Arc::new(Supervision {
        registry: registry.clone(),
        store: store.clone(),
        secrets,
        data_dir: data.path().to_path_buf(),
        time_zone: "Europe/Sofia".into(),
        clock,
        handler: Arc::new(move |_| handler.clone()),
        backoff: quick_backoff(),
    });
    Rig {
        root,
        data,
        store,
        registry,
        shared,
    }
}

/// Polls `check` every 20 ms for up to 10 s.
pub async fn wait_for<F, Fut>(what: &str, mut check: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    for _ in 0..500 {
        if check().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting for {what}");
}

/// Starts the supervisors of a rig.
pub fn start(rig: &Rig) -> Supervisors {
    Supervisors::start(rig.shared.clone())
}

// ---- Deps over the in-memory store, for the calls plugins make to the hub ----

use std::sync::Mutex;

use letopis_core::capture::FileRef;
use letopis_core::chat::{ChannelRef, InteractionRef, MessageRef, Outbound};
use letopis_core::error::{ChatError, FetchError, FileError, ModelError};
use letopis_core::model::{ModelRequest, ModelResponse, ProviderStatus, TranscribeHint};
use letopis_core::ports::{ChatGateway, FileStore, Models, PageFetcher, Transcriber};
use letopis_core::web_page::Page;
use letopis_engine::deps::Deps;

/// Everything the harness's ports are not used for.
struct Unused;

#[async_trait]
impl FileStore for Unused {
    async fn put(&self, _: &[u8], _: &str, _: Option<&str>) -> Result<FileRef, FileError> {
        Err(FileError::Io("not used".into()))
    }
    async fn get(&self, sha: &str) -> Result<Vec<u8>, FileError> {
        Err(FileError::NotFound(sha.to_string()))
    }
}

#[async_trait]
impl Models for Unused {
    async fn complete(&self, _: ModelRequest) -> Result<ModelResponse, ModelError> {
        Err(ModelError::Call("not used".into()))
    }
    async fn status(&self) -> Vec<ProviderStatus> {
        Vec::new()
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
        Err(ModelError::Call("not used".into()))
    }
}

#[async_trait]
impl PageFetcher for Unused {
    async fn fetch(&self, url: &str) -> Result<Page, FetchError> {
        Err(FetchError::Network {
            message: format!("not used: {url}"),
        })
    }
}

/// A chat gateway that keeps what was sent; sends to a channel in `down` fail.
#[derive(Default)]
pub struct SentChat {
    sent: Mutex<Vec<Outbound>>,
    down: Mutex<Vec<String>>,
}

impl SentChat {
    /// Every message sent so far.
    pub fn sent(&self) -> Vec<Outbound> {
        self.sent.lock().unwrap().clone()
    }

    /// Makes sends to `channel` fail.
    pub fn fail(&self, channel: &str) {
        self.down.lock().unwrap().push(channel.to_string());
    }
}

#[async_trait]
impl ChatGateway for SentChat {
    async fn send(&self, message: Outbound) -> Result<MessageRef, ChatError> {
        if self.down.lock().unwrap().contains(&message.channel.0) {
            return Err(ChatError::Temporary("down".into()));
        }
        let mut sent = self.sent.lock().unwrap();
        sent.push(message.clone());
        Ok(MessageRef {
            channel: message.channel,
            id: format!("m{}", sent.len()),
        })
    }
    async fn edit(&self, _: &MessageRef, _: Outbound) -> Result<(), ChatError> {
        Ok(())
    }
    async fn react(&self, _: &MessageRef, _: &str) -> Result<(), ChatError> {
        Ok(())
    }
    async fn unreact(&self, _: &MessageRef, _: &str) -> Result<(), ChatError> {
        Ok(())
    }
    async fn respond(&self, _: &InteractionRef, _: Outbound) -> Result<(), ChatError> {
        Ok(())
    }
    async fn acknowledge(&self, _: &InteractionRef) -> Result<(), ChatError> {
        Ok(())
    }
}

/// Deps over the memory store, the fake clock and `chat`, with `home` as the home list.
pub fn deps(
    store: Arc<MemoryStore>,
    clock: Arc<FakeClock>,
    chat: Arc<SentChat>,
    home: &[&str],
) -> Deps {
    Deps {
        store,
        files: Arc::new(Unused),
        models: Arc::new(Unused),
        transcriber: Arc::new(Unused),
        fetcher: Arc::new(Unused),
        clock,
        chat,
        embedder: None,
        notifier: None,
        home: home.iter().map(|h| ChannelRef((*h).to_string())).collect(),
        morning_on_first_message: false,
        morning_at: None,
        quiet_hours: None,
        attention: Default::default(),
    }
}
