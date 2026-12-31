//! Contract: API clients, their token lookup and call log.

use super::FullStore;
use crate::fixtures::ts;
use letopis_core::api_client::{ApiCall, ApiClient, Scope, default_scopes};
use letopis_core::ids::ApiClientId;

fn client(name: &str, at: &str) -> ApiClient {
    ApiClient {
        id: ApiClientId::new(),
        name: name.into(),
        trusted: false,
        scopes: default_scopes(),
        created_at: ts(at),
        revoked_at: None,
    }
}

/// A client stored with a hash is found by that hash, with its fields.
pub async fn add_then_find_by_hash(s: &impl FullStore) {
    let mut c = client("hermes", "2026-12-19T10:00:00Z");
    c.trusted = true;
    s.add_api_client(&c, "hash-a").await.unwrap();
    assert_eq!(s.api_client_by_token("hash-a").await.unwrap(), Some(c));
}

/// A hash nobody holds finds nothing.
pub async fn unknown_hash_finds_nothing(s: &impl FullStore) {
    s.add_api_client(&client("hermes", "2026-12-19T10:00:00Z"), "hash-a")
        .await
        .unwrap();
    assert_eq!(s.api_client_by_token("hash-b").await.unwrap(), None);
}

/// A revoked client no longer answers to its token, but stays listed with `revoked_at`.
pub async fn a_revoked_client_is_listed_but_not_found(s: &impl FullStore) {
    s.add_api_client(&client("hermes", "2026-12-19T10:00:00Z"), "hash-a")
        .await
        .unwrap();
    s.add_api_client(&client("other", "2026-12-19T10:01:00Z"), "hash-b")
        .await
        .unwrap();
    let at = ts("2026-12-19T11:00:00Z");
    assert!(s.revoke_api_client("hermes", at).await.unwrap());
    assert_eq!(s.api_client_by_token("hash-a").await.unwrap(), None);
    assert!(s.api_client_by_token("hash-b").await.unwrap().is_some());
    let all = s.api_clients().await.unwrap();
    let names: Vec<&str> = all.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["hermes", "other"]);
    assert_eq!(all[0].revoked_at, Some(at));
    assert_eq!(all[1].revoked_at, None);
}

/// The same name twice is an error, even with another token.
pub async fn duplicate_name_is_refused(s: &impl FullStore) {
    s.add_api_client(&client("hermes", "2026-12-19T10:00:00Z"), "hash-a")
        .await
        .unwrap();
    let err = s
        .add_api_client(&client("hermes", "2026-12-19T10:05:00Z"), "hash-b")
        .await;
    assert!(err.is_err());
    assert_eq!(s.api_clients().await.unwrap().len(), 1);
}

/// Revoking an unknown name, or one already revoked, says false and changes nothing.
pub async fn revoke_unknown_or_twice_is_false(s: &impl FullStore) {
    s.add_api_client(&client("hermes", "2026-12-19T10:00:00Z"), "hash-a")
        .await
        .unwrap();
    assert!(
        !s.revoke_api_client("nobody", ts("2026-12-19T11:00:00Z"))
            .await
            .unwrap()
    );
    let first = ts("2026-12-19T11:00:00Z");
    assert!(s.revoke_api_client("hermes", first).await.unwrap());
    assert!(
        !s.revoke_api_client("hermes", ts("2026-12-19T12:00:00Z"))
            .await
            .unwrap()
    );
    assert_eq!(s.api_clients().await.unwrap()[0].revoked_at, Some(first));
}

/// Calls read back newest first, at most `limit`, and only for the asked client.
pub async fn calls_come_back_newest_first_with_a_limit(s: &impl FullStore) {
    let a = client("hermes", "2026-12-19T10:00:00Z");
    let b = client("other", "2026-12-19T10:01:00Z");
    s.add_api_client(&a, "hash-a").await.unwrap();
    s.add_api_client(&b, "hash-b").await.unwrap();
    let call = |who: &ApiClient, at: &str, endpoint: &str, status, results| ApiCall {
        client: who.id,
        at: ts(at),
        endpoint: endpoint.into(),
        status,
        results,
    };
    let first = call(&a, "2026-12-19T12:00:00Z", "/search", 200, 3);
    let second = call(&a, "2026-12-19T12:05:00Z", "/items", 404, 0);
    let third = call(&a, "2026-12-19T12:10:00Z", "/search", 200, 7);
    for c in [&first, &third, &second] {
        s.record_api_call(c).await.unwrap();
    }
    s.record_api_call(&call(&b, "2026-12-19T12:20:00Z", "/search", 200, 1))
        .await
        .unwrap();
    assert_eq!(
        s.api_calls(a.id, 10).await.unwrap(),
        vec![third.clone(), second.clone(), first]
    );
    assert_eq!(s.api_calls(a.id, 2).await.unwrap(), vec![third, second]);
}

fn scopes(list: &[&str]) -> std::collections::BTreeSet<Scope> {
    list.iter().map(|s| s.parse().unwrap()).collect()
}

/// A client added with only `read` reads back `{read}`, and `plugin:finance` round-trips.
pub async fn scopes_round_trip(s: &impl FullStore) {
    let mut a = client("hermes", "2026-12-19T10:00:00Z");
    a.scopes = scopes(&["read"]);
    let mut b = client("fin", "2026-12-19T10:01:00Z");
    b.scopes = scopes(&["plugin:finance", "collect", "write"]);
    s.add_api_client(&a, "hash-a").await.unwrap();
    s.add_api_client(&b, "hash-b").await.unwrap();
    assert_eq!(s.api_client_by_token("hash-a").await.unwrap(), Some(a));
    assert_eq!(s.api_client_by_token("hash-b").await.unwrap(), Some(b));
}

/// Setting scopes or trust changes the live client in place; unknown and revoked say false.
pub async fn setting_scopes_and_trust_updates_in_place(s: &impl FullStore) {
    s.add_api_client(&client("hermes", "2026-12-19T10:00:00Z"), "hash-a")
        .await
        .unwrap();
    s.add_api_client(&client("old", "2026-12-19T10:01:00Z"), "hash-b")
        .await
        .unwrap();
    let new = scopes(&["collect", "read"]);
    assert!(s.set_api_client_scopes("hermes", &new).await.unwrap());
    assert!(s.set_api_client_trusted("hermes", true).await.unwrap());
    let found = s.api_client_by_token("hash-a").await.unwrap().unwrap();
    assert_eq!(found.scopes, new);
    assert!(found.trusted);
    assert!(s.set_api_client_trusted("hermes", false).await.unwrap());
    assert!(
        !s.api_client_by_token("hash-a")
            .await
            .unwrap()
            .unwrap()
            .trusted
    );
    s.revoke_api_client("old", ts("2026-12-19T11:00:00Z"))
        .await
        .unwrap();
    assert!(!s.set_api_client_scopes("old", &new).await.unwrap());
    assert!(!s.set_api_client_trusted("old", true).await.unwrap());
    assert!(!s.set_api_client_scopes("nobody", &new).await.unwrap());
}
