//! The small template renderer prompts are filled with (ARCHITECTURE.md §7).

use crate::error::EngineError;
use letopis_core::item::Item;

/// Replaces every `{{name}}` placeholder in `template` that has a value in `values`.
/// A placeholder with no value, or one without a closing `}}`, stays exactly as it is,
/// so a typo shows up in the rendered text instead of failing quietly.
pub fn render(template: &str, values: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(open) = rest.find("{{") {
        out.push_str(&rest[..open]);
        rest = &rest[open + 2..];
        let Some(close) = rest.find("}}") else {
            // An unclosed placeholder: keep the rest as it came.
            out.push_str("{{");
            out.push_str(rest);
            return out;
        };
        let name = rest[..close].trim();
        let whole = &rest[..close + 2];
        match values.iter().find(|(key, _)| *key == name) {
            Some((_, value)) => out.push_str(value),
            None => {
                out.push_str("{{");
                out.push_str(whole);
            }
        }
        rest = &rest[close + 2..];
    }
    out.push_str(rest);
    out
}

/// Splits a prompt file into its system and user parts at the first line that is exactly
/// `---` between two newlines. Returns `None` when the file has no such separator.
pub fn split_system_user(prompt: &str) -> Option<(&str, &str)> {
    prompt.split_once("\n---\n")
}

/// The message the model gets for one attempt: the user prompt alone on the first
/// (attempt 0), and after a bad reply the prompt, the bad reply and why it failed (rule
/// R13: one repair, no more).
pub(crate) fn repair_message(
    user: &str,
    bad_reply: &str,
    last_error: &str,
    attempt: usize,
) -> String {
    if attempt == 0 {
        user.to_string()
    } else {
        format!(
            "{user}\n\n{bad_reply}\n\nYour reply was not valid: {last_error}. \
             Reply again with only the corrected JSON."
        )
    }
}

/// Lines joined, or "(none)" when there are none.
pub(crate) fn section(lines: &[String]) -> String {
    if lines.is_empty() {
        "(none)".to_string()
    } else {
        lines.join("\n")
    }
}

/// Renders `template` with `values` and splits the result into its system and user parts.
/// `what` names the prompt in the error when the file has no separator.
///
/// # Errors
///
/// [`EngineError::Invalid`] when the rendered prompt has no `---` separator.
pub(crate) fn render_split(
    template: &str,
    values: &[(&str, String)],
    what: &str,
) -> Result<(String, String), EngineError> {
    let pairs: Vec<(&str, &str)> = values
        .iter()
        .map(|(name, value)| (*name, value.as_str()))
        .collect();
    let rendered = render(template, &pairs);
    split_system_user(&rendered)
        .map(|(system, user)| (system.to_string(), user.to_string()))
        .ok_or_else(|| EngineError::Invalid(format!("the {what} prompt has no --- separator")))
}

/// The item a number names, or `None` when it is not in the list: numbers are the
/// 1-based positions the prompt showed (rule R12), so a number is an index, never an id.
pub(crate) fn item_at(shown: &[Item], number: usize) -> Option<&Item> {
    shown.get(number.checked_sub(1)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use letopis_core::ids::ItemId;
    use letopis_core::item::{ItemKind, Origin, Provenance, Sensitivity};

    #[test]
    fn replaces_known_placeholders() {
        let out = render("NOW: {{now}}\nBYE: {{now}}", &[("now", "10:00")]);
        assert_eq!(out, "NOW: 10:00\nBYE: 10:00");
    }

    #[test]
    fn unknown_placeholder_stays() {
        let out = render("a {{nope}} b", &[("other", "x")]);
        assert_eq!(out, "a {{nope}} b");
    }

    #[test]
    fn unclosed_placeholder_keeps_the_rest() {
        let out = render("a {{oops and more", &[("oops", "x")]);
        assert_eq!(out, "a {{oops and more");
    }

    #[test]
    fn braces_that_are_not_placeholders_pass_through() {
        let out = render("json { \"a\": 1 } end", &[]);
        assert_eq!(out, "json { \"a\": 1 } end");
    }

    #[test]
    fn split_at_the_separator_line() {
        let (system, user) = split_system_user("rules\n---\nNOW: 10:00\n").unwrap();
        assert_eq!(system, "rules");
        assert_eq!(user, "NOW: 10:00\n");
    }

    #[test]
    fn split_needs_a_separator() {
        assert_eq!(split_system_user("no separator here"), None);
    }

    #[test]
    fn the_first_attempt_gets_the_prompt_alone() {
        assert_eq!(repair_message("ask", "bad", "why", 0), "ask");
    }

    #[test]
    fn a_repair_shows_the_bad_reply_and_why() {
        assert_eq!(
            repair_message("ask", "bad", "why", 1),
            "ask\n\nbad\n\nYour reply was not valid: why. Reply again with only the corrected JSON."
        );
    }

    #[test]
    fn an_empty_section_is_none() {
        assert_eq!(section(&[]), "(none)");
        assert_eq!(section(&["a".to_string(), "b".to_string()]), "a\nb");
    }

    #[test]
    fn render_split_names_the_prompt_in_the_error() {
        let error = render_split("no separator", &[("a", "b".to_string())], "tidy").unwrap_err();
        assert!(
            error
                .to_string()
                .contains("the tidy prompt has no --- separator"),
            "{error}"
        );
    }

    #[test]
    fn render_split_fills_and_splits() {
        let (system, user) =
            render_split("S{{a}}\n---\nU{{a}}", &[("a", "1".to_string())], "tidy").unwrap();
        assert_eq!((system.as_str(), user.as_str()), ("S1", "U1"));
    }

    #[test]
    fn a_number_is_a_one_based_position() {
        let items: Vec<Item> = ["a", "b", "c"].iter().map(|title| item(title)).collect();
        assert_eq!(
            item_at(&items, 1).map(|item| item.title.as_str()),
            Some("a")
        );
        assert_eq!(
            item_at(&items, 3).map(|item| item.title.as_str()),
            Some("c")
        );
        assert_eq!(item_at(&items, 0), None);
        assert_eq!(item_at(&items, 4), None);
    }

    /// A minimal item carrying only its title, for the number mapping.
    fn item(title: &str) -> Item {
        Item {
            id: ItemId::new(),
            kind: ItemKind::Note,
            title: title.to_string(),
            body: String::new(),
            url: None,
            price: None,
            status: ItemKind::Note.default_status(),
            strength: None,
            due: None,
            due_time: None,
            acquired: None,
            warranty_until: None,
            repeat: None,
            waiting_on: None,
            aliases: Vec::new(),
            project: None,
            person: None,
            topics: Vec::new(),
            provenance: Provenance::Stated,
            origin: Origin::Said,
            dormant: false,
            dormant_since: None,
            sensitivity: Sensitivity::Normal,
            captures: Vec::new(),
            created_at: "2026-12-01T10:00:00Z".parse().unwrap(),
            updated_at: "2026-12-01T10:00:00Z".parse().unwrap(),
        }
    }
}
