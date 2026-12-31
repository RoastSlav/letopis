//! The docs cannot drift from the CLI: every `letopis <cmd> [<sub>]` named in a page of the
//! book or a helper's guide is checked against the binary's own `--help` output — the command
//! against the top-level `Commands:` list, the sub against its parent's — derived from the
//! binary, never a hard-coded list. No database needed: `--help` only.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions"
)]

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;

/// The docs outside `docs/` that name commands.
const GUIDES: &[&str] = &["integrations/collector/README.md", "README.md"];

/// Every page of the book, plus [`GUIDES`], as paths below the repository root.
fn docs(root: &Path) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = GUIDES.iter().map(|guide| root.join(guide)).collect();
    let mut folders = vec![root.join("docs")];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
            } else if path.extension().is_some_and(|ext| ext == "md") {
                found.push(path);
            }
        }
    }
    found.sort();
    found
}

#[allow(
    clippy::disallowed_methods,
    reason = "the test runs the built binary itself; R3 is about the product code spawning processes"
)]
/// Runs `letopis <args>` and returns its stdout; the call must succeed.
fn letopis(args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_letopis"))
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "letopis {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// The command names the help text lists under its `Commands:` heading, in order.
fn commands(help: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut in_section = false;
    for line in help.lines() {
        if line.trim() == "Commands:" {
            in_section = true;
            continue;
        }
        let trimmed = line.trim();
        if !in_section {
            continue;
        }
        if trimmed.is_empty() {
            break;
        }
        if let Some(name) = trimmed.split_whitespace().next() {
            names.push(name.to_string());
        }
    }
    names
}

/// The code a doc names commands in: fenced blocks (backticks stripped) and inline
/// `code` spans, in reading order.
fn code_spans(text: &str) -> Vec<String> {
    let mut spans = Vec::new();
    let mut fenced = false;
    for line in text.lines() {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
            continue;
        }
        if fenced {
            spans.push(line.replace('`', ""));
            continue;
        }
        // Inline code: the odd backtick-separated pieces of the line.
        let mut inside = false;
        for piece in line.split('`') {
            if inside {
                spans.push(piece.to_string());
            }
            inside = !inside;
        }
    }
    spans
}

/// The `letopis <cmd> [<word>]` pairs a code span names: each `letopis` token with the
/// command after it, plus the next word when it is bare lowercase (a subcommand candidate;
/// a value like `07:00`, `<name>` or `schedule.morning` is left out).
fn commands_named(span: &str) -> Vec<(String, Option<String>)> {
    let words: Vec<&str> = span.split_whitespace().collect();
    let bare = |word: &str| {
        !word.is_empty()
            && word
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
            && word.chars().next().is_some_and(|c| c.is_ascii_lowercase())
    };
    let mut out = Vec::new();
    for (index, word) in words.iter().enumerate() {
        if *word != "letopis" || index + 1 >= words.len() || !bare(words[index + 1]) {
            continue;
        }
        let next = words.get(index + 2).copied().filter(|word| bare(word));
        out.push((words[index + 1].to_string(), next.map(str::to_string)));
    }
    out
}

#[test]
fn every_letopis_command_the_docs_name_exists_in_the_cli() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let top = commands(&letopis(&["--help"]));
    assert!(
        top.contains(&"settings".to_string()),
        "the binary lists no settings command: {top:?}"
    );
    let mut named: BTreeSet<String> = BTreeSet::new();
    let mut help_of: BTreeMap<String, String> = BTreeMap::new();
    for path in docs(&root) {
        let doc = path.display();
        let text =
            std::fs::read_to_string(&path).unwrap_or_else(|err| panic!("reading {doc}: {err}"));
        for span in code_spans(&text) {
            for (command, sub) in commands_named(&span) {
                assert!(
                    top.contains(&command),
                    "{doc} names unknown command \"letopis {command}\""
                );
                named.insert(match &sub {
                    Some(sub) => format!("{command} {sub}"),
                    None => command.clone(),
                });
                if let Some(sub) = sub {
                    let help = help_of
                        .entry(command.clone())
                        .or_insert_with(|| letopis(&[command.as_str(), "--help"]));
                    assert!(
                        commands(help).contains(&sub),
                        "{doc} names \"letopis {command} {sub}\", which {command} does not have"
                    );
                }
            }
        }
    }
    assert!(
        named.len() >= 15,
        "the docs name only {} commands: {named:?}",
        named.len()
    );
}
