//! The one config loader: the bootstrap file, the database overlay and the
//! sealed secrets, merged into a validated [`Config`]. A broken database setting never keeps
//! the hub down when an earlier overlay worked: the loader falls back to the last good one.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use letopis_config::{Config, ResolveMode, SecretValues, check_overlay, load_bootstrap_str};
use letopis_core::ports::{KvStore, SecretRepo, SettingsRepo};
use letopis_store::PgStore;
use serde_json::{Map, Value};
use toml::Table;

use crate::error::HubError;
use crate::secret_box::MasterKey;

/// The kv key holding the last overlay that loaded: one JSON object, section by section.
pub const LAST_GOOD_KEY: &str = "settings:last_good";

/// What the loader did, for `/status` and the start-up log.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SettingsReport {
    /// The sections the database overlay supplied.
    pub db_sections: Vec<String>,
    /// Why the last good overlay was used instead of the current one (the first error's text).
    pub fallback: Option<String>,
}

/// A loaded configuration with the store it was read through.
pub struct Loaded {
    /// The validated configuration.
    pub config: Config,
    /// The connected store (migrations applied); the hub reuses it.
    pub store: PgStore,
    /// What the loader did.
    pub report: SettingsReport,
    /// The config file the settings came from.
    pub path: PathBuf,
    /// The decrypted stored secrets; the plugin host hands plugins the ones they declare.
    pub secrets: Arc<SecretValues>,
    /// The sections the configuration was built from: the stored
    /// overlay, or the last good one when the fallback ran. The hub keeps it to
    /// count the settings changes waiting for a restart; it never prints.
    pub sections: Map<String, Value>,
}

/// Loads the configuration: file bootstrap, database connect, stored sections, sealed
/// secrets, then the layered build (env > database > file).
///
/// # Errors
///
/// [`HubError::Config`] when the file or the bootstrap is wrong, or the overlay is wrong and
/// there is no last good one; [`HubError::Database`] when the database cannot be reached;
/// [`HubError::Secret`] when a stored secret cannot be opened (fatal: no fallback);
/// [`HubError::Settings`] when a stored section cannot be read as settings, or both the
/// overlay and the last good one fail.
pub async fn load_config(path: &Path) -> Result<Loaded, HubError> {
    let text = std::fs::read_to_string(path).map_err(|err| letopis_config::ConfigError::Read {
        path: path.display().to_string(),
        message: err.to_string(),
    })?;
    let env: BTreeMap<String, String> = std::env::vars().collect();
    let bootstrap = load_bootstrap_str(&text, &env)?;
    let store = PgStore::connect(bootstrap.database_url.expose()).await?;
    let key = bootstrap
        .master_key
        .as_ref()
        .map(MasterKey::from_secret)
        .transpose()?;
    let secrets = open_all(&store, key.as_ref()).await?;

    let stored: Map<String, Value> = store.settings_all().await?.into_iter().collect();
    let first = match build(&text, &stored, &env, &secrets) {
        Ok(config) => {
            if store.kv_get(LAST_GOOD_KEY).await?.as_ref() != Some(&Value::Object(stored.clone())) {
                store
                    .kv_set(LAST_GOOD_KEY, &Value::Object(stored.clone()))
                    .await?;
            }
            let report = SettingsReport {
                db_sections: stored.keys().cloned().collect(),
                fallback: None,
            };
            return Ok(Loaded {
                config,
                store,
                report,
                path: path.to_path_buf(),
                secrets: Arc::new(secrets),
                sections: stored,
            });
        }
        Err(err) => err,
    };
    // The current overlay failed: retry with the last good one, when there is one.
    let Some(Value::Object(good)) = store.kv_get(LAST_GOOD_KEY).await? else {
        return Err(first);
    };
    match build(&text, &good, &env, &secrets) {
        Ok(config) => {
            let report = SettingsReport {
                db_sections: good.keys().cloned().collect(),
                fallback: Some(first.to_string()),
            };
            Ok(Loaded {
                config,
                store,
                report,
                path: path.to_path_buf(),
                secrets: Arc::new(secrets),
                sections: good,
            })
        }
        Err(second) => Err(HubError::Settings(format!(
            "{first} (the last good settings failed too: {second})"
        ))),
    }
}

/// Reads only the bootstrap and connects, so migrations run even when the stored overlay is
/// broken.
///
/// # Errors
///
/// As [`load_config`], without the overlay and secret errors.
pub async fn migrate_only(path: &Path) -> Result<(), HubError> {
    let text = std::fs::read_to_string(path).map_err(|err| letopis_config::ConfigError::Read {
        path: path.display().to_string(),
        message: err.to_string(),
    })?;
    let env: BTreeMap<String, String> = std::env::vars().collect();
    let bootstrap = load_bootstrap_str(&text, &env)?;
    PgStore::connect(bootstrap.database_url.expose()).await?;
    Ok(())
}

/// Opens every stored secret with `key`. No key and no stored secrets give an empty map;
/// stored secrets without a key are an error.
///
/// # Errors
///
/// [`HubError::Secret`] naming the secret that cannot be opened, or saying the key is not
/// set; [`HubError::Database`] when the store fails.
pub async fn open_all<S: SecretRepo + ?Sized>(
    store: &S,
    key: Option<&MasterKey>,
) -> Result<SecretValues, HubError> {
    let sealed = store.secrets().await?;
    let mut values = SecretValues::new();
    if sealed.is_empty() {
        return Ok(values);
    }
    let Some(key) = key else {
        return Err(HubError::Secret(
            "secrets are stored but [secrets] master_key is not set".to_string(),
        ));
    };
    for secret in &sealed {
        values.insert(secret.name.clone(), key.open(secret)?);
    }
    Ok(values)
}

/// One attempt: the stored sections as an overlay, checked, layered and validated.
fn build(
    file_text: &str,
    sections: &Map<String, Value>,
    env: &BTreeMap<String, String>,
    secrets: &SecretValues,
) -> Result<Config, HubError> {
    let overlay = overlay_table(sections)?;
    check_overlay(&overlay)?;
    Ok(letopis_config::load_layered(
        file_text,
        &overlay,
        env,
        secrets,
        ResolveMode::Strict,
    )?)
}

/// The stored sections as a TOML table. A null or a non-object section is an error naming it.
pub(crate) fn overlay_table(sections: &Map<String, Value>) -> Result<Table, HubError> {
    let mut table = Table::new();
    for (name, value) in sections {
        if !value.is_object() {
            return Err(HubError::Settings(format!(
                "section {name} must be a JSON object"
            )));
        }
        table.insert(name.clone(), to_toml(name, value)?);
    }
    Ok(table)
}

fn to_toml(path: &str, value: &Value) -> Result<toml::Value, HubError> {
    Ok(match value {
        Value::Null => {
            return Err(HubError::Settings(format!(
                "{path}: null cannot be a setting"
            )));
        }
        Value::Bool(flag) => toml::Value::Boolean(*flag),
        Value::Number(number) => match (number.as_i64(), number.as_f64()) {
            (Some(int), _) => toml::Value::Integer(int),
            (None, Some(float)) if !number.is_u64() => toml::Value::Float(float),
            _ => {
                return Err(HubError::Settings(format!(
                    "{path}: the number {number} is out of range"
                )));
            }
        },
        Value::String(text) => toml::Value::String(text.clone()),
        Value::Array(items) => toml::Value::Array(
            items
                .iter()
                .enumerate()
                .map(|(i, item)| to_toml(&format!("{path}[{i}]"), item))
                .collect::<Result<_, _>>()?,
        ),
        Value::Object(map) => {
            let mut table = Table::new();
            for (key, item) in map {
                table.insert(key.clone(), to_toml(&format!("{path}.{key}"), item)?);
            }
            toml::Value::Table(table)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn json_converts_to_toml_with_every_kind() {
        let sections =
            json!({"s": {"a": 1, "b": 1.5, "c": true, "d": "x", "e": [1, 2], "f": {"g": "h"}}});
        let Value::Object(map) = sections else { return };
        let table = overlay_table(&map).unwrap();
        let s = table["s"].as_table().unwrap();
        assert_eq!(s["a"].as_integer(), Some(1));
        assert_eq!(s["b"].as_float(), Some(1.5));
        assert_eq!(s["e"].as_array().map(Vec::len), Some(2));
        assert_eq!(s["f"]["g"].as_str(), Some("h"));
    }

    #[test]
    fn a_null_names_its_section_and_path() {
        let Value::Object(map) = json!({"schedule": {"morning": null}}) else {
            return;
        };
        let err = overlay_table(&map).unwrap_err().to_string();
        assert!(err.contains("schedule.morning"), "{err}");
    }

    #[test]
    fn a_non_object_section_is_refused_by_name() {
        let Value::Object(map) = json!({"schedule": 3}) else {
            return;
        };
        let err = overlay_table(&map).unwrap_err().to_string();
        assert!(err.contains("schedule"), "{err}");
    }
}
