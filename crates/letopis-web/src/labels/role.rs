//! The plain-word labels of the model roles: one function per
//! thing a role answers — what it does, what the user gets from it, what an
//! unset chain means — each an exhaustive `match` over [`Role`], so a new role
//! does not compile until it has its words.

use letopis_core::model::Role;

/// What a model role does, in plain words.
#[must_use]
pub fn role(role: Role) -> &'static str {
    match role {
        Role::QuickPass => "Filing",
        Role::Check => "Checking",
        Role::Chat => "Answering",
        Role::Vision => "Describing images",
        Role::Tidy => "Tidying",
        Role::Grader => "Grading",
        Role::Rerank => "Sorting search results",
        Role::Search => "Searching",
        Role::Mentions => "Finding names",
    }
}

/// The label of the role a settings name or a usage row's role names, or `None`
/// when no role has that name — the caller shows the raw name in `code` then.
#[must_use]
pub fn role_name(name: &str) -> Option<&'static str> {
    Role::from_name(name).map(role)
}

/// What a role gives the user, in plain words: the sentence the AI
/// tasks' row carries beside the label — what the user gets from the role,
/// no engine words. An exhaustive match: a new role does not compile until it
/// has its sentence.
#[must_use]
pub fn role_sentence(role: Role) -> &'static str {
    match role {
        Role::QuickPass => "Files what you write",
        Role::Check => "Checks what was filed",
        Role::Chat => "Answers your questions",
        Role::Vision => "Describes your images",
        Role::Tidy => "Tidies your notes and writes summaries and pages overnight",
        Role::Grader => "Spot-checks the overnight changes",
        Role::Rerank => "Puts the best search results first",
        Role::Search => "Finds things on the web",
        Role::Mentions => "Picks out the things you name",
    }
}

/// Whether the role's requests ask for reasoning: the router
/// spends a budget only where the request asks for reasoning — checking,
/// tidying and grading do; filing, answering, describing images, mentions and
/// the rest never think, whatever the settings say. An exhaustive match: a new
/// role does not compile until it has its word.
#[must_use]
pub fn role_thinks(role: Role) -> bool {
    match role {
        Role::Check | Role::Tidy | Role::Grader => true,
        Role::QuickPass
        | Role::Chat
        | Role::Vision
        | Role::Rerank
        | Role::Search
        | Role::Mentions => false,
    }
}

/// Whether the role runs through a provider chain: every role
/// does, the search excepted — it reaches its backend through the port, never
/// a chain, so the AI tasks page gives it no row. An exhaustive match: a new
/// role does not compile until it has its word.
#[must_use]
pub fn role_has_chain(role: Role) -> bool {
    match role {
        Role::Search => false,
        Role::QuickPass
        | Role::Check
        | Role::Chat
        | Role::Vision
        | Role::Tidy
        | Role::Grader
        | Role::Rerank
        | Role::Mentions => true,
    }
}

/// What an unset chain means for a role: mentions rides the filing
/// chain, a rerank that is not set keeps the search order, an unset grader is
/// skipped, and any other role simply does not run. An exhaustive match: a new
/// role does not compile until it has its word.
#[must_use]
pub fn chain_unset_note(role: Role) -> &'static str {
    match role {
        Role::Mentions => "Uses the Filing chain.",
        Role::Rerank => "Not set: search order is kept.",
        Role::Grader => "Not set: skipped.",
        Role::QuickPass | Role::Check | Role::Chat | Role::Vision | Role::Tidy | Role::Search => {
            "Not set"
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::labels::testutil::labels_hold;

    /// Every role with its exact label: what the role does.
    #[test]
    fn every_role_has_a_label() {
        labels_hold(
            &Role::ALL,
            &[
                (Role::QuickPass, "Filing"),
                (Role::Check, "Checking"),
                (Role::Chat, "Answering"),
                (Role::Vision, "Describing images"),
                (Role::Tidy, "Tidying"),
                (Role::Grader, "Grading"),
                (Role::Rerank, "Sorting search results"),
                (Role::Search, "Searching"),
                (Role::Mentions, "Finding names"),
            ],
            role,
        );
        assert_eq!(role_name("quick_pass"), Some("Filing"));
        assert_eq!(role_name("nope"), None);
    }

    /// Every role with its exact sentence: what the user gets from
    /// it, plain, no engine words — the exhaustive match the AI tasks' row
    /// reads, pinned word for word.
    #[test]
    fn every_role_has_a_sentence() {
        labels_hold(
            &Role::ALL,
            &[
                (Role::QuickPass, "Files what you write"),
                (Role::Check, "Checks what was filed"),
                (Role::Chat, "Answers your questions"),
                (Role::Vision, "Describes your images"),
                (
                    Role::Tidy,
                    "Tidies your notes and writes summaries and pages overnight",
                ),
                (Role::Grader, "Spot-checks the overnight changes"),
                (Role::Rerank, "Puts the best search results first"),
                (Role::Search, "Finds things on the web"),
                (Role::Mentions, "Picks out the things you name"),
            ],
            role_sentence,
        );
    }

    /// Every role's thinking word: checking, tidying and
    /// grading ask for reasoning — the router spends a budget only there — and
    /// every other role never thinks.
    #[test]
    fn every_role_says_whether_it_thinks() {
        for role in [Role::Check, Role::Tidy, Role::Grader] {
            assert!(role_thinks(role), "{role:?}");
        }
        for role in [
            Role::QuickPass,
            Role::Chat,
            Role::Vision,
            Role::Rerank,
            Role::Search,
            Role::Mentions,
        ] {
            assert!(!role_thinks(role), "{role:?}");
        }
    }

    /// Every role's chain word: the search alone has no chain —
    /// it reaches its backend through the port — and every other role does.
    #[test]
    fn every_role_says_whether_it_has_a_chain() {
        assert!(!role_has_chain(Role::Search));
        for role in [
            Role::QuickPass,
            Role::Check,
            Role::Chat,
            Role::Vision,
            Role::Tidy,
            Role::Grader,
            Role::Rerank,
            Role::Mentions,
        ] {
            assert!(role_has_chain(role), "{role:?}");
        }
    }

    /// Every role's unset-chain word: mentions rides the filing chain,
    /// rerank keeps the search order, the grader is skipped, any other does not
    /// run — "Not set". The word repeats on purpose, so the table's own rule
    /// does not hold here; the match's exhaustiveness is the guard.
    #[test]
    fn every_role_has_its_unset_word() {
        assert_eq!(chain_unset_note(Role::Mentions), "Uses the Filing chain.");
        assert_eq!(
            chain_unset_note(Role::Rerank),
            "Not set: search order is kept."
        );
        assert_eq!(chain_unset_note(Role::Grader), "Not set: skipped.");
        for role in [
            Role::QuickPass,
            Role::Check,
            Role::Chat,
            Role::Vision,
            Role::Tidy,
            Role::Search,
        ] {
            assert_eq!(chain_unset_note(role), "Not set", "{role:?}");
        }
    }
}
