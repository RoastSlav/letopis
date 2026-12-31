//! Aliases: the other names one thing goes by. A Person item named "Ivan" may
//! carry "my brother", "Ваньо" and "Ivan Petrov" as aliases, so a later message that only
//! uses one of them still resolves to the same person. Aliases are plain data the model
//! returns and the code stores — never a word list in code.
//!
//! [`normalize`] is the single place aliases are cleaned up (trim, cap, de-duplicate),
//! used by the stores and the filing translation; [`validate`] is the safety net the
//! item and draft validation run, so hand-made sets cannot overstep the caps.
//! [`fold`] is the matching key (lowercase + Cyrillic→Latin), so "Иван" and "Ivan" are
//! one name.

use crate::error::DomainError;

/// Most aliases one item may carry.
pub const MAX_ALIASES: usize = 16;
/// Longest one alias may be, in characters.
pub const MAX_ALIAS_CHARS: usize = 60;

/// The one fixed character map, Cyrillic → Latin (Bulgarian letters, BGN/PCGN 1997):
/// a structural fold for matching names across the two alphabets ("Иван" and "Ivan"
/// are the same name), never a word list. Letters outside the map pass through.
const CYRILLIC_TO_LATIN: &[(char, &str)] = &[
    ('а', "a"),
    ('б', "b"),
    ('в', "v"),
    ('г', "g"),
    ('д', "d"),
    ('е', "e"),
    ('ж', "zh"),
    ('з', "z"),
    ('и', "i"),
    ('й', "y"),
    ('к', "k"),
    ('л', "l"),
    ('м', "m"),
    ('н', "n"),
    ('о', "o"),
    ('п', "p"),
    ('р', "r"),
    ('с', "s"),
    ('т', "t"),
    ('у', "u"),
    ('ф', "f"),
    ('х', "h"),
    ('ц', "ts"),
    ('ч', "ch"),
    ('ш', "sh"),
    ('щ', "sht"),
    ('ъ', "a"),
    ('ь', "y"),
    ('ю', "yu"),
    ('я', "ya"),
];

/// The matching fold of `name`: lowercased, with every Bulgarian Cyrillic letter
/// replaced by its Latin equivalent through [`CYRILLIC_TO_LATIN`]. "Иван", "IVAN" and
/// "ivan" all fold to "ivan"; anything non-Cyrillic only changes case.
#[must_use]
pub fn fold(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for ch in name.chars().flat_map(char::to_lowercase) {
        match CYRILLIC_TO_LATIN.iter().find(|(cyr, _)| *cyr == ch) {
            Some((_, latin)) => out.push_str(latin),
            None => out.push(ch),
        }
    }
    out
}

/// The cleaned list of `raw`: each entry trimmed, empty ones dropped, each cut to at most
/// [`MAX_ALIAS_CHARS`] characters, de-duplicated **by fold** (so "ВАНЬО", "Ваньо" and
/// "Vanyo" collapse to one; the first spelling wins), and cut to at most
/// [`MAX_ALIASES`] entries.
pub fn normalize(raw: &[String]) -> Vec<String> {
    let mut seen: Vec<String> = Vec::new();
    let mut kept: Vec<String> = Vec::new();
    for alias in raw {
        if kept.len() == MAX_ALIASES {
            break;
        }
        let trimmed = alias.trim();
        if trimmed.is_empty() {
            continue;
        }
        let cut: String = trimmed.chars().take(MAX_ALIAS_CHARS).collect();
        let key = fold(&cut);
        if seen.contains(&key) {
            continue;
        }
        seen.push(key);
        kept.push(cut);
    }
    kept
}

/// Whether `raw` holds at most [`MAX_ALIASES`] aliases, each at most [`MAX_ALIAS_CHARS`]
/// characters and none empty. [`normalize`] upholds this for every list it builds; this
/// checks lists that arrive from anywhere else (a hand-made change set, an old row).
///
/// # Errors
///
/// [`DomainError`] naming the field and the cap that was overstepped.
pub fn validate(raw: &[String]) -> Result<(), DomainError> {
    if raw.len() > MAX_ALIASES {
        return Err(DomainError::invalid(
            "aliases",
            format!("more than {MAX_ALIASES}"),
        ));
    }
    for alias in raw {
        if alias.trim().is_empty() {
            return Err(DomainError::invalid("aliases", "an alias is empty"));
        }
        if alias.chars().count() > MAX_ALIAS_CHARS {
            return Err(DomainError::invalid(
                "aliases",
                format!("an alias is longer than {MAX_ALIAS_CHARS}"),
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn alias(s: &str) -> String {
        s.to_string()
    }

    /// Trim, drop empties, cut over-long entries, de-duplicate case-insensitively (first
    /// spelling wins) and cap at [`MAX_ALIASES`].
    #[test]
    fn normalize_trims_dedups_and_caps() {
        assert_eq!(
            normalize(&[
                alias(" Ivan P. "),
                alias(""),
                alias("   "),
                alias("ivan p."),
                alias("Ваньо"),
            ]),
            vec![alias("Ivan P."), alias("Ваньо")]
        );
        // De-dup is by fold, not ASCII case: the three spellings of one name collapse.
        assert_eq!(
            normalize(&[alias("ВАНЬО"), alias("Ваньо"), alias("Vanyo")]),
            vec![alias("ВАНЬО")]
        );
        let long = "x".repeat(MAX_ALIAS_CHARS + 20);
        let cut = normalize(&[long]);
        assert_eq!(cut.len(), 1);
        assert_eq!(cut[0].chars().count(), MAX_ALIAS_CHARS);
        let many: Vec<String> = (0..MAX_ALIASES + 5).map(|i| format!("Alias {i}")).collect();
        assert_eq!(normalize(&many).len(), MAX_ALIASES);
        assert_eq!(normalize(&[]), Vec::<String>::new());
    }

    /// A normalized list always passes validation; a hand-made one that oversteps is
    /// refused.
    #[test]
    fn validate_refuses_what_normalize_prevents() {
        assert!(validate(&normalize(&[alias("  x")])).is_ok());
        assert!(validate(&[]).is_ok());
        assert!(validate(&["x".repeat(MAX_ALIAS_CHARS + 1)]).is_err());
        let many: Vec<String> = (0..MAX_ALIASES + 1).map(|i| format!("a{i}")).collect();
        assert!(validate(&many).is_err());
        assert!(validate(&[alias("   ")]).is_err());
    }

    /// The fold: Cyrillic and Latin of the same name fold to the same key, case does
    /// not matter, and letters outside the map ride through unchanged. "щ" is "sht"
    /// (BGN/PCGN), so "Щерьо" folds to "shteryo".
    #[test]
    fn fold_makes_cyrillic_and_latin_match() {
        assert_eq!(fold("Иван"), "ivan");
        assert_eq!(fold("IVAN"), "ivan");
        assert_eq!(fold("ivan"), "ivan");
        assert_eq!(fold("Ваньо"), "vanyo");
        assert_eq!(fold("Иван Петров"), "ivan petrov");
        assert_eq!(fold("Жечка Ш"), "zhechka sh");
        assert_eq!(fold("Щерьо"), "shteryo");
        assert_eq!(fold("my brother"), "my brother");
        assert_eq!(fold("123"), "123");
    }
}
