//! The manifest lists the four money tools with their params, as the hub shows them to
//! Bayun and other agents.
#![allow(clippy::expect_used, clippy::panic)]

use letopis_plugin_sdk::Manifest;

const MANIFEST: &str = include_str!("../plugin.toml");

#[test]
fn the_manifest_lists_the_four_money_tools_with_their_params() {
    let manifest = Manifest::parse(MANIFEST).expect("the manifest parses");
    let tools: Vec<(&str, Vec<String>)> = manifest
        .tools
        .iter()
        .map(|t| (t.name.as_str(), t.params.keys().cloned().collect()))
        .collect();
    assert_eq!(
        tools,
        vec![
            ("accounts", vec![]),
            ("balances", vec!["account".to_string()]),
            (
                "transactions",
                vec![
                    "account".to_string(),
                    "from".to_string(),
                    "limit".to_string(),
                    "max_amount".to_string(),
                    "min_amount".to_string(),
                    "text".to_string(),
                    "to".to_string(),
                ]
            ),
            (
                "totals",
                vec![
                    "account".to_string(),
                    "by".to_string(),
                    "from".to_string(),
                    "to".to_string(),
                    "top".to_string(),
                ]
            ),
        ]
    );
    // Every tool says what it does; the dates and the caps are spelled out.
    for tool in &manifest.tools {
        assert!(
            !tool.description.is_empty(),
            "{} has no description",
            tool.name
        );
    }
    let totals = manifest
        .tools
        .iter()
        .find(|t| t.name == "totals")
        .expect("totals");
    assert!(
        totals.params["by"].contains("month"),
        "{}",
        totals.params["by"]
    );
    assert!(
        totals.params["from"].contains("YYYY-MM-DD"),
        "{}",
        totals.params["from"]
    );
    assert!(
        manifest
            .tools
            .iter()
            .all(|t| t.params.values().all(|d| !d.is_empty())),
        "a param without a description"
    );
}
