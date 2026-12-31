//! `letopis secret`: init-key, set, list, rm. The text comes from
//! `letopis_hub::secret_ops`; this file parses, reads the value and prints. A value comes only
//! from stdin and is never printed.

use std::io::{IsTerminal, Read};
use std::path::Path;

use anyhow::{Context, bail};
use clap::Subcommand;
use letopis_core::settings::SealedSecret;
use letopis_hub::secret_ops;

use crate::settings_cmd::Session;

/// What `letopis secret` can do.
#[derive(Debug, Subcommand)]
pub enum SecretAction {
    /// Create the master key file (64 hex characters, owner-readable only) and print the
    /// `[secrets]` lines to add to the config file. Needs no database.
    InitKey {
        /// Where to write the key; the directory must exist and the file must not.
        path: String,
    },
    /// Store a secret. The value comes from stdin: piped input is read whole (a multi-line key
    /// is fine); on a terminal you are asked for one hidden line.
    Set {
        /// The secret's name: `a-z`, `0-9` and `_`, up to 64 characters.
        name: String,
    },
    /// List the stored secret names and when they were last stored; never values.
    List,
    /// Delete a secret; refused while the config still refers to it as `secret:<name>`.
    Rm {
        /// The secret's name.
        name: String,
        /// Delete it even though something refers to it.
        #[arg(long)]
        force: bool,
    },
}

/// Reads the value of a secret. Piped input is read to the end and one trailing newline is
/// dropped; on a terminal the prompt goes to stderr and one line is read without echo. An
/// empty value is refused.
pub(crate) fn read_value(
    mut input: impl Read,
    is_terminal: bool,
    name: &str,
) -> anyhow::Result<String> {
    let value = if is_terminal {
        prompt(name)?
    } else {
        let mut text = String::new();
        input
            .read_to_string(&mut text)
            .context("the value on stdin is not valid UTF-8 text")?;
        if let Some(rest) = text.strip_suffix('\n') {
            text = rest.strip_suffix('\r').unwrap_or(rest).to_string();
        }
        text
    };
    if value.is_empty() {
        bail!("the value is empty; nothing stored");
    }
    Ok(value)
}

#[allow(
    clippy::print_stderr,
    reason = "the prompt goes to stderr so stdout stays clean"
)]
fn prompt(name: &str) -> anyhow::Result<String> {
    eprint!("value for {name}: ");
    rpassword::read_password().context("cannot read the value from the terminal")
}

#[allow(
    clippy::print_stdout,
    reason = "the CLI prints its results on stdout; that is its job"
)]
/// Runs one `secret` action.
pub async fn run(config_path: &str, action: SecretAction) -> anyhow::Result<()> {
    let text = match action {
        SecretAction::InitKey { path } => secret_ops::init_key(Path::new(&path))?,
        SecretAction::Set { name } => {
            SealedSecret::valid_name(&name)?;
            let session = Session::open(config_path).await?;
            let ctx = session.ctx();
            secret_ops::require_key(&ctx)?;
            let stdin = std::io::stdin();
            let terminal = stdin.is_terminal();
            let value = read_value(stdin.lock(), terminal, &name)?;
            secret_ops::set(&ctx, &name, &value).await?
        }
        SecretAction::List => secret_ops::list(&Session::open(config_path).await?.ctx()).await?,
        SecretAction::Rm { name, force } => {
            secret_ops::rm(&Session::open(config_path).await?.ctx(), &name, force).await?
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
        action: SecretAction,
    }

    fn parse(args: &[&str]) -> SecretAction {
        let mut argv = vec!["secret"];
        argv.extend_from_slice(args);
        Wrap::try_parse_from(argv).unwrap().action
    }

    #[test]
    fn the_actions_parse() {
        assert!(matches!(
            parse(&["init-key", "/k"]),
            SecretAction::InitKey { path } if path == "/k"
        ));
        assert!(matches!(
            parse(&["set", "discord_token"]),
            SecretAction::Set { name } if name == "discord_token"
        ));
        assert!(matches!(parse(&["list"]), SecretAction::List));
        assert!(matches!(
            parse(&["rm", "x"]),
            SecretAction::Rm { name, force: false } if name == "x"
        ));
        assert!(matches!(
            parse(&["rm", "x", "--force"]),
            SecretAction::Rm { force: true, .. }
        ));
    }

    #[test]
    fn piped_input_keeps_inner_newlines_and_drops_one_trailing_one() {
        let pem = "-----BEGIN KEY-----\nAAAA\n-----END KEY-----";
        let got = read_value(format!("{pem}\n").as_bytes(), false, "k").unwrap();
        assert_eq!(got, pem);
        let got = read_value(format!("{pem}\n\n").as_bytes(), false, "k").unwrap();
        assert_eq!(got, format!("{pem}\n"));
        assert_eq!(read_value(&b"one\r\n"[..], false, "k").unwrap(), "one");
    }

    #[test]
    fn an_empty_value_is_refused_and_the_error_holds_no_value() {
        let err = read_value(&b"\n"[..], false, "k").unwrap_err().to_string();
        assert!(err.contains("empty"), "{err}");
        let err = read_value(&[0xff, 0xfe][..], false, "k").unwrap_err();
        assert!(!format!("{err:#}").contains("xff"));
    }
}
