//! A running API server over an in-memory store, and a small MCP client speaking JSON-RPC
//! over HTTP, for the `/mcp` tests.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use jiff::Timestamp;
use letopis_api::ApiState;
use letopis_core::api_client::{ApiClient, token_hash};
use letopis_core::capture::FileRef;
use letopis_core::chat::{InteractionRef, MessageRef, Outbound};
use letopis_core::error::{ChatError, FetchError, FileError, ModelError};
use letopis_core::ids::ApiClientId;
use letopis_core::model::TranscribeHint;
use letopis_core::ports::{ApiClientRepo, ChatGateway, FileStore, PageFetcher, Transcriber};
use letopis_core::web_page::Page;
use letopis_engine::deps::Deps;
use letopis_testkit::{FakeClock, Hook, HookedStore, MemoryStore, ScriptedModels};
use reqwest::header::HeaderMap;
use serde_json::{Value, json};

struct Unused;

/// An in-memory file store for the harness: the voice tests put audio bytes in,
/// nothing reads them back. Keyed by a positional hash (`{n:064x}`).
#[derive(Default)]
struct MemFiles {
    files: std::sync::Mutex<Vec<(String, Vec<u8>)>>,
}

#[async_trait]
impl FileStore for MemFiles {
    async fn put(
        &self,
        bytes: &[u8],
        mime: &str,
        name: Option<&str>,
    ) -> Result<FileRef, FileError> {
        let mut files = self.files.lock().unwrap();
        let sha = format!("{:064x}", files.len() + 1);
        files.push((sha.clone(), bytes.to_vec()));
        Ok(FileRef {
            sha256: sha,
            mime: mime.to_string(),
            name: name.map(str::to_string),
            bytes: bytes.len() as u64,
            duration_secs: None,
        })
    }
    async fn get(&self, sha256: &str) -> Result<Vec<u8>, FileError> {
        self.files
            .lock()
            .unwrap()
            .iter()
            .find(|(sha, _)| sha == sha256)
            .map(|(_, bytes)| bytes.clone())
            .ok_or_else(|| FileError::NotFound(sha256.to_string()))
    }
}

/// A file store whose first `put` waits until the test opens the gate, then stores
/// like [`MemFiles`]: for the disconnect tests, where the write must finish even
/// when the caller hangs up mid-write.
pub struct GatedFiles {
    started: tokio::sync::mpsc::Sender<()>,
    opened: tokio::sync::Mutex<tokio::sync::mpsc::Receiver<()>>,
    files: std::sync::Mutex<Vec<(String, Vec<u8>)>>,
}

impl GatedFiles {
    /// The store, a receiver that fires once `put` has started, and the sender that
    /// opens the gate.
    pub fn gated() -> (
        Arc<Self>,
        tokio::sync::mpsc::Receiver<()>,
        tokio::sync::mpsc::Sender<()>,
    ) {
        let (started_tx, started_rx) = tokio::sync::mpsc::channel(1);
        let (open_tx, open_rx) = tokio::sync::mpsc::channel(1);
        (
            Arc::new(Self {
                started: started_tx,
                opened: tokio::sync::Mutex::new(open_rx),
                files: std::sync::Mutex::new(Vec::new()),
            }),
            started_rx,
            open_tx,
        )
    }
}

#[async_trait]
impl FileStore for GatedFiles {
    async fn put(
        &self,
        bytes: &[u8],
        mime: &str,
        name: Option<&str>,
    ) -> Result<FileRef, FileError> {
        let _ = self.started.send(()).await;
        let _ = self.opened.lock().await.recv().await;
        let mut files = self.files.lock().unwrap();
        let sha = format!("{:064x}", files.len() + 1);
        files.push((sha.clone(), bytes.to_vec()));
        Ok(FileRef {
            sha256: sha,
            mime: mime.to_string(),
            name: name.map(str::to_string),
            bytes: bytes.len() as u64,
            duration_secs: None,
        })
    }
    async fn get(&self, sha256: &str) -> Result<Vec<u8>, FileError> {
        self.files
            .lock()
            .unwrap()
            .iter()
            .find(|(sha, _)| sha == sha256)
            .map(|(_, bytes)| bytes.clone())
            .ok_or_else(|| FileError::NotFound(sha256.to_string()))
    }
}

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

/// A store whose `save_capture_queued` waits until the test opens the gate, everything else
/// delegating over the inner [`MemoryStore`]: the disconnect tests, where the write must
/// finish even when the caller hangs up mid-write. Returns the store, a receiver that
/// fires once `save_capture_queued` has started, and the sender that opens the gate.
pub fn gated_store(
    store: Arc<MemoryStore>,
) -> (
    Arc<HookedStore>,
    tokio::sync::mpsc::Receiver<()>,
    tokio::sync::oneshot::Sender<()>,
) {
    let (started_tx, started_rx) = tokio::sync::mpsc::channel(1);
    let (open_tx, open_rx) = tokio::sync::oneshot::channel::<()>();
    let pending = Arc::new(std::sync::Mutex::new(Some(open_rx)));
    let hooked = Arc::new(HookedStore::new(store, move |name| {
        if name == "save_capture_queued"
            && let Some(receiver) = pending.lock().unwrap().take()
        {
            let _ = started_tx.try_send(());
            return Hook::Run(Box::pin(async move {
                let _ = receiver.await;
            }));
        }
        Hook::Pass
    }));
    (hooked, started_rx, open_tx)
}

/// A server on a real socket: clients `hermes` (trusted, `tok-hermes`) and `scout`
/// (untrusted, `tok-scout`) over a memory store.
pub struct Server {
    pub addr: SocketAddr,
    pub store: Arc<MemoryStore>,
    pub deps: Deps,
    pub models: Arc<ScriptedModels>,
    pub hermes: ApiClientId,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    pub handle: Option<tokio::task::JoinHandle<()>>,
}

impl Server {
    /// Starts a server; `hosts` is the `[api] allowed_hosts` setting.
    pub async fn start(hosts: Option<Vec<String>>) -> Self {
        Self::start_with(hosts, None).await
    }

    /// [`Self::start`] with plugin tools behind the API.
    pub async fn start_with(
        hosts: Option<Vec<String>>,
        plugin_tools: Option<Arc<dyn letopis_core::ports::PluginTools>>,
    ) -> Self {
        letopis_llm::ring_provider();
        let store = Arc::new(MemoryStore::new());
        let at = Timestamp::from_second(1_700_000_000).unwrap();
        let mut hermes = None;
        for (name, token, trusted) in [
            ("hermes", "tok-hermes", true),
            ("scout", "tok-scout", false),
        ] {
            let client = ApiClient {
                id: ApiClientId::new(),
                name: name.to_string(),
                trusted,
                scopes: letopis_core::api_client::default_scopes(),
                created_at: at,
                revoked_at: None,
            };
            store
                .add_api_client(&client, &token_hash(token))
                .await
                .unwrap();
            if name == "hermes" {
                hermes = Some(client.id);
            }
        }
        let models = Arc::new(ScriptedModels::new());
        let deps = Deps {
            store: store.clone(),
            files: Arc::new(MemFiles::default()),
            models: models.clone(),
            transcriber: Arc::new(Unused),
            fetcher: Arc::new(Unused),
            clock: Arc::new(FakeClock::at(at)),
            chat: Arc::new(Unused),
            embedder: None,
            notifier: None,
            home: Vec::new(),
            morning_on_first_message: false,
            morning_at: None,
            quiet_hours: None,
            attention: Default::default(),
        };
        // The bind carries a bound: a wait that never ends once hung the whole
        // test binary.
        let listener = tokio::time::timeout(
            Duration::from_secs(30),
            tokio::net::TcpListener::bind("127.0.0.1:0"),
        )
        .await
        .expect("the listener binds within 30 s")
        .unwrap();
        let addr = listener.local_addr().unwrap();
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let mut state = ApiState::new(deps.clone()).with_allowed_hosts(hosts);
        if let Some(tools) = plugin_tools {
            state = state.with_plugin_tools(tools);
        }
        let handle = tokio::spawn(async move {
            letopis_api::serve(listener, state, async {
                let _ = stopped.await;
            })
            .await
            .unwrap();
        });
        Self {
            addr,
            store,
            deps,
            models,
            hermes: hermes.unwrap(),
            stop: Some(stop),
            handle: Some(handle),
        }
    }

    /// Adds a live client with these scopes (`read`, `write`, ...), untrusted; returns its id.
    pub async fn with_client(&self, name: &str, token: &str, scopes: &[&str]) -> ApiClientId {
        let client = ApiClient {
            id: ApiClientId::new(),
            name: name.to_string(),
            trusted: false,
            scopes: scopes.iter().map(|s| s.parse().unwrap()).collect(),
            created_at: at(),
            revoked_at: None,
        };
        self.store
            .add_api_client(&client, &token_hash(token))
            .await
            .unwrap();
        client.id
    }

    /// Asks the server to shut down.
    pub fn shut_down(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
    }

    /// A client with this token that has not initialized yet.
    pub fn client(&self, token: &str) -> Mcp {
        Mcp {
            http: reqwest::Client::new(),
            url: format!("http://{}/mcp", self.addr),
            token: token.to_string(),
            session: None,
            next_id: 1,
        }
    }

    /// An initialized client with this token.
    pub async fn ready(&self, token: &str) -> Mcp {
        let mut mcp = self.client(token);
        mcp.initialize().await;
        mcp
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.shut_down();
    }
}

/// A minimal MCP client: JSON-RPC over `POST /mcp`, answers read as JSON or as SSE `data:`.
pub struct Mcp {
    http: reqwest::Client,
    pub url: String,
    token: String,
    pub session: Option<String>,
    next_id: u64,
}

/// The JSON-RPC message with this id in a response body (plain JSON or an event stream).
fn message_with_id(body: &str, id: u64) -> Value {
    let trimmed = body.trim();
    if trimmed.starts_with('{') {
        return serde_json::from_str(trimmed).unwrap();
    }
    body.lines()
        .filter_map(|line| line.strip_prefix("data:"))
        .filter(|data| !data.trim().is_empty())
        .filter_map(|data| serde_json::from_str::<Value>(data.trim()).ok())
        .find(|message| message["id"] == id)
        .unwrap_or_else(|| panic!("no answer with id {id} in {body:?}"))
}

impl Mcp {
    /// A POST with the bearer token and the MCP headers; returns status, headers and body.
    pub async fn post_raw(&self, body: &Value) -> (reqwest::StatusCode, HeaderMap, String) {
        let mut request = self
            .http
            .post(&self.url)
            .header("accept", "application/json, text/event-stream")
            .header("content-type", "application/json")
            .json(body);
        if !self.token.is_empty() {
            request = request.bearer_auth(&self.token);
        }
        if let Some(session) = &self.session {
            request = request.header("mcp-session-id", session);
        }
        let response = tokio::time::timeout(Duration::from_secs(10), request.send())
            .await
            .expect("the server answers")
            .unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let text = tokio::time::timeout(Duration::from_secs(10), response.text())
            .await
            .expect("the answer ends")
            .unwrap();
        (status, headers, text)
    }

    /// The `initialize` request body.
    pub fn initialize_body() -> Value {
        json!({
            "jsonrpc": "2.0", "id": 0, "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": "test", "version": "1" }
            }
        })
    }

    /// Initializes the session: `initialize`, then `notifications/initialized`.
    pub async fn initialize(&mut self) -> Value {
        let (status, headers, body) = self.post_raw(&Self::initialize_body()).await;
        assert_eq!(status, 200, "{body}");
        self.session = headers
            .get("mcp-session-id")
            .map(|v| v.to_str().unwrap().to_string());
        let result = message_with_id(&body, 0);
        let (status, ..) = self
            .post_raw(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))
            .await;
        assert_eq!(status, 202);
        result
    }

    /// One request; returns the whole JSON-RPC answer.
    pub async fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let (status, _, body) = self
            .post_raw(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }))
            .await;
        assert_eq!(status, 200, "{body}");
        message_with_id(&body, id)
    }

    /// Calls a tool; returns whether it was a tool error and its text.
    pub async fn tool(&mut self, name: &str, arguments: Value) -> (bool, String) {
        let answer = self
            .request(
                "tools/call",
                json!({ "name": name, "arguments": arguments }),
            )
            .await;
        let result = &answer["result"];
        assert!(result.is_object(), "{answer}");
        let text = result["content"][0]["text"]
            .as_str()
            .unwrap_or("")
            .to_string();
        (result["isError"] == true, text)
    }
}

/// The clock the server runs on: 22:13 UTC on 14 November 2023, so 15 November in Sofia.
pub fn at() -> Timestamp {
    Timestamp::from_second(1_700_000_000).unwrap()
}

/// Files one item and returns its id.
pub async fn seed(
    store: &MemoryStore,
    draft: letopis_core::change::ItemDraft,
) -> letopis_core::ids::ItemId {
    use letopis_core::change::{ChangeOp, ChangeSet, RunKind};
    use letopis_core::ports::KnowledgeWrite;
    let mut set = ChangeSet::new(RunKind::User, None);
    set.ops.push(ChangeOp::Create {
        draft,
        reason: "test".into(),
    });
    store.apply(set, at()).await.unwrap().created(0).unwrap()
}

/// A note with this title and sensitivity.
pub async fn seed_note(
    store: &MemoryStore,
    title: &str,
    sensitivity: letopis_core::item::Sensitivity,
) -> letopis_core::ids::ItemId {
    let mut draft = letopis_core::change::ItemDraft::new(letopis_core::item::ItemKind::Note, title);
    draft.sensitivity = sensitivity;
    seed(store, draft).await
}

/// One section of a test page: its name and its blocks (text and the items each cites).
pub type TestSection<'a> = (&'a str, Vec<(String, Vec<letopis_core::ids::ItemId>)>);

/// Creates a page on `scope` and fills it with `sections`, through the page ops the dream uses.
pub async fn make_page(
    store: &MemoryStore,
    question: &str,
    scope: letopis_core::pages::PageScope,
    sensitivity: letopis_core::item::Sensitivity,
    sections: Vec<TestSection<'_>>,
) -> letopis_core::ids::PageId {
    use letopis_core::change::{ChangeOp, ChangeSet, RunKind};
    use letopis_core::pages::{PageBlock, PageSection};
    use letopis_core::ports::{KnowledgeWrite, PageRead};
    let mut set = ChangeSet::new(RunKind::Page, None);
    set.ops.push(ChangeOp::CreatePage {
        question: question.into(),
        scope: scope.clone(),
        built_in: None,
        sensitivity,
        reason: "test".into(),
    });
    store.apply(set, at()).await.unwrap();
    let page = store.page_by_scope(&scope).await.unwrap().unwrap();
    let sections: Vec<PageSection> = sections
        .into_iter()
        .map(|(name, blocks)| PageSection {
            name: name.into(),
            blocks: blocks
                .into_iter()
                .map(|(text, based_on)| PageBlock::new(text, based_on))
                .collect(),
        })
        .collect();
    let mut fill = ChangeSet::new(RunKind::Page, None);
    fill.ops.push(ChangeOp::UpdatePage {
        id: page.id,
        question: None,
        sections,
        sensitivity,
        archived: false,
        refreshed_at: Some(at()),
        reason: "test".into(),
    });
    store.apply(fill, at()).await.unwrap();
    page.id
}

/// The call-log rows of this endpoint for the client, newest first.
pub async fn calls_to(
    store: &MemoryStore,
    client: ApiClientId,
    endpoint: &str,
) -> Vec<letopis_core::api_client::ApiCall> {
    use letopis_core::ports::ApiClientRepo;
    store
        .api_calls(client, 100)
        .await
        .unwrap()
        .into_iter()
        .filter(|call| call.endpoint == endpoint)
        .collect()
}
