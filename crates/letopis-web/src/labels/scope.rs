//! The scope words: what an API client's scope says to the user —
//! one function per [`Scope`], an exhaustive match, so a new scope does not
//! compile until the clients list and the client page have its word. The
//! boxes' order comes from [`order_key`], the enum's own place. Split out of
//! the labels folder like [`change`]; the tests hold the exact table over
//! every scope.

use std::collections::BTreeSet;

use letopis_core::api_client::Scope;

/// What a scope may do, in plain words: the list's "May" cell and the client page's scope
/// boxes read this. The plugin's name rides in as the port's text, escaped by
/// the page like every other value.
#[must_use]
pub fn scope_word(scope: &Scope) -> String {
    match scope {
        Scope::Read => "Read".to_string(),
        Scope::Write => "Add and change".to_string(),
        Scope::Collect => "Send computer history".to_string(),
        Scope::Voice => "Send recordings".to_string(),
        Scope::Plugin(name) => format!("Use the {name} plugin"),
    }
}

/// The scopes as their words for the list's "May" cell: in the order of [`order_key`] — the enum's own order, the plugins by
/// their names — joined by `, `, and only the cell's first letter a capital:
/// "Read, add and change". The boxes keep the capitals of [`scope_word`].
#[must_use]
pub fn scope_words(scopes: &BTreeSet<Scope>) -> String {
    let mut ordered: Vec<&Scope> = scopes.iter().collect();
    ordered.sort_by_key(|scope| order_key(scope));
    let text = ordered
        .iter()
        .map(|scope| scope_word(scope).to_lowercase())
        .collect::<Vec<_>>()
        .join(", ");
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

/// The order key of a scope for the clients' boxes (c):
/// the enum's own order for the four basic scopes — read, write, collect,
/// voice — and the plugins after them, by their names. The boxes sort by this
/// key, so a new scope joins the list in `Scope::basic`'s place and no text
/// comparison sets the order.
#[must_use]
pub fn order_key(scope: &Scope) -> (u8, String) {
    match scope {
        Scope::Read => (0, String::new()),
        Scope::Write => (1, String::new()),
        Scope::Collect => (2, String::new()),
        Scope::Voice => (3, String::new()),
        Scope::Plugin(name) => (4, name.clone()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The exact table over every scope: each variant's word, and the
    /// joined cell in the order of `order_key` with only the first letter a
    /// capital — read, write, collect, voice, then the
    /// plugins by name.
    #[test]
    fn every_scope_has_its_word() {
        let table: [(Scope, &str); 5] = [
            (Scope::Read, "Read"),
            (Scope::Write, "Add and change"),
            (Scope::Collect, "Send computer history"),
            (Scope::Voice, "Send recordings"),
            (Scope::Plugin("finance".into()), "Use the finance plugin"),
        ];
        for (scope, word) in &table {
            assert_eq!(scope_word(scope), *word, "{scope}");
        }
        let set: BTreeSet<Scope> = table.into_iter().map(|(scope, _)| scope).collect();
        assert_eq!(
            scope_words(&set),
            "Read, add and change, send computer history, send recordings, use the finance plugin"
        );
        assert_eq!(scope_words(&BTreeSet::new()), "");
    }

    /// c: the order key — the enum's own order for the
    /// basic scopes, the plugins after them by their names.
    #[test]
    fn the_order_key_follows_the_enum_then_the_plugin_names() {
        assert_eq!(order_key(&Scope::Read), (0, String::new()));
        assert_eq!(order_key(&Scope::Write), (1, String::new()));
        assert_eq!(order_key(&Scope::Collect), (2, String::new()));
        assert_eq!(order_key(&Scope::Voice), (3, String::new()));
        assert_eq!(
            order_key(&Scope::Plugin("finance".into())),
            (4, "finance".to_string())
        );
        let mut keys: Vec<(u8, String)> = ["plugin:notes", "read", "plugin:finance", "voice"]
            .iter()
            .map(|text| text.parse::<Scope>().unwrap())
            .map(|scope| order_key(&scope))
            .collect();
        keys.sort();
        assert_eq!(
            keys,
            [
                (0, String::new()),
                (3, String::new()),
                (4, "finance".to_string()),
                (4, "notes".to_string()),
            ]
        );
    }
}
