//! The settings pages' words: who made a change, a section's label and
//! the index's groups — the identifiers the hub logs and the section names,
//! each an exhaustive match, never a text comparison of the user's words.

use super::leading_cap;

/// Who made a settings change, in plain words: the
/// surface the change came from — the web UI, the command line on the server
/// (its import too), the chat — Discord, Telegram and the app all log the one
/// name "discord" — and "trust", the name the command line and the chat both
/// logged before the chat named itself, which reads only "you": the place is
/// unknown. An exhaustive match on the identifiers the surfaces write, never a
/// text comparison; `None` for an identifier no constant names — the page shows
/// its raw name in `code`.
#[must_use]
pub fn change_by(by: &str) -> Option<&'static str> {
    match by {
        "web" => Some("you, on the web"),
        "cli" => Some("you, on the server"),
        "import" => Some("you, on the server"),
        "discord" => Some("you, on Discord"),
        "trust" => Some("you"),
        _ => None,
    }
}

/// The settings pages' section word: the title-cased name for a
/// section a group names — the same words as its page's `h1` — and the raw
/// name for an unknown one. The index, the history page and the settings
/// pages' breadcrumb read sections by this, never by the raw name.
#[must_use]
pub fn section_label(name: &str) -> String {
    if section_description(name).is_some() {
        leading_cap(name)
    } else {
        name.to_string()
    }
}

/// The settings index's groups: the section identifiers in their
/// groups, in the order the index lists them — a table of identifiers, not of
/// the user's words. A section no group names stands under "Other", by name.
#[must_use]
pub fn settings_groups() -> &'static [(&'static str, &'static [&'static str])] {
    &[
        (
            "Everyday",
            &[
                "general",
                "channels",
                "schedule",
                "dreaming",
                "attention",
                "answer",
                "budget",
            ],
        ),
        (
            "AI",
            &[
                "providers",
                "roles",
                "reasoning",
                "embeddings",
                "speech",
                "search",
                "pricing",
            ],
        ),
        (
            "Connections and server",
            &[
                "discord",
                "telegram",
                "ntfy",
                "api",
                "web",
                "collector",
                "vault",
                "plugins",
                "database",
                "secrets",
            ],
        ),
    ]
}

/// The one-line description of a known settings section, keyed by the section's
/// identifier; `None` for one no group names — the index shows no
/// description for those.
#[must_use]
pub fn section_description(name: &str) -> Option<&'static str> {
    match name {
        "general" => Some("Time zone and where your files live"),
        "channels" => Some("Which platforms get proactive messages"),
        "schedule" => Some("When the morning message and the evening review come"),
        "dreaming" => Some("When the nightly dreaming runs and its limits"),
        "attention" => Some("How many asking cards a day"),
        "answer" => Some("How much knowledge an answer carries"),
        "budget" => Some("The monthly spend number and its cap"),
        "providers" => Some("The model providers and their settings"),
        "roles" => Some("Which providers each role tries, in order"),
        "reasoning" => Some("Reasoning budgets per role"),
        "embeddings" => Some("The embedding model and where it runs"),
        "speech" => Some("The speech-to-text service"),
        "search" => Some("The web search backend"),
        "pricing" => Some("Where model prices come from"),
        "discord" => Some("The Discord bot token and your user id"),
        "telegram" => Some("The Telegram bot"),
        "ntfy" => Some("The ntfy push notifier"),
        "api" => Some("The HTTP API listener and its limits"),
        "web" => Some("The web UI listener"),
        "collector" => Some("What the desktop collector may override"),
        "vault" => Some("The Obsidian export folder"),
        "plugins" => Some("Which plugins run and where they live"),
        "database" => Some("The PostgreSQL connection"),
        "secrets" => Some("The sealed secret values"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every known section with its exact one-line description, word for word: all 24 pairs pinned — swapping two descriptions
    /// fails here — and a section no group names has none.
    #[test]
    fn every_known_section_has_a_description() {
        let pairs = [
            ("general", "Time zone and where your files live"),
            ("channels", "Which platforms get proactive messages"),
            (
                "schedule",
                "When the morning message and the evening review come",
            ),
            ("dreaming", "When the nightly dreaming runs and its limits"),
            ("attention", "How many asking cards a day"),
            ("answer", "How much knowledge an answer carries"),
            ("budget", "The monthly spend number and its cap"),
            ("providers", "The model providers and their settings"),
            ("roles", "Which providers each role tries, in order"),
            ("reasoning", "Reasoning budgets per role"),
            ("embeddings", "The embedding model and where it runs"),
            ("speech", "The speech-to-text service"),
            ("search", "The web search backend"),
            ("pricing", "Where model prices come from"),
            ("discord", "The Discord bot token and your user id"),
            ("telegram", "The Telegram bot"),
            ("ntfy", "The ntfy push notifier"),
            ("api", "The HTTP API listener and its limits"),
            ("web", "The web UI listener"),
            ("collector", "What the desktop collector may override"),
            ("vault", "The Obsidian export folder"),
            ("plugins", "Which plugins run and where they live"),
            ("database", "The PostgreSQL connection"),
            ("secrets", "The sealed secret values"),
        ];
        assert_eq!(pairs.len(), 24);
        for (name, description) in pairs {
            assert_eq!(section_description(name), Some(description), "{name}");
        }
        assert_eq!(section_description("no-such-section"), None);
        assert_eq!(section_description(""), None);
    }

    /// The three group lists word for word: the groups in
    /// order, their headings and their identifiers exactly — a swapped or
    /// missing identifier fails.
    #[test]
    fn the_settings_groups_are_the_settled_list() {
        let expected: [(&str, &[&str]); 3] = [
            (
                "Everyday",
                &[
                    "general",
                    "channels",
                    "schedule",
                    "dreaming",
                    "attention",
                    "answer",
                    "budget",
                ][..],
            ),
            (
                "AI",
                &[
                    "providers",
                    "roles",
                    "reasoning",
                    "embeddings",
                    "speech",
                    "search",
                    "pricing",
                ][..],
            ),
            (
                "Connections and server",
                &[
                    "discord",
                    "telegram",
                    "ntfy",
                    "api",
                    "web",
                    "collector",
                    "vault",
                    "plugins",
                    "database",
                    "secrets",
                ][..],
            ),
        ];
        assert_eq!(settings_groups(), expected.as_slice());
    }

    /// The section word and the surface word: a
    /// known section reads title-cased, an unknown one raw; every identifier
    /// the surfaces write reads its words — web, cli and import read their
    /// places, discord reads the chat, the legacy "trust" reads only "you" —
    /// and an unknown one reads `None`.
    #[test]
    fn the_section_and_surface_words_are_their_own() {
        assert_eq!(section_label("general"), "General");
        assert_eq!(section_label("tokens"), "tokens");
        assert_eq!(change_by("web"), Some("you, on the web"));
        assert_eq!(change_by("cli"), Some("you, on the server"));
        assert_eq!(change_by("import"), Some("you, on the server"));
        assert_eq!(change_by("discord"), Some("you, on Discord"));
        assert_eq!(change_by("trust"), Some("you"));
        assert_eq!(change_by("no-such-surface"), None);
        assert_eq!(change_by(""), None);
    }
}
