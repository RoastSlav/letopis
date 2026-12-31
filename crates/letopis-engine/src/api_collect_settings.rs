//! `GET /v1/collect/settings`: the collector reads its own
//! `[collector.<client>]` section from the hub. What is served is the **stored**
//! (database) section, read live — the hub's loaded `Config` is not consulted, so a change
//! needs no restart (the collector asks every run). A member is copied as stored: the
//! config layer validated it when it was written, so the schema is not duplicated here.

use serde_json::Value;

use crate::api_collect::CollectError;
use crate::deps::Deps;
use crate::error::EngineError;

/// The stored settings for `client`: the `firefox` and `folders` members of the stored
/// `[collector.<client>]` object, as stored — a member is served only when it is an
/// object with at least one key. `None` means nothing to serve — the client has no
/// section, or both members are missing, empty or not objects — and the collector reads
/// that as "use my file".
///
/// # Errors
///
/// [`CollectError::Engine`] when the store fails.
pub async fn settings_for(deps: &Deps, client: &str) -> Result<Option<Value>, CollectError> {
    let sections = deps.store.settings_all().await.map_err(EngineError::from)?;
    let Some((_, collector)) = sections.into_iter().find(|(name, _)| name == "collector") else {
        return Ok(None);
    };
    let Some(entry) = collector.get(client).and_then(Value::as_object) else {
        return Ok(None);
    };
    let mut members = serde_json::Map::new();
    for key in ["firefox", "folders"] {
        if let Some(object) = entry
            .get(key)
            .and_then(Value::as_object)
            .filter(|object| !object.is_empty())
        {
            members.insert(key.to_string(), Value::Object(object.clone()));
        }
    }
    if members.is_empty() {
        return Ok(None);
    }
    Ok(Some(Value::Object(members)))
}
