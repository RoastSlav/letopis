//! `letopis settings`: list, get, set, unset, import, history, undo, apply. It reaches
//! the store through the bootstrap only, so it works while the stored overlay is broken. The
//! text comes from `letopis_hub::settings_ops`; this file parses and prints.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::Context;
use clap::Subcommand;
use letopis_hub::secret_box::MasterKey;
use letopis_hub::settings_ops::{self, SettingsCtx};
use letopis_store::PgStore;

/// The name logged with a change made here.
const BY: &str = "cli";

/// What `letopis settings` can do.
#[derive(Debug, Subcommand)]
pub enum SettingsAction {
    /// One line per section with where it comes from: file, db or db+file.
    List,
    /// Show the effective value of a path (or every section) as TOML; secrets show their
    /// reference, never their value.
    Get {
        /// `section.key[.sub]`; leave out for every non-bootstrap section.
        path: Option<String>,
    },
    /// Set a path to a value. The value is read as TOML when it is one (`3`, `true`,
    /// `'["a"]'`), otherwise taken as text (`07:00`).
    Set {
        /// `section.key[.sub]`.
        path: String,
        /// The value.
        value: String,
    },
    /// Remove a stored key; the file's value (if any) shows again.
    Unset {
        /// `section.key[.sub]`.
        path: String,
    },
    /// Store each non-bootstrap section of the config file that has no database row yet.
    Import {
        /// Show what would be stored and write nothing.
        #[arg(long)]
        dry_run: bool,
    },
    /// The latest changes, newest first.
    History {
        /// How many to show.
        #[arg(long, default_value_t = 20)]
        limit: u32,
    },
    /// Undo one change, named by the last 6 or more characters of its id.
    Undo {
        /// The end of the change id, as `history` shows it.
        id: String,
    },
    /// Ask the running hub to restart and use the stored settings.
    Apply,
}

/// The process environment as text; a variable whose name or value is not UTF-8 is left out
/// (`std::env::vars` would panic on it).
pub(crate) fn env_map(
    vars: impl Iterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
) -> BTreeMap<String, String> {
    vars.filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
        .collect()
}

/// What every command that works on the stored settings needs, reached through the bootstrap
/// only.
pub(crate) struct Session {
    store: PgStore,
    file_text: String,
    env: BTreeMap<String, String>,
    key: Option<MasterKey>,
    clock: letopis_hub::clock::SystemClock,
}

impl Session {
    /// Reads the config file and connects to the database it names.
    pub(crate) async fn open(config_path: &str) -> anyhow::Result<Self> {
        let file_text = std::fs::read_to_string(Path::new(config_path))
            .with_context(|| format!("cannot read {config_path}"))?;
        let env = env_map(std::env::vars_os());
        let bootstrap = letopis_config::load_bootstrap_str(&file_text, &env)?;
        let store = PgStore::connect(bootstrap.database_url.expose()).await?;
        let key = bootstrap
            .master_key
            .as_ref()
            .map(MasterKey::from_secret)
            .transpose()?;
        Ok(Self {
            store,
            file_text,
            env,
            key,
            clock: settings_ops::utc_clock(),
        })
    }

    /// The store, for the commands that also read other tables.
    pub(crate) fn store(&self) -> &PgStore {
        &self.store
    }

    /// The context the hub's settings and secret functions take.
    pub(crate) fn ctx(&self) -> SettingsCtx<'_> {
        SettingsCtx {
            store: &self.store,
            file_text: &self.file_text,
            env: &self.env,
            key: self.key.as_ref(),
            clock: &self.clock,
        }
    }
}

#[allow(
    clippy::print_stdout,
    reason = "the CLI prints its results on stdout; that is its job"
)]
/// Runs one `settings` action.
pub async fn run(config_path: &str, action: SettingsAction) -> anyhow::Result<()> {
    let session = Session::open(config_path).await?;
    let ctx = session.ctx();
    let text = match action {
        SettingsAction::List => settings_ops::list(&ctx).await?,
        SettingsAction::Get { path } => settings_ops::get(&ctx, path.as_deref()).await?,
        SettingsAction::Set { path, value } => settings_ops::set(&ctx, &path, &value, BY).await?,
        SettingsAction::Unset { path } => settings_ops::unset(&ctx, &path, BY).await?,
        SettingsAction::Import { dry_run } => settings_ops::import(&ctx, dry_run, "import").await?,
        SettingsAction::History { limit } => settings_ops::history(&ctx, limit).await?,
        SettingsAction::Undo { id } => {
            settings_ops::undo(&ctx, &id, BY, settings_ops::Surface::Cli).await?
        }
        SettingsAction::Apply => settings_ops::apply(&ctx).await?,
    };
    println!("{}", text.trim_end());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn a_non_utf8_variable_is_left_out_instead_of_panicking() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;
        let vars = vec![
            (OsString::from("GOOD"), OsString::from("1")),
            (OsString::from("BAD"), OsString::from_vec(vec![0xff, 0xfe])),
            (OsString::from_vec(vec![0xff]), OsString::from("x")),
        ];
        let map = env_map(vars.into_iter());
        assert_eq!(map.len(), 1);
        assert_eq!(map["GOOD"], "1");
    }

    #[derive(Debug, Parser)]
    struct Wrap {
        #[command(subcommand)]
        action: SettingsAction,
    }

    fn parse(args: &[&str]) -> SettingsAction {
        let mut argv = vec!["settings"];
        argv.extend_from_slice(args);
        Wrap::try_parse_from(argv).unwrap().action
    }

    #[test]
    fn list_and_get_parse() {
        assert!(matches!(parse(&["list"]), SettingsAction::List));
        assert!(matches!(
            parse(&["get", "discord.token"]),
            SettingsAction::Get { path: Some(p) } if p == "discord.token"
        ));
        assert!(matches!(
            parse(&["get"]),
            SettingsAction::Get { path: None }
        ));
    }

    #[test]
    fn set_and_unset_parse() {
        assert!(matches!(
            parse(&["set", "schedule.morning", "07:00"]),
            SettingsAction::Set { path, value } if path == "schedule.morning" && value == "07:00"
        ));
        assert!(matches!(
            parse(&["unset", "schedule.morning"]),
            SettingsAction::Unset { path } if path == "schedule.morning"
        ));
    }

    #[test]
    fn import_history_undo_apply_parse() {
        assert!(matches!(
            parse(&["import", "--dry-run"]),
            SettingsAction::Import { dry_run: true }
        ));
        assert!(matches!(
            parse(&["import"]),
            SettingsAction::Import { dry_run: false }
        ));
        assert!(matches!(
            parse(&["history"]),
            SettingsAction::History { limit: 20 }
        ));
        assert!(matches!(
            parse(&["history", "--limit", "5"]),
            SettingsAction::History { limit: 5 }
        ));
        assert!(
            matches!(parse(&["undo", "abc123"]), SettingsAction::Undo { id } if id == "abc123")
        );
        assert!(matches!(parse(&["apply"]), SettingsAction::Apply));
    }
}
