//! The deploy wiring: the systemd units exist and the timer is hourly, and the README's
//! config example parses with the config parser. The files are found via
//! `env!("CARGO_MANIFEST_DIR")/../../integrations/collector/`.

// Test code: a failed setup or assertion panicking is the point, matching the
// workspace's other integration tests.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};

use letopis_collect::config;

/// The integrations/collector directory, from this crate's manifest.
fn collector_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../integrations/collector")
}

#[test]
fn unit_files_exist_and_the_timer_is_hourly() {
    let dir = collector_dir();
    let service =
        std::fs::read_to_string(dir.join("letopis-collect.service")).expect("service unit");
    assert!(service.contains("Type=oneshot"), "{service}");
    assert!(
        service.contains("ExecStart=%h/.local/bin/letopis-collect run"),
        "{service}"
    );
    let timer = std::fs::read_to_string(dir.join("letopis-collect.timer")).expect("timer unit");
    assert!(timer.contains("OnCalendar=hourly"), "{timer}");
    assert!(timer.contains("Persistent=true"), "{timer}");
    assert!(timer.contains("RandomizedDelaySec=5min"), "{timer}");
}

#[test]
fn readme_config_example_parses() {
    let readme = std::fs::read_to_string(collector_dir().join("README.md")).expect("readme");
    let config = config::from_str(&fenced_toml(&readme), Path::new("/home/owner"))
        .expect("the README's config example parses");
    assert_eq!(config.hub, "https://letopis.example.com");
    assert!(matches!(config.token, config::TokenRef::File(_)));
    assert_eq!(config.firefox.exclude_hosts, ["bank.example"]);
    assert!(!config.firefox.keep_query);
}

#[test]
fn readme_documents_folders() {
    let readme = std::fs::read_to_string(collector_dir().join("README.md")).expect("readme");
    // The folders example is a section-only block: hub and token are added for parsing.
    let config = config::from_str(&with_hub(&folders_block(&readme)), Path::new("/home/owner"))
        .expect("the README's folders example parses");
    assert!(config.folders.enabled);
    assert_eq!(config.folders.paths.len(), 2);
    assert_eq!(config.folders.exclude, ["build"]);
    assert_eq!(config.folders.max_files, 50_000);
    assert!(!config.folders.follow_symlinks);
    assert_eq!(config.folders.text_extensions, ["md", "txt"]);
    // The documented notes are in the text, not just the example.
    assert!(
        readme.contains("renamed file keeps its old key"),
        "{readme}"
    );
    assert!(
        readme.contains("does not resend unchanged files"),
        "{readme}"
    );
}

/// The first ```toml block containing `[folders]`, fences removed.
fn folders_block(text: &str) -> String {
    let mut in_block = false;
    let mut block: Vec<String> = Vec::new();
    for line in text.lines() {
        if in_block {
            if line.trim() == "```" {
                if block.iter().any(|line| line.contains("[folders]")) {
                    return block.join("\n");
                }
                in_block = false;
                block.clear();
                continue;
            }
            block.push(line.to_string());
        } else if line.trim() == "```toml" {
            in_block = true;
        }
    }
    panic!("the README has no ```toml block with [folders]")
}

#[test]
fn readme_describes_hub_settings() {
    let readme = std::fs::read_to_string(collector_dir().join("README.md")).expect("readme");
    // The flag and the settings path are documented.
    assert!(readme.contains("--no-hub-settings"), "{readme}");
    assert!(readme.contains("collector."), "{readme}");
    // Both TOML examples still parse.
    let config = config::from_str(&fenced_toml(&readme), Path::new("/home/owner"))
        .expect("the README's config example parses");
    assert_eq!(config.hub, "https://letopis.example.com");
    let config = config::from_str(&with_hub(&folders_block(&readme)), Path::new("/home/owner"))
        .expect("the README's folders example parses");
    assert!(config.folders.enabled);
}

/// Puts a hub and token above a section-only block so the parser sees a whole config.
fn with_hub(block: &str) -> String {
    format!("hub = \"https://letopis.lan\"\ntoken = \"env:LETOPIS_COLLECT_TOKEN\"\n{block}\n")
}

/// The first ```toml fenced block of `text`, fences removed.
fn fenced_toml(text: &str) -> String {
    let mut in_block = false;
    let mut lines: Vec<String> = Vec::new();
    for line in text.lines() {
        if in_block {
            if line.trim() == "```" {
                return lines.join("\n");
            }
            lines.push(line.to_string());
        } else if line.trim() == "```toml" {
            in_block = true;
        }
    }
    panic!("the README has no ```toml block")
}
