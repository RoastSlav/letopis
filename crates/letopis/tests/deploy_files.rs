//! The deploy files: the example config loads as shipped and in full with its "#> " lines
//! uncommented, its commented `[web]` block matches the compose mapping, the compose file
//! keeps every host path under LETOPIS_HOME, mounts the master key read-only and publishes
//! the web port on loopback only, the deploy README carries the web step, and its
//! `docker run` names the `letopis` program after the image.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions"
)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use letopis_config::{load_bootstrap_str, load_str};

const DEPLOY_EXAMPLE: &str = include_str!("../../../deploy/letopis.toml.example");
const COMPOSE: &str = include_str!("../../../deploy/compose.yml");

/// The env the example's `env:` references need, as the config tests set them.
fn base_env() -> BTreeMap<String, String> {
    BTreeMap::from([
        (
            "LETOPIS_DATABASE_URL".to_string(),
            "postgres://letopis@db/letopis".to_string(),
        ),
        ("DISCORD_BOT_TOKEN".to_string(), "discord-token".to_string()),
        ("LETOPIS_DISCORD_OWNER_ID".to_string(), "42".to_string()),
    ])
}

/// The example with its master key pointing at a temp file in `dir` (which must hold a
/// `master.key`); `uncommented` strips the "#> " prefix, loading the database-side
/// sections in full.
fn example(dir: &Path, uncommented: bool) -> String {
    let text = DEPLOY_EXAMPLE.replace(
        "file:/run/secrets/letopis_master_key",
        &format!("file:{}", dir.join("master.key").display()),
    );
    if !uncommented {
        return text;
    }
    text.lines()
        .map(|line| line.strip_prefix("#> ").unwrap_or(line))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn the_example_loads_with_the_bootstrap_only() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("master.key"), "key").unwrap();
    let bootstrap = load_bootstrap_str(&example(dir.path(), false), &base_env()).unwrap();
    assert_eq!(
        bootstrap.database_url.expose(),
        "postgres://letopis@db/letopis"
    );
    assert!(
        bootstrap.master_key.is_some(),
        "the example must name the master key in the bootstrap"
    );
}

#[test]
fn the_example_loads_as_shipped() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("master.key"), "key").unwrap();
    let config = load_str(&example(dir.path(), false), &base_env()).unwrap();
    assert_eq!(
        config.discord.owner_id, 42,
        "the env override stands in for the owner's id the file leaves at 0"
    );
    assert_eq!(config.roles.chat, ["codex"]);
}

#[test]
fn the_example_loads_in_full_with_its_database_side_lines_uncommented() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("master.key"), "key").unwrap();
    let config = load_str(&example(dir.path(), true), &base_env()).unwrap();
    assert_eq!(config.roles.chat, ["codex"]);
    assert!(config.ntfy.is_none(), "the commented [ntfy] must not load");
    assert!(
        config.api.is_some(),
        "the bootstrap-first [api] section must load"
    );
}

#[test]
fn the_compose_file_mounts_the_master_key_read_only() {
    assert!(
        COMPOSE.contains(
            "${LETOPIS_HOME:?set LETOPIS_HOME}/secrets/master.key:/run/secrets/letopis_master_key:ro"
        ),
        "compose.yml must mount the master key read-only at /run/secrets/letopis_master_key"
    );
}

#[test]
fn every_compose_host_path_sits_under_letopis_home() {
    // No private paths: every host side of a bind mount comes from LETOPIS_HOME, so the
    // stack starts on any machine that exports one folder.
    let mut checked = 0;
    for line in COMPOSE.lines() {
        let Some(volume) = line.trim().strip_prefix("- ") else {
            continue;
        };
        if volume.starts_with('"') {
            continue; // a port mapping, not a bind mount
        }
        let (host, _) = volume.split_once(':').unwrap();
        assert!(
            host.starts_with("${LETOPIS_HOME"),
            "compose.yml mounts a host path outside LETOPIS_HOME: {line}"
        );
        checked += 1;
    }
    assert!(checked >= 5, "compose.yml has no bind mounts to check");
}

#[test]
fn the_compose_file_publishes_the_web_port_on_loopback_only() {
    assert!(
        COMPOSE.contains("\"127.0.0.1:8791:8791\""),
        "the compose file must publish the web port on loopback"
    );
    // No `8791:8791` without the loopback prefix: the web port is never on the LAN.
    let mut from = 0;
    let mut checked = 0;
    while let Some(at) = COMPOSE[from..].find("8791:8791") {
        let start = from + at;
        assert!(
            COMPOSE[..start].ends_with("127.0.0.1:"),
            "the web port mapping must be loopback-only, not on the LAN"
        );
        checked += 1;
        from = start + 1;
    }
    assert!(
        checked >= 1,
        "the compose file has no web port mapping to check"
    );
}

#[test]
fn the_example_web_listen_matches_the_compose_mapping() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("master.key"), "key").unwrap();
    // The commented `[web]` block as step 9(a) of the deploy README tells the user
    // to add it: take its lines from `# [web]` to the next blank line, strip the
    // leading `# `, and append them to the example text as shipped.
    let mut text = example(dir.path(), false);
    let mut in_block = false;
    for line in DEPLOY_EXAMPLE.lines() {
        if !in_block && line.trim_start() == "# [web]" {
            in_block = true;
        }
        if in_block {
            if line.trim().is_empty() {
                break;
            }
            text.push('\n');
            text.push_str(line.strip_prefix("# ").unwrap_or(line));
        }
    }
    let config = load_str(&text, &base_env()).unwrap();
    let web = config.web.expect("the [web] block must load");
    assert_eq!(web.listen.port(), 8791);
    assert!(
        COMPOSE.contains("\"127.0.0.1:8791:8791\""),
        "the compose file must publish the web port the example listens on"
    );
}

#[test]
fn every_docker_run_line_names_the_letopis_program_after_the_image() {
    let readme = std::fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../docs/install.md"),
    )
    .unwrap();
    // A docker run command may span lines with a trailing backslash; join them
    // first, so the image and the program after it are checked as one line.
    let mut logical: Vec<String> = Vec::new();
    let mut current = String::new();
    for line in readme.lines() {
        let line = line.trim_end();
        if let Some(head) = line.strip_suffix('\\') {
            current.push_str(head.trim_end());
            current.push(' ');
        } else {
            current.push_str(line);
            logical.push(std::mem::take(&mut current));
        }
    }
    if !current.trim().is_empty() {
        logical.push(current);
    }
    let mut checked = 0;
    for line in &logical {
        if !line.contains("docker run") || !line.contains("letopis:latest") {
            continue;
        }
        let after = line.split("letopis:latest").nth(1).unwrap();
        let program = after.split_whitespace().next().unwrap_or("");
        assert_eq!(
            program, "letopis",
            "docs/install.md runs the image without naming the program: {line}"
        );
        checked += 1;
    }
    assert!(
        checked >= 1,
        "docs/install.md has no docker run of the image to check"
    );
}
