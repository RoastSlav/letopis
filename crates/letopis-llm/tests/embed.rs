//! The embedder against a mock server (wiremock, no real servers).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration tests: clippy.toml's allow-unwrap-in-tests does not cover tests/ helpers"
)]

use letopis_core::error::ModelError;
use letopis_core::ports::Embedder;
use letopis_llm::{OpenAiEmbedder, ring_provider};
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn embedder(base_url: String) -> OpenAiEmbedder {
    OpenAiEmbedder::new(base_url, "embeddinggemma-300m".into(), None, 30).unwrap()
}

/// The mock serves `/v1/embeddings`, so the base URL carries `/v1`, as in the example config.
fn test_base(server: &MockServer) -> String {
    format!("{}/v1", server.uri())
}

/// Two texts become two vectors, in order — even when the server answers out of order.
#[tokio::test]
async fn two_texts_two_vectors_in_order() {
    ring_provider();
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/embeddings"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [
                { "index": 1, "embedding": [0.3, 0.4] },
                { "index": 0, "embedding": [0.1, 0.2] },
            ],
        })))
        .mount(&server)
        .await;

    let embedder = embedder(test_base(&server));
    assert_eq!(embedder.model(), "embeddinggemma-300m");
    let result = embedder.embed(&["a".to_string(), "b".to_string()]).await;
    // The requests are taken and the server dropped before the result's own
    // unwrap and the asserts can panic.
    let requests = server.received_requests().await.unwrap();
    drop(server);
    let vectors = result.unwrap();
    assert_eq!(vectors, vec![vec![0.1, 0.2], vec![0.3, 0.4]]);

    let body: Value = serde_json::from_slice(&requests[0].body).unwrap();
    assert_eq!(body["model"], json!("embeddinggemma-300m"));
    assert_eq!(body["input"], json!(["a", "b"]));
}

/// A 500 becomes a call error.
#[tokio::test]
async fn server_error_is_a_call_error() {
    ring_provider();
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/embeddings"))
        .respond_with(ResponseTemplate::new(500).set_body_string("boom"))
        .mount(&server)
        .await;

    let result = embedder(test_base(&server)).embed(&["a".to_string()]).await;
    // The server is dropped before the result's own unwrap can panic.
    drop(server);
    let error = result.unwrap_err();
    assert!(matches!(error, ModelError::Call(_)));
}
