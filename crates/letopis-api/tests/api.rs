//! The API router over an in-memory store: auth, the call log, health, 404, the body limit.

// Test code fails loudly on broken preconditions (same reason as the testkit's allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use std::sync::Arc;

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use jiff::Timestamp;
use letopis_api::{ApiState, router};
use letopis_core::api_client::{ApiClient, token_hash};
use letopis_core::capture::FileRef;
use letopis_core::chat::{InteractionRef, MessageRef, Outbound};
use letopis_core::error::{ChatError, FetchError, FileError, ModelError};
use letopis_core::ids::ApiClientId;
use letopis_core::model::TranscribeHint;
use letopis_core::ports::{
    ApiClientRepo, ChatGateway, Embedder, FileStore, PageFetcher, Search, Transcriber,
};
use letopis_core::web_page::Page;
use letopis_engine::deps::Deps;
use letopis_testkit::{FakeClock, MemoryStore, ScriptedModels};
use serde_json::Value;
use tower::ServiceExt;

/// A file store that is never used.
struct NoFiles;
#[async_trait]
impl FileStore for NoFiles {
    async fn put(&self, _: &[u8], _: &str, _: Option<&str>) -> Result<FileRef, FileError> {
        Err(FileError::Io("unused".into()))
    }
    async fn get(&self, _: &str) -> Result<Vec<u8>, FileError> {
        Err(FileError::Io("unused".into()))
    }
}

/// A transcriber that is never used.
struct NoSpeech;
#[async_trait]
impl Transcriber for NoSpeech {
    async fn transcribe(
        &self,
        _: &[u8],
        _: &str,
        _: &TranscribeHint,
    ) -> Result<String, ModelError> {
        Err(ModelError::Call("unused".into()))
    }
}

/// A fetcher that is never used.
struct NoFetch;
#[async_trait]
impl PageFetcher for NoFetch {
    async fn fetch(&self, _: &str) -> Result<Page, FetchError> {
        Err(FetchError::Network {
            message: "unused".into(),
        })
    }
}

/// A chat that refuses everything.
struct NoChat;
#[async_trait]
impl ChatGateway for NoChat {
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

/// A router over a fresh store holding clients `hermes` (trusted, token `tok-hermes`) and
/// `old` (token `tok-old`, revoked).
async fn setup() -> (Router, Arc<MemoryStore>, ApiClientId) {
    setup_with(None).await
}

/// [`setup`] with an embedder configured.
async fn setup_with(
    embedder: Option<Arc<dyn Embedder>>,
) -> (Router, Arc<MemoryStore>, ApiClientId) {
    let (app, store, id, _) = setup_full(embedder, Arc::new(ScriptedModels::new())).await;
    (app, store, id)
}

/// [`setup_with`] over these scripted models, also returning the engine's dependencies so a
/// test can run the filing itself.
async fn setup_full(
    embedder: Option<Arc<dyn Embedder>>,
    models: Arc<ScriptedModels>,
) -> (Router, Arc<MemoryStore>, ApiClientId, Deps) {
    let store = Arc::new(MemoryStore::new());
    let at = Timestamp::from_second(1_700_000_000).unwrap();
    let mut hermes_id = None;
    for (name, token, trusted) in [
        ("hermes", "tok-hermes", true),
        ("old", "tok-old", false),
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
            hermes_id = Some(client.id);
        }
    }
    store.revoke_api_client("old", at).await.unwrap();
    let deps = Deps {
        store: store.clone(),
        files: Arc::new(NoFiles),
        models,
        transcriber: Arc::new(NoSpeech),
        fetcher: Arc::new(NoFetch),
        clock: Arc::new(FakeClock::at(at)),
        chat: Arc::new(NoChat),
        embedder,
        notifier: None,
        home: Vec::new(),
        morning_on_first_message: false,
        morning_at: None,
        quiet_hours: None,
        attention: Default::default(),
    };
    (
        router(ApiState::new(deps.clone())),
        store,
        hermes_id.unwrap(),
        deps,
    )
}

/// Sends a GET (with an optional bearer token) and returns status and JSON body.
async fn get(app: &Router, path: &str, token: Option<&str>) -> (StatusCode, Value) {
    let mut request = Request::builder().uri(path);
    if let Some(token) = token {
        request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    send(app, request.body(Body::empty()).unwrap()).await
}

async fn send(app: &Router, request: Request<Body>) -> (StatusCode, Value) {
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// An embedder that points every text along the first axis.
struct AxisEmbedder;
#[async_trait]
impl Embedder for AxisEmbedder {
    fn model(&self) -> &str {
        "axis"
    }
    async fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, ModelError> {
        Ok(vec![vec![1.0, 0.0]; texts.len()])
    }
}

/// A GET with the hermes (trusted) token.
async fn get_hermes(app: &Router, path: &str) -> (StatusCode, Value) {
    get(app, path, Some("tok-hermes")).await
}

/// Sends a JSON POST with the hermes token.
async fn post(app: &Router, path: &str, body: &Value) -> (StatusCode, Value) {
    let request = Request::builder()
        .method("POST")
        .uri(path)
        .header(header::AUTHORIZATION, "Bearer tok-hermes")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    send(app, request).await
}

/// 1. Health answers without a token.
#[tokio::test]
async fn health_needs_no_token() {
    let (app, _, _) = setup().await;
    let (status, body) = get(&app, "/v1/health", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["ok"], true);
}

/// 2. Whoami without a token, with a wrong one and with a revoked client's: the same 401.
#[tokio::test]
async fn whoami_refuses_missing_wrong_and_revoked_tokens() {
    let (app, store, id) = setup().await;
    for token in [None, Some("nope"), Some("tok-old")] {
        let (status, body) = get(&app, "/v1/whoami", token).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{token:?}");
        assert_eq!(body["error"], "unauthorized");
    }
    assert!(store.api_calls(id, 10).await.unwrap().is_empty());
}

/// 3. The right token gets the client's name and trust, and the call is logged.
#[tokio::test]
async fn whoami_answers_and_logs_the_call() {
    let (app, store, id) = setup().await;
    let (status, body) = get(&app, "/v1/whoami", Some("tok-hermes")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["name"], "hermes");
    assert_eq!(body["trusted"], true);
    let calls = store.api_calls(id, 10).await.unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].endpoint, "/v1/whoami");
    assert_eq!(calls[0].status, 200);
    assert_eq!(calls[0].results, 0);
}

/// 4. An unknown route is a JSON 404 for an authenticated caller, and is logged too.
#[tokio::test]
async fn unknown_route_is_a_json_404() {
    let (app, store, id) = setup().await;
    let (status, body) = get(&app, "/v1/nothing", Some("tok-hermes")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], "not found");
    assert_eq!(store.api_calls(id, 10).await.unwrap()[0].status, 404);
}

/// 5. A body over 256 KiB is refused with 413, on any route.
#[tokio::test]
async fn an_oversized_body_is_refused() {
    let (app, _, _) = setup().await;
    for path in ["/v1/health", "/v1/whoami"] {
        let request = Request::builder()
            .method("POST")
            .uri(path)
            .header(header::AUTHORIZATION, "Bearer tok-hermes")
            .body(Body::from(vec![b'x'; 300 * 1024]))
            .unwrap();
        let (status, body) = send(&app, request).await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{path}");
        assert_eq!(body["error"], "request body too large");
    }
}

/// 6. A wrong method on a known route is a JSON 405, like every other error.
#[tokio::test]
async fn a_wrong_method_is_a_json_405() {
    let (app, _, _) = setup().await;
    let (status, body) = post(&app, "/v1/whoami", &serde_json::json!({})).await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(body["error"], "method not allowed");
    let (status, body) = get(&app, "/v1/recall", Some("tok-hermes")).await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(body["error"], "method not allowed");
    let request = Request::builder()
        .method("POST")
        .uri("/v1/health")
        .body(Body::empty())
        .unwrap();
    let (status, body) = send(&app, request).await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(body["error"], "method not allowed");
}

/// A body that fails to read for a reason other than its size.
struct BrokenBody;
impl http_body::Body for BrokenBody {
    type Data = axum::body::Bytes;
    type Error = std::io::Error;
    fn poll_frame(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<http_body::Frame<Self::Data>, Self::Error>>> {
        std::task::Poll::Ready(Some(Err(std::io::Error::other("connection reset"))))
    }
}

/// 7. A body that cannot be read (not too large) is a 400, not a 413.
#[tokio::test]
async fn an_unreadable_body_is_a_400_not_a_413() {
    let (app, _, _) = setup().await;
    let request = Request::builder()
        .method("POST")
        .uri("/v1/recall")
        .header(header::AUTHORIZATION, "Bearer tok-hermes")
        .body(Body::new(BrokenBody))
        .unwrap();
    let (status, body) = send(&app, request).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "could not read the request body");
}

/// 8. `/v1/recall` answers the context block and the items in it, and the call log row
///    carries the item count.
#[tokio::test]
async fn recall_answers_and_logs_the_item_count() {
    let (app, store, id) = setup_with(Some(Arc::new(AxisEmbedder))).await;
    let item = seed_note(&store, "Bedroom lamp", &[0.9, 0.436]).await;
    seed_note(&store, "Faint", &[0.3, 0.954]).await;
    let (status, body) = post(&app, "/v1/recall", &serde_json::json!({ "query": "lamp" })).await;
    assert_eq!(status, StatusCode::OK);
    let items = body["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["id"], item.to_string());
    assert!(items[0]["similarity"].as_f64().unwrap() > 0.85);
    let context = body["context"].as_str().unwrap();
    assert!(context.starts_with("<letopis-context>\n"));
    assert!(context.contains("- note \"Bedroom lamp\""));
    let calls = store.api_calls(id, 10).await.unwrap();
    assert_eq!(calls[0].endpoint, "/v1/recall");
    assert_eq!(calls[0].results, 1);
    // A malformed body is a JSON 400.
    let (status, body) = post(&app, "/v1/recall", &serde_json::json!({ "nope": 1 })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .starts_with("bad request body")
    );
}

/// Files a note straight into the store with a vector.
async fn seed_note(store: &MemoryStore, title: &str, vector: &[f32]) -> letopis_core::ids::ItemId {
    use letopis_core::change::{ChangeOp, ChangeSet, ItemDraft, RunKind};
    use letopis_core::item::ItemKind;
    use letopis_core::ports::KnowledgeWrite;
    let mut set = ChangeSet::new(RunKind::User, None);
    set.ops.push(ChangeOp::Create {
        draft: ItemDraft::new(ItemKind::Note, title),
        reason: "test".into(),
    });
    let at = Timestamp::from_second(1_700_000_000).unwrap();
    let id = store.apply(set, at).await.unwrap().created(0).unwrap();
    store
        .set_embedding(id, "axis", &format!("{title}\n"), vector)
        .await
        .unwrap();
    id
}

/// Files a note with this sensitivity and returns its id.
async fn seed_titled(
    store: &MemoryStore,
    title: &str,
    sensitivity: letopis_core::item::Sensitivity,
) -> letopis_core::ids::ItemId {
    use letopis_core::change::{ChangeOp, ChangeSet, ItemDraft, RunKind};
    use letopis_core::item::ItemKind;
    use letopis_core::ports::KnowledgeWrite;
    let mut draft = ItemDraft::new(ItemKind::Note, title);
    draft.sensitivity = sensitivity;
    let mut set = ChangeSet::new(RunKind::User, None);
    set.ops.push(ChangeOp::Create {
        draft,
        reason: "test".into(),
    });
    let at = Timestamp::from_second(1_700_000_000).unwrap();
    store.apply(set, at).await.unwrap().created(0).unwrap()
}

/// 9. Search finds items by words without any embedder, and validates `q`.
#[tokio::test]
async fn search_finds_by_words_without_an_embedder() {
    use letopis_core::item::Sensitivity::Normal;
    let (app, store, id) = setup().await;
    let lamp = seed_titled(&store, "Bedroom lamp", Normal).await;
    seed_titled(&store, "Car insurance", Normal).await;
    let (status, body) = get_hermes(&app, "/v1/search?q=lamp").await;
    assert_eq!(status, StatusCode::OK);
    let items = body["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["id"], lamp.to_string());
    assert_eq!(items[0]["kind"], "note");
    assert_eq!(items[0]["title"], "Bedroom lamp");
    assert!(
        items[0]["line"]
            .as_str()
            .unwrap()
            .starts_with("note \"Bedroom lamp\"")
    );
    assert_eq!(store.api_calls(id, 10).await.unwrap()[0].results, 1);
    for bad in [
        "/v1/search",
        "/v1/search?q=",
        &format!("/v1/search?q={}", "a".repeat(501)),
    ] {
        let (status, _) = get_hermes(&app, bad).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
    }
}

/// 10. An untrusted client never gets a `Sensitive` item from search or by id (the same
///     404 as a missing item); a trusted one does. A removed item is a 404 too, and a bad
///     id is a 400.
#[tokio::test]
async fn untrusted_clients_never_see_sensitive_items() {
    use letopis_core::change::{ChangeOp, ChangeSet, RunKind};
    use letopis_core::item::Sensitivity::{Normal, Sensitive};
    use letopis_core::ports::KnowledgeWrite;
    let (app, store, _) = setup().await;
    let secret = seed_titled(&store, "Secret diagnosis", Sensitive).await;
    let plain = seed_titled(&store, "Plain diagnosis", Normal).await;
    let removed = seed_titled(&store, "Old diagnosis", Normal).await;
    let mut set = ChangeSet::new(RunKind::Tidy, None);
    set.ops.push(ChangeOp::Remove {
        id: removed,
        reason: "x".into(),
    });
    store
        .apply(set, Timestamp::from_second(1_700_000_100).unwrap())
        .await
        .unwrap();

    let (_, trusted) = get_hermes(&app, "/v1/search?q=diagnosis").await;
    assert_eq!(trusted["items"].as_array().unwrap().len(), 2);
    let (_, untrusted) = get(&app, "/v1/search?q=diagnosis", Some("tok-scout")).await;
    let ids: Vec<_> = untrusted["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["id"].clone())
        .collect();
    assert_eq!(ids, vec![serde_json::json!(plain.to_string())]);

    let (status, body) = get_hermes(&app, &format!("/v1/items/{secret}")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["title"], "Secret diagnosis");
    assert_eq!(body["status"], "open");
    assert!(body["project"].is_null());
    assert!(
        body["line"]
            .as_str()
            .unwrap()
            .starts_with("note \"Secret diagnosis\"")
    );
    let (status, hidden) = get(&app, &format!("/v1/items/{secret}"), Some("tok-scout")).await;
    let (missing_status, missing) = get(
        &app,
        &format!("/v1/items/{}", letopis_core::ids::ItemId::new()),
        Some("tok-scout"),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!((status, &hidden), (missing_status, &missing));
    assert_eq!(hidden["error"], "not found");
    let (status, _) = get_hermes(&app, &format!("/v1/items/{removed}")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = get_hermes(&app, "/v1/items/not-a-uuid").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

/// 11. A `Sensitive` project's title never reaches an untrusted client through a `Normal`
///     item in it: not in search lines, recall lines or the item JSON. A trusted client
///     sees it.
#[tokio::test]
async fn sensitive_project_titles_stay_hidden_from_untrusted_clients() {
    use letopis_core::change::ItemRef;
    use letopis_core::change::{ChangeOp, ChangeSet, ItemDraft, RunKind};
    use letopis_core::item::{ItemKind, Sensitivity};
    use letopis_core::ports::KnowledgeWrite;
    let (app, store, _) = setup_with(Some(Arc::new(AxisEmbedder))).await;
    let at = Timestamp::from_second(1_700_000_000).unwrap();
    let mut pdraft = ItemDraft::new(ItemKind::Project, "Hidden clinic");
    pdraft.sensitivity = Sensitivity::Sensitive;
    let mut set = ChangeSet::new(RunKind::User, None);
    set.ops.push(ChangeOp::Create {
        draft: pdraft,
        reason: "t".into(),
    });
    let project = store.apply(set, at).await.unwrap().created(0).unwrap();
    let mut cdraft = ItemDraft::new(ItemKind::Note, "Checkup notes");
    cdraft.project = Some(ItemRef::Existing(project));
    let mut set = ChangeSet::new(RunKind::User, None);
    set.ops.push(ChangeOp::Create {
        draft: cdraft,
        reason: "t".into(),
    });
    let child = store.apply(set, at).await.unwrap().created(0).unwrap();
    store
        .set_embedding(child, "axis", "Checkup notes\n", &[1.0, 0.0])
        .await
        .unwrap();

    let scout = |path: &'static str, body: Option<Value>| {
        let app = app.clone();
        async move {
            let mut request = Request::builder()
                .uri(path)
                .header(header::AUTHORIZATION, "Bearer tok-scout");
            let body = match body {
                Some(b) => {
                    request = request
                        .method("POST")
                        .header(header::CONTENT_TYPE, "application/json");
                    Body::from(b.to_string())
                }
                None => Body::empty(),
            };
            send(&app, request.body(body).unwrap()).await.1
        }
    };
    let search = scout("/v1/search?q=checkup", None).await.to_string();
    let recall = scout("/v1/recall", Some(serde_json::json!({ "query": "x" })))
        .await
        .to_string();
    let item_path: &'static str = Box::leak(format!("/v1/items/{child}").into_boxed_str());
    let item = scout(item_path, None).await;
    for text in [&search, &recall, &item.to_string()] {
        assert!(text.contains("Checkup notes"), "{text}");
        assert!(!text.contains("Hidden clinic"), "{text}");
    }
    assert!(item["project"].is_null());

    let (_, body) = get_hermes(&app, &format!("/v1/items/{child}")).await;
    assert_eq!(body["project"]["title"], "Hidden clinic");
    assert!(
        body["line"]
            .as_str()
            .unwrap()
            .contains("project: Hidden clinic")
    );
    let (_, body) = post(&app, "/v1/recall", &serde_json::json!({ "query": "x" })).await;
    assert!(
        body["context"]
            .as_str()
            .unwrap()
            .contains("project: Hidden clinic")
    );
}

/// A section for [`make_page`]: its name, and its blocks as text plus the items cited.
type TestSection<'a> = (&'a str, Vec<(String, Vec<letopis_core::ids::ItemId>)>);

/// Creates a page on `scope` and fills it with `sections` (name, blocks of text and the
/// items each cites), through the same page ops the dream uses.
async fn make_page(
    store: &MemoryStore,
    question: &str,
    scope: letopis_core::pages::PageScope,
    sensitivity: letopis_core::item::Sensitivity,
    sections: Vec<TestSection<'_>>,
    archived: bool,
) -> letopis_core::ids::PageId {
    use letopis_core::change::{ChangeOp, ChangeSet, RunKind};
    use letopis_core::pages::{PageBlock, PageSection};
    use letopis_core::ports::{KnowledgeWrite, PageRead};
    let at = Timestamp::from_second(1_700_000_000).unwrap();
    let mut set = ChangeSet::new(RunKind::Page, None);
    set.ops.push(ChangeOp::CreatePage {
        question: question.into(),
        scope: scope.clone(),
        built_in: None,
        sensitivity,
        reason: "test".into(),
    });
    store.apply(set, at).await.unwrap();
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
        archived,
        refreshed_at: Some(at),
        reason: "test".into(),
    });
    store.apply(fill, at).await.unwrap();
    page.id
}

/// 12. The page list leaves out archived pages; an untrusted client does not see a
///     `Sensitive` page (list and 404) and a trusted one does; `inferred` is true only
///     when every cited item is Inferred; no me page is a 404 on `/v1/pages/me`; the text
///     is the uncut rendering.
#[tokio::test]
async fn pages_list_and_read_with_trust_and_inferred() {
    use letopis_core::change::{ChangeOp, ChangeSet, ItemDraft, RunKind};
    use letopis_core::item::Sensitivity::{Normal, Sensitive};
    use letopis_core::item::{ItemKind, Provenance};
    use letopis_core::pages::PageScope;
    use letopis_core::ports::KnowledgeWrite;
    let (app, store, id) = setup().await;
    let (status, body) = get_hermes(&app, "/v1/pages/me").await;
    assert_eq!(
        (status, body["error"].as_str()),
        (StatusCode::NOT_FOUND, Some("not found"))
    );

    let at = Timestamp::from_second(1_700_000_000).unwrap();
    let mut ids = Vec::new();
    for provenance in [
        Provenance::Inferred,
        Provenance::Inferred,
        Provenance::Stated,
    ] {
        let mut draft = ItemDraft::new(ItemKind::Note, "n");
        draft.provenance = provenance;
        let mut set = ChangeSet::new(RunKind::User, None);
        set.ops.push(ChangeOp::Create {
            draft,
            reason: "t".into(),
        });
        ids.push(store.apply(set, at).await.unwrap().created(0).unwrap());
    }
    let long = "x".repeat(290);
    let mut blocks = vec![
        ("all inferred".to_string(), vec![ids[0], ids[1]]),
        ("mixed".to_string(), vec![ids[0], ids[2]]),
    ];
    // Together over read_page's 1500-character cut.
    blocks.extend((0..6).map(|_| (long.clone(), vec![ids[2]])));
    let me = make_page(
        &store,
        "What do I know about the owner?",
        PageScope::Me,
        Normal,
        vec![("Habits", blocks)],
        false,
    )
    .await;
    let secret = make_page(
        &store,
        "Health",
        PageScope::Query {
            text: "health".into(),
        },
        Sensitive,
        vec![("Notes", vec![("a secret".into(), vec![ids[2]])])],
        false,
    )
    .await;
    make_page(
        &store,
        "Old",
        PageScope::Query { text: "old".into() },
        Normal,
        vec![("Notes", vec![("stale".into(), vec![ids[2]])])],
        true,
    )
    .await;

    let (status, body) = get_hermes(&app, "/v1/pages").await;
    assert_eq!(status, StatusCode::OK);
    let listed: Vec<&str> = body["pages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["question"].as_str().unwrap())
        .collect();
    assert_eq!(listed.len(), 2);
    assert!(listed.contains(&"What do I know about the owner?") && listed.contains(&"Health"));
    let me_entry = body["pages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["scope"] == "me")
        .unwrap();
    assert_eq!(me_entry["blocks"], 8);
    assert_eq!(store.api_calls(id, 10).await.unwrap()[0].results, 2);

    let (_, body) = get(&app, "/v1/pages", Some("tok-scout")).await;
    assert_eq!(body["pages"].as_array().unwrap().len(), 1);
    assert_eq!(body["pages"][0]["scope"], "me");
    let (status, _) = get(&app, &format!("/v1/pages/{secret}"), Some("tok-scout")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, body) = get_hermes(&app, &format!("/v1/pages/{secret}")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["sections"][0]["blocks"][0]["text"], "a secret");

    for path in ["/v1/pages/me".to_string(), format!("/v1/pages/{me}")] {
        let (status, body) = get_hermes(&app, &path).await;
        assert_eq!(status, StatusCode::OK, "{path}");
        assert_eq!(body["id"], me.to_string());
        assert_eq!(body["scope"], "me");
        assert_eq!(body["version"], 2);
        let blocks = body["sections"][0]["blocks"].as_array().unwrap();
        let flags: Vec<bool> = blocks
            .iter()
            .map(|b| b["inferred"].as_bool().unwrap())
            .collect();
        assert_eq!(
            flags,
            vec![true, false, false, false, false, false, false, false]
        );
        assert!(blocks[0].get("based_on").is_none());
        let text = body["text"].as_str().unwrap();
        assert!(text.starts_with("## What do I know about the owner?\n- [Habits] all inferred\n"));
        assert_eq!(text.matches(&long).count(), 6, "the text is not cut");
    }
    let (status, _) = get_hermes(&app, "/v1/pages/not-a-uuid").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = get_hermes(
        &app,
        &format!("/v1/pages/{}", letopis_core::ids::PageId::new()),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

/// 13. `/v1/upcoming` answers today in the user's zone (the clock is 22:13 UTC on the
///     14th, so 15 November in Sofia), the dated items and the overdue ones, logs the item
///     count, and leaves a `Sensitive` item out for an untrusted client.
#[tokio::test]
async fn upcoming_answers_in_the_owners_day() {
    use letopis_core::change::{ChangeOp, ChangeSet, ItemDraft, RunKind};
    use letopis_core::item::{ItemKind, Sensitivity};
    use letopis_core::ports::KnowledgeWrite;
    let (app, store, id) = setup().await;
    let at = Timestamp::from_second(1_700_000_000).unwrap();
    for (title, due, sensitivity) in [
        ("Soon", "2023-11-16", Sensitivity::Normal),
        ("Hidden", "2023-11-17", Sensitivity::Sensitive),
        ("Late", "2023-11-14", Sensitivity::Normal),
    ] {
        let mut draft = ItemDraft::new(ItemKind::Task, title);
        draft.due = Some(due.parse().unwrap());
        draft.sensitivity = sensitivity;
        let mut set = ChangeSet::new(RunKind::User, None);
        set.ops.push(ChangeOp::Create {
            draft,
            reason: "t".into(),
        });
        store.apply(set, at).await.unwrap();
    }
    let (status, body) = get_hermes(&app, "/v1/upcoming?days=3").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["today"], "2023-11-15");
    let up = body["upcoming"].as_array().unwrap();
    assert_eq!(up.len(), 2);
    assert_eq!(up[0]["date"], "2023-11-16");
    assert!(
        up[0]["item"]["line"]
            .as_str()
            .unwrap()
            .starts_with("task \"Soon\"")
    );
    assert!(up[0]["item"]["id"].is_string());
    assert_eq!(body["overdue"][0]["date"], "2023-11-14");
    assert_eq!(store.api_calls(id, 10).await.unwrap()[0].results, 3);
    let (_, body) = get(&app, "/v1/upcoming", Some("tok-scout")).await;
    assert_eq!(body["upcoming"].as_array().unwrap().len(), 1);
}

/// 14. `/v1/profile` is `{version: 0, text: ""}` with no me page, then the fenced text with
///     the page's version; the call log holds the line count.
#[tokio::test]
async fn profile_route_answers_empty_then_the_me_page() {
    use letopis_core::item::Sensitivity::Normal;
    use letopis_core::pages::PageScope;
    let (app, store, id) = setup().await;
    let (status, body) = get_hermes(&app, "/v1/profile").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, serde_json::json!({ "version": 0, "text": "" }));
    let note = seed_titled(&store, "n", Normal).await;
    make_page(
        &store,
        "Owner",
        PageScope::Me,
        Normal,
        vec![("Home", vec![("Lives in Sofia".into(), vec![note])])],
        false,
    )
    .await;
    let (_, body) = get_hermes(&app, "/v1/profile").await;
    assert_eq!(body["version"], 2);
    let text = body["text"].as_str().unwrap();
    assert!(text.starts_with("<letopis-profile>\n"));
    assert!(text.contains("\n- [Home] Lives in Sofia\n</letopis-profile>"));
    assert_eq!(store.api_calls(id, 10).await.unwrap()[0].results, 1);
}

/// Reads a capture straight from the store.
async fn stored_capture(store: &MemoryStore, body: &Value) -> letopis_core::capture::Capture {
    use letopis_core::ports::CaptureRepo;
    let id = body["capture"].as_str().unwrap().parse().unwrap();
    store.capture(id).await.unwrap().unwrap()
}

/// How many `process_capture` jobs are waiting.
async fn queued_captures(store: &MemoryStore) -> usize {
    use letopis_core::job::JobKind;
    use letopis_core::ports::JobQueue;
    let mut n = 0;
    let now = Timestamp::from_second(1_700_000_000).unwrap();
    while store
        .claim(
            &[JobKind::process_capture()],
            now,
            jiff::SignedDuration::from_mins(10),
        )
        .await
        .unwrap()
        .is_some()
    {
        n += 1;
    }
    n
}

/// 20. `POST /v1/captures` saves an `Api` capture with no channel and queues its processing;
/// the same key again saves nothing; the call log counts 1 then 0.
#[tokio::test]
async fn a_capture_is_saved_queued_and_the_key_makes_it_idempotent() {
    use letopis_core::capture::{CaptureSource, CaptureStatus};
    let (app, store, id) = setup().await;
    let body = serde_json::json!({ "text": "I like matcha", "key": "k1" });
    let (status, first) = post(&app, "/v1/captures", &body).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(first["status"], "pending");
    assert_eq!(first["duplicate"], false);
    let capture = stored_capture(&store, &first).await;
    assert_eq!(capture.input.source, CaptureSource::Api);
    assert_eq!(capture.input.channel, None);
    assert_eq!(capture.input.raw_text, "I like matcha");
    assert_eq!(capture.status, CaptureStatus::Pending);

    let (status, second) = post(&app, "/v1/captures", &body).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(second["duplicate"], true);
    assert_eq!(second["capture"], first["capture"]);
    assert_eq!(queued_captures(&store).await, 1, "one job, not two");
    let calls = store.api_calls(id, 10).await.unwrap();
    assert_eq!(
        calls
            .iter()
            .map(|c| (c.status, c.results))
            .collect::<Vec<_>>(),
        [(200, 0), (201, 1)]
    );
    // Another key is another capture.
    let other = serde_json::json!({ "text": "I like matcha", "key": "k2" });
    let (_, third) = post(&app, "/v1/captures", &other).await;
    assert_ne!(third["capture"], first["capture"]);
}

/// 21. With a session the capture's channel is the conversation `api:{client}:{session}`; a
/// session with other characters is a 400 and saves nothing.
#[tokio::test]
async fn a_session_names_the_conversation_and_a_bad_one_is_refused() {
    let (app, store, _) = setup().await;
    let ok = serde_json::json!({ "text": "hi", "key": "k", "session": "run-1.a:b_c" });
    let (status, body) = post(&app, "/v1/captures", &ok).await;
    assert_eq!(status, StatusCode::CREATED);
    let capture = stored_capture(&store, &body).await;
    assert_eq!(
        capture.input.channel.as_deref(),
        Some("api:hermes:run-1.a:b_c")
    );
    for session in ["", "has space", "ünï", &"s".repeat(101)] {
        let bad = serde_json::json!({ "text": "hi", "key": "k9", "session": session });
        let (status, body) = post(&app, "/v1/captures", &bad).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{session:?}");
        assert!(body["error"].as_str().unwrap().contains("session"));
    }
    assert_eq!(queued_captures(&store).await, 1);
}

/// 22. Text and key limits, and bodies that are not the right JSON, are 400s.
#[tokio::test]
async fn capture_bodies_are_validated() {
    let (app, store, _) = setup().await;
    let cases = [
        serde_json::json!({ "text": "", "key": "k" }),
        serde_json::json!({ "text": "   ", "key": "k" }),
        serde_json::json!({ "text": "a".repeat(8001), "key": "k" }),
        serde_json::json!({ "text": "ok", "key": "" }),
        serde_json::json!({ "text": "ok", "key": "k".repeat(201) }),
        serde_json::json!({ "text": "ok" }),
        serde_json::json!({ "text": 5, "key": "k" }),
    ];
    for body in cases {
        let (status, answer) = post(&app, "/v1/captures", &body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(answer["error"].is_string());
    }
    let edge = serde_json::json!({ "text": "a".repeat(8000), "key": "k".repeat(200) });
    assert_eq!(
        post(&app, "/v1/captures", &edge).await.0,
        StatusCode::CREATED
    );
    assert_eq!(queued_captures(&store).await, 1);
}

/// 23. `GET /v1/captures/{id}` shows the status, and after a scripted filing the item lines;
/// a Discord capture, an unknown id and a bad id are 404, 404 and 400.
#[tokio::test]
async fn a_capture_reads_back_with_its_items_and_hides_chat_captures() {
    use letopis_core::model::Role;
    use letopis_core::ports::CaptureRepo;
    use letopis_engine::process::ProcessCapture;
    let models = Arc::new(ScriptedModels::new());
    let (app, store, _, deps) = setup_full(None, models.clone()).await;
    let (_, saved) = post(
        &app,
        "/v1/captures",
        &serde_json::json!({ "text": "Call Ivan about the bike", "key": "k" }),
    )
    .await;
    let id = saved["capture"].as_str().unwrap().to_string();
    let (status, pending) = get_hermes(&app, &format!("/v1/captures/{id}")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(pending["status"], "pending");
    assert_eq!(pending["items"], serde_json::json!([]));

    models.answer_json(
        Role::QuickPass,
        serde_json::json!({
            "intent": "capture", "question": null,
            "items": [{
                "kind": "task", "title": "Call Ivan about the bike", "details": null,
                "person": null, "project": null, "strength": null, "waiting_on": null,
                "due": null, "url": null, "price": null, "topics": []
            }],
            "people": [], "projects": [], "updates": [], "preferences": [], "word_fixes": []
        }),
    );
    ProcessCapture::new(deps, None)
        .process_now(id.parse().unwrap())
        .await
        .unwrap();
    let (status, filed) = get_hermes(&app, &format!("/v1/captures/{id}")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(filed["id"], id.as_str());
    assert_eq!(filed["status"], "filed");
    assert_eq!(filed["error"], Value::Null);
    let items = filed["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{filed}");
    assert!(
        items[0]["line"]
            .as_str()
            .unwrap()
            .contains("Call Ivan about the bike")
    );
    assert!(items[0]["id"].is_string());

    let discord = store
        .save_capture(
            letopis_testkit::fixtures::text_capture("hi", Timestamp::from_second(1).unwrap()),
            Timestamp::from_second(1).unwrap(),
        )
        .await
        .unwrap();
    let (status, _) = get_hermes(&app, &format!("/v1/captures/{}", discord.id)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let unknown = letopis_core::ids::CaptureId::new();
    let (status, _) = get_hermes(&app, &format!("/v1/captures/{unknown}")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = get_hermes(&app, "/v1/captures/nope").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

/// 24. `add` and `replace` save `ApiNote` captures (own key space from `/v1/captures`);
/// `remove` saves nothing and says ignored; a repeated key saves once; bad bodies are 400.
#[tokio::test]
async fn memory_writes_save_notes_and_ignore_removals() {
    use letopis_core::capture::CaptureSource;
    let (app, store, id) = setup().await;
    let add = serde_json::json!({
        "action": "add", "target": "memory", "content": "Prefers short answers", "key": "m1"
    });
    let (status, first) = post(&app, "/v1/memory-writes", &add).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(first["duplicate"], false);
    let capture = stored_capture(&store, &first).await;
    assert_eq!(capture.input.source, CaptureSource::ApiNote);
    assert_eq!(capture.input.channel, None);
    assert_eq!(capture.input.raw_text, "Prefers short answers");

    let (status, again) = post(&app, "/v1/memory-writes", &add).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(again["duplicate"], true);
    assert_eq!(again["capture"], first["capture"]);

    let replace = serde_json::json!({
        "action": "replace", "target": "user", "content": "Prefers very short answers",
        "previous_content": "Prefers short answers", "key": "m2", "session": "s1"
    });
    let (status, second) = post(&app, "/v1/memory-writes", &replace).await;
    assert_eq!(status, StatusCode::CREATED);
    let capture = stored_capture(&store, &second).await;
    assert_eq!(capture.input.source, CaptureSource::ApiNote);
    assert_eq!(capture.input.channel.as_deref(), Some("api:hermes:s1"));

    // The same key on /v1/captures is a different write.
    let owner = serde_json::json!({ "text": "Prefers short answers", "key": "m1" });
    let (status, _) = post(&app, "/v1/captures", &owner).await;
    assert_eq!(status, StatusCode::CREATED);

    let remove = serde_json::json!({
        "action": "remove", "target": "memory", "content": "Prefers short answers", "key": "m3"
    });
    let (status, removed) = post(&app, "/v1/memory-writes", &remove).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(removed, serde_json::json!({ "status": "ignored" }));
    assert_eq!(
        queued_captures(&store).await,
        3,
        "the removal saved nothing"
    );
    let calls = store.api_calls(id, 10).await.unwrap();
    assert_eq!(calls[0].endpoint, "/v1/memory-writes");
    assert_eq!((calls[0].status, calls[0].results), (200, 0));

    let bad = [
        serde_json::json!({ "action": "forget", "target": "memory", "content": "x", "key": "k" }),
        serde_json::json!({ "action": "add", "target": "", "content": "x", "key": "k" }),
        serde_json::json!({ "action": "add", "target": "t".repeat(41), "content": "x", "key": "k" }),
        serde_json::json!({ "action": "add", "target": "memory", "key": "k" }),
        serde_json::json!({ "action": "add", "target": "memory", "content": "x" }),
        serde_json::json!({ "action": "add", "target": "memory", "content": " ", "key": "k" }),
        serde_json::json!({ "action": "add", "target": "memory", "content": "x", "key": "k", "session": "a b" }),
        serde_json::json!({ "target": "memory", "content": "x", "key": "k" }),
    ];
    for body in bad {
        let (status, answer) = post(&app, "/v1/memory-writes", &body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(answer["error"].is_string());
    }
}

/// 25. An assistant's note files `Inferred` through the whole path, even when the model says it
/// is not inferred.
#[tokio::test]
async fn a_memory_write_files_an_inferred_item() {
    use letopis_core::item::Provenance;
    use letopis_core::model::Role;
    use letopis_core::ports::ItemRead;
    use letopis_engine::process::ProcessCapture;
    let models = Arc::new(ScriptedModels::new());
    let (app, store, _, deps) = setup_full(None, models.clone()).await;
    let (_, saved) = post(
        &app,
        "/v1/memory-writes",
        &serde_json::json!({
            "action": "add", "target": "memory", "content": "Likes jazz", "key": "k"
        }),
    )
    .await;
    models.answer_json(
        Role::QuickPass,
        serde_json::json!({
            "intent": "capture", "question": null,
            "items": [{
                "kind": "note", "title": "Likes jazz", "details": null, "inferred": false,
                "person": null, "project": null, "strength": null, "waiting_on": null,
                "due": null, "url": null, "price": null, "topics": []
            }],
            "people": [], "projects": [], "updates": [], "preferences": [], "word_fixes": []
        }),
    );
    let id = saved["capture"].as_str().unwrap().parse().unwrap();
    ProcessCapture::new(deps, None)
        .process_now(id)
        .await
        .unwrap();
    let items = store
        .list_items(&letopis_core::ports::ItemQuery {
            capture: Some(id),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].provenance, Provenance::Inferred);
}

/// 26. `POST /v1/turns` stores owner and assistant turns under the session channel, once per
/// key; fences come out, a fence-only turn is skipped, a future `at` is stored as now, and bad
/// requests are 400.
#[tokio::test]
async fn turns_are_stored_per_session_once_per_key() {
    use letopis_core::ports::TurnRepo;
    use letopis_core::turn::Speaker;
    let (app, store, id) = setup().await;
    let now = Timestamp::from_second(1_700_000_000).unwrap();
    let body = serde_json::json!({
        "session": "s1",
        "turns": [
            { "key": "a", "role": "owner", "text": "  remember that  " },
            { "key": "b", "role": "assistant",
              "text": "Sure.<letopis-context>secret</letopis-context> Noted." },
            { "key": "c", "role": "owner",
              "text": "<letopis-profile>only a fence</letopis-profile>" },
            { "key": "d", "role": "owner", "text": "later", "at": "2099-01-01T00:00:00Z" },
        ]
    });
    let (status, answer) = post(&app, "/v1/turns", &body).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(
        answer,
        serde_json::json!({ "stored": 3, "duplicates": 0, "skipped": 1 })
    );
    let since = Timestamp::from_second(0).unwrap();
    let rows = store
        .recent_turns("api:hermes:s1", since, 50)
        .await
        .unwrap();
    let seen: Vec<_> = rows.iter().map(|t| (t.speaker, t.text.as_str())).collect();
    assert_eq!(
        seen,
        [
            (Speaker::User, "remember that"),
            (Speaker::Assistant, "Sure. Noted."),
            (Speaker::User, "later"),
        ]
    );
    assert!(rows.iter().all(|t| t.capture.is_none() && t.at <= now));
    assert_eq!(rows[2].at, now, "a future time is stored as now");

    let (_, again) = post(&app, "/v1/turns", &body).await;
    assert_eq!(
        again,
        serde_json::json!({ "stored": 0, "duplicates": 3, "skipped": 1 })
    );
    assert_eq!(
        store
            .recent_turns("api:hermes:s1", since, 50)
            .await
            .unwrap()
            .len(),
        3,
        "no new rows"
    );
    let calls = store.api_calls(id, 10).await.unwrap();
    assert_eq!(calls[1].endpoint, "/v1/turns");
    assert_eq!(calls[1].results, 3);

    let turn = |key: &str| serde_json::json!({ "key": key, "role": "owner", "text": "x" });
    let many: Vec<_> = (0..21).map(|i| turn(&format!("k{i}"))).collect();
    let bad = [
        serde_json::json!({ "session": "s1", "turns": many }),
        serde_json::json!({ "session": "s1", "turns": [] }),
        serde_json::json!({ "session": "a b", "turns": [turn("k")] }),
        serde_json::json!({ "session": "s1", "turns": [turn("")] }),
        serde_json::json!({ "session": "s1",
            "turns": [{ "key": "k", "role": "bayun", "text": "x" }] }),
        serde_json::json!({ "turns": [turn("k")] }),
    ];
    for body in bad {
        let (status, answer) = post(&app, "/v1/turns", &body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(answer["error"].is_string());
    }
}

/// The unique keys of the `file_session` jobs due by `at`, claimed (so each shows once).
async fn due_session_jobs(store: &MemoryStore, at: Timestamp) -> Vec<String> {
    use letopis_core::job::JobKind;
    use letopis_core::ports::JobQueue;
    let mut keys = Vec::new();
    while let Some(job) = store
        .claim(
            &[JobKind::file_session()],
            at,
            jiff::SignedDuration::from_mins(10),
        )
        .await
        .unwrap()
    {
        keys.push(job.unique_key.unwrap());
    }
    keys
}

/// 27. An owner turn queues one `file_session` job at now + 15 min, keyed by the session
/// channel; assistant-only turns queue none; a second call still leaves one job.
#[tokio::test]
async fn an_owner_turn_queues_the_session_filing_once() {
    let (app, store, _) = setup().await;
    let now = Timestamp::from_second(1_700_000_000).unwrap();
    let turns = |role: &str, key: &str| {
        serde_json::json!({ "session": "s1",
            "turns": [{ "key": key, "role": role, "text": "hello" }] })
    };
    post(&app, "/v1/turns", &turns("assistant", "a")).await;
    let late = now
        .checked_add(jiff::SignedDuration::from_mins(60))
        .unwrap();
    assert!(due_session_jobs(&store, late).await.is_empty());

    post(&app, "/v1/turns", &turns("owner", "b")).await;
    post(&app, "/v1/turns", &turns("owner", "c")).await;
    let soon = now
        .checked_add(jiff::SignedDuration::from_mins(14))
        .unwrap();
    assert!(
        due_session_jobs(&store, soon).await.is_empty(),
        "not before 15 minutes"
    );
    let at = now
        .checked_add(jiff::SignedDuration::from_mins(15))
        .unwrap();
    assert_eq!(
        due_session_jobs(&store, at).await,
        ["session:api:hermes:s1"],
        "one job for two owner turns"
    );
}

/// 28. `POST /v1/sessions/end` queues a `session-end:` job at now and answers 202; a bad
/// session is 400.
#[tokio::test]
async fn ending_a_session_queues_the_filing_now() {
    let (app, store, _) = setup().await;
    let now = Timestamp::from_second(1_700_000_000).unwrap();
    let (status, answer) = post(
        &app,
        "/v1/sessions/end",
        &serde_json::json!({ "session": "s1" }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{answer}");
    assert_eq!(answer, serde_json::json!({ "queued": true }));
    let (_, again) = post(
        &app,
        "/v1/sessions/end",
        &serde_json::json!({ "session": "s1" }),
    )
    .await;
    assert_eq!(again, serde_json::json!({ "queued": false }));
    assert_eq!(
        due_session_jobs(&store, now).await,
        ["session-end:api:hermes:s1"]
    );
    let (status, _) = post(
        &app,
        "/v1/sessions/end",
        &serde_json::json!({ "session": "a b" }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

/// 29. A retried request whose owner turns are all duplicates still queues the session
/// filing, so a failed first scheduling is healed.
#[tokio::test]
async fn a_duplicate_owner_turn_still_schedules_the_filing() {
    use letopis_core::job::JobKind;
    use letopis_core::ports::JobQueue;
    let (app, store, _) = setup().await;
    let now = Timestamp::from_second(1_700_000_000).unwrap();
    let body = serde_json::json!({ "session": "s1",
        "turns": [{ "key": "a", "role": "owner", "text": "hello" }] });
    post(&app, "/v1/turns", &body).await;
    let at = now
        .checked_add(jiff::SignedDuration::from_mins(15))
        .unwrap();
    let job = store
        .claim(
            &[JobKind::file_session()],
            at,
            jiff::SignedDuration::from_mins(10),
        )
        .await
        .unwrap()
        .unwrap();
    store.complete(job.id, at).await.unwrap();
    let (_, again) = post(&app, "/v1/turns", &body).await;
    assert_eq!(again["duplicates"], 1);
    assert_eq!(
        due_session_jobs(&store, at).await,
        ["session:api:hermes:s1"]
    );
}

/// 22. The request's future is dropped mid-write (the caller hangs up): the capture
/// write still runs to its end — once the gate opens, the capture and its job exist.
#[tokio::test]
async fn a_disconnect_does_not_cut_a_capture_write_in_half() {
    use letopis_core::api_client::default_scopes;
    use letopis_core::capture::CaptureSource;
    use letopis_core::job::JobKind;
    use letopis_core::ports::{CaptureRepo, JobQueue};

    let store = Arc::new(MemoryStore::new());
    let client = ApiClient {
        id: ApiClientId::new(),
        name: "hermes".to_string(),
        trusted: true,
        scopes: default_scopes(),
        created_at: Timestamp::from_second(1_700_000_000).unwrap(),
        revoked_at: None,
    };
    store
        .add_api_client(&client, &token_hash("tok-hermes"))
        .await
        .unwrap();
    let (gated, mut started, open) = support::gated_store(store.clone());
    let deps = Deps {
        store: gated,
        files: Arc::new(NoFiles),
        models: Arc::new(ScriptedModels::new()),
        transcriber: Arc::new(NoSpeech),
        fetcher: Arc::new(NoFetch),
        clock: Arc::new(FakeClock::at(
            Timestamp::from_second(1_700_000_000).unwrap(),
        )),
        chat: Arc::new(NoChat),
        embedder: None,
        notifier: None,
        home: Vec::new(),
        morning_on_first_message: false,
        morning_at: None,
        quiet_hours: None,
        attention: Default::default(),
    };
    let app = router(ApiState::new(deps));
    let body = serde_json::json!({ "text": "I like matcha", "key": "k1" }).to_string();
    let request = Request::builder()
        .method("POST")
        .uri("/v1/captures")
        .header(header::AUTHORIZATION, "Bearer tok-hermes")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body))
        .unwrap();
    let mut polling = tokio::spawn(async move {
        let _ = app.oneshot(request).await;
    });
    // Drive the call until the write has started (it is inside `save_capture_queued`).
    tokio::select! {
        _ = &mut polling => panic!("the call cannot finish while the gate is closed"),
        _ = started.recv() => {}
    }
    polling.abort();
    open.send(()).unwrap();

    // The work finished anyway: wait for the capture, then check it and its job.
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if !store
                .recent_captures(Timestamp::UNIX_EPOCH, 10)
                .await
                .unwrap()
                .is_empty()
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let recent = store
        .recent_captures(Timestamp::UNIX_EPOCH, 10)
        .await
        .unwrap();
    assert_eq!(recent.len(), 1);
    assert_eq!(recent[0].input.source, CaptureSource::Api);
    assert_eq!(recent[0].input.raw_text, "I like matcha");
    let job = store
        .claim(
            &[JobKind::process_capture()],
            Timestamp::from_second(1_700_000_000).unwrap(),
            jiff::SignedDuration::from_mins(10),
        )
        .await
        .unwrap();
    assert!(job.is_some(), "the job is queued");
}

/// 22b. the same for `POST /v1/turns` — the request's future is dropped
/// mid-write (the caller hangs up): the turn still runs to its end, and the
/// session filing queues behind it.
#[tokio::test]
async fn a_disconnect_does_not_cut_a_turn_write_in_half() {
    use letopis_core::api_client::default_scopes;
    use letopis_core::ports::TurnRepo;
    use letopis_testkit::{Hook, HookedStore};

    let store = Arc::new(MemoryStore::new());
    let client = ApiClient {
        id: ApiClientId::new(),
        name: "hermes".to_string(),
        trusted: true,
        scopes: default_scopes(),
        created_at: Timestamp::from_second(1_700_000_000).unwrap(),
        revoked_at: None,
    };
    store
        .add_api_client(&client, &token_hash("tok-hermes"))
        .await
        .unwrap();
    // The same gate as test 22, on the turn write itself: `add_turn_once` waits
    // until the test opens it.
    let (started_tx, mut started) = tokio::sync::mpsc::channel(1);
    let (open_tx, open_rx) = tokio::sync::oneshot::channel::<()>();
    let pending = Arc::new(std::sync::Mutex::new(Some(open_rx)));
    let gated = Arc::new(HookedStore::new(store.clone(), move |name| {
        if name == "add_turn_once"
            && let Some(receiver) = pending.lock().unwrap().take()
        {
            let _ = started_tx.try_send(());
            return Hook::Run(Box::pin(async move {
                let _ = receiver.await;
            }));
        }
        Hook::Pass
    }));
    let deps = Deps {
        store: gated,
        files: Arc::new(NoFiles),
        models: Arc::new(ScriptedModels::new()),
        transcriber: Arc::new(NoSpeech),
        fetcher: Arc::new(NoFetch),
        clock: Arc::new(FakeClock::at(
            Timestamp::from_second(1_700_000_000).unwrap(),
        )),
        chat: Arc::new(NoChat),
        embedder: None,
        notifier: None,
        home: Vec::new(),
        morning_on_first_message: false,
        morning_at: None,
        quiet_hours: None,
        attention: Default::default(),
    };
    let app = router(ApiState::new(deps));
    let body = serde_json::json!({ "session": "s1",
        "turns": [{ "key": "a", "role": "owner", "text": "hello" }] })
    .to_string();
    let request = Request::builder()
        .method("POST")
        .uri("/v1/turns")
        .header(header::AUTHORIZATION, "Bearer tok-hermes")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body))
        .unwrap();
    let mut polling = tokio::spawn(async move {
        let _ = app.oneshot(request).await;
    });
    // Drive the call until the write has started (it is inside `add_turn_once`).
    tokio::select! {
        _ = &mut polling => panic!("the call cannot finish while the gate is closed"),
        _ = started.recv() => {}
    }
    polling.abort();
    open_tx.send(()).unwrap();

    // The work finished anyway: wait for the turn, then check it and the job.
    let since = Timestamp::from_second(0).unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if !store
                .recent_turns("api:hermes:s1", since, 50)
                .await
                .unwrap()
                .is_empty()
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let rows = store
        .recent_turns("api:hermes:s1", since, 50)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].text, "hello");
    // The filing queued behind the write, after the hang-up.
    let at = Timestamp::from_second(1_700_000_000)
        .unwrap()
        .checked_add(jiff::SignedDuration::from_mins(15))
        .unwrap();
    let mut queued = Vec::new();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while queued.is_empty() {
            queued = due_session_jobs(&store, at).await;
            if queued.is_empty() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(queued, ["session:api:hermes:s1"]);
}
