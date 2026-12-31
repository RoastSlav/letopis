//! The folders CLI wiring: `run --only folders --dry-run` prints the folders counts and
//! skips Firefox. The binary is spawned with a fake HOME, so nothing real is read.

// Test code: a failed setup or assertion panicking is the point, matching the
// workspace's other integration tests.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::PathBuf;

/// The built binary: cargo builds every bin before the integration tests run.
fn binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_letopis-collect"))
}

// The test spawns the collector's own binary to check the CLI wiring — the same
// pattern as the plugin-sdk echo test; the binary is the composition root (R5).
#[allow(
    clippy::disallowed_methods,
    reason = "test spawns the collector binary to check the CLI wiring"
)]
#[test]
fn dry_run_only_folders_prints_counts() {
    let home = tempfile::tempdir().expect("home");
    let tree = tempfile::tempdir().expect("tree");
    std::fs::write(tree.path().join("note.md"), "hello").expect("note");
    std::fs::write(home.path().join("collect.token"), "tok\n").expect("token");
    std::fs::write(
        home.path().join("collect.toml"),
        format!(
            "hub = \"https://letopis.lan\"\ntoken = \"file:~/collect.token\"\n[folders]\nenabled = true\npaths = [\"{}\"]\n",
            tree.path().display()
        ),
    )
    .expect("config");
    let output = std::process::Command::new(binary())
        .args([
            "run",
            "--only",
            "folders",
            "--dry-run",
            // The test needs no network: the settings are the file's only.
            "--no-hub-settings",
            "--config",
            home.path()
                .join("collect.toml")
                .to_str()
                .expect("utf-8 path"),
            "--state",
            home.path().join("state.json").to_str().expect("utf-8 path"),
        ])
        .env("HOME", home.path())
        .output()
        .expect("spawn the binary");
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("settings: local file (--no-hub-settings)"),
        "{stdout}"
    );
    assert!(stdout.contains("folders: 1 records to send"), "{stdout}");
    // `--only` picked folders: Firefox was not read.
    assert!(stdout.contains("firefox: not run"), "{stdout}");
    // The dry run wrote no state.
    assert!(
        !home.path().join("state.json").exists(),
        "dry run wrote state"
    );
}
