//! The usage page's model list: "By task and model" — the window's
//! rows summed per role, provider and model, through the one list component's
//! split variant: Task, Model (the provider muted after " · " on the model's
//! own line), Calls, Failed, Tokens, Cost; sorted by cost, then calls. The
//! Cost cell says why there is no sum: "in subscription", "no price" or
//! "$0.00" — or the sum with "N without price" beside it. The section carries
//! `id="models"` — the month's "Which ones" link lands here.

use maud::{Markup, html};

use super::summary;
use crate::fmt;
use crate::labels;
use crate::list::{Col, Role, list_split};

/// The section: the window's calls by task and model, the biggest cost first.
pub(super) fn section(usage: &summary::Summary) -> Markup {
    if usage.models.is_empty() {
        return Markup::default();
    }
    let cols = [
        Col::new("Task", Role::Title),
        Col::new("Model", Role::Text),
        Col::new("Calls", Role::Num),
        Col::new("Failed", Role::Num),
        Col::new("Tokens", Role::Num),
        Col::new("Cost", Role::Num),
    ];
    // Sorted by cost, then calls — the biggest spend first; ties keep
    // the summary's role, provider and model order.
    let mut models: Vec<&summary::ModelUsage> = usage.models.iter().collect();
    models.sort_by(|a, b| b.micro_usd.cmp(&a.micro_usd).then(b.calls.cmp(&a.calls)));
    let rows: Vec<Vec<Markup>> = models
        .iter()
        .map(|model| {
            vec![
                role_cell(&model.role),
                // The provider stands on the model's own line after
                // " · ", muted — never a line of its own that slips away.
                html! { (model.model) " · " span class="model-provider" { (model.provider) } },
                html! { (fmt::thousands(model.calls)) },
                html! { (fmt::thousands(model.failed)) },
                html! {
                    (fmt::thousands(model.input_tokens)) " in / "
                    (fmt::thousands(model.output_tokens)) " out"
                },
                cost_cell(model),
            ]
        })
        .collect();
    html! {
        section id="models" {
            h2 { "By task and model" }
            (list_split("By task and model", &cols, rows))
        }
    }
}

/// The Cost cell: cost above 0 — the sum, plus
/// "N without price" when any of its calls has none; else "in subscription"
/// when a subscription covered any call; else "no price" when any call is
/// unpriced; else "$0.00".
fn cost_cell(model: &summary::ModelUsage) -> Markup {
    if model.micro_usd > 0 {
        let sum = summary::cost_text(model.micro_usd);
        if model.unpriced_calls > 0 {
            return html! {
                (sum) " · " (fmt::thousands(model.unpriced_calls)) " without price"
            };
        }
        return html! { (sum) };
    }
    if model.subscription_calls > 0 {
        return html! { "in subscription" };
    }
    if model.unpriced_calls > 0 {
        return html! { "no price" };
    }
    html! { (fmt::usd(0)) }
}

/// The row's task cell: the plain label when [`Role::ALL`] names the
/// stored role, the raw name in `code` otherwise — a role no enum holds stays
/// readable, never a guess.
fn role_cell(role: &str) -> Markup {
    match labels::role_name(role) {
        Some(label) => html! { (label) },
        None => html! { code { (role) } },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The row's task cell: the plain label when the
    /// enum names the stored role, the raw name in `code` when none does — the
    /// memory store's typed calls can never hold an unknown role, so the
    /// page's own rule gets its proof here.
    #[test]
    fn the_role_cell_labels_a_known_role_and_codes_an_unknown_one() {
        assert_eq!(role_cell("quick_pass").into_string(), "Filing");
        assert_eq!(
            role_cell("weird_role").into_string(),
            "<code>weird_role</code>"
        );
    }

    /// The Cost cell's words: a sum with "N without price" beside
    /// it, "in subscription", "no price" and "$0.00" — the cell says why
    /// there is no sum.
    #[test]
    fn the_cost_cell_says_why_there_is_no_sum() {
        let model = |micro_usd: u64, subscription: u64, unpriced: u64| summary::ModelUsage {
            role: "quick_pass".to_string(),
            provider: "litellm".to_string(),
            model: "m".to_string(),
            calls: 1,
            failed: 0,
            input_tokens: 0,
            output_tokens: 0,
            micro_usd,
            subscription_calls: subscription,
            unpriced_calls: unpriced,
        };
        assert_eq!(cost_cell(&model(5_000_000, 0, 0)).into_string(), "$5.00");
        assert_eq!(
            cost_cell(&model(5_000_000, 0, 2)).into_string(),
            "$5.00 · 2 without price"
        );
        assert_eq!(cost_cell(&model(0, 1, 0)).into_string(), "in subscription");
        // "in subscription" wins over "no price" — the subscription
        // word stands first.
        assert_eq!(cost_cell(&model(0, 1, 1)).into_string(), "in subscription");
        assert_eq!(cost_cell(&model(0, 0, 1)).into_string(), "no price");
        assert_eq!(cost_cell(&model(0, 0, 0)).into_string(), "$0.00");
    }
}
