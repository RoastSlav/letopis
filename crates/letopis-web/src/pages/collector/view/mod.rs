//! The collector page's cards: one card per
//! client on the shared `.card` surface — the name as an `h2` in the
//! `card-head` with the sum of what is set here as the `card-state`, the form
//! under it as a `card-line`. The form shows first the fields set here (and
//! every field with an error, a stored-now note or an ignored stored value),
//! then a closed "Not set here" part with the rest in the same groups. The
//! refusal of a save stands at the top of that card (`role="alert"`), and for a
//! client that is no longer a collector the "Remove these settings" button
//! follows. Every value goes through maud's escaping; the script reads `data-`
//! attributes and sets `hidden`, never builds HTML.

use std::collections::BTreeMap;

use maud::{Markup, html};

use crate::message::{Kind as MessageKind, Message};
use crate::pages::collector::form::{self, Field, FieldSpec, Kind, Mode};

mod controls;
mod field;
use field::fieldset;

/// One card's refusal: the words for the user, the key's name when the reason
/// names a field, the posted pairs so the card shows what was typed, and the
/// fingerprint the refused form carries (the one it was posted with, or the new
/// one when the stored section changed).
pub struct Refusal {
    /// The client the form was for.
    pub client: String,
    /// The words for the user, at the top of that card.
    pub message: String,
    /// The key's name (`folders.max_files`) when the reason names a field.
    pub field: Option<String>,
    /// The posted form, so nothing the user typed is lost.
    pub pairs: Vec<(String, String)>,
    /// The fingerprint the card's hidden field carries.
    pub fingerprint: String,
    /// Whether the stored section changed since the page opened: the card then shows what is stored now beside the fields it
    /// differs from.
    pub changed: bool,
}

/// One card: a client, its fields and the refusal to show.
pub struct Card {
    /// The client's name.
    pub name: String,
    /// Whether a live API client with the `collect` scope carries this name.
    pub live: bool,
    /// Whether a stored `collector.<name>` section exists.
    pub stored: bool,
    /// The fingerprint of the stored section, as the form carries it.
    pub fingerprint: String,
    /// Every field of [`form::FIELDS`], by its name.
    pub fields: BTreeMap<String, Field>,
    /// The fields as the stored section holds them, before a refusal's refill:
    /// the head's sum counts them, and a stored field the refused save posted
    /// as the computer's own file stands open — a change that waits.
    pub stored_fields: BTreeMap<String, Field>,
    /// How many fields the stored section sets: the sum
    /// counts what is stored, never what a refused save typed.
    pub stored_set: usize,
    /// The refusal to render, when this card's save was refused.
    pub alert: Option<Refusal>,
    /// What the store holds now, by field name, for a changed-section refusal: a "Stored now:" line where it differs from the
    /// posted value.
    pub stored_now: BTreeMap<String, String>,
}

/// The cards, one per client name of the live collectors and of the stored
/// sections, sorted; `refusal` is attached to the card it names, and a name with
/// no card comes back as `stray` for the page to show above them.
#[must_use]
pub fn cards(
    stored: &[form::StoredClient],
    live: &[String],
    refusal: Option<&Refusal>,
) -> (Vec<Card>, Option<String>) {
    let mut names: Vec<String> = Vec::new();
    for client in stored {
        names.push(client.name.clone());
    }
    for name in live {
        if !names.contains(name) {
            names.push(name.clone());
        }
    }
    names.sort();
    let mut out = Vec::new();
    for name in &names {
        let found = stored.iter().find(|client| &client.name == name);
        // The stored fields and their count, before any refill: the head's sum
        // counts what is stored, never what a refused save typed.
        let stored_fields: BTreeMap<String, Field> =
            found.map_or_else(BTreeMap::new, |client| client.fields.clone());
        let stored_set = form::FIELDS
            .iter()
            .copied()
            .filter(|spec| field::is_set(*spec, &field::stored_of(&stored_fields, *spec)))
            .count();
        let mut fields: BTreeMap<String, Field> = BTreeMap::new();
        for spec in form::FIELDS {
            fields.insert(
                spec.name(),
                found
                    .and_then(|client| client.fields.get(&spec.name()))
                    .cloned()
                    .unwrap_or_default(),
            );
        }
        let mut alert = None;
        let mut stored_now: BTreeMap<String, String> = BTreeMap::new();
        let mut fingerprint =
            found.map_or_else(form::empty_fingerprint, |client| client.fingerprint.clone());
        if let Some(refusal) = refusal.filter(|refusal| refusal.client == *name) {
            // A remove post carries no fields: refilling
            // from it would blank the card, and the next Save would remove
            // everything. The stored values stay on the card.
            if !form::posted_has(&refusal.pairs, "remove") {
                refill(&mut fields, &refusal.pairs);
            }
            // The section changed since the page opened:
            // every field whose stored value differs from the posted one gets a
            // "Stored now:" line, so the user sees the change before saving over
            // it.
            if refusal.changed {
                for spec in form::FIELDS {
                    let stored_field = found.and_then(|client| client.fields.get(&spec.name()));
                    if let Some(words) = stored_words(spec, stored_field, fields.get(&spec.name()))
                    {
                        stored_now.insert(spec.name(), words);
                    }
                }
            }
            fingerprint = refusal.fingerprint.clone();
            alert = Some(Refusal {
                client: name.to_string(),
                message: refusal.message.clone(),
                field: refusal.field.clone(),
                pairs: Vec::new(),
                fingerprint: refusal.fingerprint.clone(),
                changed: refusal.changed,
            });
        }
        out.push(Card {
            name: name.to_string(),
            live: live.iter().any(|held| held == name),
            stored: found.is_some(),
            fingerprint,
            fields,
            stored_fields,
            stored_set,
            alert,
            stored_now,
        });
    }
    let stray = refusal
        .filter(|refusal| !names.contains(&refusal.client))
        .map(|refusal| refusal.message.clone());
    (out, stray)
}

/// The posted pairs over the card's fields: the choice and the text the user
/// posted, bad ones included (a refused save keeps what was
/// typed), and every field's text even in `local` mode. The
/// `ignored` flag stays as it was: the "a save without it
/// removes it" warning must not vanish after a refusal.
fn refill(fields: &mut BTreeMap<String, Field>, pairs: &[(String, String)]) {
    for spec in form::FIELDS {
        let Some(field) = fields.get_mut(&spec.name()) else {
            continue;
        };
        match spec.kind {
            Kind::Bool => {
                field.yes = match form::posted_text(pairs, &spec.name()).trim() {
                    "yes" => Some(true),
                    "no" => Some(false),
                    _ => None,
                };
                field.mode = if field.yes.is_some() {
                    Mode::Set
                } else {
                    Mode::Local
                };
            }
            _ => {
                field.mode = form::posted_mode(pairs, *spec);
                field.text = form::posted_text(pairs, &spec.name());
            }
        }
    }
}

/// The words of a "Stored now:" line: what
/// the store holds now when it differs from what the form posted — the list's
/// entries joined with ", ", "an empty list" for an empty one, the number, Yes
/// or No — and "the computer's own file" when nothing is stored. `None` when
/// stored and posted agree. A missing stored field is the default field: the
/// computer's own file, so every field posted as set gets the line when the
/// whole section is gone meanwhile.
fn stored_words(
    spec: &FieldSpec,
    stored: Option<&Field>,
    posted: Option<&Field>,
) -> Option<String> {
    const OWN_FILE: &str = "the computer's own file";
    let stored = stored.cloned().unwrap_or_default();
    let posted = posted?;
    let agrees = match spec.kind {
        // A bool: the posted answer is the stored one.
        Kind::Bool => stored.yes == posted.yes,
        // A list: the same lines however the browser splits them — a form posts
        // `\r\n` between the lines — and the same mode.
        Kind::List => match (stored.mode, posted.mode) {
            (Mode::Local, Mode::Local) => true,
            (Mode::Set, Mode::Set) => lines_of(&stored.text) == lines_of(&posted.text),
            _ => false,
        },
        // A number: the same text and the same mode.
        Kind::Number => match (stored.mode, posted.mode) {
            (Mode::Local, Mode::Local) => true,
            (Mode::Set, Mode::Set) => stored.text == posted.text,
            _ => false,
        },
    };
    if agrees {
        return None;
    }
    Some(match stored.yes {
        Some(true) => "Yes".to_string(),
        Some(false) => "No".to_string(),
        _ if stored.mode != Mode::Set => OWN_FILE.to_string(),
        _ if spec.kind == Kind::List => {
            let lines = lines_of(&stored.text);
            if lines.is_empty() {
                "an empty list".to_string()
            } else {
                lines.join(", ")
            }
        }
        _ => stored.text.clone(),
    })
}

/// The lines of a list's text: split, trimmed, blanks dropped — the browser posts
/// `\r\n` between the lines of a text area, the page shows `\n`.
fn lines_of(text: &str) -> Vec<String> {
    text.split('\n')
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(String::from)
        .collect()
}

/// The whole page body: the one line above the cards, one card per client, and
/// the refusal a save left without a card (`stray`).
pub fn body(cards: &[Card], csrf: &str, stray: Option<&str>) -> Markup {
    html! {
        p class="intro" { (form::INTRO) }
        @if cards.is_empty() {
            p {
                "No collector has access yet. "
                a href="/clients" { "Clients" }
            }
        }
        @if let Some(text) = stray {
            (Message::new(MessageKind::Error, html! { (text) }).render())
        }
        @if !cards.is_empty() {
            ul class="cards" {
                @for card in cards {
                    (card_view(card, csrf))
                }
            }
        }
        p { a href="/settings/history" { "Settings history" } }
        script src="/static/collector.js" {}
    }
}

/// One card: its form (the hidden CSRF, client and fingerprint, the open
/// fields, the closed "Not set here" part and the Save button) and, for a
/// client that is no longer a collector, the "Remove these settings" button
/// below it. The head carries the name and the sum of what is set here.
/// a card with no open field and no refusal puts its Save
/// inside the closed part, after its fields, so the filled button never stands
/// under a folded part with nothing to save above it; a card with an open field
/// — stored, posted, refused, noted or ignored — or a refusal keeps it below.
fn card_view(card: &Card, csrf: &str) -> Markup {
    let open = form::FIELDS
        .iter()
        .copied()
        .filter(|spec| {
            field::is_open(
                *spec,
                &field::field_of(card, *spec),
                &field::stored_of(&card.stored_fields, *spec),
                card,
            )
        })
        .count();
    let closed = form::FIELDS.len() - open;
    let inside = open == 0 && card.alert.is_none();
    let actions = html! {
        div class="collector-actions" {
            button type="submit" class="btn btn-primary" { "Save" }
            @if card.stored {
                // the line stands only when
                // something is stored to remove.
                p class="hint" {
                    "Saving with every field on the computer's own file removes these settings."
                }
            }
        }
    };
    html! {
        li class="card collector-card" id=(format!("client-{}", card.name)) {
            div class="card-head" {
                h2 { (card.name) }
                span class="card-state" {
                    @if card.stored_set == 0 {
                        "Nothing set here, everything comes from the computer's own file."
                    } @else {
                        (card.stored_set) " of " (form::FIELDS.len())
                        " set here, the rest comes from the computer's own file."
                    }
                }
            }
            @if !card.live {
                p class="card-line intro" {
                    "This client is not a collector any more; its stored settings are still here."
                }
            }
            // `novalidate`: a hidden number box holding a
            // value outside min/max would block the post and the browser cannot
            // focus a hidden box to say so; the server validates and answers.
            form method="post" action="/collector/save" class="card-line collector-form"
                autocomplete="off" novalidate="" {
                input type="hidden" name="csrf" value=(csrf);
                input type="hidden" name="client" value=(card.name);
                input type="hidden" name="fingerprint" value=(card.fingerprint);
                @if let Some(alert) = &card.alert {
                    (Message::new(MessageKind::Error, html! { (alert.message) }).render())
                }
                (groups(card, true))
                @if closed > 0 {
                    details class="system" {
                        summary {
                            h3 { "Not set here (" (closed) ")" }
                        }
                        (groups(card, false))
                        @if inside { (actions) }
                    }
                }
                @if !inside { (actions) }
            }
            @if !card.live && card.stored {
                // removing the settings acts at once — the save's undo
                // rides the flash of the write, no popup question.
                form method="post" action="/collector/save" class="card-line collector-remove" {
                    input type="hidden" name="csrf" value=(csrf);
                    input type="hidden" name="client" value=(card.name);
                    input type="hidden" name="fingerprint" value=(card.fingerprint);
                    input type="hidden" name="remove" value="yes";
                    button type="submit" class="btn btn-danger" { "Remove these settings" }
                }
            }
        }
    }
}

/// One side of a card's groups: the fieldsets of [`form::FIELDS`] whose member
/// holds an open (`true`) or a folded (`false`) field, each with its legend.
fn groups(card: &Card, open: bool) -> Markup {
    html! {
        @for (title, member) in [("Firefox", "firefox"), ("Folders", "folders")] {
            @if form::FIELDS.iter().any(|spec| {
                spec.member == member
                    && field::is_open(
                        *spec,
                        &field::field_of(card, *spec),
                        &field::stored_of(&card.stored_fields, *spec),
                        card,
                    ) == open
            }) {
                (fieldset(title, member, card, open))
            }
        }
    }
}
