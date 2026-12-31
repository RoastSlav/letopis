//! The API inside the hub: bind (and its failure), serve over real TCP, stop on shutdown.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for library code (same reason as the testkit's crate-level allow)"
)]

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use letopis_config::Api;
use letopis_core::capture::FileRef;
use letopis_core::error::{FetchError, FileError, ModelError};
use letopis_core::model::TranscribeHint;
use letopis_core::ports::{FileStore, PageFetcher, Transcriber};
use letopis_core::web_page::Page;
use letopis_engine::deps::Deps;
use letopis_hub::NullChat;
use letopis_hub::api;
use letopis_testkit::{FakeClock, MemoryStore, ScriptedModels};

/// Every port the API tests never reach.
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

fn deps() -> Deps {
    deps_over(Arc::new(MemoryStore::new()))
}

fn deps_over(store: Arc<MemoryStore>) -> Deps {
    Deps {
        store,
        files: Arc::new(Unused),
        models: Arc::new(ScriptedModels::new()),
        transcriber: Arc::new(Unused),
        fetcher: Arc::new(Unused),
        clock: Arc::new(FakeClock::new()),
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

fn config(listen: &str) -> Api {
    Api {
        listen: listen.parse().unwrap(),
        recall_floor: 0.55,
        session_idle_minutes: 15,
        allowed_hosts: None,
    }
}

/// The API crate's default recall floor is the config's default.
#[test]
fn recall_floor_defaults_agree() {
    assert_eq!(
        letopis_config::DEFAULT_RECALL_FLOOR,
        letopis_api::DEFAULT_RECALL_FLOOR
    );
}

/// No `[api]` section binds nothing.
#[tokio::test]
async fn no_section_binds_nothing() {
    assert!(api::bind(None).await.unwrap().is_none());
}

/// The bound server answers `GET /v1/health` over real TCP and stops when the
/// shutdown future resolves.
#[tokio::test]
async fn serves_health_and_stops_on_shutdown() {
    letopis_hub::install_tls_provider();
    let listener = api::bind(Some(&config("127.0.0.1:0")))
        .await
        .unwrap()
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(api::run(Some(listener), deps(), 0.55, 15, None, async {
        let _ = stopped.await;
    }));

    let body: serde_json::Value = reqwest::get(format!("http://{addr}/v1/health"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(body["ok"], true);

    stop.send(()).unwrap();
    let result = tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .expect("the server stops after the shutdown future resolves")
        .unwrap();
    assert!(result.is_ok());
}

/// An address already taken is a start-up error naming it.
#[tokio::test]
async fn a_taken_address_is_a_startup_error_naming_it() {
    let first = api::bind(Some(&config("127.0.0.1:0")))
        .await
        .unwrap()
        .unwrap();
    let taken = first.local_addr().unwrap();
    let err = api::bind(Some(&config(&taken.to_string())))
        .await
        .unwrap_err();
    assert!(err.to_string().contains(&taken.to_string()), "{err}");
}

/// `[api] allowed_hosts` reaches the MCP endpoint: the configured name is accepted and the
/// loopback default is not.
#[tokio::test]
async fn allowed_hosts_reach_the_mcp_endpoint() {
    use letopis_core::api_client::{ApiClient, token_hash};
    use letopis_core::ids::ApiClientId;
    use letopis_core::ports::ApiClientRepo;
    letopis_hub::install_tls_provider();
    let store = Arc::new(MemoryStore::new());
    let client = ApiClient {
        id: ApiClientId::new(),
        name: "hermes".into(),
        trusted: true,
        scopes: letopis_core::api_client::default_scopes(),
        created_at: jiff::Timestamp::from_second(1_700_000_000).unwrap(),
        revoked_at: None,
    };
    store
        .add_api_client(&client, &token_hash("tok"))
        .await
        .unwrap();
    let listener = api::bind(Some(&config("127.0.0.1:0")))
        .await
        .unwrap()
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let hosts = Some(vec!["letopis.test".to_string()]);
    let server = tokio::spawn(api::run(
        Some(listener),
        deps_over(store),
        0.55,
        15,
        hosts,
        async {
            let _ = stopped.await;
        },
    ));
    let init = serde_json::json!({
        "jsonrpc": "2.0", "id": 0, "method": "initialize",
        "params": {
            "protocolVersion": "2025-03-26", "capabilities": {},
            "clientInfo": { "name": "t", "version": "1" }
        }
    });
    let post = |host: &'static str| {
        let init = init.clone();
        async move {
            reqwest::Client::new()
                .post(format!("http://{addr}/mcp"))
                .bearer_auth("tok")
                .header("accept", "application/json, text/event-stream")
                .header("host", host)
                .json(&init)
                .send()
                .await
                .unwrap()
                .status()
        }
    };
    assert_eq!(post("letopis.test").await, 200);
    assert_eq!(post("127.0.0.1").await, 403);
    stop.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}
