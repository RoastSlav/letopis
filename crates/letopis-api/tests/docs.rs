//! The API guide and the endpoints it documents: a string test that the
//! collector's endpoint is written down.

const DOC: &str = include_str!("../../../docs/api.md");

/// The guide mentions `POST /v1/collect`, its scope and its 2 MiB body limit.
#[test]
fn the_guide_documents_collect() {
    assert!(DOC.contains("/v1/collect"));
    assert!(DOC.contains("`collect`: `POST /v1/collect`"));
    assert!(DOC.contains("2 MiB"));
}

/// The guide documents `GET /v1/collect/settings` and the pinned collect
/// substrings still hold.
#[test]
fn the_guide_documents_collect_settings() {
    assert!(DOC.contains("GET /v1/collect/settings"));
    assert!(DOC.contains("`collect`: `POST /v1/collect`"));
}

/// The guide documents `GET /v1/history` in the `read` scope and the MCP tool
/// `letopis_history`.
#[test]
fn the_guide_documents_history() {
    assert!(DOC.contains("/v1/history"));
    assert!(DOC.contains("`read`: `GET /v1/items/*`, `/v1/search`, `/v1/history`"));
    assert!(DOC.contains("letopis_history"));
}

/// The guide documents the `voice` scope and its endpoints, and the old
/// pinned strings still hold.
#[test]
fn the_guide_documents_the_voice_scope() {
    assert!(DOC.contains("`voice`: `"));
    assert!(DOC.contains("POST /v1/voice"));
    assert!(DOC.contains("GET /v1/voice/"));
    assert!(DOC.contains("12 MiB"));
    assert!(DOC.contains("`collect`: `POST /v1/collect`"));
}
