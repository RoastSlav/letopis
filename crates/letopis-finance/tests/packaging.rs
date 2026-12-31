//! The finance plugin ships: the manifest, the deploy example and the user guide stay in
//! step with each other.
#![allow(clippy::expect_used, clippy::panic)]

use letopis_plugin_sdk::Manifest;

const MANIFEST: &str = include_str!("../plugin.toml");
const DEPLOY_EXAMPLE: &str = include_str!("../../../deploy/letopis.toml.example");
const GUIDE: &str = include_str!("../../../docs/finance.md");

/// The manifest declares the plugin as the hub and the guide expect it: one sensitive
/// program, one secret, one six-hourly job, four tools and exactly ten commands.
#[test]
fn the_manifest_ships_the_finance_plugin() {
    let m = Manifest::parse(MANIFEST).expect("the manifest parses");
    assert_eq!(m.name, "finance");
    assert_eq!(m.command, vec!["letopis-finance".to_string()]);
    assert!(m.sensitive, "the plugin's data is sensitive");
    assert_eq!(m.secrets, vec!["enable_banking_key".to_string()]);
    assert!(
        m.network.contains(&"api.enablebanking.com".to_string()),
        "the API host is declared: {:?}",
        m.network
    );
    let jobs: Vec<(&str, u32)> = m
        .jobs
        .iter()
        .map(|j| (j.name.as_str(), j.every_minutes))
        .collect();
    assert_eq!(jobs, vec![("sync", 360)]);
    let tools: Vec<&str> = m.tools.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(tools, ["accounts", "balances", "transactions", "totals"]);
    let mut commands: Vec<&str> = m.commands.iter().map(|c| c.name.as_str()).collect();
    commands.sort_unstable();
    assert_eq!(
        commands,
        [
            "accounts",
            "banks",
            "check",
            "complete",
            "connect",
            "delete",
            "disconnect",
            "include",
            "label",
            "sync"
        ]
    );
    for command in &m.commands {
        assert!(!command.usage.is_empty(), "{} has no usage", command.name);
        assert!(
            !command.description.is_empty(),
            "{} has no description",
            command.name
        );
    }
}

/// The deploy example points `[plugins] dir` at the directory the image ships the plugin
/// into, so a copied config finds it without further edits.
#[test]
fn the_deploy_example_points_plugins_at_the_shipped_directory() {
    let table: toml::Value = toml::from_str(DEPLOY_EXAMPLE).expect("the example parses");
    let dir = table
        .get("plugins")
        .and_then(|p| p.get("dir"))
        .and_then(|d| d.as_str());
    assert_eq!(dir, Some("/usr/lib/letopis/plugins"));
}

/// The guide names every command the manifest declares, as a `letopis plugin run finance`
/// line the user can copy.
#[test]
fn the_guide_runs_every_command_through_plugin_run() {
    let m = Manifest::parse(MANIFEST).expect("the manifest parses");
    assert!(!m.commands.is_empty(), "the manifest declares no commands");
    for command in &m.commands {
        let line = format!("letopis plugin run finance {}", command.name);
        assert!(GUIDE.contains(&line), "the guide lacks `{line}`");
    }
}

/// The runtime stage has no build tree: every `/src/…` path after the last `FROM` is
/// copied out of the build stage with `COPY --from=build`, never used by a RUN there.
#[test]
fn the_runtime_stage_copies_every_src_path_out_of_the_build_stage() {
    let dockerfile = include_str!("../../../Dockerfile");
    let lines: Vec<&str> = dockerfile.lines().collect();
    let last_from = lines
        .iter()
        .rposition(|line| line.trim_start().starts_with("FROM"))
        .expect("a FROM line");
    let mut copied: Vec<String> = Vec::new();
    for (i, line) in lines.iter().enumerate().skip(last_from + 1) {
        if !line.contains("/src/") {
            continue;
        }
        let trimmed = line.trim_start();
        assert!(
            trimmed.starts_with("COPY --from=build"),
            "line {} uses a build-stage path outside a COPY --from=build: {}",
            i + 1,
            trimmed
        );
        copied.push(trimmed.to_string());
    }
    let binary = copied
        .iter()
        .any(|line| line.contains("/src/target/release/letopis-finance"));
    let manifest = copied
        .iter()
        .any(|line| line.contains("/src/crates/letopis-finance/plugin.toml"));
    assert!(binary, "the plugin binary is not copied into the image");
    assert!(manifest, "the plugin manifest is not copied into the image");
}
