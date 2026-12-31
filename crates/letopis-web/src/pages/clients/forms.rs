//! The clients pages' shared form parts: the scope checkboxes — one
//! per option, the value the raw scope text and the label the scope's word
//! ([`crate::labels::scope_word`]) — the scopes form the client's page holds
//! and the add form on its own page. The options come from [`Scope::basic`],
//! the port's plugin names and the scopes the client already holds, in the
//! order of [`crate::labels::order_key`]: the enum's own order for the four
//! basic scopes, then the plugins by their names — so a held `plugin:gone`
//! is shown too and never silently dropped by Save.

use std::collections::BTreeSet;

use letopis_core::admin::ClientView;
use letopis_core::api_client::{Scope, default_scopes};
use maud::{Markup, html};

use crate::labels;

/// The scope options as `(value, word)` pairs in the order of
/// [`labels::order_key`]: the basic scopes in the enum's own order, then the
/// plugins by their names — the port's list and every plugin the client
/// holds, deduped. The value stays the raw scope text, so a posted set parses
/// and a held scope survives a save.
pub fn scope_options(held: &BTreeSet<Scope>, plugins: &[String]) -> Vec<(String, String)> {
    let mut scopes: Vec<Scope> = Scope::basic().to_vec();
    for name in plugins {
        scopes.push(Scope::Plugin(name.clone()));
    }
    for scope in held {
        scopes.push(scope.clone());
    }
    scopes.sort_by_key(labels::order_key);
    scopes.dedup();
    scopes
        .into_iter()
        .map(|scope| (scope.as_text(), labels::scope_word(&scope)))
        .collect()
}

/// The scope group: one checkbox per option, the held ones checked, the label
/// the option's word, the boxes one under the other (c).
/// `legend` is the group's own heading markup — visually hidden on the client
/// page under "What it may do", "What it may do" on the add form.
pub fn scope_boxes(held: &BTreeSet<Scope>, options: &[(String, String)], legend: Markup) -> Markup {
    html! {
        fieldset class="scope-set" {
            (legend)
            div class="scope-boxes" {
                @for (value, word) in options {
                    label {
                        input type="checkbox" name="scope" value=(value)
                            checked[held.iter().any(|scope| scope.as_text() == *value)];
                        (word)
                    }
                }
            }
        }
    }
}

/// The scopes form of the client's page: the hidden
/// CSRF and name, the scope boxes with the held ones checked and the "Save"
/// button. The group's legend is visually hidden and reads "What it may do" —
/// the section's head carries the same words. The POST comes back to the
/// client's page.
pub fn scopes_form(client: &ClientView, csrf: &str, plugins: &[String]) -> Markup {
    let options = scope_options(&client.scopes, plugins);
    html! {
        form method="post" action="/clients/scopes" class="client-form" {
            input type="hidden" name="csrf" value=(csrf);
            input type="hidden" name="name" value=(client.name);
            (scope_boxes(
                &client.scopes,
                &options,
                html! { legend class="visually-hidden" { "What it may do" } },
            ))
            button type="submit" class="btn btn-secondary" { "Save" }
        }
    }
}

/// The add form on its own page: the labelled name field (at most 40 characters), the scope group whose
/// legend reads "What it may do" with [`default_scopes`] pre-checked, the
/// trusted tick box in its own line — the `label` with the box and its words,
/// the sentence as the div's next child, a `hint` directly under the words at
/// the same left edge, the box pointing at it with `aria-describedby` — the
/// second tick box is gone; a trusted add without a fresh confirm answers the
/// question page — and the "Add client" button last.
pub fn add_form(csrf: &str, plugins: &[String]) -> Markup {
    let options = scope_options(&BTreeSet::new(), plugins);
    html! {
        form method="post" action="/clients/add" class="client-form" {
            input type="hidden" name="csrf" value=(csrf);
            label {
                "Name"
                input type="text" name="name" maxlength=(letopis_core::api_client::MAX_NAME_CHARS);
            }
            (scope_boxes(
                &default_scopes(),
                &options,
                html! { legend { "What it may do" } },
            ))
            div class="trusted-line" {
                label {
                    input type="checkbox" name="trusted" value="yes"
                        aria-describedby="trusted-hint";
                    " May see sensitive items"
                }
                small class="hint" id="trusted-hint" {
                    "Once trusted, this client may then be shown sensitive personal data."
                }
            }
            button type="submit" class="btn btn-primary" { "Add client" }
        }
    }
}
