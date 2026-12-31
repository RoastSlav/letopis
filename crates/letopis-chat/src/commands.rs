//! The bot's slash commands: registered with Discord as globals on
//! every start. Registration is idempotent — Discord keeps commands that did
//! not change, so running it at each ready is cheap.

use twilight_model::application::command::{
    Command, CommandOption, CommandOptionType, CommandType,
};
use twilight_util::builder::command::{CommandBuilder, IntegerBuilder};

/// The commands Bayun answers with: `status`, `undo`, `preferences`,
/// `forget <n>`, `proposals`, `quality`, `tests` (with its
/// `remove <n>` subcommand), `eval` (the golden-set run), `page`
/// (with its optional `name` and `archive <name>` subcommand), `settings`
/// (`show [section]`, `set key value`, `history`, `undo id`, `apply`), `trust`,
/// `untrust` and `sensitivity` (with its optional `n` and `level`).
pub fn slash_commands() -> Vec<Command> {
    vec![
        CommandBuilder::new(
            "status",
            "How much I've stored, and what's waiting for the model",
            CommandType::ChatInput,
        )
        .build(),
        CommandBuilder::new("undo", "Undo my newest change", CommandType::ChatInput).build(),
        CommandBuilder::new(
            "preferences",
            "What you've taught me about organising things",
            CommandType::ChatInput,
        )
        .build(),
        CommandBuilder::new(
            "forget",
            "Forget one of the preferences you taught me",
            CommandType::ChatInput,
        )
        .option(
            IntegerBuilder::new("n", "The number shown by /preferences")
                .required(true)
                .build(),
        )
        .build(),
        CommandBuilder::new(
            "proposals",
            "The proposals waiting for your decision",
            CommandType::ChatInput,
        )
        .build(),
        CommandBuilder::new(
            "quality",
            "What happened to what I filed: the correction table",
            CommandType::ChatInput,
        )
        .build(),
        CommandBuilder::new(
            "tests",
            "The golden test cases your corrections saved",
            CommandType::ChatInput,
        )
        .option(tests_remove())
        .build(),
        CommandBuilder::new(
            "eval",
            "Run the golden test set against the quick pass",
            CommandType::ChatInput,
        )
        .build(),
        CommandBuilder::new(
            "page",
            "The pages I keep: you, the people in your life, and what waits on what",
            CommandType::ChatInput,
        )
        .option(page_show())
        .option(page_archive())
        .build(),
        CommandBuilder::new(
            "settings",
            "Read and change my settings (secrets are set on the server)",
            CommandType::ChatInput,
        )
        .option(subcommand(
            "show",
            "Show a section, or list the sections",
            vec![text_option("section", "The section's name", false)],
        ))
        .option(subcommand(
            "set",
            "Change one setting",
            vec![
                text_option("key", "The setting, like schedule.morning", true),
                text_option("value", "The new value", true),
            ],
        ))
        .option(subcommand("history", "The latest settings changes", vec![]))
        .option(subcommand(
            "undo",
            "Undo one settings change",
            vec![text_option(
                "id",
                "The end of the change id from history",
                true,
            )],
        ))
        .option(subcommand(
            "apply",
            "Restart me so the changed settings take effect",
            vec![],
        ))
        .build(),
        CommandBuilder::new(
            "trust",
            "Let a model receive sensitive personal data (asks for confirmation)",
            CommandType::ChatInput,
        )
        .option(text_option("provider", "The provider's name", true))
        .option(boolean_option(
            "confirm",
            "True to confirm: it may then receive health, money and identity data",
            true,
        ))
        .build(),
        CommandBuilder::new(
            "untrust",
            "Stop sending sensitive personal data to a model",
            CommandType::ChatInput,
        )
        .option(text_option("provider", "The provider's name", true))
        .build(),
        CommandBuilder::new(
            "sensitivity",
            "The items marked sensitive, and how to lower one",
            CommandType::ChatInput,
        )
        .option(
            IntegerBuilder::new("n", "The number shown by /sensitivity")
                .required(false)
                .build(),
        )
        .option(text_option("level", "The stored level name: normal", false))
        .build(),
    ]
}

/// A true/false parameter of a command.
fn boolean_option(name: &str, description: &str, required: bool) -> CommandOption {
    CommandOption {
        kind: CommandOptionType::Boolean,
        ..text_option(name, description, required)
    }
}

/// A subcommand with the given parameters. Built by hand — the builders have no
/// subcommand yet, like [`tests_remove`].
fn subcommand(name: &str, description: &str, options: Vec<CommandOption>) -> CommandOption {
    CommandOption {
        autocomplete: None,
        channel_types: None,
        choices: None,
        description: description.to_string(),
        description_localizations: None,
        file_types: None,
        kind: CommandOptionType::SubCommand,
        max_length: None,
        max_value: None,
        min_length: None,
        min_value: None,
        name: name.to_string(),
        name_localizations: None,
        options: Some(options),
        required: None,
    }
}

/// A text parameter of a subcommand.
fn text_option(name: &str, description: &str, required: bool) -> CommandOption {
    CommandOption {
        kind: CommandOptionType::String,
        required: required.then_some(true),
        options: None,
        ..subcommand(name, description, Vec::new())
    }
}

/// The `remove` subcommand of `/tests`: `/tests remove <n>` deletes the
/// n-th case. Built by hand — the builders have no subcommand yet.
fn tests_remove() -> CommandOption {
    CommandOption {
        autocomplete: None,
        channel_types: None,
        choices: None,
        description: "Delete one saved test case".to_string(),
        description_localizations: None,
        file_types: None,
        kind: CommandOptionType::SubCommand,
        max_length: None,
        max_value: None,
        min_length: None,
        min_value: None,
        name: "remove".to_string(),
        name_localizations: None,
        options: Some(vec![CommandOption {
            autocomplete: None,
            channel_types: None,
            choices: None,
            description: "The number shown by /tests".to_string(),
            description_localizations: None,
            file_types: None,
            kind: CommandOptionType::Integer,
            max_length: None,
            max_value: None,
            min_length: None,
            min_value: None,
            name: "n".to_string(),
            name_localizations: None,
            options: None,
            required: Some(true),
        }]),
        required: None,
    }
}

/// The `show` subcommand of `/page`: `/page show <name>` shows the named
/// page; `/page show` without a name lists them. Built by hand — the builders have
/// no subcommand yet, like [`tests_remove`].
fn page_show() -> CommandOption {
    CommandOption {
        autocomplete: None,
        channel_types: None,
        choices: None,
        description: "Show a page, or list them".to_string(),
        description_localizations: None,
        file_types: None,
        kind: CommandOptionType::SubCommand,
        max_length: None,
        max_value: None,
        min_length: None,
        min_value: None,
        name: "show".to_string(),
        name_localizations: None,
        options: Some(vec![CommandOption {
            autocomplete: None,
            channel_types: None,
            choices: None,
            description: "The page's name, question or person".to_string(),
            description_localizations: None,
            file_types: None,
            kind: CommandOptionType::String,
            max_length: None,
            max_value: None,
            min_length: None,
            min_value: None,
            name: "name".to_string(),
            name_localizations: None,
            options: None,
            required: None,
        }]),
        required: None,
    }
}

/// The `archive` subcommand of `/page`: `/page archive <name>` archives the
/// named page, undoable. Built by hand — the builders have no subcommand yet, like
/// [`tests_remove`].
fn page_archive() -> CommandOption {
    CommandOption {
        autocomplete: None,
        channel_types: None,
        choices: None,
        description: "Archive a page (undoable)".to_string(),
        description_localizations: None,
        file_types: None,
        kind: CommandOptionType::SubCommand,
        max_length: None,
        max_value: None,
        min_length: None,
        min_value: None,
        name: "archive".to_string(),
        name_localizations: None,
        options: Some(vec![CommandOption {
            autocomplete: None,
            channel_types: None,
            choices: None,
            description: "The page's name, question or person".to_string(),
            description_localizations: None,
            file_types: None,
            kind: CommandOptionType::String,
            max_length: None,
            max_value: None,
            min_length: None,
            min_value: None,
            name: "name".to_string(),
            name_localizations: None,
            options: None,
            required: Some(true),
        }]),
        required: None,
    }
}

#[cfg(test)]
mod tests {
    use super::slash_commands;
    use twilight_model::application::command::{CommandOptionType, CommandType};

    /// `/proposals` is registered with Discord alongside the other
    /// commands, so the user can ask for the open proposals from the chat.
    /// `/quality`, `/tests` and `/page` are usable from Discord alone too,
    /// and `/eval` queues a golden-set run the same way.
    #[test]
    fn the_commands_are_registered() {
        let commands = slash_commands();
        let names: Vec<&str> = commands.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "status",
                "undo",
                "preferences",
                "forget",
                "proposals",
                "quality",
                "tests",
                "eval",
                "page",
                "settings",
                "trust",
                "untrust",
                "sensitivity"
            ]
        );
        assert!(commands.iter().all(|c| c.kind == CommandType::ChatInput));
    }

    /// `/tests` carries the `remove` subcommand with its required `n`, so
    /// `/tests remove 2` reaches the engine as `remove` + `n = "2"`.
    #[test]
    fn tests_carries_the_remove_subcommand() {
        let commands = slash_commands();
        let tests = commands
            .iter()
            .find(|c| c.name == "tests")
            .expect("tests is registered");
        let remove = tests.options.first().expect("the remove subcommand");
        assert_eq!(remove.name, "remove");
        assert_eq!(remove.kind, CommandOptionType::SubCommand);
        let nested = remove.options.as_ref().expect("the subcommand's options");
        assert_eq!(nested.len(), 1);
        assert_eq!(nested[0].name, "n");
        assert_eq!(nested[0].kind, CommandOptionType::Integer);
        assert_eq!(nested[0].required, Some(true));
    }

    /// `/page` carries the `show` and the `archive` subcommands — Discord
    /// refuses a plain option next to a subcommand, so `show` takes the optional
    /// `name` (`/page show` lists the pages) and `archive` the required one, and
    /// `/page archive mira` reaches the engine as `archive` + `name = "mira"`.
    #[test]
    fn page_carries_the_show_and_archive_subcommands() {
        let commands = slash_commands();
        let page = commands
            .iter()
            .find(|c| c.name == "page")
            .expect("page is registered");
        assert_eq!(
            page.options.len(),
            2,
            "the two subcommands and nothing else"
        );
        let show = page
            .options
            .iter()
            .find(|o| o.name == "show")
            .expect("the show subcommand");
        assert_eq!(show.kind, CommandOptionType::SubCommand);
        let nested = show.options.as_ref().expect("the subcommand's options");
        assert_eq!(nested.len(), 1);
        assert_eq!(nested[0].name, "name");
        assert_eq!(nested[0].kind, CommandOptionType::String);
        assert_eq!(nested[0].required, None, "/page show lists the pages");
        let archive = page
            .options
            .iter()
            .find(|o| o.name == "archive")
            .expect("the archive subcommand");
        assert_eq!(archive.kind, CommandOptionType::SubCommand);
        let nested = archive.options.as_ref().expect("the subcommand's options");
        assert_eq!(nested.len(), 1);
        assert_eq!(nested[0].name, "name");
        assert_eq!(nested[0].kind, CommandOptionType::String);
        assert_eq!(nested[0].required, Some(true));
    }

    /// `/trust` takes a required provider and a required boolean `confirm`; `/untrust` only
    /// the provider.
    #[test]
    fn trust_and_untrust_carry_their_options() {
        let commands = slash_commands();
        let shape = |name: &str| -> Vec<(String, CommandOptionType, Option<bool>)> {
            commands
                .iter()
                .find(|c| c.name == name)
                .expect("registered")
                .options
                .iter()
                .map(|o| (o.name.clone(), o.kind, o.required))
                .collect()
        };
        assert_eq!(
            shape("trust"),
            vec![
                (
                    "provider".to_string(),
                    CommandOptionType::String,
                    Some(true)
                ),
                (
                    "confirm".to_string(),
                    CommandOptionType::Boolean,
                    Some(true)
                ),
            ]
        );
        assert_eq!(
            shape("untrust"),
            vec![(
                "provider".to_string(),
                CommandOptionType::String,
                Some(true)
            )]
        );
    }

    /// `/settings` carries its five subcommands with their parameters, so `/settings set
    /// schedule.morning 07:00` reaches the engine as `set` + `key` + `value`.
    #[test]
    fn settings_carries_its_five_subcommands() {
        let commands = slash_commands();
        let settings = commands
            .iter()
            .find(|c| c.name == "settings")
            .expect("settings is registered");
        type Shape = Vec<(String, Vec<(String, Option<bool>)>)>;
        let shape: Shape = settings
            .options
            .iter()
            .map(|sub| {
                assert_eq!(sub.kind, CommandOptionType::SubCommand);
                let params = sub
                    .options
                    .as_ref()
                    .expect("the subcommand's options")
                    .iter()
                    .map(|o| {
                        assert_eq!(o.kind, CommandOptionType::String);
                        (o.name.clone(), o.required)
                    })
                    .collect();
                (sub.name.clone(), params)
            })
            .collect();
        let param = |n: &str, r: Option<bool>| (n.to_string(), r);
        assert_eq!(
            shape,
            vec![
                ("show".to_string(), vec![param("section", None)]),
                (
                    "set".to_string(),
                    vec![param("key", Some(true)), param("value", Some(true))]
                ),
                ("history".to_string(), vec![]),
                ("undo".to_string(), vec![param("id", Some(true))]),
                ("apply".to_string(), vec![]),
            ]
        );
    }

    /// No command mixes a subcommand with plain
    /// options at the same level — Discord refuses the whole registration set
    /// when one command breaks the rule, so every slash command would be lost.
    /// Checked over every registered command, so a future one cannot repeat it.
    #[test]
    fn no_command_mixes_subcommands_with_plain_options() {
        for command in slash_commands() {
            let mixed = command.options.iter().any(|option| {
                option.kind == CommandOptionType::SubCommand
                    || option.kind == CommandOptionType::SubCommandGroup
            }) && command.options.iter().any(|option| {
                option.kind != CommandOptionType::SubCommand
                    && option.kind != CommandOptionType::SubCommandGroup
            });
            assert!(
                !mixed,
                "/{} mixes subcommands with plain options; Discord refuses the whole set",
                command.name
            );
        }
    }
}
