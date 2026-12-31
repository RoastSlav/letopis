//! The `plugin.toml` manifest: parsing and validation with field paths.

use std::collections::BTreeMap;

use serde::Deserialize;

use crate::protocol::PROTOCOL_VERSION;

/// Smallest allowed job interval, in minutes.
pub const MIN_JOB_MINUTES: u32 = 15;

/// Why a manifest was refused.
#[derive(Debug, thiserror::Error, PartialEq)]
pub enum ManifestError {
    /// The TOML is malformed, has an unknown key or a wrong type (toml's message names the key).
    #[error("manifest parse error: {0}")]
    Parse(String),
    /// A value is not allowed; `path` is the dotted field path.
    #[error("manifest field `{path}`: {message}")]
    Invalid {
        /// Dotted path such as `jobs[0].every_minutes`.
        path: String,
        /// What is wrong.
        message: String,
    },
}

/// A declared job.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobSpec {
    /// The job's name.
    pub name: String,
    /// Minutes between runs (at least 15).
    pub every_minutes: u32,
    /// What the job does.
    pub description: String,
}

/// A declared read-only tool.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolSpec {
    /// The tool's name.
    pub name: String,
    /// What the tool does.
    pub description: String,
    /// Parameter name to description.
    #[serde(default)]
    pub params: BTreeMap<String, String>,
}

/// A declared chat command.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommandSpec {
    /// The command's name.
    pub name: String,
    /// How to type it.
    pub usage: String,
    /// What it does.
    pub description: String,
}

/// A parsed, validated manifest.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    /// `[a-z0-9-]{1,40}`.
    pub name: String,
    /// The plugin's version.
    pub version: String,
    /// One line about the plugin.
    pub description: String,
    /// Protocol version; must be 1.
    pub protocol: u32,
    /// argv, the first item relative to the plugin directory.
    pub command: Vec<String>,
    /// Whether its data is sensitive.
    #[serde(default)]
    pub sensitive: bool,
    /// Secret names it needs (`[a-z0-9_]{1,64}`).
    #[serde(default)]
    pub secrets: Vec<String>,
    /// Hosts it talks to (declared and shown, not enforced).
    #[serde(default)]
    pub network: Vec<String>,
    /// Scheduled jobs.
    #[serde(default)]
    pub jobs: Vec<JobSpec>,
    /// Read-only tools.
    #[serde(default)]
    pub tools: Vec<ToolSpec>,
    /// Chat commands.
    #[serde(default)]
    pub commands: Vec<CommandSpec>,
}

fn invalid(path: impl Into<String>, message: impl Into<String>) -> ManifestError {
    ManifestError::Invalid {
        path: path.into(),
        message: message.into(),
    }
}

/// `[a-z0-9]` first, then `[a-z0-9]` or `extra`; at most `max` characters.
fn name_ok(s: &str, max: usize, extras: &[char]) -> bool {
    let mut chars = s.chars();
    let first_ok = chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
    first_ok
        && s.chars().count() <= max
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || extras.contains(&c))
}

fn check_names<'a>(kind: &str, names: impl Iterator<Item = &'a str>) -> Result<(), ManifestError> {
    let mut seen = std::collections::BTreeSet::new();
    for (i, n) in names.enumerate() {
        let path = if kind == "secrets" {
            format!("secrets[{i}]")
        } else {
            format!("{kind}[{i}].name")
        };
        let (max, extras): (usize, &[char]) = if kind == "secrets" {
            (64, &['_'])
        } else {
            (40, &['_', '-'])
        };
        if !name_ok(n, max, extras) {
            return Err(invalid(
                path,
                format!(
                    "must be 1-{max} characters of a-z, 0-9 and {extras:?}, starting with a-z or 0-9"
                ),
            ));
        }
        if !seen.insert(n) {
            return Err(invalid(path, format!("duplicate name `{n}`")));
        }
    }
    Ok(())
}

impl Manifest {
    /// Parse and validate a `plugin.toml` text.
    pub fn parse(text: &str) -> Result<Self, ManifestError> {
        let m: Manifest = toml::from_str(text).map_err(|e| ManifestError::Parse(e.to_string()))?;
        m.validate()?;
        Ok(m)
    }

    fn validate(&self) -> Result<(), ManifestError> {
        if !name_ok(&self.name, 40, &['-']) {
            return Err(invalid(
                "name",
                "must be 1-40 characters of a-z, 0-9 and '-', starting with a-z or 0-9",
            ));
        }
        if self.protocol != PROTOCOL_VERSION {
            return Err(invalid("protocol", format!("must be {PROTOCOL_VERSION}")));
        }
        if self.command.first().is_none_or(|c| c.is_empty()) {
            return Err(invalid("command[0]", "the command needs a program"));
        }
        check_names("secrets", self.secrets.iter().map(String::as_str))?;
        check_names("jobs", self.jobs.iter().map(|j| j.name.as_str()))?;
        check_names("tools", self.tools.iter().map(|t| t.name.as_str()))?;
        check_names("commands", self.commands.iter().map(|c| c.name.as_str()))?;
        for (i, j) in self.jobs.iter().enumerate() {
            if j.every_minutes < MIN_JOB_MINUTES {
                return Err(invalid(
                    format!("jobs[{i}].every_minutes"),
                    format!("must be at least {MIN_JOB_MINUTES}"),
                ));
            }
        }
        Ok(())
    }
}
