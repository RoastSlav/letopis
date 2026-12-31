//! Plugin discovery and the approval check: a temp plugin directory with a stand-in
//! program, the in-memory store.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions"
)]

use std::path::Path;

use jiff::Timestamp;
use letopis_config::{PluginEntry, Plugins};
use letopis_hub::plugins::{
    ApproveError, PluginRegistry, PluginState, approve_plugin, discover_all, find_plugin,
};
use letopis_memory::MemoryStore;

const PROGRAM: &[u8] = b"#!/bin/sh\nexit 0\n";

fn manifest(name: &str, command: &str) -> String {
    format!(
        "name = \"{name}\"\nversion = \"0.1.0\"\ndescription = \"test\"\nprotocol = 1\n\
         command = [\"{command}\"]\nsecrets = []\n"
    )
}

/// `<root>/<dir>` holding `plugin.toml` and the program `bin`.
fn plant(root: &Path, dir: &str, manifest_text: &str) {
    let d = root.join(dir);
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(d.join("plugin.toml"), manifest_text).unwrap();
    std::fs::write(d.join("bin"), PROGRAM).unwrap();
}

fn config(root: &Path, names: &[&str]) -> Plugins {
    Plugins {
        dir: Some(root.to_path_buf()),
        entries: names
            .iter()
            .map(|n| {
                (
                    (*n).to_string(),
                    PluginEntry {
                        enabled: true,
                        config: toml::Table::new(),
                    },
                )
            })
            .collect(),
    }
}

fn now() -> Timestamp {
    "2026-12-19T10:00:00Z".parse().unwrap()
}

/// A found and approved plugin is startable, with its manifest on the registry.
#[tokio::test]
async fn an_approved_plugin_is_startable() {
    let root = tempfile::tempdir().unwrap();
    plant(root.path(), "echo", &manifest("echo", "bin"));
    let store = MemoryStore::new();
    let hash = approve_plugin(&store, root.path(), "echo", now())
        .await
        .unwrap();
    assert_eq!(hash.len(), 64);
    let registry = PluginRegistry::scan(&store, &config(root.path(), &["echo"]))
        .await
        .unwrap();
    assert_eq!(registry.state("echo"), Some(PluginState::Approved));
    assert_eq!(registry.manifest("echo").unwrap().name, "echo");
    let startable = registry.startable();
    assert_eq!(startable.len(), 1);
    assert!(startable[0].program.ends_with("echo/bin"));
    assert_eq!(registry.status_lines(), ["plugin echo: approved"]);
}

/// A name that differs from the directory, a `../x` or absolute command and a missing
/// manifest are skipped with the reason.
#[tokio::test]
async fn unusable_plugins_are_skipped_with_the_reason() {
    let root = tempfile::tempdir().unwrap();
    plant(root.path(), "echo", &manifest("other", "bin"));
    plant(root.path(), "climb", &manifest("climb", "../echo/bin"));
    plant(root.path(), "abs", &manifest("abs", "/bin/sh"));
    plant(root.path(), "gone", &manifest("gone", "nope"));
    std::fs::create_dir(root.path().join("bare")).unwrap();
    std::fs::write(root.path().join("a-file"), "x").unwrap();

    let all = discover_all(root.path());
    let reasons: std::collections::BTreeMap<String, String> = all
        .iter()
        .filter_map(|r| r.as_ref().err())
        .map(|s| (s.name.clone(), s.reason.clone()))
        .collect();
    assert_eq!(all.len(), 5, "the plain file is not a plugin directory");
    assert!(reasons["echo"].contains("does not match the manifest name"));
    assert!(reasons["climb"].contains("plain path"));
    assert!(reasons["abs"].contains("plain path"));
    assert!(reasons["gone"].contains("not found"));
    assert!(reasons["bare"].contains("plugin.toml"));

    let store = MemoryStore::new();
    let names = ["echo", "bare"];
    let registry = PluginRegistry::scan(&store, &config(root.path(), &names))
        .await
        .unwrap();
    assert!(matches!(
        registry.state("echo"),
        Some(PluginState::Skipped(_))
    ));
    assert!(registry.startable().is_empty());
    let err = approve_plugin(&store, root.path(), "climb", now())
        .await
        .unwrap_err();
    assert!(matches!(err, ApproveError::NotUsable { .. }));
}

/// A program that is a symlink out of the plugin directory is refused.
#[test]
fn a_symlink_out_of_the_directory_is_refused() {
    let root = tempfile::tempdir().unwrap();
    plant(root.path(), "echo", &manifest("echo", "link"));
    std::os::unix::fs::symlink("/bin/sh", root.path().join("echo/link")).unwrap();
    let err = find_plugin(root.path(), "echo").unwrap_err();
    assert!(err.contains("outside"), "{err}");
}

/// A binary changed after approval is `not approved`; approving again fixes it; a plugin
/// never approved, and one that is not enabled, behave as the config says.
#[tokio::test]
async fn a_changed_binary_is_not_approved() {
    let root = tempfile::tempdir().unwrap();
    plant(root.path(), "echo", &manifest("echo", "bin"));
    plant(root.path(), "idle", &manifest("idle", "bin"));
    let store = MemoryStore::new();
    approve_plugin(&store, root.path(), "echo", now())
        .await
        .unwrap();
    let cfg = config(root.path(), &["echo"]);
    let state = |r: &PluginRegistry| r.state("echo").unwrap();
    assert_eq!(
        state(&PluginRegistry::scan(&store, &cfg).await.unwrap()),
        PluginState::Approved
    );
    std::fs::write(root.path().join("echo/bin"), b"changed").unwrap();
    let registry = PluginRegistry::scan(&store, &cfg).await.unwrap();
    assert_eq!(state(&registry), PluginState::NotApproved);
    assert!(registry.startable().is_empty());
    assert_eq!(registry.status_lines(), ["plugin echo: not approved"]);
    approve_plugin(&store, root.path(), "echo", now())
        .await
        .unwrap();
    assert_eq!(
        state(&PluginRegistry::scan(&store, &cfg).await.unwrap()),
        PluginState::Approved
    );
    // `idle` is enabled but was never approved.
    let both = config(root.path(), &["echo", "idle"]);
    let registry = PluginRegistry::scan(&store, &both).await.unwrap();
    assert_eq!(registry.state("idle"), Some(PluginState::NotApproved));
    assert!(registry.state("absent").is_none());
}

/// Editing `plugin.toml` after approval (an extra secret, `sensitive`) needs a new approval;
/// rewriting it byte for byte does not.
#[tokio::test]
async fn a_changed_manifest_is_not_approved() {
    let root = tempfile::tempdir().unwrap();
    let original = manifest("echo", "bin");
    plant(root.path(), "echo", &original);
    let store = MemoryStore::new();
    approve_plugin(&store, root.path(), "echo", now())
        .await
        .unwrap();
    let cfg = config(root.path(), &["echo"]);
    let state = || async {
        PluginRegistry::scan(&store, &cfg)
            .await
            .unwrap()
            .state("echo")
            .unwrap()
    };
    let manifest_path = root.path().join("echo/plugin.toml");
    std::fs::write(&manifest_path, &original).unwrap();
    assert_eq!(state().await, PluginState::Approved);
    let more = original.replace("secrets = []", "secrets = [\"discord_token\"]");
    std::fs::write(&manifest_path, more).unwrap();
    assert_eq!(state().await, PluginState::NotApproved);
    let flipped = format!("{original}sensitive = true\n");
    std::fs::write(&manifest_path, flipped).unwrap();
    assert_eq!(state().await, PluginState::NotApproved);
    std::fs::write(&manifest_path, &original).unwrap();
    assert_eq!(state().await, PluginState::Approved);
}

/// The schedule list holds the approved, enabled plugins that declare jobs, with their
/// intervals; an unapproved or disabled plugin gives none.
#[tokio::test]
async fn only_approved_enabled_plugins_are_scheduled() {
    let root = tempfile::tempdir().unwrap();
    let with_job = |name: &str| {
        format!(
            "{}\n[[jobs]]\nname = \"sync\"\nevery_minutes = 360\ndescription = \"x\"\n",
            manifest(name, "bin")
        )
    };
    plant(root.path(), "yes", &with_job("yes"));
    plant(root.path(), "unapproved", &with_job("unapproved"));
    plant(root.path(), "disabled", &with_job("disabled"));
    plant(root.path(), "nojobs", &manifest("nojobs", "bin"));
    let store = MemoryStore::new();
    for name in ["yes", "disabled", "nojobs"] {
        approve_plugin(&store, root.path(), name, now())
            .await
            .unwrap();
    }
    let registry = PluginRegistry::scan(
        &store,
        &config(root.path(), &["yes", "unapproved", "nojobs"]),
    )
    .await
    .unwrap();
    let schedules = registry.schedules();
    assert_eq!(schedules.len(), 1, "{schedules:?}");
    assert_eq!(schedules[0].name, "yes");
    assert_eq!(schedules[0].jobs, [("sync".to_string(), 360)]);
}

/// After a respawn recheck finds the program changed, the plugin drops out of the schedules.
#[tokio::test]
async fn a_recheck_that_finds_a_change_unschedules_the_plugin() {
    let root = tempfile::tempdir().unwrap();
    let text = format!(
        "{}\n[[jobs]]\nname = \"sync\"\nevery_minutes = 360\ndescription = \"x\"\n",
        manifest("yes", "bin")
    );
    plant(root.path(), "yes", &text);
    let store = MemoryStore::new();
    approve_plugin(&store, root.path(), "yes", now())
        .await
        .unwrap();
    let registry = PluginRegistry::scan(&store, &config(root.path(), &["yes"]))
        .await
        .unwrap();
    assert_eq!(registry.schedules().len(), 1);
    std::fs::write(root.path().join("yes/bin"), b"changed").unwrap();
    assert!(registry.recheck(&store, "yes").await.unwrap().is_none());
    assert!(registry.schedules().is_empty());
}
