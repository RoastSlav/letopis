//! The admin read DTOs: what the web's admin pages show, as plain data. No value
//! that could be a secret ever enters one: a literal in a secret field is [`ValueKind::Hidden`]
//! with the fixed text `<literal hidden>`, and the settings change log carries no `before`/
//! `after` JSON (a section can hold a pasted secret).

use crate::api_client::Scope;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fmt;
use uuid::Uuid;

/// The result of a mutating admin operation: [`AdminReply::Done`] carries what the
/// port did, [`AdminReply::Refused`] the plain sentence why it did not. A refusal — a bad
/// path, a failed validation, a literal in a secret field, the trust guard — is an ordinary
/// reply the page shows; only a store or IO failure is `Err`, carrying an
/// [`AdminError`](crate::ports::AdminError).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdminReply<T = String> {
    /// The change went through; `T` says what (typically the changed section's name).
    Done(T),
    /// The change was refused; the text is for the user and never a secret.
    Refused(String),
}

/// What a settings write answered: [`SettingsDone::text`] are the plain
/// words for the user, [`SettingsDone::change`] the change log row the write logged —
/// `None` when nothing was written (an unset of a key that is not stored). The web offers
/// Undo with `change` and never reads the text for the id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsDone {
    /// The words for the user, as the command line prints them.
    pub text: String,
    /// The change log row the write logged; `None` when nothing was written.
    pub change: Option<Uuid>,
}

/// One row of the API clients page: the client as the list shows it,
/// with the time of its latest call. No token ever enters a view: the store
/// keeps only the token's hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientView {
    /// Its unique name: 1–40 characters of `[a-z0-9-]`.
    pub name: String,
    /// Whether it may be shown `Sensitive` items. An untrusted client never is.
    pub trusted: bool,
    /// What it may call.
    pub scopes: BTreeSet<Scope>,
    /// When it was added.
    pub created_at: Timestamp,
    /// When it was revoked; a revoked client's token no longer works.
    pub revoked_at: Option<Timestamp>,
    /// When it last called the API, if it ever did.
    pub last_call: Option<Timestamp>,
}

/// The one-time token of a newly added API client: the name and the
/// token, shown exactly once. `Debug` redacts the token — the reply and the
/// token itself never print it — and there is no `Serialize`, no `Display` and
/// no `PartialEq`: the value exists to be shown and handed to the user once.
#[derive(Clone)]
pub struct NewClientToken {
    /// The client's name.
    pub name: String,
    token: String,
}

impl NewClientToken {
    /// A new client's token for `name`.
    pub fn new(name: impl Into<String>, token: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            token: token.into(),
        }
    }

    /// The token itself: the one time it exists in the clear.
    pub fn expose(&self) -> &str {
        &self.token
    }
}

impl fmt::Debug for NewClientToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NewClientToken")
            .field("name", &self.name)
            .field("token", &"<redacted>")
            .finish()
    }
}

/// One stored secret as the secrets page shows it: the name and the
/// two dates only. No value, nonce or ciphertext ever enters a view: the port
/// maps a [`SealedSecret`](crate::settings::SealedSecret) field by field and
/// drops the rest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretName {
    /// Its name: 1–64 characters of `[a-z0-9_]`.
    pub name: String,
    /// When it was first stored.
    pub created_at: Timestamp,
    /// When it was last stored.
    pub updated_at: Timestamp,
}

/// One plugin's approval state as the plugins page shows it: what the
/// stored approval and the files on disk now say about each other.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginApprovalState {
    /// The stored approval matches the digest of the files on disk now.
    Approved,
    /// No approval is stored.
    NotApproved,
    /// The files changed since the approval; the user must approve again.
    Changed,
    /// The program could not be read; the text is the I/O error kind.
    Unreadable(String),
}

/// One plugin job's last run as the hub parsed the stored kv: the
/// outcome and the time. The web formats `at` in the user's zone; the command
/// line's `list` keeps its own text. A stored run whose `at` does not parse
/// arrives as `None` — a run the pages cannot place in time is no run for them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobRun {
    /// Whether the run ended ok.
    pub ok: bool,
    /// When the run ended, as the hub stored it.
    pub at: Timestamp,
}

/// One manifest job as the plugins page shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginJobView {
    /// The job's name, as the manifest declares it.
    pub name: String,
    /// Minutes between runs, as the manifest declares them.
    pub every_minutes: u32,
    /// The last run, as the hub parsed the stored kv; `None` when the job never
    /// ran or its stored time does not parse.
    pub last: Option<JobRun>,
}

/// One plugin as the plugins page shows it. A directory that is not a
/// usable plugin arrives as a `problem` entry: no version, no approval, the
/// problem text instead of the rest, and the stored `enabled` as it is — an
/// enabled plugin that has become unusable still shows its Disable button. Every manifest string is third-party text: the
/// page escapes it like any other value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginView {
    /// Its name: the directory name, equal to the manifest name.
    pub name: String,
    /// Its manifest version; `None` for a [`PluginView`] with a problem.
    pub version: Option<String>,
    /// Whether it is enabled: the stored `plugins.<name>.enabled`, else the
    /// file's; false for a problem entry.
    pub enabled: bool,
    /// Its approval state.
    pub approval: PluginApprovalState,
    /// Its declared secrets in manifest order, each with whether it is stored.
    pub secrets: Vec<(String, bool)>,
    /// The network hosts it declares.
    pub network: Vec<String>,
    /// Its manifest jobs with their last runs.
    pub jobs: Vec<PluginJobView>,
    /// The problem text of a skipped directory: `skipped: <reason>`.
    pub problem: Option<String>,
}

/// One plugin's declared contents as the review page shows it:
/// what the user reads before approving exactly this digest. Every string
/// is third-party manifest text (plus the program's path): the page escapes
/// it like any other value and none of it reaches a title. The plugin's own
/// name is the one string that reaches an attribute — the review link's href
/// and the action forms' hidden field — and it is checked against
/// `[a-z0-9-]{1,40}` before it is used.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginPreview {
    /// Its name, as the manifest declares it.
    pub name: String,
    /// Its manifest version.
    pub version: String,
    /// One line about the plugin, as the manifest declares it.
    pub description: String,
    /// The program's path, as its `display()` text.
    pub program: String,
    /// The whole command as argv items, the first being the program: the
    /// arguments decide what the program does with its secrets, and the digest
    /// covers them, so the review shows every one — the page lists them one per
    /// item, never joined, so a space inside an argument cannot mislead.
    pub command: Vec<String>,
    /// Whether the manifest says its data is sensitive.
    pub sensitive: bool,
    /// The secret names it declares.
    pub secrets: Vec<String>,
    /// The network hosts it declares.
    pub network: Vec<String>,
    /// Its declared jobs with their intervals — the intervals decide when the
    /// program runs, so the review shows them with the names.
    pub jobs: Vec<PluginJobView>,
    /// Its tool names.
    pub tools: Vec<String>,
    /// Its command names.
    pub commands: Vec<String>,
    /// The SHA-256 digest the approval covers: the manifest and the program
    /// as they are on disk now.
    pub digest: String,
}

/// One provider on the trust page: its live state from the models
/// port merged with its settings fields. `api_key` and `binary` are never read,
/// and `host` is the base URL's host with any userinfo dropped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderView {
    /// Its configured name.
    pub name: String,
    /// Whether it is usable right now.
    pub up: bool,
    /// Whether sensitive requests may reach it.
    pub trusted: bool,
    /// Why not, when it isn't ("unreachable", "out of quota until 14:00").
    pub detail: Option<String>,
    /// Its settings `local`, false when the setting is absent.
    pub local: bool,
    /// The host of its settings `base_url`, userinfo dropped; `None` when absent.
    pub host: Option<String>,
    /// Its settings `model`, when set.
    pub model: Option<String>,
}

/// One settings section as the user sees it: where it comes from, whether it is bootstrap,
/// and its keys.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SectionView {
    /// The section's name (a top-level TOML table).
    pub name: String,
    /// Where the section's keys come from.
    pub source: SectionSource,
    /// Whether the section is bootstrap (file only).
    pub bootstrap: BootstrapKind,
    /// Its keys, sorted by path; empty for a [`BootstrapKind::Whole`] section.
    pub keys: Vec<KeyView>,
}

/// Where a section's keys come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SectionSource {
    /// Only in the config file.
    File,
    /// Only in the database.
    Db,
    /// In the config file and in the database.
    DbAndFile,
}

/// How much of a section is bootstrap (file only).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BootstrapKind {
    /// No bootstrap keys.
    No,
    /// Some of its keys are bootstrap.
    Partly,
    /// The whole section is bootstrap.
    Whole,
}

/// One key of a section, as the user sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyView {
    /// The dotted path from the table root, e.g. `providers.main.model`.
    pub path: String,
    /// The value's text: strings without quotes, other values as TOML writes them;
    /// [`ValueKind::Hidden`] keys carry the fixed text `<literal hidden>`.
    pub value: String,
    /// Whether the value is plain, a reference or a hidden secret literal.
    pub kind: ValueKind,
    /// The layer that decides the effective value.
    pub layer: KeyLayer,
    /// The value's type, for the page's control and its type name.
    pub ty: ValueType,
    /// The scalar items of a [`ValueType::List`] as text (strings without quotes, the rest
    /// as TOML writes them); empty for every other type.
    pub items: Vec<String>,
}

/// The type of a settings value: what the value is, so the page can show it
/// right and the page can offer the right control for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ValueType {
    /// A TOML boolean.
    Bool,
    /// An integer or a float.
    Number,
    /// A string.
    Text,
    /// An array whose items are all strings, numbers or booleans.
    List,
    /// An array holding a table, a nested array or a datetime, or a datetime leaf.
    Complex,
}

/// What a key's value is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ValueKind {
    /// An ordinary value, shown as text.
    Plain,
    /// A `secret:`/`env:`/`file:` reference (what `is_reference` says); shown as text,
    /// it is not a secret.
    Reference,
    /// A literal in a secret field: the value is the fixed text `<literal hidden>`.
    Hidden,
}

/// The layer that decides a key's effective value (env > database > file).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum KeyLayer {
    /// The process environment overrides it.
    Env,
    /// The stored section decides it.
    Db,
    /// The config file decides it.
    File,
}

/// One logged settings change, as the web shows it: who changed which section, nothing more.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingsChangeView {
    /// The full change id, simple hex.
    pub id: String,
    /// Its last 8 characters.
    pub short_id: String,
    /// When.
    pub at: Timestamp,
    /// Who changed it.
    pub by: String,
    /// The top-level section changed.
    pub section: String,
    /// What the change was.
    pub kind: ChangeKind,
}

/// What a settings change was.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    /// A section was written.
    Set,
    /// A section was removed.
    Unset,
    /// An undo of another change, by its short id.
    UndoOf {
        /// The undone change's short id (last 8 characters).
        short_id: String,
    },
}

/// One line of a settings change's diff: what the change did to one
/// leaf of its section. The values are the leaf's compact TOML text — strings
/// with quotes — cut to 120 characters with `…`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffLine {
    /// A leaf the change added, with its value.
    Added {
        /// The leaf's dotted path from the table root, e.g. `providers.main.model`.
        path: String,
        /// The added value's text.
        value: String,
    },
    /// A leaf the change removed, with its value.
    Removed {
        /// The leaf's dotted path from the table root.
        path: String,
        /// The removed value's text.
        value: String,
    },
    /// A leaf the change changed, from one value to the other.
    Changed {
        /// The leaf's dotted path from the table root.
        path: String,
        /// The value before the change.
        from: String,
        /// The value after the change.
        to: String,
    },
}

/// The diff lines of one logged settings change, built in the hub
/// from the stored `before`/`after` with secrets masked: a literal in a secret
/// field is `<literal hidden>` on both sides, so a literal-to-literal change
/// shows no line for it. The raw JSON never crosses the port.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingsChangeDiff {
    /// The full change id, simple hex.
    pub id: String,
    /// What the change did, sorted by path; empty when the change changed
    /// nothing visible (both sides read `<literal hidden>`, or the section could
    /// not be converted to TOML).
    pub lines: Vec<DiffLine>,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A section view with one key of every kind, for the round-trip test.
    fn a_section_view() -> SectionView {
        SectionView {
            name: "providers".into(),
            source: SectionSource::DbAndFile,
            bootstrap: BootstrapKind::Partly,
            keys: vec![KeyView {
                path: "providers.main.api_key".into(),
                value: "<literal hidden>".into(),
                kind: ValueKind::Hidden,
                layer: KeyLayer::File,
                ty: ValueType::Text,
                items: Vec::new(),
            }],
        }
    }

    #[test]
    fn a_section_view_round_trips_through_json() {
        let view = a_section_view();
        let json = serde_json::to_string(&view).unwrap();
        let back: SectionView = serde_json::from_str(&json).unwrap();
        assert_eq!(back, view);
    }

    #[test]
    fn a_change_view_serialises_without_before_or_after() {
        for kind in [
            ChangeKind::Set,
            ChangeKind::Unset,
            ChangeKind::UndoOf {
                short_id: "1234abcd".into(),
            },
        ] {
            let view = SettingsChangeView {
                id: "018f0000-0000-7000-8000-000000000000".into(),
                short_id: "00000000".into(),
                at: Timestamp::UNIX_EPOCH,
                by: "discord".into(),
                section: "schedule".into(),
                kind,
            };
            let json: serde_json::Value = serde_json::to_value(&view).unwrap();
            let fields = json.as_object().unwrap();
            assert!(!fields.contains_key("before"), "{json}");
            assert!(!fields.contains_key("after"), "{json}");
        }
    }

    #[test]
    fn undo_of_serialises_snake_case() {
        let json = serde_json::to_string(&ChangeKind::UndoOf {
            short_id: "1234abcd".into(),
        })
        .unwrap();
        assert_eq!(json, r#"{"undo_of":{"short_id":"1234abcd"}}"#);
    }

    #[test]
    fn section_source_value_and_layer_serialise_snake_case() {
        assert_eq!(
            serde_json::to_string(&ValueKind::Plain).unwrap(),
            "\"plain\""
        );
        assert_eq!(
            serde_json::to_string(&ValueKind::Reference).unwrap(),
            "\"reference\""
        );
        assert_eq!(serde_json::to_string(&KeyLayer::Db).unwrap(), "\"db\"");
        assert_eq!(
            serde_json::to_string(&SectionSource::DbAndFile).unwrap(),
            "\"db_and_file\""
        );
    }

    /// a reply compares by value and prints with `Debug`; the two
    /// variants are never equal to each other.
    #[test]
    fn admin_reply_is_comparable_and_debug_prints() {
        let done = AdminReply::Done("providers".to_string());
        assert_eq!(done, AdminReply::Done("providers".to_string()));
        assert_ne!(done, AdminReply::Refused("no".to_string()));
        let printed = format!("{done:?}");
        assert!(printed.contains("Done"), "{printed}");
        assert!(printed.contains("providers"), "{printed}");
    }

    /// the diff DTOs round-trip through JSON, and the change diff
    /// carries no `before`/`after` key of its own.
    #[test]
    fn a_change_diff_round_trips_through_json() {
        let diff = SettingsChangeDiff {
            id: "018f0000000070008000000000000000".into(),
            lines: vec![
                DiffLine::Added {
                    path: "general.name".into(),
                    value: "\"letopis\"".into(),
                },
                DiffLine::Changed {
                    path: "general.time_zone".into(),
                    from: "\"UTC\"".into(),
                    to: "\"Europe/Sofia\"".into(),
                },
            ],
        };
        let json = serde_json::to_string(&diff).unwrap();
        let back: SettingsChangeDiff = serde_json::from_str(&json).unwrap();
        assert_eq!(back, diff);
        let fields: serde_json::Value = serde_json::from_str(&json).unwrap();
        let fields = fields.as_object().unwrap();
        assert!(!fields.contains_key("before"), "{json}");
        assert!(!fields.contains_key("after"), "{json}");
    }

    /// every [`ValueType`] serialises as its lowercase name.
    #[test]
    fn value_type_serialises_snake_case() {
        assert_eq!(serde_json::to_string(&ValueType::Bool).unwrap(), "\"bool\"");
        assert_eq!(
            serde_json::to_string(&ValueType::Number).unwrap(),
            "\"number\""
        );
        assert_eq!(serde_json::to_string(&ValueType::Text).unwrap(), "\"text\"");
        assert_eq!(serde_json::to_string(&ValueType::List).unwrap(), "\"list\"");
        assert_eq!(
            serde_json::to_string(&ValueType::Complex).unwrap(),
            "\"complex\""
        );
    }
}
