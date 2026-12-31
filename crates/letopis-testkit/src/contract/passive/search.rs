//! Contract: passive search — what words match, how they rank, and the filters.

use super::{keys_of, query, record};
use crate::contract::FullStore;
use crate::fixtures::ts;
use letopis_core::passive::{PassiveKind, PassiveQuery};

/// Search words come from the title and the text, never from the location/URL.
pub async fn search_finds_words_in_title_and_text_not_location(s: &impl FullStore) {
    s.upsert_passive(
        "desktop",
        &[
            record(
                PassiveKind::Visit,
                "loc",
                "Plain",
                "https://example.com/gamma",
                "plain text",
                "2026-12-19T10:00:00Z",
            ),
            record(
                PassiveKind::Visit,
                "title",
                "Beta title",
                "https://example.com/b",
                "other words",
                "2026-12-19T10:01:00Z",
            ),
            record(
                PassiveKind::File,
                "text",
                "Plain file",
                "/home/f",
                "about gamma things",
                "2026-12-19T10:02:00Z",
            ),
        ],
        ts("2026-12-19T12:00:00Z"),
    )
    .await
    .unwrap();
    assert_eq!(keys_of(s, query(&["beta"])).await, vec!["title"]);
    assert_eq!(keys_of(s, query(&["gamma"])).await, vec!["text"]);
    assert_eq!(keys_of(s, query(&["plain"])).await, vec!["text", "loc"]);
}

/// Hosts, file names and paths split on every non-alphanumeric in both stores: the parts
/// match, so a search finds "example.com – Docs" by `example` and "report.pdf" by
/// `report` — exactly the data this store holds.
pub async fn host_and_path_words_split_their_parts(s: &impl FullStore) {
    s.upsert_passive(
        "desktop",
        &[
            record(
                PassiveKind::Visit,
                "url",
                "example.com - Docs",
                "",
                "",
                "2026-12-19T10:00:00Z",
            ),
            record(
                PassiveKind::File,
                "pdf",
                "report.pdf",
                "",
                "",
                "2026-12-19T10:01:00Z",
            ),
            record(
                PassiveKind::File,
                "path",
                "my-notes/2026",
                "",
                "",
                "2026-12-19T10:02:00Z",
            ),
            record(
                PassiveKind::Chat,
                "mail",
                "",
                "",
                "user@host.org",
                "2026-12-19T10:03:00Z",
            ),
        ],
        ts("2026-12-19T12:00:00Z"),
    )
    .await
    .unwrap();
    assert_eq!(keys_of(s, query(&["example"])).await, vec!["url"]);
    assert_eq!(keys_of(s, query(&["report"])).await, vec!["pdf"]);
    assert_eq!(keys_of(s, query(&["notes"])).await, vec!["path"]);
    assert_eq!(keys_of(s, query(&["host"])).await, vec!["mail"]);
}

/// Ranking: more matching words first, ties newest first — the title and the text both
/// count, the window and the cap apply on top.
pub async fn search_ranks_more_words_first_and_ties_newest_first(s: &impl FullStore) {
    s.upsert_passive(
        "desktop",
        &[
            record(
                PassiveKind::Visit,
                "a",
                "one two three",
                "",
                "",
                "2026-12-19T10:00:00Z",
            ),
            record(
                PassiveKind::Visit,
                "b",
                "one two",
                "",
                "",
                "2026-12-19T11:00:00Z",
            ),
            record(
                PassiveKind::Visit,
                "c",
                "one",
                "",
                "",
                "2026-12-19T12:00:00Z",
            ),
            record(
                PassiveKind::Visit,
                "d",
                "one two",
                "",
                "",
                "2026-12-19T13:00:00Z",
            ),
            record(
                PassiveKind::Visit,
                "e",
                "one two",
                "",
                "",
                "2026-12-19T10:30:00Z",
            ),
            record(
                PassiveKind::Visit,
                "f",
                "zzz",
                "",
                "one two",
                "2026-12-19T14:00:00Z",
            ),
        ],
        ts("2026-12-19T15:00:00Z"),
    )
    .await
    .unwrap();
    let found = s
        .search_passive(&query(&["one", "two", "three"]))
        .await
        .unwrap();
    let keys: Vec<&str> = found.iter().map(|r| r.key.as_str()).collect();
    // a matches 3; f, d, b, e match 2 (newest first); c matches 1.
    assert_eq!(keys, ["a", "f", "d", "b", "e", "c"]);
}

/// The kind filter, the inclusive `at` window and the limit.
pub async fn search_honours_kind_since_until_and_limit(s: &impl FullStore) {
    s.upsert_passive(
        "desktop",
        &[
            record(
                PassiveKind::Visit,
                "v1",
                "one",
                "",
                "",
                "2026-12-19T10:00:00Z",
            ),
            record(
                PassiveKind::Visit,
                "v2",
                "two",
                "",
                "",
                "2026-12-19T11:00:00Z",
            ),
            record(
                PassiveKind::File,
                "f1",
                "three",
                "",
                "",
                "2026-12-19T12:00:00Z",
            ),
            record(
                PassiveKind::Chat,
                "c1",
                "four",
                "",
                "",
                "2026-12-19T13:00:00Z",
            ),
        ],
        ts("2026-12-19T14:00:00Z"),
    )
    .await
    .unwrap();
    let kind = PassiveQuery {
        kind: Some(PassiveKind::Visit),
        ..query(&["one", "two"])
    };
    assert_eq!(keys_of(s, kind).await, ["v2", "v1"]);
    let window = PassiveQuery {
        since: Some(ts("2026-12-19T11:00:00Z")),
        until: Some(ts("2026-12-19T12:00:00Z")),
        ..Default::default()
    };
    assert_eq!(keys_of(s, window).await, ["f1", "v2"]);
    let capped = PassiveQuery {
        limit: 2,
        ..Default::default()
    };
    assert_eq!(keys_of(s, capped).await, ["c1", "f1"]);
}
