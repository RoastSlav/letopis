//! Telegram commands, read straight from the Discord slash-command table
//! ([`crate::commands::slash_commands`]): no second table to keep in step. `/name[@bot] words`
//! becomes a [`Command`] with the same option names Discord sends; the last text parameter
//! takes the rest of the line. `setMyCommands` registers the same names and descriptions.

use letopis_core::chat::Command;
use letopis_core::error::ChatError;
use twilight_model::application::command::{
    Command as TableCommand, CommandOption, CommandOptionType,
};

use super::api::BotApi;
use crate::commands::slash_commands;

/// The most characters Telegram takes in one command description.
const DESCRIPTION_LIMIT: usize = 256;
/// The reply to `/start`, the button every Telegram bot chat opens with.
pub const HELLO: &str = "Hi! Send me anything you want kept, or use the commands in the menu.";

/// What a message that starts with `/` turns into.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Slash {
    /// A command of the table.
    Command(Command),
    /// A command whose words do not fit its parameters: the usage line to answer with.
    Usage(String),
    /// `/start`: a short hello.
    Hello,
    /// Not a command of the table (a pasted `/etc/hosts`): an ordinary message.
    Plain,
}

/// The type of one parameter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Text,
    Integer,
    Boolean,
}

#[derive(Debug, Clone)]
struct Param {
    name: String,
    kind: Kind,
    required: bool,
}

#[derive(Debug, Clone)]
struct Spec {
    name: String,
    description: String,
    params: Vec<Param>,
    subs: Vec<(String, Vec<Param>)>,
}

/// The commands the parser knows, built from `slash_commands()`.
#[derive(Debug, Clone)]
pub struct CommandTable {
    specs: Vec<Spec>,
}

impl Default for CommandTable {
    fn default() -> Self {
        Self::new()
    }
}

impl CommandTable {
    /// The table of the current `slash_commands()`.
    #[must_use]
    pub fn new() -> Self {
        Self {
            specs: slash_commands().iter().map(spec_of).collect(),
        }
    }

    /// The `(name, description)` pairs `setMyCommands` takes.
    #[must_use]
    pub fn menu(&self) -> Vec<(String, String)> {
        self.specs
            .iter()
            .map(|s| {
                let description: String = s.description.chars().take(DESCRIPTION_LIMIT).collect();
                (s.name.clone(), description)
            })
            .collect()
    }

    /// Reads a message text that starts with `/`.
    #[must_use]
    pub fn parse(&self, text: &str) -> Slash {
        let text = text.trim();
        let (head, rest) = take_word(text);
        let name = head
            .strip_prefix('/')
            .map(|h| h.split('@').next().unwrap_or(h).to_lowercase());
        let Some(name) = name else {
            return Slash::Plain;
        };
        let Some(spec) = self.specs.iter().find(|s| s.name == name) else {
            return if name == "start" {
                Slash::Hello
            } else {
                Slash::Plain
            };
        };
        let mut options = Vec::new();
        let params = if spec.subs.is_empty() {
            Some(&spec.params)
        } else if rest.is_empty() {
            None
        } else {
            let (word, after) = take_word(rest);
            let Some((sub, params)) = spec.subs.iter().find(|(n, _)| *n == word.to_lowercase())
            else {
                return Slash::Usage(sub_usage(spec));
            };
            options.push((sub.clone(), String::new()));
            return match parse_params(params, after) {
                Some(more) => finish(spec, options, more),
                None => Slash::Usage(usage(&format!("/{} {}", spec.name, sub), params)),
            };
        };
        let Some(params) = params else {
            return finish(spec, options, Vec::new());
        };
        match parse_params(params, rest) {
            Some(more) => finish(spec, options, more),
            None => Slash::Usage(usage(&format!("/{}", spec.name), params)),
        }
    }
}

fn finish(spec: &Spec, mut options: Vec<(String, String)>, more: Vec<(String, String)>) -> Slash {
    options.extend(more);
    Slash::Command(Command {
        name: spec.name.clone(),
        options,
    })
}

/// The first whitespace-delimited word and what follows it (leading space removed).
fn take_word(text: &str) -> (&str, &str) {
    let text = text.trim_start();
    match text.split_once(char::is_whitespace) {
        Some((word, rest)) => (word, rest.trim_start()),
        None => (text, ""),
    }
}

/// The words of `rest` as the parameters, in order; `None` when a required one is missing,
/// a value does not fit its type, or words are left over.
fn parse_params(params: &[Param], rest: &str) -> Option<Vec<(String, String)>> {
    let mut out = Vec::new();
    let mut rest = rest.trim();
    for (i, param) in params.iter().enumerate() {
        if rest.is_empty() {
            if param.required {
                return None;
            }
            break;
        }
        let last = i + 1 == params.len();
        let (word, after) = if last && param.kind == Kind::Text {
            (rest, "")
        } else {
            take_word(rest)
        };
        let value = match param.kind {
            Kind::Text => word.to_string(),
            Kind::Integer => word.parse::<i64>().ok()?.to_string(),
            Kind::Boolean => match word.to_lowercase().as_str() {
                "true" | "yes" => "true".to_string(),
                "false" | "no" => "false".to_string(),
                _ => return None,
            },
        };
        out.push((param.name.clone(), value));
        rest = after;
    }
    rest.is_empty().then_some(out)
}

/// `Usage: <head> <required> [optional]`.
fn usage(head: &str, params: &[Param]) -> String {
    let mut line = format!("Usage: {head}");
    for p in params {
        if p.required {
            line.push_str(&format!(" <{}>", p.name));
        } else {
            line.push_str(&format!(" [{}]", p.name));
        }
    }
    line
}

/// `Usage: /name <sub|sub|…>` for a command whose first word names a subcommand.
fn sub_usage(spec: &Spec) -> String {
    let subs: Vec<&str> = spec.subs.iter().map(|(n, _)| n.as_str()).collect();
    format!("Usage: /{} <{}>", spec.name, subs.join("|"))
}

fn spec_of(command: &TableCommand) -> Spec {
    let (subs, plain): (Vec<_>, Vec<_>) = command
        .options
        .iter()
        .partition(|o| o.kind == CommandOptionType::SubCommand);
    Spec {
        name: command.name.clone(),
        description: command.description.clone(),
        params: plain.into_iter().map(param_of).collect(),
        subs: subs
            .into_iter()
            .map(|s| {
                let params = s.options.iter().flatten().map(param_of).collect();
                (s.name.clone(), params)
            })
            .collect(),
    }
}

fn param_of(option: &CommandOption) -> Param {
    Param {
        name: option.name.clone(),
        kind: match option.kind {
            CommandOptionType::Integer => Kind::Integer,
            CommandOptionType::Boolean => Kind::Boolean,
            _ => Kind::Text,
        },
        required: option.required.unwrap_or(false),
    }
}

/// Telegram's side of the start-up steps that are not polling.
#[derive(Debug, Clone)]
pub struct TelegramChat {
    api: BotApi,
    table: CommandTable,
}

impl TelegramChat {
    /// The start-up steps for `api`.
    #[must_use]
    pub fn new(api: BotApi) -> Self {
        Self {
            api,
            table: CommandTable::new(),
        }
    }

    /// Tells Telegram the command menu (`setMyCommands`), from `slash_commands()`.
    ///
    /// # Errors
    ///
    /// [`ChatError`] when the call fails; the bot works without a menu, so callers log it.
    pub async fn register_commands(&self) -> Result<(), ChatError> {
        self.api.set_my_commands(&self.table.menu()).await
    }

    /// Registers the command menu and logs a failure instead of carrying it: the bot
    /// works without a menu, so a failed registration must never stop the hub.
    pub async fn register_menu(&self) {
        if let Err(e) = self.register_commands().await {
            tracing::warn!(error = %e, "telegram: could not register the command menu");
        }
    }
}
