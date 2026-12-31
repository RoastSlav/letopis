//! `letopis web`: init, reset, sessions, revoke. The text comes from
//! `letopis_hub::web_ops`; this file parses, reads the password and prints. The
//! password is passed to the hub function and dropped; it is never printed.

use std::io::IsTerminal;

use anyhow::{Context, bail};
use clap::Subcommand;
use letopis_hub::web_ops::{self, PasswordParams};

use crate::secret_cmd;
use crate::settings_cmd::Session;

/// What `letopis web` can do.
#[derive(Debug, Subcommand)]
pub enum WebAction {
    /// Set the web login up: a fresh password, an authenticator seed and eight
    /// recovery codes, printed once. Needs a master key.
    Init,
    /// Replace the password, the seed and the recovery codes, and end every
    /// web session.
    Reset,
    /// List the web sessions by id prefix — never a full session id — and how
    /// many recovery codes are left.
    Sessions,
    /// End web sessions: by id prefix, or every one with `--all`.
    Revoke {
        /// The start of a session id, as `sessions` shows it.
        #[arg(required_unless_present = "all", conflicts_with = "all")]
        prefix: Option<String>,
        /// End every web session.
        #[arg(long)]
        all: bool,
    },
}

/// The two typed passwords must match; the refusal holds neither password.
fn confirm(first: String, second: String) -> anyhow::Result<String> {
    if first != second {
        bail!("the two passwords differ; nothing changed");
    }
    Ok(first)
}

/// The password for init and reset. Piped stdin: one line through
/// [`secret_cmd::read_value`]. On a terminal: two hidden lines, asked one after
/// the other, refused when they differ. The prompt name is `web password`.
#[allow(
    clippy::print_stderr,
    reason = "the prompts go to stderr so stdout stays clean"
)]
fn read_password() -> anyhow::Result<String> {
    let stdin = std::io::stdin();
    if stdin.is_terminal() {
        eprint!("web password: ");
        let first =
            rpassword::read_password().context("cannot read the password from the terminal")?;
        eprint!("web password again: ");
        let second =
            rpassword::read_password().context("cannot read the password from the terminal")?;
        confirm(first, second)
    } else {
        secret_cmd::read_value(stdin.lock(), false, "web password")
    }
}

#[allow(
    clippy::print_stdout,
    reason = "the CLI prints its results on stdout; that is its job"
)]
/// Runs one `web` action.
pub async fn run(config_path: &str, action: WebAction) -> anyhow::Result<()> {
    let session = Session::open(config_path).await?;
    let text = match action {
        WebAction::Init | WebAction::Reset => {
            let password = read_password()?;
            let ctx = session.ctx();
            let params = PasswordParams::default();
            if matches!(action, WebAction::Init) {
                web_ops::init(session.store(), ctx.key, ctx.clock, &params, &password).await?
            } else {
                web_ops::reset(session.store(), ctx.key, ctx.clock, &params, &password).await?
            }
        }
        WebAction::Sessions => {
            let ctx = session.ctx();
            web_ops::sessions(session.store(), ctx.clock).await?
        }
        WebAction::Revoke { prefix, all } => {
            if all {
                web_ops::revoke_all(session.store()).await?
            } else {
                web_ops::revoke(session.store(), prefix.as_deref().unwrap_or("")).await?
            }
        }
    };
    println!("{}", text.trim_end());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Debug, Parser)]
    struct Wrap {
        #[command(subcommand)]
        action: WebAction,
    }

    fn parse(args: &[&str]) -> WebAction {
        let mut argv = vec!["web"];
        argv.extend_from_slice(args);
        Wrap::try_parse_from(argv).unwrap().action
    }

    #[test]
    fn the_actions_parse() {
        assert!(matches!(parse(&["init"]), WebAction::Init));
        assert!(matches!(parse(&["reset"]), WebAction::Reset));
        assert!(matches!(parse(&["sessions"]), WebAction::Sessions));
        assert!(matches!(
            parse(&["revoke", "abc123"]),
            WebAction::Revoke { prefix, all: false } if prefix.as_deref() == Some("abc123")
        ));
        assert!(matches!(
            parse(&["revoke", "--all"]),
            WebAction::Revoke {
                prefix: None,
                all: true
            }
        ));
    }

    #[test]
    fn revoke_with_neither_or_both_is_a_clap_error() {
        assert!(Wrap::try_parse_from(["web", "revoke"]).is_err());
        assert!(Wrap::try_parse_from(["web", "revoke", "abc123", "--all"]).is_err());
    }

    #[test]
    fn two_different_passwords_are_refused_without_echo() {
        let err = confirm("first-secret".to_string(), "second-secret".to_string())
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("the two passwords differ; nothing changed"),
            "{err}"
        );
        assert!(!err.contains("first-secret"), "{err}");
        assert!(!err.contains("second-secret"), "{err}");
    }

    #[test]
    fn equal_passwords_pass() {
        let same = "correct horse battery staple";
        assert_eq!(confirm(same.to_string(), same.to_string()).unwrap(), same);
    }
}
