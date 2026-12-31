//! The MCP read tools over a memory store: search, item, page, upcoming, profile.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use letopis_core::change::ItemDraft;
use letopis_core::item::{
    ItemKind,
    Sensitivity::{Normal, Sensitive},
};
use letopis_core::pages::PageScope;
use serde_json::json;
use support::{Server, calls_to, make_page, seed, seed_note};

/// 1. Search answers numbered lines with ids; an untrusted client never sees a `Sensitive`
///    item; no match is a plain sentence; a bad query is a tool error.
#[tokio::test]
async fn search_numbers_hits_and_hides_sensitive_items() {
    let server = Server::start(None).await;
    let lamp = seed_note(&server.store, "Bedroom lamp", Normal).await;
    let secret = seed_note(&server.store, "Secret lamp", Sensitive).await;

    let mut hermes = server.ready("tok-hermes").await;
    let (error, text) = hermes
        .tool("letopis_search", json!({ "query": "lamp" }))
        .await;
    assert!(!error, "{text}");
    assert_eq!(text.lines().count(), 2, "{text}");
    assert!(text.lines().next().unwrap().starts_with("1. "));
    assert!(text.contains(&format!("(id: {lamp})")) && text.contains(&format!("(id: {secret})")));

    let mut scout = server.ready("tok-scout").await;
    let (_, text) = scout
        .tool("letopis_search", json!({ "query": "lamp" }))
        .await;
    assert!(
        text.contains("Bedroom lamp") && !text.contains("Secret"),
        "{text}"
    );

    let (error, text) = hermes
        .tool("letopis_search", json!({ "query": "zebra" }))
        .await;
    assert!(!error);
    assert_eq!(text, "nothing stored matches");
    let (error, text) = hermes
        .tool("letopis_search", json!({ "query": "  " }))
        .await;
    assert!(error);
    assert!(text.contains("query must be"), "{text}");

    let rows = calls_to(&server.store, server.hermes, "mcp:letopis_search").await;
    let mut seen: Vec<(u16, u32)> = rows.iter().map(|c| (c.status, c.results)).collect();
    seen.sort_unstable();
    assert_eq!(seen, [(200, 0), (200, 2), (400, 0)]);
}

/// 2. Item reads the whole body with project and topics; unknown, bad and (for an untrusted
///    client) `Sensitive` ids are tool errors, and each is logged.
#[tokio::test]
async fn item_reads_in_full_and_hides_sensitive_items() {
    let server = Server::start(None).await;
    let project = seed(&server.store, ItemDraft::new(ItemKind::Project, "Garden")).await;
    let long = format!("{} end-of-body", "details ".repeat(400));
    let mut draft = ItemDraft::new(ItemKind::Note, "Shed plan");
    draft.body = long.clone();
    draft.topics = vec![letopis_core::item::Topic::parse("wood").unwrap()];
    draft.project = Some(letopis_core::change::ItemRef::Existing(project));
    let shed = seed(&server.store, draft).await;
    let secret = seed_note(&server.store, "Secret", Sensitive).await;

    let mut hermes = server.ready("tok-hermes").await;
    let (error, text) = hermes
        .tool("letopis_item", json!({ "id": shed.to_string() }))
        .await;
    assert!(!error, "{text}");
    assert!(text.starts_with("note \"Shed plan\"") || text.contains("Shed plan"));
    assert!(text.contains(&long), "the body is not cut");
    assert!(text.contains("Project: Garden"), "{text}");
    assert!(text.contains("Topics: wood"), "{text}");
    assert!(
        !hermes
            .tool("letopis_item", json!({ "id": secret.to_string() }))
            .await
            .0
    );

    let mut scout = server.ready("tok-scout").await;
    let hidden = scout
        .tool("letopis_item", json!({ "id": secret.to_string() }))
        .await;
    assert_eq!(hidden, (true, "no such item".to_string()));
    let bad = scout.tool("letopis_item", json!({ "id": "nope" })).await;
    assert_eq!(bad, (true, "the item id is not a valid id".to_string()));

    let rows = calls_to(&server.store, server.hermes, "mcp:letopis_item").await;
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|c| c.status == 200 && c.results == 1));
    let rows = calls_to(&server.store, scout_id(&server).await, "mcp:letopis_item").await;
    let mut statuses: Vec<u16> = rows.iter().map(|c| c.status).collect();
    statuses.sort_unstable();
    assert_eq!(statuses, [400, 404]);
}

/// The id of the `scout` client, found through the store.
async fn scout_id(server: &Server) -> letopis_core::ids::ApiClientId {
    use letopis_core::api_client::token_hash;
    use letopis_core::ports::ApiClientRepo;
    server
        .store
        .api_client_by_token(&token_hash("tok-scout"))
        .await
        .unwrap()
        .unwrap()
        .id
}

/// 3. Page answers the page text by id and "me"; a `Sensitive` page and an unknown one are
///    tool errors for an untrusted client.
#[tokio::test]
async fn page_reads_by_id_and_as_me() {
    let server = Server::start(None).await;
    let note = seed_note(&server.store, "n", Normal).await;
    make_page(
        &server.store,
        "Owner",
        PageScope::Me,
        Normal,
        vec![("Home", vec![("Lives in Sofia".into(), vec![note])])],
    )
    .await;
    let secret = make_page(
        &server.store,
        "Health",
        PageScope::Query {
            text: "health".into(),
        },
        Sensitive,
        vec![("Notes", vec![("a private fact".into(), vec![note])])],
    )
    .await;

    let mut hermes = server.ready("tok-hermes").await;
    let (error, text) = hermes.tool("letopis_page", json!({ "id": "me" })).await;
    assert!(!error && text.contains("Lives in Sofia"), "{text}");
    let (error, text) = hermes
        .tool("letopis_page", json!({ "id": secret.to_string() }))
        .await;
    assert!(!error && text.contains("a private fact"), "{text}");

    let mut scout = server.ready("tok-scout").await;
    let (error, text) = scout.tool("letopis_page", json!({ "id": "me" })).await;
    assert!(!error && text.contains("Lives in Sofia"));
    let hidden = scout
        .tool("letopis_page", json!({ "id": secret.to_string() }))
        .await;
    assert_eq!(hidden, (true, "no such page".to_string()));
    assert_eq!(
        scout.tool("letopis_page", json!({ "id": "x" })).await,
        (true, "the page id is not a valid id".to_string())
    );
    let rows = calls_to(&server.store, server.hermes, "mcp:letopis_page").await;
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|c| c.status == 200 && c.results == 1));
}

/// 3b. A Normal page about a `Sensitive` person is not given to an untrusted client:
///     the read raises it to their level, so the page tool answers "no such page".
#[tokio::test]
async fn a_page_about_a_sensitive_person_is_hidden_from_an_untrusted_client() {
    let server = Server::start(None).await;
    let mut draft = ItemDraft::new(ItemKind::Person, "Ivan the Mechanic");
    draft.sensitivity = Sensitive;
    let ivan = seed(&server.store, draft).await;
    let note = seed_note(&server.store, "n", Normal).await;
    let page = make_page(
        &server.store,
        "Who is Ivan to me?",
        PageScope::Person { item: ivan },
        Normal,
        vec![("Work", vec![("fixes cars".into(), vec![note])])],
    )
    .await;

    let mut hermes = server.ready("tok-hermes").await;
    let (error, text) = hermes
        .tool("letopis_page", json!({ "id": page.to_string() }))
        .await;
    assert!(!error && text.contains("Who is Ivan to me?"), "{text}");
    let mut scout = server.ready("tok-scout").await;
    assert_eq!(
        scout
            .tool("letopis_page", json!({ "id": page.to_string() }))
            .await,
        (true, "no such page".to_string())
    );
}

/// 4. Upcoming lists the overdue tasks under their own heading before the dated lines, leaves
///    a `Sensitive` item out for an untrusted client, and logs the count.
#[tokio::test]
async fn upcoming_lists_overdue_first_and_hides_sensitive_items() {
    let server = Server::start(None).await;
    for (title, due, sensitivity) in [
        ("Soon", "2023-11-16", Normal),
        ("Hidden", "2023-11-17", Sensitive),
        ("Late", "2023-11-14", Normal),
    ] {
        let mut draft = ItemDraft::new(ItemKind::Task, title);
        draft.due = Some(due.parse().unwrap());
        draft.sensitivity = sensitivity;
        seed(&server.store, draft).await;
    }
    let mut hermes = server.ready("tok-hermes").await;
    let (error, text) = hermes.tool("letopis_upcoming", json!({ "days": 3 })).await;
    assert!(!error, "{text}");
    assert!(text.contains("Today is 2023-11-15"));
    let overdue = text.find("Overdue:").unwrap();
    let upcoming = text.find("Upcoming:").unwrap();
    assert!(overdue < upcoming, "{text}");
    assert!(text[overdue..upcoming].contains("Late") && !text[overdue..upcoming].contains("Soon"));
    assert!(text[upcoming..].contains("2023-11-16") && text[upcoming..].contains("Hidden"));
    assert_eq!(
        calls_to(&server.store, server.hermes, "mcp:letopis_upcoming").await[0].results,
        3
    );

    let mut scout = server.ready("tok-scout").await;
    let (_, text) = scout.tool("letopis_upcoming", json!({})).await;
    assert!(text.contains("Soon") && !text.contains("Hidden"), "{text}");
}

/// 5. Profile says "no profile yet" with no me page, then the fenced profile text.
#[tokio::test]
async fn profile_answers_empty_then_the_me_page() {
    let server = Server::start(None).await;
    let mut hermes = server.ready("tok-hermes").await;
    let (error, text) = hermes.tool("letopis_profile", json!({})).await;
    assert_eq!((error, text.as_str()), (false, "no profile yet"));
    let note = seed_note(&server.store, "n", Normal).await;
    make_page(
        &server.store,
        "Owner",
        PageScope::Me,
        Normal,
        vec![("Home", vec![("Lives in Sofia".into(), vec![note])])],
    )
    .await;
    let (error, text) = hermes.tool("letopis_profile", json!({})).await;
    assert!(!error);
    assert!(text.starts_with("<letopis-profile>"), "{text}");
    assert!(text.contains("- [Home] Lives in Sofia"));
    let rows = calls_to(&server.store, server.hermes, "mcp:letopis_profile").await;
    let mut counts: Vec<u32> = rows.iter().map(|c| c.results).collect();
    counts.sort_unstable();
    assert_eq!(counts, [0, 1]);
}
