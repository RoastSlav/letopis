//! API clients: adding one with a fresh token, listing them, revoking one.

use crate::error::HubError;
use jiff::Timestamp;
use letopis_core::api_client::{ApiClient, Scope, token_hash};
use letopis_core::error::DomainError;
use letopis_core::error::StoreError;
use letopis_core::ids::ApiClientId;
use letopis_core::ports::{ApiClientRepo, Clock};
use std::collections::BTreeSet;
use tracing::info;

/// The log lines a test captures, behind one lock.
#[cfg(test)]
#[derive(Default, Clone)]
struct Buffer(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

#[cfg(test)]
impl std::io::Write for Buffer {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// A token is this prefix, then 64 lowercase hex characters (32 random bytes).
const TOKEN_PREFIX: &str = "lt_";

/// A client with the time of its latest call, for the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientSummary {
    /// The client.
    pub client: ApiClient,
    /// When it last called, if it ever did.
    pub last_call: Option<Timestamp>,
}

/// A new random token. Never logged.
fn new_token() -> Result<String, HubError> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| {
        HubError::Database(StoreError::Backend(format!(
            "no random bytes for a token: {e}"
        )))
    })?;
    Ok(format!("{TOKEN_PREFIX}{}", hex::encode(bytes)))
}

/// Adds a client and returns its token, the only time it exists in the clear: the store keeps
/// its hash. A bad name is refused; a name already taken is a conflict naming it.
pub async fn add_client(
    store: &dyn ApiClientRepo,
    clock: &dyn Clock,
    name: &str,
    trusted: bool,
    scopes: &BTreeSet<Scope>,
) -> Result<String, HubError> {
    ApiClient::validate_name(name).map_err(|e| HubError::Database(StoreError::Invalid(e)))?;
    if scopes.is_empty() {
        return Err(no_scopes());
    }
    let token = new_token()?;
    let client = ApiClient {
        id: ApiClientId::new(),
        name: name.to_string(),
        trusted,
        scopes: scopes.clone(),
        created_at: clock.now(),
        revoked_at: None,
    };
    // Every store reads the same: Postgres would hand back its raw constraint message.
    if let Err(e) = store.add_api_client(&client, &token_hash(&token)).await {
        return Err(match e {
            StoreError::Conflict(_) => {
                StoreError::Conflict(format!("a client named {name} already exists")).into()
            }
            other => other.into(),
        });
    }
    // The token itself is never in the line: the name only.
    info!(client = name, "client added");
    Ok(token)
}

/// The error for a client left with no scope: it could call nothing, so revoke it instead.
fn no_scopes() -> HubError {
    HubError::Database(StoreError::Invalid(DomainError::invalid(
        "scopes",
        "a client needs at least one scope (to stop one, revoke it)",
    )))
}

/// The live client of this name, or a [`HubError::Client`] naming it (missing or
/// revoked — never the `database: not found` prefix).
pub async fn find_live(store: &dyn ApiClientRepo, name: &str) -> Result<ApiClient, HubError> {
    store
        .api_clients()
        .await?
        .into_iter()
        .find(|c| c.name == name && c.revoked_at.is_none())
        .ok_or_else(|| HubError::Client(format!("no live client named {name}")))
}

/// Adds and removes scopes of the live client of this name (the removals apply after the
/// additions) and returns the scopes it now holds. An unknown or revoked client, or an empty
/// result, is refused and nothing is written. Logged, with the old and new scopes; reversed
/// by the opposite call.
pub async fn change_scopes(
    store: &dyn ApiClientRepo,
    name: &str,
    add: &[Scope],
    remove: &[Scope],
) -> Result<BTreeSet<Scope>, HubError> {
    let old = find_live(store, name).await?.scopes;
    let mut new = old.clone();
    new.extend(add.iter().cloned());
    new.retain(|s| !remove.contains(s));
    if new.is_empty() {
        return Err(no_scopes());
    }
    if new != old {
        store.set_api_client_scopes(name, &new).await?;
        info!(
            client = name,
            "client scopes changed: {} -> {}",
            join(&old),
            join(&new)
        );
    }
    Ok(new)
}

/// The scopes of the live client of this name.
pub async fn scopes_of(store: &dyn ApiClientRepo, name: &str) -> Result<BTreeSet<Scope>, HubError> {
    Ok(find_live(store, name).await?.scopes)
}

/// The scopes as `a,b,c` (sorted, as the set is).
pub fn join(scopes: &BTreeSet<Scope>) -> String {
    scopes
        .iter()
        .map(Scope::to_string)
        .collect::<Vec<_>>()
        .join(",")
}

/// Sets whether the live client of this name is trusted (may be shown `Sensitive` items).
/// Unknown or revoked is refused. When the value is already what was asked, nothing is
/// written and nothing is logged and the result is `false`; otherwise the change is logged
/// and the result is `true`. Reversed by the opposite call.
pub async fn set_trusted(
    store: &dyn ApiClientRepo,
    name: &str,
    trusted: bool,
) -> Result<bool, HubError> {
    let old = find_live(store, name).await?.trusted;
    if old == trusted {
        return Ok(false);
    }
    store.set_api_client_trusted(name, trusted).await?;
    info!(client = name, "client trust changed: {old} -> {trusted}");
    Ok(true)
}

/// Every client, revoked ones included, with the time of its latest call.
pub async fn list_clients(store: &dyn ApiClientRepo) -> Result<Vec<ClientSummary>, HubError> {
    let mut out = Vec::new();
    for client in store.api_clients().await? {
        let last_call = store.api_calls(client.id, 1).await?.first().map(|c| c.at);
        out.push(ClientSummary { client, last_call });
    }
    Ok(out)
}

/// Revokes the live client of this name; false when unknown or already revoked.
pub async fn revoke_client(
    store: &dyn ApiClientRepo,
    clock: &dyn Clock,
    name: &str,
) -> Result<bool, HubError> {
    let revoked = store.revoke_api_client(name, clock.now()).await?;
    if revoked {
        // On `true` only: a false answer names nothing that changed.
        info!(client = name, "client revoked");
    }
    Ok(revoked)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::SimClock;
    use jiff::tz::TimeZone;
    use letopis_core::api_client::{ApiCall, default_scopes};
    use letopis_memory::MemoryStore;
    use std::collections::BTreeSet;

    fn clock() -> SimClock {
        SimClock::at(TimeZone::UTC, "2026-12-19T10:00:00Z".parse().unwrap())
    }

    fn is_token(t: &str) -> bool {
        t.strip_prefix("lt_")
            .is_some_and(|h| h.len() == 64 && h.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')))
    }

    #[tokio::test]
    async fn a_new_client_gets_a_token_that_only_its_hash_finds() {
        let (store, clock) = (MemoryStore::new(), clock());
        let token = add_client(&store, &clock, "hermes", true, &default_scopes())
            .await
            .unwrap();
        assert!(is_token(&token), "{token}");
        let found = store
            .api_client_by_token(&token_hash(&token))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(found.name, "hermes");
        assert!(found.trusted);
        // The token is nowhere in what the store holds.
        let client = &store.api_clients().await.unwrap()[0];
        store
            .record_api_call(&ApiCall {
                client: client.id,
                at: clock.now(),
                endpoint: "/search".into(),
                status: 200,
                results: 1,
            })
            .await
            .unwrap();
        let held = format!(
            "{:?}{:?}",
            store.api_clients().await.unwrap(),
            store.api_calls(client.id, 10).await.unwrap()
        );
        assert!(!held.contains(&token));
        // Two tokens differ.
        let other = add_client(&store, &clock, "other", false, &default_scopes())
            .await
            .unwrap();
        assert_ne!(token, other);
    }

    /// A store whose every add fails with the raw message Postgres gives.
    struct RawConflict;

    #[async_trait::async_trait]
    impl ApiClientRepo for RawConflict {
        async fn add_api_client(&self, _: &ApiClient, _: &str) -> Result<(), StoreError> {
            Err(StoreError::Conflict(
                "duplicate key value violates unique constraint \"api_clients_name_key\"".into(),
            ))
        }
        async fn api_clients(&self) -> Result<Vec<ApiClient>, StoreError> {
            Ok(Vec::new())
        }
        async fn revoke_api_client(&self, _: &str, _: Timestamp) -> Result<bool, StoreError> {
            Ok(false)
        }
        async fn set_api_client_scopes(
            &self,
            _: &str,
            _: &BTreeSet<Scope>,
        ) -> Result<bool, StoreError> {
            Ok(false)
        }
        async fn set_api_client_trusted(&self, _: &str, _: bool) -> Result<bool, StoreError> {
            Ok(false)
        }
        async fn api_client_by_token(&self, _: &str) -> Result<Option<ApiClient>, StoreError> {
            Ok(None)
        }
        async fn record_api_call(&self, _: &ApiCall) -> Result<(), StoreError> {
            Ok(())
        }
        async fn api_calls(&self, _: ApiClientId, _: u32) -> Result<Vec<ApiCall>, StoreError> {
            Ok(Vec::new())
        }
    }

    #[tokio::test]
    async fn a_raw_store_conflict_still_names_the_client() {
        let err = add_client(&RawConflict, &clock(), "hermes", false, &default_scopes())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("hermes"), "{err}");
        assert!(!err.to_string().contains("duplicate key"), "{err}");
    }

    #[tokio::test]
    async fn the_same_name_twice_fails_and_bad_names_are_refused() {
        let (store, clock) = (MemoryStore::new(), clock());
        add_client(&store, &clock, "hermes", false, &default_scopes())
            .await
            .unwrap();
        let err = add_client(&store, &clock, "hermes", false, &default_scopes())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("hermes"), "{err}");
        assert!(
            add_client(&store, &clock, "Bad Name", false, &default_scopes())
                .await
                .is_err()
        );
        assert_eq!(store.api_clients().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn revoking_stops_the_token_and_the_list_shows_it() {
        let (store, clock) = (MemoryStore::new(), clock());
        let token = add_client(&store, &clock, "hermes", false, &default_scopes())
            .await
            .unwrap();
        assert!(revoke_client(&store, &clock, "hermes").await.unwrap());
        assert_eq!(
            store
                .api_client_by_token(&token_hash(&token))
                .await
                .unwrap(),
            None
        );
        assert!(!revoke_client(&store, &clock, "hermes").await.unwrap());
        let list = list_clients(&store).await.unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].client.revoked_at, Some(clock.now()));
        assert_eq!(list[0].last_call, None);
    }

    /// an unknown client is a plain `client:` message, on both
    /// the read and the write path — never the `database: not found` prefix.
    #[tokio::test]
    async fn an_unknown_client_says_no_live_client_named_x_without_the_database_prefix() {
        let store = MemoryStore::new();
        let err = scopes_of(&store, "x").await.unwrap_err();
        assert_eq!(err.to_string(), "client: no live client named x");
        let err = set_trusted(&store, "x", true).await.unwrap_err();
        assert_eq!(err.to_string(), "client: no live client named x");
    }

    /// A revoked client is not live: the same plain message, on both paths.
    #[tokio::test]
    async fn a_revoked_client_is_not_live() {
        let (store, clock) = (MemoryStore::new(), clock());
        add_client(&store, &clock, "hermes", false, &default_scopes())
            .await
            .unwrap();
        assert!(revoke_client(&store, &clock, "hermes").await.unwrap());
        let err = find_live(&store, "hermes").await.unwrap_err();
        assert_eq!(err.to_string(), "client: no live client named hermes");
        assert!(set_trusted(&store, "hermes", true).await.is_err());
    }

    /// The second call changes nothing: `false`, and the stored flag stays as it
    /// was.
    #[tokio::test]
    async fn set_trusted_reports_whether_it_changed_and_writes_nothing_when_it_did_not() {
        let (store, clock) = (MemoryStore::new(), clock());
        add_client(&store, &clock, "hermes", false, &default_scopes())
            .await
            .unwrap();
        async fn trusted(store: &MemoryStore) -> bool {
            store
                .api_clients()
                .await
                .unwrap()
                .into_iter()
                .find(|c| c.name == "hermes")
                .expect("the client")
                .trusted
        }
        assert!(set_trusted(&store, "hermes", true).await.unwrap());
        assert!(!set_trusted(&store, "hermes", true).await.unwrap());
        assert!(trusted(&store).await);
        assert!(set_trusted(&store, "hermes", false).await.unwrap());
        assert!(!trusted(&store).await);
        assert!(!set_trusted(&store, "hermes", false).await.unwrap());
        assert!(!trusted(&store).await);
    }

    /// A subscriber that records every event's `message` into the buffer: always
    /// interested, no filter. The interest cache is global and per-callsite: a
    /// parallel test can register the `set_trusted` callsite on a thread without
    /// a default and cache "never" for it, hiding the event from every
    /// subscriber. "Always" cannot be hidden.
    struct RecordSubscriber(Buffer);

    impl tracing::subscriber::Subscriber for RecordSubscriber {
        fn register_callsite(&self, _: &tracing::Metadata<'_>) -> tracing::subscriber::Interest {
            tracing::subscriber::Interest::always()
        }
        fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
            true
        }
        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(0)
        }
        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
        fn event(&self, event: &tracing::Event<'_>) {
            let mut message = String::new();
            event.record(&mut MessageInto(&mut message));
            let mut buffer = self.0.0.lock().unwrap_or_else(|e| e.into_inner());
            buffer.extend_from_slice(message.as_bytes());
            buffer.push(b'\n');
        }
    }

    /// The visitor that copies one event's `message` field into a string.
    struct MessageInto<'a>(&'a mut String);

    impl tracing::field::Visit for MessageInto<'_> {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            if field.name() == "message" {
                self.0.push_str(&format!("{value:?}"));
            }
        }
    }

    /// A no-change call logs nothing: the buffer holds exactly the one line of
    /// the changing call.
    ///
    /// The capture runs on its own thread, with a second registered dispatch
    /// held alive: with only one dispatcher registered, a callsite a parallel
    /// test registers on a thread without a default computes its interest from
    /// that thread's none and caches "never", hiding the event from everyone —
    /// two dispatches make every rebuild iterate the registry.
    #[test]
    fn no_log_line_on_no_change() {
        let handle = std::thread::spawn(|| {
            let buffer = Buffer::default();
            let subscriber = RecordSubscriber(buffer.clone());
            let keeper = tracing::Dispatch::new(RecordSubscriber(Buffer::default()));
            tracing::subscriber::with_default(subscriber, || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .build()
                    .unwrap();
                runtime.block_on(async {
                    let (store, clock) = (MemoryStore::new(), clock());
                    add_client(&store, &clock, "hermes", false, &default_scopes())
                        .await
                        .unwrap();
                    assert!(set_trusted(&store, "hermes", true).await.unwrap());
                    assert!(!set_trusted(&store, "hermes", true).await.unwrap());
                });
            });
            drop(keeper);
            buffer
        });
        let buffer = handle.join().expect("the capture thread ran");
        let logs = String::from_utf8_lossy(&buffer.0.lock().unwrap_or_else(|e| e.into_inner()))
            .to_string();
        assert_eq!(
            logs.lines()
                .filter(|line| line.contains("client trust changed"))
                .count(),
            1,
            "{logs}"
        );
        assert!(
            logs.contains("client trust changed: false -> true"),
            "{logs}"
        );
    }
}
